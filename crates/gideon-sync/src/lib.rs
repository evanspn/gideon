//! Cross-platform reading-progress sync.
//!
//! Reconciles gideon's local [`gideon_core::ProgressStore`] with a remote
//! backend (Supabase — see `docs/SYNC.md` and
//! `supabase/migrations/0001_reading_progress.sql`) using **furthest-page-wins**:
//! a chapter's page only ever advances, never rewinds, no matter which device
//! synced last. The reconcile rules are pure and the network lives behind the
//! [`ProgressTransport`] trait, so the conflict behaviour is fully unit-tested
//! without a live backend; the real HTTP transport drops in once the project
//! is provisioned.
//!
//! Offline-first: the local store stays authoritative. A sync pulls remote
//! rows and merges them in (never lowering a page), then pushes the chapters
//! the device is ahead on. A failure leaves the local store untouched.

use std::collections::{BTreeMap, BTreeSet};

use gideon_core::{BookPlace, BookPlaces, ProgressStore};
use serde::{Deserialize, Serialize};

pub mod account;
pub mod mal;
pub mod mal_shelf;
pub mod supabase;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sync transport error: {0}")]
    Transport(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A remote progress row (one per user + chapter), as returned by a pull.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteProgress {
    pub chapter_key: String,
    pub current_page: usize,
    pub total_pages: usize,
    /// Server timestamp (RFC3339). Used **only** to advance the pull cursor,
    /// never to decide conflicts — clock skew between devices isn't trusted.
    pub updated_at: String,
}

/// A change to push: the arguments to the `upsert_progress` RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressUpdate {
    pub chapter_key: String,
    pub current_page: usize,
    pub total_pages: usize,
}

/// A remote book place (one per user + book), as returned by a pull.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBookPlace {
    /// The book's path under Books/, the key the device reads by.
    pub book_key: String,
    pub chapter: usize,
    pub block: usize,
    pub line: usize,
    pub chapters: usize,
    pub title: Option<String>,
    pub author: Option<String>,
    /// Server timestamp; the pull cursor only, never a conflict rule.
    pub updated_at: String,
}

/// A place to push: the arguments to the `upsert_book_place` RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookPlaceUpdate {
    pub book_key: String,
    pub chapter: usize,
    pub block: usize,
    pub line: usize,
    pub chapters: usize,
    pub title: Option<String>,
    pub author: Option<String>,
}

impl BookPlaceUpdate {
    fn place(&self) -> (usize, usize, usize) {
        (self.chapter, self.block, self.line)
    }
}

/// The network boundary for book places, beside [`ProgressTransport`].
pub trait BookPlaceTransport {
    /// Rows updated since `cursor`, or all of the user's rows when `None`.
    fn pull_places(&self, cursor: Option<&str>) -> Result<Vec<RemoteBookPlace>>;
    /// Upsert a batch through the furthest-place-wins RPC.
    fn push_places(&self, updates: &[BookPlaceUpdate]) -> Result<()>;
}

/// The network boundary. The real implementation talks to Supabase
/// (PostgREST `select` for pull, the `upsert_progress` RPC for push) with the
/// user's JWT; tests use a fake.
pub trait ProgressTransport {
    /// Rows updated since `cursor` (the server timestamp of the newest row
    /// seen so far), or all of the user's rows when `None`.
    fn pull(&self, cursor: Option<&str>) -> Result<Vec<RemoteProgress>>;
    /// Upsert a batch through the furthest-page-wins RPC.
    fn push(&self, updates: &[ProgressUpdate]) -> Result<()>;
}

/// Persisted sync bookkeeping (stored next to the progress store): the pull
/// cursor and, per chapter, the page the server is known to already have — so
/// freshly-pulled rows aren't pushed straight back and the device only pushes
/// where it's genuinely ahead.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub server_pages: BTreeMap<String, usize>,
    /// Chapter keys whose page-URL list has already been published to
    /// `chapter_pages` (so the device doesn't re-resolve and re-upload them
    /// every sweep). Reset with the rest of the state on account switch /
    /// sign-out, so re-signing re-publishes into the (possibly new) account.
    #[serde(default)]
    pub published_pages: BTreeSet<String>,
    /// The book-places pull cursor, and per book the place the server is
    /// known to hold, so a device pushes only where it is further on.
    #[serde(default)]
    pub book_cursor: Option<String>,
    #[serde(default)]
    pub server_places: BTreeMap<String, (usize, usize, usize)>,
}

