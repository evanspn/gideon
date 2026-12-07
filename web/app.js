// gideon web — reading-progress dashboard.
//
// Signs in with email + password (Supabase Auth — the same account the Kobo
// signs into) and shows the `reading_progress` rows the device syncs, newest
// first. Set the account up here once (Create account), then sign in with the
// same email + password on your Kobo. It reads and never writes, so it can't
// rewind your place — the device is the writer.
//
// Self-contained: talks to Supabase's REST/Auth endpoints with plain fetch (no
// SDK, no CDN). The anon key is public by design — row-level security
// (auth.uid()), not the key, is what scopes every row to its owner.

import { matchSeries, parseSeries, pickBest, searchPath } from "./malmatch.js";

const SUPABASE_URL = "https://sqlkceqkdtmejhdoycsr.supabase.co";
const SUPABASE_ANON_KEY =
  "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6InNxbGtjZXFrZHRtZWpoZG95Y3NyIiwicm9sZSI6ImFub24iLCJpYXQiOjE3ODMyOTE5MDAsImV4cCI6MjA5ODg2NzkwMH0.K8kXfcIihjw0Mz5qm1hW7nXHcymhN-yMLrV6CaLU1eo";
const SESSION_KEY = "gideon.session";

const app = document.getElementById("app");

// --- tiny Supabase client (auth + one read) -------------------------------

function loadSession() {
  try {
    return JSON.parse(localStorage.getItem(SESSION_KEY));
  } catch {
    return null;
  }
}
function saveSession(s) {
  localStorage.setItem(SESSION_KEY, JSON.stringify(s));
}
function clearSession() {
  localStorage.removeItem(SESSION_KEY);
}

function sessionFrom(data, email) {
  return {
    access_token: data.access_token,
    refresh_token: data.refresh_token,
    email: data.user?.email || email,
    user_id: data.user?.id || null,
    expires_at: Math.floor(Date.now() / 1000) + (data.expires_in || 3600),
  };
}

// The signed-in user's id: stored at sign-in, else read out of the access
// token's `sub` claim (sessions saved before user_id existed). Uploads live
// under "<user id>/…" in storage, and the bucket's policies compare that
// first path segment with auth.uid() — so this has to be the real one.
function sessionUserId(session = state.session) {
  if (session?.user_id) return session.user_id;
  try {
    const payload = session.access_token.split(".")[1];
    const json = atob(payload.replace(/-/g, "+").replace(/_/g, "/"));
    return JSON.parse(json).sub || null;
  } catch {
    return null;
  }
}

async function authPost(path, body) {
  const res = await fetch(`${SUPABASE_URL}/auth/v1/${path}`, {
    method: "POST",
    headers: { apikey: SUPABASE_ANON_KEY, "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data.error_description || data.msg || data.message || `Error ${res.status}`);
  }
  return data;
}

async function signIn(email, password) {
  const data = await authPost("token?grant_type=password", { email, password });
  saveSession(sessionFrom(data, email));
  return loadSession();
}

async function signUp(email, password) {
  const data = await authPost("signup", { email, password });
  // With auto-confirm, signup returns a session directly; otherwise fall back
  // to a normal sign-in with the same credentials.
  if (data.access_token) {
    saveSession(sessionFrom(data, email));
    return loadSession();
  }
  return signIn(email, password);
}

async function refreshSession(session) {
  const data = await authPost("token?grant_type=refresh_token", {
    refresh_token: session.refresh_token,
  });
  const next = sessionFrom(data, session.email);
  saveSession(next);
  // Supabase rotates refresh tokens, so the in-memory session must follow the
  // stored one — a later call retrying with the stale token would sign out.
  if (state.session) state.session = next;
  return next;
}

// Authenticated REST call with one transparent refresh-retry on 401, so a tab
// that sat open past the ~1h access-token lifetime keeps working (this was why
// "Send to Kobo" silently did nothing on a stale tab). Throws on any other
// non-2xx status; callers decide whether that's fatal or decor.
async function authedFetch(path, opts = {}, retry = true) {
  const session = state.session;
  const res = await fetch(`${SUPABASE_URL}/rest/v1/${path}`, {
    ...opts,
    headers: {
      apikey: SUPABASE_ANON_KEY,
      Authorization: `Bearer ${session.access_token}`,
      ...(opts.headers || {}),
    },
  });
  if (res.status === 401 && retry && session.refresh_token) {
    const next = await refreshSession(session).catch(() => null);
    if (next) return authedFetch(path, opts, false);
  }
  return res;
}

async function fetchProgress(session, retry = true, withStartedAt = true) {
  // started_at (migration 0004) powers the per-series insights; fall back to
  // the original column set if the migration hasn't been applied yet.
  const cols = withStartedAt
    ? "chapter_key,current_page,total_pages,updated_at,started_at"
    : "chapter_key,current_page,total_pages,updated_at";
  const url = `${SUPABASE_URL}/rest/v1/reading_progress?select=${cols}&order=updated_at.desc`;
  const res = await fetch(url, {
    headers: { apikey: SUPABASE_ANON_KEY, Authorization: `Bearer ${session.access_token}` },
  });
  if (res.status === 401 && retry && session.refresh_token) {
    const next = await refreshSession(session).catch(() => null);
    if (next) return fetchProgress(next, false, withStartedAt);
  }
  if (!res.ok && withStartedAt) return fetchProgress(session, retry, false);
  if (!res.ok) throw new Error(`Couldn't load progress (${res.status})`);
  return res.json();
}

// Where gideon's book reader left off in each EPUB (migration 0007), newest
// first. [] on any failure, including a project without the table.
async function fetchBookPlaces() {
  const res = await authedFetch(
    "book_places?select=book_key,chapter,block,line,chapters,title,author,updated_at&order=updated_at.desc"
  );
  if (!res.ok) return [];
  const rows = await res.json().catch(() => []);
  return Array.isArray(rows) ? rows : [];
}

// Every published chapter-page row at once, for the library's cover art: a
// series' cover is the first page of its first chapter that the device has
// published page URLs for. One request; [] on any failure (covers are decor).
async function fetchAllChapterPages() {
  const res = await authedFetch("chapter_pages?select=chapter_key,page_urls");
  if (!res.ok) return [];
  return res.json().catch(() => []);
}

// Publish reading progress from the web. Furthest-page-wins server-side, so it
// can never rewind the Kobo. Best-effort (never blocks the reader).
function upsertProgress(session, chapterKey, currentPage, totalPages) {
  return authedFetch("rpc/upsert_progress", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      p_chapter_key: chapterKey,
      p_current_page: currentPage,
      p_total_pages: totalPages,
    }),
  }).catch(() => {});
}

// The page image URLs the device published for a chapter (or [] if it hasn't
// been resolved for the web yet).
async function fetchChapterPages(session, chapterKey) {
  const res = await authedFetch(
    `chapter_pages?chapter_key=eq.${encodeURIComponent(chapterKey)}&select=page_urls`
  );
  if (!res.ok) return [];
  const rows = await res.json();
  return rows[0]?.page_urls ?? [];
}

// Remove every synced row for a series (reading progress + published pages).
// Row-level security already scopes deletes to the signed-in user, so this
// needs no backend change. The device is untouched — only the synced copy
// goes, which is exactly what clearing stale rows from an old library needs.
async function deleteSeries(session, series) {
  const filters = [
    `chapter_key=eq.${encodeURIComponent(series)}`, // a loose root chapter
    `chapter_key=like.${encodeURIComponent(series + "/*")}`, // series/…
  ];
  for (const table of ["reading_progress", "chapter_pages"]) {
    for (const filter of filters) {
      await authedFetch(`${table}?${filter}`, { method: "DELETE" }).catch(() => {});
    }
  }
}

// --- "Send to Kobo" queue -------------------------------------------------
//
// The web can't run the Kobo's source search, so we just enqueue a title; the
// device searches for it on its next sync and offers the results to add. All
// three calls go straight through PostgREST under row-level security (user_id
// defaults to auth.uid() on insert).

async function fetchSends() {
  // Pending AND failed: a file the device refused stays listed with its
  // reason until the sender dismisses it — the row vanishing is not feedback.
  const res = await authedFetch(
    "send_queue?status=in.(pending,failed)&select=id,title,cover_url,created_at,kind,file_path,file_size,status,error&order=created_at.desc"
  );
  if (!res.ok) return [];
  return res.json();
}

// Authenticated call against the uploads bucket, with the same one-shot
// refresh-retry as authedFetch. `objectPath` is "<user id>/<random>/<name>".
async function authedStorage(objectPath, opts = {}, retry = true) {
  const session = state.session;
  const encoded = objectPath.split("/").map(encodeURIComponent).join("/");
  const res = await fetch(`${SUPABASE_URL}/storage/v1/object/${UPLOADS_BUCKET}/${encoded}`, {
    ...opts,
    headers: {
      apikey: SUPABASE_ANON_KEY,
      Authorization: `Bearer ${session.access_token}`,
      ...(opts.headers || {}),
    },
  });
  if (res.status === 401 && retry && session.refresh_token) {
    const next = await refreshSession(session).catch(() => null);
    if (next) return authedStorage(objectPath, opts, false);
  }
  return res;
}

const UPLOADS_BUCKET = "kobo-uploads";
const UPLOAD_MAX_BYTES = 50 * 1024 * 1024;

// What the phone checks before uploading. The device checks the bytes again
// (and more deeply — it opens the ZIP); this is so the common mistakes fail in
// a second on the phone instead of after a 40 MB upload and a sync.
const UPLOAD_KINDS = {
  epub: { magic: [0x50, 0x4b, 0x03, 0x04], what: "an EPUB" },
  cbz: { magic: [0x50, 0x4b, 0x03, 0x04], what: "a comic archive" },
  pdf: { magic: [0x25, 0x50, 0x44, 0x46, 0x2d], what: "a PDF" },
};

async function validateUpload(file) {
  const ext = (file.name.split(".").pop() || "").toLowerCase();
  const kind = UPLOAD_KINDS[ext];
  if (!kind) throw new Error("Only .epub, .pdf and .cbz files can be sent.");
  if (file.size === 0) throw new Error("That file is empty.");
  if (file.size > UPLOAD_MAX_BYTES) {
    throw new Error(`That file is ${Math.round(file.size / 1048576)} MB; the limit is 50 MB.`);
  }
  const head = new Uint8Array(await file.slice(0, 8).arrayBuffer());
  const looksLike = (magic) => magic.every((b, i) => head[i] === b);
  if (!looksLike(kind.magic)) {
    const actually = looksLike(UPLOAD_KINDS.pdf.magic)
      ? "a PDF"
      : looksLike(UPLOAD_KINDS.epub.magic)
        ? "a ZIP (EPUB or CBZ)"
        : "something else";
    throw new Error(`That's named .${ext} but it isn't ${kind.what} — it looks like ${actually}.`);
  }
  // A ZIP ends with an end-of-central-directory record (PK\x05\x06, within
  // the last 64 KB + 22 bytes). Without it the file is damaged or was never
  // fully downloaded to this phone — and the Kobo would refuse it after a
  // whole upload and a sync. Say so here, in a second.
  if (ext !== "pdf" && !(await hasZipEnd(file))) {
    throw new Error(
      `That ${kind.what} is damaged or incomplete (no end-of-archive record) — it won't open anywhere. Re-download it on this phone and try again.`
    );
  }
  return ext;
}

async function hasZipEnd(file) {
  const tailLen = Math.min(file.size, 65557 + 22);
  const tail = new Uint8Array(await file.slice(file.size - tailLen, file.size).arrayBuffer());
  for (let i = tail.length - 22; i >= 0; i--) {
    if (tail[i] === 0x50 && tail[i + 1] === 0x4b && tail[i + 2] === 0x05 && tail[i + 3] === 0x06) return true;
  }
  return false;
}

// Storage object keys are not file names: Supabase rejects anything outside
// ASCII letters, digits and a short list of punctuation ("Invalid key"), and
// an ebook's file name from the wild has em dashes, curly quotes and worse.
// The key is an ASCII slug of the name, kept short; the REAL name travels in
// the queue row's title, which is what the Kobo names the file from.
function storageSafeName(name) {
  const dot = name.lastIndexOf(".");
  const ext = dot > 0 ? name.slice(dot + 1).toLowerCase().replace(/[^a-z0-9]/g, "") : "";
  let stem = (dot > 0 ? name.slice(0, dot) : name)
    .normalize("NFKD")
    .replace(/[^\x20-\x7e]/g, "")
    .replace(/[^A-Za-z0-9._-]+/g, "_")
    .replace(/_{2,}/g, "_")
    .replace(/^[._-]+|[._-]+$/g, "");
  if (!stem) stem = "file";
  stem = stem.slice(0, 100);
  return ext ? `${stem}.${ext}` : stem;
}

// Upload a file and queue it for the Kobo. The object goes up first; if the
// queue row then fails, the object is removed so nothing is left paying for
// storage with no row pointing at it.
async function enqueueFile(file) {
  await validateUpload(file);
  const uid = sessionUserId() || "me";
  const objectPath = `${uid}/${crypto.randomUUID()}/${storageSafeName(file.name)}`;
  const up = await authedStorage(objectPath, {
    method: "POST",
    headers: { "Content-Type": file.type || "application/octet-stream", "x-upsert": "false" },
    body: file,
  });
  if (!up.ok) {
    const detail = await up.json().catch(() => ({}));
    throw new Error(
      up.status === 401
        ? "Session expired — sign in again"
        : `Couldn't upload (${detail.message || detail.error || up.status})`
    );
  }
  // Trust, but verify: ask storage how big the object it holds is. A phone
  // that hands the browser a file it hasn't finished fetching (iCloud, a
  // sync folder) uploads a stub, and the Kobo would be the first to notice.
  const stored = await authedStorage(objectPath, { method: "HEAD" }).catch(() => null);
  const storedLen = stored && stored.ok ? Number(stored.headers.get("content-length")) : NaN;
  if (Number.isFinite(storedLen) && storedLen !== file.size) {
    authedStorage(objectPath, { method: "DELETE" }).catch(() => {});
    throw new Error(
      `The upload was cut short (${fmtBytes(storedLen)} of ${fmtBytes(file.size)} arrived). Make sure the file is fully downloaded to this phone, then try again.`
    );
  }
  const res = await authedFetch("send_queue", {
    method: "POST",
    headers: { "Content-Type": "application/json", Prefer: "return=representation" },
    body: JSON.stringify({ title: file.name, kind: "file", file_path: objectPath, file_size: file.size }),
  });
  if (!res.ok) {
    authedStorage(objectPath, { method: "DELETE" }).catch(() => {});
    throw new Error(res.status === 401 ? "Session expired — sign in again" : `Couldn't queue the file (${res.status})`);
  }
  return res.json();
}

const fmtBytes = (n) =>
  n == null ? "" : n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`;

// --- Book catalogues (OPDS) ---------------------------------------------------
//
// Typed once on the phone, synced to the Kobo: the device merges these with
// its own list (Project Gutenberg out of the box). A Calibre content server
// speaks OPDS at /opds, which is the whole reason this exists.

async function fetchCatalogs() {
  const res = await authedFetch("book_catalogs?select=id,name,url,created_at&order=created_at.asc");
  if (!res.ok) return [];
  return res.json();
}
async function addCatalog(name, url) {
  const res = await authedFetch("book_catalogs", {
    method: "POST",
    headers: { "Content-Type": "application/json", Prefer: "return=representation" },
    body: JSON.stringify({ name, url }),
  });
  if (!res.ok) {
    if (res.status === 409) throw new Error("That catalogue is already in the list.");
    throw new Error(res.status === 401 ? "Session expired — sign in again" : `Couldn't add it (${res.status})`);
  }
  return res.json();
}
async function deleteCatalog(id) {
  return authedFetch(`book_catalogs?id=eq.${encodeURIComponent(id)}`, { method: "DELETE" });
}

