//! Game patch files used by Xenia and the Canary community catalog.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use toml_edit::{Document, Item};

use crate::config::AppSettings;

#[derive(Clone, Debug)]
pub struct PatchOption {
    pub index: usize,
    pub name: String,
    pub description: String,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct PatchFile {
    /// Uppercase 8-hex Title ID from the filename prefix.
    pub title_id: String,
    pub name: String,
    pub path: PathBuf,
    /// Found beside the executable rather than in Xenia's storage root.
    /// Xenia does not load these; toggling one writes a copy it does load.
    pub legacy: bool,
    pub options: Vec<PatchOption>,
    /// The module hashes this file targets (its `hash` key). Xenia applies
    /// the file only to a module whose hash is listed here.
    pub hashes: Vec<u64>,
    /// Why the file could not be read; such files list no options.
    pub error: Option<String>,
}

/// Whether Xenia would apply a patch file with `file_hashes` to a game that
/// reported `game_hashes` (`PatchDB::GetTitlePatches` matches any module).
/// `None` when the game's hashes are not known yet.
pub fn matches_game(file_hashes: &[u64], game_hashes: &[u64]) -> Option<bool> {
    (!game_hashes.is_empty()).then(|| file_hashes.iter().any(|hash| game_hashes.contains(hash)))
}

/// Parse the hash from a `Module Hash: BDB97753374D520A` line, which Xenia
/// logs for every module it loads (`UserModule::Dump`), right before
/// applying that module's patches. A module without a hash logs all F's.
pub fn module_hash_from_log(line: &str) -> Option<u64> {
    let value = line.trim().strip_prefix("Module Hash:")?.trim();
    u64::from_str_radix(value, 16).ok().filter(|&hash| hash != u64::MAX)
}

/// Hex strings, as Xenia's `from_string<uint64_t>(value, true)` reads them.
fn parse_hash(value: &str) -> Option<u64> {
    let value = value.trim();
    let digits = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value);
    u64::from_str_radix(digits, 16).ok()
}

pub fn folders(settings: &AppSettings) -> Result<(PathBuf, Option<PathBuf>), String> {
    folders_for(settings, settings.active_build)
}

/// The patch folders of one build (a game can be set to the other one).
pub fn folders_for(settings: &AppSettings, build: crate::emulator::download::Build) -> Result<(PathBuf, Option<PathBuf>), String> {
    let startup = settings.storage_override(build);
    let storage = match settings.managed_storage(build) {
        // The launcher explicitly passes this root to preserve the portable
        // config. Any relocated content/cache paths are passed separately.
        Some(root) => root,
        None => super::profile::storage_paths(build, startup.as_deref())?.storage,
    };
    let patches = storage.join("patches");
    let legacy = settings.build_path(build).and_then(|exe| exe.parent())
        .map(|parent| parent.join("patches")).filter(|path| path != &patches);
    Ok((patches, legacy))
}

fn title_prefix(name: &str) -> Option<&str> {
    let prefix = name.get(..8)?;
    (prefix.bytes().all(|b| b.is_ascii_hexdigit())
        && name.ends_with(".patch.toml")
        && !name.contains(['/', '\\', ':']))
        .then_some(prefix)
}

#[cfg(test)]
fn parse_options(text: &str, title: &str) -> Result<Vec<PatchOption>, String> {
    parse_file(text, title).map(|(options, _)| options)
}

/// Read a patch file's options and target hashes. Like `PatchDB::ReadPatchFile`,
/// a file without `title_name`, `title_id`, and `hash` is rejected, as Xenia
/// skips it.
fn parse_file(text: &str, title: &str) -> Result<(Vec<PatchOption>, Vec<u64>), String> {
    let doc = Document::parse(text).map_err(|e| e.to_string())?;
    if !doc.get("title_id").and_then(Item::as_str).is_some_and(|id| id.eq_ignore_ascii_case(title)) {
        return Err("The patch file has a different title ID".into());
    }
    if doc.get("title_name").and_then(Item::as_str).is_none() {
        return Err("The patch file has no title_name".into());
    }
    let hashes: Vec<u64> = match doc.get("hash") {
        Some(item) if item.as_str().is_some() => item.as_str().and_then(parse_hash).into_iter().collect(),
        Some(item) => item.as_array()
            .map(|list| list.iter().filter_map(|v| v.as_str().and_then(parse_hash)).collect())
            .unwrap_or_default(),
        None => return Err("The patch file has no hash".into()),
    };
    let patches = doc.get("patch").and_then(Item::as_array_of_tables)
        .ok_or("This file does not contain any patch options")?;
    let options = patches.iter().enumerate().map(|(index, patch)| PatchOption {
        index,
        name: patch.get("name").and_then(Item::as_str).unwrap_or_default().into(),
        description: patch.get("desc").and_then(Item::as_str).unwrap_or_default().into(),
        enabled: patch.get("is_enabled").and_then(Item::as_bool).unwrap_or(false),
    }).collect();
    Ok((options, hashes))
}

