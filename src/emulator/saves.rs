//! Save-game backups for one title.
//!
//! Xenia keeps a title's saves for each profile at
//! `content_root/<xuid>/<title_id>/00000001/<save>/` (a folder per save,
//! `ContentManager::ResolvePackagePath`), with Xenia's header for each save in
//! `content_root/<xuid>/<title_id>/Headers/00000001/<save>.header`. The
//! profile's progress for the title (achievements, gamer score) is the GPD
//! `content_root/<xuid>/FFFE07D1/00010000/<xuid>/<title_id>.gpd`.
//!
//! An indie game has no saves of its own: Xenia Edge keeps them as the XNA
//! title launcher's (584E07D2) content of type 000E0000, under names that
//! start with the game's virtual title ID (`game_info_panel_wx.cc`). See
//! [`SaveOwner`].
//!
//! A backup copies those paths, relative to the content root, into
//! `<backups>/<title_id>/<YYYYMMDD-HHMMSS>/`. A fingerprint of the copied
//! bytes skips backups identical to the newest one. Restoring first backs up
//! the current saves, so a restore can itself be undone.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDateTime, TimeZone};
use sha2::{Digest, Sha256};

use crate::library::indie::LAUNCHER_TITLE;

/// `XContentType::kSavedGame`.
const SAVED_GAME: &str = "00000001";
/// The dashboard title and `XContentType::kProfile`, where GPDs live.
const DASHBOARD: &str = "FFFE07D1";
const PROFILE: &str = "00010000";
/// `XContentType::kXNA`: indie game saves.
const XNA_SAVE: &str = "000E0000";
const STAMP: &str = "%Y%m%d-%H%M%S";
const FINGERPRINT: &str = ".fingerprint";
/// Backups kept per title; the oldest are removed first.
pub const KEEP: usize = 10;

/// Whose saves: a title's, or an indie game's inside the XNA launcher's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveOwner {
    /// The game's own Title ID, uppercase; also names its backup folder.
    title: String,
    /// An indie game's virtual title ID, which starts its save names.
    indie: Option<String>,
}

impl SaveOwner {
    /// An empty `virtual_id` (unknown) owns no saves.
    pub fn indie(title_id: &str, virtual_id: &str) -> Self {
        SaveOwner { title: title_id.to_ascii_uppercase(), indie: Some(virtual_id.to_string()) }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Is `name` one of this indie game's saves (or a save's header)?
    fn owns(&self, name: &str) -> bool {
        self.indie.as_deref().is_some_and(|id| {
            !id.is_empty() && name.get(..id.len()).is_some_and(|start| start.eq_ignore_ascii_case(id))
        })
    }

    /// For an indie game: is `c` (path components from the content root) one
    /// of its save paths, inside one, or a parent of one? None for a title.
    pub(crate) fn indie_path(&self, c: &[String]) -> Option<bool> {
        self.indie.as_ref()?;
        let is = |i: usize, s: &str| c.get(i).is_some_and(|v| v.eq_ignore_ascii_case(s));
        let folder = if is(2, "Headers") { 3 } else { 2 };
        Some(match c.len() {
            0 | 1 => true,
            _ if !is(1, LAUNCHER_TITLE) => false,
            2 => true,
            3 if folder == 3 => true,
            _ if !is(folder, XNA_SAVE) => false,
            n => n == folder + 1 || self.owns(&c[folder + 1]),
        })
    }
}

impl From<&str> for SaveOwner {
    fn from(title_id: &str) -> Self {
        SaveOwner { title: title_id.to_ascii_uppercase(), indie: None }
    }
}

