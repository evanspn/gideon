# Cross-platform reading-progress sync

gideon stores reading progress locally (`gideon-core`'s `ProgressStore`: a map
of `chapter_key → {current_page, total_pages}`, where `chapter_key` is the
library-relative path). This document describes syncing that across the web app
and the Kobo device so a reader's place follows them.

## Decisions

- **Backend:** Supabase (managed Postgres + Auth + auto REST/RPC API + RLS).
  Chosen over Neon because it gives a secure client API and hosted auth with no
  server to host. (No Neon credential is configured anyway.)
- **Identity:** Supabase Auth **email + password**. The account is created once
  on the web (from a phone); the device just signs in with the same email +
  password. No email round-trip at sign-in, so it needs no custom SMTP and works
  on the free tier (signups are auto-confirmed).
- **Conflict rule:** **furthest-page-wins** (monotonic). Two devices reading
  the same chapter offline converge to the higher `current_page`; a stale
  device can never rewind another. Enforced server-side by the
  `upsert_progress` RPC, not by clients. `updated_at` orders the UI
  ("continue reading"), it does **not** decide conflicts (clock skew is not
  trusted).
- **Offline-first:** the local `ProgressStore` stays authoritative; sync is a
  background reconcile that catches up when online and never blocks reading or
  corrupts the local store on failure.
- **Privacy:** row-level security scopes every row to its owner; clients send
  a JWT, never a `user_id`; the RPC derives identity from `auth.uid()`; no
  anon access to user data.

## Schema

See `supabase/migrations/0001_reading_progress.sql`:

- `public.reading_progress (user_id, chapter_key, current_page, total_pages,
  updated_at)`, PK `(user_id, chapter_key)`, RLS owner-only.
- `public.upsert_progress(chapter_key, current_page, total_pages)` — a
  `security definer` RPC that upserts with `current_page = greatest(stored,
  incoming)` (furthest-page-wins), `user_id := auth.uid()`. `execute` granted
  only to `authenticated`.

Book places (`supabase/migrations/0007_book_places.sql`), the EPUB reader's
counterpart:

- `public.book_places (user_id, book_key, chapter, block, line, chapters,
  title, author, updated_at)`, PK `(user_id, book_key)`, RLS owner-only.
  `book_key` is the book's path under `Books/`; the place is a chapter, a
  paragraph and a wrapped line, never a page (pages depend on the text size).
- `public.upsert_book_place(book_key, chapter, block, line, chapters, title,
  author)` — furthest-place-wins: `(chapter, block, line)` compared as a tuple,
  so a device that is behind cannot rewind the reader. Same sweep, same
  cursor discipline (`SyncState.book_cursor` / `server_places`), same
  offline-first promises as manga progress; the device folds pulled places
  into `Books/.gideon-places.json` with `BookPlaces::merge_save`.

## Sync protocol (client ↔ Supabase)

- **Push** (on chapter close / app background / short idle — debounced, never
  per page turn): for each locally-changed chapter, call
  `rpc('upsert_progress', { p_chapter_key, p_current_page, p_total_pages })`
  with the user's JWT.
- **Pull** (on app foreground / login): `select * from reading_progress where
  updated_at > <last_pull>`; merge each into the local store with the same
  furthest-page-wins rule (`local = max(local_page, remote_page)`), so pull and
  push are symmetric and idempotent.
- **Auth:** email + password sign-in (`grant_type=password`) returns a session
  (access + refresh token) persisted on-device; expired tokens refresh silently;
  logged-out/expired ⇒ read locally, queue syncs, resume after re-auth. Never
  hard-fail the app.

## Deploy / apply

1. Provision the Supabase project (region near the user) via the Supabase MCP
   (`create_project`), or the dashboard.
2. Apply `supabase/migrations/0001_reading_progress.sql` (`apply_migration`).
3. Enable Auth → Email (email + password); turn on auto-confirm
   (`mailer_autoconfirm`) so a web signup works immediately on the device.
4. Wire clients with the project URL + anon (publishable) key; never embed the
   service-role key in the device or web app — the device only ever uses the
   anon key plus the user's JWT, and RLS does the rest.

## Auth on the device

Sign-in uses **email + password** (GoTrue `token?grant_type=password`): the
account is created once on the web, and the device shows an email keyboard then
a password keyboard and signs in — no browser-redirect callback to catch and no
emailed code to wait for (which the free tier can't deliver without custom
SMTP). The returned session (access + refresh token) is persisted per profile
and the short-lived access token is refreshed silently from the refresh token.

## Concurrency (device)

The background sync thread and the reader both write a profile's `progress.json`,
so writes are coordinated to avoid lost updates:

- All writes take a process-wide lock and use a per-write-unique temp file, so
  two writers can't corrupt each other (`ProgressStore::save` / `merge_save` /
  `overlay_save`).
