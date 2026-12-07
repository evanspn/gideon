// A fake of everything the MAL endpoints talk to — Supabase Auth, the
// mal_links table behind row-level security, MyAnimeList's token endpoint
// and its API — installed as globalThis.fetch. No test reaches a real
// service. RLS is modelled the way migration 0008 declares it: every row
// operation is scoped to the user the request's JWT belongs to.

export function fakeBackend() {
  const b = {
    // JWT → user id (anything else is an invalid session).
    users: new Map([
      ["jwt-alice", "user-alice"],
      ["jwt-bob", "user-bob"],
    ]),
    // user id → mal_links row { sealed, username, updated_at }
    links: new Map(),
    // user id → mal_matches rows [{ series_key, mal_id, title, confidence, source }]
    matches: new Map(),
    // Set to make the mal_matches read fail.
    matchesDown: false,
    // user id → series_origins rows (written by devices).
    origins: new Map(),
    // MAL side: access token → MAL account; refresh token → MAL account.
    malAccess: new Map(),
    malRefresh: new Map(),
    // MAL account → Map(mal_id → { num_chapters_read, status, score }).
    lists: new Map(),
    // mal_id → num_chapters (the series' final count; 0 = ongoing).
    catalog: new Map(),
    // mal_id → MAL's alternative_titles ({ en, ja, synonyms }).
    altTitles: new Map(),
    calls: [],
    // Set to make MAL answer 429 for the next N API calls.
    rateLimitNext: 0,
    pageSize: 1000,
    seq: 0,
  };

  // Give a MAL account a valid access/refresh pair.
  b.grant = (account, access, refresh) => {
    b.malAccess.set(access, account);
    b.malRefresh.set(refresh, account);
    if (!b.lists.has(account)) b.lists.set(account, new Map());
  };

  const json = (status, body, headers = {}) =>
    new Response(JSON.stringify(body), {
      status,
      headers: { "content-type": "application/json", ...headers },
    });
  const jwtUser = (init) => {
    const h = init?.headers?.Authorization || init?.headers?.authorization || "";
    return b.users.get(h.replace(/^Bearer /, "")) || null;
  };

  globalThis.fetch = async (input, init = {}) => {
    const url = new URL(String(input));
    const method = init.method || "GET";
    b.calls.push({ method, url: url.toString(), init });

    // --- Supabase Auth ---
    if (url.pathname === "/auth/v1/user") {
      const user = jwtUser(init);
      return user ? json(200, { id: user }) : json(401, { msg: "invalid JWT" });
    }

    // --- PostgREST: mal_links under RLS ---
    if (url.pathname === "/rest/v1/mal_links") {
      const user = jwtUser(init);
      if (!user) return json(401, {});
      const row = b.links.get(user);
      if (method === "GET") return json(200, row ? [row] : []);
      if (method === "DELETE") {
        b.links.delete(user);
        return new Response(null, { status: 204 });
      }
      const body = JSON.parse(init.body);
      if (method === "POST") {
        // with check (auth.uid() = user_id)
        if (body.user_id !== user) return json(403, { message: "RLS" });
        b.links.set(user, {
          sealed: body.sealed,
          username: body.username,
          updated_at: `t${++b.seq}`,
        });
        return new Response(null, { status: 201 });
      }
      if (method === "PATCH") {
        const want = url.searchParams.get("updated_at")?.replace(/^eq\./, "");
        if (!row || row.updated_at !== want) return json(200, []);
        const next = { ...row, sealed: body.sealed, updated_at: `t${++b.seq}` };
        b.links.set(user, next);
        return json(200, [next]);
      }
    }

    // --- PostgREST: mal_matches under RLS (reads only, from the API) ---
    if (url.pathname === "/rest/v1/mal_matches") {
      const user = jwtUser(init);
      if (!user) return json(401, {});
      if (b.matchesDown) return json(503, { message: "unavailable" });
      if (method === "GET") return json(200, b.matches.get(user) || []);
    }

    // --- PostgREST: series_origins under RLS (reads only, from the API) ---
    if (url.pathname === "/rest/v1/series_origins") {
      const user = jwtUser(init);
      if (!user) return json(401, {});
      if (method === "GET") return json(200, b.origins.get(user) || []);
    }

    // --- MyAnimeList token endpoint ---
    if (url.hostname === "myanimelist.net" && url.pathname === "/v1/oauth2/token") {
      const p = new URLSearchParams(init.body.toString());
      if (p.get("client_secret") !== process.env.MAL_CLIENT_SECRET) return json(401, {});
      let account;
      if (p.get("grant_type") === "refresh_token") {
        account = b.malRefresh.get(p.get("refresh_token"));
        if (!account) return json(400, { error: "invalid_grant" });
        b.malRefresh.delete(p.get("refresh_token")); // rotation
      } else if (p.get("grant_type") === "authorization_code") {
        account = p.get("code") === "good-code" ? "mal-alice" : null;
        if (!account) return json(400, { error: "invalid_grant" });
      }
      const n = ++b.seq;
      b.grant(account, `at-${account}-${n}`, `rt-${account}-${n}`);
      return json(200, {
        access_token: `at-${account}-${n}`,
        refresh_token: `rt-${account}-${n}`,
        expires_in: 2678400,
      });
    }

    // --- MyAnimeList API ---
    if (url.hostname === "api.myanimelist.net") {
      if (b.rateLimitNext > 0) {
        b.rateLimitNext--;
        return json(429, { error: "too_many_requests" }, { "retry-after": "120" });
      }
      const h = init.headers?.Authorization || "";
      const account = b.malAccess.get(h.replace(/^Bearer /, ""));
      if (!account) return json(401, { error: "invalid_token" });
      const list = b.lists.get(account);
      const path = url.pathname.replace(/^\/v2\//, "");
      if (path === "users/@me") return json(200, { name: account });
      if (path === "users/@me/mangalist") {
        const offset = Number(url.searchParams.get("offset") || 0);
        const all = [...list.entries()];
        const page = all.slice(offset, offset + b.pageSize);
        return json(200, {
          data: page.map(([id, ls]) => ({
            node: {
              id,
              title: `Manga ${id}`,
              ...(b.catalog.has(id) ? { num_chapters: b.catalog.get(id) } : {}),
              main_picture: { medium: `https://cdn.myanimelist.net/images/manga/${id}.jpg` },
              ...(b.altTitles.has(id) ? { alternative_titles: b.altTitles.get(id) } : {}),
            },
            list_status: ls,
          })),
          paging: offset + b.pageSize < all.length ? { next: "more" } : {},
        });
      }
      let m = /^manga\/(\d+)$/.exec(path);
      if (m && method === "GET") {
        const id = Number(m[1]);
        if (!b.catalog.has(id)) return json(404, { error: "not_found" });
        return json(200, {
          id,
          num_chapters: b.catalog.get(id),
          ...(list.has(id) ? { my_list_status: list.get(id) } : {}),
        });
      }
      m = /^manga\/(\d+)\/my_list_status$/.exec(path);
      if (m && method === "PATCH") {
        const id = Number(m[1]);
        const p = new URLSearchParams(init.body.toString());
        const next = {
          ...(list.get(id) || { score: 0 }),
          num_chapters_read: Number(p.get("num_chapters_read")),
          status: p.get("status"),
        };
        list.set(id, next);
        return json(200, next);
      }
    }
    throw new Error(`fake backend: unexpected ${method} ${url}`);
  };
  return b;
}

/// A minimal Vercel-style req/res pair around `handler`.
export function runner(handler) {
  return (req) => {
    const res = {
      headers: {},
      statusCode: 200,
      body: null,
      setHeader(k, v) {
        this.headers[k.toLowerCase()] = v;
      },
      status(c) {
        this.statusCode = c;
        return this;
      },
      json(v) {
        this.body = v;
        return this;
      },
      send(v) {
        this.body = v;
        return this;
      },
    };
    return handler({ method: "GET", headers: {}, query: {}, body: undefined, ...req }, res).then(
      () => res
    );
  };
}

export const as = (jwt) => ({ authorization: `Bearer ${jwt}` });
