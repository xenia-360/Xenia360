//! Game metadata & artwork fetching (M5).
//!
//! Verified sources (live-probed 2026-12-09, see PROGRESS.md session 6):
//!
//! - **Metadata**: xenia-manager/x360db — recreated Xbox Marketplace database
//!   (`https://xenia-manager.github.io/x360db/titles/<TITLEID>/info.json`).
//! - **Compatibility**: xenia-manager/database — Xenia Canary compatibility
//!   (`https://xenia-manager.github.io/database/data/game-compatibility/canary.json`).
//! - **Artwork**: the original Xbox Live Marketplace image server
//!   (`http://download.xbox.com/content/images/66acd000-77fe-1000-9115-d802<TITLEID>/1033/<asset>`).
//!   Coverage is *partial* (many titles 404) — best-effort only; manual
//!   import is the fallback.
//!
//! All fetching is blocking HTTP run on worker threads (the UI thread is
//! never blocked); every failure path returns `None`/silently skips so the
//! dashboard works fully offline from the local cache.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use slint::Image;

/// The x360db database root (GitHub Pages).
pub const X360DB_BASE: &str = "https://xenia-manager.github.io/x360db";
/// Xenia Canary compatibility report (machine-readable JSON mirror of the
/// xenia-canary/game-compatibility issue tracker).
pub const CANARY_COMPAT_URL: &str =
    "https://xenia-manager.github.io/database/data/game-compatibility/canary.json";

/// Fetched metadata for one game. Every field is optional — sources vary in
/// completeness, and the caller merges providers field-by-field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GameMetadata {
    pub title: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    /// Joined genre list (e.g. "Shooter, Action").
    pub genre: Option<String>,
    pub description: Option<String>,
    pub release_date: Option<String>,
    /// Xenia Canary compatibility state (e.g. "Gameplay", "Playable").
    pub compatibility: Option<String>,
    /// Remote cover-art URL (best effort; may 404).
    pub cover_url: Option<String>,
    /// Remote background-art URL (best effort; may 404).
    pub background_url: Option<String>,
}

impl GameMetadata {
    /// Overlay `other` onto `self`: every field present in `other` wins.
    pub fn merge(&mut self, other: GameMetadata) {
        let GameMetadata {
            title,
            developer,
            publisher,
            genre,
            description,
            release_date,
            compatibility,
            cover_url,
            background_url,
        } = other;
        if title.is_some() {
            self.title = title;
        }
        if developer.is_some() {
            self.developer = developer;
        }
        if publisher.is_some() {
            self.publisher = publisher;
        }
        if genre.is_some() {
            self.genre = genre;
        }
        if description.is_some() {
            self.description = description;
        }
        if release_date.is_some() {
            self.release_date = release_date;
        }
        if compatibility.is_some() {
            self.compatibility = compatibility;
        }
        if cover_url.is_some() {
            self.cover_url = cover_url;
        }
        if background_url.is_some() {
            self.background_url = background_url;
        }
    }
}

/// A metadata source. Implementations are stateless per call except where
/// noted; `fetch` performs blocking HTTP and must be called off the UI thread.
/// `game_title` is the raw library title (name-based sources use it;
/// title-id-keyed sources ignore it).
pub trait MetadataProvider: Send + Sync {
    /// Human-readable source name (for logs).
    fn name(&self) -> &str;
    /// Fetch metadata for `title_id` (8 hex digits, any case).
    /// `None` = unknown to this provider or the network failed.
    fn fetch(
        &self,
        client: &reqwest::blocking::Client,
        title_id: &str,
        game_title: &str,
    ) -> Option<GameMetadata>;
}

// ---------------------------------------------------------------------------
// x360db — game metadata + marketplace artwork URLs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct X360DbInfo {
    #[serde(default)]
    title: X360DbTitle,
    #[serde(default)]
    genre: Vec<String>,
    developer: Option<String>,
    publisher: Option<String>,
    release_date: Option<String>,
    #[serde(default)]
    description: Option<X360DbDescription>,
    #[serde(default)]
    artwork: X360DbArtwork,
}

#[derive(Deserialize, Default)]
struct X360DbArtwork {
    boxart: Option<String>,
}

#[derive(Deserialize, Default)]
struct X360DbTitle {
    full: Option<String>,
    reduced: Option<String>,
}

#[derive(Deserialize, Default)]
struct X360DbDescription {
    full: Option<String>,
    #[serde(default)]
    short: Option<String>,
}

/// Fetches per-game metadata from the x360db archive and derives the
/// Marketplace artwork URLs for the same Title ID.
#[derive(Debug, Default)]
pub struct X360DbProvider;

