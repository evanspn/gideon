//! MyAnimeList-authoritative reading progress.
//!
//! MyAnimeList holds one number per manga — chapters read — plus a status
//! (reading, completed, …). It is the **authority** for both across every
//! gideon device: what MAL says after a sync is what every device shows.
//! Page-within-chapter has no home on MAL, so that stays in gideon's own sync
//! (`reading_progress`, furthest-page-wins; see [`crate::Syncer`]).
//!
//! The device side, in order:
//!
//! 1. **Queue.** Finishing a chapter (or marking one unread) records a
//!    [`MalUpdate`] in a durable per-profile queue (`mal_queue.json`),
//!    coalesced per series so the latest wins. Works offline.
//! 2. **Push** the queue first ([`reconcile`]). The server never lowers MAL's
//!    count from a queued update unless the update says the user explicitly
//!    marked chapters unread here (`allow_decrease`). Updates the server
//!    accepted (or found MAL already at/above) leave the queue; anything that
//!    failed stays for the next attempt.
//! 3. **Pull** the user's whole MAL list and apply it locally
//!    ([`apply_mal`]): chapters up to MAL's count become read, read chapters
//!    past it become unread, and "continue" moves to the next chapter. A
//!    series with an update still in the queue is left alone — this device
//!    knows something MAL doesn't yet.
//!
//! Devices never hold MAL tokens. They call the gideon-sync site
//! (`api/mal-progress.js`) with the user's Supabase JWT, and the site talks
//! to MAL with the token it keeps for that user. See `docs/SYNC.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use gideon_core::{ProgressStore, ReadingProgress};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The pending-update queue, beside `progress.json`.
pub const QUEUE_FILE: &str = "mal_queue.json";
/// Reconcile bookkeeping (last sync, backoff), beside `progress.json`.
pub const STATE_FILE: &str = "mal_state.json";

/// Serializes every load-change-save of the queue in this process: the
/// reader enqueues on the UI thread while the sync thread acks.
static QUEUE_LOCK: Mutex<()> = Mutex::new(());

/// One pending change to a series' MyAnimeList entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalUpdate {
    pub mal_id: u32,
    /// Chapters read through, as this device counts them.
    pub chapters_read: u32,
    /// An explicit status ("reading", "completed", "on_hold", "dropped",
    /// "plan_to_read"), or `None` to let the server derive one from the count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// When the change happened (unix seconds), for coalescing.
    pub at: u64,
    /// The user marked chapters unread on this device, so the server may
    /// lower MAL's count to `chapters_read`. Without it MAL never goes down.
    #[serde(default)]
    pub allow_decrease: bool,
}

/// The durable queue of [`MalUpdate`]s, one per series.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalQueue {
    #[serde(default)]
    entries: BTreeMap<u32, MalUpdate>,
}

impl MalQueue {
    /// Load, treating a missing or unreadable file as empty — a corrupt
    /// queue must never stop reading; the next sync's pull is still correct.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self).unwrap_or_default())
    }

    /// Load, change and save under the queue lock. Saves only on change.
    pub fn modify<R>(path: &Path, f: impl FnOnce(&mut Self) -> R) -> std::io::Result<R> {
        let _g = QUEUE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut q = Self::load(path);
        let before = q.clone();
        let out = f(&mut q);
        if q != before {
            q.save(path)?;
        }
        Ok(out)
    }

    /// Record `update`, coalescing with what's already queued for the series:
    /// the later change wins. A pending *decrease* survives later progress on
    /// the same series — "I marked 11–12 unread, then read 11" still means
    /// MAL should come down to 11, not stay at 12.
    pub fn enqueue(&mut self, mut update: MalUpdate) {
        if let Some(existing) = self.entries.get(&update.mal_id) {
            if existing.at > update.at {
                return; // an older change arriving late never replaces a newer one
            }
            update.allow_decrease |= existing.allow_decrease;
            if update.status.is_none() {
                update.status = existing.status.clone();
            }
        }
        self.entries.insert(update.mal_id, update);
    }

    /// Drop the queued updates the server took — but only where the queue
    /// still holds exactly what was pushed, so a change recorded while the
    /// push was in flight is kept for the next one.
    pub fn ack(&mut self, pushed: &[MalUpdate]) {
        for p in pushed {
            if self.entries.get(&p.mal_id) == Some(p) {
                self.entries.remove(&p.mal_id);
            }
        }
    }

    pub fn pending(&self) -> Vec<MalUpdate> {
        self.entries.values().cloned().collect()
    }

    pub fn ids(&self) -> BTreeSet<u32> {
        self.entries.keys().copied().collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One entry of the user's MyAnimeList manga list, as the server returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalEntry {
    pub mal_id: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub chapters_read: u32,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub score: u32,
    /// The series' chapter count on MAL; 0 while it is still running.
    #[serde(default)]
    pub num_chapters: u32,
    /// MAL's cover picture, for a series not on this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// MAL's English title and synonyms: what a source search tries when
    /// the main (usually romanised) title finds nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alt_titles: Vec<String>,
}

