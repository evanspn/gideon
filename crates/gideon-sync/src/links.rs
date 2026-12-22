//! Where each library folder comes from online.
//!
//! Progress is keyed by path ("Berserk/Chapter 337.cbz"), which a device that
//! never downloaded the series can't turn into something to read. Every
//! device therefore sends the origin its series index records for a folder
//! (`series_links`, migration 0009), and one that wants to carry on a series
//! it doesn't have reads them back from [`load_cloud`].
//!
//! A link isn't progress: there is no "furthest". The last device to record
//! a *different* origin wins, and a device sends each origin only once, so
//! two devices that got one folder from two sources don't take turns.

use std::collections::BTreeMap;
use std::path::Path;

use gideon_core::SeriesIndex;
use serde::{Deserialize, Serialize};

/// The account's links as last pulled, beside the progress store.
pub const CLOUD_LINKS_FILE: &str = "cloud_links.json";

/// One `series_links` row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesLink {
    pub series_key: String,
    pub source_id: String,
    #[serde(default)]
    pub source_name: String,
    pub manga_id: String,
    #[serde(default)]
    pub manga_title: String,
    #[serde(default)]
    pub cover_url: Option<String>,
}

impl SeriesLink {
    fn origin(&self) -> String {
        format!("{}\n{}", self.source_id, self.manga_id)
    }

    /// Whether the table's checks take it. One refused row would fail the
    /// whole batch, every sync.
    fn storable(&self) -> bool {
        let fits = |s: &str, max: usize| (1..=max).contains(&s.chars().count());
        fits(&self.series_key, 1024) && fits(&self.source_id, 256) && fits(&self.manga_id, 2048)
    }
}

/// The links in this device's index that the account hasn't been sent.
/// `pushed` is [`crate::SyncState::links_pushed`].
pub fn pending_links(index: &SeriesIndex, pushed: &BTreeMap<String, String>) -> Vec<SeriesLink> {
    let clip = |s: &str, max: usize| s.chars().take(max).collect::<String>();
    index
        .iter()
        .filter(|(_, s)| !s.stand_in)
        .map(|(dir, s)| SeriesLink {
            series_key: dir.to_string(),
            source_id: s.source_id.clone(),
            source_name: clip(&s.source_name, 256),
            manga_id: s.manga_id.clone(),
            manga_title: clip(&s.manga_title, 1024),
            cover_url: s.cover_url.clone().filter(|u| u.chars().count() <= 2048),
        })
        // A sideloaded series is in the index for its metadata alone.
        .filter(SeriesLink::storable)
        .filter(|l| pushed.get(&l.series_key) != Some(&l.origin()))
        .collect()
}

/// Remember `sent` as sent.
pub fn mark_pushed(sent: &[SeriesLink], pushed: &mut BTreeMap<String, String>) {
    for l in sent {
        pushed.insert(l.series_key.clone(), l.origin());
    }
}

/// The account's links as last pulled into `gideon_dir`; empty when none
/// ever were.
pub fn load_cloud(gideon_dir: &Path) -> Vec<SeriesLink> {
    std::fs::read(gideon_dir.join(CLOUD_LINKS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gideon_core::SeriesRef;

    fn index(source: &str) -> SeriesIndex {
        let mut index = SeriesIndex::default();
        index.record(
            "Berserk",
            SeriesRef {
                source_id: source.into(),
                manga_id: "m1".into(),
                ..Default::default()
            },
        );
        // In the index for its metadata, from no source.
        index.record("Sideloaded", SeriesRef::default());
        index
    }

    #[test]
    fn an_origin_is_sent_once_and_again_only_when_it_changes() {
        let mut pushed = BTreeMap::new();
        let first = pending_links(&index("a"), &pushed);
        assert_eq!(first.len(), 1, "a series from no source has no link");
        mark_pushed(&first, &mut pushed);
        assert!(pending_links(&index("a"), &pushed).is_empty());
        assert_eq!(pending_links(&index("b"), &pushed)[0].source_id, "b");
    }
}