impl X360DbProvider {
    pub fn new() -> Self {
        Self
    }
}

impl MetadataProvider for X360DbProvider {
    fn name(&self) -> &str {
        "x360db"
    }

    fn fetch(
        &self,
        client: &reqwest::blocking::Client,
        title_id: &str,
        _game_title: &str,
    ) -> Option<GameMetadata> {
        let url = format!("{X360DB_BASE}/titles/{}/info.json", title_id.to_uppercase());
        let resp = client.get(url).send().ok()?.error_for_status().ok()?;
        let info: X360DbInfo = resp.json().ok()?;

        // Titles in the archive can carry leading spaces — normalize.
        let title = info
            .title
            .full
            .or(info.title.reduced)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let description = info
            .description
            .and_then(|d| d.short.or(d.full))
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());
        // Indie games had their own art folder on the marketplace, with a cover
        // and no background; x360db keeps a copy of the cover.
        let indie = info.artwork.boxart.is_some_and(|url| url.contains("/content/xna/"));
        let genre = (!info.genre.is_empty()).then(|| info.genre.join(", "));

        Some(GameMetadata {
            title,
            developer: info.developer.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
            publisher: info.publisher.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()),
            genre,
            description,
            release_date: info.release_date,
            compatibility: None,
            cover_url: Some(if indie {
                format!("{X360DB_BASE}/titles/{}/artwork/boxart.jpg", title_id.to_uppercase())
            } else {
                marketplace_url(title_id, "boxartlg.jpg")
            }),
            background_url: (!indie).then(|| marketplace_url(title_id, "background.jpg")),
        })
    }
}

// ---------------------------------------------------------------------------
// Xenia Canary compatibility report
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CanaryEntry {
    id: String,
    state: String,
}

/// Looks up a game's Xenia Canary compatibility state. The whole report is
/// fetched once per session and cached (it is a single JSON array, ~MBs).
#[derive(Debug, Default)]
pub struct CompatibilityProvider {
    cache: Mutex<Option<HashMap<String, String>>>,
}

impl CompatibilityProvider {
    pub fn new() -> Self {
        Self::default()
    }
}

impl MetadataProvider for CompatibilityProvider {
    fn name(&self) -> &str {
        "canary-compat"
    }

    fn fetch(
        &self,
        client: &reqwest::blocking::Client,
        title_id: &str,
        _game_title: &str,
    ) -> Option<GameMetadata> {
        let mut guard = self.cache.lock().ok()?;
        if guard.is_none() {
            let resp = client
                .get(CANARY_COMPAT_URL)
                .send()
                .ok()?
                .error_for_status()
                .ok()?;
            let entries: Vec<CanaryEntry> = resp.json().ok()?;
            let mut map = HashMap::with_capacity(entries.len());
            for e in entries {
                map.insert(e.id.to_uppercase(), e.state);
            }
            *guard = Some(map);
        }
        let state = guard.as_ref()?.get(&title_id.to_uppercase()).cloned()?;
        Some(GameMetadata {
            compatibility: Some(state),
            ..Default::default()
        })
    }
}

// ---------------------------------------------------------------------------
// Marketplace artwork URLs + download helper
// ---------------------------------------------------------------------------

/// Original Xbox Live Marketplace image-server URL (pattern verified live;
/// coverage is partial — a 404 just means this title's art is gone).
pub fn marketplace_url(title_id: &str, asset: &str) -> String {
    format!(
        "http://download.xbox.com/content/images/66acd000-77fe-1000-9115-d802{}/1033/{}",
        title_id.to_lowercase(),
        asset
    )
}

/// Map a content type (or URL fallback) to a file extension.
fn art_extension(content_type: Option<&str>, url: &str) -> &'static str {
    if let Some(ct) = content_type {
        let ct = ct.to_ascii_lowercase();
        if ct.contains("png") {
            return "png";
        }
        if ct.contains("jpeg") || ct.contains("jpg") {
            return "jpg";
        }
        if ct.contains("webp") {
            return "webp";
        }
    }
    let lower = url.to_lowercase();
    if lower.ends_with(".png") {
        "png"
    } else if lower.ends_with(".webp") {
        "webp"
    } else {
        "jpg"
    }
}

/// Upscale small marketplace artwork once, at cache time, with Lanczos3 so
/// display-time scaling stays near 1:1 instead of bilinear-upscaling a tiny
/// source (the marketplace caps covers at 219x300 / backgrounds at
/// 1280x720, while carousel cards reach ~924x1284 at 4K). Sources already at
/// or above the target width pass through untouched. Returns `(bytes, changed)`.
/// Backgrounds are full-screen game art: HD sources (TheGamesDB fanart is
/// usually 1920x1080) are kept as they are; only sources wider than 4K are
/// scaled down. Decoding happens on a worker thread and is fitted to the
/// window there (`app::decode_background`), so size no longer stalls the UI.
/// Never upscaled, never sharpened.
const BG_MAX_W: u32 = 3840;

