//! Reading-progress sync wiring for the device app.
//!
//! Bridges the app to [`gideon_sync`]: it holds the (build-default) Supabase
//! connection, builds a per-profile [`Account`], and kicks reconciles onto a
//! detached background thread so the network never touches the UI or reader
//! thread. Every sync is best-effort — offline-first means a failure is logged
//! and dropped, and the local `progress.json` stays authoritative.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gideon_sync::account::Account;
use gideon_sync::supabase::{RemoteCatalog, SendItem, SupabaseConfig};

use crate::ui::SourceGateway;

/// Chapters whose page URLs are resolved per publish sweep. Resolving hits the
/// source over the network, so a big first-time library lights up over several
/// sweeps (each library-open / sign-in / chapter-close triggers one) rather
/// than in one long burst.
const PUBLISH_SWEEP_LIMIT: usize = 25;

/// True while a background reconcile is in flight, so overlapping triggers
/// (library-open then a quick chapter-close) don't run two syncs at once —
/// which would race each other's writes and double-spend the rotating refresh
/// token. The next trigger after this clears will catch up.
static SYNC_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Clears [`SYNC_IN_FLIGHT`] on drop, so the flag is released even if the sync
/// thread panics (unwinding runs `Drop`) — otherwise one panic would wedge
/// background sync off for the rest of the process.
struct InFlightGuard;
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        SYNC_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// How many times a reconcile is attempted before it's abandoned, and the base
/// wait between attempts (the wait grows with each retry).
const SYNC_ATTEMPTS: usize = 3;
const SYNC_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long [`sync_before_sleep`] holds the device awake waiting for a
/// reconcile to land. Short on purpose: the push is one small request, and a
/// device asked to sleep must sleep — anything unsent is retried after wake.
const PRE_SLEEP_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

/// How long [`spawn_sync_when_online`] keeps waiting for the radio to come back
/// before giving up, and how often it re-checks. Bounded so a device that wakes
/// out of Wi-Fi range doesn't keep a thread (or the radio's attention) forever.
const ONLINE_WAIT: std::time::Duration = std::time::Duration::from_secs(120);
const ONLINE_POLL: std::time::Duration = std::time::Duration::from_secs(3);

/// True while a wait-for-network sync is already pending, so repeated wakes
/// don't stack up waiters all racing the same reconcile.
static WAITING_FOR_ONLINE: AtomicBool = AtomicBool::new(false);

/// Clears [`WAITING_FOR_ONLINE`] on any exit, panic included.
struct WaitingGuard;
impl Drop for WaitingGuard {
    fn drop(&mut self) {
        WAITING_FOR_ONLINE.store(false, Ordering::Release);
    }
}

/// The outcome of the most recent sync attempt this session, for the account
/// screen. Process-local by design: after a restart there's simply no status
/// until something syncs, which is honest — better than showing a stale
/// "synced" from a previous run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    Ok { at: u64 },
    Failed(String),
}

static STATUS: std::sync::Mutex<Option<SyncStatus>> = std::sync::Mutex::new(None);

fn set_status(status: SyncStatus) {
    if let Ok(mut slot) = STATUS.lock() {
        *slot = Some(status);
    }
}

/// The last sync attempt's outcome, if there's been one this session.
pub fn status() -> Option<SyncStatus> {
    STATUS.lock().ok().and_then(|s| s.clone())
}

/// Reset the session status (tests only — the status is process-global, so a
/// test that asserts "nothing yet" has to clear what another one set).
#[cfg(test)]
fn set_status_for_test(status: Option<SyncStatus>) {
    if let Ok(mut slot) = STATUS.lock() {
        *slot = status;
    }
}

/// A one-line summary of [`status`] for the account screen — `None` when
/// nothing has been attempted yet this run.
pub fn status_line() -> Option<String> {
    match status()? {
        SyncStatus::Ok { at } => Some(format!("Last synced {}", ago(now().saturating_sub(at)))),
        // The message itself is a transport/auth string; keep the row short and
        // say what it means for the user instead.
        SyncStatus::Failed(_) => Some("Last sync failed — will retry".to_string()),
    }
}

/// "just now" / "4 min ago" / "2 h ago" — coarse on purpose.
fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

/// Whether the device is holding reading progress the server hasn't got yet.
/// Cheap (two small JSON reads) and used to decide whether a sync is worth
/// delaying sleep for at all.
pub fn has_unpushed(library_dir: &Path) -> bool {
    let Some(account) = account(library_dir) else {
        return false;
    };
    account.has_unpushed() || account.has_unpushed_places(&crate::ui::books_dir_for(library_dir))
}

