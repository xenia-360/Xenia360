//! Xbox LIVE Indie Games (XNA games).
//!
//! An indie game is not a title of its own on disk: its package is
//! downloadable content (type 2) of Microsoft's XNA title launcher
//! (584E07D2), which runs it. What it is called, its own Title ID and its
//! icon are in the package's `GameInfo.xml`, read here the way Xenia Edge
//! does (`kernel/xam/indie_game.cc`, `ReadIndieGame`): `GameInfo/TitleInfo`
//! with `TitleID` (decimal), `Name`, `VirtualTitleID` and `ImagePath`.
//! The description and publisher come from the package header
//! (`XContentMetadata`, `vfs/devices/stfs_xbox.h`).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::gamefile;
use super::scanner::{FoundGame, GameFormat};
use super::titleid;
use crate::emulator::content;

/// The XNA title launcher (`kXN_2002`), whose content indie games are.
pub const LAUNCHER_TITLE: &str = "584E07D2";

const DESCRIPTION: usize = 0xD11;
const PUBLISHER: usize = 0x1611;
const THUMBNAIL_SIZE: usize = 0x1712;
const THUMBNAIL: usize = 0x171A;
const THUMBNAIL_MAX: usize = 0x3D00;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndieGame {
    /// The game's own Title ID, uppercase hex.
    pub title_id: String,
    pub name: String,
    /// Starts the names of the game's saves, which are the launcher's.
    pub virtual_id: String,
    pub description: Option<String>,
    pub publisher: Option<String>,
    /// The game's picture as stored (usually PNG).
    pub icon: Option<Vec<u8>>,
}

/// Text of an XML file in the encodings its byte order mark can name.
fn decode_xml(bytes: &[u8]) -> Option<String> {
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|p| unit([p[0], p[1]])).collect();
        String::from_utf16(&units).ok()
    };
    let mut text = match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes)?,
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes)?,
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        // UTF-16 without a mark: "<" and a zero byte.
        [b'<', 0, ..] => utf16(bytes, u16::from_le_bytes)?,
        [0, b'<', ..] => utf16(bytes, u16::from_be_bytes)?,
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    text.truncate(text.trim_end_matches(['\0', ' ', '\r', '\n']).len());
    Some(text)
}

struct TitleInfo {
    title_id: u32,
    name: String,
    virtual_id: String,
    image: String,
}

fn parse_game_info(bytes: &[u8]) -> Option<TitleInfo> {
    let text = decode_xml(bytes)?;
    let doc = roxmltree::Document::parse(&text).ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "GameInfo" {
        return None;
    }
    let info = root.children().find(|n| n.tag_name().name() == "TitleInfo")?;
    let field = |name: &str| info.attribute(name).unwrap_or_default().trim().to_string();
    let title_id: u32 = field("TitleID").parse().ok().filter(|&id| id != 0)?;
    Some(TitleInfo { title_id, name: field("Name"), virtual_id: field("VirtualTitleID"), image: field("ImagePath") })
}

fn header_text(header: &[u8], at: usize, bytes: usize) -> Option<String> {
    let units: Vec<u16> = header
        .get(at..at + bytes)?
        .chunks_exact(2)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units).trim().to_string()).filter(|t| !t.is_empty())
}

/// A file directly in an extracted package's folder, whatever its case.
fn folder_file(folder: &Path, name: &str) -> Option<Vec<u8>> {
    let entry = fs::read_dir(folder)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))?;
    fs::read(entry.path()).ok()
}

/// Is this package file made like an indie game: the launcher's content?
fn is_launcher_content(info: &content::PackageInfo) -> bool {
    info.content_type == content::MARKETPLACE && info.title_id == LAUNCHER_TITLE
}