impl From<&SaveOwner> for SaveOwner {
    fn from(owner: &SaveOwner) -> Self {
        owner.clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    pub created: NaiveDateTime,
    pub files: usize,
    pub bytes: u64,
}

impl Backup {
    pub fn label(&self) -> String {
        self.created.format("%b %-d, %Y at %-I:%M %p").to_string()
    }
}

fn is_profile(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The save paths that exist for a title, relative to the content root.
pub(crate) fn save_paths(content_root: &Path, owner: impl Into<SaveOwner>) -> Vec<PathBuf> {
    let owner = owner.into();
    let title = &owner.title;
    let Ok(entries) = fs::read_dir(content_root) else { return Vec::new() };
    let mut out = Vec::new();
    let mut profiles: Vec<String> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && is_profile(p))
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    profiles.sort();
    for xuid in profiles {
        if owner.indie.is_some() {
            let launcher = Path::new(&xuid).join(LAUNCHER_TITLE);
            for folder in [launcher.join(XNA_SAVE), launcher.join("Headers").join(XNA_SAVE)] {
                let Ok(entries) = fs::read_dir(content_root.join(&folder)) else { continue };
                let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
                names.retain(|name| owner.owns(&name.to_string_lossy()));
                names.sort();
                out.extend(names.into_iter().map(|name| folder.join(name)));
            }
            continue;
        }
        for rel in [
            Path::new(&xuid).join(title).join(SAVED_GAME),
            Path::new(&xuid).join(title).join("Headers").join(SAVED_GAME),
            Path::new(&xuid).join(DASHBOARD).join(PROFILE).join(&xuid).join(format!("{title}.gpd")),
        ] {
            if content_root.join(&rel).exists() {
                out.push(rel);
            }
        }
    }
    out
}

pub fn has_saves(content_root: &Path, owner: impl Into<SaveOwner>) -> bool {
    save_paths(content_root, owner).iter().any(|rel| !rel.iter().any(|part| part == "Headers"))
}

/// Every file under `paths`, sorted, as (relative path, absolute path).
pub(crate) fn files_under(root: &Path, paths: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    fn walk(root: &Path, rel: &Path, out: &mut Vec<(PathBuf, PathBuf)>) {
        let abs = root.join(rel);
        if abs.is_file() {
            out.push((rel.to_path_buf(), abs));
        } else if let Ok(entries) = fs::read_dir(&abs) {
            for entry in entries.flatten() {
                walk(root, &rel.join(entry.file_name()), out);
            }
        }
    }
    let mut out = Vec::new();
    for rel in paths {
        walk(root, rel, &mut out);
    }
    out.sort();
    out
}

fn fingerprint(files: &[(PathBuf, PathBuf)]) -> Result<String, String> {
    let mut hash = Sha256::new();
    for (rel, abs) in files {
        hash.update(rel.to_string_lossy().as_bytes());
        hash.update([0]);
        let bytes = fs::read(abs).map_err(|e| format!("Could not read {}: {e}", abs.display()))?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Back up a title's saves. `Ok(None)` when there is nothing to back up or the
/// saves match the newest backup. Blocking: call on a worker thread.
pub fn backup(
    content_root: &Path,
    backups: &Path,
    owner: impl Into<SaveOwner>,
    now: NaiveDateTime,
) -> Result<Option<Backup>, String> {
    let owner = owner.into();
    let title = owner.title.clone();
    let paths = save_paths(content_root, &owner);
    let files = files_under(content_root, &paths);
    if files.is_empty() {
        return Ok(None);
    }
    let print = fingerprint(&files)?;
    let existing = list(backups, &title);
    if existing.first().is_some_and(|newest| {
        fs::read_to_string(newest.path.join(FINGERPRINT)).is_ok_and(|old| old == print)
    }) {
        return Ok(None);
    }

    let folder = backups.join(&title);
    fs::create_dir_all(&folder).map_err(|e| format!("Could not create {}: {e}", folder.display()))?;
    let mut dest = folder.join(now.format(STAMP).to_string());
    let mut second = now;
    while dest.exists() {
        second += chrono::Duration::seconds(1);
        dest = folder.join(second.format(STAMP).to_string());
    }
    // Build the copy under a hidden name and rename it into place, so an
    // interrupted backup never shows up as a restorable one.
    let partial = folder.join(format!(".partial-{}", dest.file_name().unwrap().to_string_lossy()));
    let _ = fs::remove_dir_all(&partial);
    let result = (|| {
        let mut bytes = 0;
        for (rel, abs) in &files {
            let target = partial.join(rel);
            fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
            bytes += fs::copy(abs, &target).map_err(|e| format!("Could not copy {}: {e}", abs.display()))?;
        }
        // Empty save folders matter to Xenia's listing; keep them too.
        for rel in &paths {
            fs::create_dir_all(partial.join(rel).parent().unwrap()).map_err(|e| e.to_string())?;
            if content_root.join(rel).is_dir() {
                fs::create_dir_all(partial.join(rel)).map_err(|e| e.to_string())?;
            }
        }
        fs::write(partial.join(FINGERPRINT), &print).map_err(|e| e.to_string())?;
        fs::rename(&partial, &dest).map_err(|e| e.to_string())?;
        Ok::<u64, String>(bytes)
    })();
    let bytes = match result {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = fs::remove_dir_all(&partial);
            return Err(error);
        }
    };
    for old in list(backups, &title).into_iter().skip(KEEP) {
        let _ = fs::remove_dir_all(&old.path);
    }
    Ok(Some(Backup { path: dest, created: second, files: files.len(), bytes }))
}

/// A title's backups, newest first.
pub fn list(backups: &Path, title_id: &str) -> Vec<Backup> {
    let Ok(entries) = fs::read_dir(backups.join(title_id.to_ascii_uppercase())) else { return Vec::new() };
    let mut out: Vec<Backup> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let created = NaiveDateTime::parse_from_str(&name, STAMP).ok()?;
            let path = entry.path();
            let contents: Vec<PathBuf> = fs::read_dir(&path).ok()?
                .flatten()
                .filter(|e| e.file_name() != FINGERPRINT)
                .map(|e| PathBuf::from(e.file_name()))
                .collect();
            let files = files_under(&path, &contents);
            let bytes = files.iter().filter_map(|(_, abs)| abs.metadata().ok()).map(|m| m.len()).sum();
            Some(Backup { path, created, files: files.len(), bytes })
        })
        .collect();
    out.sort_by(|a, b| b.created.cmp(&a.created));
    out
}