pub fn enhance_artwork_bytes(bytes: &[u8], kind: &str) -> (Vec<u8>, bool) {
    let is_bg = kind.contains("background");
    let Ok(img) = image::load_from_memory(bytes) else {
        return (bytes.to_vec(), false);
    };
    // Covers come from TheGamesDB at native boxart resolution (~640x904) —
    // upscaling them only added softness, so they pass through untouched.
    if !is_bg {
        return (bytes.to_vec(), false);
    }
    if img.width() <= BG_MAX_W {
        return (bytes.to_vec(), false); // already within budget
    }
    let h = ((img.height() as f64) * (BG_MAX_W as f64 / img.width() as f64)).round() as u32;
    let resized = image::imageops::resize(&img, BG_MAX_W, h, image::imageops::FilterType::Lanczos3);
    // JPEG decodes to Rgba8; the JPEG encoder takes L8/Rgb8 — convert first.
    let out_img = image::DynamicImage::ImageRgba8(resized).to_rgb8();
    let mut out: Vec<u8> = Vec::new();
    let mut writer = &mut out as &mut dyn Write;
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 92);
    match out_img.write_with_encoder(encoder) {
        Ok(()) if !out.is_empty() => (out, true),
        _ => (bytes.to_vec(), false),
    }
}

/// Marker file recording that a cache file already went through the enhance
/// pass (upscale + unsharp). Keeps the startup migration idempotent.
fn marker_path(p: &Path) -> PathBuf {
    p.with_extension("sharp")
}

thread_local! {
    /// Decoded artwork cache (UI thread only — `slint::Image` is Rc-based),
    /// keyed by (generation, image). Bumping the generation after any file
    /// rewrite forces fresh decodes, so the UI never shows stale pixels after
    /// an upgrade/migration pass overwrites a cached artwork file.
    static IMG_CACHE: std::cell::RefCell<std::collections::HashMap<String, (u64, Image)>> =
        Default::default();
}

static IMG_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn bump_image_generation() {
    IMG_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Decode an artwork file through the generation-aware cache (UI thread).
pub fn cached_image(path: &str) -> Option<Image> {
    let generation = IMG_GEN.load(std::sync::atomic::Ordering::Relaxed);
    IMG_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some((g, img)) = c.get(path) {
            if *g == generation {
                return Some(img.clone());
            }
        }
        let img = Image::load_from_path(Path::new(path)).ok()?;
        c.insert(path.to_string(), (generation, img.clone()));
        Some(img)
    })
}

/// One-time quality pass over the artwork cache: upscale + unsharp every jpg
/// that hasn't been processed yet (marker-gated), on a worker thread.
pub fn enhance_artwork_dir(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !matches!(ext, "jpg" | "jpeg") {
            continue;
        }
        let marker = marker_path(&path);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let kind = stem.rsplit_once('_').map(|(_, k)| k).unwrap_or("cover");
        let is_bg = kind.contains("background");
        if is_bg {
            // Backgrounds get a one-time downscale pass (v3); covers keep the
            // v2 skip-if-processed rule.
            if std::fs::read(&marker).ok().as_deref() == Some(b"v3") {
                continue;
            }
        } else if marker.exists() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let (out, changed) = enhance_artwork_bytes(&bytes, kind);
        if changed && std::fs::write(&path, &out).is_ok() {
            bump_image_generation();
        }
        std::fs::write(&marker, if is_bg { b"v3" } else { b"v2" }).ok();
    }
}

/// Download `url` into `dir` as `<dir>/<title_id>_<kind>.<ext>` and return the
/// saved path. Any failure (network, 404, empty body, disk) yields `None` —
/// callers treat artwork as best-effort.
pub fn download_artwork(
    client: &reqwest::blocking::Client,
    url: &str,
    dir: &Path,
    title_id: &str,
    kind: &str,
) -> Option<PathBuf> {
    let resp = client.get(url).send().ok()?.error_for_status().ok()?;
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let bytes = resp.bytes().ok()?;
    if bytes.is_empty() || bytes.len() > 16 * 1024 * 1024 {
        return None; // empty or absurdly large — skip
    }
    let mut ext = art_extension(content_type.as_deref(), url);
    // Upscale small sources once so 4K cards stay sharp (see enhance docs).
    let (bytes, enhanced) = enhance_artwork_bytes(&bytes, kind);
    if enhanced {
        ext = "jpg";
    }
    std::fs::create_dir_all(dir).ok()?;
    let dest = dir.join(format!("{}_{}.{}", title_id.to_lowercase(), kind, ext));
    std::fs::write(&dest, &bytes).ok()?;
    // Mark the fresh file so the startup migration skips it, and invalidate
    // any decoded copies so the UI picks up the new artwork immediately.
    let pass: &[u8] = if kind.contains("background") { b"v3" } else { b"v2" };
    std::fs::write(marker_path(&dest), pass).ok();
    bump_image_generation();
    Some(dest)
}

