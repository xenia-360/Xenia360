//! What Xenia Edge needs to run indie games, set up without its own menus.
//!
//! Verified against the Xenia Edge source (commit df27fc2):
//! - `Emulator::LaunchIndieGame` runs the game's package through
//!   `xna_titlelauncher.xex`, found by `system.manifest` in
//!   `<storage_root>/system/sysext/<version>/`. A package file can be run
//!   from any folder.
//! - That file comes with the console's 17559 USB system update, which Edge
//!   downloads from Microsoft (`ui/system_files_installer_wx.cc`: same URL,
//!   size and SHA-256 as here) and unpacks into `<storage_root>/system/`
//!   `{flash,sysext,sysaux}`. [`install_system_files`] lays the files out
//!   the same way.
//! - The XNA runtime is the launcher's title update (584E07D2), installed
//!   like any title update. XboxUnity lists it.
//!
//! Xenia Canary has none of this, so indie games always run in Edge.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::library::indie::{self, LAUNCHER_TITLE};
use crate::library::{gamefile, xboxunity};

use super::content;

/// The oldest Edge build checked to run indie games. Older ones are offered
/// an update instead.
const FIRST_EDGE_BUILD: u32 = 20_261_126;

const LAUNCHER: &str = "xna_titlelauncher.xex";
const MANIFEST: &str = "system.manifest";
const SYSTEM_UPDATE_URL: &str = "https://download.microsoft.com/download/8/f/4/8f456817-e264-4207-9b95-6efc990fee98/SystemUpdate_17559_USB.zip";
const SYSTEM_UPDATE_SIZE: u64 = 115_992_188;
const SYSTEM_UPDATE_SHA256: &str = "38885a3ab6b9854fb4fa31d5ddf21a4fddfd4cfb25e219060cfb0c2fb31f208f";
const FOLDERS: [&str; 3] = ["flash", "sysext", "sysaux"];

/// Two fonts the update only patches; Edge ships openly licensed stand-ins
/// for them (assets/system_font, SIL OFL), fetched from its repository.
const FONTS_URL: &str =
    "https://raw.githubusercontent.com/has207/xenia-edge/df27fc2b1dc6e51a29943f4c6d959af571bb83ad/assets/system_font";
const FONTS: [(&str, &str, &str); 2] = [
    ("xenonjklatin.xtt", "XenonJKLatin.xtt", "6edf543550241255d530f046a11d674bf5becc2bcb95f60f3499735875c14f15"),
    ("xenonclatin.xtt", "XenonCLatin.xtt", "13ad3e0b785ca5d4752f67f406b840a639b17ac913d81eeb4d1c72504bf682aa"),
];
const FONT_SIGNATURE: std::ops::Range<usize> = 4..0x104;

/// Which parts indie games still need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    pub system_files: bool,
    pub launcher_update: bool,
}

pub fn status(storage_root: &Path, content_root: &Path) -> Setup {
    Setup {
        system_files: launcher(&storage_root.join("system")).is_some(),
        launcher_update: content::list_installed(content_root, LAUNCHER_TITLE)
            .iter()
            .any(|item| item.content_type == content::INSTALLER),
    }
}

/// Can this Edge version (its release tag, e.g. `20261217.3`) run indie
/// games? A build chosen by hand has no known version and is let through.
pub fn edge_supports(version: Option<&str>) -> bool {
    version
        .and_then(|tag| tag.get(..8))
        .and_then(|date| date.parse::<u32>().ok())
        .is_none_or(|date| date >= FIRST_EDGE_BUILD)
}

/// Is this file name one plain name?
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':', '\0'])
}

fn child_ignoring_case(folder: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(folder)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
        .map(|e| e.path())
}

// `system.manifest` (kernel/xam/system_manifest.cc).

fn manifest_version(manifest: &[u8]) -> Option<u32> {
    let version = manifest.get(0x14C..0x150)?;
    manifest.starts_with(b"XMNP").then(|| u32::from_be_bytes(version.try_into().unwrap()))
}

