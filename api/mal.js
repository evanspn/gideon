// Same-origin proxy to MyAnimeList's official API v2.
//
// The static app can't call api.myanimelist.net directly (no CORS), and the
// community Jikan mirror has multi-day outages — so the app prefers this
// proxy and falls back to Jikan only when this reports it isn't configured.
//
// Configure with a single Vercel env var: MAL_CLIENT_ID (create one at
// myanimelist.net → Preferences → API → "Create ID"; the app never sees it).
//
// GET /api/mal?path=<MAL v2 path + query>, e.g.
//   /api/mal?path=manga%3Fq%3Dberserk%26limit%3D18%26fields%3Dmean
// The path is allowlisted (read-only, public data only) so this can't be
// used as an open proxy.

const ALLOWED_PATHS = [
  /^anime\/\d+$/, // anime details (related_manga)
  /^manga\/\d+$/, // manga details (mean, picture, recommendations)
  /^manga$/, // search
  /^manga\/ranking$/, // browse rows
  /^users\/[A-Za-z0-9_-]{2,16}\/animelist$/,
  /^users\/[A-Za-z0-9_-]{2,16}\/mangalist$/,
];
// Requests made with the caller's own MyAnimeList connection instead of the
// app client id. The caller proves who they are with their gideon session
// (Authorization: Bearer <Supabase JWT>); the MAL token is the one stored
// server-side for that account (api/_lib/mallink.js) and never reaches the
// browser. Explicit method+path pairs — personal reads plus the single
// list-status write.
const USER_TOKEN_RULES = [
  { method: "GET", re: /^users\/@me$/ },
  { method: "GET", re: /^users\/@me\/animelist$/ },
  { method: "GET", re: /^users\/@me\/mangalist$/ },
  { method: "PATCH", re: /^manga\/\d+\/my_list_status$/ },
];
// The only fields the write may carry — everything else is dropped.
const WRITE_FIELDS = new Set(["status", "num_chapters_read"]);
const ALLOWED_PARAMS = new Set([
  "q", "limit", "offset", "fields", "status", "ranking_type", "nsfw", "sort",
]);

import { authUser, bearer, malFetch, sendError } from "./_lib/mallink.js";

export default async function handler(req, res) {
  res.setHeader("Content-Type", "application/json");
  const clientId = process.env.MAL_CLIENT_ID;
  if (!clientId) {
    // The app treats this as "proxy not configured" and falls back to Jikan.
    return res.status(503).json({ error: "proxy-unconfigured" });
  }

  const raw = String(req.query.path || "");
  const [pathname, query = ""] = raw.split("?");
  const personal = Boolean(bearer(req));
  if (personal) {
    // Personal responses must never enter the shared edge cache (the cache
    // key is the URL — headers don't partition it). Set before any branching
    // so no code path can forget it.
    res.setHeader("Cache-Control", "no-store");
  }

  const userRule = USER_TOKEN_RULES.some(
    (r) => r.method === req.method && r.re.test(pathname)
  );
  const publicOk = req.method === "GET" && ALLOWED_PATHS.some((re) => re.test(pathname));
  if (!publicOk && !userRule) {
    return res.status(req.method === "GET" ? 400 : 405).json({ error: "not allowed" });
  }
  if (userRule && !publicOk && !personal) {
    return res.status(401).json({ error: "sign in required" });
  }
  const params = new URLSearchParams();
  for (const [k, v] of new URLSearchParams(query)) {
    if (ALLOWED_PARAMS.has(k)) params.set(k, v);
  }

  const init = { method: req.method };
  // The one write: list-status updates, with a field allowlist so nothing
  // beyond status/num_chapters_read can ever be smuggled through.
  if (req.method === "PATCH") {
    const body = new URLSearchParams();
    for (const [k, v] of Object.entries(req.body || {})) {
      if (WRITE_FIELDS.has(k)) body.set(k, String(v));
    }
    if (![...body.keys()].length) return res.status(400).json({ error: "no writable fields" });
    init.headers = { "Content-Type": "application/x-www-form-urlencoded" };
    init.body = body;
  }

  let upstream;
  if (personal) {
    try {
      const user = await authUser(req);
      upstream = await malFetch(user, {}, `${pathname}?${params}`, init);
    } catch (e) {
      return sendError(res, e);
    }
  } else {
    try {
      upstream = await fetch(`https://api.myanimelist.net/v2/${pathname}?${params}`, {
        ...init,
        headers: { "X-MAL-CLIENT-ID": clientId },
        signal: AbortSignal.timeout(10_000),
      });
    } catch {
      return res.status(502).json({ error: "MyAnimeList didn't answer" });
    }
  }

  const body = await upstream.text();
  // Public catalog data (search/ranking/details) is safe to cache at the
  // edge; anything fetched for a signed-in user was already pinned no-store
  // above and must stay that way.
  if (!personal) {
    const cacheable = pathname === "manga" || pathname === "manga/ranking" || /^\w+\/\d+$/.test(pathname);
    res.setHeader(
      "Cache-Control",
      cacheable ? "s-maxage=3600, stale-while-revalidate=86400" : "no-store"
    );
  }
  // Pass MAL's status through (404 unknown user, 400 bad request, …) so the
  // app can tell an authoritative answer from an infrastructure failure.
  return res.status(upstream.status).send(body || "{}");
}