/// Build the standard provider chain (order = merge priority: earlier wins
/// only for fields later providers leave unset — see [`GameMetadata::merge`]).
// ---------------------------------------------------------------------------
// TheGamesDB (thegamesdb.net) — original-resolution boxart
// ---------------------------------------------------------------------------

/// TheGamesDB API key. Every app needs its own (requested on the TheGamesDB
/// forum), so none is kept in the source: release builds embed one from the
/// `XENIA360_TGDB_KEY` environment variable at compile time, and the same
/// variable at run time overrides it. Without a key TheGamesDB is skipped
/// (reported as unavailable, so nothing is marked "no art") and covers come
/// from the Xbox Marketplace.
fn tgdb_key() -> Option<String> {
    std::env::var("XENIA360_TGDB_KEY")
        .ok()
        .or_else(|| option_env!("XENIA360_TGDB_KEY").map(str::to_string))
        .filter(|k| !k.trim().is_empty())
}

/// TheGamesDB platform id for Microsoft Xbox 360 (verified from the DB's
/// platform map, e.g. skyscraper's thegamesdb.cpp).
pub const TGDB_PLATFORM_X360: &str = "15";

/// Strip region/language parentheticals from a library title
/// ("Alan Wake (World) (En,Ja)" → "Alan Wake") — the search form the DB
/// expects (same cleaning ES-DE/skyscraper apply).
pub fn clean_game_title(title: &str) -> String {
    match title.find('(') {
        Some(i) => title[..i].trim().to_string(),
        None => title.trim().to_string(),
    }
}


/// Network or server failure talking to TheGamesDB, as opposed to "no match".
/// Callers must not record a permanent "none" outcome for it (offline runs
/// retry on the next launch).
#[derive(Debug)]
pub struct TgdbUnavailable;

/// TheGamesDB game id for a library title (Xbox 360 platform, first match —
/// the same pick the cover lookup uses). `Ok(None)` = no match.
pub fn tgdb_game_id(
    client: &reqwest::blocking::Client,
    game_title: &str,
) -> Result<Option<i64>, TgdbUnavailable> {
    let clean = clean_game_title(game_title);
    if clean.is_empty() {
        return Ok(None);
    }
    let key = tgdb_key().ok_or(TgdbUnavailable)?;
    let url = reqwest::Url::parse_with_params(
        "https://api.thegamesdb.net/v1/Games/ByGameName",
        &[
            ("apikey", key.as_str()),
            ("fields", "platform,game_title"),
            ("filter[platform]", TGDB_PLATFORM_X360),
            ("name", clean.as_str()),
        ],
    )
    .map_err(|_| TgdbUnavailable)?;
    let json: serde_json::Value = client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .map_err(|_| TgdbUnavailable)?;
    Ok(json.pointer("/data/games/0/id").and_then(|v| v.as_i64()))
}

/// Pick the best fanart per game from a `Games/Images` response page: the
/// largest resolution, the earliest upload on ties. Adds to `best` as
/// (pixel count, URL).
fn collect_fanart(json: &serde_json::Value, best: &mut HashMap<i64, (u64, String)>) {
    let Some(base) = json.pointer("/data/base_url/original").and_then(|v| v.as_str()) else {
        return;
    };
    let Some(images) = json.pointer("/data/images").and_then(|v| v.as_object()) else {
        return;
    };
    for (game, list) in images {
        let Ok(game) = game.parse::<i64>() else { continue };
        for img in list.as_array().into_iter().flatten() {
            if img.get("type").and_then(|v| v.as_str()) != Some("fanart") {
                continue;
            }
            let Some(file) = img.get("filename").and_then(|v| v.as_str()) else { continue };
            let pixels = img
                .get("resolution")
                .and_then(|v| v.as_str())
                .and_then(|r| r.split_once('x'))
                .and_then(|(w, h)| Some(w.trim().parse::<u64>().ok()? * h.trim().parse::<u64>().ok()?))
                .unwrap_or(0);
            let url = format!("{base}{file}");
            match best.get(&game) {
                Some((p, _)) if *p >= pixels => {}
                _ => {
                    best.insert(game, (pixels, url));
                }
            }
        }
    }
}

