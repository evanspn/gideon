//! Keep the reader's MyAnimeList list current with what they read in gideon.
//!
//! The web dashboard has done this for manga since the MAL connection
//! existed, but only in the browser that connected and only while it was
//! open. The connection now also lives with the account (`mal_connections`,
//! migration 0008), so a signed-in gideon app can run the same sync itself.
//!
//! What is read comes from the account, not this device alone: every
//! `reading_progress` row (manga chapters) and every `book_places` row (EPUB
//! books), so reading on the Kobo counts too once it has synced.
//!
//! Safety rules, the same as the web sync (`web/app.js`, runKoboToMalSync):
//! * Only write an entry whose normalized title matches MAL's EXACTLY. A fuzzy
//!   write could scribble on a stranger series in the reader's real list,
//!   which is the one failure nothing here can undo.
//! * Never move MAL backwards: the count written is the larger of what gideon
//!   knows and what MAL already has (furthest wins, as everywhere in gideon).
//! * A 429 stops the run at once; the caller backs off (see
//!   [`backoff_secs`]). One retry for a 5xx, then stop.
//!
//! Manga write `num_chapters_read`: the number of chapters read to their last
//! page. Manga match MAL's main title only, exactly as the web does.
//!
//! Light novels write `num_volumes_read`, and only ever extend MAL's count
//! through volumes finished in order: with MAL at 6 and volumes 7 and 8
//! finished, 8 is written; with MAL at 0 and only volume 8 finished, nothing
//! is (that would claim volumes 1–7). A book counts as finished when this
//! device saw its last page, or when the synced place is inside its last
//! chapter past the chapter's start (a jump to the last chapter from the
//! contents lands on its start and does not count). A title with no clear
//! volume number ("Part 1 Volume 1" — MAL counts across parts — or "Volume
//! 8.5") is skipped, never guessed. A novel matches MAL's main or English
//! title, and only when exactly one light novel does.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{RemoteBookPlace, RemoteProgress};

/// The account copy of the MAL connection (one `mal_connections` row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MalConnection {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds. A later expiry is a newer token pair.
    pub expires_at: i64,
    #[serde(default)]
    pub username: Option<String>,
}

/// What the account holds for MAL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MalRow {
    /// Never connected (or connected only on a web browser that has not
    /// opened the dashboard since this shipped).
    Missing,
    /// The user pressed Disconnect.
    Disconnected,
    Connected(MalConnection),
}

/// Parse a `mal_connections` select (with `disconnected_at`).
pub fn parse_mal_rows(body: &str) -> Result<MalRow, serde_json::Error> {
    #[derive(Deserialize)]
    struct Row {
        access_token: Option<String>,
        refresh_token: Option<String>,
        expires_at: Option<i64>,
        username: Option<String>,
        disconnected_at: Option<String>,
    }
    let rows: Vec<Row> = serde_json::from_str(body)?;
    let Some(r) = rows.into_iter().next() else {
        return Ok(MalRow::Missing);
    };
    Ok(match (r.disconnected_at, r.access_token, r.refresh_token) {
        (None, Some(access_token), Some(refresh_token)) => MalRow::Connected(MalConnection {
            access_token,
            refresh_token,
            expires_at: r.expires_at.unwrap_or(0),
            username: r.username,
        }),
        _ => MalRow::Disconnected,
    })
}

impl MalConnection {
    /// Whether the access token is still good for a sync run (five minutes
    /// of margin, like the web).
    pub fn is_fresh(&self, now: u64) -> bool {
        self.expires_at - 300 > now as i64
    }
}

/// A failed MAL call: the HTTP status when MAL (or the proxy) answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MalError {
    pub status: Option<u16>,
    pub message: String,
}

impl MalError {
    /// MAL rejected the refresh token itself (`invalid_grant`). A 401 or
    /// `invalid_client` is the app's credentials, not the reader's
    /// connection, and must not end the connection.
    pub fn is_dead_grant(&self) -> bool {
        self.status == Some(400) && self.message.contains("invalid_grant")
    }
}

impl std::fmt::Display for MalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(s) => write!(f, "MyAnimeList HTTP {s}: {}", self.message),
            None => write!(f, "MyAnimeList unreachable: {}", self.message),
        }
    }
}

/// A list entry's current state on MAL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListStatus {
    pub status: Option<String>,
    pub chapters_read: u32,
    pub volumes_read: u32,
}

/// A MAL search result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MalNode {
    pub id: u64,
    pub title: String,
    pub title_en: Option<String>,
    pub synonyms: Vec<String>,
    /// "First Last" for each credited author.
    pub authors: Vec<String>,
    pub media_type: String,
    pub num_chapters: u32,
    pub num_volumes: u32,
}

impl MalNode {
    fn is_novel(&self) -> bool {
        matches!(self.media_type.as_str(), "light_novel" | "novel")
    }

    /// Exact match (see [`title_key`]) on any of MAL's titles for the
    /// entry: main, English or a synonym. A library folder or EPUB is
    /// usually named in English while MAL's main title is romaji
    /// ("Goodnight Punpun" is "Oyasumi Punpun").
    fn matches(&self, wanted: &str) -> bool {
        std::iter::once(self.title.as_str())
            .chain(self.title_en.as_deref())
            .chain(self.synonyms.iter().map(String::as_str))
            .any(|t| !t.is_empty() && title_key(t) == wanted)
    }

    fn is_serialized(&self) -> bool {
        matches!(
            self.media_type.as_str(),
            "manga" | "manhwa" | "manhua" | "oel" | "doujinshi"
        )
    }

