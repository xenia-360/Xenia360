//! Title updates and downloadable content (Xbox 360 content packages).
//!
//! Verified against Xenia Canary (`canary_experimental`):
//! - Header layout: `XContentHeader` (0x344 bytes) followed by
//!   `XContentMetadata` (`kernel/xam/xcontent/xcontent.h`), whose execution
//!   info is `xex2_opt_execution_info` and whose STFS volume descriptor flags
//!   hold `read_only_format` in bit 0 (`vfs/devices/stfs_xbox.h`).
//! - Install location: `content_root/<profile_id:016X>/<title_id:08X>/
//!   <content_type:08X>/<file name>` (`Emulator::InstallContentPackage`).
//!   Read-only packages (SVOD, or STFS with `read_only_format`) are copied
//!   as-is; SVOD also copies its `<name>.data` folder
//!   (`ContentManager::InstallContentPackage`). Writable packages need Xenia's
//!   own extractor, so they are left to Xenia.
//! - Discovery: Xenia lists package files and extracted folders in that
//!   folder (`ContentManager::ListContent`). Title updates are looked up for
//!   profile 0 and type `kInstaller` (`KernelState::FindTitleUpdate`), and
//!   only the first one found is applied (`KernelState::ApplyTitleUpdate`).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// `XContentType::kMarketplaceContent` (DLC).
pub const MARKETPLACE: u32 = 0x0000_0002;
/// `XContentType::kInstaller` (title updates).
pub const INSTALLER: u32 = 0x000B_0000;

/// SHA-1 of the header from 0x344 on, which identifies the package.
const CONTENT_ID: usize = 0x32C;
/// Big-endian header size; the content ID covers it rounded up to 0x1000.
const HEADER_SIZE: usize = 0x340;
const METADATA: usize = 0x344;
const MEDIA_ID: usize = METADATA + 0x10;
const CONTENT_TYPE: usize = METADATA;
const VERSION: usize = METADATA + 0x10 + 0x04;
const BASE_VERSION: usize = METADATA + 0x10 + 0x08;
const TITLE_ID: usize = METADATA + 0x10 + 0x0C;
const PROFILE_ID: usize = METADATA + 0x10 + 0x18 + 5;
const STFS_FLAGS: usize = PROFILE_ID + 8 + 2;
const VOLUME_TYPE: usize = PROFILE_ID + 8 + 0x24 + 4 + 8;
const DISPLAY_NAME: usize = VOLUME_TYPE + 4 + 8 + 4 + 0x20 + 0x24 + 0x14;
const DISPLAY_NAME_LEN: usize = 128 * 2;
const HEADER_LEN: usize = DISPLAY_NAME + DISPLAY_NAME_LEN;

/// What a content package says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageInfo {
    pub content_type: u32,
    /// Uppercase 8-hex Title ID.
    pub title_id: String,
    pub profile_id: u64,
    /// The English display name, which may be empty.
    pub display_name: String,
    pub version: u32,
    pub base_version: u32,
    pub svod: bool,
    pub read_only: bool,
    /// Uppercase 8-hex media ID: the disc release the package belongs to.
    pub media_id: String,
    /// Lowercase hex header hash (XboxUnity's `hash`).
    pub content_id: String,
}

impl PackageInfo {
    pub fn is_title_update(&self) -> bool {
        self.content_type == INSTALLER
    }
}

