//! Zip export and import of Xenia profiles and of one game's saves.
//!
//! A **profile archive** holds everything under `<content_root>/<XUID>/`
//! (the profile's Account and GPDs, and every game's saves for it), stored
//! as `<XUID>/…`. Importing puts it back under the same XUID.
//!
//! A **saves archive** holds one title's save paths as `saves::save_paths`
//! lists them (`<XUID>/<TitleID>/00000001/…`, its `Headers`, and the
//! profile's `<TitleID>.gpd`), relative to the content root. Importing goes
//! through `saves::restore`, so the current saves are backed up first.
//!
//! Archives from elsewhere are untrusted: every name must be an enclosed
//! relative path of the expected shape, and sizes are capped.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use super::saves::{self, SaveOwner};

/// Limits for reading an archive.
const MAX_FILES: usize = 50_000;
const MAX_BYTES: u64 = 8 << 30;
const DASHBOARD: &str = "FFFE07D1";
const PROFILE: &str = "00010000";
const SAVED_GAME: &str = "00000001";

fn is_xuid(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit()) && name != "0000000000000000"
}

/// Path components as strings, for shape checks.
fn parts(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// Write `files` (archive name, file on disk) and the folders `dirs` to a
/// new zip at `dest`, through a temp file so a failed export leaves nothing.
fn write_zip(dest: &Path, files: &[(String, PathBuf)], dirs: &[String], comment: &str) -> Result<u64, String> {
    use zip::write::SimpleFileOptions;
    let parent = dest.parent().ok_or("Choose a folder to save into")?;
    let pending = tempfile::NamedTempFile::new_in(parent).map_err(|e| format!("Could not write to {}: {e}", parent.display()))?;
    let mut zip = zip::ZipWriter::new(pending.reopen().map_err(|e| e.to_string())?);
    zip.set_comment(comment);
    let mut bytes = 0;
    for dir in dirs {
        zip.add_directory(format!("{dir}/"), SimpleFileOptions::default()).map_err(|e| e.to_string())?;
    }
    for (name, path) in files {
        let mut source = fs::File::open(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        let len = source.metadata().map(|m| m.len()).unwrap_or(0);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(len > u32::MAX as u64);
        zip.start_file(name.as_str(), options).map_err(|e| e.to_string())?;
        bytes += std::io::copy(&mut source, &mut zip).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    }
    zip.finish().map_err(|e| e.to_string())?.flush().map_err(|e| e.to_string())?;
    pending.persist_noclobber(dest).map_err(|e| format!("Could not save {}: {}", dest.display(), e.error))?;
    Ok(bytes)
}

/// Every folder under `root/rel` (so empty save folders survive a round trip).
fn dirs_under(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root.join(rel)) else { return };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let child = rel.join(entry.file_name());
            out.push(child.clone());
            dirs_under(root, &child, out);
        }
    }
}

fn zip_name(rel: &Path) -> String {
    parts(rel).join("/")
}

/// What an archive holds once checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveInfo {
    /// The profile(s) it belongs to.
    pub xuids: Vec<String>,
    pub files: usize,
    pub bytes: u64,
}

/// Check every entry of a zip with `allowed` (given the entry's components)
/// and the size limits; returns the entries' (relative path, is_dir).
fn checked_entries(
    archive: &mut zip::ZipArchive<fs::File>,
    allowed: impl Fn(&[String]) -> bool,
) -> Result<(Vec<(PathBuf, bool)>, u64), String> {
    if archive.len() > MAX_FILES {
        return Err("This archive has too many files".into());
    }
    let mut out = Vec::with_capacity(archive.len());
    let mut total = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(|_| "This archive is damaged".to_string())?;
        let path = entry.enclosed_name().ok_or("This archive has an unsafe file name")?;
        let components = parts(&path);
        if components.is_empty() || !allowed(&components) {
            return Err(format!("This archive has a file that does not belong here: {}", entry.name()));
        }
        if entry.is_symlink() {
            return Err("This archive has a link in it".into());
        }
        total = total.saturating_add(entry.size());
        if total > MAX_BYTES {
            return Err("This archive is too large".into());
        }
        out.push((path, entry.is_dir()));
    }
    Ok((out, total))
}