/// What a [`Syncer::sync`] did, for logging/UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncOutcome {
    pub pulled: usize,
    pub merged: usize,
    pub pushed: usize,
}

/// Merge remote rows into `local` with furthest-page-wins, advancing the pull
/// cursor and recording what the server already has. Returns how many local
/// chapters actually changed. A remote row never lowers a local page; a row's
/// `total_pages` (a re-scan may change it) is taken as-is. Only writes the
/// local store when something actually changes, so a no-op merge doesn't churn
/// `last_read_at` / "continue reading" order.
pub fn merge_remote(
    local: &mut ProgressStore,
    remote: &[RemoteProgress],
    state: &mut SyncState,
) -> usize {
    let mut changed = 0;
    for r in remote {
        let existing = local.get(&r.chapter_key);
        let merged_page = existing.map_or(r.current_page, |l| l.current_page.max(r.current_page));
        let needs_write = existing
            .is_none_or(|l| l.current_page != merged_page || l.total_pages != r.total_pages);
        if needs_write {
            local.update(&r.chapter_key, merged_page, r.total_pages);
            changed += 1;
        }
        // Latest wins for WHERE you are: if this row was saved after the
        // chapter this device last had open in the series, the other device
        // is where reading continued — so "continue" follows it (the page
        // inside the chapter is furthest-page-wins, above). MAL sync runs
        // after this and keeps it from sitting behind MAL's chapter count.
        if let Some(remote_at) = rfc3339_to_unix(&r.updated_at) {
            let series = r.chapter_key.split('/').next().unwrap_or(&r.chapter_key);
            let local_at = local
                .last_opened(series)
                .and_then(|k| local.get(k))
                .map_or(0, |p| p.last_read_at);
            if remote_at > local_at && local.last_opened(series) != Some(r.chapter_key.as_str()) {
                local.set_last_opened(series, &r.chapter_key);
                changed += 1;
            }
        }
        // The server is known to have at least the remote page for this key.
        let known = state.server_pages.entry(r.chapter_key.clone()).or_insert(0);
        *known = (*known).max(r.current_page);
        // Advance the cursor to the newest server timestamp seen.
        if state
            .cursor
            .as_deref()
            .is_none_or(|c| r.updated_at.as_str() > c)
        {
            state.cursor = Some(r.updated_at.clone());
        }
    }
    changed
}

