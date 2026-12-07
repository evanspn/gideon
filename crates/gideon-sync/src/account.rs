//! Per-profile account + sync orchestration — the one type the app drives.
//!
//! Everything an account needs lives inside a single profile's `.gideon`
//! directory, right beside its `progress.json`:
//!
//! - `sync_session.json` — the signed-in [`Session`] (tokens + email)
//! - `sync_state.json` — the [`SyncState`] pull cursor + per-chapter server high-water marks
//!
//! Keeping these **per profile** is what binds a profile to exactly one cloud
//! account: switching profiles switches every one of these files, so one
//! profile's reading can never sync into another account. And signing a profile
//! into a *different* account wipes this profile's local reading + bookkeeping
//! (see [`Account::verify`]), so a previous user's rows can neither be pushed up
//! into the new account nor linger in its library.
//!
//! The project connection ([`SupabaseConfig`]) is device-global (it identifies
//! the backend, not the user), so it's passed in rather than stored here.

use std::path::{Path, PathBuf};

use std::collections::BTreeMap;

use gideon_core::{BookPlaces, ProgressStore, ReadingProgress, SeriesIndex};

use crate::mal::{MalError, MalQueue, MalState, SeriesChapters, SiteTransport};

use crate::supabase::{
    AuthClient, RemoteCatalog, SendItem, Session, SupabaseConfig, SupabaseTransport,
};
use crate::{Result, SyncOutcome, SyncState, Syncer};

const SESSION_FILE: &str = "sync_session.json";
const STATE_FILE: &str = "sync_state.json";
const PROGRESS_FILE: &str = "progress.json";
/// Durable record of which account `progress.json` belongs to. Unlike the
/// session, it survives sign-out — so signing a profile into a *different*
/// account is detected even across the usual sign-out-then-sign-in flow.
const OWNER_FILE: &str = "sync_owner";

/// Reading-progress sync for one profile against one Supabase project.
pub struct Account {
    config: SupabaseConfig,
    /// The profile's `.gideon` directory (holds progress + sync bookkeeping).
    dir: PathBuf,
}

impl Account {
    /// `gideon_dir` is the profile's `.gideon` directory (the one that holds
    /// `progress.json`).
    pub fn new(config: SupabaseConfig, gideon_dir: impl Into<PathBuf>) -> Self {
        Self {
            config,
            dir: gideon_dir.into(),
        }
    }

    fn session_path(&self) -> PathBuf {
        self.dir.join(SESSION_FILE)
    }
    fn state_path(&self) -> PathBuf {
        self.dir.join(STATE_FILE)
    }
    fn progress_path(&self) -> PathBuf {
        self.dir.join(PROGRESS_FILE)
    }
    fn owner_path(&self) -> PathBuf {
        self.dir.join(OWNER_FILE)
    }

    /// The account `progress.json` currently belongs to (durable across
    /// sign-out), or `None` if this profile has never been signed in.
    fn owner(&self) -> Option<String> {
        std::fs::read_to_string(self.owner_path())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// The signed-in session, if any (unreadable/absent ⇒ `None`).
    pub fn session(&self) -> Option<Session> {
        let bytes = std::fs::read(self.session_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// The email of the signed-in account, for the account UI.
    pub fn email(&self) -> Option<String> {
        self.session().map(|s| s.email)
    }

    pub fn is_signed_in(&self) -> bool {
        self.session().is_some()
    }

    /// Sign in with email + password (the account is created once on the web)
    /// and persist the session. On a *different* account than was signed in
    /// before, wipe this profile's local reading data and sync bookkeeping too —
    /// a profile is bound to one account, so account A's chapters must not (a)
    /// get pushed up into account B, nor (b) linger in B's library. First-time
    /// sign-in (no previous account) keeps the local `progress.json` and pushes
    /// it up — it's this device's own reading.
    pub fn sign_in(&self, email: &str, password: &str, now: u64) -> Result<Session> {
        // Compare against the *durable owner*, not the live session: the usual
        // flow is sign-out (session gone, progress kept) then sign-in, so a
        // session-based check would miss the switch and re-push the prior user's
        // rows into the new account.
        let previous_owner = self.owner();
        let session = AuthClient::new(self.config.clone()).sign_in(email, password, now)?;

        let switching_accounts = previous_owner
            .as_deref()
            .is_some_and(|prev| prev != session.email);
        if switching_accounts {
            // Different user on this profile: drop the prior account's local
            // reading and cursor entirely, so nothing of theirs leaks into the
            // new account (in either direction).
            let _ = std::fs::remove_file(self.progress_path());
            let _ = std::fs::remove_file(self.state_path());
            // …and the previous account's MyAnimeList queue, which must
            // never reach the new account's list.
            let _ = std::fs::remove_file(self.dir.join(crate::mal::QUEUE_FILE));
            let _ = std::fs::remove_file(self.dir.join(crate::mal::STATE_FILE));
            let _ = std::fs::remove_file(self.dir.join(crate::mal::LIST_FILE));
        }
        self.write_owner(&session.email)?;
        self.save_session(&session)?;
        Ok(session)
    }

    /// Record `email` as the durable owner of this profile's `progress.json`.
    fn write_owner(&self, email: &str) -> Result<()> {
        if let Some(parent) = self.owner_path().parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::Error::Transport(e.to_string()))?;
        }
        std::fs::write(self.owner_path(), email).map_err(|e| crate::Error::Transport(e.to_string()))
    }

    /// Sign out: forget the session and the sync cursor (so a later sign-in
    /// starts clean), but keep local `progress.json` — reading works offline —
    /// and keep the durable owner marker, so signing this profile into a
    /// *different* account afterwards is still detected as a switch and wipes the
    /// prior user's rows (see [`Self::verify`]).
    pub fn sign_out(&self) -> Result<()> {
        let _ = std::fs::remove_file(self.session_path());
        let _ = std::fs::remove_file(self.state_path());
        Ok(())
    }

    /// Reconcile this profile's progress with the cloud: refresh the access
    /// token if it's near expiry, pull remote rows and merge them
    /// (furthest-page-wins), push the chapters we're ahead on, then persist the
    /// updated store, sync state, and (possibly refreshed) session.
    ///
    /// Requires being signed in; returns a transport error otherwise. Callers
    /// run this off the UI thread and treat any error as "stay local, retry
    /// later" — the local store is only written on a successful reconcile.
    pub fn sync(&self, now: u64) -> Result<SyncOutcome> {
        let session = self.ensure_fresh_session(now)?;

        let mut store = ProgressStore::load(&self.progress_path()).unwrap_or_default();
        let mut state = self.load_state();

        let before = store.clone_progress();
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token.clone());
        let outcome = Syncer::new(transport).sync(&mut store, &mut state)?;
        // A chapter another gideon surface (the web reader) read past the
        // MyAnimeList threshold arrives here as a pulled page: queue it for
        // MAL like a chapter read on this device. Only once this profile has
        // been baselined — the first MAL sync offers everything anyway.
        self.queue_crossings(&before, &store, now);

        // Persist only after a clean reconcile, so a mid-sync failure never
        // corrupts the local store or advances the cursor past unmerged rows.
        // merge_save (not save): this runs on a background thread that races the
        // reader's own writes — folding in (furthest-page-wins) rather than
        // blind-overwriting means a page the reader just advanced isn't lost.
        store
            .merge_save(&self.progress_path())
            .map_err(|e| crate::Error::Transport(e.to_string()))?;
        self.save_state(&state)?;
        Ok(outcome)
    }