- Both the **reader** and **sync** write with `merge_save`: furthest-page-wins,
  so a write only ever *raises* a page and neither can rewind the other. Local
  reading never diverges below the furthest page the account has reached — a
  deliberate flip-back to re-read doesn't record a lower position (never-rewind
  is the cardinal rule). Mark-unread is the deliberate exception: it uses
  `ProgressStore::forget` (a lock-held remove) since a merge can't remove.
- Only one reconcile runs at a time (an in-flight guard in `gideon-app::sync`),
  so overlapping triggers don't double-spend the rotating refresh token.

## Account ↔ profile binding

An account's session and sync bookkeeping live **inside the profile's `.gideon`
directory** (`sync_session.json`, `sync_state.json`), next to that profile's
`progress.json`. So a profile is bound to exactly one cloud account: switching
profiles switches all of it.

Signing a profile into a *different* account wipes this profile's local reading
and cursor (`gideon_sync::account::Account::verify`), so the prior user's rows
neither get pushed up into the new account nor linger in its library. The switch
is detected against a **durable owner marker** (`sync_owner`) rather than the
live session — it survives sign-out, so the common sign-out-then-sign-in-as-
someone-else flow is caught, not just a direct account swap. A *first* sign-in
(no prior owner) keeps the device's own offline reading and pushes it up.

## Status

- ✅ Schema + RLS + furthest-page-wins RPC (this migration).
- ✅ `sync-architect` persona (`.claude/agents/`) to guide/review the system.
- ✅ Device sync client (`gideon-sync`): pure reconcile logic + the Supabase
  transport (PostgREST pull, `upsert_progress` RPC push), email + password auth
  with session refresh, and per-profile `Account` orchestration with the
  cross-account reset guard.
- ✅ Live Supabase project provisioned + migration applied; project URL + anon
  key wired into the device, with the account/sign-in UI (email → password).
- ✅ Web dashboard (`web/`): sign in with the same email + password, view the
  synced `reading_progress`. Deployed to Vercel.

## MyAnimeList: the authority for chapters read

MyAnimeList holds one number per manga (chapters read) plus a status, and it
is **authoritative** for both across every gideon device. Page-within-chapter
has no home on MAL, so it stays in `reading_progress` (furthest-page-wins,
above). Code: `crates/gideon-sync/src/mal.rs` (rules, queue, transport),
`Account::sync_mal` / `Account::note_chapter`, `api/mal-progress.js`.

**Where the MAL connection lives.** Server-side, in `mal_links` (migration
0008), one row per gideon user, sealed with a key derived from
`MAL_CLIENT_SECRET`. Devices and the dashboard call the gideon-sync site with
their Supabase JWT; the site verifies it with Supabase Auth and reads/writes
the row *with that JWT*, so RLS limits every request to its own user's link.
No MAL token, refresh token or client secret is ever on a device or in a
browser. Token refresh is server-side and single-winner (`updated_at` compare-
and-swap). Browsers that connected under the old browser-held scheme hand
their tokens over once (`POST /api/mal-progress?action=link`) and forget them.

**Mapping.** A series syncs with MAL when it has an id: the user's override
(`SeriesRef.mal_override`, set with `gideon mal-link <library> <series>
<id|none|auto>`; 0 opts out) else the Jikan title match (`SeriesMeta.mal_id`).
Unmatched series sync through `reading_progress` only. Chapter files are
numbered from their names (`gideon_core::chapter`), falling back to reading
order for the whole series when any name lacks a number.

