//! What a game's own files say about it, cached so each game is read once:
//! its SPA (name, achievements, icons) from `default.xex`, or for a package
//! whose executable cannot be read, the title name and icon in its header.
//!
//! Cache folder `<data>/gameinfo/`: `<TID>.spa` (the SPA as found),
//! `<TID>.png` (the title icon), `<TID>.title` (a package header's name when
//! there is no SPA), `<TID>.virtual` (an indie game's virtual title ID, which
//! names its saves) and `<TID>.none` (nothing could be read; not retried
//! until the library is rescanned by hand).
//!
//! Used offline as the fallback for the online metadata: the game's real
//! name instead of its file name, and its icon on a cover-less tile.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use crate::emulator::achievements::{self, GameSpa};
use crate::library::{gamefile, xex};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameInfo {
    pub title: Option<String>,
    pub icon: Option<PathBuf>,
    /// An indie game's virtual title ID, which starts its save names.
    pub virtual_id: Option<String>,
}

fn dir() -> PathBuf {
    crate::config::app_data_dir().join("gameinfo")
}

fn known() -> &'static RwLock<HashMap<String, GameInfo>> {
    static KNOWN: OnceLock<RwLock<HashMap<String, GameInfo>>> = OnceLock::new();
    KNOWN.get_or_init(Default::default)
}

/// The cached name and icon of a game (filled by `refresh`).
pub fn get(title_id: &str) -> Option<GameInfo> {
    known().read().ok()?.get(title_id).cloned()
}

fn is_title_id(tid: &str) -> bool {
    tid.len() == 8 && tid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The game's SPA: from the cache, else read from the game file (and
/// cached). None when the game carries none or its files cannot be read.
pub fn spa(title_id: &str, game: &Path) -> Option<GameSpa> {
    if !is_title_id(title_id) {
        return None;
    }
    let cache = dir().join(format!("{title_id}.spa"));
    if let Ok(bytes) = fs::read(&cache) {
        return achievements::parse_spa(&bytes);
    }
    let bytes = extract(title_id, game).ok()?;
    achievements::parse_spa(&bytes)
}

/// Read a game's SPA from its files and cache it (and its icon).
fn extract(title_id: &str, game: &Path) -> Result<Vec<u8>, String> {
    let bytes = gamefile::default_xex(game).and_then(|x| xex::spa(&x))?;
    let parsed = achievements::parse_spa(&bytes).ok_or("unreadable achievement data")?;
    let dir = dir();
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    write(&dir.join(format!("{title_id}.spa")), &bytes)?;
    if let Some(icon) = parsed.icon {
        write(&dir.join(format!("{title_id}.png")), &icon)?;
    }
    Ok(bytes)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut tmp, bytes).map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

/// An indie game's picture as PNG, whatever format it came in.
fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::load_from_memory(bytes).ok()?.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// Read (once) and remember the name and icon of every game listed as
/// (Title ID, game file). Slow the first time (each executable is
/// decrypted and decompressed, ~0.2 s a disc); later runs only read the
/// cache. `retry` also retries games that failed before. Runs on a worker.
pub fn refresh(games: &[(String, PathBuf)], retry: bool) -> bool {
    let dir = dir();
    let _ = fs::create_dir_all(&dir);
    let mut found = HashMap::new();
    for (tid, path) in games {
        if !is_title_id(tid) || found.contains_key(tid) {
            continue;
        }
        let spa = dir.join(format!("{tid}.spa"));
        let none = dir.join(format!("{tid}.none"));
        let title_file = dir.join(format!("{tid}.title"));
        let icon = dir.join(format!("{tid}.png"));
        let virtual_file = dir.join(format!("{tid}.virtual"));
        if !spa.exists() && (retry || !none.exists()) {
            if let Some(game) = super::indie::read(path) {
                // No SPA: its GameInfo.xml names it.
                let _ = write(&title_file, game.name.as_bytes());
                let _ = write(&virtual_file, game.virtual_id.as_bytes());
                if let Some(png) = game.icon.as_deref().and_then(to_png) {
                    let _ = write(&icon, &png);
                }
                let _ = write(&none, b"");
            } else if extract(tid, path).is_ok() {
                let _ = fs::remove_file(&none);
            } else if let Some((name, png)) = gamefile::package_title(path) {
                // A package whose executable could not be read: its header
                // still names the game and carries its icon.
                if let Some(name) = name {
                    let _ = write(&title_file, name.as_bytes());
                }
                if let Some(png) = png {
                    let _ = write(&icon, &png);
                }
                let _ = write(&none, b"");
            } else {
                let _ = write(&none, b"");
            }
        }
        let title = fs::read(&spa)
            .ok()
            .and_then(|bytes| achievements::spa_title(&bytes))
            .or_else(|| fs::read_to_string(&title_file).ok().filter(|t| !t.trim().is_empty()));
        let virtual_id = fs::read_to_string(&virtual_file).ok().filter(|id| !id.is_empty());
        let info = GameInfo { title, icon: icon.exists().then_some(icon), virtual_id };
        found.insert(tid.clone(), info);
    }
    let Ok(mut known) = known().write() else { return false };
    let changed = *known != found;
    *known = found;
    changed
}
