//! Minimal `ComicInfo.xml` metadata parsing.
//!
//! ComicInfo.xml is the de-facto metadata standard for comic archives
//! (originating from ComicRack). We only extract the fields gideon needs
//! for display and library bookkeeping.

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::epub::{decode_entities, entity_text};

/// The elements read, all directly under the root.
const FIELDS: [&str; 8] = [
    "Title",
    "Series",
    "Number",
    "Volume",
    "Writer",
    "Summary",
    "PageCount",
    "Manga",
];

/// Parsed subset of ComicInfo.xml.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ComicInfo {
    pub title: Option<String>,
    pub series: Option<String>,
    pub number: Option<String>,
    pub volume: Option<String>,
    pub writer: Option<String>,
    pub summary: Option<String>,
    pub page_count: Option<u32>,
    /// `Manga`: "Yes", "No", or "YesAndRightToLeft" (read right to left).
    pub manga: Option<String>,
}

impl ComicInfo {
    /// Parse ComicInfo XML. Unknown elements are ignored.
    pub fn parse(xml: &str) -> Result<Self, quick_xml::Error> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().allow_dangling_amp = true;

        let mut info = ComicInfo::default();
        let mut current: Option<&'static str> = None;
        let mut text = String::new();

        loop {
            match reader.read_event()? {
                Event::Start(e) => {
                    // Markup inside a field is part of its text.
                    let name = e.name();
                    if let Some(f) = FIELDS.iter().find(|f| f.as_bytes() == name.as_ref()) {
                        current = Some(f);
                        text.clear();
                    }
                }
                Event::Text(t) => text.push_str(&decode_entities(&t.decode()?)),
                Event::GeneralRef(r) => text.push_str(&entity_text(&r)),
                Event::End(e) if current.is_some_and(|f| f.as_bytes() == e.name().as_ref()) => {
                    let text = std::mem::take(&mut text).trim().to_string();
                    if let Some(tag) = current.take().filter(|_| !text.is_empty()) {
                        match tag {
                            "Title" => info.title = Some(text),
                            "Series" => info.series = Some(text),
                            "Number" => info.number = Some(text),
                            "Volume" => info.volume = Some(text),
                            "Writer" => info.writer = Some(text),
                            "Summary" => info.summary = Some(text),
                            "PageCount" => info.page_count = text.parse().ok(),
                            "Manga" => info.manga = Some(text),
                            _ => {}
                        }
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }

        Ok(info)
    }

    /// Human-friendly title combining series and chapter title when both exist.
    pub fn display_title(&self) -> Option<String> {
        match (&self.series, &self.title) {
            (Some(series), Some(title)) if series != title => Some(format!("{series} — {title}")),
            (Some(series), _) => Some(series.clone()),
            (None, Some(title)) => Some(title.clone()),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_fields() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
            <ComicInfo xmlns:xsd="http://www.w3.org/2001/XMLSchema">
              <Title>The Beginning</Title>
              <Series>Berserk</Series>
              <Number>1</Number>
              <Volume>1</Volume>
              <Writer>Kentaro Miura</Writer>
              <Summary>Guts &amp; the Band of the Hawk.</Summary>
              <PageCount>220</PageCount>
              <UnknownTag>ignored</UnknownTag>
            </ComicInfo>"#;

        let info = ComicInfo::parse(xml).unwrap();
        assert_eq!(info.title.as_deref(), Some("The Beginning"));
        assert_eq!(info.series.as_deref(), Some("Berserk"));
        assert_eq!(info.number.as_deref(), Some("1"));
        assert_eq!(info.volume.as_deref(), Some("1"));
        assert_eq!(info.writer.as_deref(), Some("Kentaro Miura"));
        assert_eq!(
            info.summary.as_deref(),
            Some("Guts & the Band of the Hawk.")
        );
        assert_eq!(info.page_count, Some(220));
    }

    #[test]
    fn the_manga_field_carries_the_reading_direction() {
        let xml = "<ComicInfo><Manga>YesAndRightToLeft</Manga></ComicInfo>";
        let info = ComicInfo::parse(xml).unwrap();
        assert_eq!(info.manga.as_deref(), Some("YesAndRightToLeft"));
    }

    #[test]
    fn empty_document_yields_defaults() {
        let info = ComicInfo::parse("<ComicInfo/>").unwrap();
        assert_eq!(info, ComicInfo::default());
        assert_eq!(info.display_title(), None);
    }

    #[test]
    fn display_title_combinations() {
        let both = ComicInfo {
            series: Some("Naruto".into()),
            title: Some("Enter Sasuke".into()),
            ..Default::default()
        };
        assert_eq!(
            both.display_title().as_deref(),
            Some("Naruto — Enter Sasuke")
        );

        let same = ComicInfo {
            series: Some("Naruto".into()),
            title: Some("Naruto".into()),
            ..Default::default()
        };
        assert_eq!(same.display_title().as_deref(), Some("Naruto"));

        let only_title = ComicInfo {
            title: Some("Oneshot".into()),
            ..Default::default()
        };
        assert_eq!(only_title.display_title().as_deref(), Some("Oneshot"));
    }

    #[test]
    fn entities_and_a_lone_ampersand_keep_the_text_whole() {
        let xml = "<ComicInfo><Title> Tom &amp; Jerry&#8217;s A&B </Title><Series></Series><Summary>One <i>two</i> three</Summary>\
                   <Writer>&unknown; name</Writer></ComicInfo>";
        let info = ComicInfo::parse(xml).unwrap();
        assert_eq!(info.title.as_deref(), Some("Tom & Jerry’s A&B"));
        assert_eq!(info.series, None);
        assert_eq!(info.summary.as_deref(), Some("One two three"));
        assert_eq!(info.writer.as_deref(), Some("&unknown; name"));
    }
}