/// Replace a title's saves with a backup, after backing up the current ones.
/// Only the save folders and GPDs present in the backup are replaced.
/// Blocking: call on a worker thread, never while the game is running.
pub fn restore(
    content_root: &Path,
    backups: &Path,
    owner: impl Into<SaveOwner>,
    chosen: &Backup,
    now: NaiveDateTime,
) -> Result<Option<Backup>, String> {
    let owner = owner.into();
    let safety = backup(content_root, backups, &owner, now)?;
    let restore_paths = save_paths(&chosen.path, &owner);
    if restore_paths.is_empty() {
        return Err("This backup contains no saves".into());
    }
    if owner.indie.is_some() {
        // Each save is a path of its own here, so saves made after the
        // backup go too (for the profiles the backup covers), as they do
        // when a title's whole save folder is replaced.
        let profile = |rel: &Path| rel.iter().next().map(|x| x.to_os_string());
        for rel in save_paths(content_root, &owner) {
            if restore_paths.iter().any(|r| profile(r) == profile(&rel)) && !restore_paths.contains(&rel) {
                let target = content_root.join(&rel);
                let removed = if target.is_dir() { fs::remove_dir_all(&target) } else { fs::remove_file(&target) };
                removed.map_err(|e| format!("Could not replace {}: {e}", target.display()))?;
            }
        }
    }
    for rel in &restore_paths {
        let target = content_root.join(rel);
        if target.is_dir() {
            fs::remove_dir_all(&target)
        } else if target.exists() {
            fs::remove_file(&target)
        } else {
            Ok(())
        }
        .map_err(|e| format!("Could not replace {}: {e}", target.display()))?;
        let source = chosen.path.join(rel);
        if source.is_dir() {
            super::content::copy_tree(&source, &target)?;
        } else {
            fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::copy(&source, &target).map_err(|e| format!("Could not restore {}: {e}", target.display()))?;
        }
    }
    Ok(safety)
}

pub fn now() -> NaiveDateTime {
    Local::now().naive_local()
}

/// Local time from unix seconds, for tests and display.
#[allow(dead_code)]
pub fn from_unix(seconds: i64) -> NaiveDateTime {
    Local.timestamp_opt(seconds, 0).single().map(|t| t.naive_local()).unwrap_or_default()
}