    /// How many words of an "(Author)" note name one of this entry's authors.
    fn author_hits(&self, hint_words: &[String]) -> usize {
        let names: Vec<String> = self
            .authors
            .iter()
            .flat_map(|a| {
                norm_title(a)
                    .split(' ')
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect();
        hint_words.iter().filter(|w| names.contains(w)).count()
    }
}

/// The comparable core of a title — the web's `titleKey`: case, accents,
/// punctuation, spacing and a leading "The" don't count, so "Corpse Party:
/// BloodCovered" = "Corpse Party - Blood Covered" and "Ranma ½" = "Ranma
/// 1_2".
pub fn title_key(s: &str) -> String {
    let folded: String = s
        .chars()
        .map(|c| match c {
            'à'..='å' | 'À'..='Å' | 'ā' | 'Ā' => "a".to_string(),
            'è'..='ë' | 'È'..='Ë' | 'ē' | 'Ē' => "e".to_string(),
            'ì'..='ï' | 'Ì'..='Ï' | 'ī' | 'Ī' => "i".to_string(),
            'ò'..='ö' | 'Ò'..='Ö' | 'ø' | 'Ø' | 'ō' | 'Ō' => "o".to_string(),
            'ù'..='ü' | 'Ù'..='Ü' | 'ū' | 'Ū' => "u".to_string(),
            'ç' | 'Ç' => "c".to_string(),
            'ñ' | 'Ñ' => "n".to_string(),
            'ý' | 'ÿ' | 'Ý' => "y".to_string(),
            '½' => " 1 2 ".to_string(),
            c => c.to_string(),
        })
        .collect();
    let n = norm_title(&folded);
    n.strip_prefix("the ").unwrap_or(&n).replace(' ', "")
}

/// A library folder name as a MAL query plus any "(Author)" note as a hint
/// — the web's `cleanSeries`: "_manga_hajime-no-ippo_" → "hajime no ippo",
/// "Corpse Party - Blood Covered" → "Corpse Party: Blood Covered",
/// "Judge (TONOGAI Yoshiki)" → ("Judge", "TONOGAI Yoshiki").
pub fn clean_series(raw: &str) -> (String, String) {
    let spaced = raw.replace('_', " ");
    let (mut s, mut hint, mut depth) = (String::new(), String::new(), 0usize);
    for c in spaced.chars() {
        match c {
            '(' => {
                depth += 1;
                hint.push(' ');
                s.push(' ');
            }
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => hint.push(c),
            _ => s.push(c),
        }
    }
    let mut s = s.trim().to_string();
    let lower = s.to_lowercase();
    if let Some(rest) = lower.strip_prefix("manga") {
        if !rest.starts_with(|c: char| c.is_alphanumeric()) {
            let rest = s[5..].trim_start();
            let rest = rest
                .strip_prefix('-')
                .or_else(|| rest.strip_prefix(':'))
                .unwrap_or(rest);
            s = rest.trim_start().to_string();
        }
    }
    if !s.contains(char::is_whitespace) && s.contains('-') {
        s = s.replace('-', " "); // a slug
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if *w == "-" && i > 0 && i + 1 < words.len() {
            out.push(':');
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    let hint = hint.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.is_empty() {
        (raw.replace('_', " ").trim().to_string(), hint)
    } else {
        (out, hint)
    }
}

/// One list write: the status plus exactly one progress count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListUpdate {
    pub status: &'static str,
    pub chapters_read: Option<u32>,
    pub volumes_read: Option<u32>,
}

/// The MAL operations the sync needs (behind the gideon web proxy in
/// production, a fake in tests).
pub trait MalApi {
    /// The reader's manga list (which includes light novels), by MAL id.
    fn my_list(&self) -> Result<BTreeMap<u64, ListStatus>, MalError>;
    fn search(&self, query: &str) -> Result<Vec<MalNode>, MalError>;
    fn update(&self, id: u64, update: &ListUpdate) -> Result<(), MalError>;
}

/// "Frieren: Beyond Journey's End" and "Frieren_ Beyond Journey's End"
/// compare equal (the same rule as the web's `normTitle`).
pub fn norm_title(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut gap = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            out.push(c);
            gap = false;
        } else {
            gap = true;
        }
    }
    out
}

/// A manga series read in gideon: how many of its chapters are finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadManga {
    /// The library folder name (underscores as spaces); [`run`] cleans it
    /// into a query with [`clean_series`].
    pub query: String,
    pub finished_chapters: u32,
}

/// A light novel series read in gideon: the volumes finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadNovel {
    pub query: String,
    pub volumes: BTreeSet<u32>,
}

/// How far MAL's volume count can honestly move: through every volume after
/// `have` that was finished, stopping at the first gap.
pub fn contiguous_volumes(have: u32, finished: &BTreeSet<u32>) -> u32 {
    let mut n = have;
    while finished.contains(&(n + 1)) {
        n += 1;
    }
    n
}

/// A book that could not be counted, and why (shown in the log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unplaced {
    pub title: String,
    pub reason: &'static str,
}

/// Group `reading_progress` rows by series ("One Piece/vol1.cbz" → "One
/// Piece") and count the chapters read to their last page. Series with none
/// finished are left out: they would change nothing on MAL.
pub fn manga_from_progress(rows: &[RemoteProgress]) -> Vec<ReadManga> {
    let mut finished: BTreeMap<String, u32> = BTreeMap::new();
    for r in rows {
        let series = match r.chapter_key.rfind('/') {
            Some(i) => &r.chapter_key[..i],
            None => r.chapter_key.as_str(),
        };
        let count = finished.entry(series.to_string()).or_default();
        if r.total_pages > 0 && r.current_page + 1 >= r.total_pages {
            *count += 1;
        }
    }
    finished
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(series, n)| ReadManga {
            query: series.replace('_', " ").trim().to_string(),
            finished_chapters: n,
        })
        .collect()
}

