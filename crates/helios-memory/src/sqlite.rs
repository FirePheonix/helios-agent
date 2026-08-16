//! SQLite WAL memory backend.

use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};

use crate::memory::{Memory, MemoryEntry, MemoryQuery};

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS memories (
    key        TEXT PRIMARY KEY,
    content    TEXT NOT NULL,
    tag        TEXT,
    stored_at  TEXT NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts
    USING fts5(key, content, tag, content='memories', content_rowid='rowid');

CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
    INSERT INTO memories_fts(rowid, key, content, tag)
    VALUES (new.rowid, new.key, new.content, new.tag);
END;
CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, key, content, tag)
    VALUES ('delete', old.rowid, old.key, old.content, old.tag);
END;
CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, key, content, tag)
    VALUES ('delete', old.rowid, old.key, old.content, old.tag);
    INSERT INTO memories_fts(rowid, key, content, tag)
    VALUES (new.rowid, new.key, new.content, new.tag);
END;
"#;

pub struct SqliteMemory {
    conn: Mutex<Connection>,
}

impl SqliteMemory {
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let conn = Connection::open(path.as_ref())?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    pub fn in_memory() -> anyhow::Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }
}

#[async_trait]
impl Memory for SqliteMemory {
    async fn store(&self, entry: MemoryEntry) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO memories (key, content, tag, stored_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET
               content   = excluded.content,
               tag       = excluded.tag,
               stored_at = excluded.stored_at",
            params![entry.key, entry.content, entry.tag, entry.stored_at],
        )?;
        Ok(())
    }

    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let row = conn.query_row(
            "SELECT key, content, tag, stored_at FROM memories WHERE key = ?1",
            params![key],
            row_to_entry,
        ).optional()?;
        Ok(row)
    }

    async fn search(&self, query: MemoryQuery) -> anyhow::Result<Vec<MemoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let limit = if query.limit == 0 { 50 } else { query.limit } as i64;

        let rows: Vec<MemoryEntry> = if !query.keyword.is_empty() {
            // Use FTS5 for keyword search
            let fts_query = format!("\"{}\"", query.keyword.replace('"', "\"\""));
            let sql = if query.tag.is_some() {
                "SELECT m.key, m.content, m.tag, m.stored_at
                 FROM memories m
                 JOIN memories_fts ON memories_fts.rowid = m.rowid
                 WHERE memories_fts MATCH ?1 AND m.tag = ?2
                 ORDER BY rank LIMIT ?3"
            } else {
                "SELECT m.key, m.content, m.tag, m.stored_at
                 FROM memories m
                 JOIN memories_fts ON memories_fts.rowid = m.rowid
                 WHERE memories_fts MATCH ?1
                 ORDER BY rank LIMIT ?2"
            };

            let mut stmt = conn.prepare(sql)?;
            if let Some(ref tag) = query.tag {
                stmt.query_map(params![fts_query, tag, limit], row_to_entry)?
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                stmt.query_map(params![fts_query, limit], row_to_entry)?
                    .collect::<Result<Vec<_>, _>>()?
            }
        } else if let Some(ref tag) = query.tag {
            let mut stmt = conn.prepare(
                "SELECT key, content, tag, stored_at FROM memories
                 WHERE tag = ?1 ORDER BY stored_at DESC LIMIT ?2"
            )?;
            let rows = stmt.query_map(params![tag, limit], row_to_entry)?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        } else {
            let mut stmt = conn.prepare(
                "SELECT key, content, tag, stored_at FROM memories
                 ORDER BY stored_at DESC LIMIT ?1"
            )?;
            let rows = stmt.query_map(params![limit], row_to_entry)?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        Ok(rows)
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM memories WHERE key = ?1", params![key])?;
        Ok(())
    }
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntry> {
    Ok(MemoryEntry {
        key:       row.get(0)?,
        content:   row.get(1)?,
        tag:       row.get(2)?,
        stored_at: row.get(3)?,
    })
}