/// Parse a package header. `None` for anything that is not a CON/LIVE/PIRS
/// package (Xenia's `is_magic_valid`).
pub fn parse_header(header: &[u8]) -> Option<PackageInfo> {
    if header.len() < HEADER_LEN || !matches!(&header[..4], b"CON " | b"LIVE" | b"PIRS") {
        return None;
    }
    let u32_at = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    let title_id = u32_at(TITLE_ID);
    let svod = u32_at(VOLUME_TYPE) == 1;
    let name: Vec<u16> = header[DISPLAY_NAME..HEADER_LEN]
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    Some(PackageInfo {
        content_type: u32_at(CONTENT_TYPE),
        title_id: format!("{title_id:08X}"),
        profile_id: u64::from_be_bytes(header[PROFILE_ID..PROFILE_ID + 8].try_into().unwrap()),
        display_name: String::from_utf16_lossy(&name).trim().to_string(),
        version: u32_at(VERSION),
        base_version: u32_at(BASE_VERSION),
        svod,
        read_only: svod || header[STFS_FLAGS] & 1 != 0,
        media_id: format!("{:08X}", u32_at(MEDIA_ID)),
        content_id: hex_lower(&header[CONTENT_ID..CONTENT_ID + 20]),
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// True when the package's header still hashes to its content ID, i.e. the
/// metadata (title, media ID, type and the hash table root) is intact.
/// Blocking.
pub fn header_intact(path: &Path) -> bool {
    use sha1::{Digest, Sha1};
    let check = || -> Option<bool> {
        let mut file = fs::File::open(path).ok()?;
        let mut head = vec![0; METADATA];
        file.read_exact(&mut head).ok()?;
        let size = u32::from_be_bytes(head[HEADER_SIZE..HEADER_SIZE + 4].try_into().ok()?) as usize;
        let end = size.checked_add(0xFFF)? & !0xFFF;
        if end <= METADATA || end > 0x10_0000 {
            return Some(false);
        }
        let mut rest = vec![0; end - METADATA];
        file.read_exact(&mut rest).ok()?;
        Some(Sha1::digest(&rest).as_slice() == &head[CONTENT_ID..CONTENT_ID + 20])
    };
    check().unwrap_or(false)
}

pub fn read_package(path: &Path) -> Option<PackageInfo> {
    let mut header = vec![0; HEADER_LEN];
    fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    parse_header(&header)
}

/// Title updates and DLC are what this module installs.
pub fn is_addon(info: &PackageInfo) -> bool {
    matches!(info.content_type, INSTALLER | MARKETPLACE) && info.title_id != "00000000"
}

pub fn kind_label(content_type: u32) -> &'static str {
    match content_type {
        INSTALLER => "Title update",
        MARKETPLACE => "Downloadable content",
        _ => "Content",
    }
}

/// `xex2_version`: major:4 minor:4 build:16 qfe:8, most significant first.
pub fn format_version(value: u32) -> String {
    format!("{}.{}.{}.{}", value >> 28, (value >> 24) & 0xF, (value >> 8) & 0xFFFF, value & 0xFF)
}

fn type_dir(content_root: &Path, profile_id: u64, title_id: &str, content_type: u32) -> PathBuf {
    content_root
        .join(format!("{profile_id:016X}"))
        .join(title_id)
        .join(format!("{content_type:08X}"))
}

fn data_folder(path: &Path) -> PathBuf {
    let mut data = path.as_os_str().to_owned();
    data.push(".data");
    PathBuf::from(data)
}

/// Copy a title update or DLC package to where Xenia looks for it. Blocking:
/// call on a worker thread. Never overwrites an installed file.
pub fn install(content_root: &Path, package: &Path) -> Result<PathBuf, String> {
    let info = read_package(package).ok_or("This file is not an Xbox 360 content package")?;
    if !is_addon(&info) {
        return Err("Only title updates and downloadable content can be installed here".into());
    }
    if !info.read_only {
        return Err("This package is writable. Install it with Xenia's File > Install Content".into());
    }
    let name = package.file_name().ok_or("The package has no file name")?;
    let folder = type_dir(content_root, info.profile_id, &info.title_id, info.content_type);
    let dest = folder.join(name);
    if dest.exists() {
        return Err("This package is already installed".into());
    }
    fs::create_dir_all(&folder).map_err(|e| format!("Could not create {}: {e}", folder.display()))?;
    copy_new(package, &dest)?;
    if info.svod {
        let source = data_folder(package);
        let target = data_folder(&dest);
        if let Err(error) = copy_tree(&source, &target) {
            // Leave nothing half-installed for Xenia to trip over.
            let _ = fs::remove_file(&dest);
            let _ = fs::remove_dir_all(&target);
            return Err(error);
        }
    }
    Ok(dest)
}

/// Copy through a temporary file in the destination folder, so an interrupted
/// copy never leaves a truncated package behind.
pub(crate) fn copy_new(from: &Path, to: &Path) -> Result<(), String> {
    let parent = to.parent().ok_or("Invalid destination")?;
    let mut pending = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let mut source = fs::File::open(from).map_err(|e| format!("Could not open {}: {e}", from.display()))?;
    std::io::copy(&mut source, pending.as_file_mut()).map_err(|e| format!("Copy failed: {e}"))?;
    pending.persist_noclobber(to).map_err(|e| e.error.to_string())?;
    Ok(())
}

pub(crate) fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("Could not create {}: {e}", to.display()))?;
    for entry in fs::read_dir(from).map_err(|e| format!("Could not read {}: {e}", from.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)
                .map_err(|e| format!("Could not copy {}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// A title update or DLC in Xenia's content folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub path: PathBuf,
    pub content_type: u32,
    /// Header details; `None` for a folder Xenia extracted.
    pub info: Option<PackageInfo>,
}

impl Installed {
    pub fn name(&self) -> String {
        self.info
            .as_ref()
            .map(|info| info.display_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.path.file_name().unwrap_or_default().to_string_lossy().into_owned())
    }
}

fn hex_name(path: &Path, len: usize) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.len() == len && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Title updates, then DLC, installed for `title_id` under any profile.
pub fn list_installed(content_root: &Path, title_id: &str) -> Vec<Installed> {
    let mut out = Vec::new();
    let Ok(profiles) = fs::read_dir(content_root) else { return out };
    let profiles: Vec<PathBuf> = profiles.flatten().map(|e| e.path()).filter(|p| hex_name(p, 16)).collect();
    for content_type in [INSTALLER, MARKETPLACE] {
        let mut found = Vec::new();
        for profile in &profiles {
            let folder = profile.join(title_id.to_ascii_uppercase()).join(format!("{content_type:08X}"));
            let Ok(entries) = fs::read_dir(&folder) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.ends_with(".data") {
                    continue;
                }
                let info = if path.is_file() {
                    match read_package(&path) {
                        Some(info) => Some(info),
                        None => continue,
                    }
                } else {
                    None
                };
                found.push(Installed { path, content_type, info });
            }
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        out.extend(found);
    }
    out
}

/// Delete an installed package (its `.data` folder for SVOD), or a folder
/// Xenia extracted together with the header Xenia wrote for it.
pub fn remove(item: &Installed) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Could not remove {}: {e}", item.path.display());
    if item.path.is_dir() {
        fs::remove_dir_all(&item.path).map_err(failed)?;
        // content/<xuid>/<title>/Headers/<type>/<name>.header
        if let (Some(type_dir), Some(name)) = (item.path.parent(), item.path.file_name())
            && let (Some(title_dir), Some(kind)) = (type_dir.parent(), type_dir.file_name())
        {
            let mut header = name.to_os_string();
            header.push(".header");
            let _ = fs::remove_file(title_dir.join("Headers").join(kind).join(header));
        }
    } else {
        fs::remove_file(&item.path).map_err(failed)?;
        let data = data_folder(&item.path);
        if data.is_dir() {
            fs::remove_dir_all(&data).map_err(|e| format!("Could not remove {}: {e}", data.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A synthetic package header with the given fields.
    pub(crate) fn package(magic: &[u8; 4], content_type: u32, title: u32, read_only: bool, name: &str) -> Vec<u8> {
        let mut h = vec![0u8; HEADER_LEN + 0x100];
        h[..4].copy_from_slice(magic);
        h[CONTENT_TYPE..CONTENT_TYPE + 4].copy_from_slice(&content_type.to_be_bytes());
        h[VERSION..VERSION + 4].copy_from_slice(&0x201D_DD00_u32.to_be_bytes());
        h[TITLE_ID..TITLE_ID + 4].copy_from_slice(&title.to_be_bytes());
        h[STFS_FLAGS] = u8::from(read_only);
        for (i, unit) in name.encode_utf16().enumerate() {
            h[DISPLAY_NAME + i * 2..DISPLAY_NAME + i * 2 + 2].copy_from_slice(&unit.to_be_bytes());
        }
        h
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xenia360-content-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn layout_matches_xenia_offsets() {
        // Well-known STFS offsets: title ID 0x360, profile ID 0x371,
        // volume type 0x3A9, display name 0x411.
        assert_eq!((TITLE_ID, PROFILE_ID, VOLUME_TYPE, DISPLAY_NAME), (0x360, 0x371, 0x3A9, 0x411));
        let info = parse_header(&package(b"LIVE", INSTALLER, 0x4D53_082D, true, "Title Update 6")).unwrap();
        assert_eq!(info.title_id, "4D53082D");
        assert_eq!(info.display_name, "Title Update 6");
        assert!(info.is_title_update() && info.read_only && !info.svod);
        assert_eq!(format_version(info.version), "2.0.7645.0");
        assert_eq!(format_version(0x201D_DD00_u32 + 6), "2.0.7645.6");
        assert!(parse_header(&package(b"XEX2", INSTALLER, 1, true, "")).is_none());
        assert_eq!(info.media_id, "00000000");
    }

    #[test]
    fn installs_lists_and_removes_packages_like_xenia() {
        let root = temp_dir("install");
        let content = root.join("content");
        let tu = root.join("tu_4D53082D");
        fs::write(&tu, package(b"LIVE", INSTALLER, 0x4D53_082D, true, "Title Update 6")).unwrap();
        let dlc = root.join("dlc.bin");
        fs::write(&dlc, package(b"LIVE", MARKETPLACE, 0x4D53_082D, true, "Map Pack")).unwrap();
        let save = root.join("save");
        fs::write(&save, package(b"CON ", 1, 0x4D53_082D, false, "Save")).unwrap();
        let writable = root.join("writable");
        fs::write(&writable, package(b"LIVE", MARKETPLACE, 0x4D53_082D, false, "W")).unwrap();

        let installed = install(&content, &tu).unwrap();
        assert_eq!(installed, content.join("0000000000000000/4D53082D/000B0000/tu_4D53082D"));
        assert_eq!(fs::read(&installed).unwrap(), fs::read(&tu).unwrap());
        install(&content, &dlc).unwrap();
        assert!(install(&content, &tu).unwrap_err().contains("already installed"));
        assert!(install(&content, &save).is_err());
        assert!(install(&content, &writable).unwrap_err().contains("Install Content"));

        // A folder Xenia extracted is listed too, with its header removed alongside.
        let extracted = content.join("0000000000000000/4D53082D/00000002/Extracted");
        fs::create_dir_all(&extracted).unwrap();
        let header = content.join("0000000000000000/4D53082D/Headers/00000002/Extracted.header");
        fs::create_dir_all(header.parent().unwrap()).unwrap();
        fs::write(&header, b"h").unwrap();

        let list = list_installed(&content, "4d53082d");
        let names: Vec<_> = list.iter().map(|item| (item.name(), item.content_type)).collect();
        assert_eq!(names, [
            ("Title Update 6".to_string(), INSTALLER),
            ("Extracted".to_string(), MARKETPLACE),
            ("Map Pack".to_string(), MARKETPLACE),
        ]);
        remove(&list[1]).unwrap();
        assert!(!extracted.exists() && !header.exists());
        remove(&list[0]).unwrap();
        assert_eq!(list_installed(&content, "4D53082D").len(), 1);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn svod_packages_bring_their_data_folder() {
        let root = temp_dir("svod");
        let content = root.join("content");
        let mut header = package(b"LIVE", MARKETPLACE, 0x5841_0912, false, "Big DLC");
        header[VOLUME_TYPE..VOLUME_TYPE + 4].copy_from_slice(&1u32.to_be_bytes());
        let pkg = root.join("BIGDLC");
        fs::write(&pkg, header).unwrap();
        fs::create_dir_all(root.join("BIGDLC.data")).unwrap();
        fs::write(root.join("BIGDLC.data/Data0000"), b"part").unwrap();

        let dest = install(&content, &pkg).unwrap();
        assert_eq!(fs::read(data_folder(&dest).join("Data0000")).unwrap(), b"part");
        let list = list_installed(&content, "58410912");
        assert_eq!(list.len(), 1, "the .data folder is not a separate item");
        remove(&list[0]).unwrap();
        assert!(!data_folder(&dest).exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn header_hash_detects_changes() {
        use sha1::{Digest, Sha1};
        let dir = temp_dir("hash");
        let mut h = package(b"LIVE", INSTALLER, 0x4D53_082D, true, "TU");
        h.resize(0xB000, 0);
        h[HEADER_SIZE..HEADER_SIZE + 4].copy_from_slice(&0xAD0Eu32.to_be_bytes());
        h[MEDIA_ID..MEDIA_ID + 4].copy_from_slice(&0x33FC_E762u32.to_be_bytes());
        let digest = Sha1::digest(&h[METADATA..]);
        h[CONTENT_ID..CONTENT_ID + 20].copy_from_slice(&digest);
        let path = dir.join("tu");
        fs::write(&path, &h).unwrap();
        let info = read_package(&path).unwrap();
        assert_eq!(info.media_id, "33FCE762");
        assert_eq!(info.content_id, hex_lower(&digest));
        assert!(header_intact(&path));
        h[TITLE_ID] ^= 1;
        fs::write(&path, &h).unwrap();
        assert!(!header_intact(&path));
        let _ = fs::remove_dir_all(dir);
    }
}
