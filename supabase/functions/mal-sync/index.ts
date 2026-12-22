// The MyAnimeList job: reading progress lives in Supabase, and this keeps
// each connected account's MAL list following it. pg_cron calls it
// (mal_sync_tick, migration 0009) only when an account has progress no run
// has seen; it takes one account per call and leaves the rest to the next.
//
// Deployed with verify_jwt off: the caller is Postgres, which proves itself
// with a secret from Vault (mal_sync_authorized). Nothing a caller sends
// chooses whose data is touched.
//
// MAL goes through the web app's proxy, the one place that holds the MAL
// client id and secret.

import {
  backoffMs, finishedBySeries, finishedVolumes, malEntries, malStatus, runSync, tokenPair,
} from "./core.mjs";

const SUPABASE_URL = Deno.env.get("SUPABASE_URL")!;
const SERVICE_KEY = Deno.env.get("SUPABASE_SERVICE_ROLE_KEY")!;
const WEB = "https://gideon-sync.vercel.app";
/** Stop starting new work here, well inside the function's wall clock. */
const BUDGET_MS = 100_000;
const PAGE = 1000;

// deno-lint-ignore no-explicit-any
type Json = any;

async function db(path: string, init: RequestInit = {}): Promise<Json> {
  const res = await fetch(`${SUPABASE_URL}/rest/v1/${path}`, {
    ...init,
    headers: {
      apikey: SERVICE_KEY,
      Authorization: `Bearer ${SERVICE_KEY}`,
      "Content-Type": "application/json",
      ...(init.headers || {}),
    },
    signal: AbortSignal.timeout(15_000),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`database ${res.status}: ${text.slice(0, 200)}`);
  return text ? JSON.parse(text) : null;
}

/** Every row, paged by its key: a row that changes meanwhile can't shift
 *  another one past a page boundary. */
async function pages(path: string, key: string): Promise<Json[]> {
  const rows: Json[] = [];
  for (let after = ""; ; ) {
    const page = await db(`${path}&order=${key}.asc&limit=${PAGE}${after}`);
    rows.push(...page);
    if (page.length < PAGE) return rows;
    after = `&${key}=gt.${encodeURIComponent(page.at(-1)[key])}`;
  }
}

async function web(path: string, init: RequestInit = {}): Promise<Json> {
  const res = await fetch(`${WEB}${path}`, { ...init, signal: AbortSignal.timeout(20_000) });
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    throw Object.assign(new Error(`MyAnimeList ${res.status}: ${data?.error || "error"}`), {
      status: res.status,
    });
  }
  return data;
}

const connection = async (user: string) =>
  (await db(
    `mal_connections?user_id=eq.${user}&disconnected_at=is.null` +
      `&select=access_token,refresh_token,expires_at`,
  ))[0];

async function persist<T>(save: () => Promise<T>): Promise<T> {
  for (let tries = 1; ; tries++) {
    try {
      return await save();
    } catch (e) {
      if (tries === 5) throw e;
      await new Promise((r) => setTimeout(r, 1000 * 2 ** (tries - 1)));
    }
  }
}

/** A usable access token, or null if MAL is no longer connected. */
async function accessToken(user: string): Promise<string | null> {
  const fresh = (c: Json) => c.expires_at - 300 > Date.now() / 1000;
  let conn = await connection(user);
  for (let attempt = 0; conn?.refresh_token; attempt++) {
    if (fresh(conn)) return conn.access_token;
    const used = conn.refresh_token;
    let next: ReturnType<typeof tokenPair>;
    try {
      next = tokenPair(await web("/api/mal-oauth?action=refresh", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ refresh_token: used }),
      }));
    } catch (e) {
      // The web or the Mac app may have rotated the pair first: use theirs.
      conn = await connection(user);
      if (attempt === 0 && conn && conn.refresh_token !== used) continue;
      throw e;
    }
    // Only over the pair just spent: never over a newer one, and never
    // bringing back a connection the reader ended meanwhile.
    // MAL has already retired the old pair, so keep trying to store this one.
    // (A save that worked but whose answer was lost matches nothing the
    // second time; the re-read below then finds the pair in place.)
    const saved = await persist(() => db(
      `mal_connections?user_id=eq.${user}&disconnected_at=is.null` +
        `&refresh_token=eq.${encodeURIComponent(used)}&select=user_id`,
      {
        method: "PATCH",
        headers: { Prefer: "return=representation" },
        body: JSON.stringify(next),
      },
    ));
    if (saved.length) return next.access_token;
    conn = await connection(user);
  }
  return null;
}