/// Flush reading progress before the device suspends.
///
/// This is the moment that matters most: you finish a chapter, put the device
/// down, and it naps — with nothing else to trigger a sync until you next open
/// the library. Deliberately conservative:
///
/// * does nothing when signed out, when there's nothing unpushed, or when the
///   device is offline — a nap must never be delayed to talk to a dead radio,
///   and Wi-Fi is never brought UP for this;
/// * waits at most [`PRE_SLEEP_BUDGET`] for the reconcile, then suspends
///   regardless. The half-finished request dies with the suspend and is retried
///   after wake — the local store is authoritative, so nothing is lost.
pub fn sync_before_sleep(library_dir: &Path, gateway: Option<Box<dyn SourceGateway + Send>>) {
    if !gideon_device::network::is_online() || !has_unpushed(library_dir) {
        return;
    }
    spawn_sync(library_dir, gateway);
    let deadline = std::time::Instant::now() + PRE_SLEEP_BUDGET;
    while SYNC_IN_FLIGHT.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Sync as soon as the network is actually back, for up to [`ONLINE_WAIT`].
///
/// The wake path kicks a Wi-Fi reconnect that completes asynchronously, so a
/// sync fired at that moment reliably fails against a radio that hasn't
/// associated yet. This waits for `is_online` instead of guessing — polling a
/// local sysfs read, never the network — and only then reconciles. It never
/// brings the radio up itself, gives up rather than waiting forever, and is
/// single-flight, so repeated wakes don't stack waiters.
pub fn spawn_sync_when_online(library_dir: &Path, gateway: Option<Box<dyn SourceGateway + Send>>) {
    let Some(account) = account(library_dir) else {
        return;
    };
    if !account.is_signed_in() {
        return;
    }
    if WAITING_FOR_ONLINE.swap(true, Ordering::AcqRel) {
        return; // a waiter is already pending
    }
    let library_dir = library_dir.to_path_buf();
    std::thread::spawn(move || {
        let _guard = WaitingGuard;
        gideon_device::power::lower_current_thread_to_idle();
        let deadline = std::time::Instant::now() + ONLINE_WAIT;
        while !gideon_device::network::is_online() {
            if std::time::Instant::now() >= deadline {
                return; // still no network — the next trigger will try again
            }
            std::thread::sleep(ONLINE_POLL);
        }
        spawn_sync(&library_dir, gateway);
    });
}

/// Default Supabase project the app syncs against. The anon key is public by
/// design — row-level security (keyed to `auth.uid()`), not this key, is what
/// protects a user's rows — so shipping it in the binary is expected. Both can
/// be overridden at runtime with `GIDEON_SUPABASE_URL` / `GIDEON_SUPABASE_ANON_KEY`
/// (e.g. to point a dev build at a throwaway project).
const DEFAULT_SUPABASE_URL: &str = "https://sqlkceqkdtmejhdoycsr.supabase.co";
const DEFAULT_SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6InNxbGtjZXFrZHRtZWpoZG95Y3NyIiwicm9sZSI6ImFub24iLCJpYXQiOjE3ODMyOTE5MDAsImV4cCI6MjA5ODg2NzkwMH0.K8kXfcIihjw0Mz5qm1hW7nXHcymhN-yMLrV6CaLU1eo";

/// Current unix time in seconds (for token-expiry math).
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The active Supabase connection: env overrides, else the build defaults.
/// Returns `None` only if an override sets an empty value, so a deployment can
/// disable sync entirely by exporting an empty URL.
pub fn config() -> Option<SupabaseConfig> {
    let url = env_or("GIDEON_SUPABASE_URL", DEFAULT_SUPABASE_URL);
    let anon_key = env_or("GIDEON_SUPABASE_ANON_KEY", DEFAULT_SUPABASE_ANON_KEY);
    if url.is_empty() || anon_key.is_empty() {
        return None;
    }
    Some(SupabaseConfig { url, anon_key })
}

fn env_or(var: &str, default: &str) -> String {
    match std::env::var(var) {
        Ok(v) => v,
        Err(_) => default.to_string(),
    }
}

/// The `.gideon` directory for a profile's `library_dir` — where its
/// `progress.json` and sync bookkeeping live.
pub fn gideon_dir(library_dir: &Path) -> PathBuf {
    library_dir.join(".gideon")
}

/// Build an [`Account`] for the given profile library, if sync is configured.
pub fn account(library_dir: &Path) -> Option<Account> {
    config().map(|c| Account::new(c, gideon_dir(library_dir)))
}

/// Kick a reconcile for `library_dir` on a detached thread, if signed in.
/// Returns immediately; never blocks the caller. Errors (offline, expired
/// session that can't refresh) are logged and dropped — the next trigger
/// retries. Safe to call from the UI thread: nothing here does I/O inline.
///
/// `gateway` (a background-thread-safe clone of the source gateway, if
/// available) enables the page-URL publish sweep after the progress reconcile:
/// the device resolves each downloaded chapter's page image URLs and publishes
/// them to `chapter_pages`, which is what lets the web read them (only the
/// device's home IP can reach the sources; a datacenter can't). Running the
/// sweep on the same thread, right after the reconcile, reuses the just-
/// refreshed session and never races it.
pub fn spawn_sync(library_dir: &Path, gateway: Option<Box<dyn SourceGateway + Send>>) {
    let Some(account) = account(library_dir) else {
        return;
    };
    if !account.is_signed_in() {
        return; // no session — nothing to sync, and no auth to attempt
    }
    // Only one reconcile at a time; a trigger that arrives mid-sync is dropped
    // (the running sync, or the next trigger, covers it).
    if SYNC_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    let library_dir = library_dir.to_path_buf();
    std::thread::spawn(move || {
        // Releases the in-flight flag on any exit, including a panic unwind.
        let _guard = InFlightGuard;
        // Retry a failed reconcile a couple of times before giving up. The
        // usual cause is a radio that isn't back yet (a nap, a walk out of
        // range), which fixes itself in seconds — and a dropped sync used to
        // mean your place simply never reached the web until you happened to
        // open the library while online.
        let mut outcome = None;
        for attempt in 0..SYNC_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(SYNC_RETRY_WAIT * attempt as u32);
                if !gideon_device::network::is_online() {
                    continue; // still no network — don't burn an attempt on it
                }
            }
            match account.sync(now()) {
                Ok(o) => {
                    outcome = Some(o);
                    break;
                }
                Err(e) => set_status(SyncStatus::Failed(e.to_string())),
            }
        }
        match outcome {
            Some(outcome) => {
                set_status(SyncStatus::Ok { at: now() });
                if outcome.merged > 0 || outcome.pushed > 0 {
                    eprintln!(
                        "sync: merged {} pulled row(s), pushed {}",
                        outcome.merged, outcome.pushed
                    );
                }
                // MyAnimeList next: push this profile's queued chapter
                // counts, then pull the list and let it win. Same thread, so
                // it reuses the just-refreshed session and never races the
                // progress merge above (which it must follow: MAL has the
                // last word on chapter counts).
                mal_sweep(&account);
                #[cfg(feature = "desktop")]
                if let Some(gateway) = gateway.as_deref() {
                    fetch_mal_covers(&account, gateway);
                }
                // Book places ride the same sweep. Best-effort: a project
                // without migration 0007 answers 404 and the manga sync above
                // still counts.
                match account.sync_places(now(), &crate::ui::books_dir_for(&library_dir)) {
                    Ok(o) if o.merged > 0 || o.pushed > 0 => {
                        eprintln!("sync: books — merged {}, pushed {}", o.merged, o.pushed)
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("sync: couldn't sync book places ({e})"),
                }
            }
            None => {
                eprintln!("sync: gave up after {SYNC_ATTEMPTS} attempts");
                return; // offline: resolving/publishing pages would fail too
            }
        }
        // Pull the "send to Kobo" queue and cache it locally so the Home
        // notification badge works offline (best-effort, like everything here).
        match account.fetch_sends(now()) {
            Ok(sends) => {
                // Files the phone uploaded are placed right here, in the
                // sweep: nobody should have to find and tap a row to get a
                // book they already sent. What is left is what still needs
                // the reader (titles to search) or a retry (a download that
                // failed on the network).
                let remaining = place_file_sends(&library_dir, &account, sends);
                write_sends_cache(&library_dir, &remaining);
            }
            Err(e) => eprintln!("sync: couldn't fetch sends ({e})"),
        }
        // The OPDS catalogues typed on the phone, cached for the Books screen.
        match account.fetch_book_catalogs(now()) {
            Ok(catalogs) => write_catalogs_cache(&library_dir, &catalogs),
            Err(e) => eprintln!("sync: couldn't fetch book catalogues ({e})"),
        }
        if let Some(gateway) = gateway {
            publish_pages_sweep(&library_dir, gateway.as_ref(), &account, now());
        }
    });
}

