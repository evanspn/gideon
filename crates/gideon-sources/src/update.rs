//! Over-the-air updates from GitHub releases.
//!
//! gideon checks this repository's latest GitHub release, compares versions
//! semantically, downloads the `gideon-kobo-vX.Y.Z.zip` bundle and stages
//! the new binary next to the running one. The swap is a rename — applied
//! immediately when possible, or picked up on the next launch — so an
//! interrupted update can never leave a broken install (a hard-won lesson
//! from bobo's OTA history: "stream download into update ZIP", "do not
//! update on major bumps").

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::Url;

use crate::fetch::Fetcher;
use crate::{Error, Result};

/// Repository releases are checked against. Override with the
/// `GIDEON_UPDATE_REPO` environment variable (owner/name).
pub const DEFAULT_UPDATE_REPO: &str = "evanspn/gideon";

/// Name of the staged binary, next to the running one.
pub const STAGED_BINARY_NAME: &str = "gideon.new";

#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseInfo {
    /// Version without the leading `v`.
    pub version: String,
    pub tag: String,
    /// Download URL of the Kobo bundle asset.
    pub asset_url: Url,
    pub notes: Option<String>,
}

/// GitHub API response subset for /releases/latest.
#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<ApiAsset>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
}

/// URL of the GitHub API endpoint for the latest release of `repo`.
pub fn latest_release_url(repo: &str) -> Result<Url> {
    Ok(Url::parse(&format!(
        "https://api.github.com/repos/{repo}/releases/latest"
    ))?)
}

/// URL of the GitHub API endpoint listing `repo`'s releases, newest first.
/// Unlike `/releases/latest`, this enumerates the actual releases, so the
/// check can pick the highest version itself instead of trusting GitHub's
/// single "latest" pointer (which is mutable and served through a CDN that
/// can lag a fresh release).
pub fn releases_list_url(repo: &str) -> Result<Url> {
    Ok(Url::parse(&format!(
        "https://api.github.com/repos/{repo}/releases?per_page=30"
    ))?)
}

/// Base URL for release asset downloads. Defaults to github.com; tests and
/// mirrors can point elsewhere.
pub fn release_base() -> Url {
    std::env::var("GIDEON_UPDATE_BASE")
        .ok()
        .and_then(|raw| Url::parse(&raw).ok())
        .unwrap_or_else(|| Url::parse("https://github.com").expect("static url"))
}

/// URL of the `VERSION` asset on the latest release. GitHub serves
/// `releases/latest/download/<asset>` without the API — no rate limits and
/// no auth for public repos, which makes it the most reliable check from
/// devices.
pub fn version_asset_url(base: &Url, repo: &str) -> Result<Url> {
    Ok(base.join(&format!("{repo}/releases/latest/download/VERSION"))?)
}

/// URL of the Kobo bundle asset for `version` on the latest release.
pub fn bundle_asset_url(base: &Url, repo: &str, version: &str) -> Result<Url> {
    Ok(base.join(&format!(
        "{repo}/releases/latest/download/gideon-kobo-v{version}.zip"
    ))?)
}

/// Extract a semver from a VERSION asset. Lenient: finds the first token
/// that parses as `X.Y.Z` (so both "0.2.0" and "gideon 0.2.0 (abc123)"
/// work).
pub fn parse_version_asset(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    text.split_whitespace()
        .map(|token| token.trim_start_matches('v'))
        .find(|token| parse_semver(token).is_some())
        .map(str::to_owned)
}

/// Check for updates via the latest release's `VERSION` asset (primary
/// mechanism: no API, no rate limits, anonymous on public repos).
pub fn check_update_via_assets(
    fetcher: &dyn Fetcher,
    base: &Url,
    repo: &str,
    current_version: &str,
) -> Result<Option<ReleaseInfo>> {
    let body = fetcher.get(&version_asset_url(base, repo)?)?;
    let Some(version) = parse_version_asset(&body) else {
        return Err(Error::Fetch {
            url: version_asset_url(base, repo)?.to_string(),
            message: "VERSION asset did not contain a semantic version".into(),
        });
    };
    if !is_newer(current_version, &version) {
        return Ok(None);
    }
    Ok(Some(ReleaseInfo {
        tag: format!("v{version}"),
        asset_url: bundle_asset_url(base, repo, &version)?,
        version,
        notes: None,
    }))
}