/// Extract checked entries under `into`.
fn extract(archive: &mut zip::ZipArchive<fs::File>, entries: &[(PathBuf, bool)], into: &Path) -> Result<(), String> {
    for (i, (rel, is_dir)) in entries.iter().enumerate() {
        let target = into.join(rel);
        if *is_dir {
            fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut entry = archive.by_index(i).map_err(|_| "This archive is damaged".to_string())?;
        let mut out = fs::File::create(&target).map_err(|e| format!("Could not write {}: {e}", target.display()))?;
        // `take` guards against an entry longer than its declared size.
        let size = entry.size();
        let copied = std::io::copy(&mut (&mut entry).take(size), &mut out)
            .map_err(|_| "This archive is damaged".to_string())?;
        if copied != size {
            return Err("This archive is damaged".into());
        }
    }
    Ok(())
}

fn open(path: &Path) -> Result<zip::ZipArchive<fs::File>, String> {
    let file = fs::File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    zip::ZipArchive::new(file).map_err(|_| "This is not a zip archive".to_string())
}

// --- Profiles -----------------------------------------------------------------

/// A profile in a content folder (tests and the real-data probe).
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileSummary {
    pub xuid: String,
    pub gamertag: String,
}

/// Profiles (folders with an Account) in a content folder, by gamertag.
#[cfg(test)]
pub fn list_profiles(content_root: &Path) -> Vec<ProfileSummary> {
    let Ok(entries) = fs::read_dir(content_root) else { return Vec::new() };
    let mut out: Vec<ProfileSummary> = entries
        .flatten()
        .filter_map(|entry| {
            let xuid = entry.file_name().to_string_lossy().into_owned();
            if !is_xuid(&xuid) {
                return None;
            }
            let gamertag = super::profile::profile_gamertag(content_root, &xuid)?;
            Some(ProfileSummary { xuid, gamertag })
        })
        .collect();
    out.sort_by(|a, b| a.gamertag.to_lowercase().cmp(&b.gamertag.to_lowercase()));
    out
}

/// A file name for an export: "PLAYER ONE profile 2026-12-12.zip".
pub fn export_name(label: &str, kind: &str, date: chrono::NaiveDate) -> String {
    let clean: String = label
        .chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { ' ' })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{} {kind} {}.zip", if clean.is_empty() { "Xenia" } else { &clean }, date.format("%Y-%m-%d"))
}

/// A path in `folder` named `name`, numbered when it exists.
pub fn free_path(folder: &Path, name: &str) -> PathBuf {
    let path = folder.join(name);
    if !path.exists() {
        return path;
    }
    let stem = name.trim_end_matches(".zip");
    (2..).map(|n| folder.join(format!("{stem} ({n}).zip"))).find(|p| !p.exists()).unwrap()
}

/// Write the whole profile `xuid` to `dest`. Blocking.
pub fn export_profile(content_root: &Path, xuid: &str, dest: &Path) -> Result<ArchiveInfo, String> {
    if !is_xuid(xuid) || !content_root.join(xuid).is_dir() {
        return Err("This profile is not in Xenia's content folder".into());
    }
    let files = saves::files_under(content_root, &[PathBuf::from(xuid)]);
    let mut dirs = vec![PathBuf::from(xuid)];
    dirs_under(content_root, Path::new(xuid), &mut dirs);
    let named: Vec<(String, PathBuf)> = files.iter().map(|(rel, abs)| (zip_name(rel), abs.clone())).collect();
    let dir_names: Vec<String> = dirs.iter().map(|d| zip_name(d)).collect();
    let bytes = write_zip(dest, &named, &dir_names, "Xenia360 profile export")?;
    Ok(ArchiveInfo { xuids: vec![xuid.to_string()], files: files.len(), bytes })
}