function malApi(token: string) {
  const headers = { "X-MAL-USER-TOKEN": token, "Content-Type": "application/json" };
  const call = (path: string, init: RequestInit = {}) =>
    web(`/api/mal?path=${encodeURIComponent(path)}`, { ...init, headers });
  return {
    async list() {
      const out = new Map<number, Json>();
      // Every page: an entry missing from a short read would look new and be
      // written from zero.
      for (let offset = 0; ; offset += PAGE) {
        const d = await call(
          `users/@me/mangalist?limit=${PAGE}&offset=${offset}&fields=list_status&nsfw=true`,
        );
        const entries = malEntries(d);
        for (const e of entries) if (e.node?.id) out.set(e.node.id, e.list_status || {});
        if (!d.paging?.next || !entries.length) return out;
      }
    },
    entry: async (id: number) =>
      malStatus(await call(`manga/${id}?fields=my_list_status`), id),
    async search(query: string) {
      const fields =
        "num_chapters,num_volumes,media_type,alternative_titles,authors{first_name,last_name}";
      // No user token: these are public, and the proxy caches them.
      const d = await web(
        `/api/mal?path=${encodeURIComponent(
          `manga?q=${encodeURIComponent(query)}&limit=10&fields=${fields}`,
        )}`,
      );
      return malEntries(d).map((x: Json) => x.node);
    },
    update: (id: number, body: Json) =>
      call(`manga/${id}/my_list_status`, { method: "PATCH", body: JSON.stringify(body) }),
  };
}

async function syncAccount(user: string, lease: string, dryRun: boolean, started: number) {
  // Read before the rows are: progress that lands meanwhile is newer, and
  // brings the next tick.
  const newest = await Promise.all(["reading_progress", "book_places"].map(async (table) =>
    (await db(
      `${table}?user_id=eq.${user}&select=updated_at&order=updated_at.desc&limit=1`,
    ))[0]?.updated_at
  ));
  const [rows, books, seen] = await Promise.all([
    pages(
      `reading_progress?user_id=eq.${user}` +
        `&select=chapter_key,current_page,total_pages`,
      "chapter_key",
    ),
    pages(
      `book_places?user_id=eq.${user}&select=book_key,chapter,block,chapters,title,finished`,
      "book_key",
    ),
    pages(`mal_series?user_id=eq.${user}&select=*`, "series_key"),
  ]);
  const token = await accessToken(user);
  if (!token) return null;
  const outcome = await runSync({
    finished: finishedBySeries(rows),
    novels: finishedVolumes(books),
    known: new Map(seen.map((r) => [r.series_key, r])),
    api: malApi(token),
    dryRun,
    save: async (saved: Json[]) => {
      const held = await db("rpc/mal_sync_save", {
        method: "POST",
        body: JSON.stringify({ p_user: user, p_lease: lease, p_rows: saved }),
      });
      if (held !== true) throw new Error("disconnected during the run");
    },
    outOfTime: () => Date.now() - started > BUDGET_MS,
    pause: (ms: number) => new Promise((r) => setTimeout(r, ms)),
  });
  return { ...outcome, through: newest.filter(Boolean).sort().at(-1) ?? null };
}

const reply = (status: number, body: Json) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });

Deno.serve(async (req: Request) => {
  const started = Date.now();
  const secret = req.headers.get("x-job-secret") || "";
  const allowed = secret && await db("rpc/mal_sync_authorized", {
    method: "POST",
    body: JSON.stringify({ p_secret: secret }),
  }).catch(() => false);
  if (allowed !== true) return reply(401, { error: "not allowed" });

  const { dry_run: dryRun = false } = await req.json().catch(() => ({}));
  const claim = await db("rpc/mal_sync_claim", { method: "POST", body: "{}" });
  if (!claim) return reply(200, { idle: true });
  const { user_id: user, lease } = claim;
  // Nothing, once another run or a disconnect has ended this one's claim.
  const mine = `mal_sync_state?user_id=eq.${user}&lease=eq.${lease}`;

  const setState = (patch: Json) =>
    db(mine, {
      method: "PATCH",
      body: JSON.stringify({ leased_until: null, ...patch }),
    });
  const failed = async (error: string, rateLimited: boolean) => {
    const [state] = await db(`${mine}&select=fails`);
    const fails = (state?.fails || 0) + 1;
    await setState({
      fails,
      last_error: error.slice(0, 500),
      next_try_at: new Date(Date.now() + backoffMs(fails, rateLimited)).toISOString(),
    });
  };

  try {
    const outcome = await syncAccount(user, lease, dryRun === true, started);
    if (dryRun === true || !outcome) {
      await setState({});
      return reply(200, outcome || { disconnected: true });
    }
    if (outcome.done) {
      await setState({
        synced_through: outcome.through,
        last_ok_at: new Date().toISOString(),
        fails: 0,
        next_try_at: new Date().toISOString(),
        last_error: null,
      });
    } else if (outcome.error === "out of time") {
      await setState({ last_error: null }); // the next tick carries on
    } else {
      await failed(outcome.error || "unknown", outcome.rateLimited);
    }
    // Counts only: what someone reads does not belong in a log.
    return reply(200, {
      done: outcome.done,
      updated: outcome.updated.length,
      kept: outcome.kept.length,
      unmatched: outcome.unmatched.length,
      error: outcome.error,
    });
  } catch (e) {
    const err = e as Error & { status?: number };
    await failed(err.message, err.status === 429).catch(() => {});
    return reply(500, { error: err.message });
  }
});
