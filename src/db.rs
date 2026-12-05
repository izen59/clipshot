use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::search;

const VECTOR_BYTES: i64 = (crate::infer::EMBED_DIM * std::mem::size_of::<f32>()) as i64;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id         INTEGER PRIMARY KEY,
    ts         INTEGER NOT NULL,
    source_app TEXT,
    kind       TEXT NOT NULL CHECK (kind IN ('text', 'image')),
    text       TEXT,
    thumb      BLOB,
    path       TEXT,
    sha256     TEXT NOT NULL UNIQUE,
    pinned     INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS items_ts_idx ON items (ts DESC);
CREATE INDEX IF NOT EXISTS items_pinned_ts_idx ON items (pinned DESC, ts DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    text,
    content='items',
    content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TABLE IF NOT EXISTS vectors (
    item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    vec     BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS captions (
    item_id        INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    text           TEXT NOT NULL,
    model          TEXT NOT NULL,
    prompt_version INTEGER NOT NULL,
    created_at     INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS captions_fts USING fts5(
    text,
    content='captions',
    content_rowid='item_id',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TABLE IF NOT EXISTS caption_vectors (
    item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    vec     BLOB NOT NULL
);

CREATE TRIGGER IF NOT EXISTS captions_ai AFTER INSERT ON captions BEGIN
    INSERT INTO captions_fts (rowid, text) VALUES (new.item_id, new.text);
END;

CREATE TRIGGER IF NOT EXISTS captions_ad AFTER DELETE ON captions BEGIN
    INSERT INTO captions_fts (captions_fts, rowid, text) VALUES ('delete', old.item_id, old.text);
END;

CREATE TRIGGER IF NOT EXISTS captions_au AFTER UPDATE OF text ON captions BEGIN
    INSERT INTO captions_fts (captions_fts, rowid, text) VALUES ('delete', old.item_id, old.text);
    INSERT INTO captions_fts (rowid, text) VALUES (new.item_id, new.text);
END;

CREATE TRIGGER IF NOT EXISTS items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts (rowid, text) VALUES (new.id, new.text);
END;

CREATE TRIGGER IF NOT EXISTS items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts (items_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;

CREATE TRIGGER IF NOT EXISTS items_au AFTER UPDATE OF text ON items BEGIN
    INSERT INTO items_fts (items_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO items_fts (rowid, text) VALUES (new.id, new.text);
END;

"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: i64,
    pub ts: i64,
    pub source_app: Option<String>,
    pub kind: String,
    pub text: Option<String>,
    pub thumb: Option<Vec<u8>>,
    pub path: Option<String>,
    pub pinned: bool,
    /// True when a semantic-search vector exists for this row.
    pub embedded: bool,
    /// True when an image has a generated search description.
    pub described: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRow {
    pub id: i64,
    pub path: Option<String>,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbStats {
    pub items: i64,
    pub text_items: i64,
    pub image_items: i64,
    pub pinned: i64,
    pub vectors: i64,
    pub missing_vectors: i64,
    pub captions: i64,
    pub missing_captions: i64,
}

#[derive(Debug, Clone)]
pub struct ReindexItem {
    pub id: i64,
    pub kind: String,
    pub text: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ItemDetails {
    pub id: i64,
    pub ts: i64,
    pub source_app: Option<String>,
    pub kind: String,
    pub pinned: bool,
    pub sha256: String,
    pub path: Option<String>,
    pub thumb_bytes: usize,
    pub text_chars: usize,
    pub text_bytes: usize,
    pub vector_dims: Option<usize>,
    pub caption: Option<String>,
    pub caption_model: Option<String>,
    pub caption_prompt_version: Option<i64>,
    pub caption_created_at: Option<i64>,
    pub caption_vector_dims: Option<usize>,
    /// OCR text for image rows. `None` for text rows or images with no OCR.
    pub ocr_text: Option<String>,
}

impl Item {
    /// Text returned by the outward `Search` D-Bus method. Image rows stay
    /// `[image]` on the wire; the manager window uses [`Self::row_text`].
    pub fn display_text(&self) -> String {
        if self.kind == "image" {
            return "[image]".to_owned();
        }
        self.text.clone().unwrap_or_else(|| "[empty]".to_owned())
    }

    /// Text shown in the manager's history row. Image rows use their stored
    /// OCR text when available, falling back to `[image]`.
    pub fn row_text(&self) -> String {
        if self.kind != "image" {
            return self.display_text();
        }
        self.text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "[image]".to_owned())
    }
}

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating database directory {}", parent.display()))?;
        }

        let conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;

        #[cfg(unix)]
        {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }

        Self::from_connection(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        // WAL is ignored for in-memory databases; it must not become a fatal error.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)
            .context("migrating database schema")?;

        let has_path: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('items') WHERE name = 'path'",
            [],
            |row| row.get(0),
        )?;
        if has_path == 0 {
            conn.execute("ALTER TABLE items ADD COLUMN path TEXT", [])?;
        }
        conn.pragma_update(None, "user_version", 3)?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Local wall-clock time as `YYYY-MM-DDTHH:MM:SS`, used for screenshot
    /// filenames. SQLite supplies the platform's local-time conversion, so the
    /// name matches the user's clock without adding a date crate.
    pub fn local_timestamp(&self) -> Option<String> {
        let conn = self.conn.lock().ok()?;
        conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')",
            [],
            |row| row.get(0),
        )
        .ok()
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("database mutex poisoned"))
    }

    pub fn insert_text(&self, text: &str, source_app: Option<&str>) -> Result<(i64, bool)> {
        let hash = sha256_hex(text.as_bytes());
        self.upsert(now_ms(), source_app, "text", Some(text), None, None, &hash)
    }

    pub fn insert_image(
        &self,
        sha256: &str,
        thumb: Option<&[u8]>,
        text: Option<&str>,
        source_app: Option<&str>,
        path: Option<&str>,
    ) -> Result<(i64, bool)> {
        self.upsert(now_ms(), source_app, "image", text, thumb, path, sha256)
    }

    #[allow(clippy::too_many_arguments)]
    fn upsert(
        &self,
        ts: i64,
        source_app: Option<&str>,
        kind: &str,
        text: Option<&str>,
        thumb: Option<&[u8]>,
        path: Option<&str>,
        sha256: &str,
    ) -> Result<(i64, bool)> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;

        tx.execute(
            "INSERT OR IGNORE INTO items (ts, source_app, kind, text, thumb, path, sha256)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![ts, source_app, kind, text, thumb, path, sha256],
        )?;
        let inserted = tx.changes() == 1;

        let id: i64 = tx.query_row(
            "SELECT id FROM items WHERE sha256 = ?1",
            params![sha256],
            |row| row.get(0),
        )?;

        if !inserted {
            // Refreshing a duplicate should repair stale metadata (an old
            // Pictures path, missing OCR text or a missing thumbnail) but never
            // erase a stored value.
            tx.execute(
                "UPDATE items
                 SET ts = ?1, source_app = COALESCE(?2, source_app),
                     path = COALESCE(?3, path),
                     text = COALESCE(?4, text),
                     thumb = COALESCE(?5, thumb)
                 WHERE id = ?6",
                params![ts, source_app, path, text, thumb, id],
            )?;
        }

        tx.commit()?;
        Ok((id, inserted))
    }

    pub fn recent(&self, limit: u32) -> Result<Vec<Item>> {
        self.recent_filtered(limit, None, false)
    }

    /// Recent rows, optionally restricted to one kind or to pinned rows only.
    pub fn recent_filtered(
        &self,
        limit: u32,
        kind: Option<&str>,
        pinned_only: bool,
    ) -> Result<Vec<Item>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, ts, source_app, kind, text, pinned, thumb, path,
                    EXISTS(SELECT 1 FROM vectors v
                           WHERE v.item_id = items.id AND length(v.vec) = ?4) AS embedded,
                    EXISTS(SELECT 1 FROM captions c
                           WHERE c.item_id = items.id) AS described
             FROM items
             WHERE (?1 IS NULL OR kind = ?1)
               AND (?2 = 0 OR pinned = 1)
             ORDER BY pinned DESC, ts DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![kind, i64::from(pinned_only), limit, VECTOR_BYTES],
            row_to_item,
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn search_fts(&self, query: &str, limit: u32) -> Result<Vec<Item>> {
        self.search_fts_filtered(query, limit, None, false)
    }

    /// FTS search with the same optional kind/pinned restriction as the history list.
    pub fn search_fts_filtered(
        &self,
        query: &str,
        limit: u32,
        kind: Option<&str>,
        pinned_only: bool,
    ) -> Result<Vec<Item>> {
        let Some(query) = search::fts_query(query) else {
            return self.recent_filtered(limit, kind, pinned_only);
        };

        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT i.id, i.ts, i.source_app, i.kind, i.text, i.pinned, i.thumb, i.path,
                    EXISTS(SELECT 1 FROM vectors v
                           WHERE v.item_id = i.id AND length(v.vec) = ?5) AS embedded,
                    EXISTS(SELECT 1 FROM captions c
                           WHERE c.item_id = i.id) AS described
             FROM items_fts
             JOIN items i ON i.id = items_fts.rowid
             WHERE items_fts MATCH ?1
               AND (?2 IS NULL OR i.kind = ?2)
               AND (?3 = 0 OR i.pinned = 1)
             ORDER BY bm25(items_fts), i.pinned DESC, i.ts DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![query, kind, i64::from(pinned_only), limit, VECTOR_BYTES],
            row_to_item,
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        self.set_pinned_many(&[id], pinned)
    }

    pub fn set_pinned_many(&self, ids: &[i64], pinned: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("UPDATE items SET pinned = ?1 WHERE id = ?2")?;
            for id in ids {
                stmt.execute(params![i64::from(pinned), id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete one row and its FTS/vector children. Returns the stored image path
    /// so the caller can remove a manager-owned copy (never a Pictures file).
    pub fn forget(&self, id: i64) -> Result<Option<String>> {
        Ok(self.forget_many(&[id])?.into_iter().next())
    }

    /// Delete several rows atomically, returning the stored image paths.
    pub fn forget_many(&self, ids: &[i64]) -> Result<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let mut paths = Vec::new();
        {
            let mut select = tx.prepare("SELECT path FROM items WHERE id = ?1")?;
            let mut delete_caption = tx.prepare("DELETE FROM captions WHERE item_id = ?1")?;
            let mut delete = tx.prepare("DELETE FROM items WHERE id = ?1")?;
            for id in ids {
                if let Some(path) = select
                    .query_row(params![id], |row| row.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten()
                {
                    paths.push(path);
                }
                delete_caption.execute(params![id])?;
                delete.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(paths)
    }

    /// Oldest-first image rows for retention pruning.
    pub fn image_rows(&self) -> Result<Vec<ImageRow>> {
        let conn = self.connection()?;
        let mut stmt = conn
            .prepare("SELECT id, path, pinned FROM items WHERE kind = 'image' ORDER BY ts ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(ImageRow {
                id: row.get(0)?,
                path: row.get(1)?,
                pinned: row.get::<_, i64>(2)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn count(&self) -> Result<i64> {
        let conn = self.connection()?;
        Ok(conn.query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))?)
    }

    pub fn stats(&self) -> Result<DbStats> {
        let expected = VECTOR_BYTES;
        let conn = self.connection()?;
        let items = conn.query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))?;
        let text_items = conn.query_row(
            "SELECT COUNT(*) FROM items WHERE kind = 'text'",
            [],
            |row| row.get(0),
        )?;
        let image_items = conn.query_row(
            "SELECT COUNT(*) FROM items WHERE kind = 'image'",
            [],
            |row| row.get(0),
        )?;
        let pinned = conn.query_row("SELECT COUNT(*) FROM items WHERE pinned = 1", [], |row| {
            row.get(0)
        })?;
        let vectors = conn.query_row(
            "SELECT COUNT(*) FROM vectors WHERE length(vec) = ?1",
            params![expected],
            |row| row.get(0),
        )?;
        let missing_vectors = conn.query_row(
            "SELECT COUNT(*) FROM items i
             LEFT JOIN vectors v ON v.item_id = i.id
             WHERE v.item_id IS NULL OR length(v.vec) != ?1",
            params![expected],
            |row| row.get(0),
        )?;
        let captions = conn.query_row("SELECT COUNT(*) FROM captions", [], |row| row.get(0))?;
        let missing_captions = conn.query_row(
            "SELECT COUNT(*) FROM items i
             LEFT JOIN captions c ON c.item_id = i.id
             WHERE i.kind = 'image' AND c.item_id IS NULL",
            [],
            |row| row.get(0),
        )?;

        Ok(DbStats {
            items,
            text_items,
            image_items,
            pinned,
            vectors,
            missing_vectors,
            captions,
            missing_captions,
        })
    }

    pub fn quick_check(&self) -> Result<Vec<String>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare("PRAGMA quick_check")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn foreign_key_issue_count(&self) -> Result<i64> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
        let mut rows = stmt.query([])?;
        let mut count = 0i64;
        while rows.next()?.is_some() {
            count += 1;
        }
        Ok(count)
    }

    pub fn bad_vector_count(&self) -> Result<i64> {
        let expected = VECTOR_BYTES;
        let conn = self.connection()?;
        Ok(conn.query_row(
            "SELECT
                (SELECT COUNT(*) FROM vectors WHERE length(vec) != ?1)
              + (SELECT COUNT(*) FROM caption_vectors WHERE length(vec) != ?1)",
            params![expected],
            |row| row.get(0),
        )?)
    }

    pub fn optimize(&self) -> Result<()> {
        let conn = self.connection()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM; PRAGMA optimize;")?;
        Ok(())
    }

    pub fn rebuild_fts(&self) -> Result<()> {
        let conn = self.connection()?;
        conn.execute("INSERT INTO items_fts(items_fts) VALUES('rebuild')", [])?;
        conn.execute(
            "INSERT INTO captions_fts(captions_fts) VALUES('rebuild')",
            [],
        )?;
        Ok(())
    }

    /// Rows without a valid vector (missing or wrong length), oldest first.
    /// Includes image rows so a reindex can recover their visual vectors
    /// instead of only the OCR-text fallback.
    pub fn missing_vector_items(&self, limit: u32) -> Result<Vec<ReindexItem>> {
        self.missing_vector_items_after(limit, 0)
    }

    /// Like [`Self::missing_vector_items`], but only rows with `id > after_id`.
    /// Callers use the last returned id as a cursor so a failed row cannot hide
    /// newer rows behind the batch limit.
    pub fn missing_vector_items_after(
        &self,
        limit: u32,
        after_id: i64,
    ) -> Result<Vec<ReindexItem>> {
        let expected = VECTOR_BYTES;
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT i.id, i.kind, i.text, i.path
             FROM items i
             LEFT JOIN vectors v ON v.item_id = i.id
             WHERE (v.item_id IS NULL OR length(v.vec) != ?2)
               AND i.id > ?3
             ORDER BY i.id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64, expected, after_id], |row| {
            Ok(ReindexItem {
                id: row.get(0)?,
                kind: row.get(1)?,
                text: row.get(2)?,
                path: row.get(3)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn set_vector(&self, id: i64, vector: &[f32]) -> Result<()> {
        let bytes = encode_vector(vector);
        let conn = self.connection()?;
        conn.execute(
            "INSERT INTO vectors (item_id, vec) VALUES (?1, ?2)
             ON CONFLICT(item_id) DO UPDATE SET vec = excluded.vec",
            params![id, bytes],
        )?;
        Ok(())
    }

    pub fn set_caption(&self, id: i64, text: &str, model: &str, prompt_version: i64) -> Result<()> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO captions (item_id, text, model, prompt_version, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(item_id) DO UPDATE SET
                 text = excluded.text,
                 model = excluded.model,
                 prompt_version = excluded.prompt_version,
                 created_at = excluded.created_at",
            params![id, text, model, prompt_version, now_ms()],
        )?;
        // A vector belongs to one text. Drop the old one so a failed or
        // interrupted re-embedding cannot leave a vector for stale text.
        tx.execute(
            "DELETE FROM caption_vectors WHERE item_id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Store a caption vector only while the caption row still has `text`.
    /// Clearing descriptions, regenerating a caption, or another process
    /// changing the text can otherwise leave a searchable vector for old text.
    pub fn set_caption_vector(&self, id: i64, text: &str, vector: &[f32]) -> Result<bool> {
        let bytes = encode_vector(vector);
        let conn = self.connection()?;
        let changed = conn.execute(
            "INSERT INTO caption_vectors (item_id, vec)
             SELECT ?1, ?3
             WHERE EXISTS (SELECT 1 FROM captions WHERE item_id = ?1 AND text = ?2)
             ON CONFLICT(item_id) DO UPDATE SET vec = excluded.vec",
            params![id, text, bytes],
        )?;
        Ok(changed == 1)
    }

    /// Remove a caption only if it still matches `text`. This keeps a stale
    /// in-flight result from deleting a newer description written by another
    /// process.
    pub fn remove_caption_if(&self, id: i64, text: &str) -> Result<bool> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let changed = tx.execute(
            "DELETE FROM captions WHERE item_id = ?1 AND text = ?2",
            params![id, text],
        )?;
        if changed == 1 {
            tx.execute(
                "DELETE FROM caption_vectors WHERE item_id = ?1",
                params![id],
            )?;
        }
        tx.commit()?;
        Ok(changed == 1)
    }

    pub fn caption_text(&self, id: i64) -> Result<Option<String>> {
        let conn = self.connection()?;
        Ok(conn
            .query_row(
                "SELECT text FROM captions WHERE item_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Whether a caption for this item already matches the current prompt
    /// version. Used to avoid duplicate work when the background worker and a
    /// Settings batch race for the same image.
    pub fn caption_is_current(&self, id: i64, prompt_version: i64) -> Result<bool> {
        let conn = self.connection()?;
        Ok(conn
            .query_row(
                "SELECT 1 FROM captions WHERE item_id = ?1 AND prompt_version = ?2",
                params![id, prompt_version],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Remove every generated caption and caption vector. OCR text and item
    /// vectors are untouched.
    pub fn clear_captions(&self) -> Result<usize> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM captions", [], |row| row.get(0))?;
        tx.execute("DELETE FROM captions", [])?;
        tx.execute("DELETE FROM caption_vectors", [])?;
        tx.commit()?;
        Ok(count as usize)
    }

    /// Image rows that still need a caption for the current prompt version.
    /// `sparse` only selects images whose OCR text is missing or very short,
    /// which is where descriptions add the most search value.
    pub fn images_missing_caption(
        &self,
        limit: u32,
        sparse: bool,
        prompt_version: i64,
    ) -> Result<Vec<ReindexItem>> {
        self.images_missing_caption_after(limit, sparse, prompt_version, 0)
    }

    /// Cursor form of [`Self::images_missing_caption`]. The worker and one-shot
    /// batch use the last id so a failed image cannot starve every newer image
    /// behind the batch limit.
    pub fn images_missing_caption_after(
        &self,
        limit: u32,
        sparse: bool,
        prompt_version: i64,
        after_id: i64,
    ) -> Result<Vec<ReindexItem>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT i.id, i.kind, i.text, i.path
             FROM items i
             LEFT JOIN captions c ON c.item_id = i.id
             WHERE i.kind = 'image'
               AND (c.item_id IS NULL OR c.prompt_version != ?3)
               AND (?2 = 0 OR i.text IS NULL OR length(trim(i.text)) < 80)
               AND i.id > ?4
             ORDER BY i.id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(
            params![limit as i64, i64::from(sparse), prompt_version, after_id],
            |row| {
                Ok(ReindexItem {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    text: row.get(2)?,
                    path: row.get(3)?,
                })
            },
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Number of images the current caption policy would process.
    pub fn images_missing_caption_count(&self, sparse: bool, prompt_version: i64) -> Result<i64> {
        let conn = self.connection()?;
        Ok(conn.query_row(
            "SELECT COUNT(*)
             FROM items i
             LEFT JOIN captions c ON c.item_id = i.id
             WHERE i.kind = 'image'
               AND (c.item_id IS NULL OR c.prompt_version != ?2)
               AND (?1 = 0 OR i.text IS NULL OR length(trim(i.text)) < 80)",
            params![i64::from(sparse), prompt_version],
            |row| row.get(0),
        )?)
    }

    /// FTS ranking over generated captions. Returns item ids best-first.
    pub fn search_captions_filtered(
        &self,
        query: &str,
        limit: u32,
        kind: Option<&str>,
        pinned_only: bool,
    ) -> Result<Vec<i64>> {
        let Some(query) = search::fts_query(query) else {
            return Ok(Vec::new());
        };

        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT c.item_id
             FROM captions_fts
             JOIN captions c ON c.item_id = captions_fts.rowid
             JOIN items i ON i.id = c.item_id
             WHERE captions_fts MATCH ?1
               AND (?2 IS NULL OR i.kind = ?2)
               AND (?3 = 0 OR i.pinned = 1)
             ORDER BY bm25(captions_fts), i.pinned DESC, i.ts DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![query, kind, i64::from(pinned_only), limit], |row| {
            row.get(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn caption_vector_search_filtered(
        &self,
        query: &[f32],
        limit: u32,
        kind: Option<&str>,
        pinned_only: bool,
    ) -> Result<Vec<i64>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT cv.item_id, cv.vec
             FROM caption_vectors cv
             JOIN items i ON i.id = cv.item_id
             WHERE (?1 IS NULL OR i.kind = ?1)
               AND (?2 = 0 OR i.pinned = 1)",
        )?;
        let rows = stmt.query_map(params![kind, i64::from(pinned_only)], |row| {
            let id: i64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            Ok((id, bytes))
        })?;

        Ok(rank_vector_rows(rows, query, limit)?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    pub fn bad_caption_vector_count(&self) -> Result<i64> {
        let conn = self.connection()?;
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM caption_vectors WHERE length(vec) != ?1",
            params![VECTOR_BYTES],
            |row| row.get(0),
        )?)
    }

    /// Captions whose vector is missing or has the wrong length, oldest id
    /// first. Used by the Settings reindex in addition to item vectors.
    pub fn caption_vector_candidates(
        &self,
        limit: u32,
        after_id: i64,
    ) -> Result<Vec<(i64, String)>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT c.item_id, c.text
             FROM captions c
             LEFT JOIN caption_vectors cv ON cv.item_id = c.item_id
             WHERE (cv.item_id IS NULL OR length(cv.vec) != ?2)
               AND c.item_id > ?3
             ORDER BY c.item_id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64, VECTOR_BYTES, after_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn caption_vector_missing_count(&self) -> Result<i64> {
        let conn = self.connection()?;
        Ok(conn.query_row(
            "SELECT COUNT(*)
             FROM captions c
             LEFT JOIN caption_vectors cv ON cv.item_id = c.item_id
             WHERE cv.item_id IS NULL OR length(cv.vec) != ?1",
            params![VECTOR_BYTES],
            |row| row.get(0),
        )?)
    }

    /// Brute-force cosine ranking over stored vectors. Vectors are written
    /// normalized, so the dot product is the cosine. Streams rows; never loads
    /// the whole table into memory.
    pub fn vector_search(&self, query: &[f32], limit: u32) -> Result<Vec<(i64, f32)>> {
        self.vector_search_filtered(query, limit, None, false)
    }

    pub fn vector_search_filtered(
        &self,
        query: &[f32],
        limit: u32,
        kind: Option<&str>,
        pinned_only: bool,
    ) -> Result<Vec<(i64, f32)>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT v.item_id, v.vec
             FROM vectors v
             JOIN items i ON i.id = v.item_id
             WHERE (?1 IS NULL OR i.kind = ?1)
               AND (?2 = 0 OR i.pinned = 1)",
        )?;
        let rows = stmt.query_map(params![kind, i64::from(pinned_only)], |row| {
            let id: i64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            Ok((id, bytes))
        })?;

        rank_vector_rows(rows, query, limit)
    }

    pub fn items_by_ids(&self, ids: &[i64]) -> Result<Vec<Item>> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, ts, source_app, kind, text, pinned, thumb, path,
                    EXISTS(SELECT 1 FROM vectors v
                           WHERE v.item_id = items.id AND length(v.vec) = ?2) AS embedded,
                    EXISTS(SELECT 1 FROM captions c
                           WHERE c.item_id = items.id) AS described
             FROM items WHERE id = ?1",
        )?;
        let mut items = Vec::with_capacity(ids.len());

        for id in ids {
            if let Some(item) = stmt
                .query_row(params![id, VECTOR_BYTES], row_to_item)
                .optional()?
            {
                items.push(item);
            }
        }

        Ok(items)
    }

    pub fn item_details(&self, id: i64) -> Result<Option<ItemDetails>> {
        let conn = self.connection()?;
        Ok(conn
            .query_row(
                "SELECT i.id, i.ts, i.source_app, i.kind, i.pinned, i.sha256, i.path,
                        coalesce(length(i.thumb), 0),
                        coalesce(length(i.text), 0),
                        coalesce(length(cast(i.text AS BLOB)), 0),
                        length(v.vec) / 4,
                        c.text, c.model, c.prompt_version, c.created_at,
                        length(cv.vec) / 4,
                        CASE WHEN i.kind = 'image' THEN i.text ELSE NULL END
                 FROM items i
                 LEFT JOIN vectors v
                        ON v.item_id = i.id AND length(v.vec) = ?2
                 LEFT JOIN captions c ON c.item_id = i.id
                 LEFT JOIN caption_vectors cv
                        ON cv.item_id = i.id AND length(cv.vec) = ?2
                 WHERE i.id = ?1",
                params![id, VECTOR_BYTES],
                |row| {
                    Ok(ItemDetails {
                        id: row.get(0)?,
                        ts: row.get(1)?,
                        source_app: row.get(2)?,
                        kind: row.get(3)?,
                        pinned: row.get::<_, i64>(4)? != 0,
                        sha256: row.get(5)?,
                        path: row.get(6)?,
                        thumb_bytes: row.get::<_, i64>(7)?.max(0) as usize,
                        text_chars: row.get::<_, i64>(8)?.max(0) as usize,
                        text_bytes: row.get::<_, i64>(9)?.max(0) as usize,
                        vector_dims: row
                            .get::<_, Option<i64>>(10)?
                            .map(|dims| dims.max(0) as usize),
                        caption: row.get(11)?,
                        caption_model: row.get(12)?,
                        caption_prompt_version: row.get(13)?,
                        caption_created_at: row.get(14)?,
                        caption_vector_dims: row
                            .get::<_, Option<i64>>(15)?
                            .map(|dims| dims.max(0) as usize),
                        ocr_text: row.get(16)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn has_vector(&self, id: i64) -> Result<bool> {
        let conn = self.connection()?;
        Ok(conn
            .query_row(
                "SELECT 1 FROM vectors WHERE item_id = ?1 AND length(vec) = ?2",
                params![id, VECTOR_BYTES],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn item_exists(&self, id: i64) -> Result<bool> {
        let conn = self.connection()?;
        Ok(conn
            .query_row("SELECT 1 FROM items WHERE id = ?1", params![id], |_| Ok(()))
            .optional()?
            .is_some())
    }
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        ts: row.get(1)?,
        source_app: row.get(2)?,
        kind: row.get(3)?,
        text: row.get(4)?,
        pinned: row.get::<_, i64>(5)? != 0,
        thumb: row.get(6)?,
        path: row.get(7)?,
        embedded: row.get::<_, i64>(8)? != 0,
        described: row.get::<_, i64>(9)? != 0,
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn encode_vector(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Score streamed `(item_id, little_endian_f32_blob)` rows against a query and
/// return the best `limit` ids. Vectors are L2-normalized before storage, so the
/// dot product is the cosine similarity. Rows with the wrong length are ignored.
fn rank_vector_rows(
    rows: impl Iterator<Item = rusqlite::Result<(i64, Vec<u8>)>>,
    query: &[f32],
    limit: u32,
) -> Result<Vec<(i64, f32)>> {
    let expected = std::mem::size_of_val(query);
    let mut scored = Vec::new();

    for row in rows {
        let (id, bytes) = row?;
        if bytes.len() != expected {
            continue;
        }
        let mut score = 0.0f32;
        for (chunk, value) in bytes.chunks_exact(4).zip(query) {
            let stored = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            score += stored * value;
        }
        scored.push((id, score));
    }

    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit as usize);
    Ok(scored)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_timestamp_is_iso_seconds() {
        let db = Db::open_in_memory().unwrap();
        let stamp = db.local_timestamp().unwrap();
        assert_eq!(stamp.len(), 19, "{stamp}");
        for (index, byte) in stamp.bytes().enumerate() {
            match index {
                4 | 7 => assert_eq!(byte, b'-', "{stamp}"),
                10 => assert_eq!(byte, b'T', "{stamp}"),
                13 | 16 => assert_eq!(byte, b':', "{stamp}"),
                _ => assert!(byte.is_ascii_digit(), "{stamp}"),
            }
        }
    }

    #[test]
    fn forget_many_deletes_rows_and_returns_paths() {
        let db = Db::open_in_memory().unwrap();
        let (image, _) = db
            .insert_image(
                "batch",
                Some(b"thumb"),
                Some("batch image text"),
                None,
                Some("/tmp/batch.png"),
            )
            .unwrap();
        db.set_vector(image, &[0.1, 0.2]).unwrap();
        let (text, _) = db.insert_text("batch text", None).unwrap();
        let paths = db.forget_many(&[image, text, 999]).unwrap();

        assert_eq!(paths, vec!["/tmp/batch.png".to_owned()]);
        assert_eq!(db.count().unwrap(), 0);
        assert!(db.items_by_ids(&[image, text]).unwrap().is_empty());
        assert!(db.search_fts("batch", 10).unwrap().is_empty());
        assert!(!db.has_vector(image).unwrap());
    }

    #[test]
    fn pins_and_unpins_many() {
        let db = Db::open_in_memory().unwrap();
        let (first, _) = db.insert_text("first", None).unwrap();
        let (second, _) = db.insert_text("second", None).unwrap();

        db.set_pinned_many(&[first, second], true).unwrap();
        assert!(db.recent(10).unwrap().iter().all(|item| item.pinned));

        db.set_pinned_many(&[first, second], false).unwrap();
        assert!(db.recent(10).unwrap().iter().all(|item| !item.pinned));
    }

    #[test]
    fn stats_and_health_checks_report_database_state() {
        let db = Db::open_in_memory().unwrap();
        let (text, _) = db.insert_text("alpha", None).unwrap();
        db.insert_text("beta", None).unwrap();
        db.insert_image("stats", Some(b"thumb"), None, None, Some("/tmp/stats.png"))
            .unwrap();
        db.set_pinned(text, true).unwrap();
        let vector = vec![0.1f32; crate::infer::EMBED_DIM];
        db.set_vector(text, &vector).unwrap();

        let stats = db.stats().unwrap();
        assert_eq!(stats.items, 3);
        assert_eq!(stats.text_items, 2);
        assert_eq!(stats.image_items, 1);
        assert_eq!(stats.pinned, 1);
        assert_eq!(stats.vectors, 1);
        assert_eq!(stats.missing_vectors, 2);
        assert_eq!(stats.captions, 0);
        assert_eq!(stats.missing_captions, 1);

        assert_eq!(db.quick_check().unwrap(), vec!["ok".to_owned()]);
        assert_eq!(db.foreign_key_issue_count().unwrap(), 0);
        assert_eq!(db.bad_vector_count().unwrap(), 0);
    }

    #[test]
    fn malformed_vectors_are_reindex_candidates() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db.insert_text("malformed", None).unwrap();
        db.set_vector(id, &[1.0, 0.0]).unwrap();

        let stats = db.stats().unwrap();
        assert_eq!(stats.vectors, 0);
        assert_eq!(stats.missing_vectors, 1);
        assert_eq!(db.bad_vector_count().unwrap(), 1);
        assert!(!db.has_vector(id).unwrap());

        let pending = db.missing_vector_items(10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, id);
    }

    #[test]
    fn missing_vector_items_include_images() {
        let db = Db::open_in_memory().unwrap();
        let (text, _) = db.insert_text("already indexed", None).unwrap();
        let vector = vec![1.0f32; crate::infer::EMBED_DIM];
        db.set_vector(text, &vector).unwrap();
        let (image, _) = db
            .insert_image(
                "missing",
                Some(b"thumb"),
                None,
                None,
                Some("/tmp/missing.png"),
            )
            .unwrap();

        let pending = db.missing_vector_items(10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, image);
        assert_eq!(pending[0].kind, "image");
        assert_eq!(pending[0].path.as_deref(), Some("/tmp/missing.png"));
    }

    #[test]
    fn optimize_and_rebuild_keep_search_working() {
        let db = Db::open_in_memory().unwrap();
        db.insert_text("optimize me", None).unwrap();
        db.optimize().unwrap();
        db.rebuild_fts().unwrap();

        assert_eq!(db.search_fts("optimize", 10).unwrap().len(), 1);
        assert_eq!(db.quick_check().unwrap(), vec!["ok".to_owned()]);
    }

    #[test]
    fn inserts_and_dedupes_text() {
        let db = Db::open_in_memory().unwrap();
        let (id1, new1) = db.insert_text("hello world", Some("app")).unwrap();
        let (id2, new2) = db.insert_text("hello world", Some("other")).unwrap();

        assert!(new1);
        assert!(!new2);
        assert_eq!(id1, id2);
        assert_eq!(db.count().unwrap(), 1);
        assert_eq!(
            db.recent(10).unwrap()[0].source_app.as_deref(),
            Some("other")
        );
    }

    #[test]
    fn recent_is_newest_first() {
        let db = Db::open_in_memory().unwrap();
        db.insert_text("first", None).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        db.insert_text("second", None).unwrap();

        let items = db.recent(10).unwrap();
        assert_eq!(items[0].text.as_deref(), Some("second"));
        assert_eq!(items[1].text.as_deref(), Some("first"));
    }

    #[test]
    fn recent_filters_by_kind_and_pinned() {
        let db = Db::open_in_memory().unwrap();
        let (text_id, _) = db.insert_text("plain text", None).unwrap();
        let (image_id, _) = db
            .insert_image("hash", Some(b"thumb"), None, None, Some("/tmp/x.png"))
            .unwrap();
        db.set_pinned(image_id, true).unwrap();

        let images = db.recent_filtered(10, Some("image"), false).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].id, image_id);

        let texts = db.recent_filtered(10, Some("text"), false).unwrap();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].id, text_id);

        let pinned = db.recent_filtered(10, None, true).unwrap();
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].id, image_id);
    }

    #[test]
    fn fts_filters_by_kind() {
        let db = Db::open_in_memory().unwrap();
        db.insert_text("alpha text", None).unwrap();
        let (image_id, _) = db
            .insert_image(
                "hash",
                Some(b"thumb"),
                Some("alpha image"),
                None,
                Some("/tmp/x.png"),
            )
            .unwrap();

        let images = db
            .search_fts_filtered("alpha", 10, Some("image"), false)
            .unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].id, image_id);

        let texts = db
            .search_fts_filtered("alpha", 10, Some("text"), false)
            .unwrap();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text.as_deref(), Some("alpha text"));
    }

    #[test]
    fn searches_fts_with_prefixes() {
        let db = Db::open_in_memory().unwrap();
        db.insert_text("the quick brown fox", None).unwrap();
        db.insert_text("unrelated entry", None).unwrap();

        assert_eq!(
            db.search_fts("quick", 10).unwrap()[0].text.as_deref(),
            Some("the quick brown fox")
        );
        assert_eq!(db.search_fts("qui", 10).unwrap().len(), 1);
        assert_eq!(db.search_fts("", 10).unwrap().len(), 2);
    }

    #[test]
    fn forget_removes_fts_and_vectors() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db.insert_text("forget me", None).unwrap();
        db.set_vector(id, &[0.1, 0.2]).unwrap();
        assert_eq!(db.count().unwrap(), 1);
        db.forget(id).unwrap();
        assert_eq!(db.count().unwrap(), 0);
        assert!(db.search_fts("forget", 10).unwrap().is_empty());
    }

    #[test]
    fn pin_orders_first() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db.insert_text("pinned", None).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        db.insert_text("newer", None).unwrap();
        db.set_pinned(id, true).unwrap();
        assert_eq!(db.recent(10).unwrap()[0].text.as_deref(), Some("pinned"));
    }

    #[test]
    fn images_dedupe_by_hash() {
        let db = Db::open_in_memory().unwrap();
        let (id1, new1) = db
            .insert_image(
                "abc",
                Some(b"thumb"),
                Some("text"),
                None,
                Some("/tmp/x.png"),
            )
            .unwrap();
        let (id2, new2) = db
            .insert_image(
                "abc",
                Some(b"thumb"),
                Some("text"),
                None,
                Some("/tmp/x.png"),
            )
            .unwrap();
        assert!(new1);
        assert!(!new2);
        assert_eq!(id1, id2);
        assert_eq!(db.count().unwrap(), 1);
    }

    #[test]
    fn vector_search_orders_by_cosine() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = db.insert_text("alpha", None).unwrap();
        let (b, _) = db.insert_text("beta", None).unwrap();
        let mut a_vec = vec![0.0f32; crate::infer::EMBED_DIM];
        a_vec[0] = 1.0;
        let mut b_vec = vec![0.0f32; crate::infer::EMBED_DIM];
        b_vec[1] = 1.0;
        db.set_vector(a, &a_vec).unwrap();
        db.set_vector(b, &b_vec).unwrap();

        let hits = db.vector_search(&a_vec, 10).unwrap();
        assert_eq!(hits[0].0, a);
        assert!((hits[0].1 - 1.0).abs() < 1e-6);
        assert_eq!(db.items_by_ids(&[b, a]).unwrap()[0].id, b);
        assert!(db.has_vector(a).unwrap());
        assert!(!db.has_vector(9999).unwrap());
    }

    #[test]
    fn filtered_vector_search_respects_kind_and_pin() {
        let db = Db::open_in_memory().unwrap();
        let (text, _) = db.insert_text("alpha", None).unwrap();
        let (image, _) = db
            .insert_image(
                "filtered",
                Some(b"thumb"),
                None,
                None,
                Some("/tmp/filtered.png"),
            )
            .unwrap();
        db.set_vector(text, &[1.0, 0.0]).unwrap();
        db.set_vector(image, &[1.0, 0.0]).unwrap();
        db.set_pinned(image, true).unwrap();

        let images = db
            .vector_search_filtered(&[1.0, 0.0], 10, Some("image"), false)
            .unwrap();
        assert_eq!(
            images.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![image]
        );

        let texts = db
            .vector_search_filtered(&[1.0, 0.0], 10, Some("text"), false)
            .unwrap();
        assert_eq!(
            texts.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![text]
        );

        let pinned = db
            .vector_search_filtered(&[1.0, 0.0], 10, None, true)
            .unwrap();
        assert_eq!(
            pinned.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![image]
        );
    }

    #[test]
    fn items_expose_the_embedded_flag() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db.insert_text("alpha", None).unwrap();

        assert!(!db.recent(10).unwrap()[0].embedded);
        assert!(db.item_exists(id).unwrap());

        db.set_vector(id, &vec![1.0f32; crate::infer::EMBED_DIM])
            .unwrap();
        assert!(db.recent(10).unwrap()[0].embedded);
        assert!(db.items_by_ids(&[id]).unwrap()[0].embedded);

        db.set_vector(id, &[1.0, 0.0]).unwrap();
        assert!(!db.recent(10).unwrap()[0].embedded);
        assert!(!db.items_by_ids(&[id]).unwrap()[0].embedded);

        db.forget(id).unwrap();
        assert!(!db.item_exists(id).unwrap());
    }

    #[test]
    fn search_handles_quotes_and_punctuation() {
        let db = Db::open_in_memory().unwrap();
        db.insert_text("it's a test", None).unwrap();
        assert_eq!(db.search_fts("it's", 10).unwrap().len(), 1);
        // Punctuation-only input falls back to recent instead of raising an FTS error.
        assert_eq!(db.search_fts("\"*", 10).unwrap().len(), 1);
    }

    #[test]
    fn opens_file_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "clipshot-db-test-{}-{}.db",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_file(&path);

        {
            let db = Db::open(&path).unwrap();
            db.insert_text("private", None).unwrap();
        }

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn image_rows_show_ocr_but_search_keeps_it_hidden() {
        let mut item = Item {
            id: 1,
            ts: 0,
            source_app: None,
            kind: "image".into(),
            text: Some("visible words".into()),
            thumb: None,
            path: None,
            pinned: false,
            embedded: false,
            described: false,
        };
        assert_eq!(item.display_text(), "[image]");
        assert_eq!(item.row_text(), "visible words");

        item.kind = "text".into();
        assert_eq!(item.display_text(), "visible words");
        assert_eq!(item.row_text(), "visible words");

        item.kind = "image".into();
        item.text = None;
        assert_eq!(item.display_text(), "[image]");
        assert_eq!(item.row_text(), "[image]");

        item.kind = "text".into();
        assert_eq!(item.display_text(), "[empty]");
    }

    #[test]
    fn forget_returns_image_path_and_duplicate_refreshes_it() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image("abc", Some(b"thumb"), None, None, Some("/old.png"))
            .unwrap();
        let (again, new) = db
            .insert_image(
                "abc",
                Some(b"thumb2"),
                Some("recovered OCR"),
                None,
                Some("/new.png"),
            )
            .unwrap();
        assert_eq!(again, id);
        assert!(!new);
        let item = &db.items_by_ids(&[id]).unwrap()[0];
        assert_eq!(item.path.as_deref(), Some("/new.png"));
        assert_eq!(item.text.as_deref(), Some("recovered OCR"));
        assert_eq!(item.thumb.as_deref(), Some(b"thumb2".as_slice()));
        assert_eq!(db.forget(id).unwrap().as_deref(), Some("/new.png"));
        assert!(db.items_by_ids(&[id]).unwrap().is_empty());
    }

    #[test]
    fn item_details_include_caption_and_index_sizes() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image(
                "details-sha",
                Some(b"thumb"),
                Some("OCR words"),
                None,
                Some("/tmp/details.png"),
            )
            .unwrap();
        let vector = vec![0.1f32; crate::infer::EMBED_DIM];
        db.set_vector(id, &vector).unwrap();
        db.set_caption(id, "a chart of temperatures", "test-model", 7)
            .unwrap();
        db.set_caption_vector(id, "a chart of temperatures", &vector)
            .unwrap();

        let details = db.item_details(id).unwrap().unwrap();
        assert_eq!(details.kind, "image");
        assert_eq!(details.sha256, "details-sha");
        assert_eq!(details.thumb_bytes, 5);
        assert_eq!(details.text_chars, 9);
        assert_eq!(details.text_bytes, 9);
        assert_eq!(details.vector_dims, Some(crate::infer::EMBED_DIM));
        assert_eq!(details.caption.as_deref(), Some("a chart of temperatures"));
        assert_eq!(details.caption_model.as_deref(), Some("test-model"));
        assert_eq!(details.caption_prompt_version, Some(7));
        assert_eq!(details.caption_vector_dims, Some(crate::infer::EMBED_DIM));
        assert_eq!(details.ocr_text.as_deref(), Some("OCR words"));

        let (text_id, _) = db.insert_text("hello", None).unwrap();
        let text_details = db.item_details(text_id).unwrap().unwrap();
        assert_eq!(text_details.kind, "text");
        assert_eq!(text_details.text_chars, 5);
        assert_eq!(text_details.text_bytes, 5);
        assert_eq!(text_details.vector_dims, None);
        assert!(text_details.caption.is_none());
        assert!(text_details.ocr_text.is_none());
    }

    #[test]
    fn captions_are_additive_and_clearable() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image(
                "caption-additive",
                None,
                Some("OCR text stays put"),
                None,
                None,
            )
            .unwrap();

        db.set_caption(id, "line chart of GPU usage", "test-model", 1)
            .unwrap();
        assert!(db.caption_is_current(id, 1).unwrap());
        assert!(!db.caption_is_current(id, 2).unwrap());
        assert_eq!(
            db.caption_text(id).unwrap().as_deref(),
            Some("line chart of GPU usage")
        );
        let item = &db.items_by_ids(&[id]).unwrap()[0];
        assert_eq!(item.text.as_deref(), Some("OCR text stays put"));
        assert_eq!(
            db.search_captions_filtered("gpu", 50, None, false).unwrap(),
            vec![id]
        );
        db.rebuild_fts().unwrap();
        assert_eq!(
            db.search_captions_filtered("gpu", 50, None, false).unwrap(),
            vec![id]
        );
        let stats = db.stats().unwrap();
        assert_eq!(stats.captions, 1);
        assert_eq!(stats.missing_captions, 0);

        assert_eq!(db.clear_captions().unwrap(), 1);
        assert!(db
            .search_captions_filtered("gpu", 50, None, false)
            .unwrap()
            .is_empty());
        let item = &db.items_by_ids(&[id]).unwrap()[0];
        assert_eq!(item.text.as_deref(), Some("OCR text stays put"));
    }

    #[test]
    fn caption_fts_tracks_updates_and_forget() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image("caption-update", None, None, None, None)
            .unwrap();

        db.set_caption(id, "old dashboard term", "test-model", 1)
            .unwrap();
        db.set_caption(id, "new inventory term", "test-model", 1)
            .unwrap();
        assert!(db
            .search_captions_filtered("dashboard", 50, None, false)
            .unwrap()
            .is_empty());
        assert_eq!(
            db.search_captions_filtered("inventory", 50, None, false)
                .unwrap(),
            vec![id]
        );

        let vector = vec![0.5f32; crate::infer::EMBED_DIM];
        db.set_caption_vector(id, "new inventory term", &vector)
            .unwrap();
        assert_eq!(
            db.caption_vector_search_filtered(&vector, 10, None, false)
                .unwrap(),
            vec![id]
        );

        db.forget(id).unwrap();
        assert!(db
            .search_captions_filtered("inventory", 50, None, false)
            .unwrap()
            .is_empty());
        assert!(db
            .caption_vector_search_filtered(&vector, 10, None, false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn sparse_caption_selection_skips_ocr_rich_images() {
        let db = Db::open_in_memory().unwrap();
        let (short, _) = db
            .insert_image("caption-short", None, Some("Tiny"), None, None)
            .unwrap();
        let long_text =
            "A long screenshot with plenty of OCR text that already makes it searchable and easy to find by keyword.";
        let (long, _) = db
            .insert_image("caption-long", None, Some(long_text), None, None)
            .unwrap();

        let sparse = db.images_missing_caption(10, true, 1).unwrap();
        let ids: Vec<i64> = sparse.into_iter().map(|item| item.id).collect();
        assert_eq!(ids, vec![short]);

        let all = db.images_missing_caption(10, false, 1).unwrap();
        let ids: Vec<i64> = all.into_iter().map(|item| item.id).collect();
        assert!(ids.contains(&short));
        assert!(ids.contains(&long));
        assert_eq!(db.images_missing_caption_count(true, 1).unwrap(), 1);
        assert_eq!(db.images_missing_caption_count(false, 1).unwrap(), 2);
    }

    #[test]
    fn reindex_cursors_advance_past_failed_rows() {
        let db = Db::open_in_memory().unwrap();
        let (first, _) = db.insert_text("first", None).unwrap();
        let (second, _) = db.insert_text("second", None).unwrap();
        let (third, _) = db.insert_text("third", None).unwrap();

        let batch = db.missing_vector_items_after(2, 0).unwrap();
        assert_eq!(
            batch.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![first, second]
        );
        let next = db
            .missing_vector_items_after(2, batch.last().unwrap().id)
            .unwrap();
        assert_eq!(
            next.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![third]
        );
    }

    #[test]
    fn caption_cursors_advance_past_processed_images() {
        let db = Db::open_in_memory().unwrap();
        let (first, _) = db
            .insert_image("caption-cursor-1", None, None, None, None)
            .unwrap();
        let (second, _) = db
            .insert_image("caption-cursor-2", None, None, None, None)
            .unwrap();
        let (third, _) = db
            .insert_image("caption-cursor-3", None, None, None, None)
            .unwrap();

        let batch = db.images_missing_caption_after(2, false, 1, 0).unwrap();
        assert_eq!(
            batch.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![first, second]
        );

        db.set_caption(first, "first", "test-model", 1).unwrap();
        let next = db
            .images_missing_caption_after(2, false, 1, batch.last().unwrap().id)
            .unwrap();
        assert_eq!(
            next.iter().map(|item| item.id).collect::<Vec<_>>(),
            vec![third]
        );
        assert_eq!(db.images_missing_caption_count(false, 1).unwrap(), 2);
    }

    #[test]
    fn caption_vectors_are_searched_and_validated() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image("caption-vector", None, None, None, None)
            .unwrap();
        db.set_caption(id, "a chart of temperatures", "test-model", 1)
            .unwrap();

        let vector = vec![0.25f32; crate::infer::EMBED_DIM];
        assert_eq!(db.caption_vector_missing_count().unwrap(), 1);
        let candidates = db.caption_vector_candidates(10, 0).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, id);

        db.set_caption_vector(id, "a chart of temperatures", &vector)
            .unwrap();
        assert_eq!(db.caption_vector_missing_count().unwrap(), 0);
        assert!(db.caption_vector_candidates(10, 0).unwrap().is_empty());
        assert_eq!(
            db.caption_vector_search_filtered(&vector, 10, None, false)
                .unwrap(),
            vec![id]
        );
        assert_eq!(db.bad_caption_vector_count().unwrap(), 0);

        db.set_caption_vector(id, "a chart of temperatures", &[1.0, 0.0])
            .unwrap();
        assert_eq!(db.bad_caption_vector_count().unwrap(), 1);
        assert_eq!(db.bad_vector_count().unwrap(), 1);
        assert_eq!(db.caption_vector_missing_count().unwrap(), 1);
        assert_eq!(db.caption_vector_candidates(10, 0).unwrap().len(), 1);
    }

    #[test]
    fn caption_vector_requires_a_caption_row() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image("caption-orphan", None, None, None, None)
            .unwrap();
        let vector = vec![0.5f32; crate::infer::EMBED_DIM];

        assert!(!db
            .set_caption_vector(id, "missing caption", &vector)
            .unwrap());
        assert!(db
            .caption_vector_search_filtered(&vector, 10, None, false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn remove_caption_clears_both_indexes() {
        let db = Db::open_in_memory().unwrap();
        let (id, _) = db
            .insert_image("caption-remove", None, None, None, None)
            .unwrap();
        let vector = vec![0.5f32; crate::infer::EMBED_DIM];
        db.set_caption(id, "a bar chart of revenue", "test-model", 1)
            .unwrap();
        assert!(db
            .set_caption_vector(id, "a bar chart of revenue", &vector)
            .unwrap());

        assert!(!db.remove_caption_if(id, "a different caption").unwrap());
        assert!(db.caption_text(id).unwrap().is_some());
        assert!(db.remove_caption_if(id, "a bar chart of revenue").unwrap());
        assert!(db.caption_text(id).unwrap().is_none());
        assert!(db
            .search_captions_filtered("revenue", 10, None, false)
            .unwrap()
            .is_empty());
        assert!(db
            .caption_vector_search_filtered(&vector, 10, None, false)
            .unwrap()
            .is_empty());
    }
}