/// The indie game in a package file, or in the folder Xenia Edge extracted
/// one to. None for anything else. Reads a few blocks of the file.
pub fn read(path: &Path) -> Option<IndieGame> {
    if path.is_dir() {
        let info = parse_game_info(&folder_file(path, "GameInfo.xml")?)?;
        let icon = folder_file(path, &info.image);
        return Some(game(info, None, icon));
    }
    let package = content::read_package(path)?;
    if !is_launcher_content(&package) {
        return None;
    }
    let info = match gamefile::package_root_file(path, "GameInfo.xml") {
        Ok(xml) => parse_game_info(&xml),
        Err(e) => {
            eprintln!("xenia360: {}: {e}", path.display());
            None
        }
    }?;
    let mut header = Vec::new();
    let end = (THUMBNAIL + THUMBNAIL_MAX) as u64;
    fs::File::open(path).ok()?.take(end).read_to_end(&mut header).ok()?;
    let icon = Some(info.image.as_str())
        .filter(|name| !name.is_empty())
        .and_then(|name| gamefile::package_root_file(path, name).ok())
        .or_else(|| {
            let size = u32::from_be_bytes(header.get(THUMBNAIL_SIZE..THUMBNAIL_SIZE + 4)?.try_into().ok()?) as usize;
            header.get(THUMBNAIL..THUMBNAIL + size.min(THUMBNAIL_MAX)).filter(|b| !b.is_empty()).map(<[u8]>::to_vec)
        });
    Some(game(info, Some(&header), icon))
}

fn game(info: TitleInfo, header: Option<&[u8]>, icon: Option<Vec<u8>>) -> IndieGame {
    IndieGame {
        title_id: titleid::format_title_id(info.title_id),
        name: info.name,
        virtual_id: info.virtual_id,
        description: header.and_then(|h| header_text(h, DESCRIPTION, 256)),
        publisher: header.and_then(|h| header_text(h, PUBLISHER, 128)),
        icon,
    }
}

/// The library entry for the indie game at `path`, if it is one.
pub fn found(path: &Path) -> Option<FoundGame> {
    let game = read(path)?;
    let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Some(FoundGame {
        launch_path: path.to_path_buf(),
        format: GameFormat::Indie,
        title_id: Some(game.title_id.clone()),
        name_hint: if game.name.is_empty() { file } else { game.name.clone() },
        indie: Some(game),
    })
}

/// Where Xenia Edge keeps installed indie games
/// (`ContentManager::IndieGamesPath`: profile 0, the launcher, DLC).
pub fn installed_dir(content_root: &Path) -> PathBuf {
    content_root.join("0000000000000000").join(LAUNCHER_TITLE).join(format!("{:08X}", content::MARKETPLACE))
}