/// What the server did with one pushed update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Written to MAL.
    Applied,
    /// Nothing to write: MAL already had this much (or more, and the update
    /// wasn't allowed to lower it).
    Kept,
    /// Not written. `retryable` keeps it queued; otherwise MAL rejected it
    /// outright (unknown id) and it's dropped.
    Failed { retryable: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushResult {
    pub mal_id: u32,
    pub outcome: PushOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MalError {
    /// The gideon account has no MyAnimeList connection (connect on the web).
    #[error("MyAnimeList isn't connected to this gideon account")]
    NotLinked,
    /// The gideon session token was refused — refresh it and retry.
    #[error("sync session expired")]
    Unauthorized,
    /// MyAnimeList (or the site) asked us to slow down.
    #[error("rate limited")]
    RateLimited { retry_after: Option<u64> },
    #[error("server error {0}")]
    Server(u16),
    #[error("{0}")]
    Transport(String),
}

/// The network boundary: the gideon-sync site's `api/mal-progress`.
pub trait MalTransport {
    fn push(&self, updates: &[MalUpdate]) -> Result<Vec<PushResult>, MalError>;
    fn pull(&self) -> Result<Vec<MalEntry>, MalError>;
    /// The per-series matches that came with the last successful pull (see
    /// [`ServerMatch`]); empty when the transport has none.
    fn matches(&self) -> Vec<ServerMatch> {
        Vec::new()
    }
    /// The account's series origins that came with the last pull (see
    /// [`crate::mal_shelf::SeriesOrigin`]); empty when the transport has none.
    fn origins(&self) -> Vec<crate::mal_shelf::SeriesOrigin> {
        Vec::new()
    }
}

/// A series ↔ MyAnimeList match the user's account keeps server-side
/// (`mal_matches`): confirmed on the web — by the user's own pick
/// (`user`) or a confident automatic match (`auto`) — and shared by every
/// device so a series maps the same everywhere. `mal_id: None` is the user
/// saying "not on MyAnimeList".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerMatch {
    pub series: String,
    pub mal_id: Option<u32>,
    #[serde(default)]
    pub user: bool,
    /// An automatic match below the confident threshold (0.75–0.9): used,
    /// but the reader confirms it before a download rests on it.
    #[serde(default)]
    pub flagged: bool,
}

/// What one [`reconcile`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Updates to remove from the queue (applied, kept, or permanently
    /// rejected).
    pub acked: Vec<MalUpdate>,
    pub applied: usize,
    /// Updates that stay queued for the next attempt.
    pub retry: usize,
    /// The authoritative MAL list, when the pull succeeded.
    pub entries: Option<Vec<MalEntry>>,
    /// Per-series matches that came with it.
    pub matches: Vec<ServerMatch>,
    /// Where each account series was downloaded from.
    pub origins: Vec<crate::mal_shelf::SeriesOrigin>,
    /// Why the run stopped short, if it did. A push failure means no pull
    /// happened (push-then-pull is the order, always).
    pub error: Option<MalError>,
}

/// Push `pending`, then pull. A push that fails outright stops the run
/// before the pull, so the queue is retried before MAL's (older) view is
/// ever applied over it.
pub fn reconcile<T: MalTransport>(transport: &T, pending: &[MalUpdate]) -> ReconcileReport {
    let mut report = ReconcileReport::default();
    if !pending.is_empty() {
        match transport.push(pending) {
            Ok(results) => {
                for u in pending {
                    match results
                        .iter()
                        .find(|r| r.mal_id == u.mal_id)
                        .map(|r| r.outcome)
                    {
                        Some(PushOutcome::Applied) => {
                            report.applied += 1;
                            report.acked.push(u.clone());
                        }
                        Some(PushOutcome::Kept)
                        | Some(PushOutcome::Failed { retryable: false }) => {
                            report.acked.push(u.clone())
                        }
                        // Retryable failure, or no answer for it at all.
                        Some(PushOutcome::Failed { retryable: true }) | None => report.retry += 1,
                    }
                }
            }
            Err(e) => {
                report.retry = pending.len();
                report.error = Some(e);
                return report;
            }
        }
    }
    match transport.pull() {
        Ok(entries) => {
            report.entries = Some(entries);
            report.matches = transport.matches();
            report.origins = transport.origins();
        }
        Err(e) => report.error = Some(e),
    }
    report
}

/// [`reconcile`] with one session refresh: if the site refuses the token
/// (`Unauthorized`) on either leg, `refresh` mints a new one and the whole
/// run is retried once against a transport built from it. A refresh that
/// fails returns its own error.
pub fn reconcile_authed<T, M, R>(
    token: String,
    make: M,
    refresh: R,
    pending: &[MalUpdate],
) -> ReconcileReport
where
    T: MalTransport,
    M: Fn(&str) -> T,
    R: FnOnce() -> Result<String, MalError>,
{
    let first = reconcile(&make(&token), pending);
    if first.error != Some(MalError::Unauthorized) {
        return first;
    }
    // Anything the first push did acknowledge stays acknowledged; the retry
    // only re-sends what's left.
    let left: Vec<MalUpdate> = pending
        .iter()
        .filter(|u| !first.acked.contains(u))
        .cloned()
        .collect();
    match refresh() {
        Ok(fresh) => {
            let mut second = reconcile(&make(&fresh), &left);
            second.applied += first.applied;
            let mut acked = first.acked;
            acked.append(&mut second.acked);
            second.acked = acked;
            second
        }
        Err(e) => ReconcileReport {
            error: Some(e),
            retry: left.len(),
            ..first
        },
    }
}

/// Per-profile reconcile bookkeeping.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalState {
    /// When the last full push-and-pull finished (unix seconds).
    #[serde(default)]
    pub last_synced: Option<u64>,
    /// Whether this profile's existing reading was offered to MAL once. A
    /// first link would otherwise let MAL "win" over everything read before
    /// the queue existed and quietly mark it all unread.
    #[serde(default)]
    pub baselined: bool,
    /// Consecutive failed runs, for backoff.
    #[serde(default)]
    pub fails: u32,
    /// Automatic runs wait until this time (unix seconds); a manual "Sync
    /// now" doesn't.
    #[serde(default)]
    pub next_attempt_at: u64,
    /// `Some(false)` once the server has said this account isn't connected.
    #[serde(default)]
    pub linked: Option<bool>,
    /// The account's series ↔ MAL matches from the last pull, by series
    /// directory (see [`ServerMatch`]).
    #[serde(default)]
    pub matches: BTreeMap<String, ServerMatch>,
    /// Where the account's series were downloaded from, from the last pull.
    #[serde(default)]
    pub origins: Vec<crate::mal_shelf::SeriesOrigin>,
    /// What this device last published to `series_origins`, by series
    /// ([`crate::mal_shelf::SeriesOrigin::signature`]), so a sync only
    /// sends what changed.
    #[serde(default)]
    pub origins_sent: BTreeMap<String, String>,
}

/// The last pulled MAL list, kept beside `progress.json` so a series added
/// while offline (a download, a sideload, a Send to Kobo) can be brought
/// level with MAL straight away; the next online sync corrects it.
pub const LIST_FILE: &str = "mal_list.json";

pub fn load_list(path: &Path) -> Vec<MalEntry> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_list(path: &Path, entries: &[MalEntry]) -> std::io::Result<()> {
    write_atomic(path, &serde_json::to_vec(entries).unwrap_or_default())
}

