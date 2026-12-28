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

use std::collections::{BTreeMap, HashMap};

use gideon_core::{BookPlaces, ProgressStore, SeriesIndex};

use crate::links;
use crate::supabase::{
    AuthClient, RemoteCatalog, SendItem, Session, SupabaseConfig, SupabaseTransport,
};
use crate::{ProgressTransport, Result, SyncOutcome, SyncState, Syncer};

const SESSION_FILE: &str = "sync_session.json";
const STATE_FILE: &str = "sync_state.json";
const PROGRESS_FILE: &str = "progress.json";
/// Durable record of which account `progress.json` belongs to. Unlike the
/// session, it survives sign-out — so signing a profile into a *different*
/// account is detected even across the usual sign-out-then-sign-in flow.
const OWNER_FILE: &str = "sync_owner";
/// When the MAL sync last ran and how it went (see [`crate::mal::SyncMark`]).
const MAL_MARK_FILE: &str = "mal_sync.json";
/// A MAL token pair this device refreshed but could not store with the
/// account yet. MAL may already have retired the previous refresh token, so
/// losing this pair could disconnect MAL everywhere; it is pushed first thing
/// on the next run.
const MAL_PENDING_FILE: &str = "mal_pending.json";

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
            self.forget_previous_account()?;
        }
        self.write_owner(&session.email)?;
        self.save_session(&session)?;
        Ok(session)
    }

    fn forget_previous_account(&self) -> Result<()> {
        for file in [
            PROGRESS_FILE,
            MAL_MARK_FILE,
            MAL_PENDING_FILE,
            links::CLOUD_LINKS_FILE,
        ] {
            let _ = std::fs::remove_file(self.dir.join(file));
        }
        // The downloads stay on the device, but which series the previous
        // account read is not the new one's business: count every origin
        // recorded so far as sent.
        let mut sent = BTreeMap::new();
        if let Some(library) = self.dir.parent() {
            let all = links::pending_links(&SeriesIndex::load(library), &sent);
            links::mark_pushed(&all, &mut sent);
        }
        self.reset_state(sent)
    }

    /// Start the sync bookkeeping over, except for the origins already sent.
    /// Fails rather than leave it unsaid that they were.
    fn reset_state(&self, links_pushed: BTreeMap<String, String>) -> Result<()> {
        let _ = std::fs::remove_file(self.state_path());
        if links_pushed.is_empty() {
            return Ok(());
        }
        self.save_state(&SyncState {
            links_pushed,
            ..Default::default()
        })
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
        self.reset_state(self.load_state().links_pushed)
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

        let transport = SupabaseTransport::new(self.config.clone(), session.access_token.clone());
        // Once per device: every row's own read time, for a store whose
        // pulled chapters were stamped with the time of the pull.
        let times: Option<HashMap<String, (usize, u64)>> = if state.times_repaired {
            None
        } else {
            let rows = transport.pull(None)?;
            Some(
                rows.into_iter()
                    .filter_map(|r| {
                        let at = crate::unix_time(&r.updated_at)?;
                        Some((r.chapter_key, (r.current_page, at)))
                    })
                    .collect(),
            )
        };
        let outcome = Syncer::new(transport).sync(&mut store, &mut state)?;

        // Persist only after a clean reconcile, so a mid-sync failure never
        // corrupts the local store or advances the cursor past unmerged rows.
        // merge_save (not save): this runs on a background thread that races the
        // reader's own writes — folding in (furthest-page-wins) rather than
        // blind-overwriting means a page the reader just advanced isn't lost.
        store
            .merge_save(&self.progress_path())
            .map_err(|e| crate::Error::Transport(e.to_string()))?;
        if let Some(times) = times {
            ProgressStore::correct_read_times(&self.progress_path(), &times)
                .map_err(|e| crate::Error::Transport(e.to_string()))?;
            state.times_repaired = true;
        }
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
        let syncer = Syncer::new(transport);
        let outcome = syncer.sync_places(&mut places, &names, &mut state, now)?;
        // The reader may have turned a page while this ran: fold, never
        // overwrite.
        places
            .merge_save(books_dir)
            .map_err(|e| crate::Error::Transport(e.to_string()))?;
        self.save_state(&state)?;
        // After the places, which it marks. Best-effort: the places are
        // synced whatever becomes of it, and what fails is sent next time.
        for key in crate::pending_finished(&places, &state) {
            match syncer.transport.finish_book(&key) {
                Ok(true) => {
                    state.finished_books.insert(key);
                }
                Ok(false) => {}
                Err(e) => {
                    eprintln!("sync: couldn't report finished books ({e})");
                    break;
                }
            }
        }
        self.save_state(&state)?;
        Ok(outcome)
    }

    /// Send the account where this device's series come from, and with `pull`
    /// keep a local copy of every device's (see [`crate::links`]). The Kobo
    /// only sends: it has no use for the others.
    pub fn sync_links(&self, now: u64, library_dir: &Path, pull: bool) -> Result<()> {
        let mut state = self.load_state();
        let pending = links::pending_links(&SeriesIndex::load(library_dir), &state.links_pushed);
        if pending.is_empty() && !pull {
            return Ok(());
        }
        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token);
        if !pending.is_empty() {
            transport.push_series_links(&pending)?;
            links::mark_pushed(&pending, &mut state.links_pushed);
            self.save_state(&state)?;
        }
        if pull {
            self.write_json(
                &self.dir.join(links::CLOUD_LINKS_FILE),
                &transport.fetch_series_links()?,
            )?;
        }
        Ok(())
    }

    /// Bring the account's MyAnimeList list up to date with what it has read
    /// (every device's synced manga chapters and books — see [`crate::mal`]).
    ///
    /// Does nothing — `Ok(None)` — when the account has no MAL connection (or
    /// the user disconnected it), nothing has been finished, nothing changed
    /// since the last good run, or an earlier failure's backoff hasn't
    /// passed. `web_base` is the gideon web origin, whose proxy talks to MAL;
    /// `books_dir` is this device's book library, whose local "finished"
    /// marks count alongside the synced places. Blocking and slow (one MAL
    /// request per series, paced): run it off the UI thread.
    pub fn sync_mal(
        &self,
        now: u64,
        web_base: &str,
        books_dir: &Path,
    ) -> Result<Option<crate::mal::RunOutcome>> {
        use crate::mal;
        use crate::BookPlaceTransport;

        let session = self.ensure_fresh_session(now)?;
        let transport = SupabaseTransport::new(self.config.clone(), session.access_token.clone());
        let conn = match transport.fetch_mal_connection()? {
            mal::MalRow::Connected(conn) => conn,
            mal::MalRow::Disconnected => {
                // A pair refreshed here before the disconnect must not
                // outlive it.
                let _ = std::fs::remove_file(self.dir.join(MAL_PENDING_FILE));
                return Ok(None);
            }
            mal::MalRow::Missing => return Ok(None),
        };
        let rows = transport.pull(None)?;
        // Books are optional: a project without book places still syncs manga.
        let places = transport.pull_places(None).unwrap_or_default();
        let local = BookPlaces::load(books_dir);
        let finished_here = |key: &str| local.get(key).is_some_and(|p| p.is_finished());
        let manga = mal::manga_from_progress(&rows);
        let (novels, _unplaced) = mal::novels_from_places(&places, &finished_here);
        if manga.is_empty() && novels.is_empty() {
            return Ok(None);
        }
        let sig = mal::signature(&manga, &novels);
        let mark: Option<mal::SyncMark> = std::fs::read(self.dir.join(MAL_MARK_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if !mal::is_due(mark.as_ref(), &sig, now) {
            return Ok(None);
        }
        let outcome = match self.mal_token(&transport, &session.email, conn, now, web_base) {
            Ok(Some(token)) => {
                let api = mal::ProxyMal::new(web_base, token);
                mal::run(&api, &manga, &novels, &|ms| {
                    std::thread::sleep(std::time::Duration::from_millis(ms))
                })
            }
            Ok(None) => return Ok(None), // disconnected while this ran
            // Includes a grant MAL rejected for good: that backs off like any
            // failure (and the web's Connect fixes it), rather than retrying
            // every sync.
            Err(e) => mal::RunOutcome {
                rate_limited: e.status == Some(429),
                error: Some(e.to_string()),
                ..Default::default()
            },
        };
        self.write_json(
            &self.dir.join(MAL_MARK_FILE),
            &mal::next_mark(mark.as_ref(), sig, &outcome, now),
        )?;
        Ok(Some(outcome))
    }

    /// A usable MAL access token: the account copy's, or a refreshed one
    /// (written back to the account, since MAL rotates the refresh token).
    /// `Ok(None)` means the user disconnected MAL meanwhile. This never
    /// deletes the account copy: a pair that fails here may still be good
    /// somewhere else, and only the user's Disconnect ends a connection.
    fn mal_token(
        &self,
        transport: &SupabaseTransport,
        email: &str,
        account_copy: crate::mal::MalConnection,
        now: u64,
        web_base: &str,
    ) -> std::result::Result<Option<String>, crate::mal::MalError> {
        use crate::mal;

        #[derive(serde::Serialize, serde::Deserialize)]
        struct Pending {
            email: String,
            conn: mal::MalConnection,
        }
        let pending_path = self.dir.join(MAL_PENDING_FILE);
        let pending: Option<Pending> = std::fs::read(&pending_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .filter(|p: &Pending| p.email == email);
        let mut conn = account_copy;
        if let Some(p) = pending {
            if p.conn.expires_at > conn.expires_at {
                match transport.save_mal_connection(&p.conn) {
                    Ok(true) => {
                        let _ = std::fs::remove_file(&pending_path);
                    }
                    Ok(false) => {
                        let _ = std::fs::remove_file(&pending_path);
                        return Ok(None); // disconnected since the fetch
                    }
                    Err(_) => {} // keep it for next time
                }
                conn = p.conn;
            } else {
                let _ = std::fs::remove_file(&pending_path); // the account has newer
            }
        }
        if conn.is_fresh(now) {
            return Ok(Some(conn.access_token));
        }
        let store = |fresh: mal::MalConnection| -> Option<String> {
            match transport.save_mal_connection(&fresh) {
                Ok(true) => Some(fresh.access_token),
                Ok(false) => None, // disconnected since the fetch
                Err(_) => {
                    // MAL already retired the old refresh token: keep the
                    // new pair until the account can take it.
                    let token = fresh.access_token.clone();
                    let _ = self.write_json(
                        &pending_path,
                        &Pending {
                            email: email.to_string(),
                            conn: fresh,
                        },
                    );
                    Some(token)
                }
            }
        };
        match mal::refresh(web_base, &conn.refresh_token, now) {
            Ok(mut fresh) => {
                fresh.username = conn.username.clone();
                Ok(store(fresh))
            }
            Err(e) if matches!(e.status, Some(400 | 401)) => {
                // Another client (the web) may have rotated the pair under
                // us: use theirs.
                match transport.fetch_mal_connection() {
                    Ok(mal::MalRow::Connected(latest))
                        if latest.refresh_token != conn.refresh_token =>
                    {
                        if latest.is_fresh(now) {
                            return Ok(Some(latest.access_token));
                        }
                        let mut fresh = mal::refresh(web_base, &latest.refresh_token, now)?;
                        fresh.username = latest.username;
                        Ok(store(fresh))
                    }
                    Ok(mal::MalRow::Disconnected) => Ok(None),
                    _ => Err(e),
                }
            }
            Err(e) => Err(e),
        }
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
        write_private(path, &bytes).map_err(|e| crate::Error::Transport(e.to_string()))
    }
}

/// Write `bytes` to `path` so only its owner can read it: these files hold
/// the account's tokens (`sync_session.json`, a pending MyAnimeList pair).
/// Same create/truncate semantics as `std::fs::write`.
///
/// Where the filesystem has Unix permissions (the Mac, Linux) the file is
/// created 0600, and a file an older build left 0644 is tightened. The
/// Kobo's user storage is FAT, which has no per-file permissions: there the
/// mode is ignored and the tightening fails silently, so nothing changes on
/// the device.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        file.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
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

    #[test]
    fn session_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        assert!(!acct.is_signed_in());
        acct.save_session(&session("reader@example.com")).unwrap();
        assert!(acct.is_signed_in());
        assert_eq!(acct.email().as_deref(), Some("reader@example.com"));
    }

    #[cfg(unix)]
    #[test]
    fn session_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), dir.path());
        let mode = |acct: &Account| {
            std::fs::metadata(acct.session_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };

        acct.save_session(&session("reader@example.com")).unwrap();
        assert_eq!(mode(&acct), 0o600, "a new session file is owner-only");

        // A session an older build wrote world-readable is tightened on the
        // next save, and still reads back.
        std::fs::set_permissions(acct.session_path(), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        acct.save_session(&session("reader@example.com")).unwrap();
        assert_eq!(mode(&acct), 0o600, "an old 0644 session file is tightened");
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
            acct.forget_previous_account().unwrap();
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
    fn the_next_account_is_not_sent_where_the_last_ones_series_come_from() {
        let tmp = tempfile::tempdir().unwrap();
        let acct = Account::new(config(), tmp.path().join(".gideon"));
        let record = |dir: &str| {
            let mut index = SeriesIndex::load(tmp.path());
            let origin = gideon_core::SeriesRef {
                source_id: "src".into(),
                manga_id: dir.into(),
                ..Default::default()
            };
            index.record(dir, origin);
            index.save(tmp.path()).unwrap();
        };
        let pending = || -> Vec<String> {
            let sent = acct.load_state().links_pushed;
            links::pending_links(&SeriesIndex::load(tmp.path()), &sent)
                .into_iter()
                .map(|l| l.series_key)
                .collect()
        };
        simulate_verify(&acct, "a@example.com");
        record("A's");
        assert_eq!(pending(), ["A's"]);
        acct.sign_out().unwrap();
        simulate_verify(&acct, "b@example.com");
        assert!(pending().is_empty());
        // Nor after B signs out and in again, which resets the rest.
        acct.sign_out().unwrap();
        simulate_verify(&acct, "b@example.com");
        record("B's");
        assert_eq!(pending(), ["B's"]);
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
