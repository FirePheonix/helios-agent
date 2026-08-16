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

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryQuery;

    fn mem() -> SqliteMemory {
        SqliteMemory::in_memory().expect("in-memory sqlite memory")
    }

    fn entry(key: &str, content: &str, tag: Option<&str>) -> MemoryEntry {
        MemoryEntry {
            key:       key.into(),
            content:   content.into(),
            tag:       tag.map(str::to_owned),
            stored_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[tokio::test]
    async fn store_and_recall() {
        let m = mem();
        m.store(entry("user/lang", "Rust", Some("preference"))).await.unwrap();
        let got = m.get("user/lang").await.unwrap().expect("should exist");
        assert_eq!(got.content, "Rust");
        assert_eq!(got.tag.as_deref(), Some("preference"));
    }

    #[tokio::test]
    async fn get_missing_returns_none() {
        let m = mem();
        let got = m.get("nonexistent").await.unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn store_overwrites_existing() {
        let m = mem();
        m.store(entry("k", "v1", None)).await.unwrap();
        m.store(entry("k", "v2", None)).await.unwrap();
        let got = m.get("k").await.unwrap().unwrap();
        assert_eq!(got.content, "v2");
    }

    #[tokio::test]
    async fn search_all_returns_entries() {
        let m = mem();
        m.store(entry("a", "alpha", None)).await.unwrap();
        m.store(entry("b", "beta",  None)).await.unwrap();
        let results = m.search(MemoryQuery::all(10)).await.unwrap();
        assert_eq!(results.len(), 2);
    }

    #[tokio::test]
    async fn search_by_tag() {
        let m = mem();
        m.store(entry("x", "foo", Some("fact"))).await.unwrap();
        m.store(entry("y", "bar", Some("pref"))).await.unwrap();
        let results = m.search(MemoryQuery {
            tag:     Some("fact".into()),
            limit:   10,
            ..Default::default()
        }).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].key, "x");
    }

    #[tokio::test]
    async fn delete_removes_entry() {
        let m = mem();
        m.store(entry("del", "gone", None)).await.unwrap();
        m.delete("del").await.unwrap();
        let got = m.get("del").await.unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn system_prompt_block_empty_when_no_memories() {
        let m = mem();
        let block = m.system_prompt_block().await;
        assert!(block.is_empty());
    }

    #[tokio::test]
    async fn system_prompt_block_lists_memories() {
        let m = mem();
        m.store(entry("lang", "Rust", Some("pref"))).await.unwrap();
        let block = m.system_prompt_block().await;
        assert!(block.contains("lang"));
        assert!(block.contains("Rust"));
    }
}
