//! Worker-owned metadata snapshots. Never store tokens or resolved stream URLs.
use anyhow::{Context, Result, ensure};
use nyx_media_model::{ItemId, MediaItem, MediaKind, ServerId};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

fn kind_tag(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "movie",
        MediaKind::Series => "series",
        MediaKind::Season => "season",
        MediaKind::Episode => "episode",
        MediaKind::Collection => "collection",
    }
}

pub struct Cache {
    db: Connection,
}

/// When a library was last brought up to date, and what the server counted then.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncMarks {
    /// Unix seconds when the last sync of any kind began.
    pub synced_at: i64,
    /// Unix seconds when the last full sync began.
    pub full_at: i64,
    /// The server's title counts at the last sync, one per kind the provider lists.
    pub counts: Vec<u64>,
}

const LIBRARY_SYNC: &str = "CREATE TABLE IF NOT EXISTS library_sync (
    server TEXT NOT NULL, library TEXT NOT NULL, synced_at INTEGER NOT NULL,
    full_at INTEGER NOT NULL, counts TEXT NOT NULL, PRIMARY KEY(server, library));";

impl Cache {
    /// Open on a worker thread, not GTK's main thread.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        Self::from_connection(Connection::open(path)?)
    }

    fn from_connection(mut db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(version <= 5, "This cache needs a newer version of Theater");
        let _ = db.pragma_update(None, "synchronous", "NORMAL");
        if version == 5 {
            return Ok(Self { db });
        }
        // WAL must be set outside a transaction; ignore busy if another connection just set it.
        let _ = db.pragma_update(None, "journal_mode", "WAL");
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version < 4 {
            tx.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS media (
                    server TEXT NOT NULL, library TEXT NOT NULL, item TEXT NOT NULL,
                    metadata TEXT NOT NULL, kind TEXT NOT NULL DEFAULT '', PRIMARY KEY(server, library, item));
                CREATE TABLE IF NOT EXISTS artwork (
                    server TEXT NOT NULL, artwork_key TEXT NOT NULL, local_path TEXT NOT NULL,
                    accessed_at INTEGER NOT NULL, bytes INTEGER NOT NULL CHECK(bytes >= 0),
                    PRIMARY KEY(server, artwork_key));
                CREATE TABLE IF NOT EXISTS playback_watch (
                    server TEXT NOT NULL, library TEXT NOT NULL, item TEXT NOT NULL,
                    metadata TEXT NOT NULL, revision INTEGER NOT NULL,
                    PRIMARY KEY(server, item));
                CREATE TABLE IF NOT EXISTS library_snapshots (
                    server TEXT NOT NULL, library TEXT NOT NULL, revision INTEGER NOT NULL,
                    PRIMARY KEY(server, library));
                CREATE TABLE IF NOT EXISTS details (
                    server TEXT NOT NULL, item TEXT NOT NULL, metadata TEXT NOT NULL,
                    children TEXT NOT NULL, revision INTEGER NOT NULL,
                    PRIMARY KEY(server, item));
                CREATE TABLE IF NOT EXISTS item_snapshots (
                    server TEXT NOT NULL, item TEXT NOT NULL, revision INTEGER NOT NULL,
                    PRIMARY KEY(server, item));
                {LIBRARY_SYNC}"
            ))?;
        }
        if version < 5 {
            // Version 3/4 upgrades might lack the `kind` column or `idx_media_server_item`.
            let has_kind: bool = tx
                .prepare("PRAGMA table_info(media)")?
                .query_map([], |r| r.get::<_, String>(1))?
                .any(|c| c.as_deref() == Ok("kind"));
            if !has_kind {
                tx.execute_batch(
                    "ALTER TABLE media ADD COLUMN kind TEXT NOT NULL DEFAULT '';
                     UPDATE media SET kind = COALESCE(json_extract(metadata, '$.kind'), '');",
                )?;
            }
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_media_server_item ON media(server, item);
                 PRAGMA user_version=5;",
            )?;
        }
        tx.commit()?;
        Ok(Self { db })
    }

    /// Call only after fetching every page successfully. A failed refresh must
    /// leave the previous offline snapshot intact. This never touches media files.
    pub fn replace_library(&mut self, server: &ServerId, library: &str, items: &[MediaItem]) -> Result<()> {
        let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        self.replace_library_since(server, library, items, i64::try_from(started)?)
    }

    /// Retain progress recorded after this network snapshot began.
    pub fn replace_library_since(&mut self, server: &ServerId, library: &str, items: &[MediaItem], started: i64) -> Result<()> {
        self.replace_library_with_marks(server, library, items, started, None)
    }

    pub fn replace_library_with_marks(
        &mut self,
        server: &ServerId,
        library: &str,
        items: &[MediaItem],
        started: i64,
        marks: Option<&SyncMarks>,
    ) -> Result<()> {
        ensure!(
            items.iter().all(|i| &i.id.server == server && i.library_id == library),
            "Snapshot contains another server or library"
        );
        let key = serde_json::to_string(server)?;
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM media WHERE server=?1 AND library=?2", params![key, library])?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO media (server, library, item, metadata, kind) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for item in items {
                insert.execute(params![key, library, item.id.id, serde_json::to_string(item)?, kind_tag(item.kind)])?;
            }
        }
        tx.execute(
            "DELETE FROM playback_watch WHERE server=?1 AND library=?2 AND revision<=?3
            AND EXISTS(SELECT 1 FROM media m WHERE m.server=playback_watch.server AND m.item=playback_watch.item)",
            params![key, library, started],
        )?;
        tx.execute(
            "INSERT INTO library_snapshots VALUES (?1,?2,?3)
            ON CONFLICT(server,library) DO UPDATE SET revision=MAX(revision,excluded.revision)",
            params![key, library, started],
        )?;
        if let Some(marks) = marks {
            tx.execute(
                "INSERT INTO library_sync VALUES (?1,?2,?3,?4,?5) ON CONFLICT(server,library) DO UPDATE
                SET synced_at=excluded.synced_at, full_at=excluded.full_at, counts=excluded.counts",
                params![key, library, marks.synced_at, marks.full_at, serde_json::to_string(&marks.counts)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Upsert only changed titles (and optionally replace a library's collections)
    /// without rewriting unchanged rows in SQLite.
    pub fn patch_library_since(
        &mut self,
        server: &ServerId,
        library: &str,
        changed: &[MediaItem],
        collections: Option<&[MediaItem]>,
        started: i64,
    ) -> Result<()> {
        self.patch_library_with_marks(server, library, changed, collections, started, None)
    }

    pub fn patch_library_with_marks(
        &mut self,
        server: &ServerId,
        library: &str,
        changed: &[MediaItem],
        collections: Option<&[MediaItem]>,
        started: i64,
        marks: Option<&SyncMarks>,
    ) -> Result<()> {
        ensure!(
            changed.iter().chain(collections.into_iter().flatten()).all(|i| &i.id.server == server && i.library_id == library),
            "Snapshot contains another server or library"
        );
        let key = serde_json::to_string(server)?;
        let tx = self.db.transaction()?;
        if let Some(collections) = collections {
            tx.execute("DELETE FROM media WHERE server=?1 AND library=?2 AND kind='collection'", params![key, library])?;
            let mut upsert = tx.prepare_cached(
                "INSERT INTO media (server, library, item, metadata, kind) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(server, library, item) DO UPDATE SET metadata=excluded.metadata, kind=excluded.kind",
            )?;
            for item in collections {
                upsert.execute(params![key, library, item.id.id, serde_json::to_string(item)?, kind_tag(item.kind)])?;
            }
        }
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO media (server, library, item, metadata, kind) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(server, library, item) DO UPDATE SET metadata=excluded.metadata, kind=excluded.kind",
            )?;
            let mut clear_watch =
                tx.prepare_cached("DELETE FROM playback_watch WHERE server=?1 AND library=?2 AND item=?3 AND revision<=?4")?;
            for item in changed {
                upsert.execute(params![key, library, item.id.id, serde_json::to_string(item)?, kind_tag(item.kind)])?;
                // Only retire local watch overlays for items actually updated in this delta.
                clear_watch.execute(params![key, library, item.id.id, started])?;
            }
        }
        tx.execute(
            "INSERT INTO library_snapshots VALUES (?1,?2,?3)
             ON CONFLICT(server,library) DO UPDATE SET revision=MAX(revision,excluded.revision)",
            params![key, library, started],
        )?;
        if let Some(marks) = marks {
            tx.execute(
                "INSERT INTO library_sync VALUES (?1,?2,?3,?4,?5) ON CONFLICT(server,library) DO UPDATE
                SET synced_at=excluded.synced_at, full_at=excluded.full_at, counts=excluded.counts",
                params![key, library, marks.synced_at, marks.full_at, serde_json::to_string(&marks.counts)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn prune_libraries(&mut self, server: &ServerId, keep: &[&str]) -> Result<()> {
        let key = serde_json::to_string(server)?;
        let tx = self.db.transaction()?;
        let mut stmt = tx.prepare("SELECT DISTINCT library FROM media WHERE server=?1")?;
        let existing: Vec<String> = stmt.query_map([&key], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for lib in existing {
            if !keep.contains(&lib.as_str()) {
                tx.execute("DELETE FROM media WHERE server=?1 AND library=?2", params![key, lib])?;
                tx.execute("DELETE FROM library_snapshots WHERE server=?1 AND library=?2", params![key, lib])?;
                tx.execute("DELETE FROM library_sync WHERE server=?1 AND library=?2", params![key, lib])?;
                tx.execute("DELETE FROM playback_watch WHERE server=?1 AND library=?2", params![key, lib])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_server(&mut self, server: &ServerId) -> Result<()> {
        let key = serde_json::to_string(server)?;
        let tx = self.db.transaction()?;
        for table in ["media", "library_snapshots", "library_sync", "playback_watch", "details", "item_snapshots", "artwork"] {
            tx.execute(&format!("DELETE FROM {table} WHERE server=?1"), [&key])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Item IDs currently stored in a library snapshot (index-only scan, no JSON parsing).
    pub fn item_ids(&self, server: &ServerId, library: &str) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self.db.prepare("SELECT item FROM media WHERE server=?1 AND library=?2")?;
        let rows = stmt.query_map(params![serde_json::to_string(server)?, library], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    pub fn items(&self, server: &ServerId, library: &str) -> Result<Vec<MediaItem>> {
        let key = serde_json::to_string(server)?;
        let mut stmt = self.db.prepare(
            "SELECT COALESCE(w.metadata,m.metadata) FROM media m LEFT JOIN playback_watch w
            ON m.server=w.server AND m.item=w.item WHERE m.server=?1 AND m.library=?2
            UNION ALL SELECT w.metadata FROM playback_watch w WHERE w.server=?1 AND w.library=?2
            AND NOT EXISTS(SELECT 1 FROM media m WHERE m.server=w.server AND m.item=w.item)
            AND w.revision > COALESCE((SELECT s.revision FROM library_snapshots s WHERE s.server=w.server AND s.library=w.library), 0)",
        )?;
        let rows = stmt.query_map(params![key, library], |row| row.get::<_, String>(0))?;
        rows.map(|row| serde_json::from_str(&row?).context("Invalid cached metadata")).collect()
    }

    /// A library's titles as the last snapshot left them, without local playback.
    pub fn snapshot_items(&self, server: &ServerId, library: &str) -> Result<Vec<MediaItem>> {
        let mut stmt = self.db.prepare("SELECT metadata FROM media WHERE server=?1 AND library=?2")?;
        let rows = stmt.query_map(params![serde_json::to_string(server)?, library], |row| row.get::<_, String>(0))?;
        rows.map(|row| serde_json::from_str(&row?).context("Invalid cached metadata")).collect()
    }

    pub fn sync_marks(&self, server: &ServerId, library: &str) -> Result<Option<SyncMarks>> {
        let row: Option<(i64, i64, String)> = self
            .db
            .query_row(
                "SELECT synced_at, full_at, counts FROM library_sync WHERE server=?1 AND library=?2",
                params![serde_json::to_string(server)?, library],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(synced_at, full_at, counts)| SyncMarks {
            synced_at,
            full_at,
            counts: serde_json::from_str(&counts).unwrap_or_default(),
        }))
    }

    pub fn set_sync_marks(&self, server: &ServerId, library: &str, marks: &SyncMarks) -> Result<()> {
        self.db.execute(
            "INSERT INTO library_sync VALUES (?1,?2,?3,?4,?5) ON CONFLICT(server,library) DO UPDATE
            SET synced_at=excluded.synced_at, full_at=excluded.full_at, counts=excluded.counts",
            params![
                serde_json::to_string(server)?,
                library,
                marks.synced_at,
                marks.full_at,
                serde_json::to_string(&marks.counts)?
            ],
        )?;
        Ok(())
    }

    pub fn all_items(&self, server: &ServerId) -> Result<Vec<MediaItem>> {
        let mut stmt = self.db.prepare(
            "SELECT COALESCE(w.metadata,m.metadata) FROM media m LEFT JOIN playback_watch w
            ON m.server=w.server AND m.item=w.item WHERE m.server=?1
            UNION ALL SELECT w.metadata FROM playback_watch w WHERE w.server=?1
            AND NOT EXISTS(SELECT 1 FROM media m WHERE m.server=w.server AND m.item=w.item)
            AND w.revision > COALESCE((SELECT s.revision FROM library_snapshots s WHERE s.server=w.server AND s.library=w.library), 0)",
        )?;
        let rows = stmt.query_map([serde_json::to_string(server)?], |row| row.get::<_, String>(0))?;
        rows.map(|row| serde_json::from_str(&row?).context("Invalid cached metadata")).collect()
    }

    pub fn playback_since(&self, server: &ServerId, started: i64) -> Result<Vec<MediaItem>> {
        let mut stmt = self.db.prepare("SELECT metadata FROM playback_watch WHERE server=?1 AND revision>?2")?;
        let rows = stmt.query_map(params![serde_json::to_string(server)?, started], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Local playback state is an overlay, never a cross-provider write queue.
    /// Older worker completions cannot replace a newer session's progress.
    pub fn record_playback(&self, item: &MediaItem, revision: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO playback_watch SELECT ?1, ?2, ?3, ?4, ?5
            WHERE NOT EXISTS(SELECT 1 FROM library_snapshots s JOIN media m ON s.server=m.server AND s.library=m.library
                WHERE s.server=?1 AND s.library=?2 AND m.item=?3 AND s.revision>=?5)
            AND NOT EXISTS(SELECT 1 FROM item_snapshots WHERE server=?1 AND item=?3 AND revision>=?5)
            ON CONFLICT(server,item) DO UPDATE SET library=excluded.library,
            metadata=excluded.metadata, revision=excluded.revision
            WHERE excluded.revision>=playback_watch.revision",
            params![serde_json::to_string(&item.id.server)?, item.library_id, item.id.id, serde_json::to_string(item)?, revision],
        )?;
        Ok(())
    }

    /// Store only complete child snapshots, including successfully fetched empty lists.
    pub fn save_details(&mut self, item: &MediaItem, children: &[MediaItem], revision: i64) -> Result<()> {
        ensure!(children.iter().all(|child| child.id.server == item.id.server), "Children contain another server");
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO details VALUES (?1,?2,?3,?4,?5)
            ON CONFLICT(server,item) DO UPDATE SET metadata=excluded.metadata,
            children=excluded.children, revision=excluded.revision WHERE excluded.revision>=details.revision",
            params![
                serde_json::to_string(&item.id.server)?,
                item.id.id,
                serde_json::to_string(item)?,
                serde_json::to_string(children)?,
                revision
            ],
        )?;
        let server = serde_json::to_string(&item.id.server)?;
        let mut update_watch =
            tx.prepare_cached("UPDATE playback_watch SET metadata=?4, revision=?3 WHERE server=?1 AND item=?2 AND revision<=?3")?;
        let mut upsert_snap = tx.prepare_cached(
            "INSERT INTO item_snapshots VALUES (?1,?2,?3)
            ON CONFLICT(server,item) DO UPDATE SET revision=MAX(revision,excluded.revision)",
        )?;
        for media in std::iter::once(item).chain(children.iter()) {
            update_watch.execute(params![server, media.id.id, revision, serde_json::to_string(media)?])?;
            upsert_snap.execute(params![server, media.id.id, revision])?;
        }
        drop(update_watch);
        drop(upsert_snap);
        tx.commit()?;
        Ok(())
    }

    /// Read compact rating overlays in one pass, without loading child pages or watches.
    pub fn detail_ratings(&self) -> Result<Vec<MediaItem>> {
        let mut statement = self.db.prepare("SELECT metadata FROM details")?;
        let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let body = row?;
            if let Ok(item) = serde_json::from_str::<MediaItem>(&body)
                && !item.metadata.ratings.is_empty()
            {
                out.push(item);
            }
        }
        Ok(out)
    }
    pub fn details(&self, id: &ItemId) -> Result<Option<(MediaItem, Vec<MediaItem>)>> {
        let server = serde_json::to_string(&id.server)?;
        let row: Option<(String, String)> = self
            .db
            .query_row("SELECT metadata,children FROM details WHERE server=?1 AND item=?2", params![server, id.id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((metadata, children)) = row else { return Ok(None) };
        let mut item: MediaItem = serde_json::from_str(&metadata)?;
        let mut children: Vec<MediaItem> = serde_json::from_str(&children)?;
        let mut stmt = self.db.prepare_cached("SELECT metadata FROM playback_watch WHERE server=?1 AND item=?2")?;
        for media in std::iter::once(&mut item).chain(children.iter_mut()) {
            if let Some(body) = stmt.query_row(params![&server, &media.id.id], |r| r.get::<_, String>(0)).optional()?
                && let Ok(played) = serde_json::from_str::<MediaItem>(&body)
            {
                media.watch = played.watch;
            }
        }
        Ok(Some((item, children)))
    }

    /// Keys are provider-relative, credential-free artwork identifiers, not URLs.
    pub fn index_artwork(&self, server: &ServerId, key: &str, path: &Path, bytes: u64, accessed_at: i64) -> Result<()> {
        ensure!(!key.contains('?') && !key.contains("://"), "Artwork keys must not contain URLs or credentials");
        let bytes = i64::try_from(bytes)?;
        self.db.execute(
            "INSERT INTO artwork VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(server, artwork_key) DO UPDATE SET local_path=excluded.local_path,
            accessed_at=excluded.accessed_at, bytes=excluded.bytes",
            params![serde_json::to_string(server)?, key, path.to_string_lossy(), accessed_at, bytes],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyx_media_model::*;
    fn item(server: &ServerId, title: &str) -> MediaItem {
        MediaItem {
            id: ItemId { server: server.clone(), id: "1".into() },
            library_id: "movies".into(),
            kind: MediaKind::Movie,
            title: title.into(),
            tv: Default::default(),
            metadata: Default::default(),
            summary: String::new(),
            year: None,
            external_ids: ExternalIds::default(),
            parent: None,
            series: None,
            season_number: None,
            episode_number: None,
            duration_ms: None,
            added_at: None,
            poster: None,
            backdrop: None,
            versions: vec![],
            watch: WatchState::default(),
        }
    }
    #[test]
    fn details_keep_complete_children_separate_from_library_snapshots() -> Result<()> {
        let mut cache = Cache::from_connection(Connection::open_in_memory()?)?;
        let plex = ServerId { provider: ProviderKind::Plex, id: "server".into() };
        let jelly = ServerId { provider: ProviderKind::Jellyfin, id: "server".into() };
        let parent = item(&plex, "Series");
        let mut episode = item(&plex, "Episode");
        episode.id.id = "2".into();
        cache.save_details(&parent, &[episode.clone()], 10)?;
        cache.save_details(&parent, &[], 5)?;
        assert!(cache.details(&ItemId { server: jelly.clone(), id: parent.id.id.clone() })?.is_none());
        assert!(cache.save_details(&parent, &[item(&jelly, "Wrong server")], 20).is_err());
        cache.replace_library_since(&plex, "movies", std::slice::from_ref(&parent), 15)?;
        episode.watch.position_ms = 20_000;
        cache.record_playback(&episode, 20)?;
        cache.replace_library_since(&plex, "movies", std::slice::from_ref(&parent), 25)?;
        let (_, children) = cache.details(&parent.id)?.unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].watch.position_ms, 20_000);
        let mut fresh = episode.clone();
        fresh.watch.position_ms = 40_000;
        cache.save_details(&parent, &[fresh], 30)?;
        cache.record_playback(&episode, 20)?;
        assert_eq!(cache.details(&parent.id)?.unwrap().1[0].watch.position_ms, 40_000);
        cache.save_details(&parent, &[], 35)?;
        assert!(cache.details(&parent.id)?.unwrap().1.is_empty());
        Ok(())
    }
    #[test]
    fn sync_marks_round_trip_and_snapshots_skip_playback() -> Result<()> {
        let mut cache = Cache::from_connection(Connection::open_in_memory()?)?;
        let server = ServerId { provider: ProviderKind::Plex, id: "server".into() };
        assert_eq!(cache.sync_marks(&server, "movies")?, None);
        let marks = SyncMarks { synced_at: 20, full_at: 10, counts: vec![3, 4] };
        cache.set_sync_marks(&server, "movies", &marks)?;
        cache.set_sync_marks(&server, "movies", &marks)?;
        assert_eq!(cache.sync_marks(&server, "movies")?, Some(marks));
        let original = item(&server, "Movie");
        cache.replace_library_since(&server, "movies", std::slice::from_ref(&original), 5)?;
        let mut playing = original.clone();
        playing.watch.position_ms = 42_000;
        cache.record_playback(&playing, 20)?;
        assert_eq!(cache.snapshot_items(&server, "movies")?[0].watch.position_ms, 0);
        Ok(())
    }
    #[test]
    fn a_version_3_cache_gains_sync_marks() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("PRAGMA user_version=3;")?;
        let cache = Cache::from_connection(db)?;
        let server = ServerId { provider: ProviderKind::Plex, id: "server".into() };
        assert_eq!(cache.sync_marks(&server, "movies")?, None);
        Ok(())
    }
    #[test]
    fn playback_survives_inflight_snapshots_and_rejects_old_reports() -> Result<()> {
        let mut cache = Cache::from_connection(Connection::open_in_memory()?)?;
        let server = ServerId { provider: ProviderKind::Plex, id: "server".into() };
        let original = item(&server, "Movie");
        cache.replace_library_since(&server, "movies", std::slice::from_ref(&original), 5)?;
        let mut playing = original.clone();
        playing.watch.position_ms = 42_000;
        cache.record_playback(&playing, 20)?;
        cache.record_playback(&original, 10)?;
        cache.replace_library_since(&server, "movies", std::slice::from_ref(&original), 15)?;
        assert_eq!(cache.all_items(&server)?[0].watch.position_ms, 42_000);
        assert_eq!(cache.items(&server, "movies")?[0].watch.position_ms, 42_000);
        // A later authoritative snapshot retires the local overlay.
        cache.replace_library_since(&server, "movies", &[original], 25)?;
        cache.record_playback(&playing, 20)?;
        assert_eq!(cache.all_items(&server)?[0].watch.position_ms, 0);
        playing.id.id = "episode".into();
        cache.record_playback(&playing, 30)?;
        assert_eq!(cache.all_items(&server)?.len(), 2);
        Ok(())
    }
    #[test]
    fn isolates_servers_and_rolls_back_incomplete_snapshots() -> Result<()> {
        let mut cache = Cache::from_connection(Connection::open_in_memory()?)?;
        let plex = ServerId { provider: ProviderKind::Plex, id: "server".into() };
        let jelly = ServerId { provider: ProviderKind::Jellyfin, id: "server".into() };
        cache.replace_library(&plex, "movies", &[item(&plex, "Plex")])?;
        cache.replace_library(&jelly, "movies", &[item(&jelly, "Jellyfin")])?;
        // A duplicate key fails after the old records were deleted inside the transaction.
        assert!(cache.replace_library(&plex, "movies", &[item(&plex, "New"), item(&plex, "Duplicate")]).is_err());
        assert_eq!(cache.items(&plex, "movies")?[0].title, "Plex");
        assert_eq!(cache.items(&jelly, "movies")?[0].title, "Jellyfin");
        assert!(cache.replace_library(&plex, "movies", &[item(&jelly, "Wrong server")]).is_err());
        assert_eq!(Reconciliation::default(), Reconciliation::Disabled);
        Ok(())
    }
    #[test]
    fn patch_preserves_unchanged_watch_and_deletes_are_not_zombies() -> Result<()> {
        let mut cache = Cache::from_connection(Connection::open_in_memory()?)?;
        let server = ServerId { provider: ProviderKind::Plex, id: "server".into() };
        let mut a = item(&server, "Movie A");
        a.id.id = "a".into();
        let mut b = item(&server, "Movie B");
        b.id.id = "b".into();
        cache.replace_library_since(&server, "movies", &[a.clone(), b.clone()], 5)?;
        let mut b_prog = b.clone();
        b_prog.watch.position_ms = 55_000;
        cache.record_playback(&b_prog, 10)?;
        // Patching only A must keep B's local watch overlay.
        a.title = "Movie A2".into();
        cache.patch_library_since(&server, "movies", &[a.clone()], None, 15)?;
        let items = cache.items(&server, "movies")?;
        assert_eq!(items.iter().find(|i| i.id.id == "b").unwrap().watch.position_ms, 55_000);
        // Full replace without B must NOT resurrect B as a zombie.
        cache.replace_library_since(&server, "movies", &[a], 20)?;
        assert_eq!(cache.items(&server, "movies")?.len(), 1);
        assert_eq!(cache.all_items(&server)?.len(), 1);
        cache.prune_libraries(&server, &[])?;
        assert!(cache.all_items(&server)?.is_empty());
        Ok(())
    }
}
