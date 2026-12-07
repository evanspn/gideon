// Server-side custody of each gideon user's MyAnimeList connection.
//
// Why here and not on devices: MyAnimeList's refresh flow needs our client
// secret, and a refresh token is a long-lived key to someone's list. Keeping
// both server-side means a Kobo, the Mac app and the dashboard all reach MAL
// through the same connection with nothing but the user's gideon (Supabase)
// session — no MAL secret or refresh token ever lives on a device.
//
// Storage: one row per user in public.mal_links (migration 0008), read and
// written with the CALLER's own Supabase JWT, so row-level security — not
// this code — guarantees a request only ever touches its own user's link.
// The tokens in that row are sealed (AES-256-GCM, key derived from
// MAL_CLIENT_SECRET with HKDF), so even the user's own JWT reading the row
// back through the REST API gets ciphertext, never a usable token.
//
// Underscore directory: Vercel doesn't route files under api/_lib.

import { createCipheriv, createDecipheriv, hkdfSync, randomBytes } from "node:crypto";

// Public by design — the same project URL and publishable key the web app
// ships. RLS gates the data, not these.
export const SUPABASE_URL =
  process.env.GIDEON_SUPABASE_URL || "https://sqlkceqkdtmejhdoycsr.supabase.co";
export const SUPABASE_ANON_KEY =
  process.env.GIDEON_SUPABASE_ANON_KEY ||
  "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6InNxbGtjZXFrZHRtZWpoZG95Y3NyIiwicm9sZSI6ImFub24iLCJpYXQiOjE3ODMyOTE5MDAsImV4cCI6MjA5ODg2NzkwMH0.K8kXfcIihjw0Mz5qm1hW7nXHcymhN-yMLrV6CaLU1eo";

const MAL_TOKEN_URL = "https://myanimelist.net/v1/oauth2/token";
export const MAL_API = "https://api.myanimelist.net/v2/";
const TIMEOUT_MS = 10_000;

export class HttpError extends Error {
  constructor(status, message, extra = {}) {
    super(message);
    this.status = status;
    Object.assign(this, extra);
  }
}

// --- who is calling -----------------------------------------------------------

/// The bearer token from the request, or null.
export function bearer(req) {
  const h = String(req.headers?.authorization || req.headers?.Authorization || "");
  const m = /^Bearer\s+(\S+)$/i.exec(h);
  return m ? m[1] : null;
}

