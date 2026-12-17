//! Achievements and gamerscore from a Xenia profile's GPD files (read-only).
//!
//! Layout as Xenia Canary keeps it (`src/xenia/kernel/xam/xdbf/`):
//! `<content_root>/<XUID>/FFFE07D1/00010000/<XUID>/` holds `FFFE07D1.gpd`
//! (the dashboard GPD: one Title entry per game played) and one
//! `<TitleID>.gpd` per game (its achievements and their icons).
//!
//! A GPD is an XDBF file (`xdbf_io.h`): a 24-byte header (magic `XDBF`,
//! version, entry_count, entry_used, free_count, free_used, all BE u32),
//! `entry_count` 18-byte entries (section u16, id u64, offset u32, size u32),
//! `free_count` 8-byte free slots, then the data the offsets point into.
//! Sections (`gpd_info.h` `GpdSection`): 1 achievement, 2 image (PNG),
//! 4 title. Ids 0x100000000 and 0x200000000 are sync entries, not data.

use std::fs;
use std::path::{Path, PathBuf};

const DASHBOARD_ID: &str = "FFFE07D1";
const PROFILE_TYPE: &str = "00010000";

const SECTION_ACHIEVEMENT: u16 = 1;
const SECTION_IMAGE: u16 = 2;
const SECTION_TITLE: u16 = 4;
/// `AchievementFlags::kShowUnachieved`: the details show while locked.
const FLAG_SHOW_UNACHIEVED: u32 = 0x8;
/// `AchievementFlags::kAchieved`.
const FLAG_ACHIEVED: u32 = 0x20000;
/// `X_XDBF_GPD_ACHIEVEMENT` without its strings.
const ACHIEVEMENT_LEN: usize = 0x1C;
/// `X_XDBF_GPD_TITLE_PLAYED` without its name.
const TITLE_LEN: usize = 0x28;
/// Seconds from 1601-01-01 (FILETIME) to 1970-01-01.
const FILETIME_UNIX_DIFF: i64 = 11_644_473_600;
/// GPDs are tens of KB; refuse anything absurd.
const MAX_GPD: u64 = 16 << 20;

struct Entry<'a> {
    section: u16,
    id: u64,
    data: &'a [u8],
}

fn is_sync(id: u64) -> bool {
    id == 0x1_0000_0000 || id == 0x2_0000_0000
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// The used entries of an XDBF file; entries pointing outside it are skipped.
fn entries(bytes: &[u8]) -> Option<Vec<Entry<'_>>> {
    if bytes.get(..4)? != b"XDBF" {
        return None;
    }
    let entry_count = be32(bytes, 8)? as usize;
    let entry_used = be32(bytes, 12)? as usize;
    let free_count = be32(bytes, 16)? as usize;
    if entry_used > entry_count {
        return None;
    }
    let data_start = 24usize.checked_add(entry_count.checked_mul(18)?)?.checked_add(free_count.checked_mul(8)?)?;
    let mut out = Vec::with_capacity(entry_used);
    for i in 0..entry_used {
        let at = 24 + i * 18;
        let section = u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?);
        let id = be64(bytes, at + 2)?;
        let offset = be32(bytes, at + 10)? as usize;
        let size = be32(bytes, at + 14)? as usize;
        let start = data_start.checked_add(offset)?;
        if let Some(data) = start.checked_add(size).and_then(|end| bytes.get(start..end)) {
            out.push(Entry { section, id, data });
        }
    }
    Some(out)
}

/// Read `count` NUL-terminated big-endian UTF-16 strings.
fn strings(mut bytes: &[u8], count: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .take_while(|&unit| unit != 0)
            .collect();
        bytes = bytes.get((units.len() + 1) * 2..).unwrap_or(&[]);
        out.push(String::from_utf16_lossy(&units).trim().to_string());
    }
    out
}

