//! A Steam library shortcut for Xenia360 itself, so it starts from Steam
//! (and Gaming Mode on SteamOS-like systems such as Bazzite).
//!
//! Steam keeps non-Steam shortcuts in `<Steam>/userdata/<account>/config/
//! shortcuts.vdf`, a binary KeyValues file. The format and fields follow the
//! readers and writers used by Steam ROM Manager (`steam-shortcut-editor`
//! `lib/parser.js`, `lib/writer.js`, `lib/constants.js`; SRM
//! `src/lib/helpers/steam/generate-app-id.ts`, `src/lib/vdf-shortcuts-file.ts`):
//!
//! - Each field is a type byte (`0x00` object, `0x01` string, `0x02` little-
//!   endian i32), a NUL-terminated name, then the value; strings end in NUL
//!   and every object (the file included) ends with `0x08`.
//! - The root holds `shortcuts`, an object whose entries are keyed "0",
//!   "1", ... Steam's own entries spell names `AppName`/`Exe`; others use
//!   `appname`/`exe`, so names are matched without regard to case.
//! - `appid` is `crc32(exe + appname) | 0x80000000` as a signed 32-bit value,
//!   with `exe` exactly as stored (quoted).
//! - Steam rewrites the file when it exits and doesn't reload it while
//!   running, so changes are only made while Steam is closed. Anything the
//!   parser doesn't understand stops the change, so the file is never
//!   rewritten with data lost.

use std::fs;
use std::path::{Path, PathBuf};

const TYPE_OBJECT: u8 = 0x00;
const TYPE_STRING: u8 = 0x01;
const TYPE_INT: u8 = 0x02;
const OBJECT_END: u8 = 0x08;

/// The name shown in Steam.
pub const APP_NAME: &str = "Xenia360";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kv {
    Str(String),
    Int(i32),
    Obj(Vec<(String, Kv)>),
}

