//! Portable mode: everything Xenia360 writes stays in its own folder.
//!
//! It is on when `xenia360-portable.txt` sits beside the program (the
//! portable Windows download has one). Not Xenia's own `portable.txt`: people
//! keep Xenia360 in a portable Xenia's folder, and their library must not
//! move because of that.
//!
//! ```text
//! xenia360.exe
//! xenia360-portable.txt
//! Games/               a library folder from the first start
//! data/                database, artwork, backups, downloads
//! data/xenia/          the emulators
//! data/xenia-storage/  Xenia's settings, saves, updates and system files
//! ```
//!
//! The database holds full paths. When the folder has moved (or its drive
//! got another letter) since the last start, [`start`] corrects the ones
//! that were inside it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::AppSettings;
use crate::library::cache::Cache;

pub const MARKER: &str = "xenia360-portable.txt";
/// Settings key: the folder at the last start.
const ROOT_KEY: &str = "portable-root";

/// Xenia360's folder, in portable mode.
pub fn root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| root_of(&std::env::current_exe().ok()?)).as_deref()
}

fn root_of(exe: &Path) -> Option<PathBuf> {
    let folder = exe.parent()?;
    folder.join(MARKER).is_file().then(|| folder.to_path_buf())
}

pub fn data_dir(root: &Path) -> PathBuf {
    root.join("data")
}

/// The folder Xenia gets as `--storage_root` instead of the user's Documents.
pub fn xenia_storage() -> Option<PathBuf> {
    root().map(storage_in)
}

fn storage_in(root: &Path) -> PathBuf {
    data_dir(root).join("xenia-storage")
}

/// `path` with `old` at its start replaced by `new`; None when it is not
/// inside `old`.
fn rebase(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for want in old.components() {
        let (want, got) = (want.as_os_str(), rest.next()?.as_os_str().to_os_string());
        // Windows paths differ in case for the same folder.
        if got != want && !(cfg!(windows) && got.eq_ignore_ascii_case(want)) {
            return None;
        }
    }
    let rest = rest.as_path();
    Some(if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) })
}

/// Where a saved path is now. A file still at its old place and not at the
/// new one did not move along (Xenia360 used to be on a drive's top level).
fn moved(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    rebase(path, old, new).filter(|now| now.exists() || !path.exists())
}

/// Prepare the folder at startup, before the settings are used.
pub fn start(root: &Path, cache: &Cache) -> rusqlite::Result<()> {
    let _ = std::fs::create_dir_all(storage_in(root));
    let last = cache.get_setting(ROOT_KEY)?.map(PathBuf::from);
    match &last {
        Some(old) if old == root => return Ok(()),
        Some(old) => {
            eprintln!("xenia360: the portable folder moved from {} to {}", old.display(), root.display());
            cache.rewrite_paths(|path| {
                moved(Path::new(path), old, root).map(|now| now.to_string_lossy().into_owned())
            })?;
            let mut settings = AppSettings::load(cache);
            settings.rewrite_paths(|path| moved(path, old, root));
            save(&settings, cache);
        }
        None => {
            let mut settings = AppSettings::load(cache);
            let games = root.join("Games");
            if settings.library_dirs.is_empty() && std::fs::create_dir_all(&games).is_ok() {
                settings.library_dirs.push(games);
                save(&settings, cache);
            }
        }
    }
    cache.set_setting(ROOT_KEY, &root.to_string_lossy())
}