/// FILETIME (100 ns since 1601) to Unix seconds; None for 0.
fn unix_time(filetime: u64) -> Option<i64> {
    (filetime != 0).then(|| (filetime / 10_000_000) as i64 - FILETIME_UNIX_DIFF)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Achievement {
    pub id: u32,
    pub name: String,
    /// Shown once unlocked.
    pub description: String,
    /// Shown while locked ("how to unlock").
    pub locked_description: String,
    pub gamerscore: u32,
    pub unlocked: bool,
    /// Unix seconds; None when locked or the time is unknown.
    pub unlocked_at: Option<i64>,
    /// Locked and its details are hidden until it unlocks.
    pub secret: bool,
    pub image_id: u32,
}

/// One game's achievements, in the game's own order, and the icons the
/// profile holds for them (Xenia stores an icon once it unlocks).
#[derive(Clone, Debug, Default)]
pub struct TitleAchievements {
    pub achievements: Vec<Achievement>,
    pub images: Vec<(u32, Vec<u8>)>,
}

impl TitleAchievements {
    pub fn unlocked(&self) -> usize {
        self.achievements.iter().filter(|a| a.unlocked).count()
    }
    pub fn gamerscore(&self) -> (u32, u32) {
        let earned = self.achievements.iter().filter(|a| a.unlocked).map(|a| a.gamerscore).sum();
        (earned, self.achievements.iter().map(|a| a.gamerscore).sum())
    }
    pub fn image(&self, id: u32) -> Option<&[u8]> {
        self.images.iter().find(|(image, _)| *image == id).map(|(_, data)| data.as_slice())
    }
}

pub fn parse_title(bytes: &[u8]) -> Option<TitleAchievements> {
    let mut out = TitleAchievements::default();
    for entry in entries(bytes)? {
        if is_sync(entry.id) {
            continue;
        }
        match entry.section {
            SECTION_ACHIEVEMENT if entry.data.len() >= ACHIEVEMENT_LEN => {
                let d = entry.data;
                let flags = be32(d, 0x10)?;
                let unlocked = flags & FLAG_ACHIEVED != 0;
                let mut text = strings(&d[ACHIEVEMENT_LEN..], 3).into_iter();
                out.achievements.push(Achievement {
                    id: be32(d, 0x4)?,
                    image_id: be32(d, 0x8)?,
                    gamerscore: be32(d, 0xC)?,
                    unlocked,
                    unlocked_at: if unlocked { unix_time(be64(d, 0x14)?) } else { None },
                    secret: !unlocked && flags & FLAG_SHOW_UNACHIEVED == 0,
                    name: text.next().unwrap_or_default(),
                    description: text.next().unwrap_or_default(),
                    locked_description: text.next().unwrap_or_default(),
                });
            }
            SECTION_IMAGE if entry.data.starts_with(b"\x89PNG") => {
                out.images.push((entry.id as u32, entry.data.to_vec()));
            }
            _ => {}
        }
    }
    out.achievements.sort_by_key(|a| a.id);
    Some(out)
}

/// What a game's own SPA (the XDBF resource in its executable) says about
/// it: its name, its full achievement list (all locked) with every icon,
/// and its title icon.
#[derive(Clone, Debug, Default)]
pub struct GameSpa {
    pub title: Option<String>,
    pub achievements: TitleAchievements,
    pub icon: Option<Vec<u8>>,
}

/// SPA sections and ids (Xenia `spa_info.h`, `xdbf_io.h`).
const SPA_METADATA: u16 = 1;
const SPA_IMAGE: u16 = 2;
const SPA_STRINGS: u16 = 3;
const SPA_TITLE: u64 = 0x8000;
const XACH: u64 = 0x5841_4348;
const XSTC: u64 = 0x5853_5443;
/// `XLanguage::kEnglish`.
const ENGLISH: u64 = 1;
/// `AchievementTableEntry`.
const SPA_ACHIEVEMENT_LEN: usize = 0x24;

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// An `XSTR` string table: id → UTF-8 text.
fn spa_strings(data: &[u8]) -> Option<std::collections::HashMap<u16, String>> {
    if data.get(..4)? != b"XSTR" {
        return None;
    }
    let count = be16(data, 12)? as usize;
    let mut out = std::collections::HashMap::with_capacity(count);
    let mut at = 14;
    for _ in 0..count {
        let id = be16(data, at)?;
        let len = be16(data, at + 2)? as usize;
        let text = data.get(at + 4..at + 4 + len)?;
        out.insert(id, String::from_utf8_lossy(text).trim().to_string());
        at += 4 + len;
    }
    Some(out)
}

/// Only the game's name from an SPA (cheap: no achievements or images).
pub fn spa_title(bytes: &[u8]) -> Option<String> {
    let all = entries(bytes)?;
    let table = all
        .iter()
        .find(|e| e.section == SPA_STRINGS && e.id == ENGLISH)
        .or_else(|| all.iter().find(|e| e.section == SPA_STRINGS))?;
    spa_strings(table.data)?.remove(&(SPA_TITLE as u16)).filter(|t| !t.is_empty())
}

pub fn parse_spa(bytes: &[u8]) -> Option<GameSpa> {
    let all = entries(bytes)?;
    let find = |section: u16, id: u64| all.iter().find(|e| e.section == section && e.id == id).map(|e| e.data);
    // English first, then the game's default language, then any table.
    let default_language = find(SPA_METADATA, XSTC).and_then(|d| be32(d, 12)).map(u64::from);
    let table = find(SPA_STRINGS, ENGLISH)
        .or_else(|| default_language.and_then(|lang| find(SPA_STRINGS, lang)))
        .or_else(|| all.iter().find(|e| e.section == SPA_STRINGS).map(|e| e.data))
        .and_then(spa_strings)
        .unwrap_or_default();
    let text = |id: u16| table.get(&id).cloned().unwrap_or_default();

    let mut out = GameSpa::default();
    out.title = table.get(&(SPA_TITLE as u16)).filter(|t| !t.is_empty()).cloned();
    if let Some(xach) = find(SPA_METADATA, XACH)
        && xach.get(..4) == Some(b"XACH")
    {
        let count = be16(xach, 12)? as usize;
        for i in 0..count {
            let Some(d) = xach.get(14 + i * SPA_ACHIEVEMENT_LEN..14 + (i + 1) * SPA_ACHIEVEMENT_LEN) else { break };
            let flags = be32(d, 0x10)?;
            out.achievements.achievements.push(Achievement {
                id: u32::from(be16(d, 0)?),
                name: text(be16(d, 2)?),
                description: text(be16(d, 4)?),
                locked_description: text(be16(d, 6)?),
                image_id: be32(d, 8)?,
                gamerscore: u32::from(be16(d, 0xC)?),
                unlocked: false,
                unlocked_at: None,
                secret: flags & FLAG_SHOW_UNACHIEVED == 0,
            });
        }
    }
    for entry in all.iter().filter(|e| e.section == SPA_IMAGE && e.data.starts_with(b"\x89PNG")) {
        if entry.id == SPA_TITLE {
            out.icon = Some(entry.data.to_vec());
        } else {
            out.achievements.images.push((entry.id as u32, entry.data.to_vec()));
        }
    }
    out.achievements.achievements.sort_by_key(|a| a.id);
    Some(out)
}

/// A game in the dashboard GPD's played list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayedTitle {
    pub title_id: String,
    pub name: String,
    pub achievements: u32,
    pub unlocked: u32,
    pub gamerscore_total: u32,
    pub gamerscore_earned: u32,
    /// Unix seconds; None when the profile has no date.
    pub last_played: Option<i64>,
}