/// Installed patch files for every title, parsed once and reparsed only when a
/// file's size or modification time changes. The whole community pack holds
/// over a thousand files, and the library refreshes on every search keystroke.
#[derive(Default)]
pub struct PatchCache {
    files: Vec<PatchFile>,
    stamps: Vec<(PathBuf, Option<std::time::SystemTime>, u64)>,
}

impl PatchCache {
    pub fn files(&self) -> &[PatchFile] {
        &self.files
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// List `dir` (Xenia's `<storage_root>/patches`) and then `legacy`. A file
    /// in `dir` hides a legacy file with the same name, as Xenia only sees it.
    pub fn refresh(&mut self, dir: &Path, legacy: Option<&Path>) -> Result<(), String> {
        let mut files: Vec<PatchFile> = Vec::new();
        let mut stamps = Vec::new();
        for (legacy, folder) in [(false, Some(dir)), (true, legacy)] {
            let Some(folder) = folder else { continue };
            let entries = match fs::read_dir(folder) {
                Ok(entries) => entries,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("Could not read Xenia's patch folder: {error}")),
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(title) = title_prefix(&name).map(str::to_ascii_uppercase) else { continue };
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() || files.iter().any(|file| file.name == name) {
                    continue;
                }
                let path = entry.path();
                let stamp = (path.clone(), meta.modified().ok(), meta.len());
                let cached = self.stamps.iter().position(|old| *old == stamp)
                    .and_then(|i| self.files.iter().find(|file| file.path == self.stamps[i].0));
                let file = match cached {
                    Some(file) => PatchFile { legacy, ..file.clone() },
                    None => {
                        let parsed = fs::read_to_string(&path).map_err(|e| e.to_string())
                            .and_then(|text| parse_file(&text, &title));
                        // An unreadable file stays listed so the catalog never
                        // offers to download over it.
                        let (options, hashes, error) = match parsed {
                            Ok((options, hashes)) => (options, hashes, None),
                            Err(error) => (Vec::new(), Vec::new(), Some(error)),
                        };
                        PatchFile { title_id: title, name, path, legacy, options, hashes, error }
                    }
                };
                stamps.push(stamp);
                files.push(file);
            }
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        self.files = files;
        self.stamps = stamps;
        Ok(())
    }
}

/// Change one parsed [[patch]] table. Source spans keep all other bytes intact,
/// including CRLF, comments, the nested tables, and existing patch values.
fn updated_option(text: &str, option: &PatchOption) -> Result<String, String> {
    let doc = Document::parse(text).map_err(|e| e.to_string())?;
    let patch = doc.get("patch").and_then(Item::as_array_of_tables)
        .and_then(|list| list.get(option.index))
        .ok_or("The selected patch option changed on disk")?;
    let name = patch.get("name").and_then(Item::as_str).unwrap_or_default();
    let enabled = patch.get("is_enabled");
    if name != option.name || enabled.and_then(Item::as_bool).unwrap_or(false) != option.enabled {
        return Err("The selected patch option changed on disk".into());
    }
    let want = if option.enabled { "false" } else { "true" };
    let mut out = text.to_string();
    if let Some(range) = enabled.and_then(Item::span) {
        out.replace_range(range, want);
    } else {
        let header = patch.span().ok_or("Could not locate the patch option")?.start;
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        if let Some(end) = text[header..].find('\n') {
            out.insert_str(header + end + 1, &format!("    is_enabled = {want}{newline}"));
        } else {
            out.push_str(&format!("{newline}    is_enabled = {want}"));
        }
    }
    Ok(out)
}

fn write_pack(path: &Path, bytes: &[u8], replace: bool) -> Result<(), String> {
    let parent = path.parent().ok_or("Could not locate the patch folder")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut pending = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    if replace {
        let permissions = fs::metadata(path).map_err(|e| e.to_string())?.permissions();
        pending.as_file().set_permissions(permissions).map_err(|e| e.to_string())?;
    }
    pending.write_all(bytes).map_err(|e| e.to_string())?;
    if replace {
        pending.persist(path)
    } else {
        pending.persist_noclobber(path)
    }.map_err(|e| e.error.to_string())?;
    Ok(())
}

pub fn toggle(path: &Path, destination: &Path, option: &PatchOption) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let updated = updated_option(&text, option)?;
    let replace = path == destination;
    if replace && fs::read_to_string(path).map_err(|e| e.to_string())? != text {
        return Err("The patch file changed on disk".into());
    }
    write_pack(destination, updated.as_bytes(), replace)
}