// Normalise what someone types for a catalogue: a bare host gets http://, a
// Calibre server address without /opds gets it (that IS its OPDS root).
function normalizeCatalogUrl(raw) {
  let s = raw.trim();
  if (!s) return null;
  if (!/^https?:\/\//i.test(s)) s = `http://${s}`;
  let u;
  try {
    u = new URL(s);
  } catch {
    return null;
  }
  if (u.pathname === "/" || u.pathname === "") u.pathname = "/opds";
  return u.toString();
}

function catalogPanelHtml(catalogs) {
  const host = (u) => {
    try {
      return new URL(u).host;
    } catch {
      return u;
    }
  };
  const list = catalogs.length
    ? `<div class="list" style="margin-top:12px">${catalogs
        .map(
          (c) => `
        <div class="srow" data-testid="catalog-item">
          <span class="t ell"><b>${esc(c.name || host(c.url))}</b> <span class="muted">${esc(c.url)}</span></span>
          <button class="ico" data-id="${esc(c.id)}" data-testid="catalog-remove" aria-label="Remove ${esc(c.name || host(c.url))}">${icon("close")}</button>
        </div>`
        )
        .join("")}</div>`
    : `<p class="hint">Add a book catalogue and it appears under Books on your Kobo. A Calibre content server's address works as-is (its OPDS feed is at /opds). Project Gutenberg is there already.</p>`;
  return `<section class="sec" id="catalogues" data-testid="catalog-panel">
    ${shHtml("Book catalogues", catalogs.length ? String(catalogs.length) : "")}
    <form class="form" id="catalog-form">
      <div class="inline">
        <input class="input narrow" type="text" id="catalog-name" data-testid="catalog-name" placeholder="Name (e.g. Home)" aria-label="Catalogue name" maxlength="120" autocomplete="off" />
        <input class="input" type="text" id="catalog-url" data-testid="catalog-url" placeholder="http://calibre.local:8080" aria-label="Catalogue address" maxlength="2048" autocomplete="off" inputmode="url" />
        <button class="btn acc" type="submit" data-testid="catalog-add">Add</button>
      </div>
      <div class="note err" id="catalog-note" data-testid="catalog-note" role="status"></div>
    </form>
    ${list}
  </section>`;
}

async function enqueueSend(title, coverUrl) {
  const res = await authedFetch("send_queue", {
    method: "POST",
    headers: { "Content-Type": "application/json", Prefer: "return=representation" },
    body: JSON.stringify(coverUrl ? { title, cover_url: coverUrl } : { title }),
  });
  if (!res.ok) {
    throw new Error(res.status === 401 ? "Session expired — sign in again" : `Couldn't send (${res.status})`);
  }
  return res.json();
}
async function deleteSend(id) {
  return authedFetch(`send_queue?id=eq.${encodeURIComponent(id)}`, { method: "DELETE" });
}

// --- Discover: manga recommendations from your MyAnimeList -----------------
//
// A connected account (or any public MAL username) yields two kinds of picks,
// each with a one-tap "Send to Kobo" into the existing send_queue:
//
//   1. "Read the source" — the source manga of the anime they rated highest.
//   2. "More like what you love" — community recommendations seeded from
//      those source manga AND from the manga they've already read, so a
//      reader with no anime list still gets real suggestions.
//
// All data is first-party MyAnimeList through the same-origin serverless
// proxy (api/mal.js). MAL can still have a bad day, so every step degrades
// to a clear, retryable error state instead of a spinner that never ends.

// How many top-rated anime / read manga seed the recommendations, and how
// many cards we show per section — a phone screen only fits so much.
const REC_SEEDS = 8;
const REC_READ_SEEDS = 6;
const REC_MAX_PER_SECTION = 12;

// Titles compare loosely across MAL/library dirs ("Frieren: Beyond
// Journey's End" vs "Frieren_ Beyond Journey's End").
function normTitle(s) {
  return String(s).toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// One recommendation card everywhere: { title, cover, score (0-100 community
// score or null), reason }.

// -- MAL official API via the same-origin proxy (api/mal.js) --

async function malGet(path) {
  const res = await fetch(`api/mal?path=${encodeURIComponent(path)}`);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const unconfigured = data.error === "proxy-unconfigured";
    throw Object.assign(
      new Error(
        unconfigured
          ? "MyAnimeList isn't configured for this site yet."
          : data.message || data.error || `MyAnimeList error (${res.status})`
      ),
      { status: res.status, unconfigured }
    );
  }
  return data;
}

// --- "Connect MyAnimeList" (per-user OAuth) ---------------------------------
//
// One tap connects the reader's own MAL account: the browser runs the PKCE
// dance against MAL's authorize page, and /api/mal-oauth (which holds the
// client secret) exchanges the code and keeps the tokens server-side against
// the signed-in gideon account — the same connection the Kobo and the Mac
// app sync reading progress through. The browser keeps only a marker
// ({ linked, username }), scoped to the gideon account so a shared browser
// never shows one user's connection to another.

const MAL_PKCE_KEY = "gideon.mal.pkce";

const malKeyFor = (email) => `gideon.mal.${email || "anon"}`;
function malKey() {
  return malKeyFor(state.session?.email || loadSession()?.email);
}
function malConn() {
  try {
    return JSON.parse(localStorage.getItem(malKey()));
  } catch {
    return null;
  }
}
function saveMalConn(c) {
  localStorage.setItem(malKey(), JSON.stringify(c));
}
function clearMalConn() {
  localStorage.removeItem(malKey());
}

function randToken(bytes) {
  const a = new Uint8Array(bytes);
  crypto.getRandomValues(a);
  return btoa(String.fromCharCode(...a)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function startMalConnect() {
  const res = await fetch("api/mal-oauth?action=config").catch(() => null);
  const cfg = res?.ok ? await res.json().catch(() => null) : null;
  if (!cfg?.client_id) {
    throw new Error("MyAnimeList connection isn't configured on this deployment.");
  }
  const verifier = randToken(64); // 86 chars — valid PKCE (43–128)
  const pkceState = randToken(16);
  // localStorage, not sessionStorage: phone OAuth round-trips can come back
  // in a new tab or from an in-app browser, which drops sessionStorage. A
  // 15-minute expiry keeps abandoned attempts from lingering. The record
  // carries WHO started the dance, so the returning tokens land under that
  // account even if the gideon session is gone by then — never under a
  // shared anonymous key another user could inherit.
  localStorage.setItem(
    MAL_PKCE_KEY,
    JSON.stringify({
      verifier,
      state: pkceState,
      at: Date.now(),
      email: state.session?.email || loadSession()?.email || null,
    })
  );
  const u = new URL("https://myanimelist.net/v1/oauth2/authorize");
  u.search = new URLSearchParams({
    response_type: "code",
    client_id: cfg.client_id,
    // MyAnimeList implements PKCE with the `plain` method ONLY — it has no
    // S256 support, and sending a hashed challenge makes every exchange fail
    // with invalid_grant. So the challenge IS the verifier here. Do not
    // "harden" this to S256 without checking MAL's API first; the per-attempt
    // random verifier + state check are what protect the flow.
    code_challenge: verifier,
    code_challenge_method: "plain",
    state: pkceState,
    redirect_uri: cfg.redirect_uri,
  });
  location.href = u;
}

// Completes the dance when MAL redirects back with ?code and our state.
// Returns true if this load was an OAuth return (ours), false otherwise.
async function finishMalConnect() {
  const q = new URLSearchParams(location.search);
  const code = q.get("code");
  const returnedState = q.get("state");
  // Our authorize URL always carries state; a bare ?code from some unrelated
  // link is not ours — leave the URL and everything else alone.
  if (!code || !returnedState) return false;
  let pending = null;
  try {
    pending = JSON.parse(localStorage.getItem(MAL_PKCE_KEY));
  } catch {}
  localStorage.removeItem(MAL_PKCE_KEY);
  // Scrub only our own params, and preserve the fragment — a Supabase
  // recovery link's #access_token rides in the hash and is adopted by the
  // next boot step; wiping it here would burn the reset link.
  const scrub = () => {
    q.delete("code");
    q.delete("state");
    const qs = q.toString();
    history.replaceState(null, "", location.pathname + (qs ? `?${qs}` : "") + location.hash);
  };
  scrub();
  // An already-connected browser seeing a code again is a replay (Back
  // button, history revisit, second tab) — the connected panel already says
  // everything; an error telling them to "tap Connect" would be wrong and
  // impossible (that button doesn't render while connected).
  if (malConn()) return true;
  state.tab = "discover";
  if (!pending) {
    // The dance started in a different browser than it finished in (phones
    // hop between in-app browsers and Safari) — the code is useless without
    // the verifier held over there. Never leave this silent: say what
    // happened and what one tap fixes it.
    state.malError =
      "Almost connected — that sign-in finished in a different browser than it started in. Tap Connect once more, right here.";
    return true;
  }
  if (returnedState !== pending.state || Date.now() - pending.at > 15 * 60_000) {
    // Bad state or stale attempt: quiet, actionable, no OAuth vocabulary.
    state.malError = "That sign-in didn't finish — tap Connect again.";
    return true;
  }
  try {
    const session = state.session || loadSession();
    if (!session?.access_token) throw new Error("sign in to gideon first, then tap Connect");
    const res = await fetch("api/mal-oauth?action=token", {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${session.access_token}` },
      body: JSON.stringify({ code, verifier: pending.verifier }),
    });
    const out = await res.json().catch(() => ({}));
    if (!res.ok || !out.linked) throw new Error(out.error || "token exchange failed");
    const conn = { linked: true, username: out.username || null };
    // Store under the account that STARTED the dance. Only a marker: the
    // tokens stayed on the server.
    localStorage.setItem(malKeyFor(pending.email || state.session?.email || loadSession()?.email), JSON.stringify(conn));
    state.malToast = `MyAnimeList connected${conn.username ? ` as ${conn.username}` : ""} ✓`;
  } catch (e) {
    // OAuth error codes mean nothing to a reader; say what to do instead.
    state.malError = /invalid_grant|expired/i.test(e.message || "")
      ? "That sign-in didn't go through — tap Connect MyAnimeList to try again."
      : `Couldn't connect MyAnimeList — ${e.message || "try again"}.`;
  }
  return true;
}

// The signed-in gideon session's JWT, which the MAL endpoints accept in
// place of a MAL token (the server holds that). Null when signed out.
function gideonJwt() {
  return (state.session || loadSession())?.access_token || null;
}

// A browser that connected before the server held connections still has
// raw MAL tokens in localStorage. Hand them to the server once (so the Kobo
// and Mac app can sync through the same connection), then forget them.
// Best-effort: a failure leaves them for the next load.
async function migrateLegacyMalConn() {
  const conn = malConn();
  const jwt = gideonJwt();
  if (!conn?.access_token || !jwt) return;
  const res = await fetch("api/mal-progress?action=link", {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${jwt}` },
    body: JSON.stringify({
      access_token: conn.access_token,
      refresh_token: conn.refresh_token,
      expires_in: Math.max(0, (conn.expires_at || 0) - Math.floor(Date.now() / 1000)),
      username: conn.username || null,
    }),
  }).catch(() => null);
  if (res?.ok) saveMalConn({ linked: true, username: conn.username || null });
}

// A personal MAL call through the proxy, as the signed-in gideon user, with
// one session refresh on 401. A 409 means the server has no (working)
// connection for this account: drop the marker so the UI offers Connect.
async function malPersonal(path, init = {}, retry = true) {
  // A browser still holding legacy tokens hands them over first, or the
  // server would answer "not linked" and the connection would be dropped.
  if (retry) await migrateLegacyMalConn();
  const jwt = gideonJwt();
  if (!jwt) throw Object.assign(new Error("Sign in to gideon first."), { reconnect: true });
  const res = await fetch(`api/mal?path=${encodeURIComponent(path)}`, {
    ...init,
    headers: { ...(init.headers || {}), Authorization: `Bearer ${jwt}` },
  });
  const session = state.session || loadSession();
  if (res.status === 401 && retry && session?.refresh_token) {
    const next = await refreshSession(session).catch(() => null);
    if (next) return malPersonal(path, init, false);
  }
  const data = await res.json().catch(() => ({}));
  if (res.status === 409) {
    clearMalConn();
    throw Object.assign(new Error("MyAnimeList needs a reconnect."), { reconnect: true });
  }
  if (!res.ok) {
    throw Object.assign(new Error(data.error || `MyAnimeList error (${res.status})`), {
      status: res.status,
    });
  }
  return data;
}

// MyAnimeList's view of the user's reading — the same authoritative list
// every gideon device reconciles against — keyed by normalized title for the
// library shelf. The whole list (with the account's matches and where each
// series was downloaded) lands in state.malList: the Library lists every
// series on it, read here or not. Null when not connected or unreachable
// (decor, never blocks the dashboard). Asked whenever signed in: the
// connection lives on the server, so a browser that never connected still
// shows the list of an account that did.
async function fetchMalProgress() {
  const jwt = gideonJwt();
  if (!jwt) return null;
  if (malConn()) await migrateLegacyMalConn();
  const res = await fetch("api/mal-progress", { headers: { Authorization: `Bearer ${jwt}` } }).catch(
    () => null
  );
  if (!res) return null;
  if (res.status === 409) {
    if (malConn()) clearMalConn();
    state.malList = null;
    return null;
  }
  if (!res.ok) return null;
  const d = await res.json().catch(() => null);
  if (!d || !Array.isArray(d.entries)) return null;
  // Linked on another browser or device: this one learns it too.
  if (!malConn()) saveMalConn({ linked: true, username: d.username || null });
  state.malList = {
    entries: d.entries.filter((e) => Number.isInteger(e?.mal_id) && e.mal_id > 0),
    matches: Array.isArray(d.matches) ? d.matches : [],
    origins: Array.isArray(d.origins) ? d.origins : [],
  };
  const map = new Map();
  for (const e of d.entries) {
    if (e.title) map.set(normTitle(e.title), { chapters: e.chapters_read || 0, status: e.status || "" });
  }
  return map;
}

// --- the MyAnimeList list as Library entries (same rules as the devices) ---
//
// Statuses that belong in the Library, in the order it lists them; "dropped"
// stays out (gideon_sync::mal_shelf::SHELF_STATUSES).
const MAL_SHELF = ["reading", "on_hold", "plan_to_read", "completed"];
const MAL_STATUS = { reading: "Reading", on_hold: "On hold", plan_to_read: "Plan to read", completed: "Completed", dropped: "Dropped" };
const malStatus = (e) => MAL_STATUS[e.status] || "On MAL";
// "Ch 12 of 40", or "Ch 12" while MAL has no total.
const malChapters = (e) => (e.num_chapters > 0 ? `Ch ${e.chapters_read || 0} of ${e.num_chapters}` : `Ch ${e.chapters_read || 0}`);
const malPct = (e) => (e.num_chapters > 0 ? Math.min(100, ((e.chapters_read || 0) / e.num_chapters) * 100) : 0);
// The chapter a device would open it at: MAL's next; a completed series' last.
const malStart = (e) =>
  e.status === "completed" ? Math.max(1, e.num_chapters || e.chapters_read || 0) : (e.chapters_read || 0) + 1;
const malNext = (e) => (e.status === "completed" ? "completed on MAL" : `next: Chapter ${malStart(e)}`);

// Which MAL entry each library folder is: the web's automatic match, then
// the device that downloaded it, then the reader's own pick (which wins).
// A folder mapped to 0 is "not on MyAnimeList".
function malIdBySeries() {
  const ids = new Map();
  const list = state.malList;
  if (!list) return ids;
  const pick = (m) => (Number.isInteger(m.mal_id) ? m.mal_id : m.mal_id === null ? 0 : undefined);
  for (const m of list.matches) if (m?.series && m.source !== "user" && pick(m) !== undefined) ids.set(m.series, pick(m));
  for (const o of list.origins) if (o?.series && Number.isInteger(o.mal_id)) ids.set(o.series, o.mal_id);
  for (const m of list.matches) if (m?.series && m.source === "user" && pick(m) !== undefined) ids.set(m.series, pick(m));
  return ids;
}

// The MAL entry a library folder is, by mapping or, failing that, by title
// (MAL's own title or one of its others).
function malEntryForSeries(series, ids = malIdBySeries()) {
  const list = state.malList;
  if (!list) return null;
  const id = ids.get(series);
  if (id === 0) return null;
  if (id) return list.entries.find((e) => e.mal_id === id) || null;
  const t = normTitle(seriesQuery(displayTitle(series)));
  return (
    list.entries.find((e) =>
      [e.title, ...(Array.isArray(e.alt_titles) ? e.alt_titles : [])].some((x) => x && normTitle(x) === t)
    ) || null
  );
}

// Every MAL entry in the Library that isn't one of `seriesList` (the series
// read on a device), in status order then title.
function malShelf(seriesList) {
  const list = state.malList;
  if (!list) return [];
  const ids = malIdBySeries();
  const mine = new Set(seriesList.map((s) => malEntryForSeries(s, ids)?.mal_id).filter(Boolean));
  const seen = new Set();
  return list.entries
    .filter((e) => MAL_SHELF.includes(e.status) && !mine.has(e.mal_id) && !seen.has(e.mal_id) && seen.add(e.mal_id))
    .sort(
      (a, b) =>
        MAL_SHELF.indexOf(a.status) - MAL_SHELF.indexOf(b.status) ||
        String(a.title).toLowerCase().localeCompare(String(b.title).toLowerCase())
    );
}

// The chapters a device shared for a MAL entry (chapter_pages rows of the
// folders that map to it), in reading order.
function malSharedChapters(entry) {
  const ids = malIdBySeries();
  return (state.chapterPages || [])
    .filter((r) => r?.chapter_key && malEntryForSeries(parseKey(r.chapter_key).series, ids)?.mal_id === entry.mal_id)
    .map((r) => r.chapter_key)
    .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
}

// Where a device last downloaded it from, if any did.
const malOrigin = (entry) => (state.malList?.origins || []).find((o) => o?.mal_id === entry.mal_id) || null;

function seriesMalProgress(series) {
  return state.malProgress?.get(normTitle(seriesQuery(displayTitle(series)))) ?? null;
}

const malCover = (n) => n?.main_picture?.large || n?.main_picture?.medium || null;
const malScore = (mean) => (mean ? Math.round(mean * 10) : null);

// --- provider operations (official MAL API, via the proxy) ---
//
// Personal reads always use the connected account's token — the connection
// is the only doorway to recommendations, so private lists just work.

// The user's completed anime, as { id, title, score }. May be empty — a
// manga-only reader still gets recommendations from what they've read.
async function opAnimeList() {
  const d = await malUserGet(
    "users/@me/animelist?status=completed&limit=1000&fields=list_status&nsfw=true"
  );
  return (d.data || [])
    .filter((e) => e.node?.id)
    .map((e) => ({ id: e.node.id, title: e.node.title || "", score: e.list_status?.score || 0 }));
}

// Their manga list, as { id, title, score, chapters } — used both to exclude
// what they've already read and to SEED "because you read X" picks.
async function opMangaList() {
  const d = await malUserGet("users/@me/mangalist?limit=1000&fields=list_status&nsfw=true");
  return (d.data || [])
    .filter((e) => e.node?.id)
    .map((e) => ({
      id: e.node.id,
      title: e.node.title || "",
      score: e.list_status?.score || 0,
      chapters: e.list_status?.num_chapters_read || 0,
    }));
}

// The source manga behind an anime: { id, title, cover, score } or null.
async function opSourceManga(anime) {
  // MAL's related_manga on anime is often empty (a long-standing API gap),
  // so fall back to searching the manga catalog by the anime's title.
  const d = await malGet(`anime/${anime.id}?fields=related_manga`).catch(() => null);
  const rel = (d?.related_manga || []).find((r) => r.node?.id);
  if (rel) {
    return { id: rel.node.id, title: rel.node.title || "", cover: malCover(rel.node), score: null };
  }
  if (normTitle(anime.title).length < 3) return null;
  const s = await malGet(
    `manga?q=${encodeURIComponent(anime.title.slice(0, 64))}&limit=1&fields=mean,main_picture`
  );
  const n = s.data?.[0]?.node;
  return n ? { id: n.id, title: n.title || "", cover: malCover(n), score: malScore(n.mean) } : null;
}

// A manga's meta + community recommendations in one call:
// { cover, score, recs: [{ id, title, cover }] }.
async function opMangaFull(id) {
  const d = await malGet(`manga/${id}?fields=mean,main_picture,recommendations`);
  return {
    cover: malCover(d),
    score: malScore(d.mean),
    recs: (d.recommendations || [])
      .filter((r) => r.node?.id)
      .map((r) => ({ id: r.node.id, title: r.node.title || "", cover: malCover(r.node) })),
  };
}

// --- digest: one manga, everything MyAnimeList knows about it --------------
//
// Tapping a card's cover or title opens the digest — the ratings, the
// description, how long it is and whether it's still running, who made it,
// and what its readers loved next. One fetch fills three tabs; nothing here
// costs a second request.
//
// On "comments": MAL's official API v2 has no reviews or comments endpoint,
// and the Jikan mirror that had one is deliberately out of this stack (it
// had multi-day outages while MAL itself was up). So the Community tab is
// what the API really exposes — the score and how many readers cast it,
// rank, popularity, list members, and the community's own recommendations.

const DIGEST_FIELDS = [
  "id", "title", "main_picture", "alternative_titles", "start_date", "end_date",
  "synopsis", "mean", "rank", "popularity", "num_list_users", "num_scoring_users",
  "media_type", "status", "genres", "num_volumes", "num_chapters",
  "authors{first_name,last_name}", "serialization{name}", "background", "recommendations",
].join(",");

const MEDIA_TYPES = {
  manga: "Manga", one_shot: "One-shot", manhwa: "Manhwa", manhua: "Manhua",
  doujinshi: "Doujinshi", light_novel: "Light novel", novel: "Novel",
};
const PUB_STATUS = {
  currently_publishing: "Ongoing", finished: "Finished", on_hiatus: "On hiatus",
  discontinued: "Discontinued", not_yet_published: "Not yet published",
};

const malYear = (d) => (d || "").slice(0, 4);
const malCount = (n) => (n == null ? null : n.toLocaleString());

async function opMangaDigest(id) {
  const d = await malGet(`manga/${id}?fields=${DIGEST_FIELDS}`);
  const alt = d.alternative_titles || {};
  return {
    id: d.id,
    title: d.title || "",
    english: alt.en && alt.en !== d.title ? alt.en : "",
    japanese: alt.ja || "",
    cover: malCover(d),
    synopsis: d.synopsis || "",
    background: d.background || "",
    // The raw 0–10 mean, not the card's rounded ★ — a digest shows the
    // score MyAnimeList actually publishes (8.62, not 8.6).
    score: d.mean ?? null,
    rank: d.rank ?? null,
    popularity: d.popularity ?? null,
    members: d.num_list_users ?? null,
    voters: d.num_scoring_users ?? null,
    type: MEDIA_TYPES[d.media_type] || d.media_type || "",
    status: PUB_STATUS[d.status] || "",
    ongoing: d.status === "currently_publishing",
    start: d.start_date || "",
    end: d.end_date || "",
    volumes: d.num_volumes || 0,
    chapters: d.num_chapters || 0,
    genres: (d.genres || []).map((g) => g.name),
    authors: (d.authors || [])
      .map((a) => {
        const name = [a.node?.first_name, a.node?.last_name].filter(Boolean).join(" ");
        return name ? (a.role ? `${name} (${a.role})` : name) : "";
      })
      .filter(Boolean),
    serialization: (d.serialization || []).map((x) => x.node?.name).filter(Boolean),
    recs: (d.recommendations || [])
      .filter((r) => r.node?.id)
      .map((r) => ({
        id: r.node.id,
        title: r.node.title || "",
        cover: malCover(r.node),
        score: null,
        reason:
          r.num_recommendations > 1
            ? `${r.num_recommendations} readers recommend it`
            : "Recommended by a reader",
      })),
  };
}

// Library titles come from directory names, never MAL ids — resolve one.
async function resolveMangaId(title) {
  if (normTitle(title).length < 3) return null;
  const d = await malGet(`manga?q=${encodeURIComponent(title.slice(0, 64))}&limit=1&fields=id`);
  return d.data?.[0]?.node?.id ?? null;
}

async function malRecommend(onStatus) {
  onStatus("Reading your MyAnimeList…");
  const anime = await opAnimeList();
  const mangaList = await opMangaList().catch(() => []);
  if (!anime.length && !mangaList.length) {
    throw new Error(
      "This MyAnimeList has nothing on it yet — rate a few anime, or sync your Kobo reading, and picks will appear."
    );
  }
  const alreadyReading = new Set(mangaList.map((e) => normTitle(e.title)).filter(Boolean));

  // Anime-derived: the source manga of their top-rated shows.
  const sources = [];
  if (anime.length) {
    onStatus("Finding the manga behind your favorites…");
    const seeds = anime
      .slice()
      .sort((a, b) => (b.score || 0) - (a.score || 0))
      .slice(0, REC_SEEDS);
    for (const e of seeds) {
      const m = await opSourceManga(e).catch(() => null);
      if (!m) continue;
      sources.push({
        id: m.id,
        title: m.title,
        cover: m.cover || null,
        score: m.score ?? null,
        reason: e.score
          ? `You rated the anime ${e.score}/10 — read the source`
          : `You watched ${e.title} — read the source`,
      });
    }
  }

  // Similar picks, seeded from those source manga AND from what they've
  // actually read (their best-loved / furthest-read manga) — so a reader
  // with no anime list still gets real suggestions.
  onStatus("Looking for more like what you love…");
  const readSeeds = mangaList
    .slice()
    .sort((a, b) => (b.score || 0) - (a.score || 0) || (b.chapters || 0) - (a.chapters || 0))
    .slice(0, REC_READ_SEEDS);
  const seeds = [
    ...sources.map((s, i) => ({ id: s.id, title: s.title, fill: s, collect: i < 3, read: false })),
    ...readSeeds.map((m) => ({ id: m.id, title: m.title, fill: null, collect: true, read: true })),
  ];
  const similar = [];
  const seen = new Set();
  for (const seed of seeds) {
    if (seen.has(seed.id)) continue;
    seen.add(seed.id);
    const full = await opMangaFull(seed.id).catch(() => null);
    if (!full) continue;
    if (seed.fill) {
      seed.fill.cover = seed.fill.cover || full.cover;
      seed.fill.score = seed.fill.score ?? full.score;
    }
    if (seed.collect) {
      for (const r of full.recs.slice(0, 4)) {
        similar.push({
          ...r,
          score: null,
          reason: seed.read ? `Because you read ${seed.title}` : `Loved by readers of ${seed.title}`,
        });
      }
    }
  }
  return { sources, similar, alreadyReading };
}

// -- rankings / search --
//
// One card shape everywhere: { title, cover, score (0-100 or null), reason }.
// Rankings and search don't filter against the library — you're allowed to look
// at what you own — the card just shows "queued" instead of a Send button.

// MAL's `title` is the romanised Japanese one — "Sousou no Frieren", not
// "Frieren: Beyond Journey's End". Show the English title when MAL has one,
// since that's the name an English-reading user typed into the search box and
// the one they'll recognise in a result; fall back to the romanisation when
// MAL has nothing, which is common for series never licensed in English.
//
// Only the *display* name changes. Matching elsewhere (the Kobo→MAL sync's
// exact-title rule, the ratings cache) still runs on MAL's own title, so
// nothing that writes to a real list starts matching on a different string.
const malDisplayTitle = (n) =>
  (n?.alternative_titles?.en || "").trim() || n?.title || "";

async function malBrowse({ search, mode, limit = 18 }) {
  const fields = "mean,genres,main_picture,media_type,nsfw,alternative_titles";
  const path = search
    ? `manga?q=${encodeURIComponent(search)}&limit=${limit}&fields=${fields}`
    : `manga/ranking?ranking_type=${mode === "top" ? "all" : "bypopularity"}&limit=${limit}&fields=${fields}`;
  const d = await malGet(path);
  return (d.data || [])
    .map((r) => r.node)
    .filter(Boolean)
    .filter((n) => !["light_novel", "novel"].includes(n.media_type) && (n.nsfw ?? "white") === "white")
    .map((n) => ({
      id: n.id,
      title: malDisplayTitle(n),
      cover: malCover(n),
      score: malScore(n.mean),
      genres: (n.genres || []).map((g) => g.name),
      reason: (n.genres || []).slice(0, 3).map((g) => g.name).join(" · "),
    }));
}

const opBrowse = (opts) => malBrowse(opts);

// Community score for one library title: { score } (null when unknown).
async function opRating(title) {
  if (normTitle(title).length < 3) return { score: null };
  const d = await malGet(`manga?q=${encodeURIComponent(title.slice(0, 64))}&limit=1&fields=mean`);
  return { score: malScore(d.data?.[0]?.node?.mean) };
}

// --- one rail, many pills ---------------------------------------------------
//
// Browse and recommendations used to be two stacked grids. They are one
// left-to-right library now, and the pills above it choose what fills it:
// "For you" (the MyAnimeList picks), Trending / Top rated (MAL rankings), or
// any genre. MAL's API has no genre query, so genre rails are filtered out of
// a single cached top-manga pool — one 200-title fetch instead of a request
// per pill tap.

const DISC_GENRES = [
  "Action", "Adventure", "Comedy", "Drama", "Fantasy", "Horror",
  "Mystery", "Romance", "Sci-Fi", "Slice of Life", "Sports", "Supernatural",
];
const GENRE_POOL_LIMIT = 200;
const GENRE_RAIL_MAX = 24;

function discPills() {
  return [
    { id: "foryou", label: "For you" },
    { id: "trending", label: "Trending" },
    { id: "top", label: "Top rated" },
    ...DISC_GENRES.map((g) => ({ id: `genre:${g}`, label: g })),
  ];
}

// Stable, readable test ids: pill-foryou, pill-genre-slice-of-life, …
const pillTestId = (id) =>
  `pill-${id.replace("genre:", "genre-").toLowerCase().replace(/[^a-z0-9]+/g, "-")}`;

// Signed out of MAL there is nothing personal to show, so the rail opens on
// Trending — day one is still a library you can scroll.
function currentPill() {
  const want = state.pill || (malConn() ? "foryou" : "trending");
  return discPills().some((p) => p.id === want) ? want : "trending";
}

// The shared genre pool: one top-manga fetch, filtered per pill. A failure
// clears the cache so the next Retry actually retries.
function genrePool() {
  if (!state.genrePool) {
    state.genrePool = opBrowse({ mode: "top", limit: GENRE_POOL_LIMIT }).catch((e) => {
      state.genrePool = null;
      throw e;
    });
  }
  return state.genrePool;
}

async function railCards(pill) {
  if (pill === "trending" || pill === "top") return opBrowse({ mode: pill });
  const genre = pill.slice("genre:".length);
  const pool = await genrePool();
  return pool.filter((c) => (c.genres || []).includes(genre)).slice(0, GENRE_RAIL_MAX);
}

async function runRail(pill, email, rows) {
  state.rails[pill] = { phase: "loading" };
  patchDiscover(email, rows);
  try {
    const cards = await railCards(pill);
    state.rails[pill] = cards.length
      ? { phase: "done", cards }
      : { phase: "error", error: "Nothing here yet — try another pill." };
  } catch (e) {
    state.rails[pill] = { phase: "error", error: e.message || "Couldn't load." };
  }
  patchDiscover(email, rows);
}

// Load whatever the selected pill needs, once. "For you" runs the (much
// slower) recommendation engine; every other pill is a ranking fetch.
function ensureRail(email, rows) {
  if (state.tab !== "discover" || state.search) return;
  const pill = currentPill();
  if (pill === "foryou") {
    if (malConn() && !state.discover) runDiscover(email, rows);
    return;
  }
  if (!state.rails[pill]) runRail(pill, email, rows);
}

function selectPill(id, email, rows) {
  state.pill = id;
  patchDiscover(email, rows);
  ensureRail(email, rows);
}

// Update just the rail. A full renderDashboard here would wipe whatever the
// reader is typing into the search box while a slow rail arrives — and it
// would reset an in-flight "Sending…" button — so patch the one region.
function patchDiscover(email, rows) {
  if (state.tab !== "discover" || state.search) return;
  const body = document.getElementById("disc-body");
  if (!body) {
    renderDashboard(email, rows);
    return;
  }
  body.innerHTML = discBodyHtml();
  wireDiscover(email, rows);
}

// Handlers for everything inside #disc-body (pills, connect, retry, card
// sends) — called after both a full render and an in-place patch.
function wireDiscover(email, rows) {
  const body = document.getElementById("disc-body");
  if (!body) return;
  for (const pill of body.querySelectorAll(".pill")) {
    pill.addEventListener("click", () => selectPill(pill.getAttribute("data-pill"), email, rows));
  }
  body.querySelector("#disc-retry")?.addEventListener("click", () => {
    const pill = currentPill();
    if (pill === "foryou") state.discover = null;
    else delete state.rails[pill];
    patchDiscover(email, rows);
    ensureRail(email, rows);
  });
  body.querySelector("#mal-connect")?.addEventListener("click", () => {
    startMalConnect().catch((e) => {
      state.malError = e.message || "Couldn't start the MyAnimeList connection.";
      renderDashboard(email, rows);
    });
  });
  for (const btn of body.querySelectorAll('[data-testid="rec-send"]')) wireRecSend(btn);
  for (const btn of body.querySelectorAll('[data-testid="rec-open"]')) wireRecOpen(btn);
}

// One card's Send button: optimistic in-place states (Sending… → Sent ✓),
// with an inline error and re-arm on failure — no re-render, so the grid
// never jumps back to the top.
// A card's cover/title: into the digest for that manga.
function wireRecOpen(btn) {
  btn.addEventListener("click", () => {
    openDigest({
      id: Number(btn.getAttribute("data-id")) || null,
      title: btn.getAttribute("data-title") || "",
    });
  });
}

function wireRecSend(btn) {
  btn.addEventListener("click", async () => {
    const title = btn.getAttribute("data-title");
    const cover = btn.getAttribute("data-cover") || null;
    const key = normTitle(title);
    // Claim the title BEFORE the request: any re-render while it's in flight
    // must rebuild the card as already-sent, or a second tap would queue the
    // same manga twice.
    if (isQueued(title)) return;
    (state.sentTitles ||= new Set()).add(key);
    btn.disabled = true;
    btn.textContent = "Sending…";
    try {
      const [row] = await enqueueSend(title, cover);
      if (row) state.sends = [row, ...state.sends];
      btn.textContent = "Sent to Kobo ✓";
      btn.classList.add("sent");
      btn.classList.remove("acc");
    } catch (err) {
      state.sentTitles.delete(key); // failed — allow a retry
      btn.disabled = false;
      btn.textContent = "Send to Kobo";
      btn.insertAdjacentHTML(
        "afterend",
        `<div class="note err rec-error" data-testid="rec-error" role="alert">${esc(err.message || "Couldn't send.")}</div>`
      );
      setTimeout(() => btn.parentElement?.querySelector(".rec-error")?.remove(), 4000);
    }
  });
}

async function runSearch(q, email, rows) {
  state.search = { phase: "loading", q };
  renderDashboard(email, rows);
  try {
    const cards = await opBrowse({ search: q });
    state.search = cards.length
      ? { phase: "done", q, cards }
      : { phase: "error", q, error: `Nothing found for “${q}”.` };
  } catch (e) {
    state.search = { phase: "error", q, error: e.message || "Search failed." };
  }
  if (state.tab === "discover") renderDashboard(email, rows);
}

// -- community ratings for the library (decor; cached) --
//
// Library titles come from the device's directory names, so each one is
// resolved with a MAL search (throttled — one request per unresolved title
// per week; the localStorage cache absorbs the rest). Failures (MAL
// outages) just mean no stars.

const RATING_CACHE_KEY = "gideon.ratings";
const RATING_TTL_MS = 7 * 86400e3;

function loadRatingCache() {
  try {
    return JSON.parse(localStorage.getItem(RATING_CACHE_KEY)) || {};
  } catch {
    return {};
  }
}

async function fetchLibraryRatings(titles) {
  const cache = loadRatingCache();
  const nowMs = Date.now();
  const fresh = (t) => cache[normTitle(t)] && nowMs - cache[normTitle(t)].at < RATING_TTL_MS;
  const missing = [...new Set(titles.filter((t) => !fresh(t)))];
  for (const t of missing) {
    const r = await opRating(t).catch(() => null);
    // Outage or rate limit: stop the whole sweep — hammering a down API only
    // makes things worse. Unresolved titles stay uncached, so a later visit
    // picks up where this one stopped.
    if (r === null) break;
    cache[normTitle(t)] = { s: r.score, at: nowMs };
  }
  localStorage.setItem(RATING_CACHE_KEY, JSON.stringify(cache));
  return new Map(titles.map((t) => [normTitle(t), cache[normTitle(t)]?.s ?? null]));
}

// The community score for a library series, if we've resolved one.
function seriesRating(series) {
  return state.ratings?.get(normTitle(displayTitle(series))) ?? null;
}

// --- authenticated MAL calls (through the proxy, user token forwarded) ------

async function malUserGet(path) {
  return malPersonal(path);
}

async function malUserPatch(path, fields) {
  return malPersonal(path, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(fields),
  });
}

// --- Sync the Kobo's reading history onto the connected MAL list ------------
//
// Safety rules from review: a write goes to the entry web/malmatch.js matched
// with confidence (≥ 90%: the folder name equals one of MAL's titles, main,
// English, Japanese or synonym, after normalising) or to the reader's own
// pick; a best guess (75–90%) is written but flagged in the report with a
// "Match" button so a wrong one is fixed in one tap; anything weaker is never
// written. Never move MAL progress backwards (furthest-wins, gideon's cardinal rule,
// applied to the MAL side too); duplicates of one MAL entry across library
// folders merge to the furthest chapter. Idempotent, so re-running resumes.

const seriesQuery = (title) =>
  title.replace(/\s*\([^)]*\)/g, "").replace(/^manga[\s-]+/i, "").trim() || title;

// How many chapters of a series are finished — the only number this sync ever
// writes to MAL. Shared with the auto-sync signature below so "has anything
// changed?" can never drift from "what would we actually send?".
const finishedChapters = (g) =>
  g.chapters.filter((c) => c.total_pages > 0 && c.current_page + 1 >= c.total_pages).length;

// --- Manual catch-up sync ----------------------------------------------------
//
// Devices own MyAnimeList progress now: they queue chapter counts offline and
// reconcile with MAL (the authority) through api/mal-progress. This dashboard
// no longer pushes on its own — an automatic furthest-wins push from here
// would put back a chapter someone deliberately marked unread on a device.
// The "Sync Kobo reading" button remains as an explicit one-off catch-up
// (it never lowers MAL), with a watermark and backoff so repeated taps
// don't hammer MAL.

const malSyncKeyFor = (email) => `gideon.malsync.${email || "anon"}`;
const malSyncKey = () => malSyncKeyFor(state.session?.email || loadSession()?.email);

function malSyncMark() {
  try {
    return JSON.parse(localStorage.getItem(malSyncKey()));
  } catch {
    return null;
  }
}
function setMalSyncMark(mark) {
  try {
    localStorage.setItem(malSyncKey(), JSON.stringify(mark));
  } catch {}
}

// Backoff for a failed run. A flat cooldown is the wrong shape here: a MAL
// outage or a rate-limit lasts as long as it lasts, and retrying it at a fixed
// interval from every dashboard load is exactly how an account earns a longer
// ban. So each consecutive failure doubles the wait — 15m, 30m, 1h, 2h … up to
// a day — and one success clears the count.
const MAL_AUTOSYNC_BACKOFF_MS = 15 * 60_000;
const MAL_AUTOSYNC_BACKOFF_MAX_MS = 24 * 60 * 60_000;

// A 429 is MAL explicitly saying we asked too often, so it doesn't start at the
// bottom of the ladder: it enters several doublings in (1h) even on the first
// one. Backing off too far costs a late sync; backing off too little costs the
// user's access to the API.
const MAL_AUTOSYNC_RATE_LIMIT_FLOOR = 3;

function malSyncBackoffMs(fails) {
  return Math.min(
    MAL_AUTOSYNC_BACKOFF_MS * 2 ** Math.max(0, fails - 1),
    MAL_AUTOSYNC_BACKOFF_MAX_MS
  );
}

// What the sync would send, as a comparable string: every series' normalized
// title and finished-chapter count. Page-level progress inside an unfinished
// chapter deliberately does NOT move this — it would change nothing on MAL, so
// it must not cost a sync run.
function malSyncSignature(groups) {
  return groups
    .map((g) => `${normTitle(displayTitle(g.series))}:${finishedChapters(g)}`)
    .sort()
    .join("|");
}


// Records the watermark around a run, so the next load knows whether there is
// anything new to send. A manual tap on "Sync Kobo reading" comes through here
// too and is never gated — an explicit ask always runs.
async function syncKoboToMal(email, rows) {
  if (!malConn() || state.malSync?.phase === "running") return;
  const sig = malSyncSignature(groupBySeries(rows));
  await runKoboToMalSync(email, rows);
  // "Done" is only worth remembering if the whole picture was actually
  // considered: a run that couldn't reach MAL's search left series unmatched
  // that a later run could still match, so it counts as a failure and retries.
  const done = state.malSync?.phase === "done" && !state.malSync?.retryable;
  const fails = done
    ? 0
    : Math.max(
        (malSyncMark()?.fails || 0) + 1,
        state.malSync?.rateLimited ? MAL_AUTOSYNC_RATE_LIMIT_FLOOR : 0
      );
  setMalSyncMark({ at: Date.now(), sig, ok: done, fails });
}

// --- series → MAL entry matches (mal_matches, migration 0008) ---------------
//
// Shared with every device: a match is made once (by the matcher, or by the
// reader in the picker) and reused. A 'user' row always wins; an 'auto' row
// is reused without searching again. Read/written straight through PostgREST
// with the session, so RLS scopes it to this account.

async function loadMalMatches() {
  const res = await authedFetch("mal_matches?select=series_key,mal_id,title,confidence,source").catch(
    () => null
  );
  if (!res?.ok) return null;
  const rows = await res.json().catch(() => null);
  if (!Array.isArray(rows)) return null;
  return new Map(rows.filter((r) => r?.series_key).map((r) => [r.series_key, r]));
}

// An 'auto' save only fills a gap (ignore-duplicates), so it can never
// replace a reader's own pick; a 'user' save replaces whatever was there.
async function saveMalMatch(series, { mal_id, title, confidence, source }) {
  const row = {
    series_key: series,
    mal_id: mal_id || null,
    title: title || null,
    confidence: confidence ?? null,
    source,
    updated_at: new Date().toISOString(),
  };
  const res = await authedFetch("mal_matches?on_conflict=user_id,series_key", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Prefer: `resolution=${source === "user" ? "merge-duplicates" : "ignore-duplicates"},return=minimal`,
    },
    body: JSON.stringify(row),
  });
  if (!res.ok) throw new Error(`Couldn't save the match (${res.status}).`);
  if (!state.malMatches) state.malMatches = new Map();
  if (source === "user" || !state.malMatches.has(series)) state.malMatches.set(series, row);
}

// MAL search with backoff: a 429 or 5xx (or no answer at all) waits 2s, 4s,
// 8s and tries again rather than skipping the series. Still failing, the
// error goes up marked transient so the series is reported "retry later".
const MAL_SEARCH_BACKOFF_MS = [2000, 4000, 8000];

async function malSearchWithBackoff(q) {
  for (let attempt = 0; ; attempt++) {
    try {
      await sleep(250);
      const d = await malGet(searchPath(q));
      return (d.data || []).map((x) => x.node).filter(Boolean);
    } catch (e) {
      const transient = !e.unconfigured && (e.status == null || e.status === 429 || e.status >= 500);
      if (!transient || attempt >= MAL_SEARCH_BACKOFF_MS.length) {
        throw Object.assign(e, { transient: transient || e.unconfigured });
      }
      const wait = MAL_SEARCH_BACKOFF_MS[attempt];
      if (state.malSync?.phase === "running") {
        state.malSync.note = `MyAnimeList is busy — trying again in ${wait / 1000}s…`;
        patchMalSync();
      }
      await sleep(wait);
    }
  }
}

const searchDownReason = (e) =>
  e.unconfigured
    ? "MyAnimeList isn't configured for this site yet"
    : e.status === 429
      ? "MyAnimeList search is rate-limiting — sync again later"
      : "MyAnimeList search didn't answer — sync again later";

async function runKoboToMalSync(email, rows) {
  const groups = groupBySeries(rows);
  state.malSync = { phase: "running", note: "Reading your MAL list…", report: [] };
  patchMalSync();

  let existing;
  try {
    const d = await malUserGet("users/@me/mangalist?limit=1000&fields=list_status,num_chapters&nsfw=true");
    existing = new Map(
      (d.data || [])
        .filter((e) => e.node?.id)
        .map((e) => [e.node.id, { ...(e.list_status || {}), total: e.node.num_chapters || 0 }])
    );
  } catch (e) {
    state.malSync = {
      phase: "error",
      error: e.reconnect ? "MyAnimeList needs a reconnect first." : "Couldn't read your MAL list — try again.",
      rateLimited: e.status === 429,
    };
    patchMalSync();
    return;
  }

  // Remembered matches; unreadable means "search everything", never "stop".
  state.malMatches = (await loadMalMatches()) || state.malMatches || new Map();

  // Phase 1: match every series, merging duplicate folders of one MAL entry.
  // Every series ends with a row in the report — nothing is skipped silently.
  const targets = new Map(); // mal_id -> { malTitle, finished, num_chapters, series: [...] }
  const report = [];
  state.malSync.report = report;
  let retryable = false;
  let rateLimited = false;
  // Once MAL search has stayed down through the whole backoff, the rest of
  // the run doesn't hammer it again: those series are "retry later" too.
  let searchDown = null;
  let i = 0;
  for (const g of groups) {
    i++;
    state.malSync.note = `Matching ${i}/${groups.length}…`;
    patchMalSync();
    const title = displayTitle(g.series);
    const base = { series: g.series, title };
    const cached = state.malMatches.get(g.series);
    let m;
    if (cached?.source === "user" && !cached.mal_id) {
      report.push({ ...base, outcome: "unmatched", note: "you marked it as not on MyAnimeList", pick: true });
      continue;
    }
    if (cached?.mal_id) {
      m = {
        mal_id: cached.mal_id,
        title: cached.title || title,
        num_chapters: 0,
        status: "confident",
        reason: cached.source === "user" ? "your pick" : "remembered match",
      };
    } else if (searchDown) {
      retryable = true;
      report.push({ ...base, outcome: "retry-later", note: searchDown });
      continue;
    } else {
      try {
        m = await matchSeries(g.series, malSearchWithBackoff);
      } catch (e) {
        if (e.transient) {
          retryable = true;
          rateLimited ||= e.status === 429;
          searchDown = searchDownReason(e);
          report.push({ ...base, outcome: "retry-later", note: searchDown });
        } else {
          report.push({
            ...base,
            outcome: "unmatched",
            note: `MyAnimeList refused the search (${e.status || "error"})`,
            pick: true,
          });
        }
        continue;
      }
      if (m.status === "unmatched") {
        report.push({ ...base, outcome: "unmatched", note: m.reason, pick: true });
        continue;
      }
      if (m.status === "confident") {
        saveMalMatch(g.series, { mal_id: m.mal_id, title: m.title, confidence: m.confidence, source: "auto" }).catch(
          () => {}
        );
      }
    }
    const t = targets.get(m.mal_id) || {
      malTitle: m.title,
      finished: 0,
      num_chapters: m.num_chapters || 0,
      series: [],
    };
    t.series.push({ ...base, flagged: m.status === "flagged", reason: m.reason });
    t.finished = Math.max(t.finished, finishedChapters(g));
    targets.set(m.mal_id, t);
  }

  // One report row per series of a target; a flagged (best-guess) match
  // says what was done AND asks for a check.
  const reportTarget = (t, outcome, note) => {
    for (const s of t.series) {
      if (s.flagged) {
        report.push({
          series: s.series,
          title: s.title,
          outcome: "flagged",
          note: `${note} on “${t.malTitle}” — ${s.reason}`,
          pick: true,
        });
      } else {
        report.push({ series: s.series, title: s.title, outcome, note, malTitle: t.malTitle });
      }
    }
  };

  // Phase 2: furthest-wins writes.
  let updated = 0;
  let j = 0;
  const pending = [...targets];
  for (const [id, t] of pending) {
    j++;
    state.malSync.note = `Updating ${j}/${targets.size}…`;
    patchMalSync();
    const ls = existing.get(id);
    const current = ls?.num_chapters_read || 0;
    const target = Math.max(t.finished, current);
    if (ls && target <= current) {
      reportTarget(t, "kept", `MAL already at ${current} ch`);
      continue;
    }
    const total = t.num_chapters || ls?.total || 0;
    const status =
      (total > 0 && target >= total) || ls?.status === "completed" ? "completed" : "reading";
    const write = async () => {
      await sleep(250);
      await malUserPatch(`manga/${id}/my_list_status`, { status, num_chapters_read: target });
      updated++;
      reportTarget(t, "updated", `${status}, ${target} ch`);
    };
    try {
      await write();
    } catch (e) {
      if (e.status === 429 || e.status >= 500) {
        // A 5xx is MAL briefly unwell, so one paused retry is worth it. A 429
        // is MAL telling us to stop asking — retrying it two seconds later is
        // the behaviour that earns a longer block, so that one stops dead and
        // leaves the rest to the backoff.
        if (e.status !== 429) {
          await sleep(2000);
          try {
            await write();
            continue;
          } catch {}
        }
        // The run is idempotent, so both the backoff and a manual "Sync again"
        // resume exactly where this left off. What's left is reported, not
        // dropped.
        for (const [, rest] of pending.slice(j - 1)) {
          for (const s of rest.series) {
            report.push({ series: s.series, title: s.title, outcome: "retry-later", note: "MyAnimeList paused the sync" });
          }
        }
        state.malSync = {
          phase: "error",
          error:
            e.status === 429
              ? "MyAnimeList is rate-limiting — paused, and it'll pick up again on its own."
              : "MyAnimeList is having trouble — paused, and it'll pick up again on its own.",
          report,
          rateLimited: e.status === 429,
        };
        patchMalSync();
        return;
      }
      reportTarget(t, "failed", "MAL rejected the update");
    }
  }

  state.malSync = { phase: "done", updated, report, retryable, rateLimited };
  patchMalSync();
}

// Dedupe, drop what they already have (gideon library, pending sends, their
// own manga list), cap each section.
function buildRecommendations({ sources, similar, alreadyReading }) {
  const libSeries = new Set(
    (state.rows || []).map((r) => normTitle(displayTitle(parseKey(r.chapter_key).series)))
  );
  const pending = new Set((state.sends || []).map((s) => normTitle(s.title)));
  const skip = (t) => !t || libSeries.has(t) || pending.has(t) || alreadyReading.has(t);

  const seen = new Set();
  const take = (list) => {
    const out = [];
    for (const rec of list) {
      const key = normTitle(rec.title);
      if (skip(key) || seen.has(key)) continue;
      seen.add(key);
      out.push(rec);
      if (out.length >= REC_MAX_PER_SECTION) break;
    }
    return out;
  };
  return { sources: take(sources), similar: take(similar) };
}

async function runDiscover(email, rows) {
  state.discover = { phase: "loading", status: "Reading your MyAnimeList…" };
  patchDiscover(email, rows);
  const onStatus = (msg) => {
    if (state.discover?.phase === "loading") state.discover.status = msg;
    const el = document.getElementById("disc-status");
    if (el) el.textContent = msg;
  };
  try {
    const raw = await malRecommend(onStatus);
    const recs = buildRecommendations(raw);
    if (!recs.sources.length && !recs.similar.length) {
      throw new Error("Nothing new to recommend — everything we found is already in your library or queue.");
    }
    state.discover = { phase: "done", recs };
  } catch (e) {
    state.discover = { phase: "error", error: e.message || "Something went wrong." };
  }
  patchDiscover(email, rows);
}

// Session + resume state, so the reader can push progress and return home.
const state = {
  session: null, resume: {}, sends: [], rails: {},
  // Digest: cached by MAL id, a back-stack so nested "readers also loved"
  // hops unwind one at a time, and a token that voids a fetch the reader
  // has already navigated away from.
  digests: {}, digestStack: [], digestToken: 0, digestTab: "overview",
};

// --- appearance: System / Light / Dark (theme.js applies it before paint) --

const THEMES = [["system", "System"], ["light", "Light"], ["dark", "Dark"]];
function themePref() {
  return window.gideonTheme ? window.gideonTheme.get() : "system";
}
function appearanceSegHtml() {
  const cur = themePref();
  return `<span class="seg" role="group" aria-label="Appearance" data-testid="theme">${THEMES.map(
    ([v, label]) =>
      `<button type="button" class="${cur === v ? "on" : ""}" aria-pressed="${cur === v}" data-theme-set="${v}" data-testid="theme-${v}">${label}</button>`
  ).join("")}</span>`;
}
function wireAppearance(root) {
  for (const b of root.querySelectorAll("[data-theme-set]")) {
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      window.gideonTheme?.set(b.getAttribute("data-theme-set"));
      const cur = themePref();
      for (const x of root.querySelectorAll("[data-theme-set]")) {
        const on = x.getAttribute("data-theme-set") === cur;
        x.classList.toggle("on", on);
        x.setAttribute("aria-pressed", String(on));
      }
    });
  }
}

// --- rendering ------------------------------------------------------------

function esc(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

// --- design-system pieces (see styles.css; names follow the app's draw_*) ---

const ICONS = {
  today: '<rect x="3.5" y="5" width="17" height="15.5"/><path d="M3.5 10h17M8 3v4M16 3v4"/>',
  stats: '<path d="M4 20V10M10 20V4M16 20v-7M21 20H3"/>',
  library: '<path d="M4 4v16M8 4v16M12 5l4 15M17 4l3 16"/>',
  discover: '<circle cx="10.5" cy="10.5" r="6.5"/><path d="M15.5 15.5 21 21"/>',
  send: '<path d="M12 15V3M7 8l5-5 5 5M4 14v6h16v-6"/>',
  catalog: '<path d="M8 6h13M8 12h13M8 18h13"/><rect x="3" y="5" width="2" height="2"/><rect x="3" y="11" width="2" height="2"/><rect x="3" y="17" width="2" height="2"/>',
  mal: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
  laptop: '<rect x="4.5" y="5" width="15" height="10"/><path d="M2 19h20"/>',
  sidebar: '<rect x="3" y="4.5" width="18" height="15"/><path d="M9 4.5v15"/>',
  search: '<circle cx="10.5" cy="10.5" r="6.5"/><path d="M15.5 15.5 21 21"/>',
  close: '<path d="M6 6l12 12M18 6 6 18"/>',
  file: '<path d="M6 3h9l4 4v14H6z"/><path d="M14 3v5h5"/>',
};
const icon = (n) => `<svg viewBox="0 0 24 24" aria-hidden="true">${ICONS[n]}</svg>`;

// The app's section header: wash band, accent block, bold label, optional
// right-hand side. `tag` lets a header double as the page's heading.
function shHtml(label, right = "", { cls = "", tag = "div", attrs = "" } = {}) {
  return `<${tag} class="sh ${cls}"${attrs}><span class="mk"></span><span>${label}</span>${
    right ? `<span class="r">${right}</span>` : ""
  }</${tag}>`;
}

// A cover: the published page art, or a flat placeholder with the initial.
function coverHtml(url, title, cls = "") {
  return url
    ? `<img class="cv ${cls}" src="${esc(url)}" alt="" loading="lazy" referrerpolicy="no-referrer" />`
    : `<span class="cv ${cls}" aria-hidden="true">${esc([...String(title)][0] || "?")}</span>`;
}

// Community score: the app's rotated-square marker. The star stays in the
// text for screen readers (and is what the number has always been read as).
function scoreHtml(score100, testid = "", text = null) {
  if (!score100) return "";
  return `<span class="score"${testid ? ` data-testid="${testid}"` : ""} title="Community score"><i aria-hidden="true"></i><span class="vh">★ </span>${
    text ?? (score100 / 10).toFixed(1)
  }</span>`;
}

// Display cleanup for titles that came through the device's FAT32-safe
// filename sanitizer: characters like ':' '?' '*' were stored as '_' in the
// directory name (which is also the sync key). Collapse underscore runs to a
// space for DISPLAY only — keys stay untouched, so progress and grouping are
// unaffected. A title that was all underscores keeps its original form rather
// than vanishing.
function displayTitle(s) {
  const tidy = String(s).replace(/_+/g, " ").replace(/\s+/g, " ").trim();
  return tidy || String(s);
}

// --- library view (cover shelf by default, list on demand) -----------------

const LIBVIEW_KEY = "gideon.libview";
function libView() {
  return localStorage.getItem(LIBVIEW_KEY) === "list" ? "list" : "grid";
}

// --- hidden titles (per account, local to this browser) --------------------

function hiddenKey(email) {
  return `gideon.hidden.${email || "anon"}`;
}
function loadHidden(email) {
  try {
    return new Set(JSON.parse(localStorage.getItem(hiddenKey(email))) || []);
  } catch {
    return new Set();
  }
}
function saveHidden(email, set) {
  localStorage.setItem(hiddenKey(email), JSON.stringify([...set]));
}

// "One Piece/vol1.cbz" -> { series: "One Piece", chapter: "vol1" }
function parseKey(key) {
  const slash = key.lastIndexOf("/");
  const series = slash >= 0 ? key.slice(0, slash) : key;
  let chapter = slash >= 0 ? key.slice(slash + 1) : "";
  chapter = chapter.replace(/\.(cbz|zip)$/i, "");
  return { series, chapter };
}

function timeAgo(iso) {
  const then = new Date(iso).getTime();
  if (!Number.isFinite(then)) return "";
  const secs = Math.max(0, (Date.now() - then) / 1000);
  const units = [["year", 31536000], ["month", 2592000], ["week", 604800], ["day", 86400], ["hour", 3600], ["minute", 60]];
  for (const [name, size] of units) {
    const n = Math.floor(secs / size);
    if (n >= 1) return `${n} ${name}${n === 1 ? "" : "s"} ago`;
  }
  return "just now";
}

// The signed-out shell: toolbar with the brand, one compact boxed panel.
function authShellHtml(sub, inner) {
  return `<div class="shell">
    <header class="tbar"><a class="tb-brand auto" href="./"><span class="mk"></span><b>gideon</b></a><span class="tb-sub">${esc(sub)}</span><div class="sp"></div></header>
    <main class="auth-wrap"><div class="auth boxed">${inner}</div></main>
  </div>`;
}

function renderSignIn(message, { error = false } = {}) {
  app.innerHTML = authShellHtml(
    "sync",
    `${shHtml("Sign in", "", { cls: "flush", tag: "h1" })}
    <form class="in" id="signin">
      <p>See where you left off on your Kobo. Create the account here once, then use the same email and password on the device.</p>
      <div class="field"><label for="email">Email</label><input class="input" type="email" id="email" placeholder="you@example.com" autocomplete="email" required /></div>
      <div class="field"><label for="password">Password</label><input class="input" type="password" id="password" autocomplete="current-password" required minlength="6" /></div>
      <div class="note${error ? " err" : ""}" id="note" data-testid="note" role="status">${message ? esc(message) : ""}</div>
      <div class="btns">
        <button class="btn acc" type="submit" data-testid="signin">Sign in</button>
        <button class="btn" type="button" data-testid="create" id="create">Create account</button>
      </div>
    </form>
    <div class="foot"><a class="btn link sm" style="padding:0" href="./reset.html" data-testid="forgot">Forgot password?</a><span>Same account on your Kobo</span></div>`
  );

  const form = document.getElementById("signin");
  const note = document.getElementById("note");
  const emailEl = document.getElementById("email");
  const pwEl = document.getElementById("password");
  const buttons = form.querySelectorAll("button");

  async function submit(mode) {
    const email = emailEl.value.trim();
    const password = pwEl.value;
    if (!email || !password) return;
    buttons.forEach((b) => (b.disabled = true));
    note.className = "note";
    note.textContent = mode === "signup" ? "Creating account…" : "Signing in…";
    try {
      const session = mode === "signup" ? await signUp(email, password) : await signIn(email, password);
      await showDashboard(session);
    } catch (e) {
      note.className = "note err";
      note.textContent = e.message || "Sign-in failed.";
      buttons.forEach((b) => (b.disabled = false));
    }
  }

  form.addEventListener("submit", (e) => {
    e.preventDefault();
    submit("signin");
  });
  document.getElementById("create").addEventListener("click", () => submit("signup"));
}

// Progress numbers for a row: 1-based page, percent, and a compact label.
function progressMeta(r) {
  const total = r.total_pages || 0;
  const page = Math.min(r.current_page + 1, total || r.current_page + 1);
  const pct = total > 0 ? Math.round((page / total) * 100) : 0;
  return { pct, label: total > 0 ? `${page}/${total}` : `p.${page}` };
}

// One entry per series (like the Kobo shelf): its most-recently-read chapter is
// "where you are"; the full chapter list rides along for the expanded view.
// Series ordered by most recent activity.
function groupBySeries(rows) {
  const bySeries = new Map();
  for (const r of rows) {
    const { series } = parseKey(r.chapter_key);
    if (!bySeries.has(series)) bySeries.set(series, []);
    bySeries.get(series).push(r);
  }
  const groups = [...bySeries.entries()].map(([series, chapters]) => {
    const current = chapters.reduce((a, b) => (b.updated_at > a.updated_at ? b : a));
    return { series, current, chapters };
  });
  return groups.sort((a, b) => (a.current.updated_at < b.current.updated_at ? 1 : -1));
}

// --- reading stats --------------------------------------------------------
//
// Everything is derived from the `reading_progress` rows the device backs up
// (chapter_key, current_page, total_pages, updated_at) — no extra tables. A
// chapter is "finished" when the last page is reached; pages read is the
// 1-based page of each tracked chapter (a chapter's progress is attributed to
// the day it was last read). Charts are single-hue (the app accent as a
// light→dark ramp) since they show magnitude, not identity.

const pad2 = (n) => String(n).padStart(2, "0");
// Local calendar day of a timestamp, so the heatmap lines up with the reader's
// own days rather than UTC. `null` for an unparseable value.
function dayKey(iso) {
  const d = new Date(iso);
  if (!Number.isFinite(d.getTime())) return null;
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}
function dateFromKey(k) {
  const [y, m, d] = k.split("-").map(Number);
  return new Date(y, m - 1, d);
}
function keyFromDate(dt) {
  return `${dt.getFullYear()}-${pad2(dt.getMonth() + 1)}-${pad2(dt.getDate())}`;
}
function prevDayKey(k) {
  const dt = dateFromKey(k);
  dt.setDate(dt.getDate() - 1);
  return keyFromDate(dt);
}
function prettyDate(k) {
  return dateFromKey(k).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });
}

// Current streak (consecutive days up to today, or up to yesterday if today
// hasn't been read yet) and the longest run ever.
function streaks(daySet) {
  if (daySet.size === 0) return { current: 0, longest: 0 };
  const days = [...daySet].sort();
  let longest = 1;
  let run = 1;
  for (let i = 1; i < days.length; i++) {
    run = prevDayKey(days[i]) === days[i - 1] ? run + 1 : 1;
    longest = Math.max(longest, run);
  }
  const today = keyFromDate(new Date());
  let cursor = daySet.has(today) ? today : prevDayKey(today);
  let current = 0;
  while (daySet.has(cursor)) {
    current++;
    cursor = prevDayKey(cursor);
  }
  return { current, longest };
}

// A chapter is "finished" when the last page has been reached.
function isFinished(r) {
  return r.total_pages > 0 && r.current_page + 1 >= r.total_pages;
}

// Compact "3 days" / "5 hours" / "under an hour" for time-to-completion.
function humanDuration(ms) {
  const hours = ms / 3600000;
  if (hours < 1) return "under an hour";
  if (hours < 48) return `${Math.round(hours)} hour${Math.round(hours) === 1 ? "" : "s"}`;
  const days = Math.round(hours / 24);
  return `${days} day${days === 1 ? "" : "s"}`;
}

// Per-series insights for the library card, from the synced rows alone:
// first-read day (earliest started_at, falling back to updated_at for rows
// that predate migration 0004), completion across the *tracked* chapters, and
// — once every tracked chapter is finished — how long start-to-finish took.
function seriesInsights(g) {
  const startOf = (c) => c.started_at || c.updated_at;
  const started = g.chapters.map(startOf).sort()[0];
  const finished = g.chapters.filter(isFinished);
  const complete = g.chapters.length > 0 && finished.length === g.chapters.length;
  const lastFinish = finished.map((c) => c.updated_at).sort().at(-1);
  const span =
    complete && started && lastFinish
      ? humanDuration(Math.max(0, new Date(lastFinish) - new Date(started)))
      : null;
  const day = started ? dayKey(started) : null;
  return {
    firstRead: day ? prettyDate(day) : null,
    finished: finished.length,
    tracked: g.chapters.length,
    complete,
    span,
  };
}

// A series' cover: the first page of its numerically-first chapter with
// published page URLs. Empty map when nothing is published yet.
function coverBySeries(pageRows) {
  const best = new Map();
  for (const row of pageRows || []) {
    const url = row?.page_urls?.[0];
    if (!url || typeof row.chapter_key !== "string") continue;
    const { series } = parseKey(row.chapter_key);
    const prev = best.get(series);
    if (!prev || row.chapter_key.localeCompare(prev.key, undefined, { numeric: true }) < 0) {
      best.set(series, { key: row.chapter_key, url });
    }
  }
  return new Map([...best].map(([s, v]) => [s, v.url]));
}

function computeStats(rows) {
  const pagesOf = (r) => Math.min(r.current_page + 1, r.total_pages > 0 ? r.total_pages : r.current_page + 1);

  let finished = 0;
  let pages = 0;
  const series = new Set();
  const seriesFinished = new Map();
  const byDay = new Map();
  for (const r of rows) {
    const { series: s } = parseKey(r.chapter_key);
    series.add(s);
    pages += pagesOf(r);
    if (isFinished(r)) {
      finished++;
      seriesFinished.set(s, (seriesFinished.get(s) || 0) + 1);
    }
    const day = dayKey(r.updated_at);
    if (day) byDay.set(day, (byDay.get(day) || 0) + pagesOf(r));
  }
  const top = [...seriesFinished.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, 6)
    .map(([name, count]) => ({ name, count }));
  const dates = [...byDay.keys()].sort();
  const { current, longest } = streaks(new Set(byDay.keys()));
  return {
    chapters: rows.length,
    finished,
    pages,
    series: series.size,
    activeDays: byDay.size,
    firstDay: dates[0] || null,
    byDay,
    maxDay: Math.max(0, ...byDay.values()),
    top,
    currentStreak: current,
    longestStreak: longest,
  };
}

// The app's stat tiles: accent mark, big figure, label, qualifier.
function statTilesHtml(s, testid = "") {
  const tiles = [
    ["day streak", String(s.currentStreak), `best ${s.longestStreak}`],
    ["chapters read", String(s.finished), `${s.chapters} tracked`],
    ["pages read", s.pages.toLocaleString(), `${s.series} series`],
    ["active days", String(s.activeDays), s.firstDay ? `since ${prettyDate(s.firstDay)}` : ""],
  ];
  return `<div class="stats"${testid ? ` data-testid="${testid}"` : ""}>${tiles
    .map(
      ([label, val, sub]) => `
      <div class="stat" data-testid="stat"><i></i><b>${esc(val)}</b><span>${esc(label)}</span>${
        sub ? `<small>${esc(sub)}</small>` : ""
      }</div>`
    )
    .join("")}</div>`;
}

// GitHub-style calendar heatmap: one column per week, seven day-cells each,
// shaded by how many pages were read that day. Month labels ride above the
// columns where the month changes.
// Cut points the cells shade against: the 25th, 50th and 75th percentile of
// the days that had any reading. Scaling against the busiest day instead —
// which this did — means one 400-page afternoon against a habit of 30 drags
// every ordinary day onto level 1, leaving a pale wash with a single dark
// square. `heatmap_thresholds` in crates/gideon-core/src/stats.rs does the
// same arithmetic so the device and the dashboard shade a day identically.
// --- Today: the month calendar --------------------------------------------
//
// Ported from the device's Today screen (crates/gideon-render/src/calendar.rs),
// and it answers the same question: the heatmap says "how much, over months";
// this says "what was I reading, and for how many days running". A series
// read three evenings in a row is ONE bar three days wide — that continuity
// is the information, and three separate marks would throw it away.
//
// Monday-first columns, lanes so two series on one day stack instead of
// overlapping, and the leading edge of a run carries the accent so a bar
// that wraps a week reads as a continuation rather than a new book.

const CAL_LANES = 3;
const CAL_DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

// Days since 1970-01-01 for a civil date (month 1-12). No timezone in sight,
// because every day key here is already local civil — going through Date
// would drag one back in.
function daysFromCivil(y, m, d) {
  const year = y - (m <= 2 ? 1 : 0);
  const era = Math.floor(year / 400);
  const yoe = year - era * 400;
  const doy = Math.floor((153 * (m + (m > 2 ? -3 : 9)) + 2) / 5) + d - 1;
  const doe = yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy;
  return era * 146097 + doe - 719468;
}
const dayIndex = (key) => {
  const [y, m, d] = key.split("-").map(Number);
  return daysFromCivil(y, m, d);
};
// Monday-first column for a day index. Day 0 was a Thursday, so the shift
// is three.
const columnOf = (day) => (((day + 3) % 7) + 7) % 7;

// Which cells a month occupies: the Monday on or before the 1st, how many
// days it has, and the week rows it needs — four for a short February that
// starts on a Monday, six for a long month that starts on a Sunday.
function monthGrid(year, month) {
  const offset = (new Date(year, month, 1).getDay() + 6) % 7;
  const days = new Date(year, month + 1, 0).getDate();
  return {
    year,
    month,
    days,
    offset,
    weeks: Math.max(1, Math.ceil((offset + days) / 7)),
    firstCell: daysFromCivil(year, month + 1, 1) - offset,
  };
}

// Runs of consecutive days each series was read on.
function readingSpans(rows) {
  const bySeries = new Map();
  for (const r of rows) {
    const day = dayKey(r.updated_at);
    if (!day) continue;
    const series = parseKey(r.chapter_key).series;
    if (!bySeries.has(series)) bySeries.set(series, new Set());
    bySeries.get(series).add(day);
  }
  const spans = [];
  for (const [series, set] of bySeries) {
    let start = null;
    let prev = null;
    for (const key of [...set].sort()) {
      if (prev && prevDayKey(key) === prev) {
        prev = key;
        continue;
      }
      if (prev) spans.push({ series, start: dayIndex(start), end: dayIndex(prev) });
      start = key;
      prev = key;
    }
    if (prev) spans.push({ series, start: dayIndex(start), end: dayIndex(prev) });
  }
  return spans.sort((a, b) => a.start - b.start || a.series.localeCompare(b.series));
}

// Break spans into per-week segments and assign each a lane, greedily, in
// span order. A series keeps its lane across a week boundary when it can.
// A week busier than the cell is tall drops the piece rather than painting
// it over another series' bar.
function calSegments(spans, firstCell, weeks, lanes = CAL_LANES) {
  const lastCell = firstCell + weeks * 7 - 1;
  const occupied = Array.from({ length: weeks }, () => new Array(lanes).fill(null));
  const out = [];
  for (const span of spans) {
    const start = Math.max(span.start, firstCell);
    const end = Math.min(span.end, lastCell);
    if (start > end) continue;
    let day = start;
    let preferred = null;
    while (day <= end) {
      const week = Math.floor((day - firstCell) / 7);
      const from = columnOf(day);
      const pieceEnd = Math.min(end, firstCell + week * 7 + 6);
      const to = columnOf(pieceEnd);
      const free = [];
      for (let l = 0; l < lanes; l++) {
        if (occupied[week][l] === null || occupied[week][l] < from) free.push(l);
      }
      if (!free.length) {
        day = pieceEnd + 1;
        continue;
      }
      const lane = free.includes(preferred) ? preferred : free[0];
      occupied[week][lane] = to;
      preferred = lane;
      out.push({
        series: span.series,
        week,
        from,
        to,
        lane,
        continuesBefore: start < day,
        continuesAfter: pieceEnd < end,
      });
      day = pieceEnd + 1;
    }
  }
  return out;
}

function calendarHtml(rows, grid) {
  const segs = calSegments(readingSpans(rows), grid.firstCell, grid.weeks);
  const today = keyFromDate(new Date());
  const heads = CAL_DAYS.map((d) => `<div class="cal-head">${d}</div>`).join("");
  // Each series keeps one tint (status, genre or wash) wherever it appears.
  const tint = (name) => [...name].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 7) % 3;
  const weeks = [];
  for (let w = 0; w < grid.weeks; w++) {
    const cells = [];
    for (let c = 0; c < 7; c++) {
      const n = w * 7 + c - grid.offset + 1;
      const inside = n >= 1 && n <= grid.days;
      const key = inside ? `${grid.year}-${pad2(grid.month + 1)}-${pad2(n)}` : "";
      const isToday = inside && key === today;
      cells.push(
        `<div class="cal-day${inside ? "" : " outside"}${isToday ? " today" : ""}"${
          inside ? ` data-testid="cal-day" data-day="${key}"` : ""
        }>${inside ? `<b class="cal-num">${n}</b>` : ""}</div>`
      );
    }
    const bars = segs
      .filter((sg) => sg.week === w)
      .map(
        (sg) => `<button class="cal-bar t${tint(sg.series)}${sg.continuesBefore ? " cont" : ""}" data-testid="cal-bar"
          data-series="${esc(sg.series)}" title="${esc(displayTitle(sg.series))}"
          style="grid-column:${sg.from + 1}/${sg.to + 2};grid-row:${sg.lane + 1}"
        ><span>${esc(displayTitle(sg.series))}</span></button>`
      )
      .join("");
    weeks.push(
      `<div class="cal-week"><div class="cal-days">${cells.join("")}</div>
        <div class="cal-bars">${bars}</div></div>`
    );
  }
  return `<div class="cal" data-testid="calendar">
    <div class="cal-heads">${heads}</div>${weeks.join("")}</div>`;
}

function heatmapLevels(byDay) {
  const counts = [...byDay.values()].filter((v) => v > 0).sort((a, b) => a - b);
  if (!counts.length) return [0, 0, 0];
  const at = (pct) => counts[Math.min(counts.length - 1, Math.floor((pct * counts.length) / 100))];
  return [at(25), at(50), at(75)];
}

// Level 0..4 for a day, against those cut points. All three equal means every
// active day read the same amount: nothing to rank, so they share one mid tone
// rather than all collapsing onto the palest.
function heatmapLevel(val, levels) {
  if (!val) return 0;
  if (levels[0] === levels[2]) return 3;
  if (val <= levels[0]) return 1;
  if (val <= levels[1]) return 2;
  if (val <= levels[2]) return 3;
  return 4;
}

function heatmapHtml(s) {
  const WEEKS = 26;
  const levels = heatmapLevels(s.byDay);
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const start = new Date(today);
  start.setDate(start.getDate() - (WEEKS * 7 - 1));
  start.setDate(start.getDate() - start.getDay()); // back to Sunday
  const months = [];
  const cols = [];
  const cursor = new Date(start);
  let lastMonth = -1;
  let total = 0;
  while (cursor <= today) {
    const colMonth = cursor.getMonth();
    // Label a month at its first column, but skip the very first column (it's a
    // partial month whose label would collide with the next one).
    const showLabel = cols.length > 0 && colMonth !== lastMonth;
    months.push(
      `<span class="hm-mon">${showLabel ? esc(cursor.toLocaleDateString(undefined, { month: "short" })) : ""}</span>`
    );
    lastMonth = colMonth;
    const cells = [];
    for (let d = 0; d < 7; d++) {
      if (cursor > today) {
        cells.push(`<span class="hm-cell hm-pad"></span>`);
      } else {
        const key = keyFromDate(cursor);
        const val = s.byDay.get(key) || 0;
        total += val;
        const lvl = heatmapLevel(val, levels);
        const label = val ? `${val} page${val === 1 ? "" : "s"} · ${prettyDate(key)}` : `No reading · ${prettyDate(key)}`;
        cells.push(`<span class="hm-cell lvl-${lvl}" title="${esc(label)}"></span>`);
      }
      cursor.setDate(cursor.getDate() + 1);
    }
    cols.push(`<div class="hm-col">${cells.join("")}</div>`);
  }
  return `<div class="heat" style="--weeks:${cols.length}">
      <div class="hm-months" aria-hidden="true">${months.join("")}</div>
      <div class="heatmap" data-testid="heatmap" role="img" aria-label="Pages read per day, last six months">${cols.join("")}</div>
      <div class="hm-legend">Less ${[0, 1, 2, 3, 4]
        .map((l) => `<span class="hm-cell lvl-${l}"></span>`)
        .join("")} More<span class="sp"></span><span>${total.toLocaleString()} pages · last 6 months</span></div>
    </div>`;
}

function topSeriesHtml(s) {
  if (!s.top.length) return "";
  const max = s.top[0].count || 1;
  const rows = s.top
    .map(
      (t) => `
      <div class="meter" data-testid="top-series">
        <div class="h"><span title="${esc(displayTitle(t.name))}">${esc(displayTitle(t.name))}</span><b class="num">${t.count}</b></div>
        <span class="bar"><i style="width:${Math.round((t.count / max) * 100)}%"></i></span>
      </div>`
    )
    .join("");
  return `<section class="sec">${shHtml("Most read", "chapters")}${rows}</section>`;
}

// One row per book (series), newest first — its most-recent chapter is where
// you are. Showing every chapter here was too cluttered; the Library tab has
// the per-chapter breakdown. Tapping opens the series' latest chapter.
function recentHtml(groups, covers = state.covers || new Map(), limit = 6) {
  if (!groups.length) return "";
  const items = groups
    .slice(0, limit)
    .map((g) => {
      const m = progressMeta(g.current);
      const title = displayTitle(g.series);
      const ins = seriesInsights(g);
      return `
        <button class="lrow compact" data-testid="chapter" data-key="${esc(g.current.chapter_key)}">
          ${coverHtml(covers.get(g.series), title)}
          <span class="lm">
            <span class="l1"><b class="ell">${esc(title)}</b><span class="r muted">${esc(timeAgo(g.current.updated_at))}</span></span>
            <span class="l2">${scoreHtml(seriesRating(g.series))}<span class="chip">${ins.complete ? "Completed" : "Reading"}</span><span class="r">${ins.finished} / ${ins.tracked} ch</span></span>
            <span class="l3"><span class="bar thin${ins.complete ? " done" : ""}"><i style="width:${m.pct}%"></i></span><span class="pg num">p. ${esc(m.label)}</span></span>
          </span>
        </button>`;
    })
    .join("");
  return `<section class="sec">${shHtml("Recently read")}<div class="list">${items}</div></section>`;
}

// Enqueue-a-title panel + the list of what's still waiting on the device.
function sendRowHtml(s) {
  const isFile = s.kind === "file";
  const failed = s.status === "failed";
  const ext = isFile ? (String(s.title).match(/\.(epub|pdf|cbz)$/i)?.[1] || "file").toUpperCase() : "";
  const art = s.cover_url
    ? `<img class="cv" src="${esc(s.cover_url)}" alt="" loading="lazy" referrerpolicy="no-referrer" />`
    : isFile
      ? `<span class="ficon" aria-hidden="true">${esc(ext)}</span>`
      : "";
  const meta = failed
    ? `<span class="err" data-testid="send-error">${esc(s.error || "the Kobo couldn't save it")}</span>`
    : isFile
      ? `<small class="muted">${esc(fmtBytes(s.file_size))} · ${esc(timeAgo(s.created_at))}</small>`
      : `<small class="muted">title · ${esc(timeAgo(s.created_at))}</small>`;
  return `
        <div class="srow${failed ? " fail" : ""}" data-testid="send-item" data-kind="${esc(s.kind || "title")}"${failed ? ' data-status="failed"' : ""}>
          ${art}
          <span class="t"><b class="ell" style="display:block">${esc(s.title)}</b>${meta}</span>
          ${failed ? `<span class="chip bad">Failed</span>` : ""}
          <button class="ico" data-id="${esc(s.id)}" data-path="${esc(s.file_path || "")}" data-testid="send-remove" aria-label="Remove ${esc(s.title)}">${icon("close")}</button>
        </div>`;
}

function sendPanelHtml(sends) {
  const list = sends.length
    ? `<div class="list" style="margin-top:12px">${sends.map(sendRowHtml).join("")}</div>`
    : `<p class="hint">Type a manga title and it shows up on the Kobo as a notification; tap it there to search your sources and add it. Or send a file: an EPUB or PDF lands in the Kobo's own library, a CBZ in gideon's.</p>`;
  const waiting = sends.filter((x) => x.status !== "failed").length;
  return `<section class="sec" id="send" data-testid="send-panel">
    ${shHtml("Send to Kobo", waiting ? `${waiting} waiting` : "")}
    <div class="form">
      <form class="inline" id="send-form">
        <input class="input" type="text" id="send-title" data-testid="send-input" placeholder="Manga title…" aria-label="Manga title" maxlength="512" autocomplete="off" />
        <button class="btn acc" type="submit" data-testid="send-btn">Send</button>
      </form>
      <div class="inline">
        <input type="file" id="send-file" data-testid="send-file" accept=".epub,.pdf,.cbz,application/epub+zip,application/pdf" hidden />
        <button class="btn" type="button" id="send-file-btn" data-testid="send-file-btn">${icon("file")}Send a file…</button>
        <span class="hint" style="margin:0">EPUB, PDF or CBZ, up to 50 MB</span>
      </div>
      <div class="note err" id="send-note" data-testid="send-note" role="status"></div>
    </div>
    ${list}
  </section>`;
}

// --- Today view -------------------------------------------------------------
//
// The landing page, like the Kobo app's Today: what you're in the middle of,
// then the month you've just read.

function calMonth() {
  const now = new Date();
  const c = state.calMonth || { year: now.getFullYear(), month: now.getMonth() };
  return monthGrid(c.year, c.month);
}

function shiftMonth(by) {
  const g = calMonth();
  const d = new Date(g.year, g.month + by, 1);
  state.calMonth = { year: d.getFullYear(), month: d.getMonth() };
}

const MONTH_NAMES = [
  "January", "February", "March", "April", "May", "June",
  "July", "August", "September", "October", "November", "December",
];

// The one you're in the middle of: cover, chapter, progress, one tap back in.
function continueHtml(groups, covers) {
  const g = groups
    .slice()
    .sort((a, b) => new Date(b.current.updated_at) - new Date(a.current.updated_at))[0];
  if (!g) return "";
  const title = displayTitle(g.series);
  const { chapter } = parseKey(g.current.chapter_key);
  const meta = progressMeta(g.current);
  const total = g.current.total_pages || 0;
  const where = [
    chapter ? displayTitle(chapter) : null,
    total ? `page ${Math.min(g.current.current_page + 1, total)} of ${total}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return `<section class="sec" data-testid="today-continue">
    ${shHtml("Continue")}
    <button class="cont" data-testid="continue" data-key="${esc(g.current.chapter_key)}" aria-label="Resume ${esc(title)}">
      ${coverHtml(covers.get(g.series), title)}
      <span class="lm">
        <span class="t">${esc(title)}</span>
        ${where ? `<span class="sub">${esc(where)}</span>` : ""}
        <span class="l3"><span class="bar"><i style="width:${meta.pct}%"></i></span><span class="pg num">${meta.pct}%</span></span>
        <span class="sub">${esc(timeAgo(g.current.updated_at))}</span>
        <span class="go"><span class="btn acc" aria-hidden="true">Resume</span></span>
      </span>
    </button>
  </section>`;
}

function viewToday(stats, groups, covers, rows) {
  const grid = calMonth();
  const now = new Date();
  const isThisMonth = grid.year === now.getFullYear() && grid.month === now.getMonth();
  const prefix = `${grid.year}-${pad2(grid.month + 1)}-`;
  const read = [...stats.byDay.keys()].filter((k) => k.startsWith(prefix)).length;
  const nav = `${isThisMonth ? "" : `<button class="btn sm" data-cal="today" data-testid="cal-today">Today</button>`}
    <button class="btn sm" data-cal="prev" data-testid="cal-prev" aria-label="Previous month">‹</button>
    <button class="btn sm" data-cal="next" data-testid="cal-next" aria-label="Next month">›</button>`;
  return `<div class="two">
    <div>
      <section class="sec">${statTilesHtml(stats, "today-head")}</section>
      <section class="sec">
        ${shHtml(`<span data-testid="cal-month">${esc(MONTH_NAMES[grid.month])} ${grid.year}</span>`, nav)}
        ${calendarHtml(rows, grid)}
        <div class="cal-foot" data-testid="cal-foot">${
          read ? `Read on ${read} day${read === 1 ? "" : "s"} this month` : "Nothing read this month yet"
        }</div>
      </section>
    </div>
    <div class="first-narrow">
      ${continueHtml(groups, covers)}
      ${recentHtml(groups.slice(1), covers, 5)}
    </div>
  </div>`;
}

function viewStats(stats, groups, sends) {
  return `<div class="two">
    <div>
      <section class="sec">${statTilesHtml(stats)}</section>
      <section class="sec">${shHtml("Reading activity", "last 6 months")}${heatmapHtml(stats)}</section>
      ${topSeriesHtml(stats)}
      ${recentHtml(groups)}
    </div>
    <div>
      ${sendPanelHtml(sends)}
      ${catalogPanelHtml(state.catalogs || [])}
    </div>
  </div>`;
}

// --- Discover view ----------------------------------------------------------

// Whether a title is already on its way to the Kobo (sent this session, or
// still pending in the queue) — shared by every card grid.
function isQueued(title) {
  const key = normTitle(title);
  return !!(
    state.sentTitles?.has(key) || (state.sends || []).some((s) => normTitle(s.title) === key)
  );
}

function recCardHtml(rec) {
  const sent = isQueued(rec.title);
  return `
    <div class="gcell" data-testid="rec-card">
      <button class="open" data-testid="rec-open" title="${esc(rec.title)}"
        data-id="${esc(rec.id || "")}" data-title="${esc(rec.title)}">
        ${coverHtml(rec.cover, rec.title)}
        <span class="t">${esc(rec.title)}</span>
      </button>
      <div class="m">${scoreHtml(rec.score)}<span class="muted">Manga</span></div>
      ${rec.reason ? `<div class="why">${esc(rec.reason)}</div>` : ""}
      <button class="btn sm${sent ? "" : " acc"}" data-testid="rec-send"
        data-title="${esc(rec.title)}" data-cover="${esc(rec.cover || "")}" ${sent ? "disabled" : ""}>
        ${sent ? "Sent to Kobo ✓" : "Send to Kobo"}
      </button>
    </div>`;
}

// A labelled rail — used for search results. The Discover rail itself is
// labelled by the selected pill.
function recSectionHtml(label, recs, testid) {
  if (!recs.length) return "";
  return `<section class="sec">${shHtml(esc(label), `${recs.length}`)}${railHtml(recs, testid)}</section>`;
}

// The library rail: one row of cover cards, scrolling left to right.
function railHtml(cards, testid) {
  return `<div class="rail" data-testid="${testid}">${cards.map(recCardHtml).join("")}</div>`;
}

const loadingHtml = (testid, text, id = "") =>
  `<div class="disc-loading" data-testid="${testid}" role="status"><span class="spinner" aria-hidden="true"></span><span${
    id ? ` id="${id}"` : ""
  }>${esc(text)}</span></div>`;

// The search box sits above everything on the Discover tab; results replace
// the pills + rail until cleared.
function searchPanelHtml() {
  const s = state.search;
  return `<form class="inline search sec" id="search-form" role="search">
      <input class="input" type="search" id="search-q" data-testid="search-input" placeholder="Search manga…"
        aria-label="Search manga" autocomplete="off" value="${esc(s?.q || "")}" />
      <button class="btn" type="submit" data-testid="search-btn">${icon("search")}<span>Search</span></button>
      ${s ? `<button class="btn link" type="button" id="search-clear" data-testid="search-clear">Clear</button>` : ""}
    </form>`;
}

function searchResultsHtml() {
  const s = state.search;
  if (s.phase === "loading") {
    return `<section class="sec">${shHtml(`Results for “${esc(s.q)}”`)}${loadingHtml("search-loading", "Searching…")}</section>`;
  }
  if (s.phase === "error") {
    return `<div class="note err" data-testid="search-error">${esc(s.error)}</div>`;
  }
  return recSectionHtml(`Results for “${s.q}”`, s.cards, "search-results");
}

// The pills: square toggles that wrap; the selected one labels the rail.
function pillsHtml() {
  const cur = currentPill();
  return `<div class="pills" role="tablist" aria-label="Picks" data-testid="disc-pills">${discPills()
    .map(
      (p) => `<button type="button" class="pill ${p.id === cur ? "on" : ""}" role="tab"
        aria-selected="${p.id === cur}" data-pill="${esc(p.id)}"
        data-testid="${esc(pillTestId(p.id))}">${esc(p.label)}</button>`
    )
    .join("")}</div>`;
}

// What the selected pill is showing right now — recommendations and rankings
// collapsed into one shape so the rail renders them identically.
function railState() {
  const pill = currentPill();
  if (pill !== "foryou") return state.rails[pill] || { phase: "loading" };
  if (!malConn()) return { phase: "connect" };
  const d = state.discover;
  if (!d || d.phase === "loading") return { phase: "loading", status: d?.status };
  if (d.phase === "error") return { phase: "error", error: d.error };
  return { phase: "done", cards: [...d.recs.sources, ...d.recs.similar] };
}

const PILL_NOTES = {
  foryou: "from your reading and your MAL list",
  trending: "most read on MyAnimeList",
  top: "highest scored on MyAnimeList",
};

function discBodyHtml() {
  const s = railState();
  const pill = currentPill();
  const label = discPills().find((p) => p.id === pill)?.label || "";
  let body;
  if (s.phase === "connect") {
    body = connectCardHtml();
  } else if (s.phase === "loading") {
    body = loadingHtml("disc-loading", s.status || "Loading…", "disc-status");
  } else if (s.phase === "error") {
    body = `<div class="note err" data-testid="disc-error">${esc(s.error)}
      <button class="btn sm" id="disc-retry" data-testid="disc-retry">Retry</button></div>`;
  } else {
    body = railHtml(s.cards, "disc-rail");
  }
  const note = PILL_NOTES[pill] || (pill.startsWith("genre:") ? "top manga in this genre" : "");
  return `${shHtml(esc(label), esc(note))}${pillsHtml()}<div style="margin-top:14px">${body}</div>`;
}

// One-shot MAL notices (connect success/failure), rendered at the top of
// the Discover tab wherever it is in its lifecycle.
function malNoticesHtml() {
  const toast = state.malToast
    ? `<div class="note sec" data-testid="mal-toast" role="status">${esc(state.malToast)}</div>`
    : "";
  const err = state.malError
    ? `<div class="note err sec" data-testid="mal-error" role="alert">${esc(state.malError)}</div>`
    : "";
  return toast + err;
}

// The one-time gateway: shown until the account is connected, and again only
// when the connection dies and needs a re-auth.
function connectCardHtml() {
  return `<div class="connect-card" data-testid="mal-connect-card">
    ${shHtml("Connect MyAnimeList", "", { cls: "flush" })}
    <div class="in">
      <p>Connect your MyAnimeList and this rail fills with personal manga picks, from what you've read and what you've watched. Private lists included.</p>
      <ul><li>Tokens stay in this browser, keyed to your gideon account</li><li>Optional: write your Kobo reading back to your MAL list</li></ul>
      <div class="btns"><button class="btn acc" id="mal-connect" data-testid="mal-connect">Connect MyAnimeList</button><span class="hint" style="margin:0">Opens myanimelist.net to sign in</span></div>
    </div>
  </div>`;
}

// Once connected the account sits in its own section at the bottom of the
// tab, holding the sync action and Disconnect.
function malFooterHtml() {
  const conn = malConn();
  return `<section class="sec" id="mal" data-testid="mal-connected">
    ${shHtml(`<span data-testid="mal-badge">MyAnimeList</span>`, `<span class="chip">Connected</span>`)}
    <div class="inline" style="flex-wrap:wrap">
      ${conn.username ? `<span class="mal-user">${esc(conn.username)}</span>` : ""}
      <span class="sp"></span>
      <button class="btn" id="mal-sync" data-testid="mal-sync">Sync Kobo reading</button>
      <button class="btn" id="mal-disconnect" data-testid="mal-disconnect">Disconnect</button>
    </div>
    <div id="mal-sync-body" style="margin-top:10px">${malSyncBodyHtml()}</div>
  </section>`;
}

// The sync progress/report area inside the connected panel — patched in
// place (like Browse) so running progress never wipes other inputs.
function malSyncBodyHtml() {
  const s = state.malSync;
  if (!s) return "";
  if (s.phase === "running") {
    return loadingHtml("mal-sync-running", s.note || "Syncing…");
  }
  if (s.phase === "error") {
    return `<div class="note err" data-testid="mal-sync-error">${esc(s.error)}</div>${malSyncReportHtml(s.report)}`;
  }
  const count = (o) => (s.report || []).filter((r) => r.outcome === o).length;
  const extra = [
    count("flagged") && `${count("flagged")} to check`,
    count("unmatched") && `${count("unmatched")} not matched`,
    count("retry-later") && `${count("retry-later")} to retry later`,
  ].filter(Boolean);
  return `<div class="note" data-testid="mal-sync-done">Done: ${s.updated} update${s.updated === 1 ? "" : "s"} written to your MyAnimeList list.${
    extra.length ? ` ${esc(extra.join(" · "))}.` : ""
  }</div>${malSyncReportHtml(s.report)}`;
}

const SYNC_OUTCOME_LABEL = {
  updated: "updated",
  kept: "kept",
  flagged: "check",
  unmatched: "unmatched",
  "retry-later": "retry later",
  failed: "failed",
  matched: "matched",
};
// Chip tone per outcome: plain for writes, outlined for no-ops, genre tint
// for "look at this", danger for misses and failures.
const SYNC_CHIP = {
  updated: "",
  matched: "",
  kept: "line",
  flagged: "gn",
  "retry-later": "gn",
  unmatched: "bad",
  failed: "bad",
};

function malSyncReportHtml(report) {
  if (!report?.length) return "";
  const rows = report
    .map(
      (r) => `<div class="sync-item" data-testid="mal-sync-item" data-outcome="${esc(r.outcome)}">
        <div class="srow sync-row sync-${esc(r.outcome)}" data-testid="mal-sync-row">
          <span class="chip ${SYNC_CHIP[r.outcome] ?? "line"}">${esc(SYNC_OUTCOME_LABEL[r.outcome] || r.outcome)}</span>
          <b class="ell">${esc(r.title)}</b>
          <span class="r ell" title="${esc(r.note || "")}">${esc(r.note || "")}</span>${
            r.pick && r.series
              ? `<button class="btn sm" data-testid="mal-match-open" data-series="${esc(r.series)}">Match</button>`
              : ""
          }
        </div>
      </div>`
    )
    .join("");
  return `<div class="list" style="margin-top:8px" data-testid="mal-sync-report">${rows}</div>`;
}

// --- "Match on MyAnimeList" picker ---------------------------------------------
//
// For a series the matcher couldn't place (or only guessed): a small inline
// search, prefilled with the series title, listing MAL's candidates; the
// reader picks one or says it isn't on MAL. Saved as a 'user' match, which
// every device then uses and no automatic match ever replaces. Works the same
// inside the sync report and in a library series' sheet (one delegated
// handler below), so it survives the report being re-rendered.

function malPickerHtml(series) {
  const q = parseSeries(series).core;
  return `<div class="mal-picker" data-testid="mal-picker" data-series="${esc(series)}">
    <form class="inline" data-testid="mal-picker-form" role="search">
      <input class="input" type="search" name="q" value="${esc(q)}" data-testid="mal-picker-q" aria-label="Search MyAnimeList" autocomplete="off" />
      <button class="btn" type="submit">Search</button>
    </form>
    <div class="mal-picker-results" data-testid="mal-picker-results"></div>
    <div class="inline">
      <button class="btn link sm" type="button" data-testid="mal-match-none">Not on MyAnimeList</button>
      <span class="muted" data-testid="mal-picker-note"></span>
    </div>
  </div>`;
}

function malPickerResultsHtml(cands) {
  if (!cands.length) return `<p class="hint">No results — try another spelling.</p>`;
  return `<div class="list">${cands
    .map(
      (c) => `<button class="srow mal-pick" type="button" data-testid="mal-match-pick" data-id="${c.id}" data-title="${esc(c.title)}">
        ${coverHtml(c.picture, c.title)}
        <span class="t">
          <b class="ell">${esc(c.title)}</b>
          ${c.en && c.en !== c.title ? `<small class="ell muted">${esc(c.en)}</small>` : ""}
          <small class="ell muted">${esc((c.media_type || "manga").replace(/_/g, " "))}${
            c.num_chapters ? ` · ${c.num_chapters} ch` : ""
          }</small>
        </span>
      </button>`
    )
    .join("")}</div>`;
}

async function runMalPickerSearch(picker) {
  const q = picker.querySelector('[data-testid="mal-picker-q"]').value.trim();
  const out = picker.querySelector('[data-testid="mal-picker-results"]');
  if (q.length < 3) {
    out.innerHTML = `<p class="hint">Type at least 3 letters.</p>`;
    return;
  }
  out.innerHTML = loadingHtml("mal-picker-loading", "Searching…");
  try {
    const nodes = await malSearchWithBackoff(q);
    // Best first, by the same scoring the sync uses.
    out.innerHTML = malPickerResultsHtml(pickBest(parseSeries(q), nodes).candidates);
  } catch (e) {
    out.innerHTML = `<div class="note err">${esc(e.message || "Search failed — try again.")}</div>`;
  }
}

async function saveMalPick(picker, pick) {
  const series = picker.getAttribute("data-series");
  const note = picker.querySelector('[data-testid="mal-picker-note"]');
  picker.querySelectorAll("button").forEach((b) => (b.disabled = true));
  try {
    await saveMalMatch(series, { ...pick, confidence: pick.mal_id ? 1 : null, source: "user" });
  } catch (e) {
    picker.querySelectorAll("button").forEach((b) => (b.disabled = false));
    note.textContent = e.message || "Couldn't save — try again.";
    return;
  }
  const msg = pick.mal_id
    ? `matched to “${pick.title}” — sync again to update MAL`
    : "marked as not on MyAnimeList";
  const row = state.malSync?.report?.find((r) => r.series === series);
  if (row) Object.assign(row, { outcome: "matched", note: `you ${msg}`, pick: false });
  if (picker.closest("#sheet-backdrop")) {
    picker.outerHTML = `<div class="note mal-saved" data-testid="mal-picker-saved">Saved: ${esc(msg)}.</div>`;
  } else {
    patchMalSync();
  }
}

document.addEventListener("click", (e) => {
  const open = e.target.closest?.('[data-testid="mal-match-open"]');
  if (open) {
    const item = open.closest('[data-testid="mal-sync-item"]');
    const existing = item?.querySelector('[data-testid="mal-picker"]');
    if (existing) {
      existing.remove();
      return;
    }
    item?.insertAdjacentHTML("beforeend", malPickerHtml(open.getAttribute("data-series")));
    const picker = item?.querySelector('[data-testid="mal-picker"]');
    if (picker) runMalPickerSearch(picker);
    return;
  }
  const pick = e.target.closest?.('[data-testid="mal-match-pick"]');
  if (pick) {
    saveMalPick(pick.closest('[data-testid="mal-picker"]'), {
      mal_id: Number(pick.getAttribute("data-id")),
      title: pick.getAttribute("data-title"),
    });
    return;
  }
  const none = e.target.closest?.('[data-testid="mal-match-none"]');
  if (none) saveMalPick(none.closest('[data-testid="mal-picker"]'), { mal_id: null, title: null });
});

document.addEventListener("submit", (e) => {
  const form = e.target.closest?.('[data-testid="mal-picker-form"]');
  if (!form) return;
  e.preventDefault();
  runMalPickerSearch(form.closest('[data-testid="mal-picker"]'));
});

function patchMalSync() {
  const el = document.getElementById("mal-sync-body");
  if (el) el.innerHTML = malSyncBodyHtml();
}

// Search results replace the rail until cleared; otherwise the tab is the
// pills and the single library rail underneath them, with the connected
// MyAnimeList account in its own section below.
function viewDiscover() {
  const search = searchPanelHtml();
  if (state.search) return `${search}${searchResultsHtml()}`;
  const notices = malNoticesHtml();
  // Not connected, the offer follows you across every pill as a slim strip —
  // except on "For you", where the rail itself is already making the offer.
  const footer = malConn()
    ? malFooterHtml()
    : currentPill() === "foryou"
      ? ""
      : `<section class="sec" id="mal" data-testid="mal-connect-strip">
          ${shHtml("MyAnimeList")}
          <div class="inline" style="flex-wrap:wrap">
            <span class="hint" style="margin:0;flex:1;min-width:180px">Connect MyAnimeList for picks made from what you read and watch.</span>
            <button class="btn acc" id="mal-connect" data-testid="mal-connect">Connect</button>
          </div>
        </section>`;
  return `${search}${notices}
    <section class="sec"><div id="disc-body">${discBodyHtml()}</div></section>
    ${footer}`;
}

// One library row (the app's draw_library_row): cover, title and when, score
// + status + facts, progress and page. It is a <details>: below 1200px a tap
// expands the chapter list; at 1200px and up a click selects it into the
// inspector and a double-click or Enter opens the reader.
function chapterRowsHtml(g) {
  return g.chapters
    .slice()
    .sort((a, b) => a.chapter_key.localeCompare(b.chapter_key, undefined, { numeric: true }))
    .map((c) => {
      const m = progressMeta(c);
      const cur = c.chapter_key === g.current.chapter_key;
      return `
        <button class="chap${cur ? " cur" : isFinished(c) ? " read" : ""}" data-testid="chapter" data-key="${esc(c.chapter_key)}">
          <span class="sub-title">${esc(displayTitle(parseKey(c.chapter_key).chapter))}</span>
          <span class="bar thin${isFinished(c) ? " done" : ""}"><i style="width:${m.pct}%"></i></span>
          <span class="pct num">${esc(m.label)}</span>
        </button>`;
    })
    .join("");
}

function libraryCardHtml(g, covers, hidden) {
  const { chapter } = parseKey(g.current.chapter_key);
  const meta = progressMeta(g.current);
  const ins = seriesInsights(g);
  const title = displayTitle(g.series);
  const status = ins.complete
    ? `<span class="chip" data-testid="completed">Completed</span>`
    : `<span class="chip">Reading</span>`;
  const sel = state.selSeries === g.series;
  return `
    <details class="item${sel ? " sel" : ""}${hidden ? " is-hidden" : ""}" data-testid="item" data-series="${esc(g.series)}">
      <summary class="lrow" aria-label="${esc(title)}">
        ${coverHtml(covers.get(g.series), title)}
        <span class="lm">
          <span class="l1"><b>${esc(title)}</b><span class="r muted">${esc(timeAgo(g.current.updated_at))}</span></span>
          <span class="l2">${scoreHtml(seriesRating(g.series), "rating")}${status}${malChipHtml(g.series)}${
            ins.complete && ins.span ? `<span class="gen hide-sm muted">finished in ${esc(ins.span)}</span>` : ""
          }<span class="r">${chapter ? `${esc(displayTitle(chapter))} · ` : ""}<span class="num">${ins.finished} / ${ins.tracked}</span> ch</span></span>
          <span class="l3"><span class="bar${ins.complete ? " done" : ""}"><i style="width:${meta.pct}%"></i></span><span class="pg num">p. ${esc(meta.label)}</span>${
            ins.firstRead ? `<span class="r muted hide-sm">first read ${esc(ins.firstRead)}</span>` : ""
          }</span>
        </span>
        <span class="chev" aria-hidden="true">›</span>
      </summary>
      <div class="chapters" data-testid="chapters">${chapterRowsHtml(g)}</div>
    </details>`;
}

// One shelf cell: cover art (or a lettered placeholder), title, score and
// chapter, a thin progress bar. Tapping opens the series' current chapter.
function tileHtml(g, covers) {
  const title = displayTitle(g.series);
  const m = progressMeta(g.current);
  const ins = seriesInsights(g);
  const { chapter } = parseKey(g.current.chapter_key);
  return `
    <button class="gcell" data-testid="tile" data-key="${esc(g.current.chapter_key)}" title="${esc(title)}">
      <span class="art">${coverHtml(covers.get(g.series), title)}${
        ins.complete ? `<span class="done-mark" title="Completed">✓</span>` : ""
      }</span>
      <span class="t">${esc(title)}</span>
      <span class="m">${scoreHtml(seriesRating(g.series))}<span class="muted ell">${esc(displayTitle(chapter || ""))}</span></span>
      <span class="bar${ins.complete ? " done" : ""}"><i style="width:${m.pct}%"></i></span>
      ${malTileHtml(g.series)}
    </button>`;
}

// MyAnimeList's chapter count for a series, when the account is connected
// and MAL lists it: a chip on a list row, a line under a shelf cell. Empty
// otherwise.
function malProgressText(series) {
  const e = malEntryForSeries(series);
  if (e) return e.status === "completed" ? "MAL · Completed" : `MAL · ${malChapters(e)}`;
  const mal = seriesMalProgress(series);
  if (!mal) return "";
  return mal.status === "completed" ? "MAL · Completed" : `MAL · Ch ${mal.chapters}`;
}

// A MAL entry's cover: MyAnimeList's picture, or a framed title card. Both
// are drawn "not here" (lighter, dashed), as on the desktop and Kobo.
function malCoverHtml(e, cls = "") {
  return e.cover_url
    ? `<img class="cv mal ${cls}" src="${esc(e.cover_url)}" alt="" loading="lazy" referrerpolicy="no-referrer" />`
    : `<span class="cv mal ${cls}" aria-hidden="true">${esc(e.title)}</span>`;
}

// One MAL entry not read on a device: a list row (status, "Ch N of M" and a
// hatched bar) that opens its sheet.
function malRowHtml(e) {
  const shared = malSharedChapters(e).length;
  return `
    <button class="lrow mal-row" data-testid="mal-item" data-mal="${e.mal_id}" aria-label="${esc(e.title)}">
      ${malCoverHtml(e)}
      <span class="lm">
        <span class="l1"><b>${esc(e.title)}</b></span>
        <span class="l2"><span class="chip out">MAL · ${esc(malStatus(e))}</span><span class="chip line">${
          shared ? `${shared} chapter${shared === 1 ? "" : "s"} to read` : "not on a device"
        }</span><span class="r">${esc(malNext(e))}</span></span>
        <span class="l3"><span class="bar mal" data-testid="mal-bar"><i style="width:${malPct(e)}%"></i></span><span class="pg num" data-testid="mal-count">${esc(malChapters(e))}</span></span>
      </span>
      <span class="chev" aria-hidden="true">›</span>
    </button>`;
}

// Its shelf cell.
function malCellHtml(e) {
  return `
    <button class="gcell mal-tile" data-testid="mal-tile" data-mal="${e.mal_id}" title="${esc(e.title)}">
      <span class="art">${malCoverHtml(e)}</span>
      <span class="t">${esc(e.title)}</span>
      <span class="bar mal"><i style="width:${malPct(e)}%"></i></span>
      <span class="tile-mal muted ell">MAL · ${esc(malChapters(e))}</span>
    </button>`;
}
function malChipHtml(series) {
  const text = malProgressText(series);
  return text
    ? `<span class="chip line" data-testid="mal-progress" title="Chapters read on MyAnimeList">${esc(text)}</span>`
    : "";
}
function malTileHtml(series) {
  const text = malProgressText(series);
  return text
    ? `<span class="tile-mal muted ell" data-testid="mal-progress" title="Chapters read on MyAnimeList">${esc(text)}</span>`
    : "";
}

// The inspector (desktop app, ≥1200px): the selected series in full.
function inspectorHtml(g, covers, hidden) {
  if (!g) {
    return `<aside class="insp" data-testid="inspector"><p class="empty-insp">Select a title to see its chapters.</p></aside>`;
  }
  const title = displayTitle(g.series);
  const ins = seriesInsights(g);
  const rating = seriesRating(g.series);
  const facts = [
    ins.firstRead ? `First read ${ins.firstRead}` : null,
    ins.complete && ins.span ? `finished in ${ins.span}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return `<aside class="insp" data-testid="inspector" aria-label="${esc(title)}">
    <div class="hero">${coverHtml(covers.get(g.series), title)}<div>
      <h2>${esc(title)}</h2>
      ${rating ? `<div style="margin:8px 0 6px">${scoreHtml(rating)}</div>` : ""}
      <span class="chip">${ins.complete ? "Completed" : "Reading"}</span>
    </div></div>
    <div class="btns" style="margin:14px 0 16px">
      <button class="btn acc" data-insp="open" data-testid="insp-open">${ins.complete ? "Read again" : "Resume"}</button>
      <button class="btn" data-insp="digest">Title details</button>
    </div>
    ${shHtml("Chapters", `${ins.finished} / ${ins.tracked} read`)}
    ${chapterRowsHtml(g)}
    <div class="btns" style="margin-top:14px">
      <button class="btn" data-insp="hide">${hidden ? "Unhide" : "Hide"}</button>
      <button class="btn danger" data-insp="remove">Remove…</button>
    </div>
    ${facts ? `<p class="hint">${esc(facts)}</p>` : ""}
  </aside>`;
}

const WIDE = "(min-width: 1200px)";
const isWide = () => window.matchMedia(WIDE).matches;

function viewLibrary(groups, covers, hiddenSet, showHidden, view) {
  const visible = groups.filter((g) => !hiddenSet.has(g.series));
  // The rest of the MyAnimeList list: what's been read, not on a device.
  const mal = malShelf(groups.map((g) => g.series));
  const hiddenGroups = groups.filter((g) => hiddenSet.has(g.series));
  const toggle = `
    <span class="seg" role="group" aria-label="Library view">
      <button type="button" class="${view === "list" ? "on" : ""}" aria-pressed="${view === "list"}" data-testid="view-list">List</button>
      <button type="button" class="${view === "grid" ? "on" : ""}" aria-pressed="${view === "grid"}" data-testid="view-grid">Grid</button>
    </span>`;
  const hiddenToggle =
    view === "list" && hiddenGroups.length
      ? `<button class="btn link sm" data-testid="hidden-toggle">${showHidden ? "Hide" : "Show"} hidden (${hiddenGroups.length})</button>`
      : "";
  const head = shHtml(
    "Manga",
    `<span class="muted" data-testid="manga-count">${visible.length}${mal.length ? ` · ${mal.length} more on MAL` : ""}</span>${hiddenToggle}${toggle}`
  );

  // The cover shelf: a grid of cells. Hidden titles are managed from the
  // list view.
  if (view === "grid") {
    const tiles = visible.map((g) => tileHtml(g, covers)).join("") + mal.map(malCellHtml).join("");
    return `<section class="sec">${head}<div class="gridv" data-testid="shelf">${tiles}</div></section>`;
  }

  const items = visible.map((g) => libraryCardHtml(g, covers, false)).join("");
  const malSection = mal.length
    ? `<section class="sec" data-testid="mal-shelf">${shHtml("On your MyAnimeList", `<span class="muted">${mal.length}</span>`)}<div class="list">${mal
        .map(malRowHtml)
        .join("")}</div></section>`
    : "";
  const hiddenItems = showHidden
    ? `<section class="sec">${shHtml("Hidden", `<span class="muted">${hiddenGroups.length}</span>`)}<div class="list">${hiddenGroups
        .map((g) => libraryCardHtml(g, covers, true))
        .join("")}</div></section>`
    : "";
  return `<section class="sec">${head}<div class="list">${items}</div></section>${malSection}${hiddenItems}`;
}

// --- books (the EPUB reader's places, synced from the Kobo) -----------------
//
// One row per book, newest first: title, author, where the reader is, and
// how long ago. Read-only here — the web has no EPUB reader yet — so a row
// is a fact, not a button.

function bookTitle(b) {
  if (b.title && b.title.trim()) return b.title.trim();
  const file = String(b.book_key || "").split("/").pop() || "Untitled";
  return file.replace(/\.(epub|pdf)$/i, "").replace(/[-_]+/g, " ");
}

function bookPlaceText(b) {
  const chapters = Number(b.chapters) || 0;
  const chapter = (Number(b.chapter) || 0) + 1;
  if (!chapters) return `chapter ${chapter}`;
  const pct = Math.min(100, Math.round(((chapter - 1) / chapters) * 100));
  return `chapter ${chapter} of ${chapters} · ${pct}%`;
}

function bookPct(b) {
  const chapters = Number(b.chapters) || 0;
  if (!chapters) return 0;
  return Math.min(100, Math.round(((Number(b.chapter) || 0) / chapters) * 100));
}

function viewBooks(books) {
  const rows = books
    .map((b) => {
      const ext = (String(b.book_key || "").match(/\.(epub|pdf)$/i)?.[1] || "epub").toUpperCase();
      return `
      <div class="lrow flat" data-testid="book">
        <span class="ficon" style="width:var(--cover-w);height:var(--cover-h)" aria-hidden="true">${esc(ext)}</span>
        <div class="lm">
          <div class="l1"><b>${esc(bookTitle(b))}</b><span class="r muted">${esc(timeAgo(b.updated_at))}</span></div>
          <div class="l2"><span class="ell">${b.author ? `${esc(b.author)} · ` : ""}${esc(bookPlaceText(b))}</span><span class="chip gn">${esc(ext)}</span></div>
          <div class="l3"><span class="bar"><i style="width:${bookPct(b)}%"></i></span></div>
        </div>
      </div>`;
    })
    .join("");
  return `<section class="sec">${shHtml("Books", `<span class="muted">${books.length}</span>`)}<div class="list" data-testid="books">${rows}</div></section>`;
}

// --- sheets (the app's draw_sheet) ----------------------------------------
//
// A bottom sheet on phones, a floating sheet from 640px: 2px top edge, the
// accent block in the title row, plain rows, the destructive one last.
// Everything the book sheet offers reuses existing plumbing — open (reader),
// per-series stats (seriesInsights), hide/unhide (localStorage), and remove
// (RLS-scoped row deletes).

let sheetReturnFocus = null;
function closeSheet() {
  const el = document.getElementById("sheet-backdrop");
  if (!el) return;
  el.remove();
  document.removeEventListener("keydown", sheetKeys);
  if (sheetReturnFocus && document.contains(sheetReturnFocus)) sheetReturnFocus.focus();
  sheetReturnFocus = null;
}
function sheetKeys(e) {
  if (e.key === "Escape") closeSheet();
}

// Mounts a sheet and returns its backdrop. Clicking the scrim or the close
// button dismisses it.
function openSheet({ title, sub = "", body, label = title, cls = "", testid = "sheet" }) {
  const prev = document.activeElement;
  document.getElementById("sheet-backdrop")?.remove();
  document.removeEventListener("keydown", sheetKeys);
  sheetReturnFocus = sheetReturnFocus || prev;
  document.body.insertAdjacentHTML(
    "beforeend",
    `<div class="backdrop" id="sheet-backdrop" data-testid="${testid}">
      <div class="sheet ${cls}" role="dialog" aria-modal="true" aria-label="${esc(label)}">
        <div class="s-t"><span class="mk"></span><span class="tt"><b>${title}</b>${sub ? `<small>${sub}</small>` : ""}</span>
          <button class="ico" data-act="cancel" data-testid="sheet-cancel" aria-label="Close">${icon("close")}</button></div>
        ${body}
      </div>
    </div>`
  );
  const backdrop = document.getElementById("sheet-backdrop");
  backdrop.addEventListener("click", (e) => {
    if (e.target === backdrop || e.target.closest("[data-act=cancel]")) closeSheet();
  });
  document.addEventListener("keydown", sheetKeys);
  (backdrop.querySelector(".s-row:not(.fact):not(.static)") || backdrop.querySelector("[data-act=cancel]"))?.focus();
  return backdrop;
}

function openBookSheet(g, email, rows) {
  const title = displayTitle(g.series);
  const hidden = loadHidden(email).has(g.series);
  const ins = seriesInsights(g);
  const { chapter } = parseKey(g.current.chapter_key);
  const m = progressMeta(g.current);
  const backdrop = openSheet({
    title: esc(title),
    label: title,
    sub: esc(
      `${ins.finished} of ${ins.tracked} chapters${ins.complete ? " · Completed" : ""}${
        ins.firstRead ? ` · first read ${ins.firstRead}` : ""
      }`
    ),
    body: `
      <button class="s-row" data-act="open" data-testid="sheet-open">Open<small>${esc(
        chapter ? `${displayTitle(chapter)}, p. ${m.label}` : `p. ${m.label}`
      )}</small></button>
      <button class="s-row" data-act="stats" data-testid="sheet-stats">View stats<small>›</small></button>
      <button class="s-row" data-act="digest" data-testid="sheet-digest">Title details<small>MyAnimeList ›</small></button>${
        malConn()
          ? `<button class="s-row" data-act="malmatch" data-testid="sheet-mal-match">Match on MyAnimeList<small>›</small></button>`
          : ""
      }
      <button class="s-row dis" data-act="hide" data-testid="sheet-hide">${hidden ? "Unhide title" : "Hide from library"}</button>
      <button class="s-row danger" data-act="remove" data-testid="sheet-remove">Remove from library…</button>`,
  });
  backdrop.querySelectorAll(".s-row").forEach((btn) =>
    btn.addEventListener("click", () => {
      const act = btn.getAttribute("data-act");
      if (act === "open") {
        sheetReturnFocus = null;
        closeSheet();
        openReader(g.current.chapter_key, parseKey(g.current.chapter_key));
      } else if (act === "stats") {
        openStatsSheet(g);
      } else if (act === "digest") {
        sheetReturnFocus = null;
        closeSheet();
        openDigest({ id: null, title });
      } else if (act === "malmatch") {
        openMalMatchSheet(g);
      } else if (act === "hide") {
        toggleHidden(email, g.series);
        sheetReturnFocus = null;
        closeSheet();
        renderDashboard(email, rows);
      } else if (act === "remove") {
        openRemoveSheet(g, email, rows);
      }
    })
  );
}

// The picker for one library series, in a sheet of its own.
function openMalMatchSheet(g) {
  const current = state.malMatches?.get(g.series);
  const backdrop = openSheet({
    title: esc(displayTitle(g.series)),
    label: `${displayTitle(g.series)}: match on MyAnimeList`,
    sub: current?.mal_id
      ? `Matched to “${esc(current.title || `#${current.mal_id}`)}”${current.source === "user" ? " (your pick)" : ""}`
      : current
        ? "Marked as not on MyAnimeList"
        : "Pick its MyAnimeList entry",
    body: malPickerHtml(g.series),
  });
  runMalPickerSearch(backdrop.querySelector('[data-testid="mal-picker"]'));
  // Show what's remembered, if this page hasn't loaded it yet.
  if (!state.malMatches) loadMalMatches().then((m) => m && (state.malMatches = m));
}

// A MyAnimeList entry not read on a device: its progress, and the chapters
// a device shared (they open in the web reader). The web can't reach the
// sources, so getting more is the Mac app's or the Kobo's job.
function openMalSeriesSheet(e) {
  const shared = malSharedChapters(e);
  const origin = malOrigin(e);
  const rows = state.rows || [];
  const chapters = shared
    .map((key) => {
      const r = rows.find((x) => x.chapter_key === key);
      const m = r ? progressMeta(r) : null;
      return `<button class="chap${r && isFinished(r) ? " read" : ""}" data-testid="mal-chapter" data-key="${esc(key)}">
          <span class="sub-title">${esc(displayTitle(parseKey(key).chapter || key))}</span>
          <span class="bar thin"><i style="width:${m ? m.pct : 0}%"></i></span>
          <span class="pct num">${m ? esc(m.label) : "new"}</span>
        </button>`;
    })
    .join("");
  const backdrop = openSheet({
    title: esc(e.title),
    label: e.title,
    sub: esc(`On your MyAnimeList · ${malStatus(e)}`),
    testid: "mal-sheet",
    body: `
      <div class="mal-hero">${malCoverHtml(e)}<div class="mh">
        <b class="mal-big num" data-testid="mal-sheet-count">${esc(malChapters(e))}</b>
        <span class="muted">${esc(malNext(e))}${origin?.source_name ? ` · last from ${esc(origin.source_name)}` : ""}</span>
        <span class="bar mal"><i style="width:${malPct(e)}%"></i></span>
      </div></div>
      <div class="s-row fact"><span>Status</span><span class="sf-v">${esc(malStatus(e))}</span></div>
      <div class="s-row fact"><span>Chapters read</span><span class="sf-v num">${esc(
        e.num_chapters > 0 ? `${e.chapters_read || 0} of ${e.num_chapters}` : String(e.chapters_read || 0)
      )}</span></div>
      ${
        shared.length
          ? `${shHtml("Shared from your devices", `<span class="muted">${shared.length}</span>`)}<div class="mal-chaps" data-testid="mal-chapters">${chapters}</div>`
          : ""
      }
      <button class="s-row" data-act="digest" data-testid="mal-sheet-digest">Title details<small>MyAnimeList ›</small></button>
      <p class="s-msg">${
        e.status === "completed"
          ? "Completed on MyAnimeList."
          : `To get chapter ${malStart(e)}, open it in gideon on your Mac (it searches your sources) or on your Kobo.`
      }</p>`,
  });
  backdrop.querySelectorAll('[data-testid="mal-chapter"]').forEach((btn) =>
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-key");
      sheetReturnFocus = null;
      closeSheet();
      openReader(key, parseKey(key));
    })
  );
  backdrop.querySelector('[data-act="digest"]')?.addEventListener("click", () => {
    sheetReturnFocus = null;
    closeSheet();
    openDigest({ id: e.mal_id, title: e.title });
  });
}

function toggleHidden(email, series) {
  const set = loadHidden(email);
  if (set.has(series)) set.delete(series);
  else set.add(series);
  saveHidden(email, set);
}

// Per-series stats: everything the synced rows can answer, in one sheet.
function openStatsSheet(g) {
  const ins = seriesInsights(g);
  const pages = g.chapters.reduce(
    (n, c) => n + Math.min(c.current_page + 1, c.total_pages > 0 ? c.total_pages : c.current_page + 1),
    0
  );
  const lastRead = g.chapters.map((c) => c.updated_at).sort().at(-1);
  const rating = seriesRating(g.series);
  const facts = [
    ["Chapters", `${ins.finished} finished · ${ins.tracked} tracked`],
    ["Pages read", pages.toLocaleString()],
    ["First read", ins.firstRead || "—"],
    ["Last read", lastRead ? timeAgo(lastRead) : "—"],
    ["Status", ins.complete ? `Completed${ins.span ? ` in ${ins.span}` : ""}` : "In progress"],
    ...(rating ? [["Community score", `★ ${(rating / 10).toFixed(1)} / 10`]] : []),
  ];
  openSheet({
    title: esc(displayTitle(g.series)),
    label: `${displayTitle(g.series)}: reading stats`,
    sub: "Reading stats",
    body: facts
      .map(
        ([k, v]) => `
          <div class="s-row fact" data-testid="sheet-fact"><span class="sf-k">${esc(k)}</span><span class="sf-v">${esc(v)}</span></div>`
      )
      .join(""),
  });
}

// Destructive confirm. Removes the synced rows (progress + published pages)
// for the series and re-renders from the updated local state.
function openRemoveSheet(g, email, rows) {
  const backdrop = openSheet({
    title: `Remove “${esc(displayTitle(g.series))}”?`,
    label: `Remove ${displayTitle(g.series)}?`,
    body: `<p class="s-msg">Removes this title's synced reading data from the web library. Your Kobo's downloads and progress are untouched.</p>
      <button class="s-row danger" data-act="confirm" data-testid="sheet-confirm-remove">Remove</button>
      <button class="s-row dis" data-act="cancel">Keep it</button>`,
  });
  backdrop.querySelector("[data-act=confirm]").addEventListener("click", () => {
    sheetReturnFocus = null;
    closeSheet();
    deleteSeries(state.session, g.series); // fire-and-forget; UI updates now
    const keep = (r) => parseKey(r.chapter_key).series !== g.series;
    state.rows = (state.rows || rows).filter(keep);
    if (state.selSeries === g.series) state.selSeries = null;
    renderDashboard(email, state.rows);
  });
}

// The account sheet: the avatar on phones, the profile row in the sidebar on
// wider screens. Appearance, the account's other places, and Sign out.
function openAccountSheet(email) {
  const conn = malConn();
  const waiting = (state.sends || []).filter((x) => x.status !== "failed").length;
  const cats = (state.catalogs || []).length;
  const backdrop = openSheet({
    title: esc(email),
    label: "Account",
    sub: "Signed in · same account on your Kobo",
    cls: "sheet-acct",
    testid: "account-sheet",
    body: `
      <div class="s-row static">Appearance${appearanceSegHtml()}</div>
      <button class="s-row" data-go="mal">MyAnimeList<small>${conn ? `Connected${conn.username ? ` · ${esc(conn.username)}` : ""}` : "Not connected"} ›</small></button>
      <button class="s-row" data-go="send">Send to Kobo<small>${waiting ? `${waiting} waiting ` : ""}›</small></button>
      <button class="s-row" data-go="catalogues">Book catalogues<small>${cats ? `${cats} ` : ""}›</small></button>
      <a class="s-row" href="./link.html" style="text-decoration:none">Link a computer<small>›</small></a>
      <button class="s-row danger" data-testid="signout">Sign out</button>`,
  });
  wireAppearance(backdrop);
  for (const b of backdrop.querySelectorAll("[data-go]")) {
    b.addEventListener("click", () => {
      sheetReturnFocus = null;
      closeSheet();
      goTo(b.getAttribute("data-go"));
    });
  }
  backdrop.querySelector('[data-testid="signout"]').addEventListener("click", () => {
    sheetReturnFocus = null;
    closeSheet();
    signOut();
  });
}

// Long-press (touch) and right-click both open the sheet; a completed long
// press swallows the click that follows so the reader doesn't also open.
function wireBookSheet(el, group, email, rows) {
  let timer = null;
  let fired = false;
  const start = () => {
    fired = false;
    timer = setTimeout(() => {
      fired = true;
      openBookSheet(group, email, rows);
    }, 450);
  };
  const cancel = () => clearTimeout(timer);
  el.addEventListener("pointerdown", start);
  el.addEventListener("pointerup", cancel);
  el.addEventListener("pointerleave", cancel);
  el.addEventListener("pointermove", cancel);
  el.addEventListener(
    "click",
    (e) => {
      if (fired) {
        e.preventDefault();
        e.stopPropagation();
        fired = false;
      }
    },
    true
  );
  el.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openBookSheet(group, email, rows);
  });
}