/// The series name and volume number in a book title:
/// "The Apothecary Diaries: Volume 8 (Light Novel)" → ("the apothecary
/// diaries", 8). `Err` says why a title can't be placed on MAL.
pub fn parse_novel_title(title: &str) -> Result<(String, u32), &'static str> {
    let normalized = norm_title(title);
    let words: Vec<&str> = normalized.split(' ').filter(|w| !w.is_empty()).collect();
    if words.contains(&"part") {
        return Err("numbered within a Part — MAL counts volumes across parts");
    }
    let at = words
        .iter()
        .position(|w| matches!(*w, "volume" | "vol"))
        .ok_or("no volume number in the title")?;
    let volume: u32 = words
        .get(at + 1)
        .and_then(|w| w.parse().ok())
        .filter(|v| *v > 0)
        .ok_or("no volume number in the title")?;
    // "Volume 8.5" normalizes to "volume 8 5": a side volume, not volume 8.
    if words
        .get(at + 2)
        .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
    {
        return Err("a fractional volume number");
    }
    let mut series: Vec<&str> = words[..at].to_vec();
    // "… Light Novel, Vol. 3": the format is not part of the name.
    if series.ends_with(&["light", "novel"]) {
        series.truncate(series.len() - 2);
    }
    if series.is_empty() {
        return Err("no series name before the volume number");
    }
    Ok((series.join(" "), volume))
}

/// The display title of a book row: its metadata title, else the file name
/// without the extension or a " -- Author" tail.
fn book_title(row: &RemoteBookPlace) -> String {
    if let Some(t) = row.title.as_deref().filter(|t| !t.trim().is_empty()) {
        return t.to_string();
    }
    let file = row.book_key.rsplit('/').next().unwrap_or(&row.book_key);
    let stem = file.strip_suffix(".epub").unwrap_or(file);
    stem.split(" -- ").next().unwrap_or(stem).to_string()
}

/// Whether a synced book place shows the book finished: inside its last
/// chapter and past that chapter's start. The contents jump to the last
/// chapter lands on block 0, so a tap there doesn't count.
pub fn place_shows_finished(r: &RemoteBookPlace) -> bool {
    r.chapters >= 2 && r.chapter + 1 >= r.chapters && r.block > 0
}

/// Group `book_places` rows by series and collect the finished volumes.
/// `finished_here(book_key)` says whether this device saw the book's last
/// page (a stronger signal than the synced place).
pub fn novels_from_places(
    rows: &[RemoteBookPlace],
    finished_here: &dyn Fn(&str) -> bool,
) -> (Vec<ReadNovel>, Vec<Unplaced>) {
    let mut found: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let mut unplaced = Vec::new();
    for r in rows {
        if !(finished_here(&r.book_key) || place_shows_finished(r)) {
            continue;
        }
        let title = book_title(r);
        match parse_novel_title(&title) {
            Ok((series, volume)) => {
                found.entry(series).or_default().insert(volume);
            }
            Err(reason) => unplaced.push(Unplaced { title, reason }),
        }
    }
    let novels = found
        .into_iter()
        .map(|(query, volumes)| ReadNovel { query, volumes })
        .collect();
    (novels, unplaced)
}

/// What a run would send, as a comparable string: when it matches the last
/// successful run's, there is nothing new to write and no reason to spend
/// MAL requests (one per series).
pub fn signature(manga: &[ReadManga], novels: &[ReadNovel]) -> String {
    let mut parts: Vec<String> = manga
        .iter()
        .map(|m| format!("m:{}:{}", norm_title(&m.query), m.finished_chapters))
        .chain(novels.iter().map(|n| {
            let v: Vec<String> = n.volumes.iter().map(u32::to_string).collect();
            format!("n:{}:{}", norm_title(&n.query), v.join(","))
        }))
        .collect();
    parts.sort();
    // The matcher version: bumped when matching rules change, so series an
    // older matcher skipped get one fresh try.
    format!("m{MATCHER_VERSION}|{}", parts.join("|"))
}

/// See [`signature`]; the web's `MAL_MATCHER_VERSION`.
const MATCHER_VERSION: u32 = 2;

/// How one series fared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Updated(String),
    Kept(String),
    Skipped(String, &'static str),
}

/// A finished (or stopped) run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOutcome {
    pub report: Vec<Outcome>,
    /// MAL said 429: stop, and back off from the rate-limit floor.
    pub rate_limited: bool,
    /// Something a later run can do better on (MAL search or MAL itself was
    /// unavailable): the run doesn't count as done.
    pub retryable: bool,
    /// The run could not start (the list could not be read).
    pub error: Option<String>,
}

impl RunOutcome {
    pub fn updated(&self) -> usize {
        self.report
            .iter()
            .filter(|o| matches!(o, Outcome::Updated(_)))
            .count()
    }

    /// A clean run: everything considered, nothing left for a retry.
    pub fn is_done(&self) -> bool {
        self.error.is_none() && !self.rate_limited && !self.retryable
    }
}

/// What gideon knows about a matched series.
struct Target {
    name: String,
    /// Manga: finished chapters.
    chapters: u32,
    /// Novels: finished volume numbers.
    volumes: BTreeSet<u32>,
    total: u32,
    novel: bool,
}