pub fn format_size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.0} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hms: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(&format!("20261211-{hms}"), STAMP).unwrap()
    }

    fn setup(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("xenia360-saves-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let content = root.join("content");
        let xuid = "E030000012345678";
        // Layout observed in a real Canary content folder (Gears of War 2).
        let save = content.join(xuid).join("4D53082D/00000001/Gears2Checkpoint");
        fs::create_dir_all(&save).unwrap();
        fs::write(save.join("Gears2Checkpoint0.sav"), b"chapter 1").unwrap();
        let header = content.join(xuid).join("4D53082D/Headers/00000001");
        fs::create_dir_all(&header).unwrap();
        fs::write(header.join("Gears2Checkpoint.header"), b"hdr").unwrap();
        let gpd = content.join(xuid).join("FFFE07D1/00010000").join(xuid);
        fs::create_dir_all(&gpd).unwrap();
        fs::write(gpd.join("4D53082D.gpd"), b"achievements").unwrap();
        fs::write(gpd.join("OTHER000.gpd"), b"other game").unwrap();
        (root.clone(), content, root.join("backups"))
    }

    #[test]
    fn backs_up_only_changes_and_prunes_old_backups() {
        let (root, content, backups) = setup("backup");
        assert!(has_saves(&content, "4d53082d"));
        assert!(!has_saves(&content, "4D530000"));
        assert_eq!(backup(&content, &backups, "4D530000", at("100000")).unwrap(), None);

        let first = backup(&content, &backups, "4D53082D", at("100000")).unwrap().unwrap();
        assert_eq!((first.files, first.bytes), (3, 9 + 3 + 12));
        assert!(first.path.join("E030000012345678/FFFE07D1/00010000/E030000012345678/4D53082D.gpd").is_file());
        assert!(!first.path.join("E030000012345678/FFFE07D1/00010000/E030000012345678/OTHER000.gpd").exists());
        // Unchanged saves: no new backup.
        assert_eq!(backup(&content, &backups, "4D53082D", at("100500")).unwrap(), None);

        let sav = content.join("E030000012345678/4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav");
        for i in 0..KEEP + 2 {
            fs::write(&sav, format!("chapter {}", i + 2)).unwrap();
            backup(&content, &backups, "4D53082D", at(&format!("11{:02}00", i))).unwrap().unwrap();
        }
        let all = list(&backups, "4D53082D");
        assert_eq!(all.len(), KEEP);
        assert_eq!(all[0].created, at("111100"));
        assert!(all.windows(2).all(|w| w[0].created > w[1].created));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn restore_replaces_saves_and_keeps_the_current_ones() {
        let (root, content, backups) = setup("restore");
        let sav = content.join("E030000012345678/4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav");
        let old = backup(&content, &backups, "4D53082D", at("100000")).unwrap().unwrap();
        fs::write(&sav, b"chapter 5").unwrap();
        fs::write(sav.with_file_name("extra.sav"), b"new file").unwrap();

        let safety = restore(&content, &backups, "4D53082D", &old, at("120000")).unwrap().unwrap();
        assert_eq!(fs::read(&sav).unwrap(), b"chapter 1");
        assert!(!sav.with_file_name("extra.sav").exists(), "the save folder matches the backup");
        assert!(content.join("E030000012345678/FFFE07D1/00010000/E030000012345678/OTHER000.gpd").exists());
        assert_eq!(
            fs::read(safety.path.join("E030000012345678/4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav")).unwrap(),
            b"chapter 5",
        );
        assert_eq!(list(&backups, "4D53082D").len(), 2);
        assert!(old.label().starts_with("Dec 11, 2026 at 10:00"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn indie_saves_are_the_launchers_under_the_games_own_names() {
        let root = tempfile::tempdir().unwrap();
        let content = root.path().join("content");
        let backups = root.path().join("backups");
        let launcher = content.join("E030000012345678/584E07D2");
        let write = |rel: &str, data: &str| {
            let path = launcher.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        };
        write("000E0000/ABCD1234Save/save.dat", "level 1");
        write("Headers/000E0000/ABCD1234Save.header", "hdr");
        write("000E0000/FFFF0000Save/save.dat", "another game");
        write("00000002/GAME", "a package, not a save");
        let owner = SaveOwner::indie("58550801", "abcd1234");
        assert!(has_saves(&content, &owner));
        assert!(!has_saves(&content, "58550801"));
        assert!(save_paths(&content, SaveOwner::indie("58550801", "")).is_empty(), "an unknown game owns nothing");

        let old = backup(&content, &backups, &owner, at("100000")).unwrap().unwrap();
        assert_eq!(old.files, 2);
        assert!(old.path.starts_with(backups.join("58550801")));
        write("000E0000/ABCD1234Save/save.dat", "level 9");
        write("000E0000/ABCD1234Later/save.dat", "made later");
        restore(&content, &backups, &owner, &old, at("110000")).unwrap().unwrap();
        assert_eq!(fs::read_to_string(launcher.join("000E0000/ABCD1234Save/save.dat")).unwrap(), "level 1");
        assert!(!launcher.join("000E0000/ABCD1234Later").exists());
        assert_eq!(fs::read_to_string(launcher.join("000E0000/FFFF0000Save/save.dat")).unwrap(), "another game");
        assert!(launcher.join("00000002/GAME").exists());

        let path = |p: &str| p.split('/').map(str::to_string).collect::<Vec<_>>();
        for ok in ["E030000012345678/584E07D2", "E030000012345678/584E07D2/Headers/000E0000",
            "E030000012345678/584E07D2/000E0000/ABCD1234Save/save.dat", "E030000012345678/584E07D2/Headers/000E0000/ABCD1234Save.header"] {
            assert_eq!(owner.indie_path(&path(ok)), Some(true), "{ok}");
        }
        for bad in ["E030000012345678/4D53082D", "E030000012345678/584E07D2/00000002/GAME",
            "E030000012345678/584E07D2/000E0000/FFFF0000Save", "E030000012345678/584E07D2/Headers/000E0000/FFFF.header"] {
            assert_eq!(owner.indie_path(&path(bad)), Some(false), "{bad}");
        }
    }
}