/// The version of a file the manifest lists: its first name entry (length
/// with the terminator, the name, a zero) is followed by the version.
fn manifest_file(manifest: &[u8], name: &str) -> Option<u32> {
    manifest_version(manifest)?;
    let mut entry = u16::try_from(name.len() + 1).ok()?.to_be_bytes().to_vec();
    entry.extend_from_slice(name.as_bytes());
    entry.push(0);
    let at = manifest.windows(entry.len()).position(|w| w.eq_ignore_ascii_case(&entry))? + entry.len();
    Some(u32::from_be_bytes(manifest.get(at..at + 4)?.try_into().unwrap()))
}

/// The installed XNA title launcher.
fn launcher(system: &Path) -> Option<PathBuf> {
    let sysext = system.join("sysext");
    let version = manifest_file(&fs::read(sysext.join(MANIFEST)).ok()?, LAUNCHER)?;
    child_ignoring_case(&sysext.join(format!("{version:08x}")), LAUNCHER)
}

/// Download `url` into a temporary file in `dir`, checked against its size
/// (when known) and SHA-256. `report` receives 0.0..=1.0.
fn fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    size: Option<u64>,
    sha256: &str,
    dir: &Path,
    report: &mut dyn FnMut(f64),
) -> Result<tempfile::NamedTempFile, String> {
    let mut response = client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Download failed: {}", e.without_url()))?;
    let limit = size.unwrap_or(16 << 20);
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    let mut buffer = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let read = response.read(&mut buffer).map_err(|_| "The download was interrupted".to_string())?;
        if read == 0 {
            break;
        }
        done += read as u64;
        if done > limit {
            return Err("The download is larger than expected".into());
        }
        file.write_all(&buffer[..read]).map_err(|e| format!("Could not save the download: {e}"))?;
        report(done as f64 / limit as f64);
    }
    file.flush().map_err(|e| e.to_string())?;
    super::download::verify_digest(file.path(), &format!("sha256:{sha256}"))
        .map_err(|_| "The download is incomplete or damaged. Try again".to_string())?;
    Ok(file)
}

/// Download Microsoft's system update and unpack it where Edge looks for the
/// console's files. Blocking; `report` receives 0.0..=1.0.
pub fn install_system_files(storage_root: &Path, downloads: &Path, mut report: impl FnMut(f64)) -> Result<(), String> {
    let client = super::download::download_client()?;
    fs::create_dir_all(downloads).map_err(|e| format!("Could not create {}: {e}", downloads.display()))?;
    let mut fonts = HashMap::new();
    for (name, file, sha256) in FONTS {
        let font = fetch(&client, &format!("{FONTS_URL}/{file}"), None, sha256, downloads, &mut |_| {})?;
        fonts.insert(name, fs::read(font.path()).map_err(|e| e.to_string())?);
    }
    // Unpacking is the last few percent.
    let update =
        fetch(&client, SYSTEM_UPDATE_URL, Some(SYSTEM_UPDATE_SIZE), SYSTEM_UPDATE_SHA256, downloads, &mut |f| {
            report(f * 0.95)
        })?;
    unpack_system_update(update.path(), &fonts, &storage_root.join("system"))?;
    report(1.0);
    Ok(())
}

