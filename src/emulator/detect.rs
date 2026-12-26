//! Auto-detection of the Xenia Canary executable.
//!
//! Xenia Canary is a portable build (no installer, no registry entry), so
//! detection scans the locations users conventionally keep emulator builds
//! in — plus the app's own download directory (`<data>/xenia`, where
//! [`crate::emulator::download`] installs builds) and the user's `PATH`.
//!
//! Executable names are verified against the official release assets
//! (xenia-canary/xenia-canary, checked live 2026-12-09): Windows builds ship
//! `xenia_canary.exe` (older builds `xenia-canary.exe`), Linux builds ship
//! `xenia_canary_linux.AppImage`.

use std::path::{Path, PathBuf};

/// Executable names known for Xenia / Xenia Canary builds (Windows + Linux).
pub const EXE_NAMES: [&str; 6] = [
    "xenia_canary.exe",
    "xenia-canary.exe",
    "xenia.exe",
    "xenia_canary_linux.AppImage",
    "xenia_canary",
    "xenia-canary",
];

/// Conventional sub-directories of a root that may hold an emulator build.
const SUBDIRS: [&str; 6] = ["Xenia", "Desktop", "Downloads", "Documents", "Games", "emulators"];

/// All directories to search, in priority order:
///
/// 1. `extra_dirs` (the app's own install location — checked first),
/// 2. Windows convention roots (`ProgramFiles`, `LOCALAPPDATA`, …),
/// 3. `$HOME` conventions (`.local/bin`, `.local/share`, Desktop, …),
/// 4. system-wide dirs (`/usr/local/bin`, `/usr/bin`, `/opt`),
/// 5. every directory on `PATH`.
fn candidate_dirs(extra_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    dirs.extend(extra_dirs.iter().cloned());

    // Windows convention roots (the env vars are simply absent elsewhere).
    let mut roots = vec![];
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA", "APPDATA", "USERPROFILE"] {
        if let Ok(v) = std::env::var(var) {
            roots.push(PathBuf::from(v));
        }
    }
    for root in &roots {
        dirs.push(root.clone());
        for sub in SUBDIRS {
            dirs.push(root.join(sub));
        }
    }

    // Home-directory conventions (Linux/macOS + Windows user folders).
    if let Ok(home) = std::env::var("HOME") {
        let home = Path::new(&home);
        for sub in [".local/bin", ".local/share", ".local/games", "bin", "Games"] {
            dirs.push(home.join(sub));
        }
    }

    // System-wide locations.
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/bin"));
    dirs.push(PathBuf::from("/opt"));

    // PATH — portable installs often land in ~/.local/bin etc.
    if let Ok(path) = std::env::var("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }

    dirs
}

/// Check that the path is a regular file with execute permissions on Linux.
/// Spawning the process still checks mount and session access.
pub fn is_launchable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Search `dirs` for a known Xenia executable (first launchable match wins).
pub fn detect_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        for name in EXE_NAMES {
            let candidate = dir.join(name);
            if is_launchable(&candidate) && !is_edge(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Auto-detect Xenia Canary. `extra_dirs` are searched first (the app passes
/// its own download/install directory so a previously downloaded build is
/// always found).
pub fn detect_xenia(extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    detect_in(&candidate_dirs(extra_dirs))
}

/// Convenience: is this path a plausible Xenia executable (name matches,
/// case-insensitive — e.g. `XenIA_Canary.EXE` or the mixed-case AppImage)?
pub fn is_xenia_exe(path: &Path) -> bool {
    is_edge(path) || path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| EXE_NAMES.iter().any(|known| known.eq_ignore_ascii_case(name)))
}

pub fn is_edge(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        name == "xenia_edge" || name == "xenia-edge" || name == "xenia_edge.exe"
            || (name.starts_with("xenia_edge_") && name.ends_with("_linux.appimage"))
            || (name == "xenia.exe" && names_edge_config(path))
    })
}

/// Newer Edge zips call the program just `xenia.exe`, like other Xenia
/// builds; the config file name inside it says which one it is.
fn names_edge_config(path: &Path) -> bool {
    const CONFIG: &[u8] = b"xenia-edge.config.toml";
    std::fs::read(path).is_ok_and(|bytes| bytes.windows(CONFIG.len()).any(|part| part == CONFIG))
}

/// Portable mode looks only inside Xenia360's own folder.
pub fn detect_portable(build: super::download::Build, dirs: &[PathBuf]) -> Option<PathBuf> {
    match build {
        super::download::Build::Canary => detect_in(dirs),
        super::download::Build::Edge => detect_edge_in(dirs),
    }
}

