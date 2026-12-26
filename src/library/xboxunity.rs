//! Title update lookup and download from XboxUnity (xboxunity.net), the
//! community title update archive Aurora and FreeStyle Dash use.
//!
//! Both endpoints were checked against the live service and need no account:
//! - `TitleUpdateInfo.php?titleid=XXXXXXXX` answers `{"Type":1,"MediaIDS":
//!   [{"MediaID":…,"Updates":[{"TitleUpdateID","Version","hash","Size",
//!   "UploadDate","Name","BaseVersion"}]}]}`, or `{"Type":2,"Updates":[]}`
//!   when it has none. `Size` is in KiB; `hash` is the package's content ID
//!   (the SHA-1 at header offset 0x32C), not a hash of the whole file.
//! - `TitleUpdate.php?tuid=N` sends the package itself.
//!
//! Only title updates: DLC is paid content and is not offered here.

use crate::emulator::content;
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const INFO_URL: &str = "https://xboxunity.net/Resources/Lib/TitleUpdateInfo.php";
const DOWNLOAD_URL: &str = "https://xboxunity.net/Resources/Lib/TitleUpdate.php";
/// Larger than any Xbox 360 title update; guards against a runaway response.
const MAX_BYTES: u64 = 2 << 30;

/// One title update XboxUnity has for a game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleUpdate {
    /// XboxUnity's id, used to download it.
    pub tuid: String,
    /// The title update number (TU 6 → 6).
    pub version: u32,
    /// Lowercase content ID the downloaded package must carry.
    pub hash: String,
    /// Size in bytes.
    pub size: u64,
    /// Upload date, `YYYY-MM-DD`, or empty.
    pub uploaded: String,
    /// The media ID (disc release) it is for.
    pub media_id: String,
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Parse a `TitleUpdateInfo.php` answer, newest first, one entry per package.
/// With `media_id`, only updates for that release are kept; a game whose
/// release is not listed gets none, since another release's update does not
/// fit it.
pub fn parse_info(json: &str, media_id: Option<&str>) -> Result<Vec<TitleUpdate>, String> {
    let root: Value = serde_json::from_str(json).map_err(|_| "XboxUnity sent an unexpected answer".to_string())?;
    let mut updates: Vec<TitleUpdate> = Vec::new();
    let medias = root.get("MediaIDS").and_then(Value::as_array).cloned().unwrap_or_default();
    for media in &medias {
        let id = text(media.get("MediaID").unwrap_or(&Value::Null)).to_uppercase();
        if media_id.is_some_and(|want| !want.eq_ignore_ascii_case(&id)) {
            continue;
        }
        for update in media.get("Updates").and_then(Value::as_array).into_iter().flatten() {
            let field = |key: &str| text(update.get(key).unwrap_or(&Value::Null));
            let hash = field("hash").to_lowercase();
            let tuid = field("TitleUpdateID");
            let valid = hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit());
            if !valid || tuid.is_empty() || !tuid.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if updates.iter().any(|known| known.hash == hash) {
                continue;
            }
            let uploaded = field("UploadDate");
            updates.push(TitleUpdate {
                tuid,
                version: field("Version").parse().unwrap_or(0),
                hash,
                size: field("Size").parse::<u64>().unwrap_or(0).saturating_mul(1024),
                uploaded: uploaded.split_whitespace().next().unwrap_or("").to_string(),
                media_id: id.clone(),
            });
        }
    }
    updates.sort_by(|a, b| b.version.cmp(&a.version).then_with(|| b.uploaded.cmp(&a.uploaded)));
    Ok(updates)
}

/// Look up a game's title updates. Blocking: call on a worker thread.
pub fn fetch(title_id: &str, media_id: Option<&str>) -> Result<Vec<TitleUpdate>, String> {
    if title_id.len() != 8 || !title_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("This game has no Title ID to look up".into());
    }
    let client = super::metadata::http_client().ok_or("Could not start a network client")?;
    let response = client
        .get(format!("{INFO_URL}?titleid={}", title_id.to_uppercase()))
        .send()
        .map_err(|_| "Could not reach XboxUnity".to_string())?;
    if !response.status().is_success() {
        return Err(format!("XboxUnity answered {}", response.status().as_u16()));
    }
    let body = response.text().map_err(|_| "XboxUnity's answer was cut off".to_string())?;
    parse_info(&body, media_id)
}

/// A safe file name from `Content-Disposition`, else one built from the update.
fn file_name(disposition: Option<&str>, title_id: &str, update: &TitleUpdate) -> String {
    let given = disposition
        .and_then(|value| value.split(';').find_map(|part| part.trim().strip_prefix("filename=")))
        .map(|name| name.trim_matches('"').to_string())
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 64
                && !name.starts_with('.')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        });
    given.unwrap_or_else(|| format!("TU{}_{}_{}", update.version, title_id.to_uppercase(), update.tuid))
}