/// A GitHub repository of Xenia patch files laid out like
/// xenia-canary/game-patches: `patches/<TitleID> - <Game>.patch.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogSource {
    /// The Xenia Canary community catalog.
    Canary,
    /// Xenia360's own patches.
    Xenia360,
}

/// Xenia360's patch repository ("owner/name"), served the same way as the
/// Canary catalog (branch `main`, files in `patches/`). While it can't be
/// reached the Canary catalog still lists (see `fetch_list`).
pub const XENIA360_PATCH_REPO: Option<&str> = Some("xenia-360/xenia360-patches");

impl CatalogSource {
    pub const ALL: [CatalogSource; 2] = [CatalogSource::Canary, CatalogSource::Xenia360];

    /// "owner/name", or None when the source is not published.
    pub fn repo(self) -> Option<&'static str> {
        match self {
            CatalogSource::Canary => Some("xenia-canary/game-patches"),
            CatalogSource::Xenia360 => XENIA360_PATCH_REPO,
        }
    }

    /// Where the game page says a catalog file comes from.
    pub fn label(self) -> &'static str {
        match self {
            CatalogSource::Canary => "the Xenia Canary patch catalog",
            CatalogSource::Xenia360 => "Xenia360's patch collection",
        }
    }
}

/// One patch offered by a catalog repository for a Title ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommunityPatch {
    /// Uppercase 8-hex Title ID prefix from the filename.
    pub title_id: String,
    /// Repo filename (may contain spaces/unicode; kept verbatim for the URL).
    pub name: String,
    pub source: CatalogSource,
}

/// Percent-encode a path segment for the raw.githubusercontent URL (RFC 3986
/// unreserved set kept; everything else percent-encoded).
fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Fetch the repo's patch listing (one API call, recursive tree). Blocking —
/// call on a worker thread (rule 6).
/// GitHub's API requires a User-Agent header (requests without one get 403).
const USER_AGENT: &str = "xenia360/0.1 (Xbox 360 dashboard frontend)";