function signOut() {
  clearSession();
  state.session = null;
  state.resume = {};
  state.rows = null;
  state.sends = [];
  state.discover = null;
  state.search = null;
  state.rails = {};
  state.pill = null;
  state.genrePool = null;
  state.sentTitles = null;
  state.ratings = null;
  state.malSync = null;
  state.malToast = null;
  state.malError = null;
  state.tab = null;
  state.selSeries = null;
  state.digestStack = [];
  renderSignIn("Signed out.");
}

// --- the signed-in shell -----------------------------------------------------
//
// The desktop app's frame: a toolbar, the source-list sidebar (≥980px; an
// icon rail from 640px, or when collapsed), and on phones a bottom nav bar in
// the Kobo's style. Send to Kobo, catalogues and MyAnimeList are places on
// Stats and Discover; their sidebar entries scroll there.

const TABS = [
  ["today", "Today"],
  ["stats", "Stats"],
  ["library", "Library"],
  ["discover", "Discover"],
];
const PLACES = { send: "stats", catalogues: "stats", mal: "discover" };
const RAIL_KEY = "gideon.sidebar";

// Go to a tab, or to a place on one (scrolled into view).
function goTo(dest) {
  const tab = PLACES[dest] || dest;
  state.place = PLACES[dest] ? dest : null;
  if (state.tab !== tab) {
    // Leaving the tab dismisses one-shot MAL notices.
    state.malToast = null;
    state.malError = null;
  }
  state.tab = tab;
  // Navigating away from a digest drops its back-stack.
  state.digestStack = [];
  state.digestToken++;
  if (state.email != null) renderDashboard(state.email, state.rows || []);
}

