//! SQLite persistence: game records, favorites, playtime, artwork paths,
//! settings. Everything is cached locally so the dashboard browses offline.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};

use super::metadata::GameMetadata;
use super::scanner::FoundGame;

/// One row of the `games` table.
// Several fields (publisher, description, release_date, background_path…) are
// not rendered yet but are part of the schema and used by later milestones.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct GameRow {
    pub id: i64,
    pub path: String,
    pub format: String,
    pub title_id: Option<String>,
    pub title: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub genre: Option<String>,
    pub description: Option<String>,
    pub release_date: Option<String>,
    pub compatibility: Option<String>,
    pub favorite: bool,
    pub playtime_seconds: i64,
    pub last_played_at: Option<i64>,
    pub cover_path: Option<String>,
    pub background_path: Option<String>,
    /// Per-game emulator overrides (JSON, see `emulator::config::GameOverrides`).
    pub overrides: Option<String>,
    /// Module hashes Xenia reported the last time it ran this game (the
    /// title's executable and any modules it loaded). Xenia applies a patch
    /// file only when its `hash` matches one of these. Empty until the
    /// dashboard has launched the game once.
    pub module_hashes: Vec<u64>,
}

pub struct Cache {
    conn: Connection,
}

#[allow(dead_code)] // open_in_memory / add_playtime: used by tests + later milestones
impl Cache {
    /// Open (creating if needed) the database at `path` and run migrations.
    pub fn open(path: &Path) -> rusqlite::Result<Cache> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )?;
        Self::migrate(&conn)?;
        Ok(Cache { conn })
    }

    /// In-memory database, for tests.
    pub fn open_in_memory() -> rusqlite::Result<Cache> {
        let conn = Connection::open_in_memory()?;
        Self::migrate(&conn)?;
        Ok(Cache { conn })
    }

    fn migrate(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS games (
                id INTEGER PRIMARY KEY,
                path TEXT NOT NULL UNIQUE,
                format TEXT NOT NULL,
                title_id TEXT,
                title TEXT,
                developer TEXT,
                publisher TEXT,
                genre TEXT,
                description TEXT,
                release_date TEXT,
                compatibility TEXT,
                favorite INTEGER NOT NULL DEFAULT 0,
                playtime_seconds INTEGER NOT NULL DEFAULT 0,
                last_played_at INTEGER,
                cover_path TEXT,
                background_path TEXT,
                metadata_updated_at INTEGER,
                archived INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_games_title_id ON games(title_id);
            CREATE INDEX IF NOT EXISTS idx_games_last_played ON games(last_played_at);
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
        )?;
        // Keep existing dashboard databases compatible with both additions.
        let columns = {
            let mut stmt = conn.prepare("PRAGMA table_info(games)")?;
            stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !columns.iter().any(|column| column == "overrides") {
            conn.execute_batch("ALTER TABLE games ADD COLUMN overrides TEXT")?;
        }
        if !columns.iter().any(|column| column == "archived") {
            conn.execute_batch("ALTER TABLE games ADD COLUMN archived INTEGER NOT NULL DEFAULT 0")?;
        }
        if !columns.iter().any(|column| column == "module_hashes") {
            conn.execute_batch("ALTER TABLE games ADD COLUMN module_hashes TEXT")?;
        }
        Ok(())
    }

    /// Insert newly discovered games (matched by path), preserving user data
    /// (favorites, playtime, metadata) of existing rows. Returns the ids.
    pub fn upsert_discovered(&self, found: &[FoundGame]) -> rusqlite::Result<Vec<i64>> {
        let mut ids = Vec::with_capacity(found.len());
        for g in found {
            let id = self
                .conn
                .query_row(
                    "INSERT INTO games (path, format, title_id, title)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(path) DO UPDATE SET
                        format = excluded.format,
                        title_id = COALESCE(games.title_id, excluded.title_id),
                        archived = 0
                     RETURNING id",
                    (
                        g.launch_path.to_string_lossy().as_ref(),
                        g.format.as_str(),
                        g.title_id.as_deref(),
                        // Seed the display title from the folder/file name hint;
                        // metadata fetching overrides this later.
                        g.name_hint.as_str(),
                    ),
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0);
            // An indie game's package describes it; online details win.
            if let Some(indie) = &g.indie {
                self.conn.execute(
                    "UPDATE games SET description = COALESCE(description, ?2), publisher = COALESCE(publisher, ?3)
                     WHERE id = ?1",
                    (id, indie.description.as_deref(), indie.publisher.as_deref()),
                )?;
            }
            ids.push(id);
        }
        Ok(ids)
    }

    /// All games, alphabetically by title (fallback: path).
    pub fn list_games(&self) -> rusqlite::Result<Vec<GameRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, format, title_id, title, developer, publisher, genre,
                    description, release_date, compatibility, favorite,
                    playtime_seconds, last_played_at, cover_path, background_path,
                    overrides, module_hashes
             FROM games
             WHERE archived = 0
             ORDER BY COALESCE(title, path) COLLATE NOCASE",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(GameRow {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    format: row.get(2)?,
                    title_id: row.get(3)?,
                    title: row.get(4)?,
                    developer: row.get(5)?,
                    publisher: row.get(6)?,
                    genre: row.get(7)?,
                    description: row.get(8)?,
                    release_date: row.get(9)?,
                    compatibility: row.get(10)?,
                    favorite: row.get::<_, i64>(11)? != 0,
                    playtime_seconds: row.get(12)?,
                    last_played_at: row.get(13)?,
                    cover_path: row.get(14)?,
                    background_path: row.get(15)?,
                    overrides: row.get(16)?,
                    module_hashes: row
                        .get::<_, Option<String>>(17)?
                        .unwrap_or_default()
                        .split_whitespace()
                        .filter_map(|hash| u64::from_str_radix(hash, 16).ok())
                        .collect(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Only reconcile fully scanned folders. Archive absent entries so their
    /// history and settings return if the same path is discovered again.
    pub fn reconcile_scan(
        &self,
        found: &[FoundGame],
        complete_roots: &[PathBuf],
    ) -> rusqlite::Result<()> {
        let transaction = self.conn.unchecked_transaction()?;
        self.upsert_discovered(found)?;
        if !complete_roots.is_empty() {
            let discovered: HashSet<_> = found
                .iter()
                .map(|game| game.launch_path.to_string_lossy())
                .collect();
            let mut listed = transaction.prepare("SELECT id, path FROM games WHERE archived = 0")?;
            let listed = listed
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut archive = transaction.prepare("UPDATE games SET archived = 1 WHERE id = ?1")?;
            for (id, path) in listed {
                if !discovered.contains(path.as_str())
                    && complete_roots.iter().any(|root| Path::new(&path).starts_with(root))
                {
                    archive.execute([id])?;
                }
            }
        }
        transaction.commit()
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE games SET favorite = ?2 WHERE id = ?1",
            rusqlite::params![id, favorite as i64],
        )?;
        Ok(())
    }

    /// Record that a game was launched; starts playtime accounting.
    pub fn record_launch(&self, id: i64, now_unix: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE games SET last_played_at = ?2 WHERE id = ?1",
            rusqlite::params![id, now_unix],
        )?;
        Ok(())
    }

    /// Add elapsed seconds of playtime.
    pub fn add_playtime(&self, id: i64, seconds: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE games SET playtime_seconds = playtime_seconds + ?2 WHERE id = ?1",
            rusqlite::params![id, seconds.max(0)],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()
    }

    /// Write fetched metadata for a game. Existing non-NULL values are
    /// preserved when the new payload has `None` (COALESCE), so partial
    /// provider results never clobber earlier ones. `now_unix` stamps
    /// `metadata_updated_at` (drives the staleness check in
    /// [`games_needing_metadata`](Self::games_needing_metadata)).
    pub fn update_metadata(&self, id: i64, m: &GameMetadata, now_unix: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE games SET
                 title = COALESCE(?2, title),
                 developer = COALESCE(?3, developer),
                 publisher = COALESCE(?4, publisher),
                 genre = COALESCE(?5, genre),
                 description = COALESCE(?6, description),
                 release_date = COALESCE(?7, release_date),
                 compatibility = COALESCE(?8, compatibility),
                 metadata_updated_at = ?9
             WHERE id = ?1",
            rusqlite::params![
                id,
                m.title,
                m.developer,
                m.publisher,
                m.genre,
                m.description,
                m.release_date,
                m.compatibility,
                now_unix,
            ],
        )?;
        Ok(())
    }

    /// Record artwork file paths (absolute, inside the artwork cache dir).
    /// `None` leaves the existing path untouched — callers only pass `Some`
    /// when a download succeeded.
    pub fn set_artwork(
        &self,
        id: i64,
        cover: Option<&str>,
        background: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE games SET
                 cover_path = COALESCE(?2, cover_path),
                 background_path = COALESCE(?3, background_path)
             WHERE id = ?1",
            rusqlite::params![id, cover, background],
        )?;
        Ok(())
    }

    /// Replace the full paths (games, covers, backgrounds) `change` answers
    /// for; the rest stay.
    pub fn rewrite_paths(&self, change: impl Fn(&str) -> Option<String>) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for column in ["path", "cover_path", "background_path"] {
            let rows = tx
                .prepare(&format!("SELECT id, {column} FROM games WHERE {column} IS NOT NULL"))?
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, path) in rows {
                if let Some(path) = change(&path) {
                    // A game path is unique: one already listed there wins.
                    tx.execute(&format!("UPDATE OR IGNORE games SET {column} = ?2 WHERE id = ?1"), (id, path))?;
                }
            }
        }
        tx.commit()
    }

    /// Persist per-game emulator overrides (JSON blob from
    /// `emulator::config::GameOverrides::to_json`).
    pub fn set_overrides(&self, id: i64, json: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE games SET overrides = ?2 WHERE id = ?1",
            rusqlite::params![id, json],
        )?;
        Ok(())
    }

    /// Replace the module hashes Xenia reported for a game (see
    /// [`GameRow::module_hashes`]). Stored as space-separated 16-digit hex.
    pub fn set_module_hashes(&self, id: i64, hashes: &[u64]) -> rusqlite::Result<()> {
        let text = hashes.iter().map(|hash| format!("{hash:016X}")).collect::<Vec<_>>().join(" ");
        self.conn.execute(
            "UPDATE games SET module_hashes = ?2 WHERE id = ?1",
            rusqlite::params![id, text],
        )?;
        Ok(())
    }

    /// Games with a Title ID whose metadata is missing or older than
    /// `cutoff_unix` (unix seconds). `cutoff_unix = now - max_age` — pass 0
    /// to select every game that was never fetched.
    pub fn games_needing_metadata(&self, cutoff_unix: i64) -> rusqlite::Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title_id FROM games
             WHERE archived = 0 AND title_id IS NOT NULL
               AND (metadata_updated_at IS NULL OR metadata_updated_at < ?1)",
        )?;
        let rows = stmt
            .query_map([cutoff_unix], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::scanner::GameFormat;
    use std::path::PathBuf;

    fn found(path: &str, title_id: Option<&str>, hint: &str) -> FoundGame {
        FoundGame {
            launch_path: PathBuf::from(path),
            format: GameFormat::Extracted,
            title_id: title_id.map(|s| s.to_string()),
            name_hint: hint.to_string(),
            indie: None,
        }
    }

    #[test]
    fn module_hashes_round_trip() {
        let cache = Cache::open_in_memory().unwrap();
        let id = cache.upsert_discovered(&[found("/g/a.iso", Some("4D53082D"), "A")]).unwrap()[0];
        assert!(cache.list_games().unwrap()[0].module_hashes.is_empty());
        cache.set_module_hashes(id, &[0xBDB9_7753_374D_520A, 0x0000_0000_0000_00FF]).unwrap();
        assert_eq!(cache.list_games().unwrap()[0].module_hashes, [0xBDB9_7753_374D_520A, 0xFF]);
        cache.set_module_hashes(id, &[0x6254_7A00_5C04_20D2]).unwrap();
        assert_eq!(cache.list_games().unwrap()[0].module_hashes, [0x6254_7A00_5C04_20D2]);
    }

    #[test]
    fn upsert_preserves_user_data_and_is_idempotent() {
        let cache = Cache::open_in_memory().unwrap();
        cache
            .upsert_discovered(&[found("/games/halo3/default.xex", Some("415308A2"), "Halo 3")])
            .unwrap();
        // User favorites it and plays it.
        let games = cache.list_games().unwrap();
        let id = games[0].id;
        cache.set_favorite(id, true).unwrap();
        cache.record_launch(id, 1_700_000_000).unwrap();
        cache.add_playtime(id, 3600).unwrap();

        // Rescan discovers the same path again — data must survive.
        cache
            .upsert_discovered(&[found("/games/halo3/default.xex", Some("415308A2"), "Halo 3")])
            .unwrap();
        let games = cache.list_games().unwrap();
        assert_eq!(games.len(), 1);
        assert!(games[0].favorite);
        assert_eq!(games[0].playtime_seconds, 3600);
        assert_eq!(games[0].last_played_at, Some(1_700_000_000));
    }

    #[test]
    fn rescan_archives_only_under_complete_roots_and_restores_history() {
        let cache = Cache::open_in_memory().unwrap();
        let a = found("/games/a/default.xex", None, "A");
        let b = found("/games/b/default.xex", None, "B");
        let offline = found("/external/c/default.xex", None, "C");
        cache
            .upsert_discovered(&[a.clone(), b.clone(), offline])
            .unwrap();
        let before = cache.list_games().unwrap();
        cache.set_favorite(before[1].id, true).unwrap();
        cache.add_playtime(before[1].id, 120).unwrap();
        cache.set_overrides(before[1].id, r#"{"vsync":false}"#).unwrap();
        cache.set_favorite(before[2].id, true).unwrap();

        cache.reconcile_scan(&[a.clone()], &[PathBuf::from("/games")]).unwrap();
        let after = cache.list_games().unwrap();
        assert_eq!(after.iter().map(|game| game.id).collect::<Vec<_>>(), [before[0].id, before[2].id]);
        assert!(after[1].favorite);

        cache.reconcile_scan(&[a, b], &[PathBuf::from("/games")]).unwrap();
        let restored = cache.list_games().unwrap();
        assert_eq!(restored[1].id, before[1].id);
        assert!(restored[1].favorite);
        assert_eq!(restored[1].playtime_seconds, 120);
        assert_eq!(restored[1].overrides.as_deref(), Some(r#"{"vsync":false}"#));
    }

    #[test]
    fn settings_roundtrip() {
        let cache = Cache::open_in_memory().unwrap();
        assert_eq!(cache.get_setting("k").unwrap(), None);
        cache.set_setting("k", "v").unwrap();
        assert_eq!(cache.get_setting("k").unwrap().as_deref(), Some("v"));
        cache.set_setting("k", "v2").unwrap();
        assert_eq!(cache.get_setting("k").unwrap().as_deref(), Some("v2"));
    }

    fn meta(title: Option<&str>, dev: Option<&str>, compat: Option<&str>) -> GameMetadata {
        GameMetadata {
            title: title.map(|s| s.to_string()),
            developer: dev.map(|s| s.to_string()),
            compatibility: compat.map(|s| s.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn update_metadata_writes_and_coalesces() {
        let cache = Cache::open_in_memory().unwrap();
        cache
            .upsert_discovered(&[found("/games/halo3/default.xex", Some("415308A2"), "Halo 3")])
            .unwrap();
        let id = cache.list_games().unwrap()[0].id;

        // First write: everything.
        cache
            .update_metadata(id, &meta(Some("Halo 3"), Some("Bungie"), Some("Playable")), 1000)
            .unwrap();
        // Second write: partial payload must NOT clobber existing values.
        cache
            .update_metadata(id, &meta(None, None, Some("Gameplay")), 2000)
            .unwrap();

        let g = &cache.list_games().unwrap()[0];
        assert_eq!(g.title.as_deref(), Some("Halo 3"));
        assert_eq!(g.developer.as_deref(), Some("Bungie"));
        assert_eq!(g.compatibility.as_deref(), Some("Gameplay")); // updated
    }

    #[test]
    fn set_artwork_leaves_missing_untouched() {
        let cache = Cache::open_in_memory().unwrap();
        cache
            .upsert_discovered(&[found("/games/a/default.xex", Some("415308A2"), "A")])
            .unwrap();
        let id = cache.list_games().unwrap()[0].id;
        cache.set_artwork(id, Some("/art/a_cover.jpg"), None).unwrap();
        let g = &cache.list_games().unwrap()[0];
        assert_eq!(g.cover_path.as_deref(), Some("/art/a_cover.jpg"));
        assert_eq!(g.background_path, None);
        // A later cover-only update keeps the old background slot empty.
        cache.set_artwork(id, Some("/art/a_cover2.jpg"), None).unwrap();
        assert_eq!(
            cache.list_games().unwrap()[0].cover_path.as_deref(),
            Some("/art/a_cover2.jpg")
        );
    }

    #[test]
    fn overrides_roundtrip_and_migration() {
        let cache = Cache::open_in_memory().unwrap();
        cache
            .upsert_discovered(&[found("/games/a/default.xex", Some("415308A2"), "A")])
            .unwrap();
        let id = cache.list_games().unwrap()[0].id;
        // Fresh rows have no overrides.
        assert_eq!(cache.list_games().unwrap()[0].overrides, None);

        cache.set_overrides(id, r#"{"fullscreen":true}"#).unwrap();
        let row = cache.list_games().unwrap().remove(0);
        assert_eq!(row.overrides.as_deref(), Some(r#"{"fullscreen":true}"#));

        // Re-opening the same database file must not re-run the ALTER and
        // must preserve data (migration idempotence).
        let dir = std::env::temp_dir().join("xenia360-cache-migrate-test");
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("test.db");
        let _ = std::fs::remove_file(&db);
        {
            let c = Cache::open(&db).unwrap();
            c.upsert_discovered(&[found("/g/default.xex", Some("4D53085B"), "G")])
                .unwrap();
            let gid = c.list_games().unwrap()[0].id;
            c.set_overrides(gid, r#"{"vsync":false}"#).unwrap();
        }
        {
            // Second open exercises the "column already exists" path.
            let c = Cache::open(&db).unwrap();
            let row = c.list_games().unwrap().remove(0);
            assert_eq!(row.overrides.as_deref(), Some(r#"{"vsync":false}"#));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn games_needing_metadata_selection() {
        let cache = Cache::open_in_memory().unwrap();
        cache
            .upsert_discovered(&[
                found("/games/a/default.xex", Some("415308A2"), "A"), // never fetched
                found("/games/b/default.xex", Some("4D53085B"), "B"), // stale
                found("/games/c/default.xex", None, "C"),             // no title id → skip
            ])
            .unwrap();
        let games = cache.list_games().unwrap();
        cache
            .update_metadata(games[1].id, &meta(None, None, None), 500)
            .unwrap(); // stamped, but old

        let needing = cache.games_needing_metadata(1000).unwrap();
        let ids: Vec<i64> = needing.iter().map(|(id, _)| *id).collect();
        assert!(ids.contains(&games[0].id), "never-fetched must be selected");
        assert!(ids.contains(&games[1].id), "stale must be selected");
        assert!(!ids.contains(&games[2].id), "no title id must be skipped");

        // A fresh timestamp (>= cutoff) removes the game from the pending set.
        cache
            .update_metadata(games[1].id, &meta(None, None, None), 2000)
            .unwrap();
        let needing = cache.games_needing_metadata(1000).unwrap();
        assert!(needing.iter().all(|(id, _)| *id != games[1].id));
    }
}