/// `InstallSystemFiles`: everything is staged first and moved in at the end,
/// so a failure leaves the folder as it was.
fn unpack_system_update(zip: &Path, fonts: &HashMap<&str, Vec<u8>>, system: &Path) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Could not write the system files: {e}");
    let damaged = || "This is not an Xbox 360 system update".to_string();
    fs::create_dir_all(system).map_err(failed)?;
    let staging = tempfile::Builder::new().prefix("xenia360-").tempdir_in(system).map_err(failed)?;
    let update = staging.path().join("update");
    let (flash, sysext) = (staging.path().join("flash"), staging.path().join("sysext"));
    for folder in FOLDERS.iter().map(|f| staging.path().join(f)).chain([update.clone()]) {
        fs::create_dir(folder).map_err(failed)?;
    }

    let mut archive = zip::ZipArchive::new(fs::File::open(zip).map_err(|e| e.to_string())?).map_err(|_| damaged())?;
    let mut names = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|_| damaged())?;
        let Some(name) = entry.name().strip_prefix("$SystemUpdate/").map(str::to_string) else { continue };
        if entry.is_dir() || name.is_empty() {
            continue;
        }
        if !is_plain_name(&name) {
            return Err(damaged());
        }
        let mut out = fs::File::create(update.join(&name)).map_err(failed)?;
        std::io::copy(&mut entry, &mut out).map_err(failed)?;
        names.push(name);
    }
    let manifest = fs::read(update.join(MANIFEST)).map_err(|_| damaged())?;
    let system_version = manifest_version(&manifest).ok_or_else(damaged)?;

    let mut has_flash = false;
    for name in &names {
        let source = update.join(name);
        let target = if name.eq_ignore_ascii_case(MANIFEST) {
            sysext.join(name)
        } else if let Some(package) = content::read_package(&source) {
            if package.content_type == content::INSTALLER {
                extract_flash(&source, &flash)?;
                has_flash = true;
                continue;
            }
            // Shared content of the system, such as the avatar assets.
            sysext
                .join("Content/0000000000000000")
                .join(&package.title_id)
                .join(format!("{:08X}", package.content_type))
                .join(name)
        } else {
            let version = manifest_file(&manifest, name).unwrap_or(system_version);
            sysext.join(format!("{version:08x}")).join(name)
        };
        fs::create_dir_all(target.parent().unwrap()).map_err(failed)?;
        fs::rename(&source, &target).map_err(failed)?;
    }
    if !has_flash || launcher(staging.path()).is_none() {
        return Err(damaged());
    }
    for (name, font) in fonts {
        let path = flash.join(name);
        if path.exists() {
            continue;
        }
        let mut font = font.clone();
        // A patch only attaches to the font whose signature it holds.
        if let Some(signature) = fs::read(flash.join(format!("{name}p1"))).ok().and_then(|p| patched_font_signature(&p))
            && let Some(slot) = font.get_mut(FONT_SIGNATURE)
        {
            slot.copy_from_slice(&signature);
        }
        fs::write(path, font).map_err(failed)?;
    }
    swap_in(staging.path(), system).map_err(failed)
}

/// The flash files in the update's own package, under the names flash gives
/// them, with patches in their first slot (`ExtractFlashFiles`).
fn extract_flash(package: &Path, flash: &Path) -> Result<(), String> {
    for (name, data) in gamefile::package_root_files(package)? {
        let lower = name.to_ascii_lowercase();
        let Some(short) = lower.strip_prefix("$flash_") else { continue };
        // Not the drive firmware or the updater.
        if short.starts_with("oddupd") || short.starts_with("systemupdate") {
            continue;
        }
        let mut target = name[name.len() - short.len()..].to_string();
        if !is_plain_name(&target) {
            return Err("This is not an Xbox 360 system update".into());
        }
        if short.ends_with(".xexp") || short.ends_with(".xttp") {
            target.push('1');
        }
        fs::write(flash.join(target), data).map_err(|e| format!("Could not write the system files: {e}"))?;
    }
    Ok(())
}

/// The signature of the font a `.xttp` patch applies to, from its `xttf`
/// table (`GetPatchedFontSignature`).
fn patched_font_signature(patch: &[u8]) -> Option<[u8; 0x100]> {
    const HEADER: usize = 0x118;
    const MAX_TABLES: u64 = 16 << 20;
    let be32 = |b: &[u8], at: usize| Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize);
    if !patch.starts_with(b"xttf") {
        return None;
    }
    let packed = patch.get(HEADER..HEADER.checked_add(be32(patch, 0x10C)?)?)?;
    let mut sfnt = Vec::new();
    flate2::read::ZlibDecoder::new(packed).take(MAX_TABLES).read_to_end(&mut sfnt).ok()?;
    let tables = u16::from_be_bytes(sfnt.get(4..6)?.try_into().ok()?) as usize;
    (0..tables).map(|i| 12 + 16 * i).find_map(|record| {
        let offset = be32(&sfnt, record + 8)? + 8;
        (sfnt.get(record..record + 4)? == b"xttf").then(|| sfnt.get(offset..offset + 0x100)?.try_into().ok())?
    })
}

