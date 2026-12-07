// OAuth helper for "Connect MyAnimeList": the only parts of the PKCE dance
// that can't run in the browser, because they involve MAL_CLIENT_SECRET.
//
//   GET  /api/mal-oauth?action=config    → { client_id }         (public)
//   POST /api/mal-oauth?action=token     { code, verifier }      → { linked, username }
//        (Authorization: Bearer <gideon session JWT>)
//
// The tokens never go back to the browser: they're stored, sealed, against
// the signed-in gideon account (api/_lib/mallink.js), which is how every
// device — Kobo, Mac, dashboard — syncs progress with the one connection.
// Refreshing happens server-side too, so there's no refresh action here.
//
// redirect_uri is pinned server-side to the registered value, so a stolen
// authorization code can't be redeemed against a different redirect.

import { authUser, MAL_API, malToken, saveLink, sendError } from "./_lib/mallink.js";

const REDIRECT_URI = "https://gideon-sync.vercel.app/";

// Best-effort per-instance rate limit on the exchange actions, so this
// endpoint can't be farmed as a free token-exchange oracle for our client
// credentials. Fluid Compute reuses instances, so this catches sustained
// abuse from one source even without shared state.
const RATE_WINDOW_MS = 60_000;
const RATE_MAX = 10;
const hitsByIp = new Map();
function rateLimited(ip) {
  const now = Date.now();
  const hits = (hitsByIp.get(ip) || []).filter((t) => now - t < RATE_WINDOW_MS);
  hits.push(now);
  hitsByIp.set(ip, hits);
  if (hitsByIp.size > 10_000) hitsByIp.clear(); // memory backstop
  return hits.length > RATE_MAX;
}

export default async function handler(req, res) {
  res.setHeader("Content-Type", "application/json");
  res.setHeader("Cache-Control", "no-store");
  const { MAL_CLIENT_ID, MAL_CLIENT_SECRET } = process.env;
  if (!MAL_CLIENT_ID || !MAL_CLIENT_SECRET) {
    return res.status(503).json({ error: "proxy-unconfigured" });
  }
  const action = String(req.query.action || "");

  if (action === "config") {
    // The client id is public by design (it ships in every MAL client app).
    return res.status(200).json({ client_id: MAL_CLIENT_ID, redirect_uri: REDIRECT_URI });
  }
  if (req.method !== "POST") {
    return res.status(405).json({ error: "POST only" });
  }
  const ip = String(req.headers["x-forwarded-for"] || "").split(",")[0].trim() || "unknown";
  if (rateLimited(ip)) {
    return res.status(429).json({ error: "slow down — try again in a minute" });
  }

  const body = req.body || {};
  if (action !== "token") {
    return res.status(400).json({ error: "unknown action" });
  }
  const verifier = String(body.verifier || "");
  // RFC 7636 bounds; anything shorter is a downgrade attempt or a bug.
  if (!body.code || verifier.length < 43 || verifier.length > 128) {
    return res.status(400).json({ error: "code and a 43-128 char verifier required" });
  }
  try {
    // Who the connection belongs to — before spending the one-time code.
    const user = await authUser(req);
    const tokens = await malToken({
      grant_type: "authorization_code",
      code: String(body.code),
      code_verifier: verifier,
      redirect_uri: REDIRECT_URI,
    });
    // Learn the MAL username for the UI (best-effort).
    const me = await fetch(`${MAL_API}users/@me`, {
      headers: { Authorization: `Bearer ${tokens.access_token}` },
      signal: AbortSignal.timeout(10_000),
    })
      .then((r) => (r.ok ? r.json() : null))
      .catch(() => null);
    const username = typeof me?.name === "string" ? me.name : null;
    await saveLink(user, tokens, username);
    return res.status(200).json({ linked: true, username });
  } catch (e) {
    return sendError(res, e);
  }
}
