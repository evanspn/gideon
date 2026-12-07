// Reading progress on the caller's MyAnimeList list, for every gideon
// device. MyAnimeList is the authority for chapters read and status; devices
// queue their changes offline and reconcile here when they're back online:
// push first, then pull. See docs/SYNC.md.
//
// Every request carries the user's gideon (Supabase) JWT as a Bearer token,
// verified with Supabase Auth; the MAL connection used is the caller's own
// (row-level security on mal_links). Devices never see a MAL token.
//
//   GET    /api/mal-progress               → { linked, username, entries, matches, origins }
//            entries: [{ mal_id, title, chapters_read, status, score,
//            num_chapters (0 = ongoing), cover_url, alt_titles (English
//            title and synonyms) }] — the whole list, so
//            every device's Library can show each series, downloaded or not.
//            matches: [{ series, mal_id, source, confidence }] — which MAL
//            entry each library series (folder name) is; mal_id null = "not
//            on MyAnimeList"; [] when the table can't be read.
//            origins: [{ series, mal_id, source_id, source_name, manga_id,
//            manga_title, cover_url }] — where a device downloaded each
//            series from (series_origins, written by devices), so another
//            device can offer it; [] when the table can't be read.
//   POST   /api/mal-progress               { updates: [...] } → { results }
//   POST   /api/mal-progress?action=link   { access_token, refresh_token, expires_in, username }
//                                            (moves a browser-held connection server-side)
//   DELETE /api/mal-progress               → disconnect

import {
  authUser,
  deleteLink,
  HttpError,
  loadLink,
  loadMatches,
  loadOrigins,
  malFetch,
  saveLink,
  sendError,
} from "./_lib/mallink.js";

const STATUSES = new Set(["reading", "completed", "on_hold", "dropped", "plan_to_read"]);
const MAX_UPDATES = 200;
const MAX_PAGES = 20; // 20 × 1000 entries — far past any real list

function malStatusError(res) {
  if (res.status === 429) {
    return new HttpError(429, "MyAnimeList is rate-limiting", {
      retryAfter: res.headers.get("retry-after") || 60,
    });
  }
  return new HttpError(502, `MyAnimeList error (${res.status})`);
}

// MAL's English title and synonyms, for a device's source search when the
// main (usually romanised) title finds nothing. Japanese is left out: no
// source searches in it. At most 8, deduplicated, never the main title.
function altTitles(node) {
  const alt = node.alternative_titles || {};
  const seen = new Set([String(node.title || "").trim().toLowerCase()]);
  const out = [];
  for (const t of [alt.en, ...(Array.isArray(alt.synonyms) ? alt.synonyms : [])]) {
    const s = typeof t === "string" ? t.trim() : "";
    if (!s || seen.has(s.toLowerCase())) continue;
    seen.add(s.toLowerCase());
    out.push(s);
    if (out.length >= 8) break;
  }
  return out;
}

async function pull(user, ctx) {
  const entries = [];
  let offset = 0;
  for (let page = 0; page < MAX_PAGES; page++) {
    const res = await malFetch(
      user,
      ctx,
      `users/@me/mangalist?fields=list_status,num_chapters,alternative_titles&limit=1000&nsfw=true&offset=${offset}`
    );
    if (!res.ok) throw malStatusError(res);
    const d = await res.json().catch(() => ({}));
    for (const e of d.data || []) {
      if (!e.node?.id) continue;
      const ls = e.list_status || {};
      entries.push({
        mal_id: e.node.id,
        title: e.node.title || "",
        chapters_read: ls.num_chapters_read || 0,
        status: ls.status || "",
        score: ls.score || 0,
        updated_at: ls.updated_at || null,
        num_chapters: Number.isInteger(e.node.num_chapters) ? e.node.num_chapters : 0,
        cover_url: e.node.main_picture?.medium || e.node.main_picture?.large || null,
        alt_titles: altTitles(e.node),
      });
    }
    if (!d.paging?.next || !(d.data || []).length) break;
    offset += (d.data || []).length;
  }
  return entries;
}

function cleanUpdate(u) {
  const mal_id = Number(u?.mal_id);
  const chapters_read = Number(u?.chapters_read);
  if (!Number.isInteger(mal_id) || mal_id <= 0) return null;
  if (!Number.isInteger(chapters_read) || chapters_read < 0 || chapters_read > 100_000) return null;
  const status = u.status == null ? null : String(u.status);
  if (status !== null && !STATUSES.has(status)) return null;
  return { mal_id, chapters_read, status, allow_decrease: u.allow_decrease === true };
}