fn save(settings: &AppSettings, cache: &Cache) {
    if let Err(e) = settings.save(cache) {
        eprintln!("xenia360: settings save failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InstalledBuild;
    use crate::emulator::{download::Build, profile::OfflineProfile};
    use crate::library::scanner::{FoundGame, GameFormat};

    #[test]
    fn only_the_marker_turns_it_on() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("xenia360.exe");
        // Xenia's own marker says nothing about Xenia360.
        std::fs::write(dir.path().join("portable.txt"), "").unwrap();
        assert_eq!(root_of(&exe), None);
        std::fs::write(dir.path().join(MARKER), "").unwrap();
        assert_eq!(root_of(&exe).as_deref(), Some(dir.path()));
    }

    #[test]
    fn rebase_replaces_whole_folder_names_only() {
        let (old, new) = (Path::new("/a/x360"), Path::new("/b"));
        assert_eq!(rebase(Path::new("/a/x360/data/db"), old, new), Some("/b/data/db".into()));
        assert_eq!(rebase(Path::new("/a/x360"), old, new), Some("/b".into()));
        assert_eq!(rebase(Path::new("/a/x3600/data"), old, new), None);
        assert_eq!(rebase(Path::new("/games"), old, new), None);
    }

    #[cfg(windows)]
    #[test]
    fn rebase_follows_a_drive_letter() {
        let (old, new) = (Path::new(r"E:\Xenia360"), Path::new(r"F:\Xenia360"));
        assert_eq!(rebase(Path::new(r"e:\XENIA360\Games\a.iso"), old, new), Some(r"F:\Xenia360\Games\a.iso".into()));
        assert_eq!(rebase(Path::new(r"D:\Xenia360\a.iso"), old, new), None);
        assert_eq!(rebase(Path::new(r"E:\Games\a.iso"), Path::new(r"E:\"), Path::new(r"F:\")), Some(r"F:\Games\a.iso".into()));
    }

    #[test]
    fn a_moved_folder_keeps_its_library_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new, outside) = (dir.path().join("one"), dir.path().join("two"), dir.path().join("elsewhere"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(data_dir(&old)).unwrap();
        let cache = Cache::open(&data_dir(&old).join("xenia360.db")).unwrap();
        start(&old, &cache).unwrap();

        // The first start makes the Games folder the library.
        let mut settings = AppSettings::load(&cache);
        assert_eq!(settings.library_dirs, [old.join("Games")]);
        settings.library_dirs.push(outside.clone());
        let install = InstalledBuild { version: Some("1".into()), portable_root: Some(storage_in(&old)) };
        settings.set_build(Build::Edge, old.join("data/xenia/edge/1/xenia_edge.exe"), install);
        let profile = OfflineProfile { name: "P".into(), xuid: "E0".into(), content_root: storage_in(&old).join("content") };
        settings.offline_profile = Some(profile);
        settings.save(&cache).unwrap();
        let game = |path: PathBuf| FoundGame {
            launch_path: path,
            format: GameFormat::Iso,
            title_id: None,
            name_hint: "G".into(),
            indie: None,
        };
        let ids = cache.upsert_discovered(&[game(old.join("Games/a.iso")), game(outside.join("b.iso"))]).unwrap();
        let cover = old.join("data/artwork/a.jpg");
        cache.set_artwork(ids[0], Some(&cover.to_string_lossy()), None).unwrap();
        drop(cache);

        std::fs::rename(&old, &new).unwrap();
        let cache = Cache::open(&data_dir(&new).join("xenia360.db")).unwrap();
        start(&new, &cache).unwrap();
        let settings = AppSettings::load(&cache);
        assert_eq!(settings.library_dirs, [new.join("Games"), outside.clone()]);
        assert_eq!(settings.build_path(Build::Edge), Some(new.join("data/xenia/edge/1/xenia_edge.exe").as_path()));
        assert_eq!(settings.install(Build::Edge).portable_root, Some(storage_in(&new)));
        assert_eq!(settings.offline_profile.unwrap().content_root, storage_in(&new).join("content"));
        let rows = cache.list_games().unwrap();
        let row = |id| rows.iter().find(|r| r.id == id).unwrap();
        assert_eq!(Path::new(&row(ids[0]).path), new.join("Games/a.iso"));
        assert_eq!(row(ids[0]).cover_path.as_deref().map(Path::new), Some(new.join("data/artwork/a.jpg").as_path()));
        assert_eq!(Path::new(&row(ids[1]).path), outside.join("b.iso"));
    }

    #[test]
    fn games_that_stayed_behind_keep_their_path() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("drive"), dir.path().join("new"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("a.iso"), "").unwrap();
        assert_eq!(moved(&old.join("a.iso"), &old, &new), None);
        assert_eq!(moved(&old.join("gone.iso"), &old, &new), Some(new.join("gone.iso")));
    }
}