pub fn detect_edge() -> Option<PathBuf> {
    let mut dirs = candidate_dirs(&[]);
    if let Some(home) = std::env::var_os("HOME") {
        dirs.insert(0, PathBuf::from(home).join("Applications"));
    }
    detect_edge_in(&dirs)
}

fn detect_edge_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| {
        std::fs::read_dir(dir).ok()?.flatten().filter_map(|entry| {
            let path = entry.path();
            if is_edge(&path) && is_launchable(&path) {
                Some((entry.metadata().ok()?.modified().ok()?, path))
            } else {
                None
            }
        }).max_by_key(|(modified, _)| *modified).map(|(_, path)| path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_executable(path: &Path) {
        std::fs::write(path, b"fixture").unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[test]
    fn finds_canary_exe_in_dir() {
        let dir = std::env::temp_dir().join("xenia360-detect-test");
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("xenia_canary.exe");
        write_executable(&exe);

        assert_eq!(detect_in(&[dir.clone()]), Some(exe.clone()));

        std::fs::remove_file(&exe).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tells_a_plain_edge_program_from_other_builds() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("xenia.exe");
        write_executable(&exe);
        assert!(!is_edge(&exe));
        assert_eq!(detect_in(&[dir.path().into()]), Some(exe.clone()));
        std::fs::write(&exe, b"MZ..xenia-edge.config.toml\0..").unwrap();
        assert!(is_edge(&exe) && is_xenia_exe(&exe));
        assert_eq!(detect_in(&[dir.path().into()]), None);
        assert_eq!(detect_edge_in(&[dir.path().into()]), Some(exe));
    }

    #[test]
    fn finds_linux_appimage() {
        let dir = std::env::temp_dir().join("xenia360-detect-test-appimage");
        let _ = std::fs::create_dir_all(&dir);
        let app = dir.join("xenia_canary_linux.AppImage");
        write_executable(&app);

        assert_eq!(detect_in(&[dir.clone()]), Some(app.clone()));

        std::fs::remove_file(&app).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn skips_non_executable_file_before_appimage() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join("xenia360-detect-permissions-test");
        std::fs::create_dir_all(&dir).unwrap();
        let placeholder = dir.join("xenia_canary.exe");
        std::fs::write(&placeholder, b"placeholder").unwrap();
        std::fs::set_permissions(&placeholder, std::fs::Permissions::from_mode(0o644)).unwrap();
        let appimage = dir.join("xenia_canary_linux.AppImage");
        write_executable(&appimage);

        assert!(!is_launchable(&placeholder));
        assert_eq!(detect_in(std::slice::from_ref(&dir)), Some(appimage));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extra_dirs_win_over_the_rest() {
        // The app's install dir is searched first: even if a stale copy
        // exists elsewhere, the downloaded build takes priority.
        let a = std::env::temp_dir().join("xenia360-detect-extra-a");
        let b = std::env::temp_dir().join("xenia360-detect-extra-b");
        let _ = std::fs::create_dir_all(&a);
        let _ = std::fs::create_dir_all(&b);
        write_executable(&a.join("xenia_canary"));
        write_executable(&b.join("xenia_canary"));

        assert_eq!(
            detect_in(&[a.clone(), b.clone()]).as_deref(),
            Some(a.join("xenia_canary").as_path())
        );

        std::fs::remove_file(a.join("xenia_canary")).ok();
        std::fs::remove_file(b.join("xenia_canary")).ok();
        std::fs::remove_dir_all(&a).ok();
        std::fs::remove_dir_all(&b).ok();
    }

    #[test]
    fn ignores_wrong_names() {
        let dir = std::env::temp_dir().join("xenia360-detect-test2");
        let _ = std::fs::create_dir_all(&dir);
        let other = dir.join("notepad.exe");
        std::fs::write(&other, b"fake").unwrap();

        assert_eq!(detect_in(&[dir.clone()]), None);

        std::fs::remove_file(&other).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exe_name_recognition() {
        // Build paths with join() so the test is host-independent (a raw
        // "C:\..." literal is one filename on Unix).
        let full = Path::new("C:").join("xenia").join("xenia_canary.exe");
        assert!(is_xenia_exe(&full));
        assert!(is_xenia_exe(Path::new("XENIA-CANARY.EXE")));
        assert!(is_xenia_exe(Path::new("xenia_canary_linux.AppImage")));
        let other = Path::new("C:").join("tools").join("foo.exe");
        assert!(!is_xenia_exe(&other));
    }
}
