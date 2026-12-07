//! Read CBZ and EPUB files written by a different ZIP implementation than
//! the `zip` crate gideon reads them with, so a `zip` upgrade is checked
//! against archives as they arrive in the field rather than only against
//! round-trips through itself.
//!
//! Both fixtures were made with Info-ZIP `zip` 3.0 (macOS). `fixture.cbz`
//! was streamed through a pipe, so its entries use data descriptors
//! ("extended local headers"); both carry Info-ZIP's UT/ux extra fields and
//! directory entries. `fixture.epub` stores `mimetype` first, uncompressed.

use std::fs::File;
use std::path::PathBuf;

use gideon_core::zipread::{SeekFile, ZipSource};
use gideon_core::{upload, CbzDocument, UploadKind};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn info_zip_cbz_reads_pages_in_order_with_comic_info() {
    let path = fixture("fixture.cbz");
    let mut cbz = CbzDocument::open(&path).unwrap();

    // Directory entry and notes.txt are skipped; pages sort naturally.
    assert_eq!(
        cbz.page_names(),
        ["Vol 1/page1.png", "Vol 1/page2.png", "Vol 1/page10.png"]
    );
    let info = cbz.comic_info().expect("ComicInfo.xml parsed");
    assert_eq!(info.series.as_deref(), Some("Fixture Series"));

    let sizes: Vec<(u32, u32)> = (0..cbz.page_count())
        .map(|i| {
            let img = cbz.decode_page(i).unwrap();
            (img.width(), img.height())
        })
        .collect();
    assert_eq!(sizes, [(2, 3), (3, 5), (4, 6)]);

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        upload::classify("fixture.cbz", &bytes).unwrap(),
        UploadKind::Cbz
    );
}

#[test]
fn info_zip_epub_opens_with_the_strict_reader() {
    // The lenient fallback would hide a regression in the zip crate.
    let source = ZipSource::open(SeekFile::open(&fixture("fixture.epub")).unwrap()).unwrap();
    assert!(matches!(source, ZipSource::Strict(_)));
    let mut names = source.names();
    names.sort();
    assert!(names.contains(&"OEBPS/Text/ch1.xhtml".to_owned()));

    let archive = zip::ZipArchive::new(File::open(fixture("fixture.epub")).unwrap()).unwrap();
    let text = gideon_core::epub::load_from(archive).unwrap();
    assert_eq!(text.title.as_deref(), Some("Fixture Book"));
}

#[test]
fn info_zip_epub_loads_metadata_chapters_toc_and_cover() {
    let path = fixture("fixture.epub");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        upload::classify("fixture.epub", &bytes).unwrap(),
        UploadKind::Epub
    );
    let meta = upload::epub_meta(&bytes);
    assert_eq!(meta.title.as_deref(), Some("Fixture Book"));
    assert_eq!(meta.author.as_deref(), Some("Gideon Tests"));

    let text = gideon_core::epub::load(&path).unwrap();
    assert_eq!(text.title.as_deref(), Some("Fixture Book"));
    assert_eq!(text.author.as_deref(), Some("Gideon Tests"));
    assert_eq!(text.chapters.len(), 2);
    assert_eq!(text.chapters[0].title.as_deref(), Some("Chapter 1"));
    let toc: Vec<&str> = text.toc.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(toc, ["First Chapter", "Second Chapter"]);

    let cover = gideon_core::epub::cover_image(&path).expect("cover found");
    assert_eq!(gideon_core::epub::image_dimensions(&cover), Some((6, 8)));
}