function shellHtml({ tab, crumb, count = "", body, inspector = "", email, crumbTag = "h1" }) {
  const groups = state.rows ? groupBySeries(state.rows) : [];
  const hidden = loadHidden(email);
  const shown = groups.filter((g) => !hidden.has(g.series)).length;
  const books = (state.books || []).length;
  const waiting = (state.sends || []).filter((x) => x.status !== "failed").length;
  const cats = (state.catalogs || []).length;
  const on = (id) => (state.place ? state.place === id : tab === id && !PLACES[id]);
  const item = (id, label, ic, cnt = "") =>
    `<button class="sb-i${on(id) ? " on" : ""}" data-nav="${id}" data-testid="side-${id}" title="${label}"${
      on(id) ? ' aria-current="page"' : ""
    }>${icon(ic)}<span class="lb">${label}</span>${cnt !== "" ? `<span class="cnt">${cnt}</span>` : ""}</button>`;
  const initial = esc(([...String(email || "?")][0] || "?").toLowerCase());
  const rail = localStorage.getItem(RAIL_KEY) === "rail";
  return `<div class="shell${rail ? " rail" : ""}">
    <header class="tbar">
      <a class="tb-brand" href="./" aria-label="gideon"><span class="mk"></span><b>gideon</b></a>
      <button class="ico hide-phone sb-toggle" id="sb-toggle" aria-label="Toggle sidebar" aria-pressed="${rail}">${icon("sidebar")}</button>
      <${crumbTag} class="crumb"><b>${crumb}</b>${count ? `<span>${count}</span>` : ""}</${crumbTag}>
      <div class="sp"></div>
      <button class="ico show-phone" id="acct-btn" data-testid="account" aria-label="Account" aria-haspopup="dialog"><span class="av">${initial}</span></button>
    </header>
    <div class="body">
      <nav class="sb" aria-label="Sections">
        <div class="sb-g">Read</div>
        ${item("today", "Today", "today")}${item("stats", "Stats", "stats")}${item(
          "library",
          "Library",
          "library",
          groups.length || books ? `${shown}${books ? ` · ${books}` : ""}` : ""
        )}
        <div class="sb-g">Find</div>
        ${item("discover", "Discover", "discover")}
        <div class="sb-g">Kobo</div>
        ${item("send", "Send to Kobo", "send", waiting || "")}${item("catalogues", "Catalogues", "catalog", cats || "")}
        <div class="sb-g">Account</div>
        ${item("mal", "MyAnimeList", "mal", malConn() ? "✓" : "")}
        <a class="sb-i" href="./link.html" title="Link a computer">${icon("laptop")}<span class="lb">Link a computer</span></a>
        <button class="sb-prof" id="acct-side" data-testid="account-side" aria-haspopup="dialog" title="${esc(email)}"><span class="av">${initial}</span><span class="ell">${esc(email)}</span><span class="caret" aria-hidden="true">▾</span></button>
      </nav>
      <main class="main" id="main"><div class="content">${body}</div></main>
      ${inspector}
    </div>
    <nav class="navbar" aria-label="Sections" role="tablist">${TABS.map(
      ([id, label]) =>
        `<button class="tab${tab === id ? " on" : ""}" role="tab" aria-selected="${tab === id}" data-tab="${id}" data-testid="tab-${id}">${label}</button>`
    ).join("")}</nav>
  </div>`;
}