/// The indie games installed in Xenia Edge: package files, and folders Edge
/// extracted (which it runs only from here).
pub fn scan_installed(content_root: &Path) -> Vec<FoundGame> {
    let Ok(entries) = fs::read_dir(installed_dir(content_root)) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths.iter().filter_map(|path| found(path)).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const SAMPLE_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<GameInfo><TitleInfo TitleID="1481967617" Name="Test &amp; Run" VirtualTitleID="ABCD1234" ImagePath="Icon.png" LauncherTitleID="1481508818" /></GameInfo>"#;

    /// A read-only STFS package holding `files` in its root, one block each.
    pub(crate) fn package(content_type: u32, title: u32, files: &[(&str, &[u8])]) -> Vec<u8> {
        const BLOCK: usize = 0x1000;
        const DATA: usize = 0xB000;
        let blocks = 1 + files.len();
        // Data start: hash table, then block 0 (file table) and the files.
        let mut out = vec![0u8; DATA + BLOCK * (1 + blocks)];
        out[..4].copy_from_slice(b"LIVE");
        let mut be32 = |at: usize, v: u32| out[at..at + 4].copy_from_slice(&v.to_be_bytes());
        be32(0x340, 0xAD0E);
        be32(0x344, content_type);
        be32(0x360, title);
        be32(0x379 + 0x1C, blocks as u32);
        out[0x379] = 0x24;
        out[0x379 + 2] = 1; // read-only
        out[0x379 + 3] = 1; // file table blocks (little-endian)
        for (at, text) in [(DESCRIPTION, "A small game."), (PUBLISHER, "Some Studio")] {
            for (i, unit) in text.encode_utf16().enumerate() {
                out[at + i * 2..at + i * 2 + 2].copy_from_slice(&unit.to_be_bytes());
            }
        }
        for block in 0..blocks {
            let info = DATA + block * 0x18 + 0x14;
            out[info..info + 4].copy_from_slice(&0x80FF_FFFFu32.to_be_bytes());
        }
        for (i, (name, data)) in files.iter().enumerate() {
            assert!(data.len() <= BLOCK);
            let entry = DATA + BLOCK + i * 0x40;
            out[entry..entry + name.len()].copy_from_slice(name.as_bytes());
            out[entry + 0x28] = name.len() as u8;
            out[entry + 0x29] = 1;
            out[entry + 0x2C] = 1;
            out[entry + 0x2F] = (i + 1) as u8;
            out[entry + 0x32..entry + 0x34].copy_from_slice(&0xFFFFu16.to_be_bytes());
            out[entry + 0x34..entry + 0x38].copy_from_slice(&(data.len() as u32).to_be_bytes());
            let at = DATA + BLOCK * (2 + i);
            out[at..at + data.len()].copy_from_slice(data);
        }
        out
    }

    pub(crate) fn sample() -> Vec<u8> {
        package(content::MARKETPLACE, 0x584E_07D2, &[("GameInfo.xml", SAMPLE_XML.as_bytes()), ("Icon.png", b"\x89PNG icon")])
    }

    #[test]
    fn reads_a_game_from_its_package_and_from_an_extracted_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("5855ABCD");
        fs::write(&path, sample()).unwrap();
        let game = read(&path).unwrap();
        assert_eq!(game.title_id, titleid::format_title_id(1_481_967_617));
        assert_eq!(game.name, "Test & Run");
        assert_eq!(game.virtual_id, "ABCD1234");
        assert_eq!(game.description.as_deref(), Some("A small game."));
        assert_eq!(game.publisher.as_deref(), Some("Some Studio"));
        assert_eq!(game.icon.as_deref(), Some(&b"\x89PNG icon"[..]));

        let folder = dir.path().join("extracted");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("gameinfo.XML"), SAMPLE_XML).unwrap();
        let game = read(&folder).unwrap();
        assert_eq!((game.name.as_str(), game.icon), ("Test & Run", None));
    }

    #[test]
    fn other_packages_and_broken_files_are_not_indie_games() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p");
        let xml = ("GameInfo.xml", SAMPLE_XML.as_bytes());
        // Another title's DLC, the launcher's own update, no GameInfo.xml,
        // and a Title ID that isn't a number.
        for bytes in [
            package(content::MARKETPLACE, 0x4D53_082D, &[xml]),
            package(content::INSTALLER, 0x584E_07D2, &[xml]),
            package(content::MARKETPLACE, 0x584E_07D2, &[("Other.xml", b"<a/>")]),
            package(content::MARKETPLACE, 0x584E_07D2, &[("GameInfo.xml", b"<GameInfo><TitleInfo TitleID=\"x\"/></GameInfo>")]),
            b"LIVE".to_vec(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(read(&path), None);
        }
        assert_eq!(read(&dir.path().join("missing")), None);
        assert_eq!(read(dir.path()), None);
    }

    #[test]
    fn game_info_is_read_in_every_encoding() {
        let xml = SAMPLE_XML.replace("utf-8", "utf-16");
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain(xml.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain(xml.encode_utf16().flat_map(u16::to_be_bytes)).collect();
        let bom: Vec<u8> = [0xEF, 0xBB, 0xBF].into_iter().chain(SAMPLE_XML.bytes()).collect();
        for bytes in [le, be, bom] {
            assert_eq!(parse_game_info(&bytes).unwrap().name, "Test & Run");
        }
    }

    #[test]
    fn installed_games_are_found_where_edge_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scan_installed(dir.path()).is_empty());
        let games = installed_dir(dir.path());
        assert!(games.ends_with("0000000000000000/584E07D2/00000002"));
        fs::create_dir_all(games.join("folder")).unwrap();
        fs::write(games.join("folder/GameInfo.xml"), SAMPLE_XML).unwrap();
        fs::write(games.join("package"), sample()).unwrap();
        fs::write(games.join("notes.txt"), "x").unwrap();
        let found = scan_installed(dir.path());
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|g| g.format == GameFormat::Indie && g.name_hint == "Test & Run"));
    }
}