/// Run the sync. `pause` is called between MAL requests (250 ms in
/// production — MAL rate-limits hard; a no-op in tests).
pub fn run(
    api: &dyn MalApi,
    manga: &[ReadManga],
    novels: &[ReadNovel],
    pause: &dyn Fn(u64),
) -> RunOutcome {
    let mut out = RunOutcome::default();
    let list = match api.my_list() {
        Ok(l) => l,
        Err(e) => {
            out.rate_limited = e.status == Some(429);
            out.error = Some(e.to_string());
            return out;
        }
    };

    // Phase 1: match every series (exact title only); merge duplicates of
    // one MAL entry (two library folders, two editions) to the furthest.
    let mut targets: BTreeMap<u64, Target> = BTreeMap::new();
    let empty = BTreeSet::new();
    let wanted = manga
        .iter()
        .map(|m| (m.query.as_str(), m.finished_chapters, &empty, false))
        .chain(
            novels
                .iter()
                .map(|n| (n.query.as_str(), 0, &n.volumes, true)),
        );
    for (name, chapters, volumes, novel) in wanted {
        let (query, hint) = if novel {
            (name.to_string(), String::new())
        } else {
            clean_series(name)
        };
        let query = query.as_str();
        let key = title_key(query);
        if key.len() < 2 {
            out.report.push(Outcome::Skipped(
                query.to_string(),
                "title too short to search",
            ));
            continue;
        }
        pause(250);
        let q: String = query.chars().take(64).collect();
        let found = match api.search(&q) {
            Ok(f) => f,
            Err(e) if e.status == Some(429) => {
                out.rate_limited = true;
                return out;
            }
            Err(_) => {
                out.retryable = true;
                out.report
                    .push(Outcome::Skipped(query.to_string(), "search unavailable"));
                continue;
            }
        };
        let hits: Vec<&MalNode> = found
            .iter()
            .filter(|n| n.is_novel() == novel && n.matches(&key))
            .collect();
        // A novel must be the only match. Among several manga (two called
        // "Judge"), an "(Author)" note decides, then a serialized work over a
        // one-shot, then MAL's own order — as the web's `pickMalManga`.
        let hint_words: Vec<String> = norm_title(&hint)
            .split(' ')
            .filter(|w| w.len() > 2)
            .map(str::to_string)
            .collect();
        let score = |n: &MalNode| n.author_hits(&hint_words) * 10 + usize::from(n.is_serialized());
        let best = hits
            .iter()
            .copied()
            .reduce(|best, n| if score(n) > score(best) { n } else { best });
        let node = match (hits.len(), best) {
            (1, Some(one)) => one,
            (_, Some(best)) if !novel => best,
            _ => {
                out.report.push(Outcome::Skipped(
                    query.to_string(),
                    if hits.is_empty() {
                        "not found on MyAnimeList"
                    } else {
                        "several MyAnimeList entries match"
                    },
                ));
                continue;
            }
        };
        let t = targets.entry(node.id).or_insert(Target {
            name: node.title.clone(),
            chapters: 0,
            volumes: BTreeSet::new(),
            total: if novel {
                node.num_volumes
            } else {
                node.num_chapters
            },
            novel,
        });
        t.chapters = t.chapters.max(chapters);
        t.volumes.extend(volumes.iter().copied());
    }

    // Phase 2: furthest-wins writes.
    for (id, t) in targets {
        let current = list.get(&id);
        let have = current.map_or(0, |ls| {
            if t.novel {
                ls.volumes_read
            } else {
                ls.chapters_read
            }
        });
        let target = if t.novel {
            contiguous_volumes(have, &t.volumes)
        } else {
            t.chapters.max(have)
        };
        if target == 0 || (current.is_some() && target <= have) {
            out.report.push(Outcome::Kept(t.name));
            continue;
        }
        let completed = (t.total > 0 && target >= t.total)
            || current.is_some_and(|ls| ls.status.as_deref() == Some("completed"));
        let update = ListUpdate {
            status: if completed { "completed" } else { "reading" },
            chapters_read: (!t.novel).then_some(target),
            volumes_read: t.novel.then_some(target),
        };
        pause(250);
        let mut result = api.update(id, &update);
        if matches!(&result, Err(e) if e.status.is_some_and(|s| s >= 500)) {
            pause(2000); // MAL briefly unwell: one paused retry
            result = api.update(id, &update);
        }
        match result {
            Ok(()) => out.report.push(Outcome::Updated(t.name)),
            Err(e) if e.status == Some(429) => {
                out.rate_limited = true;
                return out;
            }
            Err(e) if e.status.is_none_or(|s| s >= 500) => {
                out.retryable = true;
                return out; // idempotent: the next run resumes here
            }
            Err(_) => out
                .report
                .push(Outcome::Skipped(t.name, "MyAnimeList rejected the update")),
        }
    }
    out
}

/// The bookkeeping between runs (a small JSON file in the profile's
/// `.gideon` directory), mirroring the web's localStorage watermark.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncMark {
    pub sig: String,
    pub ok: bool,
    pub at: u64,
    #[serde(default)]
    pub fails: u32,
}

/// The wait after `fails` failed runs in a row: 15 min doubling to a day
/// (the web's ladder). A rate-limit enters three doublings in.
pub fn backoff_secs(fails: u32) -> u64 {
    let base: u64 = 15 * 60;
    let step = fails.saturating_sub(1).min(16);
    (base << step).min(24 * 60 * 60)
}

/// The rung a rate-limited run jumps to at least (1 h).
pub const RATE_LIMIT_FLOOR: u32 = 3;

/// Whether a run is due: something changed since the last good run, and any
/// failure's backoff has passed.
pub fn is_due(mark: Option<&SyncMark>, sig: &str, now: u64) -> bool {
    match mark {
        None => true,
        Some(m) if m.ok => m.sig != sig,
        Some(m) => now.saturating_sub(m.at) >= backoff_secs(m.fails.max(1)),
    }
}

/// The mark to keep after a run.
pub fn next_mark(prev: Option<&SyncMark>, sig: String, outcome: &RunOutcome, now: u64) -> SyncMark {
    if outcome.is_done() {
        return SyncMark {
            sig,
            ok: true,
            at: now,
            fails: 0,
        };
    }
    let fails =
        (prev.map_or(0, |m| if m.ok { 0 } else { m.fails }) + 1).max(if outcome.rate_limited {
            RATE_LIMIT_FLOOR
        } else {
            0
        });
    SyncMark {
        sig,
        ok: false,
        at: now,
        fails,
    }
}