/// A checked profile archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileArchive {
    pub xuid: String,
    pub gamertag: String,
    pub info: ArchiveInfo,
}

fn profile_entries(archive: &mut zip::ZipArchive<fs::File>) -> Result<(String, Vec<(PathBuf, bool)>, u64), String> {
    let first = (0..archive.len())
        .find_map(|i| archive.by_index_raw(i).ok().and_then(|e| e.enclosed_name()).and_then(|p| parts(&p).first().cloned()))
        .ok_or("This archive is empty")?;
    if !is_xuid(&first) {
        return Err("This is not a Xenia profile export".into());
    }
    let xuid = first.to_uppercase();
    let (entries, total) = checked_entries(archive, |c| c[0].eq_ignore_ascii_case(&xuid))?;
    Ok((xuid, entries, total))
}

/// Check a profile archive without extracting it. Blocking.
pub fn inspect_profile(path: &Path) -> Result<ProfileArchive, String> {
    let mut archive = open(path)?;
    let (xuid, entries, bytes) = profile_entries(&mut archive)?;
    let account: PathBuf = [xuid.as_str(), DASHBOARD, PROFILE, xuid.as_str(), "Account"].iter().collect();
    let index = entries.iter().position(|(rel, dir)| !dir && parts(rel) == parts(&account))
        .ok_or("This archive has no Xenia profile in it")?;
    let mut data = Vec::new();
    archive
        .by_index(index)
        .map_err(|_| "This archive is damaged".to_string())?
        .take(4096)
        .read_to_end(&mut data)
        .map_err(|_| "This archive is damaged".to_string())?;
    let gamertag = super::profile::gamertag(&data).ok_or("The profile in this archive is damaged")?;
    let files = entries.iter().filter(|(_, dir)| !dir).count();
    Ok(ProfileArchive { xuid: xuid.clone(), gamertag, info: ArchiveInfo { xuids: vec![xuid], files, bytes } })
}

/// Put a profile archive into the content folder. When the profile is
/// already there, `replaced_backup` must be given: the current folder is
/// copied there first, then replaced. Blocking.
pub fn import_profile(content_root: &Path, path: &Path, replaced_backup: Option<&Path>) -> Result<ProfileArchive, String> {
    let checked = inspect_profile(path)?;
    let dest = content_root.join(&checked.xuid);
    if dest.exists() && replaced_backup.is_none() {
        return Err(format!("{} is already on this PC", checked.gamertag));
    }
    let mut archive = open(path)?;
    let (_, entries, _) = profile_entries(&mut archive)?;
    fs::create_dir_all(content_root).map_err(|e| e.to_string())?;
    let staging = tempfile::tempdir_in(content_root).map_err(|e| e.to_string())?;
    extract(&mut archive, &entries, staging.path())?;
    // Archives may spell the XUID in lower case; Xenia's folders are upper.
    let extracted = fs::read_dir(staging.path())
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&checked.xuid)))
        .ok_or("This archive has no Xenia profile in it")?;
    if dest.exists() {
        let backup = replaced_backup.unwrap();
        fs::create_dir_all(backup.parent().unwrap_or(backup)).map_err(|e| e.to_string())?;
        super::content::copy_tree(&dest, backup)?;
        fs::remove_dir_all(&dest).map_err(|e| format!("Could not replace {}: {e}", dest.display()))?;
    }
    fs::rename(&extracted, &dest).map_err(|e| format!("Could not finish the import: {e}"))?;
    Ok(checked)
}

// --- One game's saves ---------------------------------------------------------