**What counts as read (the 50% rule).** A chapter counts — and is queued for
MAL — only when the furthest page reached covers at least half its pages
(`MAL_READ_THRESHOLD`), finishing included. It's queued at the moment it
crosses, so opening the wrong chapter and backing out never reaches MAL. A
series' count is the highest chapter number that passed, so a mistaken jump
to chapter 40 doesn't set MAL to 40. "completed" is only sent when the last
chapter (MAL's final count) passes.

**Queue.** `.gideon/mal_queue.json`, one pending `{mal_id, chapters_read,
status, at, allow_decrease}` per series, latest wins; a pending explicit
unread stays an unread through later progress. Mark-unread of a counted
chapter queues `allow_decrease`.

**Reconcile** (on library open/app start, chapter close, wake once the radio
is back, pre-sleep, and "Sync now"; on the existing background sync thread,
after the `reading_progress` merge):

1. Push the queue. The server reads MAL's entry first and never lowers the
   count unless `allow_decrease`. Applied/kept updates leave the queue;
   failures stay. A 429 stops the batch.
2. Pull the whole list (paginated) and apply it: chapters up to MAL's count
   become read, *finished* chapters past it become unread (MAL wins even when
   local was ahead), and "continue" moves to the next chapter, page 1. Series
   with a still-pending update, and series MAL doesn't list, are left alone.
   Page positions in unfinished chapters are never touched.
3. Failures back off (1 min doubling to 6 h; a 429 enters at 8 min or
   `Retry-After`); "Sync now" ignores the backoff. A site 401 refreshes the
   Supabase session once and retries.

The first reconcile after linking offers every mapped series' existing count
to MAL (never lowering it), so linking can't mark old reading unread.

The dashboard no longer pushes to MAL on its own (that would undo a device's
explicit unread); it shows MAL's counts on the shelf, and keeps "Sync Kobo
reading" as a manual, never-lowering catch-up.

### Where you continue

- **Page position always syncs**, with no threshold: every page turn goes to
  Supabase as before (furthest page wins inside a chapter). Only MAL's
  chapter count waits for the 50% rule.
- **Latest wins for which chapter**: when a pulled row is newer than the
  chapter this device last had open in that series, "continue" follows it.
- **Never behind MAL**: after the MAL pull, a "continue" chapter MAL already
  counts as read moves to the first chapter past MAL's count, page 1 (a
  position already inside that chapter is kept). A series completed on MAL
  is shown read and opens at its last chapter.

### A series arriving on a device

When a series lands on a device (source download, sideload, Send to Kobo) or
gains its MAL id, it is brought level with the last pulled MAL list
(`mal_list.json`, beside `progress.json`): chapters up to MAL's count are
marked read and "continue" points past them. This is local, so it works
offline and never blocks; the next online sync corrects it. It never writes
to MAL. Chapters map by the source's own numbers in the file names
("Chapter 10.5"), so a partial download maps correctly; only an unnumbered
series falls back to reading order. If MAL's next chapter isn't downloaded,
opening the series says "Continue at chapter N — not downloaded yet" over the
chapter list it is downloaded from.

### The Library is the whole MAL list

Every signed-in, linked device lists the whole MAL list in its Library:
reading, on hold, plan to read and completed (dropped stays out). A series on
the device shows as itself; the rest follow it as entries marked "not
downloaded", with MAL's status and "Ch N of M". It comes from the cached
`mal_list.json`, so it works offline, and it rebuilds whenever a sync lands a
new list: an entry removed on MAL leaves the Library, but nothing on disk is
ever deleted. Nothing downloads on its own (Kobo storage and bandwidth are
small).

Opening an entry offers its chapter from a source: "Download chapter N"
(MAL's next) and "All chapters", from the source this series was last
downloaded from on any of the user's devices. Devices publish that, per
series, to `series_origins` (migration 0008; each user reads and writes only
their own rows) and every pull returns it. An entry with no source, or whose
match is low-confidence, opens the search for its title instead; what is
downloaded from there is pinned to that MAL entry (a `mal_override`). The
desktop caches MAL's cover art (`.gideon/mal_covers/`, only from
`cdn.myanimelist.net`, at most 60 per sync); the Kobo never fetches it and
draws a framed title card.

On the desktop the Library reads as one library, what's been read plus what
can be read: every row, downloaded or not, carries MAL's status and "Ch N of
M" (a downloaded series MAL lists gets an outlined "MAL · Reading · Ch 8 of
30" chip). Opening (double-click, Enter, or the inspector's "Find on your
sources") an entry that isn't on the Mac searches the installed sources at
once: MAL's title, then its English title and synonyms (`alt_titles`, pulled
with the list) one at a time until something is found. The source a device
got it from before leads the results, marked "used before" ("check the
match" when that match is low-confidence), and is listed even when the
search misses it. Choosing a result downloads MAL's chapter from it, opens
it, and pins the series to the entry. "Download chapter N" stays in the
inspector and the right-click menu for entries with a known source. The Kobo
keeps its sheet.

The web dashboard shows the same list (it asks `GET /api/mal-progress`
whenever signed in): read series carry MAL's count, the rest follow under
"On your MyAnimeList" with status, "Ch N of M", a hatched bar and MAL's
cover. Tapping one shows its progress and any chapters a device shared
(`chapter_pages` of the folders that map to it), which open in the web
reader. The web can't reach sources, so it never searches.

### Matching series to MAL

Matches are kept per account in `mal_matches` (migration 0008) and come with
every pull. Precedence on a device: its own `gideon mal-link` override, then
the user's pick on the web ("Match on MyAnimeList"), then the device's
metadata match, then the web's automatic match. Matching compares every title
MAL has (main, English, Japanese, synonyms), ignores case, punctuation,
spacing ("BloodCovered"), a leading "The" and "½"/"1_2", uses an author in
the folder name ("Judge (TONOGAI Yoshiki)") to pick between namesakes, and
allows every MAL type with comics preferred over novels.