/// Download a title update into `dir` and check it is the package XboxUnity
/// listed for this game: a title update, for this Title ID and release, whose
/// header hashes to the listed content ID. `progress` gets (bytes, total).
/// Blocking: call on a worker thread. Nothing is left behind on failure.
pub fn download(
    update: &TitleUpdate,
    title_id: &str,
    dir: &Path,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("Xenia360/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30 * 60))
        .build()
        .map_err(|_| "Could not start a network client".to_string())?;
    let mut response = client
        .get(format!("{DOWNLOAD_URL}?tuid={}", update.tuid))
        .send()
        .map_err(|_| "Could not reach XboxUnity".to_string())?;
    if !response.status().is_success() {
        return Err(format!("XboxUnity answered {}", response.status().as_u16()));
    }
    let limit = if update.size > 0 { update.size + (1 << 20) } else { MAX_BYTES }.min(MAX_BYTES);
    let announced = response.content_length();
    let total = announced.unwrap_or(update.size);
    if total > limit {
        return Err("The download is larger than the listed update".into());
    }
    let disposition = response
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let name = file_name(disposition.as_deref(), title_id, update);

    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let mut pending = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    let mut buffer = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let read = response.read(&mut buffer).map_err(|_| "The download was interrupted".to_string())?;
        if read == 0 {
            break;
        }
        done += read as u64;
        if done > limit {
            return Err("The download is larger than the listed update".into());
        }
        pending.write_all(&buffer[..read]).map_err(|e| format!("Could not save the update: {e}"))?;
        progress(done, total.max(done));
    }
    if announced.is_some_and(|expected| expected != done) {
        return Err("The download was interrupted".into());
    }
    pending.flush().map_err(|e| e.to_string())?;

    let info = content::read_package(pending.path()).ok_or("XboxUnity did not send a content package")?;
    let wanted_media = update.media_id.to_uppercase();
    if !info.is_title_update() || !info.title_id.eq_ignore_ascii_case(title_id) {
        return Err("XboxUnity sent a package for another game".into());
    }
    // An update for something that never came on a disc (the XNA launcher)
    // leaves its media ID empty, whatever XboxUnity lists; the content ID
    // still says it is the listed package.
    let other_media = !wanted_media.is_empty() && info.media_id != wanted_media && info.media_id != "00000000";
    if other_media || info.content_id != update.hash {
        return Err("XboxUnity sent a different update than it listed".into());
    }
    if !content::header_intact(pending.path()) {
        return Err("The downloaded update is damaged".into());
    }
    let dest = dir.join(&name);
    pending.persist(&dest).map_err(|e| format!("Could not save the update: {}", e.error))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed from a real answer for Gears of War 2 (4D53082D).
    const SAMPLE: &str = r#"{"Type":1,"MediaIDS":[
        {"MediaID":"33FCE762","Updates":[
          {"TitleUpdateID":"21369","Version":"5","hash":"0B8CB4C8FA4FC2E0F3DD1B3E2B1E05C1A5C7D5E2","Size":"2300","UploadDate":"2010-03-01 00:00:00","Name":"Gears of War 2","BaseVersion":"00000006"},
          {"TitleUpdateID":"21370","Version":"6","hash":"10A0511E5D6A2E6CBDD2F6E6A0E54D8E0C2F2B3A","Size":"2780","UploadDate":"2011-06-08 00:00:00","Name":"Gears of War 2","BaseVersion":"00000006"},
          {"TitleUpdateID":"30001","Version":"6","hash":"10a0511e5d6a2e6cbdd2f6e6a0e54d8e0c2f2b3a","Size":"2780","UploadDate":"2012-01-01 00:00:00","Name":"Gears of War 2","BaseVersion":"00000006"}
        ],"Count":3},
        {"MediaID":"1F4C7D2B","Updates":[
          {"TitleUpdateID":"40000","Version":"1","hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","Size":"100","UploadDate":"2009-01-01 00:00:00","Name":"Other release","BaseVersion":"00000001"}
        ],"Count":1}]}"#;

    #[test]
    fn keeps_this_release_newest_first_without_duplicates() {
        let updates = parse_info(SAMPLE, Some("33fce762")).unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].tuid, "21370");
        assert_eq!(updates[0].version, 6);
        assert_eq!(updates[0].size, 2780 * 1024);
        assert_eq!(updates[0].uploaded, "2011-06-08");
        assert_eq!(updates[0].hash, "10a0511e5d6a2e6cbdd2f6e6a0e54d8e0c2f2b3a");
        assert_eq!(updates[1].version, 5);
        // Without a known release every listed update is offered.
        assert_eq!(parse_info(SAMPLE, None).unwrap().len(), 3);
        // A release XboxUnity does not list gets nothing.
        assert!(parse_info(SAMPLE, Some("DEADBEEF")).unwrap().is_empty());
        assert!(parse_info(r#"{"Type":2,"Updates":[]}"#, None).unwrap().is_empty());
        assert!(parse_info("<html>", None).is_err());
    }

    #[test]
    fn file_names_are_sanitized() {
        let update = parse_info(SAMPLE, None).unwrap().remove(0);
        let name = file_name(Some("attachment; filename=TU_16L621D_000000O000000.00000000001G6"), "4d53082d", &update);
        assert_eq!(name, "TU_16L621D_000000O000000.00000000001G6");
        assert_eq!(file_name(Some("attachment; filename=../../evil"), "4d53082d", &update), "TU6_4D53082D_21370");
        assert_eq!(file_name(None, "4D53082D", &update), "TU6_4D53082D_21370");
    }

    /// Live check against xboxunity.net (Gears of War 2, TU 6, 2.8 MB).
    #[test]
    #[ignore]
    fn live_lookup_and_download() {
        let updates = fetch("4D53082D", Some("33FCE762")).unwrap();
        let tu6 = updates.iter().find(|u| u.version == 6).expect("TU 6 listed");
        let dir = std::env::temp_dir().join(format!("xenia360-xboxunity-{}", std::process::id()));
        let path = download(tu6, "4D53082D", &dir, |_, _| {}).unwrap();
        assert!(content::header_intact(&path));
        let _ = fs::remove_dir_all(dir);
    }
}