/// Original-resolution fanart (HD game wallpaper) for TheGamesDB game ids,
/// one batched `Games/Images` request (plus its pages). Games without
/// fanart are absent from the map.
pub fn tgdb_fanart_urls(
    client: &reqwest::blocking::Client,
    ids: &[i64],
) -> Result<HashMap<i64, String>, TgdbUnavailable> {
    let mut best: HashMap<i64, (u64, String)> = HashMap::new();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let key = tgdb_key().ok_or(TgdbUnavailable)?;
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let mut next = Some(
        reqwest::Url::parse_with_params(
            "https://api.thegamesdb.net/v1/Games/Images",
            &[
                ("apikey", key.as_str()),
                ("games_id", list.as_str()),
                ("filter[type]", "fanart"),
            ],
        )
        .map_err(|_| TgdbUnavailable)?,
    );
    // Follow the response's own `pages.next` link (bounded).
    for _ in 0..10 {
        let Some(url) = next.take() else { break };
        let json: serde_json::Value = client
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|_| TgdbUnavailable)?;
        collect_fanart(&json, &mut best);
        next = json
            .pointer("/pages/next")
            .and_then(|v| v.as_str())
            .and_then(|u| reqwest::Url::parse(u).ok());
    }
    Ok(best.into_iter().map(|(id, (_, url))| (id, url)).collect())
}

/// Sidecar recording where a game's background came from: `tgdb-fanart`
/// (HD fanart, never replaced by the 720p marketplace art) or `none` (no
/// fanart on TheGamesDB; the marketplace background stays).
fn background_source_path(dir: &Path, title_id: &str) -> PathBuf {
    dir.join(format!("{}_background.src", title_id.to_lowercase()))
}

/// Whether a game already has its HD fanart background on disk.
pub fn has_hd_background(dir: &Path, title_id: &str) -> Option<PathBuf> {
    let src = background_source_path(dir, title_id);
    if std::fs::read(&src).ok().as_deref() != Some(b"tgdb-fanart") {
        return None;
    }
    let file = dir.join(format!("{}_background.jpg", title_id.to_lowercase()));
    file.exists().then_some(file)
}

/// Download a game's background from `url` (fanart or marketplace) and
/// record its source. An HD fanart already on disk is kept: a later refresh
/// never swaps it for the 720p marketplace image.
pub fn download_background(
    client: &reqwest::blocking::Client,
    url: &str,
    dir: &Path,
    title_id: &str,
) -> Option<PathBuf> {
    let fanart = url.starts_with("https://cdn.thegamesdb.net/");
    if let Some(existing) = has_hd_background(dir, title_id) {
        return Some(existing);
    }
    let dest = download_artwork(client, url, dir, title_id, "background")?;
    if fanart {
        std::fs::write(background_source_path(dir, title_id), b"tgdb-fanart").ok();
    }
    Some(dest)
}

/// Cover + background provider: contributes `cover_url` (original-resolution
/// boxart) and `background_url` (the largest HD fanart) from TheGamesDB and
/// nothing else, so title-id-anchored metadata stays with x360db. Being last
/// in the chain, its artwork wins over the marketplace art whenever a match
/// exists.
pub struct TheGamesDbProvider;

impl MetadataProvider for TheGamesDbProvider {
    fn name(&self) -> &str {
        "thegamesdb"
    }

    fn fetch(
        &self,
        client: &reqwest::blocking::Client,
        _title_id: &str,
        game_title: &str,
    ) -> Option<GameMetadata> {
        let id = tgdb_game_id(client, game_title).ok()??;
        let background_url = tgdb_fanart_urls(client, &[id]).ok().and_then(|mut m| m.remove(&id));
        Some(GameMetadata {
            cover_url: Some(format!(
                "https://cdn.thegamesdb.net/images/original/boxart/front/{id}-1.jpg"
            )),
            background_url,
            ..Default::default()
        })
    }
}