impl MalState {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self).unwrap_or_default())
    }

    /// Record a failed run and schedule the next automatic attempt. A
    /// rate limit starts high on the ladder (and honours `Retry-After`):
    /// asking again soon is how an account earns a longer block.
    pub fn record_failure(&mut self, now: u64, error: &MalError) {
        self.fails = self.fails.saturating_add(1);
        let wait = match error {
            MalError::NotLinked => {
                self.linked = Some(false);
                NOT_LINKED_RECHECK
            }
            MalError::RateLimited { retry_after } => {
                backoff_secs(self.fails.max(RATE_LIMIT_FLOOR)).max(retry_after.unwrap_or(0))
            }
            _ => backoff_secs(self.fails),
        };
        self.next_attempt_at = now.saturating_add(wait);
    }

    pub fn record_success(&mut self, now: u64) {
        self.fails = 0;
        self.next_attempt_at = 0;
        self.last_synced = Some(now);
        self.baselined = true;
        self.linked = Some(true);
    }

    /// Whether an automatic run should go ahead at `now`.
    pub fn due(&self, now: u64) -> bool {
        now >= self.next_attempt_at
    }
}

const BACKOFF_BASE: u64 = 60;
const BACKOFF_MAX: u64 = 6 * 3600;
/// A 429 enters the ladder at this step (8 min) even on its first hit.
const RATE_LIMIT_FLOOR: u32 = 4;
/// How often an unlinked account re-asks whether it's been connected since.
const NOT_LINKED_RECHECK: u64 = 3600;

/// 1 min, 2, 4, 8 … capped at 6 h.
pub fn backoff_secs(fails: u32) -> u64 {
    let shift = fails.saturating_sub(1).min(20);
    (BACKOFF_BASE << shift).min(BACKOFF_MAX)
}

/// A series' chapter files in reading order, with the chapter number each
/// one stands for on MyAnimeList.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesChapters {
    pub series_dir: String,
    pub mal_id: u32,
    /// `(progress key, chapter number)`, in reading order.
    pub chapters: Vec<(String, f32)>,
}

/// The share of a chapter's pages that must have been viewed before it
/// counts as read for MyAnimeList. Opening the wrong chapter and backing out
/// must never reach MAL, so a glance doesn't count; reading half does.
pub const MAL_READ_THRESHOLD: f32 = 0.5;

/// Whether a chapter's progress counts as read for MAL: the furthest page
/// reached (the store keeps the furthest — `merge_save` never lowers a page)
/// covers at least [`MAL_READ_THRESHOLD`] of the chapter. Finishing always
/// counts.
pub fn counts_as_read(p: &ReadingProgress) -> bool {
    p.is_finished()
        || (p.total_pages > 0
            && (p.current_page + 1) as f32 >= MAL_READ_THRESHOLD * p.total_pages as f32)
}

/// Whether a reading session moved a chapter across the threshold — the one
/// moment a chapter's progress is queued for MAL.
pub fn crossed_threshold(
    before: Option<&ReadingProgress>,
    after: Option<&ReadingProgress>,
) -> bool {
    !before.is_some_and(counts_as_read) && after.is_some_and(counts_as_read)
}

/// How many chapters this device counts as read in `series`: the highest
/// chapter number that passed [`MAL_READ_THRESHOLD`] (MAL's "read through
/// N"). A far-ahead chapter opened by mistake and left early doesn't count.
/// 0 when none.
pub fn local_chapters_read(store: &ProgressStore, series: &SeriesChapters) -> u32 {
    series
        .chapters
        .iter()
        .filter(|(k, _)| store.get(k).is_some_and(|p| counts_as_read(&p)))
        .map(|(_, n)| n.floor().max(0.0) as u32)
        .max()
        .unwrap_or(0)
}

/// The update to queue for `series` after a change on this device, or `None`
/// when there is nothing to tell MAL (nothing counts as read, and it's not
/// an explicit unread). `total_chapters` is the series' final chapter count
/// when known: reaching it — the last chapter past the threshold — is the
/// only way this device marks a series "completed".
pub fn update_for(
    store: &ProgressStore,
    series: &SeriesChapters,
    total_chapters: Option<u32>,
    now: u64,
    allow_decrease: bool,
) -> Option<MalUpdate> {
    let read = local_chapters_read(store, series);
    if read == 0 && !allow_decrease {
        return None;
    }
    let completed = total_chapters.is_some_and(|t| t > 0 && read >= t);
    Some(MalUpdate {
        mal_id: series.mal_id,
        chapters_read: read,
        status: if completed {
            Some("completed".into())
        } else if allow_decrease {
            Some("reading".into())
        } else {
            None
        },
        at: now,
        allow_decrease,
    })
}

/// What [`apply_mal`] changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ApplyReport {
    /// Chapters newly marked read because MAL is further on.
    pub raised: usize,
    /// Chapters marked unread because MAL is behind (and nothing here was
    /// waiting to tell it otherwise).
    pub lowered: usize,
    /// Series whose "continue" chapter moved to stay level with MAL.
    pub continue_moved: usize,
}

impl ApplyReport {
    pub fn changed(&self) -> bool {
        self.raised + self.lowered + self.continue_moved > 0
    }
}

/// Make local progress match MAL for every mapped series MAL lists.
///
/// - A series not on the MAL list is left alone (MAL knows nothing).
/// - A series with an update still `pending` is left alone (this device
///   knows something MAL doesn't yet; the next push tells it).
/// - Otherwise chapters numbered up to MAL's count become read, read
///   chapters past it become unread (MAL wins even when local was ahead),
///   and if anything moved, "continue" points at the first chapter past the
///   count — on page 1 when it has no position yet. Page positions inside
///   unfinished chapters are never touched: they aren't MAL's to set.
///
/// `page_count` gives a chapter's page count when the store doesn't know it
/// (a chapter never opened); `None` leaves that chapter as it is.
pub fn apply_mal(
    store: &mut ProgressStore,
    series: &[SeriesChapters],
    entries: &[MalEntry],
    pending: &BTreeSet<u32>,
    page_count: &mut dyn FnMut(&str) -> Option<usize>,
) -> ApplyReport {
    let by_id: BTreeMap<u32, &MalEntry> = entries.iter().map(|e| (e.mal_id, e)).collect();
    let mut report = ApplyReport::default();
    for s in series {
        let Some(entry) = by_id.get(&s.mal_id) else {
            continue;
        };
        if pending.contains(&s.mal_id) {
            continue;
        }
        // "completed" on MAL means every chapter here is read, whatever the
        // count says (MAL's count and the files' numbering can disagree).
        let completed = entry.status == "completed";
        let read_through = if completed {
            f32::INFINITY
        } else {
            entry.chapters_read as f32
        };
        let mut moved = false;
        for (key, number) in &s.chapters {
            let current = store.get(key);
            let finished = current.is_some_and(|p| p.is_finished());
            if *number <= read_through && !finished {
                let total = current
                    .map(|p| p.total_pages)
                    .filter(|t| *t > 0)
                    .or_else(|| page_count(key))
                    .filter(|t| *t > 0);
                if let Some(total) = total {
                    store.update(key, total - 1, total);
                    report.raised += 1;
                    moved = true;
                }
            } else if *number > read_through && finished {
                store.remove(key);
                report.lowered += 1;
                moved = true;
            }
        }
        // "Continue" never sits behind MAL: if it moved, or the synced
        // position is in a chapter MAL counts as read, it goes to the first
        // chapter past MAL's count (page 1 unless that chapter already has a
        // position — a newer synced page there is kept). A completed series
        // opens at its last chapter.
        let continue_number = store
            .last_opened(&s.series_dir)
            .and_then(|k| s.chapters.iter().find(|(c, _)| c == k))
            .map(|(_, n)| *n);
        let behind = continue_number.is_some_and(|n| n <= read_through);
        if moved || behind {
            let next = s
                .chapters
                .iter()
                .find(|(_, n)| *n > read_through)
                .or(if completed { s.chapters.last() } else { None });
            if let Some((next, _)) = next {
                if store.last_opened(&s.series_dir) != Some(next.as_str()) {
                    store.set_last_opened(&s.series_dir, next);
                    report.continue_moved += 1;
                }
                if store.get(next).is_none() {
                    if let Some(total) = page_count(next).filter(|t| *t > 0) {
                        store.update(next, 0, total);
                    }
                }
            }
        }
    }
    report
}