/// The production [`MalApi`]: MyAnimeList's v2 API through the gideon web
/// proxy (`api/mal.js`), which allowlists exactly these calls and forwards
/// the reader's own token. The proxy holds the MAL client id; nothing here
/// needs it.
pub struct ProxyMal {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl ProxyMal {
    /// `web_base` is the dashboard's origin, e.g. `https://gideon-sync.vercel.app`.
    pub fn new(web_base: &str, token: String) -> Self {
        Self {
            base: web_base.trim_end_matches('/').to_string(),
            token,
            agent: ureq::AgentBuilder::new()
                .timeout_connect(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(20))
                .build(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/mal?path={}", self.base, url_escape(path))
    }

    fn call(
        &self,
        req: ureq::Request,
        body: Option<serde_json::Value>,
    ) -> Result<String, MalError> {
        let req = req.set("X-MAL-USER-TOKEN", &self.token);
        let resp = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match resp {
            Ok(r) => r.into_string().map_err(|e| MalError {
                status: None,
                message: e.to_string(),
            }),
            Err(ureq::Error::Status(code, r)) => Err(MalError {
                status: Some(code),
                message: r
                    .into_string()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect(),
            }),
            Err(e) => Err(MalError {
                status: None,
                message: e.to_string(),
            }),
        }
    }
}

impl MalApi for ProxyMal {
    fn my_list(&self) -> Result<BTreeMap<u64, ListStatus>, MalError> {
        // Every page: an entry missing from a truncated read would look new
        // and be written from zero, moving a long list backwards.
        let mut all = BTreeMap::new();
        for page in 0..20 {
            let path = format!(
                "users/@me/mangalist?limit=1000&offset={}&fields=list_status&nsfw=true",
                page * 1000
            );
            let body = self.call(self.agent.get(&self.url(&path)), None)?;
            let (entries, more) = parse_list_page(&body)?;
            let got = entries.len();
            all.extend(entries);
            if !more || got == 0 {
                return Ok(all);
            }
        }
        Err(MalError {
            status: None,
            message: "list too long to read safely".into(),
        })
    }

    fn search(&self, query: &str) -> Result<Vec<MalNode>, MalError> {
        let path = format!(
            "manga?q={}&limit=10&fields=num_chapters,num_volumes,media_type,alternative_titles,authors{{first_name,last_name}}",
            url_escape(query)
        );
        let body = self.call(self.agent.get(&self.url(&path)), None)?;
        parse_search(&body)
    }

    fn update(&self, id: u64, update: &ListUpdate) -> Result<(), MalError> {
        let mut fields = serde_json::Map::new();
        fields.insert("status".into(), update.status.into());
        if let Some(c) = update.chapters_read {
            fields.insert("num_chapters_read".into(), c.into());
        }
        if let Some(v) = update.volumes_read {
            fields.insert("num_volumes_read".into(), v.into());
        }
        self.call(
            self.agent
                .request("PATCH", &self.url(&format!("manga/{id}/my_list_status"))),
            Some(serde_json::Value::Object(fields)),
        )?;
        Ok(())
    }
}

/// Exchange a refresh token at the web's OAuth helper (`api/mal-oauth.js`,
/// which holds the client secret). See [`MalError::is_dead_grant`] for the
/// one error that means this refresh token is gone for good.
pub fn refresh(web_base: &str, refresh_token: &str, now: u64) -> Result<MalConnection, MalError> {
    let url = format!(
        "{}/api/mal-oauth?action=refresh",
        web_base.trim_end_matches('/')
    );
    let resp = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .post(&url)
        .send_json(serde_json::json!({ "refresh_token": refresh_token }));
    let body = match resp {
        Ok(r) => r.into_string().map_err(|e| MalError {
            status: None,
            message: e.to_string(),
        })?,
        Err(ureq::Error::Status(code, r)) => {
            return Err(MalError {
                status: Some(code),
                message: r.into_string().unwrap_or_default(),
            })
        }
        Err(e) => {
            return Err(MalError {
                status: None,
                message: e.to_string(),
            })
        }
    };
    #[derive(Deserialize)]
    struct Tokens {
        access_token: String,
        refresh_token: String,
        #[serde(default)]
        expires_in: Option<i64>,
    }
    let t: Tokens = serde_json::from_str(&body).map_err(|e| MalError {
        status: None,
        message: format!("bad token response: {e}"),
    })?;
    Ok(MalConnection {
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        expires_at: now as i64 + t.expires_in.unwrap_or(3600),
        username: None,
    })
}

/// Percent-encode everything but unreserved characters (RFC 3986).
pub(crate) fn url_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn bad_json(e: impl std::fmt::Display) -> MalError {
    MalError {
        status: None,
        message: format!("unexpected MyAnimeList response: {e}"),
    }
}

/// One page of `users/@me/mangalist` → list status by MAL id, and whether
/// MAL says there is a next page.
pub fn parse_list_page(body: &str) -> Result<(BTreeMap<u64, ListStatus>, bool), MalError> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(bad_json)?;
    let more = v["paging"]["next"].as_str().is_some_and(|s| !s.is_empty());
    Ok((parse_list_value(&v), more))
}

fn parse_list_value(v: &serde_json::Value) -> BTreeMap<u64, ListStatus> {
    let mut out = BTreeMap::new();
    for e in v["data"].as_array().into_iter().flatten() {
        let Some(id) = e["node"]["id"].as_u64() else {
            continue;
        };
        let ls = &e["list_status"];
        out.insert(
            id,
            ListStatus {
                status: ls["status"].as_str().map(str::to_string),
                chapters_read: ls["num_chapters_read"].as_u64().unwrap_or(0) as u32,
                volumes_read: ls["num_volumes_read"].as_u64().unwrap_or(0) as u32,
            },
        );
    }
    out
}

/// `manga?q=…` → the result nodes.
pub fn parse_search(body: &str) -> Result<Vec<MalNode>, MalError> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(bad_json)?;
    let mut out = Vec::new();
    for e in v["data"].as_array().into_iter().flatten() {
        let n = &e["node"];
        let Some(id) = n["id"].as_u64() else { continue };
        let alt = &n["alternative_titles"];
        out.push(MalNode {
            id,
            title: n["title"].as_str().unwrap_or_default().to_string(),
            title_en: alt["en"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            synonyms: alt["synonyms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            authors: n["authors"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    let p = &a["node"];
                    format!(
                        "{} {}",
                        p["first_name"].as_str().unwrap_or_default(),
                        p["last_name"].as_str().unwrap_or_default()
                    )
                    .trim()
                    .to_string()
                })
                .collect(),
            media_type: n["media_type"].as_str().unwrap_or_default().to_string(),
            num_chapters: n["num_chapters"].as_u64().unwrap_or(0) as u32,
            num_volumes: n["num_volumes"].as_u64().unwrap_or(0) as u32,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn progress(key: &str, page: usize, total: usize) -> RemoteProgress {
        RemoteProgress {
            chapter_key: key.into(),
            current_page: page,
            total_pages: total,
            updated_at: String::new(),
        }
    }

    fn place(title: &str, chapter: usize, chapters: usize) -> RemoteBookPlace {
        RemoteBookPlace {
            book_key: format!("Books/{title}.epub"),
            chapter,
            block: 3,
            line: 0,
            chapters,
            title: Some(title.into()),
            author: None,
            updated_at: String::new(),
        }
    }

    #[test]
    fn titles_normalize_like_the_web() {
        assert_eq!(
            norm_title("Frieren: Beyond Journey's End"),
            "frieren beyond journey s end"
        );
        assert_eq!(
            norm_title("Frieren_ Beyond Journey's End"),
            "frieren beyond journey s end"
        );
        assert_eq!(norm_title("  --Berserk!! "), "berserk");
    }

    #[test]
    fn manga_counts_only_chapters_read_to_the_last_page() {
        let rows = [
            progress("Berserk/ch1.cbz", 19, 20),
            progress("Berserk/ch2.cbz", 19, 20),
            progress("Berserk/ch3.cbz", 4, 20),
            progress("Manga - Dandadan (2021)/ch1.cbz", 3, 10),
        ];
        assert_eq!(
            manga_from_progress(&rows),
            [ReadManga {
                query: "Berserk".into(),
                finished_chapters: 2
            }]
        );
    }

    #[test]
    fn folder_names_clean_into_queries_and_author_hints() {
        let c = |s: &str| clean_series(s);
        assert_eq!(
            c("Manga - Dandadan (2021)"),
            ("Dandadan".into(), "2021".into())
        );
        assert_eq!(
            c("_manga_hajime-no-ippo_"),
            ("hajime no ippo".into(), "".into())
        );
        assert_eq!(c("_______BLEACH"), ("BLEACH".into(), "".into()));
        assert_eq!(
            c("Judge (TONOGAI Yoshiki)"),
            ("Judge".into(), "TONOGAI Yoshiki".into())
        );
        assert_eq!(
            c("Corpse Party - Blood Covered"),
            ("Corpse Party: Blood Covered".into(), "".into())
        );
        assert_eq!(c("Ranma 1_2"), ("Ranma 1 2".into(), "".into()));
        // A one-word name with hyphens reads as a slug; its title key is unchanged.
        assert_eq!(c("Mangaka-san"), ("Mangaka san".into(), "".into()));
        assert_eq!(c("Spider-Man Noir").0, "Spider-Man Noir");
    }

    #[test]
    fn title_keys_ignore_spacing_punctuation_and_the() {
        assert_eq!(
            title_key("Corpse Party: BloodCovered"),
            title_key("Corpse Party: Blood Covered")
        );
        assert_eq!(title_key("Ranma ½"), title_key("Ranma 1 2"));
        assert_eq!(
            title_key("The Greatest Estate Developer"),
            title_key("Greatest Estate Developer")
        );
        assert_eq!(title_key("Paraíso"), "paraiso");
        assert_ne!(title_key("Judge"), title_key("Judge and Executioner"));
    }

    #[test]
    fn manga_match_english_titles_and_author_notes() {
        let judge = |id, first: &str, last: &str| MalNode {
            authors: vec![format!("{first} {last}")],
            ..node(id, "Judge", "manga")
        };
        let api = Fake::new()
            .result(
                "Goodnight Punpun",
                vec![MalNode {
                    title_en: Some("Goodnight Punpun".into()),
                    ..node(4632, "Oyasumi Punpun", "manga")
                }],
            )
            .result(
                "Judge",
                vec![
                    MalNode {
                        media_type: "one_shot".into(),
                        ..judge(1, "Yoshiki", "Tonogai")
                    },
                    judge(48247, "Fujihiko", "Hosono"),
                    judge(17915, "Yoshiki", "Tonogai"),
                ],
            )
            .result("hajime no ippo", vec![node(7, "Hajime no Ippo", "manga")]);
        let read = |q: &str| ReadManga {
            query: q.into(),
            finished_chapters: 1,
        };
        let out = run(
            &api,
            &[
                read("Goodnight Punpun"),
                read("Judge (TONOGAI Yoshiki)"),
                read("manga hajime-no-ippo"),
            ],
            &[],
            &no_pause,
        );
        assert!(out.is_done());
        let mut ids: Vec<u64> = api.updates.borrow().iter().map(|(id, _)| *id).collect();
        ids.sort();
        assert_eq!(ids, [7, 4632, 17915]);
    }

    #[test]
    fn novel_titles_give_series_and_volume() {
        assert_eq!(
            parse_novel_title("The Apothecary Diaries: Volume 8 (Light Novel)"),
            Ok(("the apothecary diaries".into(), 8))
        );
        assert_eq!(
            parse_novel_title("The Apothecary Diaries- Volume 7 (Light Novel)"),
            Ok(("the apothecary diaries".into(), 7))
        );
        assert_eq!(
            parse_novel_title("Spice and Wolf, Vol. 3"),
            Ok(("spice and wolf".into(), 3))
        );
        assert_eq!(
            parse_novel_title("Mushoku Tensei Light Novel Vol 2"),
            Ok(("mushoku tensei".into(), 2))
        );
        assert!(parse_novel_title(
            "Ascendance of a Bookworm: Part 1 Daughter of a Soldier Volume 1"
        )
        .is_err());
        assert!(parse_novel_title("Project Hail Mary").is_err());
        assert!(parse_novel_title("Volume 3").is_err());
    }

    #[test]
    fn novels_take_the_highest_finished_volume() {
        let rows = [
            place("The Apothecary Diaries: Volume 7", 30, 31),
            place("The Apothecary Diaries: Volume 8", 30, 31),
            place("The Apothecary Diaries: Volume 9", 3, 31), // still reading
            place("Ascendance of a Bookworm: Part 1 Volume 1", 40, 41),
        ];
        let (novels, unplaced) = novels_from_places(&rows, &|_| false);
        assert_eq!(
            novels,
            [ReadNovel {
                query: "the apothecary diaries".into(),
                volumes: BTreeSet::from([7, 8])
            }]
        );
        assert_eq!(unplaced.len(), 1);
    }

    #[test]
    fn jumping_to_the_last_chapter_is_not_finishing_it() {
        let jumped = RemoteBookPlace {
            block: 0,
            ..place("Spice and Wolf, Vol. 3", 9, 10)
        };
        assert!(!place_shows_finished(&jumped));
        let (novels, _) = novels_from_places(std::slice::from_ref(&jumped), &|_| false);
        assert!(novels.is_empty());
        let (novels, _) = novels_from_places(&[jumped], &|_| true);
        assert_eq!(novels.len(), 1, "a local finish still counts");
    }

    #[test]
    fn fractional_volumes_are_not_read_as_whole_ones() {
        assert!(parse_novel_title("Overlord, Vol. 8.5").is_err());
        assert!(parse_novel_title("Overlord Volume 8 5").is_err());
    }

    #[test]
    fn only_contiguous_volumes_count() {
        let set = BTreeSet::from([1, 2, 3, 5]);
        assert_eq!(contiguous_volumes(0, &set), 3);
        assert_eq!(contiguous_volumes(4, &set), 5);
        assert_eq!(contiguous_volumes(0, &BTreeSet::from([7, 8])), 0);
        assert_eq!(contiguous_volumes(6, &BTreeSet::from([7, 8])), 8);
    }

    #[test]
    fn only_a_rejected_grant_is_a_dead_connection() {
        let e = |status, m: &str| MalError {
            status: Some(status),
            message: m.into(),
        };
        assert!(e(400, "invalid_grant").is_dead_grant());
        assert!(!e(401, "invalid_grant").is_dead_grant());
        assert!(!e(400, "invalid_client").is_dead_grant());
    }

    #[test]
    fn a_book_without_metadata_is_named_from_its_file() {
        let row = RemoteBookPlace {
            book_key: "Books/Spice and Wolf, Vol. 3 -- Isuna Hasekura.epub".into(),
            title: None,
            ..place("x", 9, 10)
        };
        assert_eq!(book_title(&row), "Spice and Wolf, Vol. 3");
    }

    struct Fake {
        list: BTreeMap<u64, ListStatus>,
        results: BTreeMap<String, Result<Vec<MalNode>, MalError>>,
        update_errors: RefCell<Vec<MalError>>,
        updates: RefCell<Vec<(u64, ListUpdate)>>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                list: BTreeMap::new(),
                results: BTreeMap::new(),
                update_errors: RefCell::new(Vec::new()),
                updates: RefCell::new(Vec::new()),
            }
        }
        fn result(mut self, q: &str, nodes: Vec<MalNode>) -> Self {
            self.results.insert(q.into(), Ok(nodes));
            self
        }
    }

    impl MalApi for Fake {
        fn my_list(&self) -> Result<BTreeMap<u64, ListStatus>, MalError> {
            Ok(self.list.clone())
        }
        fn search(&self, q: &str) -> Result<Vec<MalNode>, MalError> {
            self.results.get(q).cloned().unwrap_or(Ok(Vec::new()))
        }
        fn update(&self, id: u64, u: &ListUpdate) -> Result<(), MalError> {
            if let Some(e) = self.update_errors.borrow_mut().pop() {
                return Err(e);
            }
            self.updates.borrow_mut().push((id, u.clone()));
            Ok(())
        }
    }

    fn node(id: u64, title: &str, media: &str) -> MalNode {
        MalNode {
            id,
            title: title.into(),
            media_type: media.into(),
            ..MalNode::default()
        }
    }

    fn no_pause(_: u64) {}

    #[test]
    fn writes_only_exact_matches_of_the_right_kind() {
        let api = Fake::new()
            .result(
                "Berserk",
                vec![
                    node(2, "Berserk: The Prototype", "one_shot"),
                    node(1, "Berserk", "manga"),
                ],
            )
            .result(
                "the apothecary diaries",
                vec![
                    node(9, "Kusuriya no Hitorigoto", "manga"),
                    MalNode {
                        title_en: Some("The Apothecary Diaries".into()),
                        num_volumes: 15,
                        ..node(10, "Kusuriya no Hitorigoto", "light_novel")
                    },
                ],
            )
            .result("Dandadan", vec![node(3, "Dandadan Extra", "manga")]);
        let manga = [
            ReadManga {
                query: "Berserk".into(),
                finished_chapters: 12,
            },
            ReadManga {
                query: "Dandadan".into(),
                finished_chapters: 4,
            },
        ];
        let novels = [ReadNovel {
            query: "the apothecary diaries".into(),
            volumes: (1..=8).collect(),
        }];
        let out = run(&api, &manga, &novels, &no_pause);
        assert!(out.is_done());
        assert_eq!(
            *api.updates.borrow(),
            [
                (
                    1,
                    ListUpdate {
                        status: "reading",
                        chapters_read: Some(12),
                        volumes_read: None
                    }
                ),
                (
                    10,
                    ListUpdate {
                        status: "reading",
                        chapters_read: None,
                        volumes_read: Some(8)
                    }
                ),
            ]
        );
        assert!(out.report.contains(&Outcome::Skipped(
            "Dandadan".into(),
            "not found on MyAnimeList"
        )));
    }

    #[test]
    fn a_novel_needs_a_single_match() {
        let api = Fake::new().result(
            "overlord",
            vec![
                node(1, "Overlord", "light_novel"),
                node(2, "Overlord", "novel"),
            ],
        );
        let out = run(
            &api,
            &[],
            &[ReadNovel {
                query: "overlord".into(),
                volumes: BTreeSet::from([1]),
            }],
            &no_pause,
        );
        assert!(api.updates.borrow().is_empty());
        assert!(out.is_done());
    }

    #[test]
    fn never_moves_mal_backwards_and_completes_at_the_end() {
        let mut api = Fake::new()
            .result(
                "Berserk",
                vec![MalNode {
                    num_chapters: 12,
                    ..node(1, "Berserk", "manga")
                }],
            )
            .result(
                "spice and wolf",
                vec![node(5, "Spice and Wolf", "light_novel")],
            );
        api.list.insert(
            5,
            ListStatus {
                status: Some("reading".into()),
                volumes_read: 9,
                ..Default::default()
            },
        );
        let out = run(
            &api,
            &[ReadManga {
                query: "Berserk".into(),
                finished_chapters: 12,
            }],
            &[ReadNovel {
                query: "spice and wolf".into(),
                volumes: (1..=3).collect(),
            }],
            &no_pause,
        );
        assert_eq!(
            *api.updates.borrow(),
            [(
                1,
                ListUpdate {
                    status: "completed",
                    chapters_read: Some(12),
                    volumes_read: None
                }
            )]
        );
        assert!(out.report.contains(&Outcome::Kept("Spice and Wolf".into())));
    }

    #[test]
    fn a_rate_limit_stops_the_run() {
        let api = Fake::new()
            .result("Berserk", vec![node(1, "Berserk", "manga")])
            .result("Monster", vec![node(2, "Monster", "manga")]);
        api.update_errors.borrow_mut().push(MalError {
            status: Some(429),
            message: String::new(),
        });
        let out = run(
            &api,
            &[
                ReadManga {
                    query: "Berserk".into(),
                    finished_chapters: 1,
                },
                ReadManga {
                    query: "Monster".into(),
                    finished_chapters: 1,
                },
            ],
            &[],
            &no_pause,
        );
        assert!(out.rate_limited && !out.is_done());
        assert!(api.updates.borrow().is_empty(), "nothing after the 429");
    }

    #[test]
    fn a_search_outage_is_retryable_not_done() {
        let mut api = Fake::new();
        api.results.insert(
            "Berserk".into(),
            Err(MalError {
                status: None,
                message: "offline".into(),
            }),
        );
        let out = run(
            &api,
            &[ReadManga {
                query: "Berserk".into(),
                finished_chapters: 1,
            }],
            &[],
            &no_pause,
        );
        assert!(out.retryable && !out.is_done());
    }

    #[test]
    fn marks_gate_runs_and_back_off() {
        let now = 1_000_000;
        assert!(is_due(None, "a", now));
        let ok = SyncMark {
            sig: "a".into(),
            ok: true,
            at: now,
            fails: 0,
        };
        assert!(!is_due(Some(&ok), "a", now + 99_999), "nothing new to send");
        assert!(is_due(Some(&ok), "b", now + 1));
        let failed = next_mark(
            Some(&ok),
            "b".into(),
            &RunOutcome {
                retryable: true,
                ..Default::default()
            },
            now,
        );
        assert_eq!(failed.fails, 1);
        assert!(!is_due(Some(&failed), "b", now + 60));
        assert!(is_due(Some(&failed), "b", now + 15 * 60));
        let limited = next_mark(
            Some(&failed),
            "b".into(),
            &RunOutcome {
                rate_limited: true,
                ..Default::default()
            },
            now,
        );
        assert_eq!(limited.fails, RATE_LIMIT_FLOOR);
        assert_eq!(backoff_secs(RATE_LIMIT_FLOOR), 60 * 60);
        assert_eq!(backoff_secs(40), 24 * 60 * 60);
    }

    #[test]
    fn parses_mal_list_and_search_bodies() {
        let (list, more) = parse_list_page(
            r#"{"data":[{"node":{"id":7},"list_status":{"status":"reading","num_chapters_read":3,"num_volumes_read":1}}]}"#,
        )
        .unwrap();
        assert_eq!(
            list[&7],
            ListStatus {
                status: Some("reading".into()),
                chapters_read: 3,
                volumes_read: 1
            }
        );
        assert!(!more);
        let (_, more) = parse_list_page(r#"{"data":[],"paging":{"next":"x"}}"#).unwrap();
        assert!(more);
        let found = parse_search(
            r#"{"data":[{"node":{"id":10,"title":"Kusuriya no Hitorigoto","media_type":"light_novel","num_volumes":15,"alternative_titles":{"en":"The Apothecary Diaries","synonyms":["Drugstore Soliloquy"]}}}]}"#,
        )
        .unwrap();
        assert_eq!(found[0].title_en.as_deref(), Some("The Apothecary Diaries"));
        assert!(found[0].matches(&title_key("The Apothecary Diaries")));
        assert!(found[0].matches(&title_key("Drugstore Soliloquy")));
        assert!(parse_list_page("not json").is_err());
    }

    #[test]
    fn account_rows_read_as_connected_disconnected_or_missing() {
        assert_eq!(parse_mal_rows("[]").unwrap(), MalRow::Missing);
        assert_eq!(
            parse_mal_rows(
                r#"[{"access_token":null,"refresh_token":null,"expires_at":null,"username":"a","disconnected_at":"2026-12-20T00:00:00Z"}]"#
            )
            .unwrap(),
            MalRow::Disconnected
        );
        assert_eq!(
            parse_mal_rows(
                r#"[{"access_token":"x","refresh_token":"y","expires_at":5,"username":null,"disconnected_at":null}]"#
            )
            .unwrap(),
            MalRow::Connected(MalConnection {
                access_token: "x".into(),
                refresh_token: "y".into(),
                expires_at: 5,
                username: None,
            })
        );
    }

    #[test]
    fn query_strings_are_percent_encoded() {
        assert_eq!(
            url_escape("users/@me/mangalist?limit=1"),
            "users%2F%40me%2Fmangalist%3Flimit%3D1"
        );
        assert_eq!(url_escape("Spice & Wolf"), "Spice%20%26%20Wolf");
    }

    #[test]
    fn signature_ignores_order_and_spelling() {
        let a = signature(
            &[ReadManga {
                query: "Frieren: Beyond".into(),
                finished_chapters: 2,
            }],
            &[ReadNovel {
                query: "spice and wolf".into(),
                volumes: BTreeSet::from([1, 3]),
            }],
        );
        let b = signature(
            &[ReadManga {
                query: "Frieren_ Beyond".into(),
                finished_chapters: 2,
            }],
            &[ReadNovel {
                query: "Spice and Wolf".into(),
                volumes: BTreeSet::from([3, 1]),
            }],
        );
        assert_eq!(a, b);
    }
}