// Navigation, the account sheet and the sidebar toggle — on every page that
// wears the shell (the dashboard and the digest).
function wireShell(email) {
  for (const b of app.querySelectorAll("[data-tab], [data-nav], [data-go]")) {
    b.addEventListener("click", () =>
      goTo(b.getAttribute("data-tab") || b.getAttribute("data-nav") || b.getAttribute("data-go"))
    );
  }
  for (const id of ["acct-btn", "acct-side"]) {
    document.getElementById(id)?.addEventListener("click", () => openAccountSheet(email));
  }
  document.getElementById("sb-toggle")?.addEventListener("click", () => {
    const rail = localStorage.getItem(RAIL_KEY) !== "rail";
    localStorage.setItem(RAIL_KEY, rail ? "rail" : "full");
    app.querySelector(".shell").classList.toggle("rail", rail);
    document.getElementById("sb-toggle").setAttribute("aria-pressed", String(rail));
  });
}

// The signed-in dashboard: the shell around the active view. Rows are
// fetched once and reused across tab switches.
function renderDashboard(email, rows) {
  state.email = email;
  const tab = ["stats", "library", "discover"].includes(state.tab) ? state.tab : "today";
  state.tab = tab;
  // Re-rendering the same tab (a send, a hide, the month) keeps its scroll.
  const prevMain = document.getElementById("main");
  const keepScroll = prevMain && state.renderedTab === tab ? prevMain.scrollTop : null;
  state.renderedTab = tab;
  const books = state.books || [];
  const groups = groupBySeries(rows);
  const covers = state.covers || new Map();
  const now = new Date();
  let body;
  let crumb = TABS.find(([id]) => id === tab)[1];
  let count = "";
  let inspector = "";
  if (tab === "discover") {
    body = viewDiscover();
  } else if (!rows.length && !(tab === "stats") && !(tab === "library" && malShelf([]).length)) {
    // No manga yet. Books still deserve their shelf.
    body = books.length
      ? viewBooks(books)
      : `<section class="sec empty-state" data-testid="empty">${shHtml("Nothing read yet")}
          <p>No reading progress yet. Read something on your Kobo and it'll show up here. Sign in on the device with ${esc(email)}.</p>
          <div class="btns"><button class="btn acc" data-go="send">Send something to the Kobo</button><button class="btn" data-go="discover">Discover manga</button></div>
        </section>`;
    if (tab === "today") count = now.toLocaleDateString(undefined, { weekday: "long", month: "long", day: "numeric" });
  } else if (tab === "today") {
    count = now.toLocaleDateString(undefined, { weekday: "long", month: "long", day: "numeric" });
    body = viewToday(computeStats(rows), groups, covers, rows);
  } else if (tab === "library") {
    const hidden = loadHidden(email);
    const view = libView();
    const shown = groups.filter((g) => !hidden.has(g.series)).length;
    const onMal = malShelf(groups.map((g) => g.series)).length;
    count = `${shown} manga${onMal ? ` · ${onMal} on MAL` : ""}${books.length ? ` · ${books.length} book${books.length === 1 ? "" : "s"}` : ""}`;
    body = viewLibrary(groups, covers, hidden, !!state.showHidden, view) + (books.length ? viewBooks(books) : "");
    if (view === "list") {
      const sel = groups.find((g) => g.series === state.selSeries);
      inspector = inspectorHtml(sel, covers, sel ? hidden.has(sel.series) : false);
    }
  } else {
    const stats = computeStats(rows);
    if (stats.firstDay) count = `since ${prettyDate(stats.firstDay)}`;
    body = viewStats(stats, groups, state.sends);
  }
  app.innerHTML = shellHtml({ tab, crumb, count: esc(count), body, inspector, email });

  const main = document.getElementById("main");
  wireShell(email);
  // A place (Send to Kobo, catalogues, MyAnimeList) scrolls into view once.
  if (state.place) {
    const target = document.getElementById(state.place);
    state.place = null;
    if (target) target.scrollIntoView({ block: "start" });
  } else if (keepScroll != null && main) {
    main.scrollTop = keepScroll;
  }
  // Long-press (or right-click) a tile / list card for the book action
  // sheet (open, stats, hide, remove).
  {
    const groups = groupBySeries(rows);
    const bySeries = new Map(groups.map((g) => [g.series, g]));
    for (const tile of app.querySelectorAll('[data-testid="tile"]')) {
      const g = bySeries.get(parseKey(tile.getAttribute("data-key")).series);
      if (g) wireBookSheet(tile, g, email, rows);
    }
    for (const item of app.querySelectorAll('[data-testid="item"]')) {
      const g = bySeries.get(item.getAttribute("data-series"));
      if (g) wireBookSheet(item.querySelector("summary"), g, email, rows);
    }
  }
  // Grid/list view switch, persisted.
  for (const btn of app.querySelectorAll('[data-testid="view-list"], [data-testid="view-grid"]')) {
    btn.addEventListener("click", () => {
      localStorage.setItem(
        LIBVIEW_KEY,
        btn.getAttribute("data-testid") === "view-list" ? "list" : "grid"
      );
      renderDashboard(email, rows);
    });
  }
  // Month nav on Today. The calendar is the whole panel, so a full
  // re-render is the honest thing here — nothing else is in flight.
  for (const btn of app.querySelectorAll("[data-cal]")) {
    btn.addEventListener("click", () => {
      const act = btn.getAttribute("data-cal");
      if (act === "today") state.calMonth = null;
      else shiftMonth(act === "next" ? 1 : -1);
      renderDashboard(email, rows);
    });
  }
  // A calendar bar is that series: it opens where you left off.
  {
    const bySeries = new Map(groupBySeries(rows).map((g) => [g.series, g]));
    for (const bar of app.querySelectorAll('[data-testid="cal-bar"]')) {
      const g = bySeries.get(bar.getAttribute("data-series"));
      if (!g) continue;
      bar.addEventListener("click", () =>
        openReader(g.current.chapter_key, parseKey(g.current.chapter_key))
      );
      wireBookSheet(bar, g, email, rows);
    }
  }
  // Tapping a chapter (library list or recent-read), a shelf tile or the
  // Continue card opens the reader.
  for (const btn of app.querySelectorAll('[data-testid="chapter"], [data-testid="tile"], [data-testid="continue"]')) {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-key");
      openReader(key, parseKey(key));
    });
  }
  // Library list at ≥1200px, as on the desktop app: a click selects the row
  // into the inspector, a double-click or Enter opens the reader, and the
  // arrow keys move the selection. Narrower, a tap expands the chapters.
  {
    const bySeries = new Map(groupBySeries(rows).map((g) => [g.series, g]));
    const summaries = [...app.querySelectorAll('[data-testid="item"] > summary')];
    const select = (item) => {
      state.selSeries = item.getAttribute("data-series");
      renderDashboard(email, rows);
      app
        .querySelector(`[data-testid="item"][data-series="${CSS.escape(state.selSeries)}"] > summary`)
        ?.focus();
    };
    const open = (item) => {
      const g = bySeries.get(item.getAttribute("data-series"));
      if (g) openReader(g.current.chapter_key, parseKey(g.current.chapter_key));
    };
    summaries.forEach((sum, i) => {
      const item = sum.parentElement;
      sum.addEventListener("click", (e) => {
        if (!isWide()) return;
        e.preventDefault();
        if (state.selSeries !== item.getAttribute("data-series")) select(item);
      });
      sum.addEventListener("dblclick", (e) => {
        if (!isWide()) return;
        e.preventDefault();
        open(item);
      });
      sum.addEventListener("keydown", (e) => {
        if (!isWide()) return;
        if (e.key === "Enter") {
          e.preventDefault();
          open(item);
        } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          const next = summaries[i + (e.key === "ArrowDown" ? 1 : -1)];
          if (next) {
            e.preventDefault();
            select(next.parentElement);
          }
        }
      });
    });
    const insp = app.querySelector('[data-testid="inspector"]');
    const g = bySeries.get(state.selSeries);
    if (insp && g) {
      for (const b of insp.querySelectorAll("[data-insp]")) {
        b.addEventListener("click", () => {
          const act = b.getAttribute("data-insp");
          if (act === "open") openReader(g.current.chapter_key, parseKey(g.current.chapter_key));
          else if (act === "digest") openDigest({ id: null, title: displayTitle(g.series) });
          else if (act === "hide") {
            toggleHidden(email, g.series);
            renderDashboard(email, rows);
          } else if (act === "remove") openRemoveSheet(g, email, rows);
        });
      }
    }
  }
  // A MyAnimeList entry (row or cell) opens its sheet.
  {
    const byId = new Map((state.malList?.entries || []).map((e) => [String(e.mal_id), e]));
    for (const el of app.querySelectorAll('[data-testid="mal-item"], [data-testid="mal-tile"]')) {
      el.addEventListener("click", () => {
        const e = byId.get(el.getAttribute("data-mal"));
        if (e) openMalSeriesSheet(e);
      });
    }
  }
  const hiddenToggle = app.querySelector('[data-testid="hidden-toggle"]');
  if (hiddenToggle) {
    hiddenToggle.addEventListener("click", () => {
      state.showHidden = !state.showHidden;
      renderDashboard(email, rows);
    });
  }
  // Send-to-Kobo: enqueue a title, and remove a pending send.
  const sendForm = document.getElementById("send-form");
  if (sendForm) {
    sendForm.addEventListener("submit", async (e) => {
      e.preventDefault();
      const input = document.getElementById("send-title");
      const btn = sendForm.querySelector("button");
      const note = document.getElementById("send-note");
      const title = input.value.trim();
      if (!title) return;
      btn.disabled = true;
      note.textContent = "";
      try {
        const [row] = await enqueueSend(title);
        if (row) state.sends = [row, ...state.sends];
        renderDashboard(email, rows);
      } catch (err) {
        // Keep the typed title so a retry is one tap, and say what went wrong
        // (a silent failure here is how "Send" used to look broken).
        btn.disabled = false;
        note.textContent = err.message || "Couldn't send — try again.";
      }
    });
  }
  const fileInput = document.getElementById("send-file");
  const fileBtn = document.getElementById("send-file-btn");
  if (fileInput && fileBtn) {
    fileBtn.addEventListener("click", () => fileInput.click());
    fileInput.addEventListener("change", async () => {
      const file = fileInput.files && fileInput.files[0];
      if (!file) return;
      const note = document.getElementById("send-note");
      fileBtn.disabled = true;
      note.className = "note";
      note.textContent = `Uploading ${file.name}…`;
      try {
        const [row] = await enqueueFile(file);
        if (row) state.sends = [row, ...state.sends];
        renderDashboard(email, rows);
      } catch (err) {
        fileBtn.disabled = false;
        fileInput.value = "";
        note.className = "note err";
        note.textContent = err.message || "Couldn't send the file — try again.";
      }
    });
  }
  for (const btn of app.querySelectorAll('[data-testid="send-remove"]')) {
    btn.addEventListener("click", async () => {
      const id = btn.getAttribute("data-id");
      const path = btn.getAttribute("data-path");
      deleteSend(id).catch(() => {});
      // A file send owns a storage object; drop it too (best-effort — the
      // device deletes it itself once it has placed the file).
      if (path) authedStorage(path, { method: "DELETE" }).catch(() => {});
      state.sends = state.sends.filter((s) => s.id !== id);
      renderDashboard(email, rows);
    });
  }
  const catalogForm = document.getElementById("catalog-form");
  if (catalogForm) {
    catalogForm.addEventListener("submit", async (e) => {
      e.preventDefault();
      const nameEl = document.getElementById("catalog-name");
      const urlEl = document.getElementById("catalog-url");
      const note = document.getElementById("catalog-note");
      const btn = catalogForm.querySelector("button");
      const url = normalizeCatalogUrl(urlEl.value);
      if (!url) {
        note.textContent = "That doesn't look like an address — try something like http://calibre.local:8080";
        return;
      }
      btn.disabled = true;
      note.textContent = "";
      try {
        const [row] = await addCatalog(nameEl.value.trim(), url);
        if (row) state.catalogs = [...(state.catalogs || []), row];
        renderDashboard(email, rows);
      } catch (err) {
        btn.disabled = false;
        note.textContent = err.message || "Couldn't add it — try again.";
      }
    });
  }
  for (const btn of app.querySelectorAll('[data-testid="catalog-remove"]')) {
    btn.addEventListener("click", async () => {
      const id = btn.getAttribute("data-id");
      deleteCatalog(id).catch(() => {});
      state.catalogs = (state.catalogs || []).filter((c) => c.id !== id);
      renderDashboard(email, rows);
    });
  }
  // Discover: the MyAnimeList account footer. The connect button inside the
  // rail is wired by wireDiscover (the two are never on screen together).
  for (const btn of app.querySelectorAll('[data-testid="mal-connect"]')) {
    if (btn.closest("#disc-body")) continue;
    btn.addEventListener("click", () => {
      startMalConnect().catch((e) => {
        state.malError = e.message || "Couldn't start the MyAnimeList connection.";
        renderDashboard(email, rows);
      });
    });
  }
  document.getElementById("mal-disconnect")?.addEventListener("click", () => {
    // Forget the server-side connection too, or every device keeps syncing.
    const jwt = gideonJwt();
    if (jwt) {
      fetch("api/mal-progress", { method: "DELETE", headers: { Authorization: `Bearer ${jwt}` } }).catch(
        () => {}
      );
    }
    state.malProgress = null;
    state.malList = null;
    clearMalConn();
    try {
      localStorage.removeItem(malSyncKey());
    } catch {}
    state.discover = null;
    state.malSync = null;
    renderDashboard(email, rows);
  });
  document.getElementById("mal-sync")?.addEventListener("click", () => {
    syncKoboToMal(email, rows);
  });
  // Search: submit runs it, Clear returns to the pills + rail.
  const searchForm = document.getElementById("search-form");
  if (searchForm) {
    searchForm.addEventListener("submit", (e) => {
      e.preventDefault();
      const q = document.getElementById("search-q").value.trim();
      if (q) runSearch(q, email, rows);
    });
    document.getElementById("search-clear")?.addEventListener("click", () => {
      state.search = null;
      renderDashboard(email, rows);
    });
  }
  // Search results sit outside the rail, so they need their own send wiring;
  // everything inside #disc-body is wired by wireDiscover.
  for (const btn of app.querySelectorAll('[data-testid="rec-send"]')) {
    if (!btn.closest("#disc-body")) wireRecSend(btn);
  }
  for (const btn of app.querySelectorAll('[data-testid="rec-open"]')) {
    if (!btn.closest("#disc-body")) wireRecOpen(btn);
  }
  wireDiscover(email, rows);
  ensureRail(email, rows);
}