/// The updates that offer this profile's existing reading to MAL on the
/// first sync after linking: every mapped series with anything read. Never
/// lowers MAL (no `allow_decrease`), so a list that's further on is kept.
pub fn baseline_updates(
    store: &ProgressStore,
    series: &[SeriesChapters],
    now: u64,
) -> Vec<MalUpdate> {
    series
        .iter()
        .filter_map(|s| {
            let read = local_chapters_read(store, s);
            (read > 0).then_some(MalUpdate {
                mal_id: s.mal_id,
                chapters_read: read,
                status: None,
                at: now,
                allow_decrease: false,
            })
        })
        .collect()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

// --- HTTP transport ---------------------------------------------------------

/// The gideon-sync site, which holds each user's MAL connection.
pub const DEFAULT_SITE: &str = "https://gideon-sync.vercel.app";

/// The real [`MalTransport`]: `api/mal-progress` on the gideon-sync site,
/// authorized by the user's Supabase access token. The token is only ever
/// sent as a header to that one origin and never logged.
pub struct SiteTransport {
    url: String,
    access_token: String,
    agent: ureq::Agent,
    matches: std::cell::RefCell<Vec<ServerMatch>>,
    origins: std::cell::RefCell<Vec<crate::mal_shelf::SeriesOrigin>>,
}

impl SiteTransport {
    pub fn new(site: &str, access_token: &str) -> Self {
        Self {
            url: format!("{}/api/mal-progress", site.trim_end_matches('/')),
            access_token: access_token.to_string(),
            // Same bounds as the Supabase client: a stalled request must fail
            // so a Kobo's single-flight sync thread is never wedged.
            agent: ureq::AgentBuilder::new()
                .timeout_connect(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(45))
                .build(),
            matches: std::cell::RefCell::new(Vec::new()),
            origins: std::cell::RefCell::new(Vec::new()),
        }
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.access_token)
    }
}

/// Map an HTTP status (and `Retry-After`) to a [`MalError`].
pub fn status_error(status: u16, retry_after: Option<&str>, body: &str) -> MalError {
    match status {
        401 | 403 => MalError::Unauthorized,
        409 => MalError::NotLinked,
        429 => MalError::RateLimited {
            retry_after: retry_after.and_then(|v| v.trim().parse().ok()),
        },
        s if s >= 500 => MalError::Server(s),
        s => {
            let msg: String = body.chars().take(200).collect();
            MalError::Transport(format!("HTTP {s}: {msg}"))
        }
    }
}

fn call(resp: std::result::Result<ureq::Response, ureq::Error>) -> Result<String, MalError> {
    match resp {
        Ok(r) => {
            let mut body = String::new();
            r.into_reader()
                .take(8 * 1024 * 1024)
                .read_to_string(&mut body)
                .map_err(|e| MalError::Transport(e.to_string()))?;
            Ok(body)
        }
        Err(ureq::Error::Status(code, r)) => {
            let retry_after = r.header("retry-after").map(str::to_string);
            let body = r.into_string().unwrap_or_default();
            Err(status_error(code, retry_after.as_deref(), &body))
        }
        Err(e) => Err(MalError::Transport(e.to_string())),
    }
}

/// The push request body.
pub fn push_body(updates: &[MalUpdate]) -> serde_json::Value {
    json!({ "updates": updates })
}

/// Parse the push response: `{ results: [{ mal_id, outcome, retryable }] }`.
pub fn parse_push(body: &str) -> Result<Vec<PushResult>, MalError> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| MalError::Transport(e.to_string()))?;
    let rows = v["results"]
        .as_array()
        .ok_or_else(|| MalError::Transport("push response missing results".into()))?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let mal_id = u32::try_from(r["mal_id"].as_u64()?).ok()?;
            let outcome = match r["outcome"].as_str()? {
                "applied" => PushOutcome::Applied,
                "kept" => PushOutcome::Kept,
                _ => PushOutcome::Failed {
                    retryable: r["retryable"].as_bool().unwrap_or(true),
                },
            };
            Some(PushResult { mal_id, outcome })
        })
        .collect())
}

/// Parse the pull response: `{ linked, entries: [MalEntry] }`.
pub fn parse_pull(body: &str) -> Result<Vec<MalEntry>, MalError> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| MalError::Transport(e.to_string()))?;
    if v["linked"] == json!(false) {
        return Err(MalError::NotLinked);
    }
    let rows = v["entries"]
        .as_array()
        .ok_or_else(|| MalError::Transport("pull response missing entries".into()))?;
    Ok(rows
        .iter()
        .filter_map(|r| serde_json::from_value::<MalEntry>(r.clone()).ok())
        .filter(|e| e.mal_id > 0)
        .collect())
}

