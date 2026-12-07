//! Which chapter number a chapter file is, for MyAnimeList progress sync.
//!
//! MyAnimeList counts progress as "chapters read" (a single number per
//! series), while gideon keeps a reading position per chapter *file*. To move
//! between the two, every chapter file in a series needs a number. Downloads
//! are named after the source's chapter label ("Chapter 12", "Vol. 2 Ch.
//! 12.5 - Title"), and sideloads usually carry the number somewhere too, so
//! the number is read from the name; when a series has files the parser can't
//! number confidently, the whole series falls back to reading order (1, 2, 3
//! in natural sort) — mixing the two would put chapters out of order.

/// The chapter number in a chapter file name (extension optional), or `None`
/// when the name doesn't say. Prefers an explicit chapter marker ("ch",
/// "chapter", "c", "#", "第"); with none, takes the last number that isn't a
/// volume number. A name that only gives a volume is `None` — a volume is not
/// a chapter.
pub fn chapter_number(file_name: &str) -> Option<f32> {
    let stem = file_name
        .rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("cbz"))
        .map_or(file_name, |(s, _)| s);
    let lower = stem.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();

    // Every number in the name with what immediately precedes it.
    let mut numbers: Vec<(String, f32)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let text: String = chars[start..i].iter().collect();
            let prefix: String = chars[..start].iter().collect();
            if let Ok(n) = text.parse::<f32>() {
                numbers.push((prefix, n));
            }
        } else {
            i += 1;
        }
    }

    let marker = |prefix: &str| {
        let p = prefix.trim_end_matches([' ', '.', '_', '-', ':']);
        p.ends_with("chapter")
            || p.ends_with("chap")
            || p.ends_with("ch")
            || p.ends_with('#')
            || p.ends_with('第')
            || (p.ends_with('c') && !p[..p.len() - 1].ends_with(|c: char| c.is_alphabetic()))
    };
    let volume = |prefix: &str| {
        let p = prefix.trim_end_matches([' ', '.', '_', '-', ':']);
        p.ends_with("vol") || p.ends_with("volume") || p.ends_with('v') && !p.ends_with("ev")
    };

    if let Some((_, n)) = numbers.iter().find(|(p, _)| marker(p)) {
        return Some(*n);
    }
    numbers
        .iter()
        .rev()
        .find(|(p, _)| !volume(p))
        .map(|(_, n)| *n)
}

/// Chapter numbers for a series' chapter files, given in natural (reading)
/// order. Downloads are named after the source's own chapter number
/// ("Chapter 10.5"), so a name's number is used as-is — that is what maps
/// MyAnimeList's "12 read" onto the file numbered 12, not the twelfth file.
/// An unnumbered file between numbered ones (an extra, an omake) takes its
/// predecessor's number plus a sliver, so it sorts after it without counting
/// as a new chapter. Only when no file has a number at all (volumes, odd
/// sideloads) does the series fall back to reading order, 1-based.
pub fn chapter_numbers(names_in_order: &[&str]) -> Vec<f32> {
    let parsed: Vec<Option<f32>> = names_in_order.iter().map(|n| chapter_number(n)).collect();
    if parsed.iter().all(Option::is_none) {
        return (1..=names_in_order.len()).map(|n| n as f32).collect();
    }
    let mut out = Vec::with_capacity(parsed.len());
    let mut prev = 0.0f32;
    for p in parsed {
        let n = p.unwrap_or(prev + 0.01);
        out.push(n);
        prev = n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_common_download_and_sideload_names() {
        assert_eq!(chapter_number("Chapter 12.cbz"), Some(12.0));
        assert_eq!(chapter_number("Ch. 12.5"), Some(12.5));
        assert_eq!(
            chapter_number("Vol. 3 Ch. 25 - The Eclipse.cbz"),
            Some(25.0)
        );
        assert_eq!(chapter_number("c012.cbz"), Some(12.0));
        assert_eq!(chapter_number("One Piece 1001.cbz"), Some(1001.0));
        assert_eq!(chapter_number("#7"), Some(7.0));
        assert_eq!(chapter_number("第3話"), Some(3.0));
        assert_eq!(chapter_number("012"), Some(12.0));
    }

    #[test]
    fn a_volume_alone_is_not_a_chapter() {
        assert_eq!(chapter_number("Vol. 3.cbz"), None);
        assert_eq!(chapter_number("vol1"), None);
        assert_eq!(chapter_number("Oneshot.cbz"), None);
    }

    #[test]
    fn series_numbers_come_from_the_names_even_when_partly_downloaded() {
        // A partial download: MAL's 12 must be the file numbered 12.
        assert_eq!(
            chapter_numbers(&["Chapter 12", "Chapter 13", "Chapter 14"]),
            vec![12.0, 13.0, 14.0]
        );
        // Decimal chapters keep their place.
        assert_eq!(
            chapter_numbers(&["Chapter 10", "Chapter 10.5", "Chapter 11"]),
            vec![10.0, 10.5, 11.0]
        );
        // An unnumbered extra rides with its predecessor; it never shifts the rest.
        let n = chapter_numbers(&["Chapter 1", "Extra", "Chapter 3"]);
        assert_eq!((n[0], n[2]), (1.0, 3.0));
        assert!(n[1] > 1.0 && n[1].floor() == 1.0);
        // Nothing numbered at all: reading order.
        assert_eq!(chapter_numbers(&["vol1", "vol2"]), vec![1.0, 2.0]);
        assert!(chapter_numbers(&[]).is_empty());
    }
}