/// Which release asset an updater installs: the Kobo bundle, or the macOS
/// desktop app's disk image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateAsset {
    KoboZip,
    MacDmg,
}

impl UpdateAsset {
    fn matches(self, name: &str) -> bool {
        match self {
            UpdateAsset::KoboZip => name.starts_with("gideon-kobo-") && name.ends_with(".zip"),
            UpdateAsset::MacDmg => {
                name.starts_with("gideon-desktop-macos-arm64-") && name.ends_with(".dmg")
            }
        }
    }

    /// The asset's file name in the release for `version`.
    pub fn file_name(self, version: &str) -> String {
        match self {
            UpdateAsset::KoboZip => format!("gideon-kobo-v{version}.zip"),
            UpdateAsset::MacDmg => format!("gideon-desktop-macos-arm64-v{version}.dmg"),
        }
    }
}

/// Check for updates via the latest release's `VERSION` asset, pointing at
/// `asset` on that release.
///
/// A release is published with the Kobo bundle, and the .dmg is added when the
/// Mac build is done. `VERSION-macos` is uploaded after the .dmg, so a release
/// without one has nothing for a Mac yet: `Ok(None)`, not an error.
pub fn check_update_via_assets_for(
    fetcher: &dyn Fetcher,
    base: &Url,
    repo: &str,
    current_version: &str,
    asset: UpdateAsset,
) -> Result<Option<ReleaseInfo>> {
    let release = check_update_via_assets(fetcher, base, repo, current_version)?;
    if asset == UpdateAsset::KoboZip || release.is_none() {
        return Ok(release);
    }
    let url = base.join(&format!("{repo}/releases/latest/download/VERSION-macos"))?;
    let body = match fetcher.get(&url) {
        Ok(body) => body,
        // The server answered, and has no such file.
        Err(Error::Fetch { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(version) = parse_version_asset(&body).filter(|v| is_newer(current_version, v)) else {
        return Ok(None);
    };
    Ok(Some(ReleaseInfo {
        tag: format!("v{version}"),
        // Pinned to the release: "latest" may move on to one with no .dmg.
        asset_url: base.join(&format!(
            "{repo}/releases/download/v{version}/{}",
            asset.file_name(&version)
        ))?,
        version,
        notes: None,
    }))
}

/// bobo's auto-install rule: only updates within the same major version are
/// installed automatically; major bumps need explicit consent.
pub fn is_auto_installable(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some((cur_major, ..)), Some((cand_major, ..))) => cur_major == cand_major,
        _ => false,
    }
}

/// Turn one API release into a [`ReleaseInfo`], or `None` when it's a
/// draft/prerelease, has no parseable version, or ships no `wanted` asset. The
/// asset URL is the release's own version-pinned `browser_download_url`, never
/// a `latest/download` link, so a download can't be served stale either.
fn release_info_from(release: &ApiRelease, wanted: UpdateAsset) -> Option<ReleaseInfo> {
    if release.draft || release.prerelease {
        return None;
    }
    let version = release.tag_name.trim_start_matches('v').to_string();
    parse_semver(&version)?;
    let asset = release.assets.iter().find(|a| wanted.matches(&a.name))?;
    Some(ReleaseInfo {
        version,
        tag: release.tag_name.clone(),
        asset_url: Url::parse(&asset.browser_download_url).ok()?,
        notes: release.body.clone().filter(|b| !b.trim().is_empty()),
    })
}

/// Parse a GitHub /releases/latest response into a [`ReleaseInfo`], looking
/// for the Kobo bundle asset. Returns `Ok(None)` for drafts/prereleases or
/// releases without a bundle.
pub fn parse_latest_release(body: &[u8]) -> Result<Option<ReleaseInfo>> {
    parse_latest_release_for(body, UpdateAsset::KoboZip)
}

/// [`parse_latest_release`] for any [`UpdateAsset`].
pub fn parse_latest_release_for(body: &[u8], asset: UpdateAsset) -> Result<Option<ReleaseInfo>> {
    let release: ApiRelease = serde_json::from_slice(body).map_err(|e| Error::ParseList {
        url: "releases/latest".into(),
        message: e.to_string(),
    })?;
    Ok(release_info_from(&release, asset))
}

/// Parse a GitHub /releases list and return the **highest-version** release
/// that ships a Kobo bundle and is newer than `current` — independent of which
/// release GitHub flags as "latest". `Ok(None)` when nothing beats `current`.
pub fn parse_release_list(body: &[u8], current: &str) -> Result<Option<ReleaseInfo>> {
    parse_release_list_for(body, current, UpdateAsset::KoboZip)
}

/// [`parse_release_list`] for any [`UpdateAsset`]: the highest release that
/// ships `asset` and is newer than `current`.
pub fn parse_release_list_for(
    body: &[u8],
    current: &str,
    asset: UpdateAsset,
) -> Result<Option<ReleaseInfo>> {
    let releases: Vec<ApiRelease> = serde_json::from_slice(body).map_err(|e| Error::ParseList {
        url: "releases".into(),
        message: e.to_string(),
    })?;
    let best = releases
        .iter()
        .filter_map(|r| release_info_from(r, asset))
        .filter_map(|info| parse_semver(&info.version).map(|v| (v, info)))
        .max_by_key(|(v, _)| *v)
        .map(|(_, info)| info);
    match best {
        Some(info) if is_newer(current, &info.version) => Ok(Some(info)),
        _ => Ok(None),
    }
}

/// Check for updates by enumerating the release list and taking the highest
/// version — the primary, cache-resilient mechanism. Robust against a stale
/// or unset GitHub "latest" pointer.
pub fn check_update_via_list(
    fetcher: &dyn Fetcher,
    repo: &str,
    current_version: &str,
) -> Result<Option<ReleaseInfo>> {
    check_update_via_list_for(fetcher, repo, current_version, UpdateAsset::KoboZip)
}

/// [`check_update_via_list`] for any [`UpdateAsset`].
pub fn check_update_via_list_for(
    fetcher: &dyn Fetcher,
    repo: &str,
    current_version: &str,
    asset: UpdateAsset,
) -> Result<Option<ReleaseInfo>> {
    let body = fetcher.get(&releases_list_url(repo)?)?;
    parse_release_list_for(&body, current_version, asset)
}

/// Semantic comparison: is `candidate` newer than `current`?
/// Pre-release suffixes are ignored for ordering (1.2.3-rc.1 == 1.2.3).
pub fn is_newer(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        // If either side is unparseable, never auto-update.
        _ => false,
    }
}

fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Check whether an update is available for `current_version`.
pub fn check_update(
    fetcher: &dyn Fetcher,
    repo: &str,
    current_version: &str,
) -> Result<Option<ReleaseInfo>> {
    check_update_for(fetcher, repo, current_version, UpdateAsset::KoboZip)
}

/// [`check_update`] for any [`UpdateAsset`].
pub fn check_update_for(
    fetcher: &dyn Fetcher,
    repo: &str,
    current_version: &str,
    asset: UpdateAsset,
) -> Result<Option<ReleaseInfo>> {
    let body = fetcher.get(&latest_release_url(repo)?)?;
    let Some(release) = parse_latest_release_for(&body, asset)? else {
        return Ok(None);
    };
    if is_newer(current_version, &release.version) {
        Ok(Some(release))
    } else {
        Ok(None)
    }
}

/// Download the release bundle and stage the new binary as
/// `<bin_dir>/gideon.new`. Validates that the extracted file is an ELF
/// executable before staging — a truncated or wrong download never reaches
/// the binary directory.
pub fn stage_update(
    fetcher: &dyn Fetcher,
    release: &ReleaseInfo,
    bin_dir: &Path,
) -> Result<PathBuf> {
    let bundle = fetcher.get(&release.asset_url)?;
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bundle)).map_err(crate::Error::Zip)?;

    // The bundle contains the binary as `gideon` (possibly under a
    // versioned directory).
    let entry_name = archive
        .file_names()
        .filter_map(std::result::Result::ok)
        .find(|n| n == "gideon" || n.ends_with("/gideon"))
        .map(std::borrow::Cow::into_owned)
        .ok_or_else(|| Error::Fetch {
            url: release.asset_url.to_string(),
            message: "bundle does not contain a 'gideon' binary".into(),
        })?;

    let mut binary = Vec::new();
    archive
        .by_name(&entry_name)
        .map_err(crate::Error::Zip)?
        .read_to_end(&mut binary)?;

    if binary.len() < 4 || &binary[..4] != b"\x7fELF" {
        return Err(Error::Fetch {
            url: release.asset_url.to_string(),
            message: "downloaded binary is not a valid ELF executable".into(),
        });
    }

    std::fs::create_dir_all(bin_dir)?;
    let staged = bin_dir.join(STAGED_BINARY_NAME);
    let tmp = bin_dir.join(".gideon.new.part");
    std::fs::write(&tmp, &binary)?;
    make_executable(&tmp)?;
    std::fs::rename(&tmp, &staged)?;
    Ok(staged)
}