impl Kv {
    fn get(&self, name: &str) -> Option<&Kv> {
        match self {
            Kv::Obj(fields) => fields.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v),
            _ => None,
        }
    }

    fn str_field(&self, name: &str) -> Option<&str> {
        match self.get(name)? {
            Kv::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// Parse a whole shortcuts file (the root object, without a leading type).
pub fn parse(bytes: &[u8]) -> Result<Kv, String> {
    let mut i = 0;
    let root = parse_object(bytes, &mut i)?;
    if i != bytes.len() {
        return Err(format!("unexpected data after byte {i}"));
    }
    Ok(root)
}

fn parse_cstr(bytes: &[u8], i: &mut usize) -> Result<String, String> {
    let start = *i;
    let len = bytes[start..].iter().position(|&b| b == 0).ok_or("unterminated string")?;
    *i = start + len + 1;
    String::from_utf8(bytes[start..start + len].to_vec()).map_err(|_| "a name or value isn't UTF-8".to_string())
}

fn parse_object(bytes: &[u8], i: &mut usize) -> Result<Kv, String> {
    let mut fields = Vec::new();
    loop {
        let ty = *bytes.get(*i).ok_or("the file ends inside an object")?;
        *i += 1;
        if ty == OBJECT_END {
            return Ok(Kv::Obj(fields));
        }
        let name = parse_cstr(bytes, i)?;
        let value = match ty {
            TYPE_OBJECT => parse_object(bytes, i)?,
            TYPE_STRING => Kv::Str(parse_cstr(bytes, i)?),
            TYPE_INT => {
                let raw = bytes.get(*i..*i + 4).ok_or("the file ends inside a number")?;
                *i += 4;
                Kv::Int(i32::from_le_bytes(raw.try_into().expect("4 bytes")))
            }
            other => return Err(format!("unknown field type 0x{other:02x} for \"{name}\"")),
        };
        fields.push((name, value));
    }
}

/// Serialize a root object (inverse of [`parse`]).
pub fn write(root: &Kv) -> Vec<u8> {
    let mut out = Vec::new();
    if let Kv::Obj(fields) = root {
        write_fields(fields, &mut out);
    }
    out
}

fn write_fields(fields: &[(String, Kv)], out: &mut Vec<u8>) {
    for (name, value) in fields {
        let ty = match value {
            Kv::Obj(_) => TYPE_OBJECT,
            Kv::Str(_) => TYPE_STRING,
            Kv::Int(_) => TYPE_INT,
        };
        out.push(ty);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        match value {
            Kv::Obj(inner) => write_fields(inner, out),
            Kv::Str(s) => {
                out.extend_from_slice(s.as_bytes());
                out.push(0);
            }
            Kv::Int(n) => out.extend_from_slice(&n.to_le_bytes()),
        }
    }
    out.push(OBJECT_END);
}

/// CRC-32 (IEEE 802.3, reflected, as zlib's `crc32`).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// The `appid` Steam stores for a shortcut.
pub fn shortcut_appid(exe: &str, app_name: &str) -> i32 {
    (crc32(format!("{exe}{app_name}").as_bytes()) | 0x8000_0000) as i32
}

fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

/// The entry for `exe` (fields as Steam ROM Manager writes them, with the
/// name casing Steam itself uses).
pub fn shortcut_entry(exe: &Path, icon: Option<&Path>) -> Kv {
    let exe_q = quoted(exe);
    let start = exe.parent().map(quoted).unwrap_or_default();
    Kv::Obj(vec![
        ("appid".into(), Kv::Int(shortcut_appid(&exe_q, APP_NAME))),
        ("AppName".into(), Kv::Str(APP_NAME.into())),
        ("Exe".into(), Kv::Str(exe_q)),
        ("StartDir".into(), Kv::Str(start)),
        ("icon".into(), Kv::Str(icon.map(|p| p.display().to_string()).unwrap_or_default())),
        ("LaunchOptions".into(), Kv::Str(String::new())),
        ("IsHidden".into(), Kv::Int(0)),
        ("AllowDesktopConfig".into(), Kv::Int(1)),
        ("AllowOverlay".into(), Kv::Int(1)),
        ("tags".into(), Kv::Obj(Vec::new())),
    ])
}

fn is_ours(entry: &Kv) -> bool {
    entry.str_field("appname").is_some_and(|n| n == APP_NAME)
}

fn shortcut_list(root: &mut Kv) -> Result<&mut Vec<(String, Kv)>, String> {
    let Kv::Obj(fields) = root else { return Err("the file isn't an object".into()) };
    if !fields.iter().any(|(k, _)| k.eq_ignore_ascii_case("shortcuts")) {
        fields.push(("shortcuts".into(), Kv::Obj(Vec::new())));
    }
    match fields.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("shortcuts")) {
        Some((_, Kv::Obj(list))) => Ok(list),
        _ => Err("\"shortcuts\" isn't an object".into()),
    }
}

/// Steam keys list entries "0", "1", ...: renumber after a removal.
fn renumber(list: &mut [(String, Kv)]) {
    for (i, (key, _)) in list.iter_mut().enumerate() {
        *key = i.to_string();
    }
}

/// Add Xenia360's entry, or replace an earlier one (a moved executable
/// included). Returns true when an entry was replaced.
pub fn upsert(root: &mut Kv, entry: Kv) -> Result<bool, String> {
    let list = shortcut_list(root)?;
    let replaced = match list.iter_mut().find(|(_, e)| is_ours(e)) {
        Some((_, existing)) => {
            *existing = entry;
            true
        }
        None => {
            list.push((list.len().to_string(), entry));
            false
        }
    };
    renumber(list);
    Ok(replaced)
}

/// Remove Xenia360's entry. Returns true when one was there.
pub fn remove(root: &mut Kv) -> Result<bool, String> {
    let list = shortcut_list(root)?;
    let before = list.len();
    list.retain(|(_, e)| !is_ours(e));
    renumber(list);
    Ok(list.len() != before)
}


/// Where Steam is installed for this user.
pub fn steam_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // `reg query HKCU\Software\Valve\Steam /v SteamPath` prints
        // "SteamPath    REG_SZ    c:/program files (x86)/steam".
        let out = hidden_command("reg")
            .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let path = text.lines().find_map(|l| l.split_once("REG_SZ").map(|(_, v)| v.trim().to_string()))?;
        Some(PathBuf::from(path)).filter(|p| p.join("userdata").is_dir())
    }
    #[cfg(not(windows))]
    {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        [
            data.join("Steam"),
            home.join(".steam/steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ]
        .into_iter()
        .find(|p| p.join("userdata").is_dir())
    }
}

/// The account folder: the most recent login in `config/loginusers.vdf`
/// (SteamID64 minus 76561197960265728 is the folder name), else the only
/// account folder there is.
pub fn account_dir(steam: &Path) -> Result<PathBuf, String> {
    let userdata = steam.join("userdata");
    let accounts: Vec<PathBuf> = fs::read_dir(&userdata)
        .map_err(|e| format!("Could not read Steam's userdata folder: {e}"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.parse::<u64>().is_ok_and(|v| v > 0)))
        .collect();
    if let Some(id) = fs::read_to_string(steam.join("config/loginusers.vdf")).ok().and_then(|t| most_recent_account(&t)) {
        let dir = userdata.join(id.to_string());
        if dir.is_dir() {
            return Ok(dir);
        }
    }
    match accounts.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err("Sign in to Steam once first".into()),
        _ => Err("Steam has several accounts and none is marked as the most recent".into()),
    }
}