/// One-shot cover upgrade from TheGamesDB: for every game not yet sourced,
/// search TGDB (Xbox 360) and overwrite the cached cover with the
/// original-resolution boxart. A `.src` sidecar records the outcome so later
/// launches skip the query (rate-safe; no schema change). Returns the number
/// of upgraded covers.
pub fn tgdb_cover_upgrade(
    client: &reqwest::blocking::Client,
    dir: &Path,
    games: &[(String, Option<String>)], // (title_id, title)
) -> usize {
    let mut upgraded = 0;
    for (tid, title) in games {
        let stem = format!("{}_cover", tid.to_lowercase());
        let marker = dir.join(format!("{stem}.src"));
        // Re-fetch anything not already stored at native resolution: a plain
        // "tgdb" marker means the file went through the (removed) upscale pass.
        if matches!(
            std::fs::read(&marker).ok().as_deref(),
            Some(b"tgdb2") | Some(b"none")
        ) {
            continue;
        }
        let id = match title.as_deref().map(|t| tgdb_game_id(client, t)) {
            Some(Ok(id)) => id,
            // Offline / server error: leave unmarked so the next launch retries.
            Some(Err(TgdbUnavailable)) => break,
            None => None,
        };
        let url = id.map(|id| format!("https://cdn.thegamesdb.net/images/original/boxart/front/{id}-1.jpg"));
        match url {
            Some(url) if download_artwork(client, &url, dir, tid, "cover").is_some() => {
                std::fs::write(&marker, b"tgdb2").ok();
                upgraded += 1;
            }
            _ => {
                std::fs::write(&marker, b"none").ok();
            }
        }
    }
    upgraded
}

/// One-shot HD background upgrade for games already in the library: looks
/// up each game on TheGamesDB, fetches all their fanart lists in one batched
/// request and replaces the 720p marketplace background with the largest
/// fanart. The `<tid>_background.src` sidecar records the outcome, so this
/// runs once per game; offline failures leave games for the next launch.
/// Returns `(title_id, saved path)` for every upgraded background so the
/// caller can store the paths in the library database.
pub fn tgdb_background_upgrade(
    client: &reqwest::blocking::Client,
    dir: &Path,
    games: &[(String, Option<String>)], // (title_id, title)
) -> Vec<(String, PathBuf)> {
    let mut ids: Vec<(String, i64)> = Vec::new();
    for (tid, title) in games {
        let marker = background_source_path(dir, tid);
        if matches!(std::fs::read(&marker).ok().as_deref(), Some(b"tgdb-fanart") | Some(b"none")) {
            continue;
        }
        match title.as_deref().map(|t| tgdb_game_id(client, t)) {
            Some(Ok(Some(id))) => ids.push((tid.clone(), id)),
            Some(Err(TgdbUnavailable)) => return Vec::new(),
            _ => {
                std::fs::write(&marker, b"none").ok();
            }
        }
    }
    let mut upgraded = Vec::new();
    for chunk in ids.chunks(20) {
        let batch: Vec<i64> = chunk.iter().map(|(_, id)| *id).collect();
        let Ok(urls) = tgdb_fanart_urls(client, &batch) else {
            return upgraded;
        };
        for (tid, id) in chunk {
            let marker = background_source_path(dir, tid);
            let saved = urls
                .get(id)
                .and_then(|url| download_artwork(client, url, dir, tid, "background"));
            match saved {
                Some(path) => {
                    std::fs::write(&marker, b"tgdb-fanart").ok();
                    upgraded.push((tid.clone(), path));
                }
                None if urls.contains_key(id) => {} // download failed: retry next launch
                None => {
                    std::fs::write(&marker, b"none").ok();
                }
            }
        }
    }
    upgraded
}

pub fn default_providers() -> Vec<Box<dyn MetadataProvider>> {
    vec![
        Box::new(X360DbProvider::new()),
        Box::new(CompatibilityProvider::new()),
        Box::new(TheGamesDbProvider),
    ]
}