/// Where a desktop update's disk image is saved: `<home>/Downloads`.
pub fn downloads_dir(home: &Path) -> PathBuf {
    home.join("Downloads")
}

/// Download the release's macOS disk image into `downloads_dir` as
/// `gideon-desktop-macos-arm64-vX.Y.Z.dmg`. The bytes land in a hidden
/// `.part` file first and are renamed only once they look like a whole disk
/// image (a UDIF image ends in a 512-byte `koly` trailer), so a cut-off
/// download never sits there under the real name. Nothing is installed: the
/// user drags the app into Applications from the opened image.
pub fn download_dmg(
    fetcher: &dyn Fetcher,
    release: &ReleaseInfo,
    downloads_dir: &Path,
) -> Result<PathBuf> {
    let bytes = fetcher.get(&release.asset_url)?;
    save_dmg(release, &bytes, downloads_dir)
}

/// The second half of [`download_dmg`], for bytes fetched some other way
/// (with progress, see [`crate::UreqFetcher::get_with_transfer`]): check
/// they are a whole disk image, then save them under the release's name.
pub fn save_dmg(release: &ReleaseInfo, bytes: &[u8], downloads_dir: &Path) -> Result<PathBuf> {
    let trailer = bytes.len().checked_sub(512).map(|at| &bytes[at..at + 4]);
    if trailer != Some(b"koly".as_slice()) {
        return Err(Error::Fetch {
            url: release.asset_url.to_string(),
            message: "downloaded file is not a complete disk image".into(),
        });
    }
    std::fs::create_dir_all(downloads_dir)?;
    let name = UpdateAsset::MacDmg.file_name(&release.version);
    let part = downloads_dir.join(format!(".{name}.part"));
    std::fs::write(&part, bytes)?;
    let path = downloads_dir.join(name);
    std::fs::rename(&part, &path)?;
    Ok(path)
}