/// Verify the caller's Supabase JWT with Supabase Auth itself (signature,
/// expiry, revocation — nothing is decoded and trusted locally). Returns
/// { id, jwt } or throws 401.
export async function authUser(req) {
  const jwt = bearer(req);
  if (!jwt) throw new HttpError(401, "sign in to gideon first");
  let res;
  try {
    res = await fetch(`${SUPABASE_URL}/auth/v1/user`, {
      headers: { apikey: SUPABASE_ANON_KEY, Authorization: `Bearer ${jwt}` },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch {
    throw new HttpError(502, "couldn't reach gideon sign-in");
  }
  if (res.status >= 500) throw new HttpError(502, "couldn't reach gideon sign-in");
  const user = res.ok ? await res.json().catch(() => null) : null;
  if (!user?.id) throw new HttpError(401, "gideon session expired");
  return { id: user.id, jwt };
}

// --- sealing ----------------------------------------------------------------------

function key() {
  const secret = process.env.MAL_CLIENT_SECRET;
  if (!secret) throw new HttpError(503, "proxy-unconfigured");
  return Buffer.from(hkdfSync("sha256", secret, "gideon", "mal_links v1", 32));
}

export function seal(tokens, userId) {
  const iv = randomBytes(12);
  const c = createCipheriv("aes-256-gcm", key(), iv);
  // Bind the ciphertext to its owner: a sealed blob copied into another
  // user's row won't open there.
  c.setAAD(Buffer.from(String(userId)));
  const body = Buffer.concat([c.update(JSON.stringify(tokens), "utf8"), c.final()]);
  return `v1.${Buffer.concat([iv, c.getAuthTag(), body]).toString("base64")}`;
}

export function unseal(sealed, userId) {
  try {
    const raw = Buffer.from(String(sealed).replace(/^v1\./, ""), "base64");
    const d = createDecipheriv("aes-256-gcm", key(), raw.subarray(0, 12));
    d.setAAD(Buffer.from(String(userId)));
    d.setAuthTag(raw.subarray(12, 28));
    const out = Buffer.concat([d.update(raw.subarray(28)), d.final()]).toString("utf8");
    return JSON.parse(out);
  } catch {
    return null;
  }
}

// --- the mal_links row, through the caller's JWT ---------------------------------

function rest(user, path, init = {}) {
  return fetch(`${SUPABASE_URL}/rest/v1/${path}`, {
    ...init,
    headers: {
      apikey: SUPABASE_ANON_KEY,
      Authorization: `Bearer ${user.jwt}`,
      "Content-Type": "application/json",
      ...(init.headers || {}),
    },
    signal: AbortSignal.timeout(TIMEOUT_MS),
  });
}

/// The caller's link: { tokens, username, updated_at } or null.
export async function loadLink(user) {
  const res = await rest(user, "mal_links?select=sealed,username,updated_at&limit=1");
  if (!res.ok) throw new HttpError(502, "couldn't read the MyAnimeList connection");
  const rows = await res.json().catch(() => []);
  const row = rows[0];
  if (!row) return null;
  const tokens = unseal(row.sealed, user.id);
  if (!tokens?.access_token) return null;
  return { tokens, username: row.username || null, updated_at: row.updated_at };
}

/// Store (or replace) the caller's link.
export async function saveLink(user, tokens, username) {
  const res = await rest(user, "mal_links?on_conflict=user_id", {
    method: "POST",
    headers: { Prefer: "resolution=merge-duplicates,return=minimal" },
    body: JSON.stringify({
      user_id: user.id,
      sealed: seal(tokens, user.id),
      username: username || null,
      updated_at: new Date().toISOString(),
    }),
  });
  if (!res.ok) throw new HttpError(502, "couldn't save the MyAnimeList connection");
}

/// Replace the tokens only if nobody else did since `prev` was read — two
/// devices refreshing at once must not both rotate the pair. Returns
/// whether this write won.
async function swapLink(user, prev, tokens) {
  const res = await rest(
    user,
    `mal_links?updated_at=eq.${encodeURIComponent(prev.updated_at)}`,
    {
      method: "PATCH",
      headers: { Prefer: "return=representation" },
      body: JSON.stringify({
        sealed: seal(tokens, user.id),
        updated_at: new Date().toISOString(),
      }),
    }
  );
  if (!res.ok) return false;
  const rows = await res.json().catch(() => []);
  return rows.length > 0;
}

export async function deleteLink(user) {
  const res = await rest(user, "mal_links", { method: "DELETE" });
  if (!res.ok) throw new HttpError(502, "couldn't remove the MyAnimeList connection");
}

/// The caller's series → MAL entry matches (mal_matches, migration 0008),
/// as the device contract: [{ series, mal_id, source, confidence }].
/// mal_id null = the reader said the series isn't on MyAnimeList. Throws
/// on a failed read; the caller decides whether that matters.
export async function loadMatches(user) {
  const res = await rest(user, "mal_matches?select=series_key,mal_id,source,confidence&order=series_key.asc");
  if (!res.ok) throw new HttpError(502, "couldn't read MyAnimeList matches");
  const rows = await res.json().catch(() => null);
  if (!Array.isArray(rows)) throw new HttpError(502, "couldn't read MyAnimeList matches");
  return rows
    .filter((r) => typeof r?.series_key === "string" && r.series_key)
    .map((r) => ({
      series: r.series_key,
      mal_id: Number.isInteger(r.mal_id) && r.mal_id > 0 ? r.mal_id : null,
      source: r.source === "user" ? "user" : "auto",
      confidence: typeof r.confidence === "number" ? r.confidence : null,
    }));
}

/// Where the caller's devices downloaded each series from (series_origins,
/// migration 0008; devices write it with their own JWT), as the device
/// contract: [{ series, mal_id, source_id, source_name, manga_id,
/// manga_title, cover_url }]. Throws on a failed read.
export async function loadOrigins(user) {
  const res = await rest(
    user,
    "series_origins?select=series_key,mal_id,source_id,source_name,manga_id,manga_title,cover_url&order=series_key.asc"
  );
  if (!res.ok) throw new HttpError(502, "couldn't read series origins");
  const rows = await res.json().catch(() => null);
  if (!Array.isArray(rows)) throw new HttpError(502, "couldn't read series origins");
  const str = (v) => (typeof v === "string" ? v : "");
  return rows
    .filter((r) => str(r?.series_key) && str(r?.source_id) && str(r?.manga_id))
    .map((r) => ({
      series: r.series_key,
      mal_id: Number.isInteger(r.mal_id) && r.mal_id > 0 ? r.mal_id : null,
      source_id: r.source_id,
      source_name: str(r.source_name),
      manga_id: r.manga_id,
      manga_title: str(r.manga_title),
      cover_url: str(r.cover_url) || null,
    }));
}

// --- MAL tokens ---------------------------------------------------------------------

/// Exchange a grant at MAL's token endpoint. Returns the stored token shape.
export async function malToken(params) {
  const { MAL_CLIENT_ID, MAL_CLIENT_SECRET } = process.env;
  if (!MAL_CLIENT_ID || !MAL_CLIENT_SECRET) throw new HttpError(503, "proxy-unconfigured");
  let res;
  try {
    res = await fetch(MAL_TOKEN_URL, {
      method: "POST",
      body: new URLSearchParams({
        client_id: MAL_CLIENT_ID,
        client_secret: MAL_CLIENT_SECRET,
        ...params,
      }),
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch {
    throw new HttpError(502, "MyAnimeList didn't answer");
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok || !data.access_token) {
    throw new HttpError(res.status >= 500 ? 502 : res.status || 502, data.error || "token exchange failed", {
      grant: res.status === 400 || res.status === 401,
    });
  }
  return {
    access_token: data.access_token,
    refresh_token: data.refresh_token,
    expires_at: Math.floor(Date.now() / 1000) + (data.expires_in || 3600),
  };
}

/// Refresh the caller's tokens (single-winner, see swapLink). Returns the
/// link to use next, or throws 409 not-linked when MAL has revoked it.
async function refreshLink(user, link) {
  try {
    const tokens = await malToken({
      grant_type: "refresh_token",
      refresh_token: link.tokens.refresh_token,
    });
    if (await swapLink(user, link, tokens)) return { ...link, tokens };
  } catch (e) {
    if (!e.grant) throw e;
  }
  // Lost the race, or the grant was refused: another device may have just
  // rotated the pair — use whatever is stored now if it's newer.
  const latest = await loadLink(user);
  if (latest && latest.updated_at !== link.updated_at) return latest;
  throw new HttpError(409, "not-linked", { linked: false });
}

/// A MAL API call with the caller's stored connection. Refreshes near
/// expiry, and once more on a 401. Returns the raw Response (status passed
/// through for the caller to judge); `ctx.link` tracks refreshes across
/// calls in one request.
export async function malFetch(user, ctx, path, init = {}) {
  if (!ctx.link) {
    ctx.link = await loadLink(user);
    if (!ctx.link) throw new HttpError(409, "not-linked", { linked: false });
  }
  if ((ctx.link.tokens.expires_at || 0) - 300 < Math.floor(Date.now() / 1000)) {
    ctx.link = await refreshLink(user, ctx.link);
  }
  const call = () =>
    fetch(`${MAL_API}${path}`, {
      ...init,
      headers: { ...(init.headers || {}), Authorization: `Bearer ${ctx.link.tokens.access_token}` },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  let res;
  try {
    res = await call();
    if (res.status === 401) {
      ctx.link = await refreshLink(user, ctx.link);
      res = await call();
    }
  } catch (e) {
    if (e instanceof HttpError) throw e;
    throw new HttpError(502, "MyAnimeList didn't answer");
  }
  return res;
}

/// Send an HttpError (or anything) as JSON. Messages are ours, never a
/// token or an upstream body.
export function sendError(res, e) {
  const status = e instanceof HttpError ? e.status : 500;
  const body = { error: e instanceof HttpError ? e.message : "internal error" };
  if (e?.linked === false) body.linked = false;
  if (e?.retryAfter) res.setHeader("Retry-After", String(e.retryAfter));
  return res.status(status).json(body);
}