// --- digest screen ---------------------------------------------------------
//
// A full screen, like the reader: the dashboard's DOM is replaced and Back
// puts it right back, with the pill, the rail and every "Sent ✓" intact
// (they all live in state, not in the DOM).

const DIGEST_TABS = [
  { id: "overview", label: "Overview" },
  { id: "details", label: "Details" },
  { id: "community", label: "Community" },
];

// "12 volumes · 118 chapters", or nothing if MAL doesn't know yet (an
// ongoing series usually reports 0 for both).
function digestLength(d) {
  const parts = [];
  if (d.volumes) parts.push(`${d.volumes} volume${d.volumes === 1 ? "" : "s"}`);
  if (d.chapters) parts.push(`${d.chapters} chapter${d.chapters === 1 ? "" : "s"}`);
  return parts.join(" · ");
}

// "2016 – ongoing" / "1998 – 2015" / "2019"
function digestRun(d) {
  const from = malYear(d.start);
  if (!from) return "";
  if (d.ongoing) return `${from} – ongoing`;
  const to = malYear(d.end);
  return to && to !== from ? `${from} – ${to}` : from;
}

function digestHeroHtml(d) {
  const chips = [
    d.status ? `<span class="chip">${esc(d.status)}</span>` : "",
    digestRun(d) ? `<span class="chip gn">${esc(digestRun(d))}</span>` : "",
    digestLength(d) ? `<span class="chip gn">${esc(digestLength(d))}</span>` : "",
    d.type ? `<span class="chip line">${esc(d.type)}</span>` : "",
  ].join("");
  const sent = isQueued(d.title);
  const alt = [d.english, d.japanese].filter((t) => t && t !== d.title).join(" · ");
  return `
    <div class="dg-hero">
      ${coverHtml(d.cover, d.title)}
      <h1 data-testid="digest-title">${esc(d.title)}</h1>
      ${alt ? `<div class="alt">${esc(alt)}</div>` : ""}
      ${d.authors.length ? `<div class="by">${esc(d.authors.join(", "))}</div>` : ""}
      <div class="chips">${chips}</div>
      <button class="btn${sent ? "" : " acc"}" data-testid="rec-send"
        data-title="${esc(d.title)}" data-cover="${esc(d.cover || "")}" ${sent ? "disabled" : ""}>
        ${sent ? "Sent to Kobo ✓" : "Send to Kobo"}
      </button>
    </div>`;
}