/// If a staged update exists in `bin_dir`, swap it into place. The old
/// binary is kept as `gideon.old` as a manual rollback. Returns `true` when
/// an update was applied. Call this at startup and after staging.
pub fn apply_staged(bin_dir: &Path) -> Result<bool> {
    let staged = bin_dir.join(STAGED_BINARY_NAME);
    if !staged.exists() {
        return Ok(false);
    }
    let current = bin_dir.join("gideon");
    let old = bin_dir.join("gideon.old");

    if current.exists() {
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&current, &old)?;
    }
    std::fs::rename(&staged, &current)?;
    Ok(true)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::FakeFetcher;
    use std::io::Write;

    const API_URL: &str = "https://api.github.com/repos/evanspn/gideon/releases/latest";

    fn release_json(tag: &str, asset_name: &str) -> String {
        format!(
            r#"{{
                "tag_name": "{tag}",
                "body": "notes here",
                "draft": false,
                "prerelease": false,
                "assets": [
                    {{"name": "{asset_name}",
                      "browser_download_url": "https://github.com/evanspn/gideon/releases/download/{tag}/{asset_name}"}}
                ]
            }}"#
        )
    }

    fn fake_bundle(binary: &[u8]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("gideon-kobo-v9.9.9/INSTALL.md", opts)
            .unwrap();
        zip.write_all(b"docs").unwrap();
        zip.start_file("gideon-kobo-v9.9.9/gideon", opts).unwrap();
        zip.write_all(binary).unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn semver_comparison() {
        assert!(is_newer("0.1.0", "0.1.1"));
        assert!(is_newer("0.1.9", "0.2.0"));
        assert!(is_newer("0.9.9", "1.0.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("v0.1.0", "v0.1.1"));
        // Pre-release/build suffixes don't break parsing.
        assert!(is_newer("0.1.0", "0.1.1-rc.1"));
        // Garbage never updates.
        assert!(!is_newer("0.1.0", "latest"));
        assert!(!is_newer("???", "0.2.0"));
    }

    /// A releases-list JSON with the given `(tag, has_bundle)` entries, in the
    /// order GitHub would return them (newest first, but order must not
    /// matter to the picker).
    fn release_list_json(entries: &[(&str, bool)]) -> String {
        let items: Vec<String> = entries
            .iter()
            .map(|(tag, has_bundle)| {
                let assets = if *has_bundle {
                    format!(
                        r#"[{{"name": "gideon-kobo-{tag}.zip",
                              "browser_download_url": "https://github.com/evanspn/gideon/releases/download/{tag}/gideon-kobo-{tag}.zip"}}]"#
                    )
                } else {
                    "[]".to_string()
                };
                format!(
                    r#"{{"tag_name": "{tag}", "body": "notes", "draft": false, "prerelease": false, "assets": {assets}}}"#
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    #[test]
    fn release_list_picks_the_highest_version_not_the_first() {
        // GitHub's "latest" pointer is irrelevant: the picker takes the
        // highest bundled version even if it isn't first in the list.
        let body = release_list_json(&[("v0.1.90", true), ("v0.1.92", true), ("v0.1.91", true)]);
        let info = parse_release_list(body.as_bytes(), "0.1.90")
            .unwrap()
            .expect("a newer release");
        assert_eq!(info.version, "0.1.92");
        assert!(info
            .asset_url
            .as_str()
            .ends_with("v0.1.92/gideon-kobo-v0.1.92.zip"));
    }

    #[test]
    fn release_list_ignores_versions_without_a_bundle() {
        // The highest version has no Kobo bundle (e.g. assets still
        // uploading) → fall to the highest one that does.
        let body = release_list_json(&[("v0.1.93", false), ("v0.1.92", true)]);
        let info = parse_release_list(body.as_bytes(), "0.1.90")
            .unwrap()
            .expect("the highest bundled release");
        assert_eq!(info.version, "0.1.92");
    }

    #[test]
    fn release_list_returns_none_when_nothing_is_newer() {
        let body = release_list_json(&[("v0.1.92", true), ("v0.1.91", true)]);
        assert!(parse_release_list(body.as_bytes(), "0.1.92")
            .unwrap()
            .is_none());
    }

    #[test]
    fn parses_release_with_kobo_bundle() {
        let info =
            parse_latest_release(release_json("v0.2.0", "gideon-kobo-v0.2.0.zip").as_bytes())
                .unwrap()
                .unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.tag, "v0.2.0");
        assert!(info.asset_url.as_str().ends_with("gideon-kobo-v0.2.0.zip"));
        assert_eq!(info.notes.as_deref(), Some("notes here"));
    }

    #[test]
    fn skips_releases_without_bundle_and_prereleases() {
        let no_bundle = release_json("v0.2.0", "something-else.zip");
        assert_eq!(parse_latest_release(no_bundle.as_bytes()).unwrap(), None);

        let pre = release_json("v0.3.0", "gideon-kobo-v0.3.0.zip")
            .replace(r#""prerelease": false"#, r#""prerelease": true"#);
        assert_eq!(parse_latest_release(pre.as_bytes()).unwrap(), None);
    }

    #[test]
    fn check_update_only_reports_newer_versions() {
        let fetcher = FakeFetcher::new().with(
            API_URL,
            release_json("v0.2.0", "gideon-kobo-v0.2.0.zip").into_bytes(),
        );

        let update = check_update(&fetcher, "evanspn/gideon", "0.1.0").unwrap();
        assert_eq!(update.unwrap().version, "0.2.0");

        let no_update = check_update(&fetcher, "evanspn/gideon", "0.2.0").unwrap();
        assert!(no_update.is_none());

        let downgrade = check_update(&fetcher, "evanspn/gideon", "0.3.0").unwrap();
        assert!(downgrade.is_none());
    }

    #[test]
    fn stage_and_apply_update() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("gideon"), b"\x7fELFold-binary").unwrap();

        let asset_url =
            "https://github.com/evanspn/gideon/releases/download/v9.9.9/gideon-kobo-v9.9.9.zip";
        let fetcher = FakeFetcher::new().with(asset_url, fake_bundle(b"\x7fELFnew-binary"));
        let release = ReleaseInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_url: Url::parse(asset_url).unwrap(),
            notes: None,
        };

        let staged = stage_update(&fetcher, &release, &bin_dir).unwrap();
        assert!(staged.ends_with(STAGED_BINARY_NAME));
        assert!(staged.exists());
        // Old binary untouched until apply.
        assert_eq!(
            std::fs::read(bin_dir.join("gideon")).unwrap(),
            b"\x7fELFold-binary"
        );

        assert!(apply_staged(&bin_dir).unwrap());
        assert_eq!(
            std::fs::read(bin_dir.join("gideon")).unwrap(),
            b"\x7fELFnew-binary"
        );
        // Rollback copy kept.
        assert_eq!(
            std::fs::read(bin_dir.join("gideon.old")).unwrap(),
            b"\x7fELFold-binary"
        );
        // Idempotent: nothing staged anymore.
        assert!(!apply_staged(&bin_dir).unwrap());
    }

    #[test]
    fn stage_rejects_non_elf_payload() {
        let dir = tempfile::tempdir().unwrap();
        let asset_url =
            "https://github.com/evanspn/gideon/releases/download/v9.9.9/gideon-kobo-v9.9.9.zip";
        let fetcher = FakeFetcher::new().with(asset_url, fake_bundle(b"#!/bin/sh\necho gotcha"));
        let release = ReleaseInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_url: Url::parse(asset_url).unwrap(),
            notes: None,
        };

        let err = stage_update(&fetcher, &release, dir.path()).unwrap_err();
        assert!(err.to_string().contains("ELF"), "unexpected error: {err}");
        assert!(!dir.path().join(STAGED_BINARY_NAME).exists());
    }

    #[test]
    fn stage_rejects_bundle_without_binary() {
        let dir = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("README.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"empty bundle").unwrap();
        let bundle = zip.finish().unwrap().into_inner();

        let asset_url =
            "https://github.com/evanspn/gideon/releases/download/v9.9.9/gideon-kobo-v9.9.9.zip";
        let fetcher = FakeFetcher::new().with(asset_url, bundle);
        let release = ReleaseInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_url: Url::parse(asset_url).unwrap(),
            notes: None,
        };
        assert!(stage_update(&fetcher, &release, dir.path()).is_err());
    }

    /// A release carrying both the Kobo bundle and the macOS disk image, or
    /// only the bundle.
    fn two_asset_release(tag: &str, with_dmg: bool, prerelease: bool) -> String {
        let dmg = if with_dmg {
            format!(
                r#",{{"name": "gideon-desktop-macos-arm64-{tag}.dmg",
                    "browser_download_url": "https://github.com/evanspn/gideon/releases/download/{tag}/gideon-desktop-macos-arm64-{tag}.dmg"}}"#
            )
        } else {
            String::new()
        };
        format!(
            r#"{{"tag_name": "{tag}", "body": "notes", "draft": false, "prerelease": {prerelease},
                "assets": [{{"name": "gideon-kobo-{tag}.zip",
                    "browser_download_url": "https://github.com/evanspn/gideon/releases/download/{tag}/gideon-kobo-{tag}.zip"}}{dmg}]}}"#
        )
    }

    #[test]
    fn picks_the_dmg_on_desktop_and_the_zip_on_kobo() {
        let body = two_asset_release("v2.0.0", true, false);
        let dmg = parse_latest_release_for(body.as_bytes(), UpdateAsset::MacDmg)
            .unwrap()
            .unwrap();
        assert!(dmg
            .asset_url
            .as_str()
            .ends_with("v2.0.0/gideon-desktop-macos-arm64-v2.0.0.dmg"));
        let zip = parse_latest_release(body.as_bytes()).unwrap().unwrap();
        assert!(zip
            .asset_url
            .as_str()
            .ends_with("v2.0.0/gideon-kobo-v2.0.0.zip"));
    }

    #[test]
    fn no_dmg_means_no_desktop_update() {
        let body = two_asset_release("v2.0.0", false, false);
        assert_eq!(
            parse_latest_release_for(body.as_bytes(), UpdateAsset::MacDmg).unwrap(),
            None
        );
        // The Kobo still sees it.
        assert!(parse_latest_release(body.as_bytes()).unwrap().is_some());
        // In a list, the desktop falls back to the newest release with a dmg.
        let list = format!(
            "[{},{}]",
            two_asset_release("v2.1.0", false, false),
            two_asset_release("v2.0.0", true, false)
        );
        let info = parse_release_list_for(list.as_bytes(), "1.0.0", UpdateAsset::MacDmg)
            .unwrap()
            .unwrap();
        assert_eq!(info.version, "2.0.0");
    }

    #[test]
    fn desktop_versions_compare_and_skip_prereleases() {
        let list = format!(
            "[{},{}]",
            two_asset_release("v3.0.0", true, true),
            two_asset_release("v2.0.0", true, false)
        );
        let pick = |current| {
            parse_release_list_for(list.as_bytes(), current, UpdateAsset::MacDmg)
                .unwrap()
                .map(|i| i.version)
        };
        assert_eq!(
            pick("1.9.9"),
            Some("2.0.0".into()),
            "newer, prerelease ignored"
        );
        assert_eq!(pick("2.0.0"), None, "same");
        assert_eq!(pick("2.0.1"), None, "older");
    }

    /// A tiny stand-in disk image: payload plus a `koly` trailer.
    fn fake_dmg() -> Vec<u8> {
        let mut bytes = b"payload".to_vec();
        let mut trailer = vec![0u8; 512];
        trailer[..4].copy_from_slice(b"koly");
        bytes.extend(trailer);
        bytes
    }

    #[test]
    fn dmg_downloads_into_downloads_with_the_release_name() {
        let home = tempfile::tempdir().unwrap();
        let url = "https://github.com/evanspn/gideon/releases/download/v9.9.9/gideon-desktop-macos-arm64-v9.9.9.dmg";
        let fetcher = FakeFetcher::new().with(url, fake_dmg());
        let release = ReleaseInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_url: Url::parse(url).unwrap(),
            notes: None,
        };
        let path = download_dmg(&fetcher, &release, &downloads_dir(home.path())).unwrap();
        assert_eq!(
            path,
            home.path()
                .join("Downloads")
                .join("gideon-desktop-macos-arm64-v9.9.9.dmg")
        );
        assert_eq!(std::fs::read(&path).unwrap(), fake_dmg());
        let leftovers: Vec<_> = std::fs::read_dir(home.path().join("Downloads"))
            .unwrap()
            .collect();
        assert_eq!(leftovers.len(), 1, "no .part file left behind");
    }

    #[test]
    fn a_truncated_dmg_is_never_saved() {
        let home = tempfile::tempdir().unwrap();
        let url = "https://github.com/evanspn/gideon/releases/download/v9.9.9/gideon-desktop-macos-arm64-v9.9.9.dmg";
        let mut cut = fake_dmg();
        cut.truncate(300);
        let fetcher = FakeFetcher::new().with(url, cut);
        let release = ReleaseInfo {
            version: "9.9.9".into(),
            tag: "v9.9.9".into(),
            asset_url: Url::parse(url).unwrap(),
            notes: None,
        };
        assert!(download_dmg(&fetcher, &release, &downloads_dir(home.path())).is_err());
        assert!(!home.path().join("Downloads").exists());
    }
}