/// The `matches` of a pull response: `[{ series, mal_id, source }]`, where
/// `source` is "user" or "auto" and `mal_id` may be null. Malformed rows are
/// dropped; a response without matches (an older site) is an empty list.
pub fn parse_matches(body: &str) -> Vec<ServerMatch> {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    v["matches"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    let series = r["series"].as_str().filter(|s| !s.is_empty())?.to_string();
                    let mal_id = match &r["mal_id"] {
                        serde_json::Value::Null => None,
                        id => Some(u32::try_from(id.as_u64().filter(|n| *n > 0)?).ok()?),
                    };
                    let user = r["source"].as_str() == Some("user");
                    // Confident is 0.9 and up (web/malmatch.js); a missing
                    // confidence is an older row or a user pick.
                    let flagged = !user && r["confidence"].as_f64().is_some_and(|c| c < 0.9);
                    Some(ServerMatch {
                        series,
                        mal_id,
                        user,
                        flagged,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl MalTransport for SiteTransport {
    fn push(&self, updates: &[MalUpdate]) -> Result<Vec<PushResult>, MalError> {
        let body = call(
            self.agent
                .post(&self.url)
                .set("Authorization", &self.bearer())
                .set("Content-Type", "application/json")
                .send_json(push_body(updates)),
        )?;
        parse_push(&body)
    }

    fn pull(&self) -> Result<Vec<MalEntry>, MalError> {
        let body = call(
            self.agent
                .get(&self.url)
                .set("Authorization", &self.bearer())
                .call(),
        )?;
        let entries = parse_pull(&body)?;
        *self.matches.borrow_mut() = parse_matches(&body);
        *self.origins.borrow_mut() = crate::mal_shelf::parse_origins(&body);
        Ok(entries)
    }

    fn matches(&self) -> Vec<ServerMatch> {
        self.matches.borrow().clone()
    }

    fn origins(&self) -> Vec<crate::mal_shelf::SeriesOrigin> {
        self.origins.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn up(mal_id: u32, chapters_read: u32, at: u64) -> MalUpdate {
        MalUpdate {
            mal_id,
            chapters_read,
            status: None,
            at,
            allow_decrease: false,
        }
    }

    fn entry(mal_id: u32, chapters_read: u32) -> MalEntry {
        MalEntry {
            mal_id,
            title: format!("m{mal_id}"),
            chapters_read,
            status: "reading".into(),
            score: 0,
            num_chapters: 0,
            cover_url: None,
            alt_titles: Vec::new(),
        }
    }

    /// A fake MyAnimeList behind the site: holds the list, applies pushes
    /// with the server's no-decrease rule, and records call order.
    #[derive(Default)]
    struct FakeMal {
        list: RefCell<BTreeMap<u32, u32>>,
        calls: RefCell<Vec<&'static str>>,
        push_error: RefCell<Option<MalError>>,
        pull_error: RefCell<Option<MalError>>,
        /// mal ids whose write fails retryably (a partial failure).
        flaky: BTreeSet<u32>,
        token: String,
        valid_token: RefCell<String>,
    }

    impl FakeMal {
        fn with(list: &[(u32, u32)]) -> Self {
            let f = FakeMal::default();
            f.list.borrow_mut().extend(list.iter().copied());
            f
        }
        fn authed(&self) -> Result<(), MalError> {
            if self.valid_token.borrow().is_empty() || *self.valid_token.borrow() == self.token {
                Ok(())
            } else {
                Err(MalError::Unauthorized)
            }
        }
    }

    impl MalTransport for FakeMal {
        fn push(&self, updates: &[MalUpdate]) -> Result<Vec<PushResult>, MalError> {
            self.calls.borrow_mut().push("push");
            self.authed()?;
            if let Some(e) = self.push_error.borrow_mut().take() {
                return Err(e);
            }
            Ok(updates
                .iter()
                .map(|u| {
                    let outcome = if self.flaky.contains(&u.mal_id) {
                        PushOutcome::Failed { retryable: true }
                    } else {
                        let mut list = self.list.borrow_mut();
                        let cur = list.get(&u.mal_id).copied();
                        let raise = cur.is_none_or(|c| u.chapters_read > c);
                        let lower = u.allow_decrease && cur.is_some_and(|c| u.chapters_read < c);
                        if raise || lower {
                            list.insert(u.mal_id, u.chapters_read);
                            PushOutcome::Applied
                        } else {
                            PushOutcome::Kept
                        }
                    };
                    PushResult {
                        mal_id: u.mal_id,
                        outcome,
                    }
                })
                .collect())
        }
        fn pull(&self) -> Result<Vec<MalEntry>, MalError> {
            self.calls.borrow_mut().push("pull");
            self.authed()?;
            if let Some(e) = self.pull_error.borrow_mut().take() {
                return Err(e);
            }
            Ok(self
                .list
                .borrow()
                .iter()
                .map(|(id, n)| entry(*id, *n))
                .collect())
        }
    }

    // A transport reference so a test can keep inspecting the fake.
    impl MalTransport for &FakeMal {
        fn push(&self, u: &[MalUpdate]) -> Result<Vec<PushResult>, MalError> {
            (*self).push(u)
        }
        fn pull(&self) -> Result<Vec<MalEntry>, MalError> {
            (*self).pull()
        }
    }

    fn series(dir: &str, mal_id: u32, n: usize) -> SeriesChapters {
        SeriesChapters {
            series_dir: dir.into(),
            mal_id,
            chapters: (1..=n)
                .map(|i| (format!("{dir}/Chapter {i}.cbz"), i as f32))
                .collect(),
        }
    }

    fn finish(store: &mut ProgressStore, dir: &str, through: usize) {
        for i in 1..=through {
            store.update(&format!("{dir}/Chapter {i}.cbz"), 9, 10);
        }
    }

    fn pages(_: &str) -> Option<usize> {
        Some(10)
    }

    // --- queue -------------------------------------------------------------

    #[test]
    fn queue_coalesces_per_series_keeping_the_latest() {
        let mut q = MalQueue::default();
        q.enqueue(up(1, 3, 100));
        q.enqueue(up(1, 5, 200));
        q.enqueue(up(2, 1, 150));
        q.enqueue(up(1, 4, 120)); // older, arriving late: ignored
        assert_eq!(q.len(), 2);
        assert_eq!(q.pending()[0], up(1, 5, 200));
        assert_eq!(q.pending()[1], up(2, 1, 150));
    }

    #[test]
    fn a_pending_decrease_survives_later_progress() {
        let mut q = MalQueue::default();
        q.enqueue(MalUpdate {
            allow_decrease: true,
            ..up(1, 10, 100)
        });
        q.enqueue(up(1, 11, 200));
        let p = &q.pending()[0];
        assert_eq!(p.chapters_read, 11);
        assert!(p.allow_decrease, "the unread is still the user's intent");
    }

    #[test]
    fn queue_is_durable_and_ack_keeps_changes_made_mid_push() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(QUEUE_FILE);
        MalQueue::modify(&path, |q| {
            q.enqueue(up(1, 3, 100));
            q.enqueue(up(2, 7, 100));
        })
        .unwrap();
        let pushed = MalQueue::load(&path).pending();
        // The reader finishes another chapter of series 1 while the push runs.
        MalQueue::modify(&path, |q| q.enqueue(up(1, 4, 101))).unwrap();
        MalQueue::modify(&path, |q| q.ack(&pushed)).unwrap();
        let left = MalQueue::load(&path);
        assert_eq!(left.pending(), vec![up(1, 4, 101)]);
    }

    #[test]
    fn corrupt_queue_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(QUEUE_FILE);
        std::fs::write(&path, b"{not json").unwrap();
        assert!(MalQueue::load(&path).is_empty());
    }

    // --- reconcile ---------------------------------------------------------

    #[test]
    fn pushes_before_it_pulls_and_the_pull_sees_the_push() {
        let mal = FakeMal::with(&[(1, 2)]);
        let report = reconcile(&&mal, &[up(1, 5, 100)]);
        assert_eq!(*mal.calls.borrow(), vec!["push", "pull"]);
        assert_eq!(report.applied, 1);
        assert_eq!(report.entries.unwrap(), vec![entry(1, 5)]);
    }

    #[test]
    fn empty_queue_only_pulls() {
        let mal = FakeMal::with(&[(1, 2)]);
        reconcile(&&mal, &[]);
        assert_eq!(*mal.calls.borrow(), vec!["pull"]);
    }

    #[test]
    fn stale_queue_entry_never_lowers_mal() {
        // Another device read to 9; this one queued 5 while offline.
        let mal = FakeMal::with(&[(1, 9)]);
        let report = reconcile(&&mal, &[up(1, 5, 100)]);
        assert_eq!(report.applied, 0);
        assert_eq!(report.acked.len(), 1, "kept counts as delivered");
        assert_eq!(report.entries.unwrap(), vec![entry(1, 9)]);
    }

    #[test]
    fn explicit_unread_does_lower_mal() {
        let mal = FakeMal::with(&[(1, 9)]);
        let report = reconcile(
            &&mal,
            &[MalUpdate {
                allow_decrease: true,
                ..up(1, 5, 100)
            }],
        );
        assert_eq!(report.entries.unwrap(), vec![entry(1, 5)]);
    }

    #[test]
    fn partial_failure_keeps_the_failed_update_queued() {
        let mut mal = FakeMal::with(&[]);
        mal.flaky.insert(2);
        let pending = [up(1, 3, 100), up(2, 4, 100)];
        let report = reconcile(&&mal, &pending);
        assert_eq!(report.acked, vec![up(1, 3, 100)]);
        assert_eq!(report.retry, 1);
        let mut q = MalQueue::default();
        pending.iter().cloned().for_each(|u| q.enqueue(u));
        q.ack(&report.acked);
        assert_eq!(q.pending(), vec![up(2, 4, 100)]);
    }

    #[test]
    fn a_failed_push_skips_the_pull_and_keeps_everything() {
        let mal = FakeMal::with(&[(1, 2)]);
        *mal.push_error.borrow_mut() = Some(MalError::RateLimited {
            retry_after: Some(120),
        });
        let report = reconcile(&&mal, &[up(1, 5, 100)]);
        assert_eq!(
            *mal.calls.borrow(),
            vec!["push"],
            "no pull over an unsent queue"
        );
        assert!(report.acked.is_empty());
        assert!(report.entries.is_none());
    }

    #[test]
    fn unauthorized_refreshes_the_session_once_and_retries() {
        let mal = FakeMal {
            token: "new".into(),
            ..FakeMal::with(&[(1, 2)])
        };
        *mal.valid_token.borrow_mut() = "new".into();
        let refreshed = std::cell::Cell::new(0);
        let report = reconcile_authed(
            "old".into(),
            |t: &str| {
                *mal.valid_token.borrow_mut() = "new".into();
                if t == "new" {
                    FakeMal {
                        token: "new".into(),
                        list: RefCell::new(mal.list.borrow().clone()),
                        ..FakeMal::default()
                    }
                } else {
                    FakeMal {
                        token: "old".into(),
                        valid_token: RefCell::new("new".into()),
                        ..FakeMal::default()
                    }
                }
            },
            || {
                refreshed.set(refreshed.get() + 1);
                Ok("new".into())
            },
            &[up(1, 5, 100)],
        );
        assert_eq!(refreshed.get(), 1);
        assert_eq!(report.error, None);
        assert_eq!(report.applied, 1);
        assert_eq!(report.entries.unwrap(), vec![entry(1, 5)]);
    }

    #[test]
    fn rate_limits_back_off_hard_and_honour_retry_after() {
        let mut s = MalState::default();
        s.record_failure(1000, &MalError::Server(503));
        assert_eq!(s.next_attempt_at, 1000 + 60);
        assert!(!s.due(1030));
        assert!(s.due(1060));
        s.record_failure(1000, &MalError::Server(503));
        assert_eq!(s.next_attempt_at, 1000 + 120);
        let mut r = MalState::default();
        r.record_failure(1000, &MalError::RateLimited { retry_after: None });
        assert_eq!(
            r.next_attempt_at,
            1000 + 480,
            "a 429 starts high on the ladder"
        );
        let mut ra = MalState::default();
        ra.record_failure(
            1000,
            &MalError::RateLimited {
                retry_after: Some(3600),
            },
        );
        assert_eq!(ra.next_attempt_at, 1000 + 3600);
        ra.record_success(5000);
        assert_eq!((ra.fails, ra.next_attempt_at), (0, 0));
        assert_eq!(backoff_secs(40), 6 * 3600, "capped");
    }

    // --- apply (MAL wins after the pull) ------------------------------------

    #[test]
    fn mal_ahead_marks_chapters_read_and_moves_continue_to_the_next() {
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 2);
        let s = [series("A", 1, 6)];
        let r = apply_mal(&mut store, &s, &[entry(1, 4)], &BTreeSet::new(), &mut pages);
        assert_eq!(r.raised, 2);
        assert!(store.get("A/Chapter 4.cbz").unwrap().is_finished());
        assert_eq!(store.last_opened("A"), Some("A/Chapter 5.cbz"));
        let next = store.get("A/Chapter 5.cbz").unwrap();
        assert_eq!((next.current_page, next.total_pages), (0, 10), "page 1");
    }

    #[test]
    fn local_ahead_without_a_pending_entry_loses_to_mal() {
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 5);
        let s = [series("A", 1, 6)];
        let r = apply_mal(&mut store, &s, &[entry(1, 3)], &BTreeSet::new(), &mut pages);
        assert_eq!(r.lowered, 2);
        let next = store.get("A/Chapter 4.cbz").unwrap();
        assert_eq!(next.current_page, 0, "back to page 1 of the next chapter");
        assert!(store.get("A/Chapter 5.cbz").is_none());
        assert!(store.get("A/Chapter 3.cbz").unwrap().is_finished());
        assert_eq!(store.last_opened("A"), Some("A/Chapter 4.cbz"));
    }

    #[test]
    fn local_ahead_with_a_pending_entry_is_left_for_the_push() {
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 5);
        let s = [series("A", 1, 6)];
        let pending = BTreeSet::from([1]);
        let r = apply_mal(&mut store, &s, &[entry(1, 3)], &pending, &mut pages);
        assert!(!r.changed());
        assert!(store.get("A/Chapter 5.cbz").unwrap().is_finished());
    }

    #[test]
    fn page_positions_and_unlisted_series_are_not_mals_to_touch() {
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 3);
        store.update("A/Chapter 4.cbz", 6, 10); // mid-chapter
        finish(&mut store, "B", 2);
        let s = [series("A", 1, 6), series("B", 2, 4)];
        let r = apply_mal(&mut store, &s, &[entry(1, 3)], &BTreeSet::new(), &mut pages);
        assert!(!r.changed(), "already in step");
        assert_eq!(store.get("A/Chapter 4.cbz").unwrap().current_page, 6);
        assert!(
            store.get("B/Chapter 2.cbz").unwrap().is_finished(),
            "B not on MAL"
        );
    }

    #[test]
    fn offline_then_online_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let qpath = dir.path().join(QUEUE_FILE);
        let mal = FakeMal::with(&[(1, 2)]);
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 2);
        let s = [series("A", 1, 8)];

        // Offline: two chapters finished, each queued; the network is down.
        for n in 3..=4 {
            finish(&mut store, "A", n);
            let read = local_chapters_read(&store, &s[0]);
            MalQueue::modify(&qpath, |q| q.enqueue(up(1, read, 100 + n as u64))).unwrap();
        }
        *mal.push_error.borrow_mut() = Some(MalError::Transport("offline".into()));
        let mut state = MalState::default();
        let report = reconcile(&&mal, &MalQueue::load(&qpath).pending());
        state.record_failure(200, report.error.as_ref().unwrap());
        assert_eq!(
            MalQueue::load(&qpath).len(),
            1,
            "coalesced and still queued"
        );
        assert_eq!(mal.list.borrow()[&1], 2);

        // Back online.
        let pending = MalQueue::load(&qpath).pending();
        let report = reconcile(&&mal, &pending);
        MalQueue::modify(&qpath, |q| q.ack(&report.acked)).unwrap();
        let q = MalQueue::load(&qpath);
        let r = apply_mal(
            &mut store,
            &s,
            &report.entries.unwrap(),
            &q.ids(),
            &mut pages,
        );
        state.record_success(300);
        assert!(q.is_empty());
        assert_eq!(mal.list.borrow()[&1], 4);
        assert!(!r.changed(), "local already matches what it pushed");
        assert_eq!(state.last_synced, Some(300));
    }

    #[test]
    fn baseline_offers_existing_reading_without_lowering() {
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 7);
        let s = [series("A", 1, 8), series("B", 2, 3)];
        let ups = baseline_updates(&store, &s, 50);
        assert_eq!(ups, vec![up(1, 7, 50)]);
        assert!(ups.iter().all(|u| !u.allow_decrease));
    }

    #[test]
    fn local_count_is_the_highest_finished_chapter_number() {
        let mut store = ProgressStore::default();
        let s = SeriesChapters {
            series_dir: "A".into(),
            mal_id: 1,
            chapters: vec![
                ("A/c10".into(), 10.0),
                ("A/c10.5".into(), 10.5),
                ("A/c11".into(), 11.0),
            ],
        };
        assert_eq!(local_chapters_read(&store, &s), 0);
        store.update("A/c10.5", 4, 5);
        assert_eq!(
            local_chapters_read(&store, &s),
            10,
            "10.5 counts as 10 on MAL"
        );
    }

    #[test]
    fn completed_on_mal_reads_everything_and_opens_at_the_last_chapter() {
        let mut store = ProgressStore::default();
        let s = [series("A", 1, 4)];
        let done = MalEntry {
            status: "completed".into(),
            ..entry(1, 3) // MAL's count and the files can disagree
        };
        let r = apply_mal(&mut store, &s, &[done], &BTreeSet::new(), &mut pages);
        assert_eq!(r.raised, 4);
        assert_eq!(store.last_opened("A"), Some("A/Chapter 4.cbz"));
    }

    #[test]
    fn continue_never_sits_behind_mal_but_keeps_a_newer_page_past_it() {
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 12);
        // Synced position from another device is back in chapter 9.
        store.set_last_opened("A", "A/Chapter 9.cbz");
        let s = [series("A", 1, 15)];
        apply_mal(
            &mut store,
            &s,
            &[entry(1, 12)],
            &BTreeSet::new(),
            &mut pages,
        );
        assert_eq!(store.last_opened("A"), Some("A/Chapter 13.cbz"));
        assert_eq!(store.get("A/Chapter 13.cbz").unwrap().current_page, 0);

        // A position already inside chapter 13 (page 7) is left exactly as is.
        let mut store = ProgressStore::default();
        finish(&mut store, "A", 12);
        store.update("A/Chapter 13.cbz", 6, 20);
        store.set_last_opened("A", "A/Chapter 13.cbz");
        let r = apply_mal(
            &mut store,
            &s,
            &[entry(1, 12)],
            &BTreeSet::new(),
            &mut pages,
        );
        assert!(!r.changed());
        assert_eq!(store.get("A/Chapter 13.cbz").unwrap().current_page, 6);
    }

    #[test]
    fn decimal_chapters_map_by_number_not_position() {
        let mut store = ProgressStore::default();
        let s = [SeriesChapters {
            series_dir: "A".into(),
            mal_id: 1,
            chapters: vec![
                ("A/Chapter 9.cbz".into(), 9.0),
                ("A/Chapter 10.cbz".into(), 10.0),
                ("A/Chapter 10.5.cbz".into(), 10.5),
                ("A/Chapter 11.cbz".into(), 11.0),
            ],
        }];
        apply_mal(
            &mut store,
            &s,
            &[entry(1, 10)],
            &BTreeSet::new(),
            &mut pages,
        );
        assert!(store.get("A/Chapter 10.cbz").unwrap().is_finished());
        assert!(store
            .get("A/Chapter 10.5.cbz")
            .is_some_and(|p| !p.is_finished()));
        assert_eq!(store.last_opened("A"), Some("A/Chapter 10.5.cbz"));
    }

    #[test]
    fn matches_ride_along_with_the_pull() {
        let body = r#"{"linked":true,"entries":[],"matches":[
            {"series":"Goodnight Punpun","mal_id":4632,"source":"user"},
            {"series":"Odd","mal_id":null,"source":"user"},
            {"series":"Berserk","mal_id":2,"source":"auto"},
            {"series":"","mal_id":3}]}"#;
        let m = parse_matches(body);
        assert_eq!(m.len(), 3);
        assert_eq!((m[0].mal_id, m[0].user), (Some(4632), true));
        assert_eq!(m[1].mal_id, None);
        assert!(!m[2].user);
        assert!(
            parse_matches(r#"{"entries":[]}"#).is_empty(),
            "older site: none"
        );
    }

    // --- the 50% rule -----------------------------------------------------------

    fn rp(current_page: usize, total_pages: usize) -> ReadingProgress {
        ReadingProgress {
            current_page,
            total_pages,
            last_read_at: 0,
        }
    }

    #[test]
    fn opening_and_closing_at_page_1_of_20_queues_nothing() {
        let mut store = ProgressStore::default();
        let s = series("A", 1, 20);
        let before = store.get("A/Chapter 1.cbz");
        store.update("A/Chapter 1.cbz", 0, 20);
        let after = store.get("A/Chapter 1.cbz");
        assert!(!crossed_threshold(before.as_ref(), after.as_ref()));
        assert_eq!(update_for(&store, &s, None, 1, false), None);
    }

    #[test]
    fn ten_of_twenty_pages_queues_it() {
        let mut store = ProgressStore::default();
        let s = series("A", 1, 20);
        store.update("A/Chapter 1.cbz", 8, 20); // 9 of 20 viewed
        assert!(!counts_as_read(&store.get("A/Chapter 1.cbz").unwrap()));
        let before = store.get("A/Chapter 1.cbz");
        store.update("A/Chapter 1.cbz", 9, 20); // 10 of 20
        let after = store.get("A/Chapter 1.cbz");
        assert!(crossed_threshold(before.as_ref(), after.as_ref()));
        assert_eq!(update_for(&store, &s, None, 1, false), Some(up(1, 1, 1)));
        // Re-reading a chapter that already counted is not a new crossing.
        assert!(!crossed_threshold(after.as_ref(), Some(&rp(19, 20))));
    }

    #[test]
    fn a_mistaken_jump_far_ahead_does_not_raise_mal() {
        let mut store = ProgressStore::default();
        let s = series("A", 1, 40);
        finish(&mut store, "A", 5);
        store.update("A/Chapter 40.cbz", 1, 20); // 2 pages of chapter 40
        assert_eq!(local_chapters_read(&store, &s), 5);
        assert_eq!(
            update_for(&store, &s, None, 1, false)
                .unwrap()
                .chapters_read,
            5
        );
        // …and the push of 5 can't lower a MAL that's at 5 or more anyway.
        let mal = FakeMal::with(&[(1, 5)]);
        reconcile(&&mal, &[update_for(&store, &s, None, 1, false).unwrap()]);
        assert_eq!(mal.list.borrow()[&1], 5);
    }

    #[test]
    fn the_last_chapter_past_half_sets_completed() {
        let mut store = ProgressStore::default();
        let s = series("A", 1, 3);
        finish(&mut store, "A", 2);
        assert_eq!(
            update_for(&store, &s, Some(3), 1, false).unwrap().status,
            None
        );
        store.update("A/Chapter 3.cbz", 4, 10); // 5 of 10: exactly half
        let u = update_for(&store, &s, Some(3), 1, false).unwrap();
        assert_eq!(u.chapters_read, 3);
        assert_eq!(u.status.as_deref(), Some("completed"));
        // Under half of the last chapter is not completion.
        let mut early = ProgressStore::default();
        finish(&mut early, "A", 2);
        early.update("A/Chapter 3.cbz", 3, 10);
        assert_eq!(
            update_for(&early, &s, Some(3), 1, false).unwrap().status,
            None
        );
    }

    #[test]
    fn an_explicit_unread_queues_even_down_to_zero() {
        let store = ProgressStore::default();
        let u = update_for(&store, &series("A", 1, 3), None, 9, true).unwrap();
        assert_eq!((u.chapters_read, u.allow_decrease), (0, true));
    }

    // --- wire format ---------------------------------------------------------

    #[test]
    fn parses_the_site_responses() {
        let push = r#"{"results":[{"mal_id":1,"outcome":"applied"},{"mal_id":2,"outcome":"kept"},{"mal_id":3,"outcome":"failed","retryable":false},{"mal_id":4,"outcome":"failed"}]}"#;
        let r = parse_push(push).unwrap();
        assert_eq!(r[0].outcome, PushOutcome::Applied);
        assert_eq!(r[1].outcome, PushOutcome::Kept);
        assert_eq!(r[2].outcome, PushOutcome::Failed { retryable: false });
        assert_eq!(r[3].outcome, PushOutcome::Failed { retryable: true });
        let pull = r#"{"linked":true,"entries":[{"mal_id":2,"title":"Berserk","chapters_read":120,"status":"reading","score":10},{"mal_id":0}]}"#;
        let e = parse_pull(pull).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].chapters_read, 120);
        assert_eq!(parse_pull(r#"{"linked":false}"#), Err(MalError::NotLinked));
        assert_eq!(
            push_body(&[up(1, 2, 3)]),
            json!({"updates":[{"mal_id":1,"chapters_read":2,"at":3,"allow_decrease":false}]})
        );
    }

    #[test]
    fn statuses_map_to_what_the_caller_does_next() {
        assert_eq!(status_error(401, None, ""), MalError::Unauthorized);
        assert_eq!(status_error(409, None, ""), MalError::NotLinked);
        assert_eq!(
            status_error(429, Some("90"), ""),
            MalError::RateLimited {
                retry_after: Some(90)
            }
        );
        assert_eq!(status_error(502, None, ""), MalError::Server(502));
        assert!(matches!(
            status_error(400, None, "bad"),
            MalError::Transport(_)
        ));
    }
}