/// Bumped each time a MyAnimeList pull lands a list, so the Library (which
/// lists the whole MAL list) can refresh when a sync brings a new one.
static MAL_LIST_GEN: AtomicU64 = AtomicU64::new(0);

/// The current MyAnimeList list generation (see [`MAL_LIST_GEN`]).
pub fn mal_list_generation() -> u64 {
    MAL_LIST_GEN.load(Ordering::Acquire)
}

/// The reader's MyAnimeList entries that are not on this device, for the
/// Library (see `gideon_sync::mal_shelf`): from the cached list, so it works
/// offline and never blocks. Empty when there is no list (signed out, never
/// linked, never synced). Never touches the library's files.
pub fn mal_shelf(library_dir: &Path) -> Vec<gideon_sync::mal_shelf::ShelfEntry> {
    account(library_dir)
        .and_then(|a| a.mal_shelf())
        .unwrap_or_default()
}

/// MyAnimeList's progress for the series on this device, by series folder
/// (status and "Ch N of M" on their Library rows). Empty without a list.
pub fn mal_local_progress(
    library_dir: &Path,
) -> std::collections::BTreeMap<String, gideon_sync::mal_shelf::ShelfEntry> {
    account(library_dir)
        .and_then(|a| a.mal_local_progress())
        .unwrap_or_default()
}