function digestStatsHtml(d) {
  const tiles = [
    ["Score", d.score ? scoreHtml(Math.round(d.score * 10), "", d.score.toFixed(2)) : "—", d.voters ? `${malCount(d.voters)} ratings` : ""],
    ["Ranked", d.rank ? `#${esc(malCount(d.rank))}` : "—", "by score"],
    ["Popularity", d.popularity ? `#${esc(malCount(d.popularity))}` : "—", "by readers"],
    ["Members", esc(malCount(d.members) || "—"), "have it listed"],
  ];
  return `<div class="tiles" data-testid="digest-stats">${tiles
    .map(
      ([k, v, sub]) => `<div class="tile"><small>${esc(k)}</small><b>${v}</b>${sub ? `<em>${esc(sub)}</em>` : ""}</div>`
    )
    .join("")}</div>`;
}

// MAL synopses run long; clamp to a readable block with a toggle rather than
// making the reader scroll past a wall to reach the tabs' other content.
function digestProse(text, testid) {
  const paras = String(text)
    .split(/\n\s*\n/)
    .map((t) => t.trim())
    .filter(Boolean)
    .map((t) => `<p>${esc(t)}</p>`)
    .join("");
  return `<div class="prose clamped" data-testid="${testid}">${paras}</div>
    <button class="btn link sm" style="padding:0" data-testid="digest-more" hidden>Read more</button>`;
}