/// Move the staged folders into place. Folders already there are kept beside
/// them as `<name>.before-xenia360`; any failure puts everything back.
fn swap_in(staging: &Path, system: &Path) -> std::io::Result<()> {
    let mut undo: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut step = |from: PathBuf, to: PathBuf| -> std::io::Result<()> {
        if let Err(e) = fs::rename(&from, &to) {
            for (from, to) in undo.drain(..).rev() {
                let _ = fs::rename(to, from);
            }
            return Err(e);
        }
        undo.push((from, to));
        Ok(())
    };
    for folder in FOLDERS {
        let installed = system.join(folder);
        if installed.exists() {
            let kept = (1..)
                .map(|n| system.join(format!("{folder}.before-xenia360{}", if n == 1 { String::new() } else { format!("-{n}") })))
                .find(|p| !p.exists())
                .unwrap();
            step(installed.clone(), kept)?;
        }
        step(staging.join(folder), installed)?;
    }
    Ok(())
}

/// Install the launcher's title update (the XNA runtime): `local`, one found
/// in a library folder, else the one XboxUnity lists. Blocking.
pub fn install_launcher_update(
    content_root: &Path,
    local: Option<&Path>,
    downloads: &Path,
    mut report: impl FnMut(f64),
) -> Result<(), String> {
    if let Some(package) = local {
        return content::install(content_root, package).map(|_| ());
    }
    let update = xboxunity::fetch(LAUNCHER_TITLE, None)?
        .into_iter()
        .next()
        .ok_or("XboxUnity has no update for the XNA launcher")?;
    let file = xboxunity::download(&update, LAUNCHER_TITLE, downloads, |done, total| {
        report(done as f64 / total.max(1) as f64)
    })?;
    let installed = content::install(content_root, &file);
    let _ = fs::remove_file(&file);
    installed.map(|_| ())
}