/// Shared HTTP client for metadata/artwork work (UA + generous timeout;
/// the servers are static file hosts, so one polite client suffices).
pub fn http_client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("Xenia360/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_bytes(img: &image::DynamicImage, q: u8) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let mut writer = &mut out as &mut dyn Write;
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, q);
        img.write_with_encoder(enc).unwrap();
        out
    }

    #[test]
    fn enhance_passes_covers_through_and_caps_backgrounds() {
        // Covers come from TheGamesDB at native resolution — untouched.
        let small = jpeg_bytes(&image::DynamicImage::new_rgb8(219, 300), 90);
        let (out, changed) = enhance_artwork_bytes(&small, "cover");
        assert!(!changed);
        assert_eq!(image::load_from_memory(&out).unwrap().width(), 219);

        // Backgrounds within budget — untouched.
        let bg = jpeg_bytes(&image::DynamicImage::new_rgb8(1280, 720), 90);
        let (out2, changed2) = enhance_artwork_bytes(&bg, "background");
        assert!(!changed2);
        assert_eq!(image::load_from_memory(&out2).unwrap().width(), 1280);

        // HD fanart (1920x1080) is kept at full resolution.
        let hd = jpeg_bytes(&image::DynamicImage::new_rgb8(1920, 1080), 90);
        let (out_hd, changed_hd) = enhance_artwork_bytes(&hd, "background");
        assert!(!changed_hd);
        assert_eq!(image::load_from_memory(&out_hd).unwrap().width(), 1920);

        // Larger than 4K — downscaled to the cap.
        let big = jpeg_bytes(&image::DynamicImage::new_rgb8(4000, 2250), 90);
        let (out3, changed3) = enhance_artwork_bytes(&big, "background");
        assert!(changed3);
        assert_eq!(image::load_from_memory(&out3).unwrap().width(), BG_MAX_W);
    }

    #[test]
    fn fanart_pick_prefers_largest_then_earliest() {
        // Shape of a real `Games/Images?filter[type]=fanart` response.
        let json = serde_json::json!({
            "code": 200,
            "data": {
                "count": 2,
                "base_url": { "original": "https://cdn.thegamesdb.net/images/original/" },
                "images": {
                    "910": [
                        { "id": 2181, "type": "fanart", "side": null, "filename": "fanart/910-1.jpg", "resolution": "1920x1080" },
                        { "id": 2182, "type": "fanart", "side": null, "filename": "fanart/910-2.jpg", "resolution": "1920x1080" },
                        { "id": 2190, "type": "fanart", "side": null, "filename": "fanart/910-9.jpg", "resolution": "1280x720" }
                    ],
                    "100324": [
                        { "id": 1, "type": "fanart", "side": null, "filename": "fanart/100324-1.jpg", "resolution": null },
                        { "id": 2, "type": "fanart", "side": null, "filename": "fanart/100324-2.jpg", "resolution": "3840x2160" }
                    ]
                }
            },
            "pages": { "previous": null, "current": "x", "next": null }
        });
        let mut best = HashMap::new();
        collect_fanart(&json, &mut best);
        assert_eq!(best[&910].1, "https://cdn.thegamesdb.net/images/original/fanart/910-1.jpg");
        assert_eq!(best[&100324].1, "https://cdn.thegamesdb.net/images/original/fanart/100324-2.jpg");
    }

    #[test]
    fn enhance_artwork_dir_is_marker_gated_and_idempotent() {
        let dir = std::env::temp_dir().join("xenia360-enhance-test");
        std::fs::create_dir_all(&dir).unwrap();
        let small = jpeg_bytes(&image::DynamicImage::new_rgb8(100, 140), 90);
        std::fs::write(dir.join("aaaa0001_cover.jpg"), &small).unwrap();
        std::fs::write(dir.join("aaaa0002_background.jpg"), &small).unwrap();
        std::fs::write(dir.join("notes.txt"), b"ignore me").unwrap();
        enhance_artwork_dir(&dir);
        // Both files are within budget → bytes untouched, markers written.
        assert_eq!(image::load_from_memory(
            &std::fs::read(dir.join("aaaa0001_cover.jpg")).unwrap(),
        ).unwrap().width(), 100);
        assert!(dir.join("aaaa0001_cover.sharp").exists());
        assert!(dir.join("aaaa0002_background.sharp").exists());
        // Second pass: markers present → nothing changes.
        let before = std::fs::read(dir.join("aaaa0001_cover.jpg")).unwrap();
        enhance_artwork_dir(&dir);
        assert_eq!(std::fs::read(dir.join("aaaa0001_cover.jpg")).unwrap(), before);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clean_game_title_strips_parentheticals() {
        assert_eq!(clean_game_title("Alan Wake (World) (En,Ja,Fr)"), "Alan Wake");
        assert_eq!(clean_game_title("Gears of War 2"), "Gears of War 2");
        assert_eq!(clean_game_title("  Halo (ARC)  "), "Halo");
    }

    /// Live check (needs XENIA360_TGDB_KEY): TheGamesDB search (Xbox 360 platform)
    /// resolves a title and the public CDN serves its original boxart.
    #[test]
    #[ignore]
    fn live_thegamesdb_search_and_boxart() {
        let client = super::http_client().expect("http client");
        let md = TheGamesDbProvider
            .fetch(&client, "4D530805", "Alan Wake (World) (En,Ja)")
            .expect("TGDB search for Alan Wake");
        let url = md.cover_url.expect("cover url");
        let resp = client.get(&url).send().expect("cover request").error_for_status().expect("cover status");
        let bytes = resp.bytes().expect("cover body");
        assert!(bytes.len() > 10_000, "boxart suspiciously small: {}", bytes.len());
        let img = image::load_from_memory(&bytes).expect("boxart decodes");
        assert!(img.width() >= 300, "boxart resolution low: {}", img.width());
        eprintln!("live: tgdb cover {url} {}x{}", img.width(), img.height());
    }

    #[test]
    fn merge_overlay_semantics() {
        let mut base = GameMetadata {
            title: Some("Halo".into()),
            developer: Some("Bungie".into()),
            ..Default::default()
        };
        base.merge(GameMetadata {
            title: Some("Halo: Combat Evolved".into()),
            genre: Some("Shooter".into()),
            ..Default::default()
        });
        assert_eq!(base.title.as_deref(), Some("Halo: Combat Evolved"));
        assert_eq!(base.developer.as_deref(), Some("Bungie")); // preserved
        assert_eq!(base.genre.as_deref(), Some("Shooter")); // added
    }

    #[test]
    fn marketplace_url_pattern() {
        assert_eq!(
            marketplace_url("4D53085B", "boxartlg.jpg"),
            "http://download.xbox.com/content/images/66acd000-77fe-1000-9115-d8024d53085b/1033/boxartlg.jpg"
        );
        // Case-insensitive title id.
        assert_eq!(
            marketplace_url("4d53085b", "tile.png"),
            marketplace_url("4D53085B", "tile.png")
        );
    }

    #[test]
    fn art_extension_detection() {
        assert_eq!(art_extension(Some("image/jpeg"), "x"), "jpg");
        assert_eq!(art_extension(Some("image/png"), "x"), "png");
        assert_eq!(art_extension(Some("IMAGE/PNG"), "x"), "png");
        assert_eq!(art_extension(None, "http://x/y.png"), "png");
        assert_eq!(art_extension(None, "http://x/y"), "jpg");
        assert_eq!(art_extension(Some("text/html"), "http://x/y.jpg"), "jpg");
    }

    #[test]
    fn x360db_info_deserialize() {
        // Shape verified against the live endpoint (trimmed for the test).
        let json = r#"{
            "id": "4D53085B",
            "title": {"full": " Halo Reach", "reduced": "Halo Reach"},
            "genre": ["Shooter"],
            "developer": "Bungie Studios",
            "publisher": "Microsoft Game Studios",
            "release_date": "2010-09-14",
            "description": {"full": "long…", "short": "short…"}
        }"#;
        let info: X360DbInfo = serde_json::from_str(json).unwrap();
        assert_eq!(info.title.full.as_deref(), Some(" Halo Reach"));
        assert_eq!(info.description.as_ref().unwrap().short.as_deref(), Some("short…"));
        // Provider-side trimming is what users see:
        assert_eq!(info.title.full.as_deref().unwrap().trim(), "Halo Reach");
    }

    #[test]
    fn canary_entry_deserialize() {
        let json = r#"[{"issue": 1270, "id": "58410A67", "title": "Dust", "updated": "2026-12-01T02:14:57Z", "state": "Unplayable", "labels": {"state": ["x"], "others": []}, "url": "https://…"}]"#;
        let entries: Vec<CanaryEntry> = serde_json::from_str(json).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "58410A67");
        assert_eq!(entries[0].state, "Unplayable");
    }

    // --- Live-network tests (excluded from `cargo test`; run with
    // `cargo test -- --ignored` on a machine with connectivity) -------------

    #[test]
    #[ignore]
    fn live_x360db_fetch() {
        let client = http_client().expect("client");
        let m = X360DbProvider::new()
            .fetch(&client, "4D53085B", "")
            .expect("Halo Reach should be in x360db");
        assert!(m.title.as_deref().unwrap().contains("Halo"));
        assert!(m.developer.is_some(), "developer expected");
        assert!(m.cover_url.is_some(), "cover url expected");
    }

    #[test]
    #[ignore]
    fn live_canary_compat_fetch() {
        let client = http_client().expect("client");
        let p = CompatibilityProvider::new();
        // "Dust: An Elysian Tail" — verified entry in canary.json.
        let m = p
            .fetch(&client, "58410A67", "")
            .expect("Dust should be in the compat report");
        assert!(!m.compatibility.unwrap().is_empty());
    }

    #[test]
    #[ignore]
    fn live_marketplace_art_download() {
        let client = http_client().expect("client");
        let dir = std::env::temp_dir().join("xenia360-live-art-test");
        let url = marketplace_url("4D53085B", "boxartlg.jpg");
        let p = download_artwork(&client, &url, &dir, "4D53085B", "cover")
            .expect("Reach box art should download");
        assert!(p.is_file());
        let meta = std::fs::metadata(&p).unwrap();
        assert!(meta.len() > 10_000, "box art should be a real image");
        std::fs::remove_file(&p).ok();
    }
}