/// Unix seconds for an RFC 3339 timestamp as PostgREST writes them
/// (`2026-12-06T10:15:30.123456+00:00`, or `Z`); `None` if it doesn't parse.
pub fn rfc3339_to_unix(ts: &str) -> Option<u64> {
    let b = ts.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Offset: after optional fractional seconds.
    let rest = &ts[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest.as_bytes().first() {
        None | Some(b'Z') | Some(b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let hh = rest.get(1..3)?.parse::<i64>().ok()?;
            let mm = rest
                .get(4..6)
                .and_then(|m| m.parse::<i64>().ok())
                .unwrap_or(0);
            let secs = hh * 3600 + mm * 60;
            if *sign == b'+' {
                secs
            } else {
                -secs
            }
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let t = days * 86_400 + h * 3600 + mi * 60 + s - offset;
    u64::try_from(t).ok()
}

/// The local chapters the device is ahead on (page beyond what the server is
/// known to have) — the batch to push.
pub fn pending_pushes(local: &ProgressStore, state: &SyncState) -> Vec<ProgressUpdate> {
    let mut out: Vec<ProgressUpdate> = local
        .entries()
        .filter(|(k, p)| {
            state
                .server_pages
                .get(*k)
                .is_none_or(|&s| p.current_page > s)
        })
        .map(|(k, p)| ProgressUpdate {
            chapter_key: k.to_string(),
            current_page: p.current_page,
            total_pages: p.total_pages,
        })
        .collect();
    // Deterministic order (HashMap iteration isn't) — nicer for batching/tests.
    out.sort_by(|a, b| a.chapter_key.cmp(&b.chapter_key));
    out
}

/// Merge remote book places into `local` with furthest-place-wins: a
/// remote place further into the book (chapter, then paragraph, then line)
/// replaces the local one; one behind is ignored, and the device pushes
/// its own back. Books the device does not have are recorded too, so the
/// place is there the day the file arrives. Returns how many local places
/// changed. `now` stamps a merged place for the Today ordering.
pub fn merge_remote_places(
    local: &mut BookPlaces,
    remote: &[RemoteBookPlace],
    state: &mut SyncState,
    now: u64,
) -> usize {
    let mut changed = 0;
    for r in remote {
        let theirs = (r.chapter, r.block, r.line);
        let ahead = local
            .get(&r.book_key)
            .is_none_or(|mine| theirs > mine.place());
        if ahead {
            let chapters = match local.get(&r.book_key) {
                Some(mine) if r.chapters == 0 => mine.chapters,
                _ => r.chapters,
            };
            let mine = local.get(&r.book_key).unwrap_or_default();
            local.set(
                &r.book_key,
                BookPlace {
                    chapter: r.chapter,
                    block: r.block,
                    line: r.line,
                    chapters,
                    updated_at: now,
                    // Finishing is this device's record; the server has no
                    // column for it, so a pulled place keeps it.
                    finished_at: mine.finished_at,
                    keep: mine.keep,
                },
            );
            changed += 1;
        }
        let known = state
            .server_places
            .entry(r.book_key.clone())
            .or_insert((0, 0, 0));
        *known = (*known).max(theirs);
        if state
            .book_cursor
            .as_deref()
            .is_none_or(|c| r.updated_at.as_str() > c)
        {
            state.book_cursor = Some(r.updated_at.clone());
        }
    }
    changed
}

/// The books the device is further into than the server is known to be —
/// the batch to push. `names` supplies each book's title and author by key
/// (from the shelf scan) so the dashboard can name it; a book no longer on
/// the shelf is still pushed, nameless.
pub fn pending_place_pushes(
    local: &BookPlaces,
    names: &BTreeMap<String, (String, Option<String>)>,
    state: &SyncState,
) -> Vec<BookPlaceUpdate> {
    local
        .places
        .iter()
        .filter(|(k, p)| state.server_places.get(*k).is_none_or(|&s| p.place() > s))
        .map(|(k, p)| {
            let (title, author) = names
                .get(k)
                .map(|(t, a)| (Some(t.clone()), a.clone()))
                .unwrap_or((None, None));
            BookPlaceUpdate {
                book_key: k.clone(),
                chapter: p.chapter,
                block: p.block,
                line: p.line,
                chapters: p.chapters,
                title,
                author,
            }
        })
        .collect()
}

/// Orchestrates one reconcile against a [`ProgressTransport`].
pub struct Syncer<T> {
    transport: T,
}

impl<T> Syncer<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }
}

impl<T: ProgressTransport> Syncer<T> {
    /// Pull → merge (furthest-wins) → push the chapters we're ahead on. The
    /// local store and `state` are only mutated on success of each step; a
    /// transport error leaves the local store consistent (offline-first: the
    /// caller keeps reading from the unchanged local store).
    pub fn sync(&self, local: &mut ProgressStore, state: &mut SyncState) -> Result<SyncOutcome> {
        let remote = self.transport.pull(state.cursor.as_deref())?;
        let merged = merge_remote(local, &remote, state);

        let pending = pending_pushes(local, state);
        if !pending.is_empty() {
            self.transport.push(&pending)?;
            for u in &pending {
                // The server now has this page; don't push it again next time.
                state
                    .server_pages
                    .insert(u.chapter_key.clone(), u.current_page);
            }
        }
        Ok(SyncOutcome {
            pulled: remote.len(),
            merged,
            pushed: pending.len(),
        })
    }
}

impl<T: BookPlaceTransport> Syncer<T> {
    /// Pull → merge (furthest-place-wins) → push the books we're further
    /// into, with the same offline-first promises as [`Syncer::sync`].
    pub fn sync_places(
        &self,
        local: &mut BookPlaces,
        names: &BTreeMap<String, (String, Option<String>)>,
        state: &mut SyncState,
        now: u64,
    ) -> Result<SyncOutcome> {
        let remote = self.transport.pull_places(state.book_cursor.as_deref())?;
        let merged = merge_remote_places(local, &remote, state, now);
        let pending = pending_place_pushes(local, names, state);
        if !pending.is_empty() {
            self.transport.push_places(&pending)?;
            for u in &pending {
                state.server_places.insert(u.book_key.clone(), u.place());
            }
        }
        Ok(SyncOutcome {
            pulled: remote.len(),
            merged,
            pushed: pending.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc3339_timestamps_parse_with_fraction_and_offset() {
        assert_eq!(rfc3339_to_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            rfc3339_to_unix("2026-12-06T10:15:30.123456+00:00"),
            Some(1_796_552_130)
        );
        assert_eq!(
            rfc3339_to_unix("2026-12-06T12:15:30+02:00"),
            Some(1_796_552_130)
        );
        assert_eq!(rfc3339_to_unix("t1"), None);
    }

    #[test]
    fn continue_follows_the_device_that_read_last() {
        let mut local = ProgressStore::default();
        local.update("A/Chapter 3.cbz", 5, 20); // stamped "now" on this device
        local.set_last_opened("A", "A/Chapter 3.cbz");
        let mut state = SyncState::default();
        // Another device read chapter 4 later than that.
        let later = RemoteProgress {
            chapter_key: "A/Chapter 4.cbz".into(),
            current_page: 7,
            total_pages: 20,
            updated_at: "2999-01-01T00:00:00+00:00".into(),
        };
        merge_remote(&mut local, &[later], &mut state);
        assert_eq!(local.last_opened("A"), Some("A/Chapter 4.cbz"));
        assert_eq!(
            local.get("A/Chapter 4.cbz").unwrap().current_page,
            7,
            "same page"
        );
        // An older row elsewhere in the series doesn't steal it back.
        let older = RemoteProgress {
            chapter_key: "A/Chapter 2.cbz".into(),
            current_page: 19,
            total_pages: 20,
            updated_at: "2001-01-01T00:00:00+00:00".into(),
        };
        merge_remote(&mut local, &[older], &mut state);
        assert_eq!(local.last_opened("A"), Some("A/Chapter 4.cbz"));
    }

    use super::*;
    use std::cell::RefCell;

    /// Scripted transport: `pull` returns the queued rows once; `push` records
    /// every batch it's handed.
    struct FakeTransport {
        to_pull: RefCell<Vec<RemoteProgress>>,
        pushed: RefCell<Vec<ProgressUpdate>>,
    }
    impl FakeTransport {
        fn new(pull: Vec<RemoteProgress>) -> Self {
            Self {
                to_pull: RefCell::new(pull),
                pushed: RefCell::new(Vec::new()),
            }
        }
    }
    impl ProgressTransport for FakeTransport {
        fn pull(&self, _cursor: Option<&str>) -> Result<Vec<RemoteProgress>> {
            Ok(std::mem::take(&mut *self.to_pull.borrow_mut()))
        }
        fn push(&self, updates: &[ProgressUpdate]) -> Result<()> {
            self.pushed.borrow_mut().extend_from_slice(updates);
            Ok(())
        }
    }

    fn remote(key: &str, page: usize, total: usize, at: &str) -> RemoteProgress {
        RemoteProgress {
            chapter_key: key.into(),
            current_page: page,
            total_pages: total,
            updated_at: at.into(),
        }
    }

    struct FakePlaces {
        to_pull: RefCell<Vec<RemoteBookPlace>>,
        pushed: RefCell<Vec<BookPlaceUpdate>>,
    }
    impl BookPlaceTransport for FakePlaces {
        fn pull_places(&self, _cursor: Option<&str>) -> Result<Vec<RemoteBookPlace>> {
            Ok(std::mem::take(&mut *self.to_pull.borrow_mut()))
        }
        fn push_places(&self, updates: &[BookPlaceUpdate]) -> Result<()> {
            self.pushed.borrow_mut().extend_from_slice(updates);
            Ok(())
        }
    }

    fn remote_place(key: &str, place: (usize, usize, usize), at: &str) -> RemoteBookPlace {
        RemoteBookPlace {
            book_key: key.into(),
            chapter: place.0,
            block: place.1,
            line: place.2,
            chapters: 20,
            title: Some("Slaughterhouse-Five".into()),
            author: None,
            updated_at: at.into(),
        }
    }

    fn local_place(place: (usize, usize, usize)) -> BookPlace {
        BookPlace {
            chapter: place.0,
            block: place.1,
            line: place.2,
            chapters: 20,
            updated_at: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_book_place_never_rewinds_and_the_further_side_is_pushed() {
        let mut local = BookPlaces::default();
        local.set("kv/sh5.epub", local_place((3, 10, 0)));
        local.set("kv/cats.epub", local_place((0, 2, 1)));
        let mut state = SyncState::default();
        let names = BTreeMap::from([(
            "kv/sh5.epub".to_string(),
            (
                "Slaughterhouse-Five".to_string(),
                Some("Kurt Vonnegut".to_string()),
            ),
        )]);
        let syncer = Syncer::new(FakePlaces {
            to_pull: RefCell::new(vec![
                // Behind on one book: ignored, and ours goes up.
                remote_place("kv/sh5.epub", (3, 4, 0), "t1"),
                // Same chapter, later paragraph on another: taken.
                remote_place("kv/cats.epub", (0, 7, 2), "t2"),
                // A book this device has never seen: recorded for later.
                remote_place("kv/sirens.epub", (1, 0, 0), "t3"),
            ]),
            pushed: RefCell::new(Vec::new()),
        });
        let out = syncer
            .sync_places(&mut local, &names, &mut state, 99)
            .unwrap();
        assert_eq!(
            local.get("kv/sh5.epub").unwrap().place(),
            (3, 10, 0),
            "never rewinds"
        );
        assert_eq!(local.get("kv/cats.epub").unwrap().place(), (0, 7, 2));
        assert_eq!(local.get("kv/cats.epub").unwrap().updated_at, 99);
        assert_eq!(local.get("kv/sirens.epub").unwrap().place(), (1, 0, 0));
        assert_eq!((out.pulled, out.merged, out.pushed), (3, 2, 1));
        let pushed = syncer.transport.pushed.borrow();
        assert_eq!(pushed.len(), 1, "only the book we are further into");
        assert_eq!(pushed[0].book_key, "kv/sh5.epub");
        assert_eq!(pushed[0].title.as_deref(), Some("Slaughterhouse-Five"));
        assert_eq!(pushed[0].author.as_deref(), Some("Kurt Vonnegut"));
        assert_eq!(state.book_cursor.as_deref(), Some("t3"));
        drop(pushed);

        // Idempotent: nothing moved, nothing goes up.
        let out = syncer
            .sync_places(&mut local, &names, &mut state, 100)
            .unwrap();
        assert_eq!(out.pushed, 0);
        // Read on: only the delta.
        local.set("kv/sh5.epub", local_place((4, 0, 0)));
        let out = syncer
            .sync_places(&mut local, &names, &mut state, 101)
            .unwrap();
        assert_eq!(out.pushed, 1);
        assert_eq!(syncer.transport.pushed.borrow().last().unwrap().chapter, 4);
    }

    #[test]
    fn a_pulled_place_is_not_pushed_straight_back() {
        let mut local = BookPlaces::default();
        let mut state = SyncState::default();
        merge_remote_places(
            &mut local,
            &[remote_place("kv/sh5.epub", (2, 0, 0), "t1")],
            &mut state,
            5,
        );
        assert!(pending_place_pushes(&local, &BTreeMap::new(), &state).is_empty());
    }

    #[test]
    fn remote_ahead_advances_local() {
        let mut local = ProgressStore::default();
        local.update("a", 2, 20);
        let mut state = SyncState::default();
        merge_remote(&mut local, &[remote("a", 5, 20, "t1")], &mut state);
        assert_eq!(
            local.get("a").unwrap().current_page,
            5,
            "advances to the remote page"
        );
    }

    #[test]
    fn remote_behind_never_rewinds_and_is_pushed_back() {
        let mut local = ProgressStore::default();
        local.update("a", 9, 20);
        let mut state = SyncState::default();
        merge_remote(&mut local, &[remote("a", 3, 20, "t1")], &mut state);
        assert_eq!(
            local.get("a").unwrap().current_page,
            9,
            "a behind remote never rewinds us"
        );
        // We're ahead of the server (it had 3), so 'a' is pending to push.
        let pending = pending_pushes(&local, &state);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].current_page, 9);
    }

    #[test]
    fn freshly_pulled_rows_are_not_pushed_back() {
        let mut local = ProgressStore::default();
        let mut state = SyncState::default();
        // A brand-new remote chapter we didn't have locally.
        merge_remote(&mut local, &[remote("b", 4, 30, "t2")], &mut state);
        assert_eq!(local.get("b").unwrap().current_page, 4);
        assert!(
            pending_pushes(&local, &state).is_empty(),
            "a row we just pulled must not be pushed straight back"
        );
    }

    #[test]
    fn cursor_advances_to_newest_timestamp() {
        let mut local = ProgressStore::default();
        let mut state = SyncState::default();
        merge_remote(
            &mut local,
            &[
                remote("a", 1, 10, "2026-01-01"),
                remote("b", 1, 10, "2026-03-09"),
            ],
            &mut state,
        );
        assert_eq!(state.cursor.as_deref(), Some("2026-03-09"));
    }

    #[test]
    fn full_sync_pushes_local_then_is_idempotent() {
        let mut local = ProgressStore::default();
        local.update("a", 7, 20); // device is ahead, nothing remote yet
        let mut state = SyncState::default();

        let syncer = Syncer::new(FakeTransport::new(vec![]));
        let out = syncer.sync(&mut local, &mut state).unwrap();
        assert_eq!(out.pushed, 1, "the ahead chapter is pushed once");
        assert_eq!(syncer.transport.pushed.borrow().len(), 1);

        // Nothing changed locally: a second sync pushes nothing.
        let out2 = syncer.sync(&mut local, &mut state).unwrap();
        assert_eq!(out2.pushed, 0, "no re-push when nothing advanced");

        // Read further, then sync: only the delta goes up.
        local.update("a", 12, 20);
        let out3 = syncer.sync(&mut local, &mut state).unwrap();
        assert_eq!(out3.pushed, 1);
        assert_eq!(
            syncer
                .transport
                .pushed
                .borrow()
                .last()
                .unwrap()
                .current_page,
            12
        );
    }

    #[test]
    fn sync_merges_pull_and_push_together() {
        let mut local = ProgressStore::default();
        local.update("mine", 8, 40); // ahead locally
        local.update("shared", 2, 20); // behind remote
        let mut state = SyncState::default();

        let syncer = Syncer::new(FakeTransport::new(vec![
            remote("shared", 15, 20, "t1"), // remote ahead → should win
            remote("theirs", 3, 10, "t2"),  // new from another device
        ]));
        let out = syncer.sync(&mut local, &mut state).unwrap();

        assert_eq!(
            local.get("shared").unwrap().current_page,
            15,
            "remote-ahead wins"
        );
        assert_eq!(
            local.get("theirs").unwrap().current_page,
            3,
            "new remote chapter pulled in"
        );
        assert_eq!(
            local.get("mine").unwrap().current_page,
            8,
            "local untouched"
        );
        // Only 'mine' (ahead of the server) is pushed.
        let pushed = syncer.transport.pushed.borrow();
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].chapter_key, "mine");
        assert_eq!(out.pulled, 2);
    }
}