/// Copy an indie game's package to where Edge keeps installed ones. Never
/// overwrites. Blocking.
pub fn install_game(content_root: &Path, package: &Path) -> Result<indie::IndieGame, String> {
    if !package.is_file() {
        return Err("Choose the game's package file".into());
    }
    let game = indie::read(package).ok_or("This file is not an indie game")?;
    let folder = indie::installed_dir(content_root);
    let dest = folder.join(package.file_name().ok_or("The package has no file name")?);
    if dest.exists() {
        return Err(format!("{} is already installed", game.name));
    }
    fs::create_dir_all(&folder).map_err(|e| format!("Could not create {}: {e}", folder.display()))?;
    content::copy_new(package, &dest)?;
    Ok(game)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::indie::tests as sample;

    fn manifest(files: &[(&str, u32)]) -> Vec<u8> {
        let mut out = vec![0u8; 0x150];
        out[..4].copy_from_slice(b"XMNP");
        out[0x14C..].copy_from_slice(&0x2044_9700u32.to_be_bytes());
        for (name, version) in files {
            out.extend_from_slice(&(name.len() as u16 + 1).to_be_bytes());
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            out.extend_from_slice(&version.to_be_bytes());
        }
        out
    }

    /// A tiny system update with the real one's layout.
    fn update_zip(dir: &Path, flash_package: bool) -> PathBuf {
        let path = dir.join("update.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let list = manifest(&[("Xna_TitleLauncher.xex", 0x3200_0100)]);
        let flash = sample::package(content::INSTALLER, 0xFFFE_07D1, &[
            ("$flash_xam.xex", b"xam"),
            ("$flash_xam.xexp", b"patch"),
            ("$flash_oddupd.bin", b"drive"),
            ("other", b"skip"),
        ]);
        let avatar = sample::package(0x8000, 0xFFFE_07DF, &[("a", b"avatar")]);
        let mut files: Vec<(&str, &[u8])> = vec![
            ("$SystemUpdate/system.manifest", &list),
            ("$SystemUpdate/Xna_TitleLauncher.xex", b"launcher"),
            ("$SystemUpdate/dash.xex", b"dash"),
            ("$SystemUpdate/FFFE07DF00000001", &avatar),
            ("readme.txt", b"ignored"),
        ];
        if flash_package {
            files.push(("$SystemUpdate/su20076000_00000000", &flash));
        }
        for (name, data) in files {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn system_update_is_laid_out_the_way_edge_expects() {
        let dir = tempfile::tempdir().unwrap();
        let zip = update_zip(dir.path(), true);
        let (storage, content_root) = (dir.path().join("Xenia"), dir.path().join("content"));
        assert!(!status(&storage, &content_root).system_files);
        // Files already there are kept aside, not deleted.
        fs::create_dir_all(storage.join("system/sysext")).unwrap();
        fs::write(storage.join("system/sysext/mine"), "x").unwrap();
        let fonts = HashMap::from([("xenonjklatin.xtt", vec![7u8; 0x200])]);
        unpack_system_update(&zip, &fonts, &storage.join("system")).unwrap();

        let system = storage.join("system");
        let read = |p: &str| fs::read(system.join(p)).unwrap();
        assert_eq!(read("sysext/32000100/Xna_TitleLauncher.xex"), b"launcher");
        assert_eq!(read("sysext/20449700/dash.xex"), b"dash");
        assert!(system.join("sysext/Content/0000000000000000/FFFE07DF/00008000/FFFE07DF00000001").is_file());
        assert_eq!(read("flash/xam.xex"), b"xam");
        assert_eq!(read("flash/xam.xexp1"), b"patch");
        assert!(!system.join("flash/oddupd.bin").exists() && !system.join("flash/other").exists());
        assert_eq!(read("flash/xenonjklatin.xtt").len(), 0x200);
        assert!(system.join("sysaux").is_dir());
        assert_eq!(read("sysext.before-xenia360/mine"), b"x");
        assert!(fs::read_dir(&system).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with("xenia360-")));
        assert_eq!(status(&storage, &content_root), Setup { system_files: true, launcher_update: false });
    }

    #[test]
    fn a_bad_update_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let zip = update_zip(dir.path(), false);
        let system = dir.path().join("system");
        assert!(unpack_system_update(&zip, &HashMap::new(), &system).is_err());
        assert_eq!(fs::read_dir(&system).unwrap().count(), 0);
        fs::write(&zip, "not a zip").unwrap();
        assert!(unpack_system_update(&zip, &HashMap::new(), &system).is_err());
    }

    #[test]
    fn only_edge_builds_with_indie_support_pass() {
        assert!(edge_supports(Some("20261126.0")));
        assert!(edge_supports(Some("20261217.3")));
        assert!(!edge_supports(Some("20261107.0")));
        assert!(edge_supports(None), "a build chosen by hand");
    }

    #[test]
    fn games_install_where_edge_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("GAME");
        fs::write(&package, sample::sample()).unwrap();
        let content_root = dir.path().join("content");
        assert_eq!(install_game(&content_root, &package).unwrap().name, "Test & Run");
        assert!(content_root.join("0000000000000000/584E07D2/00000002/GAME").is_file());
        assert!(install_game(&content_root, &package).unwrap_err().contains("already installed"));
        fs::write(&package, "nope").unwrap();
        assert!(install_game(&content_root, &package).is_err());
    }

    /// The real downloads, into `XENIA360_INDIE_ROOT` (a storage root) or a
    /// temporary folder: 116 MB from Microsoft, 27 MB from XboxUnity.
    #[test]
    #[ignore]
    fn live_setup() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::env::var_os("XENIA360_INDIE_ROOT").map_or(temp.path().to_path_buf(), PathBuf::from);
        let content_root = root.join("content");
        if !status(&root, &content_root).system_files {
            install_system_files(&root, temp.path(), |_| {}).unwrap();
        }
        if !status(&root, &content_root).launcher_update {
            install_launcher_update(&content_root, None, temp.path(), |_| {}).unwrap();
        }
        assert_eq!(status(&root, &content_root), Setup { system_files: true, launcher_update: true });
        let flash = root.join("system/flash");
        for (name, _, _) in FONTS {
            let patch = fs::read(flash.join(format!("{name}p1"))).unwrap();
            let signature = patched_font_signature(&patch).expect("the patch names its font");
            assert_eq!(fs::read(flash.join(name)).unwrap()[FONT_SIGNATURE], signature);
        }
        if let Some(out) = std::env::var_os("XENIA360_INDIE_SAMPLE") {
            fs::write(out, sample::sample()).unwrap();
        }
    }
}