/// Every published catalog's listing. A catalog that can't be reached is
/// skipped (and reported) so the others still show; Err only when none can.
pub fn fetch_list() -> Result<Vec<CommunityPatch>, String> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut reached = 0;
    for source in CatalogSource::ALL {
        let Some(repo) = source.repo() else { continue };
        match fetch_source(source, repo) {
            Ok(list) => {
                reached += 1;
                out.extend(list);
            }
            Err(e) => errors.push(e),
        }
    }
    if reached == 0 && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    for e in errors {
        eprintln!("xenia360: {e}");
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn fetch_source(source: CatalogSource, repo: &str) -> Result<Vec<CommunityPatch>, String> {
    let url = format!("https://api.github.com/repos/{repo}/git/trees/main?recursive=1");
    let resp = reqwest::blocking::Client::new()
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .send()
        .map_err(|e| format!("patches list ({repo}): {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("patches list ({repo}): HTTP {}", resp.status()));
    }
    let value: serde_json::Value =
        resp.json().map_err(|e| format!("patches list json: {e}"))?;
    let tree = value["tree"].as_array().ok_or("patches list: no tree")?;
    let mut out = Vec::new();
    for node in tree {
        let Some(path) = node["path"].as_str() else { continue };
        let Some(file_name) = path.strip_prefix("patches/") else { continue };
        let Some(tid) = title_prefix(file_name) else { continue };
        out.push(CommunityPatch {
            title_id: tid.to_uppercase(),
            name: file_name.to_string(),
            source,
        });
    }
    Ok(out)
}

/// Fetch one catalog file's text. Blocking — call on a worker thread.
fn fetch_text(patch: &CommunityPatch) -> Result<String, String> {
    let repo = patch.source.repo().ok_or("This patch collection is not published")?;
    let url = format!(
        "https://raw.githubusercontent.com/{repo}/main/patches/{}",
        encode_segment(&patch.name)
    );
    let resp = reqwest::blocking::Client::new()
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .send()
        .map_err(|e| format!("patch download: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("patch download: HTTP {}", resp.status()));
    }
    resp.text().map_err(|e| format!("patch body: {e}"))
}

/// The module hashes a catalog file targets, read without installing it.
/// Blocking — call on a worker thread.
pub fn fetch_hashes(patch: &CommunityPatch) -> Result<Vec<u64>, String> {
    let title = title_prefix(&patch.name).ok_or("Invalid patch filename")?;
    parse_file(&fetch_text(patch)?, title).map(|(_, hashes)| hashes)
}

/// Download one repo patch into `<xenia_dir>/patches/` (creating the dir).
/// Refuses to overwrite an existing file. Blocking — call on a worker thread.
pub fn download(dest_dir: &Path, patch: &CommunityPatch) -> Result<PathBuf, String> {
    let title = title_prefix(&patch.name).ok_or("Invalid patch filename")?;
    let dest = dest_dir.join(&patch.name);
    if dest.exists() {
        return Err("Patch already present".into());
    }
    let text = fetch_text(patch)?;
    parse_file(&text, title)?;
    write_pack(&dest, text.as_bytes(), false)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn community_fetch_and_download_live() {
        // Network-dependent: run with `cargo test -- --ignored`.
        let list = fetch_list().expect("fetch_list");
        assert!(!list.is_empty());
        let dir = std::env::temp_dir().join("xenia360-community-dl-test");
        std::fs::remove_dir_all(&dir).ok();
        // Real catalog files: each downloads, parses, and every option toggles
        // on its own without disturbing the others.
        for entry in list.iter().take(20) {
            let path = download(&dir, entry).expect("download");
            let options = parse_options(&fs::read_to_string(&path).unwrap(), &entry.title_id)
                .expect("parse");
            assert!(!options.is_empty(), "{}", entry.name);
            for i in 0..options.len() {
                let before = parse_options(&fs::read_to_string(&path).unwrap(), &entry.title_id).unwrap();
                toggle(&path, &path, &before[i]).expect("toggle");
                let after = parse_options(&fs::read_to_string(&path).unwrap(), &entry.title_id).unwrap();
                assert_eq!(after.len(), before.len());
                for (a, b) in after.iter().zip(&before) {
                    assert_eq!(a.enabled, if a.index == i { !b.enabled } else { b.enabled }, "{}", entry.name);
                }
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    const SAMPLE: &str = "title_name = \"Sample\"\r\ntitle_id = \"4D5307E6\" # TS-2001\r\n\
hash = \"0123456789ABCDEF\" # default.xex\r\n\r\n[[patch]]\r\n    name = \"60 FPS\"\r\n\
    desc = \"Unlocks the frame rate.\"\r\n    author = \"someone\"\r\n    is_enabled = false\r\n\r\n\
    [[patch.be32]]\r\n        address = 0x82000000\r\n        value = 0x60000000\r\n\r\n\
[[patch]]\r\n    name = \"Skip intro\"\r\n    author = \"someone\"\r\n\r\n\
    [[patch.be8]]\r\n        address = 0x82000010\r\n        value = 0x01\r\n";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xenia360-patches-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_every_option_in_a_file() {
        let options = parse_options(SAMPLE, "4d5307e6").unwrap();
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].name, "60 FPS");
        assert_eq!(options[0].description, "Unlocks the frame rate.");
        assert!(!options[0].enabled);
        assert_eq!(options[1].name, "Skip intro");
        assert!(!options[1].enabled, "a missing is_enabled means off, as in Xenia");
        assert!(parse_options(SAMPLE, "4D530000").is_err());
    }

    #[test]
    fn reads_target_hashes_like_xenia() {
        let (_, hashes) = parse_file(SAMPLE, "4D5307E6").unwrap();
        assert_eq!(hashes, [0x0123_4567_89AB_CDEF]);
        let list = SAMPLE.replace("hash = \"0123456789ABCDEF\"", "hash = [\"0x00000000000000AA\", \"bb\", \"nothex\"]");
        assert_eq!(parse_file(&list, "4D5307E6").unwrap().1, [0xAA, 0xBB]);
        // Xenia skips files without a hash or title_name.
        assert!(parse_file(&SAMPLE.replace("hash = ", "#hash = "), "4D5307E6").is_err());
        assert!(parse_file(&SAMPLE.replace("title_name = ", "#title_name = "), "4D5307E6").is_err());
    }

    #[test]
    fn matches_the_hashes_xenia_logged() {
        assert_eq!(module_hash_from_log("Module Hash: BDB97753374D520A"), Some(0xBDB9_7753_374D_520A));
        assert_eq!(module_hash_from_log("  Module Hash: bdb97753374d520a\r"), Some(0xBDB9_7753_374D_520A));
        assert_eq!(module_hash_from_log("Module Hash: FFFFFFFFFFFFFFFF"), None);
        assert_eq!(module_hash_from_log("i> 000B1ADC Loading module GAME:\\default.xex"), None);
        assert_eq!(matches_game(&[1, 2], &[]), None);
        assert_eq!(matches_game(&[1, 2], &[3, 2]), Some(true));
        assert_eq!(matches_game(&[1], &[3]), Some(false));
        assert_eq!(matches_game(&[], &[3]), Some(false));
    }

    #[test]
    fn toggles_one_option_and_keeps_every_other_byte() {
        let dir = temp_dir("toggle");
        let path = dir.join("4D5307E6 - Sample.patch.toml");
        fs::write(&path, SAMPLE).unwrap();

        // Explicit is_enabled: only that value changes.
        let options = parse_options(SAMPLE, "4D5307E6").unwrap();
        toggle(&path, &path, &options[0]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, SAMPLE.replacen("is_enabled = false", "is_enabled = true", 1));

        // No is_enabled: a line is added to that option only.
        let options = parse_options(&text, "4D5307E6").unwrap();
        toggle(&path, &path, &options[1]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let options = parse_options(&text, "4D5307E6").unwrap();
        assert!(options[0].enabled && options[1].enabled);
        assert!(text.contains("[[patch.be8]]") && text.contains("value = 0x60000000"));

        // Turning it back off, and a stale view of the file is refused.
        toggle(&path, &path, &options[1]).unwrap();
        assert!(toggle(&path, &path, &options[1]).is_err());
        let options = parse_options(&fs::read_to_string(&path).unwrap(), "4D5307E6").unwrap();
        assert!(options[0].enabled && !options[1].enabled);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cache_scans_both_folders_and_copies_legacy_files_on_toggle() {
        let root = temp_dir("cache");
        let (dir, legacy) = (root.join("patches"), root.join("exe/patches"));
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::write(dir.join("4D5307E6 - Sample.patch.toml"), SAMPLE).unwrap();
        fs::write(legacy.join("4D5307E6 - Sample.patch.toml"), "broken").unwrap();
        fs::write(legacy.join("4d5307e6_old.patch.toml"), SAMPLE).unwrap();
        fs::write(dir.join("4D5307E6_bad.patch.toml"), "title_id = \"4D5307E6\"").unwrap();
        fs::write(dir.join("notes.txt"), "").unwrap();

        let mut cache = PatchCache::default();
        cache.refresh(&dir, Some(&legacy)).unwrap();
        let names: Vec<_> = cache.files().iter().map(|f| (f.name.as_str(), f.legacy)).collect();
        assert_eq!(names, [
            ("4D5307E6 - Sample.patch.toml", false),
            ("4D5307E6_bad.patch.toml", false),
            ("4d5307e6_old.patch.toml", true),
        ]);
        assert!(cache.files().iter().all(|f| f.title_id == "4D5307E6"));
        assert_eq!(cache.files()[0].options.len(), 2);
        assert!(cache.files()[1].error.is_some() && cache.files()[1].options.is_empty());

        // A legacy file is copied into the folder Xenia loads.
        let old = cache.files()[2].clone();
        toggle(&old.path, &dir.join(&old.name), &old.options[0]).unwrap();
        assert_eq!(fs::read_to_string(&old.path).unwrap(), SAMPLE);
        cache.refresh(&dir, Some(&legacy)).unwrap();
        let copied = cache.files().iter().find(|f| f.name == old.name).unwrap();
        assert!(!copied.legacy && copied.options[0].enabled);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    #[ignore]
    fn catalog_hashes_live() {
        // Network-dependent. Gears of War 2's disc release logs
        // `Module Hash: BDB97753374D520A` in Canary; only the plain file
        // targets it, while the TU6 file targets the title update.
        let game = [module_hash_from_log("Module Hash: BDB97753374D520A").unwrap()];
        let canary = |name: &str| CommunityPatch { title_id: "4D53082D".into(), name: name.into(), source: CatalogSource::Canary };
        let disc = fetch_hashes(&canary("4D53082D - Gears of War 2.patch.toml")).expect("disc file");
        let tu6 = fetch_hashes(&canary("4D53082D - Gears of War 2 (TU6).patch.toml")).expect("TU6 file");
        assert_eq!(matches_game(&disc, &game), Some(true));
        assert_eq!(matches_game(&tu6, &game), Some(false));
    }

    #[test]
    fn encode_segment_matches_url_safe() {
        assert_eq!(encode_segment("4D5307D5 - Gears of War.patch.toml"),
                   "4D5307D5%20-%20Gears%20of%20War.patch.toml");
        assert_eq!(encode_segment("plain.patch.toml"), "plain.patch.toml");
    }
}
