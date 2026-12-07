//! The reader's MyAnimeList list as Library entries.
//!
//! Every series on the list (reading, completed, on hold, plan to read)
//! shows in the Library of every signed-in device, with MAL's progress,
//! whether or not it is downloaded there. A series that IS on this device
//! shows as itself; the rest become [`ShelfEntry`]s, drawn as "not
//! downloaded". Nothing here downloads, deletes or writes anything: the
//! shelf is computed from the cached list (`mal_list.json`) and the
//! account's matches and series origins, so it works offline and changes
//! only when a sync brings a new list.
//!
//! Where a series can be downloaded from comes from [`SeriesOrigin`]s:
//! each device publishes the source it got its series from (table
//! `series_origins`, migration 0008), so a series downloaded on the Mac
//! knows its source on the Kobo too.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::mal::{MalEntry, ServerMatch};

/// MyAnimeList statuses that belong in the Library, in the order the
/// Library lists them. "dropped" is left out: the reader said they're done
/// with it.
pub const SHELF_STATUSES: [&str; 4] = ["reading", "on_hold", "plan_to_read", "completed"];

/// Where one library series was downloaded from, as a device published it:
/// enough to open its chapter list on another device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesOrigin {
    /// The series folder name (the first segment of a chapter key).
    pub series: String,
    /// The MyAnimeList entry the publishing device maps it to, if any.
    #[serde(default)]
    pub mal_id: Option<u32>,
    pub source_id: String,
    #[serde(default)]
    pub source_name: String,
    pub manga_id: String,
    #[serde(default)]
    pub manga_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
}

impl SeriesOrigin {
    /// What changes when this origin needs publishing again.
    pub fn signature(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.mal_id.unwrap_or(0),
            self.source_id,
            self.manga_id,
            self.cover_url.as_deref().unwrap_or("")
        )
    }
}

/// One MyAnimeList entry that is not on this device, as the Library shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShelfEntry {
    pub mal_id: u32,
    pub title: String,
    /// MAL's status ("reading", "on_hold", "plan_to_read", "completed").
    pub status: String,
    pub chapters_read: u32,
    /// The series' chapter count on MAL; `None` while it is still running.
    pub num_chapters: Option<u32>,
    pub cover_url: Option<String>,
    /// Where to download it from, when some device has it from a source.
    pub origin: Option<SeriesOrigin>,
    /// The origin's MyAnimeList match was a low-confidence automatic one
    /// (0.75–0.9): the reader confirms the source before anything downloads.
    pub flagged: bool,
    /// MAL's English title and synonyms (see [`ShelfEntry::search_titles`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alt_titles: Vec<String>,
}

impl ShelfEntry {
    /// Opening it goes to the source search instead of offering a download:
    /// no source is known, or the match it rests on is flagged.
    pub fn needs_pick(&self) -> bool {
        self.origin.is_none() || self.flagged
    }

    /// The chapter a download starts at: MAL's next one; the last chapter
    /// of a completed series (it opens there, as an arriving series does).
    pub fn start_chapter(&self) -> u32 {
        if self.status == "completed" {
            self.num_chapters.unwrap_or(self.chapters_read).max(1)
        } else {
            self.chapters_read + 1
        }
    }

    /// What a source search for this entry tries, in order: MAL's title,
    /// then its English title and synonyms. Blank and repeated titles
    /// (ignoring case and spacing) are dropped.
    pub fn search_titles(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        std::iter::once(&self.title)
            .chain(self.alt_titles.iter())
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t| !t.is_empty() && seen.insert(t.to_lowercase()))
            .collect()
    }

    /// "Reading", "On hold", "Plan to read", "Completed".
    pub fn status_label(&self) -> &'static str {
        status_label(&self.status)
    }

    /// "Ch 12 of 40", or "Ch 12" while MAL has no total.
    pub fn progress_label(&self) -> String {
        match self.num_chapters {
            Some(n) if n > 0 => format!("Ch {} of {n}", self.chapters_read),
            _ => format!("Ch {}", self.chapters_read),
        }
    }

    /// Fraction read on MAL; 0 without a total.
    pub fn pct(&self) -> f32 {
        match self.num_chapters {
            Some(n) if n > 0 => (self.chapters_read as f32 / n as f32).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }

    /// What the row's "next" slot says.
    pub fn next_label(&self) -> String {
        if self.status == "completed" {
            "completed on MAL".to_string()
        } else {
            format!("next: Chapter {}", self.start_chapter())
        }
    }
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "reading" => "Reading",
        "on_hold" => "On hold",
        "plan_to_read" => "Plan to read",
        "completed" => "Completed",
        "dropped" => "Dropped",
        _ => "On MAL",
    }
}

