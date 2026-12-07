//! Adding files dropped on the desktop window to the library: a `.cbz`
//! is copied into the manga library, a `.epub` or `.pdf` into the books
//! folder. Nothing is moved or overwritten: the original stays where it
//! was, and a file whose name is already taken is skipped.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The first file the newest import into each library added, as the
/// Library names it (its path under the manga library or the books folder)
/// and whether it is manga. The window imports off the UI thread and its
/// event carries only counts; the app takes this when the event arrives,
/// to select what came.
static LAST_IMPORT: Mutex<Vec<(PathBuf, bool, String)>> = Mutex::new(Vec::new());

/// What the newest import into `library` added first, once.
pub fn take_last_import(library: &Path) -> Option<(bool, String)> {
    let mut last = LAST_IMPORT.lock().ok()?;
    let i = last.iter().position(|(lib, ..)| lib == library)?;
    let (_, manga, key) = last.remove(i);
    Some((manga, key))
}

/// Record what an import into `library` added first (`None`: nothing).
pub fn set_last_import(library: &Path, item: Option<(bool, String)>) {
    if let Ok(mut last) = LAST_IMPORT.lock() {
        last.retain(|(lib, ..)| lib != library);
        if let Some((manga, key)) = item {
            last.push((library.to_path_buf(), manga, key));
        }
    }
}

/// What an import did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Imported {
    /// CBZs copied into the manga library.
    pub manga: usize,
    /// EPUBs and PDFs copied into the books folder.
    pub books: usize,
    /// Files left alone, with why.
    pub skipped: Vec<(PathBuf, &'static str)>,
}

/// Where `file` belongs: the manga library or the books folder, or `None`
/// for a kind gideon does not read.
fn destination(file: &Path, library: &Path, books: &Path) -> Option<(PathBuf, bool)> {
    let ext = file.extension()?.to_str()?.to_ascii_lowercase();
    let (dir, manga) = match ext.as_str() {
        // A loose CBZ at the library root is its own card.
        "cbz" => (library, true),
        "epub" | "pdf" => (books, false),
        _ => return None,
    };
    Some((dir.join(file.file_name()?), manga))
}

/// Copy each of `files` to where it belongs.
pub fn import_files(files: &[PathBuf], library: &Path, books: &Path) -> Imported {
    let mut out = Imported::default();
    set_last_import(library, None);
    for file in files {
        let Some((target, manga)) = destination(file, library, books) else {
            out.skipped
                .push((file.clone(), "not a .cbz, .epub or .pdf"));
            continue;
        };
        if !file.is_file() {
            out.skipped.push((file.clone(), "not a file"));
            continue;
        }
        if target.exists() {
            out.skipped.push((file.clone(), "already in the library"));
            continue;
        }
        let copied = target
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| copy_atomically(file, &target));
        if copied.is_ok() && out.manga + out.books == 0 {
            if let Some(name) = target.file_name() {
                set_last_import(library, Some((manga, name.to_string_lossy().into_owned())));
            }
        }
        match copied {
            Ok(()) if manga => out.manga += 1,
            Ok(()) => out.books += 1,
            Err(e) => {
                eprintln!("gideon: couldn't import {}: {e}", file.display());
                out.skipped.push((file.clone(), "copy failed"));
            }
        }
    }
    out
}

/// Copy to a temporary name beside `to`, then rename: a scan never sees a
/// half-copied archive.
fn copy_atomically(from: &Path, to: &Path) -> std::io::Result<()> {
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = to.with_file_name(format!(".{name}.importing"));
    std::fs::copy(from, &tmp)?;
    std::fs::rename(&tmp, to).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_where_they_belong_and_nothing_is_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, lib, books) = (
            tmp.path().join("src"),
            tmp.path().join("Manga"),
            tmp.path().join("Books"),
        );
        std::fs::create_dir_all(&src).unwrap();
        for name in ["One.CBZ", "Two.epub", "Three.pdf", "notes.txt"] {
            std::fs::write(src.join(name), name).unwrap();
        }
        let files: Vec<PathBuf> = ["One.CBZ", "Two.epub", "Three.pdf", "notes.txt", "gone.cbz"]
            .iter()
            .map(|n| src.join(n))
            .collect();
        let got = import_files(&files, &lib, &books);
        assert_eq!((got.manga, got.books), (1, 2));
        assert_eq!(got.skipped.len(), 2, "{:?}", got.skipped);
        assert_eq!(
            std::fs::read_to_string(lib.join("One.CBZ")).unwrap(),
            "One.CBZ"
        );
        assert!(books.join("Two.epub").is_file() && books.join("Three.pdf").is_file());
        assert!(src.join("One.CBZ").is_file(), "copied, not moved");
        // Again: everything is already there.
        std::fs::write(src.join("One.CBZ"), "changed").unwrap();
        let again = import_files(&files[..1], &lib, &books);
        assert_eq!(again.manga, 0);
        assert_eq!(
            std::fs::read_to_string(lib.join("One.CBZ")).unwrap(),
            "One.CBZ"
        );
        // No temporary files are left behind.
        assert!(std::fs::read_dir(&lib).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with('.')));
    }
}