pub fn parse_played(bytes: &[u8]) -> Option<Vec<PlayedTitle>> {
    let mut out = Vec::new();
    for entry in entries(bytes)? {
        if entry.section != SECTION_TITLE || is_sync(entry.id) || entry.data.len() < TITLE_LEN {
            continue;
        }
        let d = entry.data;
        out.push(PlayedTitle {
            title_id: format!("{:08X}", be32(d, 0)?),
            achievements: be32(d, 0x4)?,
            unlocked: be32(d, 0x8)?,
            gamerscore_total: be32(d, 0xC)?,
            gamerscore_earned: be32(d, 0x10)?,
            last_played: unix_time(be64(d, 0x20)?),
            name: strings(&d[TITLE_LEN..], 1).pop().unwrap_or_default(),
        });
    }
    Some(out)
}

fn read_small(path: &Path) -> Option<Vec<u8>> {
    let size = fs::metadata(path).ok()?.len();
    (size <= MAX_GPD).then(|| fs::read(path).ok()).flatten()
}

/// `<content_root>/<XUID>/FFFE07D1/00010000/<XUID>`.
pub fn profile_dir(content_root: &Path, xuid: &str) -> PathBuf {
    content_root.join(xuid).join(DASHBOARD_ID).join(PROFILE_TYPE).join(xuid)
}