/// Account ID of the `"MostRecent" "1"` login in a text `loginusers.vdf`.
pub fn most_recent_account(text: &str) -> Option<u64> {
    const BASE: u64 = 76_561_197_960_265_728;
    let mut current: Option<u64> = None;
    for line in text.lines() {
        let tokens: Vec<&str> = line.split('"').map(str::trim).filter(|t| !t.is_empty()).collect();
        match tokens.as_slice() {
            [id] if id.len() == 17 && id.chars().all(|c| c.is_ascii_digit()) => current = id.parse().ok(),
            [key, value] if key.eq_ignore_ascii_case("MostRecent") && *value == "1" => {
                return current.and_then(|id| id.checked_sub(BASE));
            }
            _ => {}
        }
    }
    None
}

pub fn shortcuts_file(account: &Path) -> PathBuf {
    account.join("config").join("shortcuts.vdf")
}

/// A console tool without its console window, which would flash over the
/// dashboard and take the keyboard focus.
#[cfg(windows)]
fn hidden_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// Is Steam running? (Changes must wait until it is closed.)
pub fn steam_running() -> bool {
    #[cfg(windows)]
    {
        hidden_command("tasklist")
            .args(["/FI", "IMAGENAME eq steam.exe", "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("steam.exe"))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let Ok(dir) = fs::read_dir("/proc") else { return false };
        dir.filter_map(Result::ok).any(|e| {
            e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                && fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == "steam")
        })
    }
}

/// Read `file` (missing = empty), apply `change`, and write it back through
/// a temporary file, keeping the previous version as `shortcuts.vdf.xenia360-backup`.
pub fn edit_file(file: &Path, change: impl FnOnce(&mut Kv) -> Result<bool, String>) -> Result<bool, String> {
    let mut root = match fs::read(file) {
        Ok(bytes) => parse(&bytes).map_err(|e| format!("Steam's shortcuts file couldn't be read ({e}), so it was left alone"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kv::Obj(vec![("shortcuts".into(), Kv::Obj(Vec::new()))]),
        Err(e) => return Err(format!("Could not open Steam's shortcuts file: {e}")),
    };
    let changed = change(&mut root)?;
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    }
    if file.exists() {
        fs::copy(file, file.with_extension("vdf.xenia360-backup")).map_err(|e| format!("Could not back up Steam's shortcuts file: {e}"))?;
    }
    let tmp = file.with_extension("vdf.xenia360-tmp");
    fs::write(&tmp, write(&root)).map_err(|e| format!("Could not write Steam's shortcuts file: {e}"))?;
    fs::rename(&tmp, file).map_err(|e| format!("Could not replace Steam's shortcuts file: {e}"))?;
    Ok(changed)
}

/// Whether Xenia360 is in Steam, and with its library artwork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotAdded,
    Added { appid: u32, artwork: bool },
}

/// Is Xenia360 in Steam? None when Steam or its account isn't found.
pub fn status() -> Option<Result<Status, String>> {
    let steam = steam_root()?;
    let account = match account_dir(&steam) {
        Ok(a) => a,
        Err(e) => return Some(Err(e)),
    };
    Some(match fs::read(shortcuts_file(&account)) {
        Ok(bytes) => parse(&bytes).map(|root| match our_appid(&root) {
            Some(appid) => Status::Added { appid, artwork: has_artwork(&account, appid) },
            None => Status::NotAdded,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Status::NotAdded),
        Err(e) => Err(e.to_string()),
    })
}

/// The `appid` Steam stored for Xenia360's entry, as the unsigned number
/// grid files are named with (SRM `shortenAppId`).
pub fn our_appid(root: &Kv) -> Option<u32> {
    let Some(Kv::Obj(list)) = root.get("shortcuts") else { return None };
    list.iter().find(|(_, e)| is_ours(e)).and_then(|(_, e)| match e.get("appid")? {
        Kv::Int(id) => Some(*id as u32),
        _ => None,
    })
}

// --- Library artwork -----------------------------------------------------------
//
// Steam looks for a shortcut's artwork in `userdata/<account>/config/grid/`
// as `<appid>` + a suffix per kind (SRM `artworkIdDict`: "p" portrait 600x900,
// "" banner 920x430, "_hero" 1920x620, "_logo"), with any image extension
// (SRM `image-extensions.ts`). `<appid>.json` places the logo; current Steam
// clients leave a shortcut's logo blank without it (SRM writes this default).
// The images are Xenia360's own, made by tools/steam-art.py from logo.svg.

const ARTWORK: [(&str, &str, &[u8]); 4] = [
    ("p", "jpg", include_bytes!("../ui/assets/steam/portrait.jpg")),
    ("", "jpg", include_bytes!("../ui/assets/steam/banner.jpg")),
    ("_hero", "jpg", include_bytes!("../ui/assets/steam/hero.jpg")),
    ("_logo", "png", include_bytes!("../ui/assets/steam/logo.png")),
];
const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "tga"];
/// SRM `defaultLogoPosition`, written the way `fs.outputJson(…, {spaces: "\t"})` does.
const LOGO_POSITION: &str = "{\n\t\"nVersion\": 1,\n\t\"logoPosition\": {\n\t\t\"pinnedPosition\": \"BottomLeft\",\n\t\t\"nWidthPct\": 50,\n\t\t\"nHeightPct\": 50,\n\t\t\"nVersion\": 1\n\t}\n}\n";

pub fn grid_dir(account: &Path) -> PathBuf {
    account.join("config").join("grid")
}

/// An existing image for `<appid><suffix>`, whatever its extension.
fn existing_image(grid: &Path, appid: u32, suffix: &str) -> Option<PathBuf> {
    IMAGE_EXTENSIONS.iter().map(|ext| grid.join(format!("{appid}{suffix}.{ext}"))).find(|p| p.is_file())
}

/// Steam has a portrait for the shortcut (ours or the user's own).
pub fn has_artwork(account: &Path, appid: u32) -> bool {
    existing_image(&grid_dir(account), appid, "p").is_some()
}

fn write_new(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("xenia360-tmp");
    fs::write(&tmp, data).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

/// Give the shortcut Xenia360's artwork. Kinds the user already has art for
/// (any extension) are left alone. Returns how many files were written.
pub fn write_artwork(account: &Path, appid: u32) -> Result<usize, String> {
    let grid = grid_dir(account);
    fs::create_dir_all(&grid).map_err(|e| format!("Could not create {}: {e}", grid.display()))?;
    let mut written = 0;
    for (suffix, ext, data) in ARTWORK {
        if existing_image(&grid, appid, suffix).is_none() {
            write_new(&grid.join(format!("{appid}{suffix}.{ext}")), data)?;
            written += 1;
        }
    }
    let position = grid.join(format!("{appid}.json"));
    if !position.exists() {
        write_new(&position, LOGO_POSITION.as_bytes())?;
        written += 1;
    }
    Ok(written)
}

/// Remove the artwork `write_artwork` wrote: only files whose bytes are
/// still Xenia360's own, so artwork the user chose stays.
pub fn remove_artwork(account: &Path, appid: u32) {
    let grid = grid_dir(account);
    let ours = ARTWORK
        .iter()
        .map(|(suffix, ext, data)| (grid.join(format!("{appid}{suffix}.{ext}")), *data))
        .chain([(grid.join(format!("{appid}.json")), LOGO_POSITION.as_bytes())]);
    for (path, data) in ours {
        if fs::read(&path).is_ok_and(|bytes| bytes == data) {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artwork_is_named_by_appid_and_keeps_the_users_own() {
        let account = tempfile::tempdir().unwrap();
        let grid = grid_dir(account.path());
        let exe = Path::new("/home/me/.local/bin/xenia360");
        let mut root = Kv::Obj(vec![("shortcuts".into(), Kv::Obj(Vec::new()))]);
        upsert(&mut root, shortcut_entry(exe, None)).unwrap();
        let appid = our_appid(&root).unwrap();
        assert_eq!(appid, shortcut_appid("\"/home/me/.local/bin/xenia360\"", APP_NAME) as u32);
        assert!(appid >= 0x8000_0000);

        // The user already chose a hero image.
        fs::create_dir_all(&grid).unwrap();
        fs::write(grid.join(format!("{appid}_hero.png")), b"mine").unwrap();
        assert!(!has_artwork(account.path(), appid));
        assert_eq!(write_artwork(account.path(), appid).unwrap(), 4, "portrait, banner, logo, logo position");
        assert!(has_artwork(account.path(), appid));
        for name in [format!("{appid}p.jpg"), format!("{appid}.jpg"), format!("{appid}_logo.png"), format!("{appid}.json")] {
            assert!(grid.join(&name).is_file(), "{name}");
        }
        assert!(!grid.join(format!("{appid}_hero.jpg")).exists());
        assert_eq!(write_artwork(account.path(), appid).unwrap(), 0, "nothing twice");
        let position: serde_json::Value = serde_json::from_str(LOGO_POSITION).unwrap();
        assert_eq!(position["logoPosition"]["pinnedPosition"], "BottomLeft");
        // The portrait the user swapped in survives removal; ours don't.
        fs::write(grid.join(format!("{appid}p.jpg")), b"also mine").unwrap();
        remove_artwork(account.path(), appid);
        let left: Vec<String> = fs::read_dir(&grid).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        let mut left = left;
        left.sort();
        assert_eq!(left, [format!("{appid}_hero.png"), format!("{appid}p.jpg")]);
    }

    #[test]
    fn crc_and_appid_match_steam_rom_manager() {
        // SRM test: crc32("123456789") = 0xCBF43926 → shortcut id -873187034.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(shortcut_appid("", "123456789"), -873_187_034);
        assert_eq!(shortcut_appid("1234", "56789"), -873_187_034);
        assert!(shortcut_appid("\"/usr/bin/x\"", "X") < 0, "high bit always set");
    }

    #[test]
    fn round_trips_and_edits_keep_other_shortcuts() {
        // A file as Steam writes it: one game with Steam's casing.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x00shortcuts\x00\x000\x00");
        bytes.extend_from_slice(b"\x02appid\x00\x01\x02\x03\x84");
        bytes.extend_from_slice(b"\x01AppName\x00Other\x00\x01Exe\x00\"/opt/other\"\x00");
        bytes.extend_from_slice(b"\x00tags\x00\x010\x00fav\x00\x08");
        bytes.extend_from_slice(b"\x08\x08\x08");
        let mut root = parse(&bytes).unwrap();
        assert_eq!(write(&root), bytes, "lossless");
        assert!(our_appid(&root).is_none());

        let exe = Path::new("/home/u/.local/bin/xenia360");
        assert!(!upsert(&mut root, shortcut_entry(exe, None)).unwrap());
        assert!(our_appid(&root).is_some());
        assert!(upsert(&mut root, shortcut_entry(Path::new("/new/xenia360"), None)).unwrap(), "replaced, not duplicated");
        let reparsed = parse(&write(&root)).unwrap();
        let Some(Kv::Obj(list)) = reparsed.get("shortcuts") else { panic!() };
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].0, "1");
        assert_eq!(list[1].1.str_field("exe"), Some("\"/new/xenia360\""));
        assert_eq!(list[1].1.str_field("StartDir"), Some("\"/new\""));
        assert_eq!(
            list[1].1.get("appid"),
            Some(&Kv::Int(shortcut_appid("\"/new/xenia360\"", APP_NAME)))
        );

        assert!(remove(&mut root).unwrap());
        assert_eq!(write(&root), bytes, "back to the original");
        // Unknown field types are refused rather than rewritten.
        assert!(parse(b"\x00shortcuts\x00\x07x\x00\x08\x08").is_err());
        assert!(parse(b"\x00shortcuts\x00").is_err());
    }

    #[test]
    fn picks_the_most_recent_login() {
        let text = r#""users"
{
	"76561197960265729"
	{
		"AccountName"		"a"
		"MostRecent"		"0"
	}
	"76561197960278073"
	{
		"AccountName"		"b"
		"MostRecent"		"1"
	}
}"#;
        assert_eq!(most_recent_account(text), Some(12_345));
        assert_eq!(most_recent_account("\"users\"\n{\n}\n"), None);
    }

    #[test]
    fn edit_file_creates_backs_up_and_refuses_bad_files() {
        let dir = std::env::temp_dir().join(format!("xenia360-steam-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("config/shortcuts.vdf");
        let entry = || shortcut_entry(Path::new("/x/xenia360"), None);
        assert!(!edit_file(&file, |r| upsert(r, entry())).unwrap());
        assert!(our_appid(&parse(&fs::read(&file).unwrap()).unwrap()).is_some());
        assert!(!file.with_extension("vdf.xenia360-backup").exists(), "nothing to back up yet");
        assert!(edit_file(&file, remove).unwrap());
        assert!(file.with_extension("vdf.xenia360-backup").exists());
        fs::write(&file, b"garbage").unwrap();
        assert!(edit_file(&file, |r| upsert(r, entry())).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"garbage", "left alone");
        let _ = fs::remove_dir_all(&dir);
    }
}