/// Where a MyAnimeList entry's cover is cached for this profile.
pub fn mal_cover_path(library_dir: &Path, mal_id: u32) -> Option<PathBuf> {
    account(library_dir).map(|a| a.mal_cover_path(mal_id))
}

/// Fetch the covers of MAL entries not on this device that aren't cached
/// yet (MAL's medium picture, a few KB each). Desktop only: a Kobo's
/// bandwidth and storage go to chapters, and its Library shows a
/// placeholder instead. Best-effort; a failure is retried next sync.
#[cfg(feature = "desktop")]
fn fetch_mal_covers(account: &Account, gateway: &dyn SourceGateway) {
    let Some(shelf) = account.mal_shelf() else {
        return;
    };
    let mut fetched = 0;
    for entry in &shelf {
        if fetched >= MAX_COVERS_PER_SYNC {
            break;
        }
        let Some(url) = entry.cover_url.as_deref() else {
            continue;
        };
        // MAL serves its pictures from its own CDN, over https only.
        if !url.starts_with("https://cdn.myanimelist.net/") {
            continue;
        }
        let path = account.mal_cover_path(entry.mal_id);
        if path.exists() {
            continue;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        fetched += 1;
        if let Err(e) = gateway.download_cover(url, &path) {
            eprintln!("sync: couldn't fetch a MyAnimeList cover ({e:#})");
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The most MAL covers one sync fetches.
#[cfg(feature = "desktop")]
const MAX_COVERS_PER_SYNC: usize = 60;

/// Set by "Sync now": the next MyAnimeList run ignores the failure backoff.
static MANUAL_MAL: AtomicBool = AtomicBool::new(false);

/// "Sync now": a full reconcile, MyAnimeList included even while it is
/// backing off from a failure.
pub fn sync_now(library_dir: &Path, gateway: Option<Box<dyn SourceGateway + Send>>) {
    MANUAL_MAL.store(true, Ordering::Release);
    spawn_sync(library_dir, gateway);
}

/// The gideon-sync site that holds the MyAnimeList connection
/// (`GIDEON_SYNC_SITE` overrides it, e.g. for a preview deployment).
fn mal_site() -> String {
    env_or("GIDEON_SYNC_SITE", gideon_sync::mal::DEFAULT_SITE)
}

/// One MyAnimeList reconcile on the sync thread. Best-effort: a failure is
/// recorded (with backoff) in the profile's `mal_state.json` and the queue
/// is kept for the next trigger. Never logs tokens — errors here are status
/// codes and transport messages only.
fn mal_sweep(account: &Account) {
    let manual = MANUAL_MAL.swap(false, Ordering::AcqRel);
    let mut page_count = |path: &Path| {
        gideon_core::CbzDocument::open(path)
            .ok()
            .map(|d| d.page_count())
    };
    match account.sync_mal(now(), &mal_site(), manual, &mut page_count) {
        Ok(o) if o.skipped => {}
        Ok(o) => {
            MAL_LIST_GEN.fetch_add(1, Ordering::AcqRel);
            if o.pushed + o.raised + o.lowered > 0 {
                eprintln!(
                    "sync: MyAnimeList — pushed {}, {} chapter(s) marked read, {} unread, {} waiting",
                    o.pushed, o.raised, o.lowered, o.pending
                );
            }
        }
        Err(gideon_sync::mal::MalError::NotLinked) => {}
        Err(e) => eprintln!("sync: MyAnimeList sync didn't finish ({e}); queue kept"),
    }
}

/// Record a chapter's progress change for MyAnimeList (see
/// [`Account::note_chapter`]): queues only when the change carried the
/// chapter past half its pages, or explicitly un-read a chapter that
/// counted. Local file reads only — fine on the UI thread.
pub fn note_chapter(
    library_dir: &Path,
    chapter_key: &str,
    before: Option<gideon_core::ReadingProgress>,
    unread: bool,
) {
    if let Some(account) = account(library_dir) {
        account.note_chapter(chapter_key, before, now(), unread);
    }
}

/// Bring a series that just arrived on this device (download, sideload,
/// Send to Kobo) or just gained its MyAnimeList id level with MAL, from the
/// last pulled list — local only, so it works offline and never blocks.
/// Never writes to MAL. When it found the series mapped, a background sync
/// follows to check the list is still current.
pub fn apply_cached_mal(library_dir: &Path, series_dir: &str) {
    let Some(account) = account(library_dir) else {
        return;
    };
    let mut page_count = |path: &Path| {
        gideon_core::CbzDocument::open(path)
            .ok()
            .map(|d| d.page_count())
    };
    let r = account.apply_cached_mal(series_dir, &mut page_count);
    if r.changed() {
        eprintln!(
            "sync: {series_dir} brought level with MyAnimeList ({} chapter(s) marked read)",
            r.raised
        );
    }
}

/// "Continue at chapter N" when MAL's next chapter of a series isn't on the
/// device yet; `None` when there's nothing to say.
pub fn mal_continue_hint(library_dir: &Path, series_dir: &str) -> Option<String> {
    let (next, _) = account(library_dir)?.mal_continue_hint(series_dir)?;
    Some(format!("Continue at chapter {next} — not downloaded yet"))
}

/// The MyAnimeList line for the account screen: when the list last synced
/// and how many series are waiting to reach it. `None` when signed out.
pub fn mal_status_line(library_dir: &Path) -> Option<String> {
    let account = account(library_dir)?;
    if !account.is_signed_in() {
        return None;
    }
    let state = account.mal_state();
    let pending = account.mal_pending();
    Some(mal_line(&state, pending, now()))
}

fn mal_line(state: &gideon_sync::mal::MalState, pending: usize, now: u64) -> String {
    let base = match (state.linked, state.last_synced) {
        (Some(false), _) => "MyAnimeList: connect it on the web".to_string(),
        (_, Some(at)) => format!("MyAnimeList: last synced {}", ago(now.saturating_sub(at))),
        (_, None) => "MyAnimeList: not synced yet".to_string(),
    };
    match pending {
        0 => base,
        1 => format!("{base} · 1 update waiting"),
        n => format!("{base} · {n} updates waiting"),
    }
}

/// Download, validate and place every `kind = file` send, returning the sends
/// that remain pending for the UI: all title sends, plus any file send whose
/// download failed on the network (left pending server-side too, so the next
/// sweep retries it). A file that downloads but is not what it claims is
/// marked `failed` with the reason — that goes back to the phone, where the
/// person who sent it can see it — and its object is deleted. A placed file
/// is marked opened and its object deleted so it stops costing storage.
fn place_file_sends(library_dir: &Path, account: &Account, sends: Vec<SendItem>) -> Vec<SendItem> {
    use gideon_sync::supabase::SendKind;
    let books_dir = crate::ui::books_dir_for(library_dir);
    let mut remaining = Vec::with_capacity(sends.len());
    for send in sends {
        if send.kind != SendKind::File {
            remaining.push(send);
            continue;
        }
        let Some(path) = send.file_path.clone() else {
            remaining.push(send);
            continue;
        };
        let bytes = match account.download_upload(now(), &path) {
            Ok(bytes) => bytes,
            Err(e) => {
                // Network or auth: not the file's fault. Keep it for next time.
                eprintln!("sync: couldn't download \"{}\" ({e})", send.title);
                remaining.push(send);
                continue;
            }
        };
        // The row says how big the file is. Fewer bytes than that is a
        // download that was cut short, not a bad file: keep the send (and
        // its object) and try again next sweep, rather than refusing a book
        // that is fine and deleting it.
        if let Some(expected) = send.file_size {
            if bytes.len() as u64 != expected {
                eprintln!(
                    "sync: \"{}\" arrived as {} of {} bytes; retrying next sync",
                    send.title,
                    bytes.len(),
                    expected
                );
                remaining.push(send);
                continue;
            }
        }
        match place_upload(library_dir, &books_dir, &send.title, &bytes) {
            Ok(dest) => {
                eprintln!("sync: saved \"{}\" to {}", send.title, dest.display());
                if let Err(e) = account.mark_send_opened(now(), &send.id) {
                    eprintln!("sync: couldn't mark \"{}\" opened ({e})", send.title);
                    // Server still says pending: it would be downloaded and
                    // placed again next sweep (an idempotent overwrite), so
                    // don't also show it as waiting.
                }
            }
            Err(reason) => {
                eprintln!("sync: refused \"{}\": {reason}", send.title);
                if let Err(e) = account.mark_send_failed(now(), &send.id, &reason) {
                    eprintln!("sync: couldn't report the failure ({e})");
                    remaining.push(send.clone());
                }
            }
        }
        // Either way the object has served its purpose. Best-effort: a
        // leftover costs storage, not correctness.
        if let Err(e) = account.delete_upload(now(), &path) {
            eprintln!("sync: couldn't delete upload {path} ({e})");
        }
    }
    remaining
}

/// Validate `bytes` as the file `name` claims to be and write it where its
/// reader will find it. The error is the reason shown on the phone.
fn place_upload(
    library_dir: &Path,
    books_dir: &Path,
    name: &str,
    bytes: &[u8],
) -> std::result::Result<PathBuf, String> {
    use gideon_core::upload::{self, UploadKind};
    let kind = upload::classify(name, bytes).map_err(|e| e.to_string())?;
    // Name it from what it says about itself, not from the file name a
    // download site gave it; the name is only the fallback.
    let meta = match kind {
        UploadKind::Epub => upload::epub_meta(bytes),
        UploadKind::Cbz => upload::cbz_meta(bytes),
        UploadKind::Pdf => upload::BookMeta::default(),
    };
    let dest = upload::destination_named(kind, books_dir, library_dir, name, &meta);
    upload::place(&dest, bytes).map_err(|e| format!("couldn't write the file: {e}"))?;
    Ok(dest)
}

/// Local cache of the OPDS catalogues added on the phone; the Books screen
/// merges it with the device's own `book_catalogs` setting.
const CATALOGS_CACHE_FILE: &str = "catalogs.json";

fn write_catalogs_cache(library_dir: &Path, catalogs: &[RemoteCatalog]) {
    let path = gideon_dir(library_dir).join(CATALOGS_CACHE_FILE);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(catalogs) {
        let _ = std::fs::write(path, bytes);
    }
}

/// The catalogues the last sweep saw on the phone (empty if none / never
/// synced), as settings-shaped entries.
pub fn cached_catalogs(library_dir: &Path) -> Vec<gideon_core::BookCatalog> {
    let remote: Vec<RemoteCatalog> =
        std::fs::read(gideon_dir(library_dir).join(CATALOGS_CACHE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
    remote
        .into_iter()
        .map(|c| gideon_core::BookCatalog {
            name: c.name,
            url: c.url,
        })
        .collect()
}

/// Local cache of the pending "send to Kobo" queue, beside the sync
/// bookkeeping. The sweep writes it; the Home screen reads it to show a
/// notification badge without hitting the network on every render.
const SENDS_CACHE_FILE: &str = "sends.json";

fn sends_cache_path(library_dir: &Path) -> PathBuf {
    gideon_dir(library_dir).join(SENDS_CACHE_FILE)
}

fn write_sends_cache(library_dir: &Path, sends: &[SendItem]) {
    let path = sends_cache_path(library_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(sends) {
        let _ = std::fs::write(path, bytes);
    }
}

/// The pending sends cached by the last sweep (empty if none / never synced).
pub fn cached_sends(library_dir: &Path) -> Vec<SendItem> {
    std::fs::read(sends_cache_path(library_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Drop a send from the local cache once it's been opened, so the badge and
/// list update immediately rather than after the next sweep.
pub fn forget_cached_send(library_dir: &Path, id: &str) {
    let mut sends = cached_sends(library_dir);
    let before = sends.len();
    sends.retain(|s| s.id != id);
    if sends.len() != before {
        write_sends_cache(library_dir, &sends);
    }
}

/// Mark a send `opened` on the server on a detached thread (best-effort), so it
/// clears from the queue and isn't offered again on the next device.
pub fn mark_send_opened_bg(library_dir: &Path, id: &str) {
    let Some(account) = account(library_dir) else {
        return;
    };
    let id = id.to_string();
    std::thread::spawn(move || {
        if let Err(e) = account.mark_send_opened(now(), &id) {
            eprintln!("sync: couldn't mark send opened ({e})");
        }
    });
}

/// Publish page URLs for downloaded chapters that haven't been published yet,
/// so the web reader can open them. Bounded to [`PUBLISH_SWEEP_LIMIT`] source
/// resolutions per call; the rest are picked up by later sweeps. Best-effort
/// throughout: a chapter that can't be resolved right now is retried next
/// sweep, and a publish (network) failure stops the sweep to retry later.
fn publish_pages_sweep(
    library_dir: &Path,
    gateway: &(dyn SourceGateway + Send),
    account: &Account,
    now: u64,
) {
    // Resolving and uploading is background work — never let it contend with the
    // reader for CPU/IO.
    gideon_device::power::lower_current_thread_to_idle();

    let index = gideon_core::SeriesIndex::load(library_dir);
    let already = account.published_pages();
    let mut newly: Vec<String> = Vec::new();
    let mut resolved = 0usize;

    'sweep: for (dir, series) in index.iter() {
        for (chapter_id, file_name) in &series.downloaded {
            let key = format!("{dir}/{file_name}");
            if already.contains(&key) {
                continue; // already readable on the web
            }
            // Skip chapters whose file was evicted/deleted; publishing URLs for
            // a chapter no longer on the shelf would be misleading.
            if !library_dir.join(dir).join(file_name).exists() {
                continue;
            }
            if resolved >= PUBLISH_SWEEP_LIMIT {
                break 'sweep;
            }
            resolved += 1;
            let urls =
                match gateway.resolve_page_urls(&series.source_id, &series.manga_id, chapter_id) {
                    Ok(urls) if !urls.is_empty() => urls,
                    _ => continue, // couldn't resolve now — try again next sweep
                };
            match account.publish_chapter_pages(now, &key, &urls) {
                Ok(()) => newly.push(key),
                Err(e) => {
                    // Network/auth failure: stop here and let the next trigger
                    // resume, rather than hammering a dead connection.
                    eprintln!("sync: page publish stopped ({e})");
                    break 'sweep;
                }
            }
        }
    }

    if let Err(e) = account.mark_pages_published(&newly) {
        eprintln!("sync: couldn't record published pages ({e})");
    } else if !newly.is_empty() {
        eprintln!("sync: published page URLs for {} chapter(s)", newly.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_default_config_is_present_and_well_formed() {
        // With no env override, the embedded project is used.
        std::env::remove_var("GIDEON_SUPABASE_URL");
        std::env::remove_var("GIDEON_SUPABASE_ANON_KEY");
        let c = config().expect("build default config exists");
        assert!(c.url.starts_with("https://") && c.url.ends_with(".supabase.co"));
        assert!(c.anon_key.starts_with("eyJ"), "anon key is a JWT");
    }

    #[test]
    fn mal_line_says_when_and_what_is_waiting() {
        use gideon_sync::mal::MalState;
        let never = MalState::default();
        assert_eq!(mal_line(&never, 0, 100), "MyAnimeList: not synced yet");
        let synced = MalState {
            last_synced: Some(1000),
            linked: Some(true),
            ..MalState::default()
        };
        assert_eq!(
            mal_line(&synced, 2, 1000 + 300),
            "MyAnimeList: last synced 5 min ago · 2 updates waiting"
        );
        let unlinked = MalState {
            linked: Some(false),
            ..MalState::default()
        };
        assert_eq!(
            mal_line(&unlinked, 0, 5),
            "MyAnimeList: connect it on the web"
        );
    }

    #[test]
    fn ago_reads_as_a_glance_not_a_stopwatch() {
        assert_eq!(ago(0), "just now");
        assert_eq!(ago(59), "just now");
        assert_eq!(ago(60), "1 min ago");
        assert_eq!(ago(4 * 60 + 30), "4 min ago");
        assert_eq!(ago(3 * 3600), "3 h ago");
        assert_eq!(ago(50 * 3600), "2 d ago");
    }

    #[test]
    fn status_line_says_when_it_worked_and_when_it_didnt() {
        // Nothing attempted yet this run: no row at all, rather than a stale or
        // invented "synced".
        set_status_for_test(None);
        assert_eq!(status_line(), None);

        set_status(SyncStatus::Ok { at: now() });
        assert_eq!(status_line().as_deref(), Some("Last synced just now"));

        // A failure is stated plainly — this is the thing that used to be
        // completely invisible — without leaking the transport error text.
        set_status(SyncStatus::Failed("401 Unauthorized".into()));
        let line = status_line().expect("a failure shows a row");
        assert!(line.starts_with("Last sync failed"), "{line}");
        assert!(!line.contains("401"), "{line}");
        set_status_for_test(None);
    }

    #[test]
    fn sleep_is_never_delayed_when_there_is_nothing_to_send() {
        // No account dir / signed out: `sync_before_sleep` must fall straight
        // through. A device asked to sleep sleeps.
        let dir = tempfile::tempdir().unwrap();
        let start = std::time::Instant::now();
        sync_before_sleep(dir.path(), None);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "signed out, the pre-sleep flush returned in {:?}",
            start.elapsed()
        );
        assert!(!has_unpushed(dir.path()));
    }

    #[test]
    fn place_upload_validates_then_writes_where_the_reader_looks() {
        let dir = tempfile::tempdir().unwrap();
        let manga = dir.path().join("Manga");
        let books = crate::ui::books_dir_for(&manga);
        assert_eq!(books, dir.path().join("Books"));

        // A real (tiny) CBZ lands in the manga library as a one-chapter series.
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("001.png", opts).unwrap();
            std::io::Write::write_all(&mut w, b"\x89PNG").unwrap();
            w.finish().unwrap();
        }
        let cbz = buf.into_inner();
        let dest = place_upload(&manga, &books, "Berserk v01.cbz", &cbz).unwrap();
        assert_eq!(dest, manga.join("Berserk v01").join("Berserk v01.cbz"));
        assert_eq!(std::fs::read(&dest).unwrap(), cbz);

        // A PDF goes to Books, for Nickel.
        let dest = place_upload(&manga, &books, "paper.pdf", b"%PDF-1.7").unwrap();
        assert_eq!(dest, books.join("Unknown author").join("paper.pdf"));

        // A lie is refused with the reason the phone will show, and nothing
        // is written anywhere.
        let err = place_upload(&manga, &books, "novel.epub", &cbz).unwrap_err();
        assert!(err.contains("named .epub"), "{err}");
        assert!(!books.join("novel.epub").exists());
    }

    /// The device's whole receive path on a real book from disk: what the
    /// phone sends, the device must classify, name, place and then open.
    /// Opt in with `GIDEON_PROBE_EPUB=<path to an .epub>`; silently passes
    /// otherwise, since nobody's books are checked in.
    #[test]
    fn place_upload_accepts_a_real_epub_when_given_one() {
        let Ok(path) = std::env::var("GIDEON_PROBE_EPUB") else {
            return;
        };
        let bytes = std::fs::read(&path).expect("GIDEON_PROBE_EPUB must point at a readable file");
        let dir = tempfile::tempdir().unwrap();
        let manga = dir.path().join("Manga");
        let books = dir.path().join("Books");
        let dest = place_upload(&manga, &books, "sent-from-phone.epub", &bytes).unwrap();
        assert!(dest.starts_with(&books), "{dest:?}");
        assert_eq!(std::fs::read(&dest).unwrap().len(), bytes.len());
        // And the reader can open what was placed.
        let text = gideon_core::epub::load(&dest).unwrap();
        assert!(!text.chapters.is_empty());
        assert!(!gideon_core::books::scan(&books).unwrap().is_empty());
    }

    #[test]
    fn books_dir_is_per_device_not_per_profile() {
        assert_eq!(
            crate::ui::books_dir_for(Path::new("/mnt/onboard/Manga")),
            Path::new("/mnt/onboard/Books")
        );
        // A profile library is a subfolder of the root; books still go
        // beside the ROOT, where Nickel (which has no profiles) looks.
        assert_eq!(
            crate::ui::books_dir_for(Path::new("/mnt/onboard/Manga/@alice")),
            Path::new("/mnt/onboard/Books")
        );
    }

    #[test]
    fn cached_catalogs_read_what_the_sweep_wrote_and_tolerate_nothing_there() {
        let dir = tempfile::tempdir().unwrap();
        assert!(cached_catalogs(dir.path()).is_empty());
        write_catalogs_cache(
            dir.path(),
            &[RemoteCatalog {
                name: "Home".into(),
                url: "http://calibre.local:8080/opds".into(),
            }],
        );
        let got = cached_catalogs(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label(), "Home");
        assert_eq!(got[0].url, "http://calibre.local:8080/opds");
    }

    #[test]
    fn gideon_dir_sits_under_the_profile_library() {
        assert_eq!(
            gideon_dir(Path::new("/data/Manga/@alice")),
            Path::new("/data/Manga/@alice/.gideon")
        );
    }
}