/// What to write for one update given MAL's current entry: the count never
/// goes down unless the update is an explicit unread; "completed" comes
/// from the update, from reaching the final chapter, or is kept when the
/// entry already was and the count didn't drop.
export function plan(update, current) {
  const ls = current?.my_list_status || null;
  const cur = ls?.num_chapters_read || 0;
  const total = current?.num_chapters || 0;
  const target = update.allow_decrease ? update.chapters_read : Math.max(update.chapters_read, cur);
  let status = update.status;
  if (!status) {
    if (total > 0 && target >= total) status = "completed";
    else if (ls?.status === "completed" && target >= cur) status = "completed";
    else status = "reading";
  }
  const unchanged = ls && target === cur && status === ls.status;
  return unchanged ? null : { num_chapters_read: target, status };
}

async function push(user, ctx, updates) {
  const results = [];
  let stopped = false;
  for (const raw of updates) {
    const u = cleanUpdate(raw);
    if (!u) {
      results.push({ mal_id: Number(raw?.mal_id) || 0, outcome: "failed", retryable: false });
      continue;
    }
    if (stopped) {
      results.push({ mal_id: u.mal_id, outcome: "failed", retryable: true });
      continue;
    }
    try {
      const cur = await malFetch(user, ctx, `manga/${u.mal_id}?fields=num_chapters,my_list_status`);
      if (cur.status === 404) {
        results.push({ mal_id: u.mal_id, outcome: "failed", retryable: false });
        continue;
      }
      if (!cur.ok) throw malStatusError(cur);
      const write = plan(u, await cur.json().catch(() => ({})));
      if (!write) {
        results.push({ mal_id: u.mal_id, outcome: "kept" });
        continue;
      }
      const res = await malFetch(user, ctx, `manga/${u.mal_id}/my_list_status`, {
        method: "PATCH",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({
          num_chapters_read: String(write.num_chapters_read),
          status: write.status,
        }),
      });
      if (!res.ok) throw malStatusError(res);
      results.push({ mal_id: u.mal_id, outcome: "applied" });
    } catch (e) {
      if (e instanceof HttpError && (e.status === 409 || e.status === 503)) throw e;
      // A 429 stops the batch: the rest stays queued on the device and the
      // device backs off. Anything else fails this one, retryably.
      if (e instanceof HttpError && e.status === 429) stopped = true;
      results.push({ mal_id: u.mal_id, outcome: "failed", retryable: true });
    }
  }
  return results;
}

export default async function handler(req, res) {
  res.setHeader("Content-Type", "application/json");
  // Personal data, always.
  res.setHeader("Cache-Control", "no-store");
  if (!process.env.MAL_CLIENT_ID || !process.env.MAL_CLIENT_SECRET) {
    return res.status(503).json({ error: "proxy-unconfigured" });
  }
  try {
    const user = await authUser(req);
    const ctx = {};
    const action = String(req.query?.action || "");

    if (req.method === "GET") {
      ctx.link = await loadLink(user);
      if (!ctx.link) return res.status(409).json({ error: "not-linked", linked: false });
      // Matches are a convenience for devices: a failed read must never
      // cost the pull itself.
      const [entries, matches, origins] = await Promise.all([
        pull(user, ctx),
        loadMatches(user).catch(() => []),
        loadOrigins(user).catch(() => []),
      ]);
      return res
        .status(200)
        .json({ linked: true, username: ctx.link.username, entries, matches, origins });
    }
    if (req.method === "DELETE") {
      await deleteLink(user);
      return res.status(200).json({ linked: false });
    }
    if (req.method !== "POST") return res.status(405).json({ error: "method not allowed" });

    const body = req.body || {};
    if (action === "link") {
      // A browser that connected before custody moved server-side hands
      // its tokens over once, then forgets them.
      if (typeof body.access_token !== "string" || typeof body.refresh_token !== "string") {
        return res.status(400).json({ error: "access_token and refresh_token required" });
      }
      const expiresIn = Number(body.expires_in) > 0 ? Number(body.expires_in) : 0;
      await saveLink(
        user,
        {
          access_token: body.access_token,
          refresh_token: body.refresh_token,
          // Unknown expiry: treat as due, so the first call refreshes.
          expires_at: Math.floor(Date.now() / 1000) + expiresIn,
        },
        typeof body.username === "string" ? body.username.slice(0, 64) : null
      );
      return res.status(200).json({ linked: true });
    }
    if (action) return res.status(400).json({ error: "unknown action" });

    const updates = Array.isArray(body.updates) ? body.updates : null;
    if (!updates || updates.length > MAX_UPDATES) {
      return res.status(400).json({ error: `updates: an array of at most ${MAX_UPDATES}` });
    }
    const results = await push(user, ctx, updates);
    return res.status(200).json({ results });
  } catch (e) {
    return sendError(res, e);
  }
}