    /// Whether the local store holds reading progress the server hasn't got
    /// yet — i.e. whether a sync would actually push anything. Local-only (two
    /// small file reads, no network), so callers can ask it on the UI thread
    /// before deciding a sync is worth waiting on.
    pub fn has_unpushed(&self) -> bool {
        if !self.is_signed_in() {
            return false;
        }
        let store = ProgressStore::load(&self.progress_path()).unwrap_or_default();
        !crate::pending_pushes(&store, &self.load_state()).is_empty()
    }

    /// Like [`Account::has_unpushed`], for the book places under `books_dir`.
    pub fn has_unpushed_places(&self, books_dir: &Path) -> bool {
        if !self.is_signed_in() {
            return false;
        }
        let places = BookPlaces::load(books_dir);
        !crate::pending_place_pushes(&places, &BTreeMap::new(), &self.load_state()).is_empty()
    }

    /// Reconcile the book places in `books_dir` (the device's Books folder)
    /// the way [`Account::sync`] does manga progress: pull, merge
    /// furthest-place-wins, push what this device is further into. Titles
    /// and authors come from the shelf so the dashboard can name the books.
    pub fn sync_places(&self, now: u64, books_dir: &Path) -> Result<SyncOutcome> {
        let session = self.ensure_fresh_session(now)?;
        let mut places = BookPlaces::load(books_dir);
        let mut state = self.load_state();
        let names: BTreeMap<String, (String, Option<String>)> = gideon_core::books::scan(books_dir)
            .unwrap_or_default()
            .into_iter()
            .map(|b| (b.relative_path, (b.title, b.author)))
            .collect();
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token.clone());
        let outcome = Syncer::new(transport).sync_places(&mut places, &names, &mut state, now)?;
        // The reader may have turned a page while this ran: fold, never
        // overwrite.
        places
            .merge_save(books_dir)
            .map_err(|e| crate::Error::Transport(e.to_string()))?;
        self.save_state(&state)?;
        Ok(outcome)
    }

    /// Load the signed-in session, refreshing (and persisting) the access token
    /// if it's near expiry. Errors if signed out or the refresh fails.
    fn ensure_fresh_session(&self, now: u64) -> Result<Session> {
        let mut session = self
            .session()
            .ok_or_else(|| crate::Error::Transport("not signed in".into()))?;
        if session.needs_refresh(now) {
            session = AuthClient::new(self.config.clone()).refresh(&session, now)?;
            self.save_session(&session)?;
        }
        Ok(session)
    }

    /// The chapter keys whose page URLs have already been published.
    pub fn published_pages(&self) -> std::collections::BTreeSet<String> {
        self.load_state().published_pages
    }

    /// Publish one chapter's resolved page image URLs to `chapter_pages` so the
    /// web reader can load them. The device is the only thing that can resolve a
    /// source's page URLs (its home IP isn't datacenter-blocked), so this is how
    /// a downloaded chapter becomes readable on the web. Refreshes the session
    /// if needed; best-effort — a transport error is the caller's to retry.
    pub fn publish_chapter_pages(
        &self,
        now: u64,
        chapter_key: &str,
        page_urls: &[String],
    ) -> Result<()> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.set_chapter_pages(chapter_key, page_urls)
    }

    /// The pending "send to Kobo" titles the web enqueued for this account,
    /// newest first. Refreshes the session if needed; best-effort (the caller
    /// treats an error as "no sends this sweep").
    pub fn fetch_sends(&self, now: u64) -> Result<Vec<SendItem>> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.fetch_pending_sends()
    }

    /// The bytes of a file the phone uploaded (a `kind = file` send).
    pub fn download_upload(&self, now: u64, object_path: &str) -> Result<Vec<u8>> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.download_upload(object_path)
    }

    /// Delete an uploaded file once it is on the device.
    pub fn delete_upload(&self, now: u64, object_path: &str) -> Result<()> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.delete_upload(object_path)
    }

    /// The OPDS catalogues added on the phone, oldest first.
    pub fn fetch_book_catalogs(&self, now: u64) -> Result<Vec<RemoteCatalog>> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.fetch_book_catalogs()
    }

    /// Mark a file send failed, with the reason the phone should show.
    pub fn mark_send_failed(&self, now: u64, id: &str, error: &str) -> Result<()> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.mark_send_failed(id, error)
    }

    /// Mark a send as opened (the device has shown/handled it) so it clears from
    /// the badge and isn't offered again.
    pub fn mark_send_opened(&self, now: u64, id: &str) -> Result<()> {
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        transport.mark_send_opened(id)
    }

    /// Record that `keys` have been published, so a later sweep skips them.
    /// Folds into the existing state (a concurrent sync may have advanced the
    /// cursor); runs on the same background thread as the sweep, so there's no
    /// race with that sweep's own writes.
    pub fn mark_pages_published(&self, keys: &[String]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut state = self.load_state();
        for k in keys {
            state.published_pages.insert(k.clone());
        }
        self.save_state(&state)
    }

    // --- MyAnimeList ------------------------------------------------------

    fn library_dir(&self) -> PathBuf {
        self.dir.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    fn mal_queue_path(&self) -> PathBuf {
        self.dir.join(crate::mal::QUEUE_FILE)
    }

    fn mal_state_path(&self) -> PathBuf {
        self.dir.join(crate::mal::STATE_FILE)
    }

    /// This profile's MyAnimeList reconcile bookkeeping.
    pub fn mal_state(&self) -> MalState {
        MalState::load(&self.mal_state_path())
    }

    /// How many series have changes waiting to reach MyAnimeList.
    pub fn mal_pending(&self) -> usize {
        MalQueue::load(&self.mal_queue_path()).len()
    }

    /// Every library series with a MyAnimeList id, its chapter files numbered
    /// (see [`gideon_core::chapter::chapter_numbers`]), with the series' final
    /// chapter count when MAL knows it. Series without an id — no confident
    /// match and no override — sync through gideon's own sync only.
    pub fn mal_series(&self) -> Vec<(SeriesChapters, Option<u32>)> {
        let library = self.library_dir();
        let index = SeriesIndex::load(&library);
        let matches = self.mal_state().matches;
        let dirs: std::collections::BTreeSet<&str> = index
            .iter()
            .map(|(d, _)| d)
            .chain(matches.keys().map(String::as_str))
            .collect();
        dirs.into_iter()
            .filter_map(|dir| self.mapped_series(&library, &index, &matches, dir))
            .collect()
    }

    /// One series' MAL id and chapters, if it has an id. Precedence: this
    /// device's own override (`gideon mal-link`), then the user's pick on the
    /// web, then the device's metadata match, then the web's automatic match.
    fn mapped_series(
        &self,
        library: &Path,
        index: &SeriesIndex,
        matches: &BTreeMap<String, crate::mal::ServerMatch>,
        dir: &str,
    ) -> Option<(SeriesChapters, Option<u32>)> {
        let r = index.get(dir);
        let server = matches.get(dir);
        let mal_id = match (r.and_then(|r| r.mal_override), server) {
            (Some(0), _) => None,
            (Some(id), _) => Some(id),
            (None, Some(m)) if m.user => m.mal_id,
            _ => r
                .and_then(|r| r.meta.as_ref().and_then(|m| m.mal_id))
                .or(server.and_then(|m| m.mal_id)),
        }?;
        let total = r.and_then(|r| r.meta.as_ref().and_then(|m| m.total_chapters));
        Some((series_chapters(library, dir, mal_id)?, total))
    }

    /// Bring one series level with the last pulled MAL list, locally and
    /// without the network — for the moment a series arrives on the device
    /// (download, sideload, Send to Kobo) or gains its MAL id. Marks chapters
    /// up to MAL's count read and moves "continue" past them. Never queues
    /// anything for MAL: arriving on a device is not reading. A no-op when
    /// signed out, unmapped, or MAL doesn't list the series.
    pub fn apply_cached_mal(
        &self,
        series_dir: &str,
        page_count: &mut dyn FnMut(&Path) -> Option<usize>,
    ) -> crate::mal::ApplyReport {
        if !self.is_signed_in() {
            return Default::default();
        }
        let library = self.library_dir();
        let index = SeriesIndex::load(&library);
        let matches = self.mal_state().matches;
        let Some((series, _)) = self.mapped_series(&library, &index, &matches, series_dir) else {
            return Default::default();
        };
        let entries = crate::mal::load_list(&self.dir.join(crate::mal::LIST_FILE));
        let pending = MalQueue::load(&self.mal_queue_path()).ids();
        ProgressStore::modify(&self.progress_path(), |store| {
            let r = crate::mal::apply_mal(store, &[series], &entries, &pending, &mut |key| {
                page_count(&library.join(key))
            });
            (r.changed(), r)
        })
        .unwrap_or_default()
    }

    /// The reader's MyAnimeList list as Library entries for the series that
    /// are NOT on this device (see [`crate::mal_shelf`]). `None` when there
    /// is no cached list (signed out, never linked, never synced) — the
    /// Library then shows only what is on the device, as before. Local file
    /// reads only; safe on the UI thread. Never touches the library.
    pub fn mal_shelf(&self) -> Option<Vec<crate::mal_shelf::ShelfEntry>> {
        let list_path = self.dir.join(crate::mal::LIST_FILE);
        if !list_path.exists() {
            return None;
        }
        let entries = crate::mal::load_list(&list_path);
        let state = self.mal_state();
        let on_device: std::collections::BTreeSet<u32> =
            self.mal_series().iter().map(|(s, _)| s.mal_id).collect();
        // This device's own records come first: a series downloaded here
        // once (and since deleted) still knows its source.
        let mut origins = self.index_origins(false);
        origins.extend(state.origins.iter().cloned());
        Some(crate::mal_shelf::build_shelf(
            &entries,
            &on_device,
            &state.matches,
            &origins,
        ))
    }

    /// MAL's status and count for each series on this device that maps to
    /// a listed entry, by series folder (see
    /// [`crate::mal_shelf::local_progress`]). `None` when there is no list.
    pub fn mal_local_progress(
        &self,
    ) -> Option<std::collections::BTreeMap<String, crate::mal_shelf::ShelfEntry>> {
        let list_path = self.dir.join(crate::mal::LIST_FILE);
        if !list_path.exists() {
            return None;
        }
        let entries = crate::mal::load_list(&list_path);
        let mapped: Vec<(String, u32)> = self
            .mal_series()
            .into_iter()
            .map(|(s, _)| (s.series_dir, s.mal_id))
            .collect();
        Some(crate::mal_shelf::local_progress(&entries, &mapped))
    }

    /// Where this device's series came from, with the MAL id each maps to:
    /// those with chapters on the device (`on_device`), or those without.
    fn index_origins(&self, on_device: bool) -> Vec<crate::mal_shelf::SeriesOrigin> {
        let library = self.library_dir();
        let index = SeriesIndex::load(&library);
        let matches = self.mal_state().matches;
        index
            .iter()
            .filter_map(|(dir, r)| {
                let here = self.mapped_series(&library, &index, &matches, dir);
                let has_files = series_chapters(&library, dir, 0).is_some();
                if has_files != on_device || r.source_id.is_empty() || r.manga_id.is_empty() {
                    return None;
                }
                let mal_id = here
                    .map(|(s, _)| s.mal_id)
                    .or_else(|| r.mal_override.filter(|id| *id > 0))
                    .or_else(|| r.meta.as_ref().and_then(|m| m.mal_id));
                Some(crate::mal_shelf::SeriesOrigin {
                    series: dir.to_string(),
                    mal_id,
                    source_id: r.source_id.clone(),
                    source_name: r.source_name.clone(),
                    manga_id: r.manga_id.clone(),
                    manga_title: r.manga_title.clone(),
                    cover_url: r.cover_url.clone(),
                })
            })
            .collect()
    }

    /// Where a MyAnimeList entry's cover is cached on this device.
    pub fn mal_cover_path(&self, mal_id: u32) -> PathBuf {
        self.dir.join("mal_covers").join(format!("{mal_id}.img"))
    }

    /// Publish where this device's series came from (`series_origins`), so
    /// the account's other devices can offer them for download. Sends only
    /// what changed since the last publish. Best-effort: a project without
    /// the table answers 404 and nothing else is affected.
    fn publish_origins(&self, access_token: &str, state: &mut MalState) {
        let mine = self.index_origins(true);
        let changed: Vec<crate::mal_shelf::SeriesOrigin> = mine
            .into_iter()
            .filter(|o| state.origins_sent.get(&o.series) != Some(&o.signature()))
            .collect();
        if changed.is_empty() {
            return;
        }
        let transport = SupabaseTransport::new(self.config.clone(), access_token.to_string());
        match transport.upsert_series_origins(&crate::mal_shelf::origins_rows(&changed)) {
            Ok(()) => {
                for o in changed {
                    state.origins_sent.insert(o.series.clone(), o.signature());
                }
            }
            Err(e) => eprintln!("sync: couldn't publish series origins ({e})"),
        }
    }

    /// Where MAL says to pick a series up when that chapter isn't on the
    /// device: `Some((chapter number, completed))` when MAL's next chapter
    /// (or, for a completed series, any) isn't among the downloaded files.
    pub fn mal_continue_hint(&self, series_dir: &str) -> Option<(f32, bool)> {
        let library = self.library_dir();
        let index = SeriesIndex::load(&library);
        let matches = self.mal_state().matches;
        let (series, _) = self.mapped_series(&library, &index, &matches, series_dir)?;
        let entries = crate::mal::load_list(&self.dir.join(crate::mal::LIST_FILE));
        let entry = entries.iter().find(|e| e.mal_id == series.mal_id)?;
        if entry.status == "completed" {
            return None; // everything here is read; it opens at the last chapter
        }
        let next = entry.chapters_read as f32 + 1.0;
        let have = series
            .chapters
            .iter()
            .any(|(_, n)| *n > entry.chapters_read as f32);
        (!have && entry.chapters_read > 0).then_some((next, false))
    }

    /// Record a change to `chapter_key`'s progress for MyAnimeList. `before`
    /// is the chapter's progress before the change. Queues an update only when
    /// the change carried the chapter across [`crate::mal::MAL_READ_THRESHOLD`]
    /// (`unread == false`), or when a chapter that counted was explicitly
    /// marked unread (`unread == true`, which may lower MAL). A no-op for
    /// signed-out profiles and series without a MAL id. Local and cheap (a
    /// few small file reads); safe on the UI thread.
    pub fn note_chapter(
        &self,
        chapter_key: &str,
        before: Option<ReadingProgress>,
        now: u64,
        unread: bool,
    ) {
        if !self.is_signed_in() {
            return;
        }
        let store = ProgressStore::load(&self.progress_path()).unwrap_or_default();
        let after = store.get(chapter_key);
        let relevant = if unread {
            before.as_ref().is_some_and(crate::mal::counts_as_read)
        } else {
            crate::mal::crossed_threshold(before.as_ref(), after.as_ref())
        };
        if !relevant {
            return;
        }
        let series_dir = chapter_key.split('/').next().unwrap_or(chapter_key);
        let library = self.library_dir();
        let index = SeriesIndex::load(&library);
        let matches = self.mal_state().matches;
        let Some((series, total)) = self.mapped_series(&library, &index, &matches, series_dir)
        else {
            return;
        };
        if let Some(update) = crate::mal::update_for(&store, &series, total, now, unread) {
            let _ = MalQueue::modify(&self.mal_queue_path(), |q| q.enqueue(update));
        }
    }

    /// Queue every mapped chapter that crossed the threshold between `before`
    /// and `after` (a Supabase merge), once the profile is baselined.
    fn queue_crossings(
        &self,
        before: &BTreeMap<String, ReadingProgress>,
        after: &ProgressStore,
        now: u64,
    ) {
        if !self.mal_state().baselined {
            return;
        }
        let crossed: Vec<&str> = after
            .entries()
            .filter(|(k, p)| crate::mal::crossed_threshold(before.get(*k), Some(p)))
            .map(|(k, _)| k)
            .collect();
        if crossed.is_empty() {
            return;
        }
        let series = self.mal_series();
        let _ = MalQueue::modify(&self.mal_queue_path(), |q| {
            for (s, total) in &series {
                if crossed
                    .iter()
                    .any(|k| s.chapters.iter().any(|(c, _)| c == k))
                {
                    if let Some(u) = crate::mal::update_for(after, s, *total, now, false) {
                        q.enqueue(u);
                    }
                }
            }
        });
    }

    /// Reconcile this profile with MyAnimeList: push the queue, then pull the
    /// list and apply it locally (MAL wins). Automatic runs respect the
    /// backoff a failure scheduled; `manual` ("Sync now") goes regardless.
    /// Blocking network I/O — call it from a background thread only.
    ///
    /// `page_count` reads a chapter's page count from its file, for chapters
    /// MAL marks read that were never opened here.
    pub fn sync_mal(
        &self,
        now: u64,
        site: &str,
        manual: bool,
        page_count: &mut dyn FnMut(&Path) -> Option<usize>,
    ) -> std::result::Result<MalOutcome, MalError> {
        let state_path = self.mal_state_path();
        let mut state = MalState::load(&state_path);
        if !manual && !state.due(now) {
            return Ok(MalOutcome {
                skipped: true,
                ..MalOutcome::default()
            });
        }
        let session = self
            .ensure_fresh_session(now)
            .map_err(|e| MalError::Transport(e.to_string()))?;
        let library = self.library_dir();
        let series = self.mal_series();
        let queue_path = self.mal_queue_path();

        if !state.baselined {
            let store = ProgressStore::load(&self.progress_path()).unwrap_or_default();
            let plain: Vec<SeriesChapters> = series.iter().map(|(s, _)| s.clone()).collect();
            let updates = crate::mal::baseline_updates(&store, &plain, now);
            let _ = MalQueue::modify(&queue_path, |q| {
                for u in updates {
                    q.enqueue(u);
                }
            });
        }

        let pending = MalQueue::load(&queue_path).pending();
        let report = crate::mal::reconcile_authed(
            session.access_token.clone(),
            |token: &str| SiteTransport::new(site, token),
            || {
                AuthClient::new(self.config.clone())
                    .refresh(&session, now)
                    .and_then(|fresh| {
                        self.save_session(&fresh)?;
                        Ok(fresh.access_token)
                    })
                    .map_err(|_| MalError::Unauthorized)
            },
            &pending,
        );
        let _ = MalQueue::modify(&queue_path, |q| q.ack(&report.acked));

        let mut outcome = MalOutcome {
            pushed: report.applied,
            pending: MalQueue::load(&queue_path).len(),
            ..MalOutcome::default()
        };
        if let Some(entries) = &report.entries {
            // Keep the list for series that arrive offline, and the account's
            // matches for mapping; then map again so a match that just
            // arrived applies in this same run.
            let _ = crate::mal::save_list(&self.dir.join(crate::mal::LIST_FILE), entries);
            state.matches = report
                .matches
                .iter()
                .map(|m| (m.series.clone(), m.clone()))
                .collect();
            state.origins = report.origins.clone();
            // The run may have refreshed the session; use the newest token.
            let token = self
                .session()
                .map(|s| s.access_token)
                .unwrap_or_else(|| session.access_token.clone());
            self.publish_origins(&token, &mut state);
            state.save(&state_path).ok();
            let _ = series;
            let plain: Vec<SeriesChapters> =
                self.mal_series().into_iter().map(|(s, _)| s).collect();
            let still_pending = MalQueue::load(&queue_path).ids();
            let applied = ProgressStore::modify(&self.progress_path(), |store| {
                let r = crate::mal::apply_mal(store, &plain, entries, &still_pending, &mut |key| {
                    page_count(&library.join(key))
                });
                (r.changed(), r)
            })
            .map_err(|e| MalError::Transport(e.to_string()))?;
            outcome.raised = applied.raised;
            outcome.lowered = applied.lowered;
            outcome.pulled = entries.len();
        }
        match report.error {
            None => {
                state.record_success(now);
                state.save(&state_path).ok();
                Ok(outcome)
            }
            Some(e) => {
                state.record_failure(now, &e);
                state.save(&state_path).ok();
                Err(e)
            }
        }
    }

    fn load_state(&self) -> SyncState {
        std::fs::read(self.state_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_state(&self, state: &SyncState) -> Result<()> {
        self.write_json(&self.state_path(), state)
    }

    fn save_session(&self, session: &Session) -> Result<()> {
        self.write_json(&self.session_path(), session)
    }

    fn write_json<T: serde::Serialize>(&self, path: &Path, value: &T) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::Error::Transport(e.to_string()))?;
        }
        let bytes =
            serde_json::to_vec_pretty(value).map_err(|e| crate::Error::Transport(e.to_string()))?;
        std::fs::write(path, bytes).map_err(|e| crate::Error::Transport(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SupabaseConfig {
        SupabaseConfig {
            url: "https://proj.supabase.co".into(),
            anon_key: "anon".into(),
        }
    }

    fn session(email: &str) -> Session {
        Session {
            access_token: "at".into(),
            refresh_token: "rt".into(),
            expires_at: 9_999_999_999,
            email: email.into(),
        }
    }

    /// A library with series "Matched" (Jikan id 2), "Pinned" (wrong match
    /// 99 overridden to 7), "OptedOut" (override 0) and "Unmatched" (no id),
    /// each with three chapters; the profile is signed in.
    fn mal_library() -> (tempfile::TempDir, Account) {
        let lib = tempfile::tempdir().unwrap();
        let mut index = SeriesIndex::default();
        for (dir, id) in [
            ("Matched", Some(2)),
            ("Pinned", Some(99)),
            ("OptedOut", Some(3)),
            ("Unmatched", None),
        ] {
            for n in 1..=3 {
                std::fs::create_dir_all(lib.path().join(dir)).unwrap();
                std::fs::write(lib.path().join(dir).join(format!("Chapter {n}.cbz")), b"").unwrap();
            }
            index.record(
                dir,
                gideon_core::SeriesRef {
                    manga_title: dir.into(),
                    meta: id.map(|id| gideon_core::SeriesMeta {
                        score: Some(8.0),
                        mal_id: Some(id),
                        total_chapters: Some(3),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
        }
        index.set_mal_override("Pinned", Some(7));
        index.set_mal_override("OptedOut", Some(0));
        index.save(lib.path()).unwrap();
        let acct = Account::new(config(), lib.path().join(".gideon"));
        acct.save_session(&session("a@example.com")).unwrap();
        (lib, acct)
    }

    fn read_pages(
        acct: &Account,
        key: &str,
        current: usize,
        total: usize,
    ) -> Option<ReadingProgress> {
        let mut store = ProgressStore::load(&acct.progress_path()).unwrap_or_default();
        let before = store.get(key);
        store.update(key, current, total);
        store.merge_save(&acct.progress_path()).unwrap();
        acct.note_chapter(key, before, 100, false);
        before
    }

    /// Add a just-downloaded series `dir` with chapters numbered `nums`,
    /// matched to MAL id `mal_id`.
    fn download(lib: &Path, dir: &str, nums: &[&str], mal_id: Option<u32>) {
        std::fs::create_dir_all(lib.join(dir)).unwrap();
        for n in nums {
            std::fs::write(lib.join(dir).join(format!("Chapter {n}.cbz")), b"").unwrap();
        }
        let mut index = SeriesIndex::load(lib);
        index.record(
            dir,
            gideon_core::SeriesRef {
                manga_title: dir.into(),
                meta: mal_id.map(|id| gideon_core::SeriesMeta {
                    score: Some(8.0),
                    mal_id: Some(id),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        index.save(lib).unwrap();
    }

    fn cached_list(acct: &Account, entries: &[(u32, u32, &str)]) {
        let list: Vec<crate::mal::MalEntry> = entries
            .iter()
            .map(|(id, n, status)| crate::mal::MalEntry {
                mal_id: *id,
                title: String::new(),
                chapters_read: *n,
                status: (*status).into(),
                score: 0,
                num_chapters: 0,
                cover_url: None,
                alt_titles: Vec::new(),
            })
            .collect();
        crate::mal::save_list(&acct.dir.join(crate::mal::LIST_FILE), &list).unwrap();
    }

    fn list_entry(id: u32, title: &str, read: u32, status: &str) -> crate::mal::MalEntry {
        crate::mal::MalEntry {
            mal_id: id,
            title: title.into(),
            chapters_read: read,
            status: status.into(),
            score: 0,
            num_chapters: 40,
            cover_url: None,
            alt_titles: Vec::new(),
        }
    }

    fn files_in(lib: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for dir in std::fs::read_dir(lib).unwrap().flatten() {
            if dir.path().is_dir() && !dir.file_name().to_string_lossy().starts_with('.') {
                for f in std::fs::read_dir(dir.path()).unwrap().flatten() {
                    out.push(format!(
                        "{}/{}",
                        dir.file_name().to_string_lossy(),
                        f.file_name().to_string_lossy()
                    ));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn no_cached_list_means_no_mal_entries_in_the_library() {
        let (_lib, acct) = mal_library();
        assert_eq!(acct.mal_shelf(), None);
    }

    #[test]
    fn the_mal_list_joins_the_library_without_touching_local_files() {
        let (lib, acct) = mal_library();
        let before = files_in(lib.path());
        // 2 is "Matched" and 7 is "Pinned", both on this device; 500 and 501
        // are not; 3 is "OptedOut"'s metadata id, which the override
        // says isn't this series — so it is a MAL entry of its own.
        crate::mal::save_list(
            &acct.dir.join(crate::mal::LIST_FILE),
            &[
                list_entry(2, "Matched", 3, "reading"),
                list_entry(7, "Pinned", 1, "reading"),
                list_entry(500, "Far Away", 12, "reading"),
                list_entry(501, "Someday", 0, "plan_to_read"),
                list_entry(3, "Other Three", 5, "on_hold"),
            ],
        )
        .unwrap();
        let shelf = acct.mal_shelf().unwrap();
        let ids: Vec<u32> = shelf.iter().map(|e| e.mal_id).collect();
        assert_eq!(ids, vec![500, 3, 501], "only what isn't here, status order");
        assert_eq!(shelf[0].progress_label(), "Ch 12 of 40");

        // 500 leaves MAL; "Matched" (on this device) does too.
        crate::mal::save_list(
            &acct.dir.join(crate::mal::LIST_FILE),
            &[list_entry(501, "Someday", 0, "reading")],
        )
        .unwrap();
        let shelf = acct.mal_shelf().unwrap();
        assert_eq!(shelf.len(), 1);
        assert_eq!(shelf[0].status, "reading", "status follows MAL");
        assert_eq!(
            files_in(lib.path()),
            before,
            "no local file is ever removed"
        );
    }

    #[test]
    fn an_origin_from_another_device_or_an_old_download_is_offered() {
        let (lib, acct) = mal_library();
        crate::mal::save_list(
            &acct.dir.join(crate::mal::LIST_FILE),
            &[
                list_entry(600, "From The Mac", 4, "reading"),
                list_entry(601, "Deleted Here", 9, "reading"),
            ],
        )
        .unwrap();
        let mut state = acct.mal_state();
        state.origins = vec![crate::mal_shelf::SeriesOrigin {
            series: "From The Mac".into(),
            mal_id: Some(600),
            source_id: "src".into(),
            source_name: "Source".into(),
            manga_id: "m600".into(),
            manga_title: "From The Mac".into(),
            cover_url: None,
        }];
        state.save(&acct.mal_state_path()).unwrap();
        // A series this device downloaded once; its chapters are gone.
        let mut index = SeriesIndex::load(lib.path());
        index.record(
            "Deleted Here",
            gideon_core::SeriesRef {
                source_id: "src".into(),
                source_name: "Source".into(),
                manga_id: "m601".into(),
                manga_title: "Deleted Here".into(),
                meta: Some(gideon_core::SeriesMeta {
                    mal_id: Some(601),
                    score: Some(7.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        index.save(lib.path()).unwrap();
        let shelf = acct.mal_shelf().unwrap();
        let by = |id: u32| shelf.iter().find(|e| e.mal_id == id).unwrap();
        assert_eq!(by(600).origin.as_ref().unwrap().manga_id, "m600");
        assert_eq!(by(601).origin.as_ref().unwrap().manga_id, "m601");
        assert!(!by(600).needs_pick() && !by(601).needs_pick());
        // Only series with chapters here are published as this device's.
        assert!(acct
            .index_origins(true)
            .iter()
            .all(|o| o.series != "Deleted Here"));
    }

    fn ten_pages(_: &Path) -> Option<usize> {
        Some(10)
    }

    fn nums(range: std::ops::RangeInclusive<u32>) -> Vec<String> {
        range.map(|n| n.to_string()).collect()
    }

    #[test]
    fn downloading_a_series_mal_has_at_12_opens_chapter_13() {
        let (lib, acct) = mal_library();
        let n = nums(1..=15);
        let refs: Vec<&str> = n.iter().map(String::as_str).collect();
        download(lib.path(), "Big", &refs, Some(50));
        cached_list(&acct, &[(50, 12, "reading")]);
        let r = acct.apply_cached_mal("Big", &mut ten_pages);
        assert_eq!(r.raised, 12);
        let store = ProgressStore::load(&acct.progress_path()).unwrap();
        assert_eq!(store.last_opened("Big"), Some("Big/Chapter 13.cbz"));
        assert!(store.get("Big/Chapter 12.cbz").unwrap().is_finished());
        assert_eq!(store.get("Big/Chapter 13.cbz").unwrap().current_page, 0);
        assert_eq!(
            acct.mal_pending(),
            0,
            "arriving on a device never writes to MAL"
        );
    }

    #[test]
    fn a_series_completed_on_mal_arrives_read_at_its_last_chapter() {
        let (lib, acct) = mal_library();
        download(lib.path(), "Done", &["1", "2", "3"], Some(51));
        cached_list(&acct, &[(51, 3, "completed")]);
        acct.apply_cached_mal("Done", &mut ten_pages);
        let store = ProgressStore::load(&acct.progress_path()).unwrap();
        assert!(store.get("Done/Chapter 3.cbz").unwrap().is_finished());
        assert_eq!(store.last_opened("Done"), Some("Done/Chapter 3.cbz"));
        assert_eq!(acct.mal_continue_hint("Done"), None);
    }

    #[test]
    fn a_series_without_a_mal_match_is_left_alone() {
        let (lib, acct) = mal_library();
        download(lib.path(), "Nobody", &["1", "2"], None);
        cached_list(&acct, &[(50, 12, "reading")]);
        let r = acct.apply_cached_mal("Nobody", &mut ten_pages);
        assert!(!r.changed());
        assert!(ProgressStore::load(&acct.progress_path())
            .unwrap()
            .get("Nobody/Chapter 1.cbz")
            .is_none());
    }

    #[test]
    fn offline_uses_the_cached_list_then_a_fresh_one_corrects_it() {
        let (lib, acct) = mal_library();
        let n = nums(1..=20);
        let refs: Vec<&str> = n.iter().map(String::as_str).collect();
        download(lib.path(), "Big", &refs, Some(50));
        cached_list(&acct, &[(50, 12, "reading")]); // what the last sync saw
        acct.apply_cached_mal("Big", &mut ten_pages);
        // Back online: the pull says another device got to 15.
        cached_list(&acct, &[(50, 15, "reading")]);
        acct.apply_cached_mal("Big", &mut ten_pages);
        let store = ProgressStore::load(&acct.progress_path()).unwrap();
        assert_eq!(store.last_opened("Big"), Some("Big/Chapter 16.cbz"));
    }

    #[test]
    fn decimal_chapters_from_the_source_map_by_their_numbers() {
        let (lib, acct) = mal_library();
        download(lib.path(), "Dec", &["9", "10", "10.5", "11"], Some(52));
        cached_list(&acct, &[(52, 10, "reading")]);
        acct.apply_cached_mal("Dec", &mut ten_pages);
        let store = ProgressStore::load(&acct.progress_path()).unwrap();
        assert!(store.get("Dec/Chapter 10.cbz").unwrap().is_finished());
        assert_eq!(store.last_opened("Dec"), Some("Dec/Chapter 10.5.cbz"));
    }

    #[test]
    fn a_partial_download_past_mal_says_where_to_continue() {
        let (lib, acct) = mal_library();
        // Only chapters 1-5 downloaded; MAL is at 12.
        download(lib.path(), "Part", &["1", "2", "3", "4", "5"], Some(53));
        cached_list(&acct, &[(53, 12, "reading")]);
        acct.apply_cached_mal("Part", &mut ten_pages);
        assert_eq!(acct.mal_continue_hint("Part"), Some((13.0, false)));
        // Once 13 is on the device there's nothing to hint.
        download(lib.path(), "Part", &["13"], Some(53));
        assert_eq!(acct.mal_continue_hint("Part"), None);
    }

    #[test]
    fn the_users_web_pick_beats_the_devices_match() {
        let (_lib, acct) = mal_library();
        let mut state = acct.mal_state();
        state.matches.insert(
            "Matched".into(),
            crate::mal::ServerMatch {
                series: "Matched".into(),
                mal_id: Some(77),
                user: true,
                flagged: false,
            },
        );
        state.matches.insert(
            "Unmatched".into(),
            crate::mal::ServerMatch {
                series: "Unmatched".into(),
                mal_id: Some(88),
                user: false,
                flagged: false,
            },
        );
        state.save(&acct.mal_state_path()).unwrap();
        let ids: BTreeMap<String, u32> = acct
            .mal_series()
            .into_iter()
            .map(|(s, _)| (s.series_dir, s.mal_id))
            .collect();
        assert_eq!(
            ids.get("Matched"),
            Some(&77),
            "a web pick wins over the device match"
        );
        assert_eq!(ids.get("Unmatched"), Some(&88), "an auto match fills a gap");
        assert_eq!(
            ids.get("Pinned"),
            Some(&7),
            "the device's own override still wins"
        );
        assert_eq!(ids.get("OptedOut"), None);
    }

    #[test]
    fn mapping_falls_back_override_then_match_and_skips_the_rest() {
        let (_lib, acct) = mal_library();
        let mut ids: Vec<(String, u32)> = acct
            .mal_series()
            .into_iter()
            .map(|(s, _)| (s.series_dir, s.mal_id))
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            vec![("Matched".into(), 2), ("Pinned".into(), 7)],
            "override beats the match; opted-out and unmatched series stay off MAL"
        );
        for dir in ["Unmatched", "OptedOut"] {
            read_pages(&acct, &format!("{dir}/Chapter 1.cbz"), 9, 10);
        }
        assert_eq!(
            acct.mal_pending(),
            0,
            "nothing queued for series without an id"
        );
        read_pages(&acct, "Pinned/Chapter 1.cbz", 9, 10);
        let q = MalQueue::load(&acct.mal_queue_path()).pending();
        assert_eq!(q.len(), 1);
        assert_eq!(
            q[0].mal_id, 7,
            "queued under the pinned id, not the wrong match"
        );
    }

    #[test]
    fn only_a_chapter_crossing_half_is_queued() {
        let (_lib, acct) = mal_library();
        read_pages(&acct, "Matched/Chapter 1.cbz", 0, 20); // the wrong chapter, backed out
        assert_eq!(acct.mal_pending(), 0);
        read_pages(&acct, "Matched/Chapter 1.cbz", 9, 20); // 10 of 20
        let q = MalQueue::load(&acct.mal_queue_path()).pending();
        assert_eq!((q[0].mal_id, q[0].chapters_read), (2, 1));
        // Finishing the last chapter of a 3-chapter series completes it.
        read_pages(&acct, "Matched/Chapter 2.cbz", 9, 10);
        read_pages(&acct, "Matched/Chapter 3.cbz", 5, 10);
        let q = MalQueue::load(&acct.mal_queue_path()).pending();
        assert_eq!(q.len(), 1, "coalesced per series");
        assert_eq!(q[0].chapters_read, 3);
        assert_eq!(q[0].status.as_deref(), Some("completed"));
    }

    #[test]
    fn mark_unread_queues_an_explicit_decrease_only_for_a_counted_chapter() {
        let (_lib, acct) = mal_library();
        let path = acct.progress_path();
        let mut store = ProgressStore::default();
        store.update("Matched/Chapter 1.cbz", 9, 10);
        store.update("Matched/Chapter 2.cbz", 9, 10);
        store.update("Matched/Chapter 3.cbz", 0, 10);
        store.save(&path).unwrap();
        // Unread a chapter that never counted: nothing to tell MAL.
        let before = store.get("Matched/Chapter 3.cbz");
        ProgressStore::forget(&path, "Matched/Chapter 3.cbz").unwrap();
        acct.note_chapter("Matched/Chapter 3.cbz", before, 5, true);
        assert_eq!(acct.mal_pending(), 0);
        let before = store.get("Matched/Chapter 2.cbz");
        ProgressStore::forget(&path, "Matched/Chapter 2.cbz").unwrap();
        acct.note_chapter("Matched/Chapter 2.cbz", before, 6, true);
        let q = MalQueue::load(&acct.mal_queue_path()).pending();
        assert_eq!((q[0].chapters_read, q[0].allow_decrease), (1, true));
    }

    #[test]
    fn signed_out_profiles_queue_nothing() {
        let (_lib, acct) = mal_library();
        acct.sign_out().unwrap();
        read_pages(&acct, "Matched/Chapter 1.cbz", 9, 10);
        assert_eq!(acct.mal_pending(), 0);
    }

    #[test]
    fn session_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        assert!(!acct.is_signed_in());
        acct.save_session(&session("reader@example.com")).unwrap();
        assert!(acct.is_signed_in());
        assert_eq!(acct.email().as_deref(), Some("reader@example.com"));
    }

    #[test]
    fn sign_out_forgets_session_and_state_but_keeps_progress() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        acct.save_session(&session("a@example.com")).unwrap();
        acct.save_state(&SyncState {
            cursor: Some("t1".into()),
            ..Default::default()
        })
        .unwrap();
        // A local progress file that must survive sign-out.
        let mut store = ProgressStore::default();
        store.update("Series/vol1.cbz", 3, 10);
        store.save(&acct.progress_path()).unwrap();

        acct.sign_out().unwrap();

        assert!(!acct.is_signed_in(), "session forgotten");
        assert!(!acct.state_path().exists(), "sync cursor forgotten");
        let reloaded = ProgressStore::load(&acct.progress_path()).unwrap();
        assert!(
            reloaded.get("Series/vol1.cbz").is_some(),
            "local reading progress is kept across sign-out"
        );
    }

    /// Mirror the local wipe-decision half of `verify` (the only network step is
    /// the code exchange; the reset is pure filesystem), keyed off the durable
    /// owner exactly as `verify` is.
    fn simulate_verify(acct: &Account, new_email: &str) {
        let switching = acct.owner().is_some_and(|prev| prev != new_email);
        if switching {
            let _ = std::fs::remove_file(acct.progress_path());
            let _ = std::fs::remove_file(acct.state_path());
        }
        acct.write_owner(new_email).unwrap();
        acct.save_session(&session(new_email)).unwrap();
    }

    #[test]
    fn sign_out_then_different_account_wipes_the_prior_users_data() {
        // The real UI path: sign in A, sign OUT (which keeps progress), then sign
        // in B. B must not inherit A's reading list — this is the leak the
        // session-based check missed, so it's keyed off the durable owner.
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());

        simulate_verify(&acct, "a@example.com");
        let mut store = ProgressStore::default();
        store.update("A Secret Manga/vol1.cbz", 40, 40);
        store.save(&acct.progress_path()).unwrap();
        acct.save_state(&SyncState {
            cursor: Some("t-a".into()),
            ..Default::default()
        })
        .unwrap();

        acct.sign_out().unwrap(); // session gone, progress + owner kept
        assert_eq!(acct.owner().as_deref(), Some("a@example.com"));

        simulate_verify(&acct, "b@example.com"); // roommate signs in

        assert!(
            !acct.progress_path().exists(),
            "A's reading list is wiped, so it can't be pushed into B's account"
        );
        assert!(!acct.state_path().exists(), "A's cursor is gone");
        assert_eq!(acct.owner().as_deref(), Some("b@example.com"));
    }

    #[test]
    fn published_pages_round_trip_and_reset_on_account_switch() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());

        assert!(acct.published_pages().is_empty());
        acct.mark_pages_published(&["A/ch1.cbz".into(), "A/ch2.cbz".into()])
            .unwrap();
        let published = acct.published_pages();
        assert!(published.contains("A/ch1.cbz") && published.contains("A/ch2.cbz"));

        // An account switch wipes sync_state.json (see `sign_in`), which is where
        // the published set lives — so the new account re-publishes from scratch.
        simulate_verify(&acct, "a@example.com");
        std::fs::remove_file(acct.state_path()).ok(); // switch clears the state
        assert!(
            acct.published_pages().is_empty(),
            "a fresh account starts with nothing published"
        );
    }

    #[test]
    fn marking_no_pages_published_is_a_noop() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        acct.mark_pages_published(&[]).unwrap();
        assert!(
            !acct.state_path().exists(),
            "empty mark writes no state file"
        );
    }

    #[test]
    fn first_sign_in_keeps_local_reading_to_push_up() {
        // No previous owner: the device's own offline reading must be kept
        // (and later pushed up), not wiped.
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        let mut store = ProgressStore::default();
        store.update("My Manga/vol1.cbz", 12, 30);
        store.save(&acct.progress_path()).unwrap();

        simulate_verify(&acct, "me@example.com");

        let reloaded = ProgressStore::load(&acct.progress_path()).unwrap();
        assert!(
            reloaded.get("My Manga/vol1.cbz").is_some(),
            "first sign-in keeps the device's own reading to sync up"
        );
    }

    #[test]
    fn signing_back_into_the_same_account_keeps_cursor_and_reading() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        simulate_verify(&acct, "a@example.com");
        acct.save_state(&SyncState {
            cursor: Some("keep-me".into()),
            ..Default::default()
        })
        .unwrap();
        let mut store = ProgressStore::default();
        store.update("Mine/vol1.cbz", 4, 10);
        store.save(&acct.progress_path()).unwrap();

        acct.sign_out().unwrap();
        // No sync_state after sign-out, but progress + owner persist; re-signing
        // into the SAME account must not wipe the reading.
        simulate_verify(&acct, "a@example.com");

        let reloaded = ProgressStore::load(&acct.progress_path()).unwrap();
        assert!(
            reloaded.get("Mine/vol1.cbz").is_some(),
            "re-signing into the same account keeps the reading"
        );
    }
    #[test]
    fn has_unpushed_tracks_what_the_server_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());

        // Signed out: never anything to push (and nothing to push it with).
        let mut store = ProgressStore::default();
        store.update("Series/vol1.cbz", 3, 10);
        store.save(&acct.progress_path()).unwrap();
        assert!(!acct.has_unpushed());

        // Signed in, page 3 local and nothing known on the server: unpushed.
        acct.save_session(&session("reader@example.com")).unwrap();
        assert!(acct.has_unpushed());

        // Once the server is known to have that page, there's nothing to send —
        // so a sleep is never delayed for a sync that would push nothing.
        acct.save_state(&SyncState {
            server_pages: [("Series/vol1.cbz".to_string(), 3usize)]
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .unwrap();
        assert!(!acct.has_unpushed());

        // Read one more page and it's pending again.
        let mut store = ProgressStore::load(&acct.progress_path()).unwrap();
        store.update("Series/vol1.cbz", 4, 10);
        store.save(&acct.progress_path()).unwrap();
        assert!(acct.has_unpushed());
    }
}

/// What one [`Account::sync_mal`] did, for the log and the UI.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MalOutcome {
    /// The run was skipped: still backing off from a failure.
    pub skipped: bool,
    /// Updates written to MAL.
    pub pushed: usize,
    /// Entries in the pulled MAL list.
    pub pulled: usize,
    /// Local chapters marked read / unread to match MAL.
    pub raised: usize,
    pub lowered: usize,
    /// Series still waiting to reach MAL.
    pub pending: usize,
}

/// A series directory's chapter files (direct children ending `.cbz`) in
/// natural order, numbered. `None` when the directory has none.
fn series_chapters(library: &Path, series_dir: &str, mal_id: u32) -> Option<SeriesChapters> {
    let mut names: Vec<String> = std::fs::read_dir(library.join(series_dir))
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && n.to_ascii_lowercase().ends_with(".cbz"))
        .collect();
    if names.is_empty() {
        return None;
    }
    names.sort_by(|a, b| gideon_core::natsort::natural_cmp(a, b));
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let numbers = gideon_core::chapter::chapter_numbers(&refs);
    Some(SeriesChapters {
        series_dir: series_dir.to_string(),
        mal_id,
        chapters: names
            .iter()
            .zip(numbers)
            .map(|(n, num)| (format!("{series_dir}/{n}"), num))
            .collect(),
    })
}