/// Is `c` (components) one of a title's save paths, as `saves::save_paths`
/// lists them, or inside one?
fn is_save_path(c: &[String], owner: &SaveOwner) -> bool {
    if c.is_empty() || !is_xuid(&c[0]) {
        return false;
    }
    if let Some(indie) = owner.indie_path(c) {
        return indie;
    }
    let title = owner.title();
    if c.len() == 1 {
        return true;
    }
    let t = |i: usize| c.get(i).is_some_and(|s| s.eq_ignore_ascii_case(title));
    let is = |i: usize, s: &str| c.get(i).is_some_and(|v| v.eq_ignore_ascii_case(s));
    // Parents of the save paths come as folder entries too.
    let parent = c.len() <= 2 && (t(1) || is(1, DASHBOARD))
        || c.len() == 3 && (t(1) && is(2, "Headers") || is(1, DASHBOARD) && is(2, PROFILE))
        || c.len() == 4 && is(1, DASHBOARD) && is(2, PROFILE) && is(3, &c[0]);
    let saves = t(1) && is(2, SAVED_GAME);
    let headers = t(1) && is(2, "Headers") && is(3, SAVED_GAME);
    let gpd = c.len() == 5
        && is(1, DASHBOARD)
        && is(2, PROFILE)
        && is(3, &c[0])
        && c[4].eq_ignore_ascii_case(&format!("{title}.gpd"));
    parent || saves || headers || gpd
}