/// The Library entries for a MyAnimeList list: every listed series with a
/// shelf status that isn't among `on_device` (MAL ids of series downloaded
/// here), in status order then title. `matches` and `origins` say where
/// each can be downloaded from.
///
/// Pure: a series leaving the list simply has no entry next time; nothing
/// on the device is touched.
pub fn build_shelf(
    entries: &[MalEntry],
    on_device: &BTreeSet<u32>,
    matches: &BTreeMap<String, ServerMatch>,
    origins: &[SeriesOrigin],
) -> Vec<ShelfEntry> {
    let rank = |s: &str| SHELF_STATUSES.iter().position(|x| *x == s);
    let mut seen = BTreeSet::new();
    let mut shelf: Vec<ShelfEntry> = entries
        .iter()
        .filter(|e| rank(&e.status).is_some() && !on_device.contains(&e.mal_id))
        .filter(|e| seen.insert(e.mal_id))
        .map(|e| {
            let (origin, flagged) = origin_for(e.mal_id, matches, origins);
            ShelfEntry {
                mal_id: e.mal_id,
                title: e.title.clone(),
                status: e.status.clone(),
                chapters_read: e.chapters_read,
                num_chapters: (e.num_chapters > 0).then_some(e.num_chapters),
                cover_url: e.cover_url.clone(),
                origin,
                flagged,
                alt_titles: e.alt_titles.clone(),
            }
        })
        .collect();
    shelf.sort_by(|a, b| {
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    shelf
}

/// MAL's progress for the series that ARE on this device, by series folder:
/// `mapped` is each local series' folder and the MAL id it maps to. A series
/// MAL doesn't list is absent; a dropped one keeps its status (it is on the
/// device, so it is in the Library anyway). Pure, like [`build_shelf`].
pub fn local_progress(
    entries: &[MalEntry],
    mapped: &[(String, u32)],
) -> BTreeMap<String, ShelfEntry> {
    mapped
        .iter()
        .filter_map(|(dir, id)| {
            let e = entries.iter().find(|e| e.mal_id == *id)?;
            Some((
                dir.clone(),
                ShelfEntry {
                    mal_id: e.mal_id,
                    title: e.title.clone(),
                    status: e.status.clone(),
                    chapters_read: e.chapters_read,
                    num_chapters: (e.num_chapters > 0).then_some(e.num_chapters),
                    cover_url: e.cover_url.clone(),
                    origin: None,
                    flagged: false,
                    alt_titles: Vec::new(),
                },
            ))
        })
        .collect()
}

/// The origin a MAL entry downloads from, and whether its match is flagged.
/// An origin's MAL id is the account's user pick for its series when there
/// is one, else what the publishing device mapped, else the web's match.
/// Origins backed by a user pick win, then unflagged ones.
fn origin_for(
    mal_id: u32,
    matches: &BTreeMap<String, ServerMatch>,
    origins: &[SeriesOrigin],
) -> (Option<SeriesOrigin>, bool) {
    let mut best: Option<(u8, &SeriesOrigin, bool)> = None;
    for o in origins {
        let m = matches.get(&o.series);
        let id = match m {
            Some(m) if m.user => m.mal_id,
            _ => o.mal_id.or(m.and_then(|m| m.mal_id)),
        };
        if id != Some(mal_id) {
            continue;
        }
        let user = m.is_some_and(|m| m.user);
        // The account's match for this folder is a low-confidence automatic
        // one: whichever device published it, the reader confirms first.
        let flagged = !user && m.is_some_and(|m| m.flagged);
        let score = if user {
            0
        } else if !flagged {
            1
        } else {
            2
        };
        if best.as_ref().is_none_or(|(s, ..)| score < *s) {
            best = Some((score, o, flagged));
        }
    }
    match best {
        Some((_, o, flagged)) => (Some(o.clone()), flagged),
        None => (None, false),
    }
}

/// The `origins` of a pull response: `[{ series, mal_id, source_id,
/// source_name, manga_id, manga_title, cover_url }]`. Malformed rows are
/// dropped; an older site without origins is an empty list.
pub fn parse_origins(body: &str) -> Vec<SeriesOrigin> {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    v["origins"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    let s = |k: &str| r[k].as_str().map(str::to_string);
                    let series = s("series").filter(|x| !x.is_empty())?;
                    let source_id = s("source_id").filter(|x| !x.is_empty())?;
                    let manga_id = s("manga_id").filter(|x| !x.is_empty())?;
                    let mal_id = r["mal_id"]
                        .as_u64()
                        .filter(|n| *n > 0)
                        .and_then(|n| u32::try_from(n).ok());
                    Some(SeriesOrigin {
                        series,
                        mal_id,
                        source_id,
                        source_name: s("source_name").unwrap_or_default(),
                        manga_id,
                        manga_title: s("manga_title").unwrap_or_default(),
                        cover_url: s("cover_url").filter(|x| !x.is_empty()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The rows to upsert into `series_origins` (keyed by the JWT's user and
/// `series_key`).
pub fn origins_rows(origins: &[SeriesOrigin]) -> serde_json::Value {
    serde_json::Value::Array(
        origins
            .iter()
            .map(|o| {
                serde_json::json!({
                    "series_key": o.series,
                    "mal_id": o.mal_id,
                    "source_id": o.source_id,
                    "source_name": o.source_name,
                    "manga_id": o.manga_id,
                    "manga_title": o.manga_title,
                    "cover_url": o.cover_url,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: u32, title: &str, read: u32, total: u32, status: &str) -> MalEntry {
        MalEntry {
            mal_id: id,
            title: title.into(),
            chapters_read: read,
            status: status.into(),
            score: 0,
            num_chapters: total,
            cover_url: None,
            alt_titles: Vec::new(),
        }
    }

    fn origin(series: &str, mal_id: Option<u32>) -> SeriesOrigin {
        SeriesOrigin {
            series: series.into(),
            mal_id,
            source_id: "src".into(),
            source_name: "Source".into(),
            manga_id: format!("m-{series}"),
            manga_title: series.into(),
            cover_url: None,
        }
    }

    fn m(series: &str, id: Option<u32>, user: bool, flagged: bool) -> (String, ServerMatch) {
        (
            series.to_string(),
            ServerMatch {
                series: series.into(),
                mal_id: id,
                user,
                flagged,
            },
        )
    }

    #[test]
    fn every_shelf_status_is_listed_and_dropped_is_not() {
        let list = [
            e(1, "Reading One", 12, 40, "reading"),
            e(2, "Held", 3, 24, "on_hold"),
            e(3, "Later", 0, 18, "plan_to_read"),
            e(4, "Done", 31, 31, "completed"),
            e(5, "Gone", 2, 10, "dropped"),
        ];
        let shelf = build_shelf(&list, &BTreeSet::new(), &BTreeMap::new(), &[]);
        let ids: Vec<u32> = shelf.iter().map(|s| s.mal_id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4], "status order, dropped left out");
    }

    #[test]
    fn a_series_on_this_device_shows_as_itself_not_twice() {
        let list = [
            e(1, "Here", 5, 9, "reading"),
            e(2, "Elsewhere", 1, 9, "reading"),
        ];
        let shelf = build_shelf(&list, &BTreeSet::from([1]), &BTreeMap::new(), &[]);
        assert_eq!(shelf.len(), 1);
        assert_eq!(shelf[0].mal_id, 2);
    }

    #[test]
    fn added_removed_and_status_changes_follow_the_list() {
        let none = BTreeSet::new();
        let before = build_shelf(
            &[e(1, "A", 1, 9, "reading"), e(2, "B", 0, 9, "plan_to_read")],
            &none,
            &BTreeMap::new(),
            &[],
        );
        assert_eq!(before.len(), 2);
        // B removed from MAL, C added, A completed.
        let after = build_shelf(
            &[e(1, "A", 9, 9, "completed"), e(3, "C", 0, 0, "reading")],
            &none,
            &BTreeMap::new(),
            &[],
        );
        let ids: Vec<u32> = after.iter().map(|s| s.mal_id).collect();
        assert_eq!(
            ids,
            vec![3, 1],
            "C (reading) before A (now completed); B gone"
        );
        assert_eq!(after[1].status_label(), "Completed");
        assert_eq!(after[1].next_label(), "completed on MAL");
    }

    #[test]
    fn progress_reads_from_mal() {
        let shelf = build_shelf(
            &[e(1, "A", 12, 40, "reading"), e(2, "B", 57, 0, "reading")],
            &BTreeSet::new(),
            &BTreeMap::new(),
            &[],
        );
        assert_eq!(shelf[0].progress_label(), "Ch 12 of 40");
        assert_eq!(shelf[0].next_label(), "next: Chapter 13");
        assert!((shelf[0].pct() - 0.3).abs() < 1e-6);
        assert_eq!(shelf[1].progress_label(), "Ch 57", "ongoing: no total");
        assert_eq!(shelf[1].pct(), 0.0);
        assert_eq!(shelf[1].start_chapter(), 58);
    }

    #[test]
    fn a_completed_series_starts_at_its_last_chapter() {
        let shelf = build_shelf(
            &[e(1, "A", 31, 31, "completed")],
            &BTreeSet::new(),
            &BTreeMap::new(),
            &[],
        );
        assert_eq!(shelf[0].start_chapter(), 31);
        let fresh = build_shelf(
            &[e(2, "B", 0, 18, "plan_to_read")],
            &BTreeSet::new(),
            &BTreeMap::new(),
            &[],
        );
        assert_eq!(fresh[0].start_chapter(), 1);
    }

    #[test]
    fn origins_say_where_to_download_and_flags_go_to_the_picker() {
        let list = [
            e(1, "Confident", 2, 9, "reading"),
            e(2, "Flagged", 2, 9, "reading"),
            e(3, "Unknown", 2, 9, "reading"),
            e(4, "Picked", 2, 9, "reading"),
        ];
        let matches: BTreeMap<_, _> = [
            m("Confident", Some(1), false, false),
            m("Flagged", Some(2), false, true),
            // The user picked 4 for a folder a device had mapped to 99.
            m("Picked", Some(4), true, false),
        ]
        .into();
        let origins = [
            origin("Confident", Some(1)),
            origin("Flagged", None),
            origin("Picked", Some(99)),
        ];
        let shelf = build_shelf(&list, &BTreeSet::new(), &matches, &origins);
        let by = |id: u32| shelf.iter().find(|s| s.mal_id == id).unwrap();
        assert_eq!(by(1).origin.as_ref().unwrap().series, "Confident");
        assert!(!by(1).needs_pick());
        assert!(by(2).flagged && by(2).needs_pick(), "flagged → picker");
        assert!(
            by(3).origin.is_none() && by(3).needs_pick(),
            "no source → picker"
        );
        assert_eq!(
            by(4).origin.as_ref().unwrap().series,
            "Picked",
            "user pick wins"
        );
        assert!(!by(4).needs_pick());
    }

    #[test]
    fn origins_parse_and_drop_malformed_rows() {
        let body = r#"{"origins":[
            {"series":"A","mal_id":7,"source_id":"s","source_name":"S","manga_id":"m","manga_title":"A","cover_url":"https://x/c.jpg"},
            {"series":"B","mal_id":null,"source_id":"s","manga_id":"m2"},
            {"series":"","source_id":"s","manga_id":"m"},
            {"series":"C","source_id":"","manga_id":"m"}]}"#;
        let o = parse_origins(body);
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].mal_id, Some(7));
        assert_eq!(o[0].cover_url.as_deref(), Some("https://x/c.jpg"));
        assert_eq!(o[1].mal_id, None);
        assert!(parse_origins(r#"{"entries":[]}"#).is_empty(), "older site");
        let rows = origins_rows(&o);
        assert_eq!(rows[0]["series_key"], "A");
        assert_eq!(rows[1]["mal_id"], serde_json::Value::Null);
    }

    #[test]
    fn a_search_tries_the_mal_title_then_english_and_synonyms_once_each() {
        let mut entry = build_shelf(
            &[MalEntry {
                alt_titles: vec![
                    "Tidewater  Saga".into(),
                    "The Tide Saga".into(),
                    " ".into(),
                    "the tide saga".into(),
                ],
                ..e(1, "Tidewater Saga", 2, 9, "reading")
            }],
            &BTreeSet::new(),
            &BTreeMap::new(),
            &[],
        )
        .remove(0);
        assert_eq!(entry.search_titles(), ["Tidewater Saga", "The Tide Saga"]);
        entry.alt_titles.clear();
        assert_eq!(entry.search_titles(), ["Tidewater Saga"]);
    }

    #[test]
    fn local_series_carry_mals_status_and_count() {
        let list = [
            e(1, "Harbor", 8, 30, "reading"),
            e(2, "Orchard", 8, 8, "completed"),
        ];
        let mapped = [
            ("Harbor Lights".to_string(), 1),
            ("Not Listed".to_string(), 99),
        ];
        let got = local_progress(&list, &mapped);
        assert_eq!(got.len(), 1);
        let h = &got["Harbor Lights"];
        assert_eq!(h.progress_label(), "Ch 8 of 30");
        assert_eq!(h.status_label(), "Reading");
        assert!(h.origin.is_none());
    }
}