function digestTabHtml(d) {
  if (state.digestTab === "details") {
    const rows = [
      ["Title", d.title],
      ["English", d.english],
      ["Japanese", d.japanese],
      ["Type", d.type],
      ["Status", d.status],
      ["Published", digestRun(d)],
      ["Length", digestLength(d)],
      ["Authors", d.authors.join(", ")],
      ["Serialization", d.serialization.join(", ")],
      ["Genres", d.genres.join(", ")],
      ["Score", d.score ? `${d.score.toFixed(2)}${d.voters ? ` from ${malCount(d.voters)} ratings` : ""}` : ""],
      ["Ranked", d.rank ? `#${malCount(d.rank)}` : ""],
      ["Popularity", d.popularity ? `#${malCount(d.popularity)}` : ""],
      ["Members", malCount(d.members)],
    ].filter(([, v]) => v);
    return `<dl class="kv" data-testid="digest-details">${rows
      .map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`)
      .join("")}</dl>`;
  }

  if (state.digestTab === "community") {
    // MAL's API has no reviews endpoint — say so plainly rather than
    // leaving a gap where a reader expects comments.
    const recs = d.recs.length
      ? `<div class="cap">Readers of this also loved</div>${railHtml(d.recs, "digest-recs")}`
      : `<p class="hint" data-testid="digest-no-recs">No community recommendations for this one yet.</p>`;
    return `${digestStatsHtml(d)}
      ${d.background ? `<div class="cap">Background</div>${digestProse(d.background, "digest-background")}` : ""}
      ${recs}
      <p class="dg-note">MyAnimeList's public API doesn't serve reviews or comments, so these are its community's recommendations and scores rather than what individual readers wrote.</p>`;
  }

  const genres = d.genres.length
    ? `<div class="cap">Genres</div><div class="btns" style="gap:5px" data-testid="digest-genres">${d.genres
        .map((g) => `<span class="chip gn">${esc(g)}</span>`)
        .join("")}</div>`
    : "";
  const synopsis = d.synopsis
    ? `<div class="cap">Synopsis</div>${digestProse(d.synopsis, "digest-synopsis")}`
    : `<p class="hint" data-testid="digest-no-synopsis">MyAnimeList has no description for this one.</p>`;
  return `${digestStatsHtml(d)}${genres}${synopsis}`;
}

function digestBodyHtml(view) {
  if (view.phase === "loading") {
    return loadingHtml("digest-loading", "Reading MyAnimeList…");
  }
  if (view.phase === "error") {
    return `<div class="note err" data-testid="digest-error">${esc(view.error)}
      <button class="btn sm" id="dg-retry" data-testid="digest-retry">Retry</button></div>`;
  }
  const d = view.d;
  const tabs = DIGEST_TABS.map(
    (t) => `<button class="${state.digestTab === t.id ? "on" : ""}" role="tab" aria-selected="${state.digestTab === t.id}" data-dtab="${t.id}"
      data-testid="digest-tab-${t.id}">${t.label}</button>`
  ).join("");
  return `<div class="dg">
      ${digestHeroHtml(d)}
      <div>
        <div class="tabs" role="tablist" aria-label="Title details">${tabs}</div>
        <div class="dg-body" id="dg-tab-body">${digestTabHtml(d)}</div>
      </div>
    </div>`;
}

// The digest opens inside the shell (Back in the toolbar) instead of
// replacing the whole page; the sidebar and nav still lead anywhere.
function renderDigest(view) {
  const title = view.phase === "done" ? view.d.title : view.ref?.title || "";
  const back = state.digestStack.length > 1 ? "‹ Back" : state.tab === "discover" ? "‹ Discover" : "‹ Back";
  app.innerHTML = shellHtml({
    tab: state.tab === "library" || state.tab === "discover" ? state.tab : "discover",
    crumb: `<button class="btn sm" id="dg-back" data-testid="digest-back" style="margin-right:4px">${back}</button>${esc(title)}`,
    body: `<div data-testid="digest">${digestBodyHtml(view)}</div>`,
    email: state.email,
    crumbTag: "div",
  });
  state.renderedTab = null;
  wireShell(state.email);
  document.getElementById("main").scrollTop = 0;
  document.getElementById("dg-back").addEventListener("click", digestBack);
  document.getElementById("dg-retry")?.addEventListener("click", () => {
    const ref = state.digestStack[state.digestStack.length - 1];
    if (ref?.id) delete state.digests[ref.id];
    if (ref) openDigest(ref, { push: false });
  });
  for (const btn of app.querySelectorAll("[data-dtab]")) {
    btn.addEventListener("click", () => {
      state.digestTab = btn.getAttribute("data-dtab");
      renderDigest(view);
      app.querySelector(`[data-dtab="${state.digestTab}"]`)?.focus();
    });
  }
  for (const btn of app.querySelectorAll('[data-testid="rec-send"]')) wireRecSend(btn);
  for (const btn of app.querySelectorAll('[data-testid="rec-open"]')) wireRecOpen(btn);
  // "Read more" only exists when the text is actually longer than the clamp
  // — a two-line synopsis with a toggle under it reads like a bug.
  const more = app.querySelector('[data-testid="digest-more"]');
  if (more) {
    const prose = more.previousElementSibling;
    if (prose.scrollHeight - prose.clientHeight > 4) {
      more.hidden = false;
      more.addEventListener("click", () => {
        const clamped = prose.classList.toggle("clamped");
        more.textContent = clamped ? "Read more" : "Show less";
      });
    } else {
      prose.classList.remove("clamped");
    }
  }
}

async function openDigest(ref, { push = true } = {}) {
  const token = ++state.digestToken;
  if (push) state.digestStack.push(ref);
  state.digestTab = "overview";
  renderDigest({ phase: "loading", ref });
  try {
    const id = ref.id || (await resolveMangaId(ref.title));
    if (!id) throw new Error(`Couldn't find “${ref.title}” on MyAnimeList.`);
    if (!state.digests[id]) state.digests[id] = await opMangaDigest(id);
    if (state.digestToken !== token) return; // they've already moved on
    ref.id = id; // a Retry (or a re-open) skips the title lookup
    renderDigest({ phase: "done", d: state.digests[id] });
  } catch (e) {
    if (state.digestToken !== token) return;
    renderDigest({ phase: "error", ref, error: e.message || "Couldn't load this title." });
  }
}

// Back unwinds one hop at a time — a digest reached from another digest
// returns there, and the last one hands back the dashboard.
function digestBack() {
  state.digestToken++;
  state.digestStack.pop();
  const prev = state.digestStack[state.digestStack.length - 1];
  if (prev) openDigest(prev, { push: false });
  else renderDashboard(state.email, state.rows || []);
}

// --- reader ---------------------------------------------------------------

// The desktop reader's frame: a 48px top bar, the page on a quiet ground,
// a slider along the bottom. Tap zones left and right; arrow keys too.
function readerFrameHtml(title, inner, bottom = "") {
  return `<div class="rd" data-testid="reader">
      <div class="rd-tb">
        <button class="btn sm" data-testid="reader-back" id="r-back">‹ Library</button>
        <h1 class="reader-title">${esc(title)}</h1>
        <span class="reader-count" data-testid="reader-count"></span>
      </div>
      ${inner}
      ${bottom}
    </div>`;
}

async function openReader(chapterKey, { series, chapter }) {
  const title = chapter
    ? `${displayTitle(series)} · ${displayTitle(chapter)}`
    : displayTitle(series);
  app.innerHTML = readerFrameHtml(title, `<div class="rd-pg"><div class="rd-msg" role="status">Loading…</div></div>`);
  document.getElementById("r-back").addEventListener("click", () => showDashboard(state.session));

  const pages = await fetchChapterPages(state.session, chapterKey);
  if (!pages.length) {
    const msg = document.querySelector(".rd-msg");
    if (msg)
      msg.innerHTML =
        "This chapter isn't available to read on the web yet.<br/>Open it on your Kobo once while signed in and it'll show up here.";
    return;
  }
  renderReader(chapterKey, title, pages);
}

function renderReader(chapterKey, title, pages) {
  const total = pages.length;
  let page = Math.min(Math.max(state.resume[chapterKey] ?? 0, 0), total - 1);
  let pushTimer = null;

  app.innerHTML = readerFrameHtml(
    title,
    `<div class="rd-pg">
        <img id="r-img" data-testid="reader-img" alt="" referrerpolicy="no-referrer" />
        <button class="nav-zone left" data-testid="reader-prev" aria-label="Previous page"></button>
        <button class="nav-zone right" data-testid="reader-next" aria-label="Next page"></button>
      </div>`,
    `<div class="rd-bt">
        <span class="num" id="r-at"></span>
        <span class="sl-t" id="r-slider" role="slider" tabindex="0" aria-label="Page" aria-valuemin="1" aria-valuemax="${total}"><i></i><u></u></span>
        <span class="num">${total}</span>
      </div>`
  );

  const img = document.getElementById("r-img");
  const count = app.querySelector(".reader-count");
  const at = document.getElementById("r-at");
  const slider = document.getElementById("r-slider");

  function pushProgress() {
    state.resume[chapterKey] = page;
    upsertProgress(state.session, chapterKey, page, total);
  }
  function show() {
    img.src = pages[page];
    img.alt = `Page ${page + 1} of ${total}`;
    count.textContent = `${page + 1} / ${total}`;
    at.textContent = `p. ${page + 1}`;
    const pct = total > 1 ? (page / (total - 1)) * 100 : 100;
    slider.querySelector("i").style.width = `${pct}%`;
    slider.querySelector("u").style.left = `${pct}%`;
    slider.setAttribute("aria-valuenow", String(page + 1));
    clearTimeout(pushTimer);
    pushTimer = setTimeout(pushProgress, 600);
  }
  function go(delta) {
    const next = Math.min(Math.max(page + delta, 0), total - 1);
    if (next !== page) {
      page = next;
      show();
    }
  }

  app.querySelector('[data-testid="reader-next"]').addEventListener("click", () => go(1));
  app.querySelector('[data-testid="reader-prev"]').addEventListener("click", () => go(-1));
  slider.addEventListener("click", (e) => {
    const r = slider.getBoundingClientRect();
    const target = Math.round(((e.clientX - r.left) / r.width) * (total - 1));
    go(Math.min(Math.max(target, 0), total - 1) - page);
  });
  slider.addEventListener("keydown", (e) => {
    if (e.key === "Home") go(-page);
    else if (e.key === "End") go(total - 1 - page);
  });
  app.querySelector('[data-testid="reader-back"]').addEventListener("click", () => {
    clearTimeout(pushTimer);
    pushProgress();
    showDashboard(state.session);
  });
  const onKey = (e) => {
    if (e.key === "ArrowRight" || e.key === "ArrowDown" || e.key === " ") {
      e.preventDefault();
      go(1);
    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
      e.preventDefault();
      go(-1);
    } else if (e.key === "Escape") app.querySelector('[data-testid="reader-back"]').click();
  };
  document.addEventListener("keydown", onKey);
  // Drop the key handler when we leave the reader (back to a fresh DOM).
  app.querySelector('[data-testid="reader-back"]').addEventListener("click", () =>
    document.removeEventListener("keydown", onKey)
  );

  show();
}

async function showDashboard(session) {
  state.session = session;
  const email = session.email ?? "signed in";
  try {
    const rows = (await fetchProgress(session)) ?? [];
    // Remember where each chapter was left off, so the reader resumes there.
    for (const r of rows) state.resume[r.chapter_key] = r.current_page;
    state.rows = rows;
    state.sends = await fetchSends().catch(() => []);
    state.catalogs = await fetchCatalogs().catch(() => []);
    state.books = await fetchBookPlaces().catch(() => []);
    // Covers for the library shelf (best-effort decor).
    state.chapterPages = await fetchAllChapterPages().catch(() => []);
    state.covers = coverBySeries(state.chapterPages);
    renderDashboard(email, rows);
    // MyAnimeList's chapter counts for the shelf. Pushing reading to MAL is
    // the devices' job now (they queue offline and reconcile, MAL being the
    // authority) — an automatic furthest-wins push from here would undo a
    // chapter someone deliberately marked unread on their Kobo. The manual
    // "Sync Kobo reading" button stays for a one-off catch-up.
    fetchMalProgress()
      .then((map) => {
        state.malProgress = map;
        if (map && state.session && state.tab === "library") renderDashboard(email, state.rows || rows);
      })
      .catch(() => {});
    // Community ratings for the shelf (decor): resolved in the background,
    // then the library re-renders if it's on screen. Never blocks sign-in.
    const seriesTitles = [...new Set(rows.map((r) => displayTitle(parseKey(r.chapter_key).series)))];
    if (seriesTitles.length) {
      fetchLibraryRatings(seriesTitles)
        .then((map) => {
          state.ratings = map;
          if (state.session && state.tab === "library") renderDashboard(email, state.rows || rows);
        })
        .catch(() => {});
    }
  } catch (e) {
    if (String(e.message).includes("401")) {
      clearSession();
      state.session = null;
      state.resume = {};
      renderSignIn("Session expired — please sign in again.", { error: true });
      return;
    }
    renderDashboard(email, []);
    document
      .querySelector(".content")
      ?.insertAdjacentHTML("afterbegin", `<div class="note err sec" role="alert">${esc(e.message)}</div>`);
  }
}

// Supabase auth links (password recovery) land here with tokens in the URL
// fragment. Adopt the session so the link actually signs you in, scrub the
// tokens from the address bar, and for recovery links offer to set a new
// password immediately.
function adoptHashSession() {
  const h = new URLSearchParams(location.hash.replace(/^#/, ""));
  if (!h.get("access_token")) return null;
  saveSession({
    access_token: h.get("access_token"),
    refresh_token: h.get("refresh_token") || "",
    email: null,
    expires_at: Math.floor(Date.now() / 1000) + Number(h.get("expires_in") || 3600),
  });
  const type = h.get("type");
  history.replaceState(null, "", location.pathname);
  return type || "signin";
}

async function boot() {
  await finishMalConnect(); // OAuth return from "Connect MyAnimeList"
  // Recovery links (and their expired/used errors) belong to /reset. Links
  // sent before redirect_to pointed there, or that fell back to the Site
  // URL, land here: hand them over, fragment intact, without adopting the
  // recovery tokens as a dashboard session.
  const h = new URLSearchParams(location.hash.replace(/^#/, ""));
  if (h.get("type") === "recovery" || h.get("error_code")) {
    location.replace("./reset.html" + location.hash);
    return;
  }
  // Deep links from the other pages (link.html's sidebar): #stats, #send, …
  const place = location.hash.match(/^#(today|stats|library|discover|send|catalogues|mal)$/)?.[1];
  if (place) {
    state.tab = PLACES[place] || place;
    state.place = PLACES[place] ? place : null;
    history.replaceState(null, "", location.pathname + location.search);
  }
  adoptHashSession();
  const session = loadSession();
  if (session?.access_token) showDashboard(session);
  // Signed out, the MAL panel never renders — surface a pending connection
  // message on the sign-in screen instead of dropping it.
  else renderSignIn(state.malError || "", { error: !!state.malError });
}

boot();