/// Write a title's saves (every profile's) to `dest`. Blocking.
pub fn export_saves(content_root: &Path, owner: impl Into<SaveOwner>, dest: &Path) -> Result<ArchiveInfo, String> {
    let owner = owner.into();
    let title = owner.title();
    let paths = saves::save_paths(content_root, &owner);
    let files = saves::files_under(content_root, &paths);
    if files.is_empty() {
        return Err("This game has no saves yet".into());
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for rel in paths.iter().filter(|rel| content_root.join(rel).is_dir()) {
        dirs.push(rel.clone());
        dirs_under(content_root, rel, &mut dirs);
    }
    let mut xuids: Vec<String> = paths.iter().filter_map(|rel| parts(rel).first().cloned()).collect();
    xuids.dedup();
    let named: Vec<(String, PathBuf)> = files.iter().map(|(rel, abs)| (zip_name(rel), abs.clone())).collect();
    let dir_names: Vec<String> = dirs.iter().map(|d| zip_name(d)).collect();
    let bytes = write_zip(dest, &named, &dir_names, &format!("Xenia360 saves export for {title}"))?;
    Ok(ArchiveInfo { xuids, files: files.len(), bytes })
}

/// Check a saves archive for `title_id`. Blocking.
pub fn inspect_saves(path: &Path, owner: impl Into<SaveOwner>) -> Result<ArchiveInfo, String> {
    let owner = owner.into();
    let mut archive = open(path)?;
    let (entries, bytes) = checked_entries(&mut archive, |c| is_save_path(c, &owner))
        .map_err(|e| if e.starts_with("This archive has a file") { "These are not saves for this game".to_string() } else { e })?;
    let files = entries.iter().filter(|(_, dir)| !dir).count();
    if files == 0 {
        return Err("This archive has no saves in it".into());
    }
    let mut xuids: Vec<String> = entries.iter().filter_map(|(rel, _)| parts(rel).first().map(|x| x.to_uppercase())).collect();
    xuids.sort();
    xuids.dedup();
    Ok(ArchiveInfo { xuids, files, bytes })
}

/// Replace a title's saves with an archive's, after backing up the current
/// ones (`saves::restore`). Returns what was imported and the safety backup.
/// Blocking; never while the game runs.
pub fn import_saves(
    content_root: &Path,
    backups: &Path,
    owner: impl Into<SaveOwner>,
    path: &Path,
) -> Result<(ArchiveInfo, Option<saves::Backup>), String> {
    let owner = owner.into();
    let title = owner.title();
    let info = inspect_saves(path, &owner)?;
    let mut archive = open(path)?;
    let (entries, _) = checked_entries(&mut archive, |c| is_save_path(c, &owner))?;
    fs::create_dir_all(backups).map_err(|e| e.to_string())?;
    let staging = tempfile::tempdir_in(backups).map_err(|e| e.to_string())?;
    // Upper-case the XUID and title folders the way Xenia writes them.
    let normalized: Vec<(PathBuf, bool)> = entries
        .iter()
        .map(|(rel, dir)| {
            // Only the IDs: save folder names are the game's own.
            let mut c = parts(rel);
            c[0] = c[0].to_uppercase();
            if c.len() > 1 {
                c[1] = c[1].to_uppercase();
            }
            if c.len() > 3 && c[1] == DASHBOARD {
                c[3] = c[3].to_uppercase();
            }
            if c.len() == 5 && c[1] == DASHBOARD {
                c[4] = format!("{title}.gpd");
            }
            (c.iter().collect(), *dir)
        })
        .collect();
    extract(&mut archive, &normalized, staging.path())?;
    let snapshot = saves::Backup { path: staging.path().to_path_buf(), created: saves::now(), files: info.files, bytes: info.bytes };
    let safety = saves::restore(content_root, backups, &owner, &snapshot, saves::now())?;
    Ok((info, safety))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XUID: &str = "E030000012345678";

    fn tree(root: &Path, files: &[(&str, &[u8])]) {
        for (rel, data) in files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
    }

    fn profile_tree(root: &Path, name: &str) {
        let account = super::super::profile::tests_account(name);
        tree(root, &[
            (&format!("{XUID}/FFFE07D1/00010000/{XUID}/Account"), &account),
            (&format!("{XUID}/FFFE07D1/00010000/{XUID}/4D53082D.gpd"), b"gpd"),
            (&format!("{XUID}/4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav"), b"save one"),
            (&format!("{XUID}/4D53082D/Headers/00000001/Gears2Checkpoint.header"), b"header"),
            (&format!("{XUID}/415707DA/00000001/save_content/bbsave.dat"), b"other game"),
        ]);
    }

    #[test]
    fn profile_round_trip_and_replace() {
        let here = tempfile::tempdir().unwrap();
        let there = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        profile_tree(here.path(), "PLAYER ONE");
        assert_eq!(list_profiles(here.path()), [ProfileSummary { xuid: XUID.into(), gamertag: "PLAYER ONE".into() }]);

        let zip = out.path().join("p.zip");
        let exported = export_profile(here.path(), XUID, &zip).unwrap();
        assert_eq!(exported.files, 5);
        assert!(export_profile(here.path(), XUID, &zip).is_err(), "never overwrites");
        let checked = inspect_profile(&zip).unwrap();
        assert_eq!((checked.xuid.as_str(), checked.gamertag.as_str(), checked.info.files), (XUID, "PLAYER ONE", 5));

        import_profile(there.path(), &zip, None).unwrap();
        let save = format!("{XUID}/4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav");
        assert_eq!(fs::read(there.path().join(&save)).unwrap(), b"save one");
        // Already there: refused unless replacing, which keeps a copy.
        assert!(import_profile(there.path(), &zip, None).is_err());
        fs::write(there.path().join(&save), b"newer").unwrap();
        let kept = out.path().join("kept");
        import_profile(there.path(), &zip, Some(&kept)).unwrap();
        assert_eq!(fs::read(there.path().join(&save)).unwrap(), b"save one");
        assert_eq!(fs::read(kept.join("4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav")).unwrap(), b"newer");
        // No staging folders left in the content folder.
        assert_eq!(fs::read_dir(there.path()).unwrap().count(), 1);
    }

    #[test]
    fn saves_round_trip_through_restore() {
        let root = tempfile::tempdir().unwrap();
        let backups = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        profile_tree(root.path(), "PLAYER ONE");
        let zip = out.path().join("s.zip");
        let exported = export_saves(root.path(), "4d53082d", &zip).unwrap();
        assert_eq!((exported.files, exported.xuids.clone()), (3, vec![XUID.to_string()]));
        assert_eq!(inspect_saves(&zip, "4D53082D").unwrap().files, 3);
        assert_eq!(inspect_saves(&zip, "415707DA").unwrap_err(), "These are not saves for this game");

        let save = root.path().join(format!("{XUID}/4D53082D/00000001/Gears2Checkpoint/Gears2Checkpoint0.sav"));
        fs::write(&save, b"played on").unwrap();
        let (info, safety) = import_saves(root.path(), backups.path(), "4D53082D", &zip).unwrap();
        assert!(save.exists(), "save folder names keep their case");
        assert_eq!(info.files, 3);
        assert_eq!(fs::read(&save).unwrap(), b"save one");
        assert!(safety.is_some(), "the replaced saves were backed up");
        // The other game's saves are untouched.
        assert!(root.path().join(format!("{XUID}/415707DA/00000001/save_content/bbsave.dat")).exists());
        // Only the safety backup is left in the backups folder.
        assert_eq!(fs::read_dir(backups.path()).unwrap().count(), 1);
    }

    #[test]
    fn hostile_archives_are_refused() {
        let out = tempfile::tempdir().unwrap();
        let make = |name: &str, entries: &[&str]| {
            let path = out.path().join(name);
            let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
            for entry in entries {
                zip.start_file(*entry, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(b"x").unwrap();
            }
            zip.finish().unwrap();
            path
        };
        let escape = make("a.zip", &[&format!("{XUID}/4D53082D/00000001/../../../../evil")]);
        assert!(inspect_saves(&escape, "4D53082D").is_err());
        let stray = make("b.zip", &[&format!("{XUID}/4D53082D/00000001/s"), "readme.txt"]);
        assert!(inspect_saves(&stray, "4D53082D").is_err());
        let other_profile_file = make("c.zip", &[&format!("{XUID}/FFFE07D1/00010000/{XUID}/Account")]);
        assert!(inspect_saves(&other_profile_file, "4D53082D").is_err());
        let not_profile = make("d.zip", &["photos/cat.jpg"]);
        assert!(inspect_profile(&not_profile).is_err());
        let mixed = make("e.zip", &[&format!("{XUID}/FFFE07D1/00010000/{XUID}/Account"), "0000000000000001/x"]);
        assert!(inspect_profile(&mixed).is_err());
        let text = out.path().join("f.zip");
        fs::write(&text, b"not a zip").unwrap();
        assert_eq!(inspect_profile(&text).unwrap_err(), "This is not a zip archive");
    }

    #[test]
    fn export_names_are_tidy() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        assert_eq!(export_name("PLAYER ONE", "profile", date), "PLAYER ONE profile 2026-12-12.zip");
        assert_eq!(export_name("Gears of War: Judgment", "saves", date), "Gears of War Judgment saves 2026-12-12.zip");
        assert_eq!(export_name("../", "saves", date), "Xenia saves 2026-12-12.zip");
    }
}

#[cfg(test)]
mod probe {
    use super::*;

    /// Round-trips the profile in the content folder `XENIA360_ARCHIVE_PROBE`
    /// (a scratch copy) through export and import, comparing every file.
    #[test]
    #[ignore]
    fn real_profile_round_trip() {
        let root = PathBuf::from(std::env::var("XENIA360_ARCHIVE_PROBE").unwrap());
        let profile = list_profiles(&root).into_iter().next().expect("a profile");
        let out = tempfile::tempdir().unwrap();
        let zip = out.path().join(export_name(&profile.gamertag, "profile", chrono::NaiveDate::from_ymd_opt(2026, 12, 12).unwrap()));
        let info = export_profile(&root, &profile.xuid, &zip).unwrap();
        let there = tempfile::tempdir().unwrap();
        let imported = import_profile(there.path(), &zip, None).unwrap();
        assert_eq!(imported.gamertag, profile.gamertag);
        let before = saves::files_under(&root, &[PathBuf::from(&profile.xuid)]);
        for (rel, abs) in &before {
            assert_eq!(fs::read(abs).unwrap(), fs::read(there.path().join(rel)).unwrap(), "{}", rel.display());
        }
        let saves_zip = out.path().join("saves.zip");
        let saves_info = export_saves(&root, "4D53082D", &saves_zip).unwrap();
        println!(
            "{}: {} files, {} bytes, zip {} bytes; Gears 2 saves {} files",
            profile.gamertag,
            info.files,
            info.bytes,
            fs::metadata(&zip).unwrap().len(),
            saves_info.files
        );
    }
}