/// The profile whose achievements to show: `preferred` (the dashboard's
/// offline profile) when it exists here, else the profile played most
/// recently (newest dashboard GPD). Returns its folder.
pub fn find_profile(content_root: &Path, preferred: Option<&str>) -> Option<PathBuf> {
    if let Some(xuid) = preferred {
        let dir = profile_dir(content_root, xuid);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    fs::read_dir(content_root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let xuid = entry.file_name().to_string_lossy().into_owned();
            let valid = xuid.len() == 16 && xuid.bytes().all(|b| b.is_ascii_hexdigit()) && xuid != "0000000000000000";
            if !valid {
                return None;
            }
            let dir = profile_dir(content_root, &xuid);
            let modified = fs::metadata(dir.join(format!("{DASHBOARD_ID}.gpd"))).ok()?.modified().ok()?;
            Some((modified, dir))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, dir)| dir)
}

/// One game's achievements in a profile folder. Blocking.
pub fn read_title(profile: &Path, title_id: &str) -> Option<TitleAchievements> {
    parse_title(&read_small(&profile.join(format!("{}.gpd", title_id.to_uppercase())))?)
}

/// Every game the profile has played. Blocking.
pub fn read_played(profile: &Path) -> Option<Vec<PlayedTitle>> {
    parse_played(&read_small(&profile.join(format!("{DASHBOARD_ID}.gpd")))?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().chain([0]).flat_map(|u| u.to_be_bytes()).collect()
    }

    /// An XDBF file with the given (section, id, data) entries, a spare entry
    /// slot and a free slot, as Xenia writes them.
    pub(crate) fn xdbf(items: &[(u16, u64, Vec<u8>)]) -> Vec<u8> {
        let entry_count = items.len() + 1;
        let mut out = Vec::new();
        for value in [entry_count as u32, items.len() as u32, 1, 1] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out.splice(0..0, *b"XDBF\x00\x01\x00\x00");
        let mut data = Vec::new();
        for (section, id, bytes) in items {
            out.extend_from_slice(&section.to_be_bytes());
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            data.extend_from_slice(bytes);
        }
        out.extend_from_slice(&[0; 18]);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&data);
        out
    }

    /// A game SPA: English strings, two achievements (one secret), the
    /// title icon and one achievement icon.
    pub(crate) fn spa() -> Vec<u8> {
        let mut strings = b"XSTR".to_vec();
        strings.extend_from_slice(&1u32.to_be_bytes());
        strings.extend_from_slice(&0u32.to_be_bytes());
        let texts: [(u16, &str); 6] =
            [(0x8000, "Test Game"), (1, "First Blood"), (2, "Win a match"), (3, "Play a match"), (4, "Hidden"), (5, "Shh")];
        strings.extend_from_slice(&(texts.len() as u16).to_be_bytes());
        for (id, text) in texts {
            strings.extend_from_slice(&id.to_be_bytes());
            strings.extend_from_slice(&(text.len() as u16).to_be_bytes());
            strings.extend_from_slice(text.as_bytes());
        }
        let mut xach = b"XACH".to_vec();
        xach.extend_from_slice(&1u32.to_be_bytes());
        xach.extend_from_slice(&0u32.to_be_bytes());
        xach.extend_from_slice(&2u16.to_be_bytes());
        // (id, label, description, unachieved, image, gamerscore, flags)
        for (id, label, desc, locked, image, score, flags) in [(2u16, 4u16, 5u16, 5u16, 9u32, 50u16, 0u32), (1, 1, 2, 3, 7, 10, 0x8)] {
            for v in [id, label, desc, locked] {
                xach.extend_from_slice(&v.to_be_bytes());
            }
            xach.extend_from_slice(&image.to_be_bytes());
            xach.extend_from_slice(&score.to_be_bytes());
            xach.extend_from_slice(&0u16.to_be_bytes());
            xach.extend_from_slice(&flags.to_be_bytes());
            xach.extend_from_slice(&[0u8; 16]);
        }
        let png = |n: u8| [b"\x89PNG".as_slice(), &[n]].concat();
        xdbf(&[
            (SPA_METADATA, XACH, xach),
            (SPA_STRINGS, ENGLISH, strings),
            (SPA_IMAGE, SPA_TITLE, png(0)),
            (SPA_IMAGE, 7, png(7)),
        ])
    }

    #[test]
    fn parses_a_games_spa() {
        let game = parse_spa(&spa()).unwrap();
        assert_eq!(game.title.as_deref(), Some("Test Game"));
        assert_eq!(game.icon.as_deref(), Some(&b"\x89PNG\x00"[..]));
        let list = &game.achievements;
        assert_eq!(list.achievements.len(), 2);
        let first = &list.achievements[0];
        assert_eq!((first.id, first.name.as_str(), first.gamerscore), (1, "First Blood", 10));
        assert_eq!((first.description.as_str(), first.locked_description.as_str()), ("Win a match", "Play a match"));
        assert!(!first.unlocked && !first.secret);
        assert!(list.achievements[1].secret);
        assert_eq!(list.gamerscore(), (0, 60));
        assert!(list.image(7).is_some());
        assert!(parse_spa(b"nope").is_none());
    }

    pub(crate) fn achievement(id: u32, score: u32, flags: u32, time: u64, name: &str) -> Vec<u8> {
        let mut d = Vec::new();
        for value in [ACHIEVEMENT_LEN as u32, id, id + 2, score, flags] {
            d.extend_from_slice(&value.to_be_bytes());
        }
        d.extend_from_slice(&time.to_be_bytes());
        d.extend(utf16(name));
        d.extend(utf16(&format!("{name} done")));
        d.extend(utf16(&format!("Do {name}")));
        d
    }

    #[test]
    fn reads_achievements_icons_and_secrets() {
        // 2026-12-11 17:06:11 UTC as FILETIME.
        let time = (1_797_008_771 + FILETIME_UNIX_DIFF as u64) * 10_000_000;
        let gpd = xdbf(&[
            (SECTION_ACHIEVEMENT, 2, achievement(2, 10, 0x20009, time, "It's a Trap!")),
            (SECTION_ACHIEVEMENT, 1, achievement(1, 10, 0x9, 0, "Green as Grass")),
            (SECTION_ACHIEVEMENT, 3, achievement(3, 50, 0x1, 0, "Hidden")),
            (SECTION_ACHIEVEMENT, 0x1_0000_0000, vec![0; 16]),
            (SECTION_IMAGE, 4, b"\x89PNG rest".to_vec()),
            (SECTION_IMAGE, 9, b"not a png".to_vec()),
        ]);
        let title = parse_title(&gpd).unwrap();
        let names: Vec<&str> = title.achievements.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Green as Grass", "It's a Trap!", "Hidden"]);
        let trap = &title.achievements[1];
        assert!(trap.unlocked && !trap.secret);
        assert_eq!(trap.unlocked_at, Some(1_797_008_771));
        assert_eq!(trap.description, "It's a Trap! done");
        assert_eq!(trap.locked_description, "Do It's a Trap!");
        assert_eq!(trap.image_id, 4);
        assert!(title.image(4).is_some() && title.image(9).is_none());
        assert!(!title.achievements[0].secret && title.achievements[2].secret);
        assert_eq!((title.unlocked(), title.gamerscore()), (1, (10, 70)));
        assert!(parse_title(b"XDBF").is_none());
        assert!(parse_title(&gpd[..40]).is_none(), "a cut-off file");
    }

    #[test]
    fn reads_played_titles() {
        let mut d = Vec::new();
        for value in [0x4D53_082Du32, 79, 4, 1750, 40] {
            d.extend_from_slice(&value.to_be_bytes());
        }
        d.resize(0x20, 0);
        // 11 Dec 2026 00:00 UTC as a FILETIME.
        d.extend_from_slice(&((1_796_947_200 + FILETIME_UNIX_DIFF) as u64 * 10_000_000).to_be_bytes());
        d.extend(utf16("Gears of War 2"));
        let played = parse_played(&xdbf(&[(SECTION_TITLE, 0x4D53_082D, d), (3, 7, vec![1, 2])])).unwrap();
        assert_eq!(played, [PlayedTitle {
            title_id: "4D53082D".into(),
            name: "Gears of War 2".into(),
            achievements: 79,
            unlocked: 4,
            gamerscore_total: 1750,
            gamerscore_earned: 40,
            last_played: Some(1_796_947_200),
        }]);
    }

    /// Reads the profile folder in `XENIA360_GPD_PROBE` (read-only).
    #[test]
    #[ignore]
    fn probe_real_profile() {
        let dir = PathBuf::from(std::env::var("XENIA360_GPD_PROBE").unwrap());
        for title in read_played(&dir).unwrap() {
            let game = read_title(&dir, &title.title_id).unwrap();
            println!(
                "{} {}: {}/{} G {:?}, icons {}",
                title.title_id, title.name, game.unlocked(), game.achievements.len(), game.gamerscore(), game.images.len()
            );
            assert_eq!(game.unlocked() as u32, title.unlocked);
        }
    }
}
