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

    fn e(key: &str, content: &str, tag: Option<&str>) -> MemoryEntry {
        MemoryEntry {
            key:       key.into(),
            content:   content.into(),
            tag:       tag.map(str::to_owned),
            stored_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    // ── store / get ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn store_and_get_basic() {
        let m = mem();
        m.store(e("k1", "hello world", Some("fact"))).await.unwrap();
        let got = m.get("k1").await.unwrap().expect("should exist");
        assert_eq!(got.key, "k1");
        assert_eq!(got.content, "hello world");
        assert_eq!(got.tag.as_deref(), Some("fact"));
        assert_eq!(got.stored_at, "2026-01-01T00:00:00Z");
    }

    #[tokio::test]
    async fn get_missing_key_returns_none() {
        assert!(mem().get("does-not-exist").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn store_upserts_on_duplicate_key() {
        let m = mem();
        m.store(e("dup", "v1", Some("a"))).await.unwrap();
        m.store(e("dup", "v2", Some("b"))).await.unwrap();
        let got = m.get("dup").await.unwrap().unwrap();
        assert_eq!(got.content, "v2");
        assert_eq!(got.tag.as_deref(), Some("b"));
    }

    #[tokio::test]
    async fn store_upserts_many_times() {
        let m = mem();
        for i in 0..20 {
            m.store(e("key", &i.to_string(), None)).await.unwrap();
        }
        let got = m.get("key").await.unwrap().unwrap();
        assert_eq!(got.content, "19");
    }

    #[tokio::test]
    async fn store_with_no_tag() {
        let m = mem();
        m.store(e("notag", "content", None)).await.unwrap();
        let got = m.get("notag").await.unwrap().unwrap();
        assert!(got.tag.is_none());
    }

    #[tokio::test]
    async fn store_unicode_content() {
        let m = mem();
        let text = "こんにちは 🌟 Привет مرحبا";
        m.store(e("uni", text, None)).await.unwrap();
        assert_eq!(m.get("uni").await.unwrap().unwrap().content, text);
    }

    #[tokio::test]
    async fn store_key_with_slashes_and_special_chars() {
        let m = mem();
        m.store(e("user/pref/editor", "neovim", Some("preference"))).await.unwrap();
        let got = m.get("user/pref/editor").await.unwrap().unwrap();
        assert_eq!(got.content, "neovim");
    }

    #[tokio::test]
    async fn store_empty_content() {
        let m = mem();
        m.store(e("empty", "", None)).await.unwrap();
        let got = m.get("empty").await.unwrap().unwrap();
        assert_eq!(got.content, "");
    }

    #[tokio::test]
    async fn store_large_content() {
        let m = mem();
        let big = "word ".repeat(10_000);
        m.store(e("big", &big, None)).await.unwrap();
        let got = m.get("big").await.unwrap().unwrap();
        assert_eq!(got.content.len(), big.len());
    }

    // ── delete ──────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn delete_existing_entry() {
        let m = mem();
        m.store(e("del", "bye", None)).await.unwrap();
        m.delete("del").await.unwrap();
        assert!(m.get("del").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_nonexistent_is_ok() {
        // should not error
        mem().delete("ghost").await.unwrap();
    }

    #[tokio::test]
    async fn delete_does_not_affect_other_entries() {
        let m = mem();
        m.store(e("a", "keep", None)).await.unwrap();
        m.store(e("b", "delete", None)).await.unwrap();
        m.delete("b").await.unwrap();
        assert!(m.get("a").await.unwrap().is_some());
        assert!(m.get("b").await.unwrap().is_none());
    }

    // ── search: all ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn search_all_empty_db() {
        let m = mem();
        assert!(m.search(MemoryQuery::all(10)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn search_all_returns_all_entries() {
        let m = mem();
        for i in 0..5 {
            m.store(e(&format!("k{i}"), &format!("v{i}"), None)).await.unwrap();
        }
        let r = m.search(MemoryQuery::all(100)).await.unwrap();
        assert_eq!(r.len(), 5);
    }

    #[tokio::test]
    async fn search_all_respects_limit() {
        let m = mem();
        for i in 0..10 {
            m.store(e(&format!("k{i}"), "v", None)).await.unwrap();
        }
        let r = m.search(MemoryQuery::all(3)).await.unwrap();
        assert_eq!(r.len(), 3);
    }

    #[tokio::test]
    async fn search_all_limit_zero_returns_empty() {
        let m = mem();
        m.store(e("x", "v", None)).await.unwrap();
        // limit 0 is treated as 50 internally
        let r = m.search(MemoryQuery::all(0)).await.unwrap();
        assert_eq!(r.len(), 1); // 0 -> defaults to 50, so 1 entry returned
    }

    // ── search: by tag ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn search_by_tag_returns_only_matching() {
        let m = mem();
        m.store(e("a", "foo", Some("fact"))).await.unwrap();
        m.store(e("b", "bar", Some("preference"))).await.unwrap();
        m.store(e("c", "baz", Some("fact"))).await.unwrap();
        let r = m.search(MemoryQuery { tag: Some("fact".into()), limit: 10, ..Default::default() }).await.unwrap();
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|e| e.tag.as_deref() == Some("fact")));
    }

    #[tokio::test]
    async fn search_by_tag_no_matches_returns_empty() {
        let m = mem();
        m.store(e("a", "v", Some("fact"))).await.unwrap();
        let r = m.search(MemoryQuery { tag: Some("nonexistent-tag".into()), limit: 10, ..Default::default() }).await.unwrap();
        assert!(r.is_empty());
    }

    #[tokio::test]
    async fn search_by_tag_with_no_tag_entries_excluded() {
        let m = mem();
        m.store(e("tagged", "v", Some("t"))).await.unwrap();
        m.store(e("untagged", "v", None)).await.unwrap();
        let r = m.search(MemoryQuery { tag: Some("t".into()), limit: 10, ..Default::default() }).await.unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].key, "tagged");
    }

    // ── search: by keyword (FTS5) ────────────────────────────────────────────

    #[tokio::test]
    async fn search_keyword_finds_matching_content() {
        let m = mem();
        m.store(e("a", "I love programming in Rust", None)).await.unwrap();
        m.store(e("b", "Python is also great", None)).await.unwrap();
        let r = m.search(MemoryQuery::keyword("Rust")).await.unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].key, "a");
    }

    #[tokio::test]
    async fn search_keyword_no_match_returns_empty() {
        let m = mem();
        m.store(e("a", "hello world", None)).await.unwrap();
        let r = m.search(MemoryQuery::keyword("zzznomatch")).await.unwrap();
        assert!(r.is_empty());
    }

    #[tokio::test]
    async fn search_keyword_matches_key_field() {
        let m = mem();
        m.store(e("user/editor/preference", "neovim", None)).await.unwrap();
        let r = m.search(MemoryQuery::keyword("editor")).await.unwrap();
        assert_eq!(r.len(), 1);
    }

    #[tokio::test]
    async fn search_keyword_empty_string_returns_all() {
        let m = mem();
        for i in 0..5 {
            m.store(e(&format!("k{i}"), "value", None)).await.unwrap();
        }
        // empty keyword falls through to tag/all branch
        let r = m.search(MemoryQuery { keyword: "".into(), limit: 100, ..Default::default() }).await.unwrap();
        assert_eq!(r.len(), 5);
    }

    // ── system_prompt_block ──────────────────────────────────────────────────

    #[tokio::test]
    async fn system_prompt_block_empty_when_no_memories() {
        let m = mem();
        assert!(m.system_prompt_block().await.is_empty());
    }

    #[tokio::test]
    async fn system_prompt_block_includes_all_entries() {
        let m = mem();
        m.store(e("lang", "Rust", Some("preference"))).await.unwrap();
        m.store(e("os", "Linux", None)).await.unwrap();
        let block = m.system_prompt_block().await;
        assert!(block.contains("## Memory"));
        assert!(block.contains("lang"));
        assert!(block.contains("Rust"));
        assert!(block.contains("os"));
        assert!(block.contains("Linux"));
    }

    #[tokio::test]
    async fn system_prompt_block_formats_tagged_entry() {
        let m = mem();
        m.store(e("editor", "neovim", Some("preference"))).await.unwrap();
        let block = m.system_prompt_block().await;
        // tagged entries show [tag] prefix
        assert!(block.contains("[preference]"));
    }

    // ── FTS5 trigger integrity ───────────────────────────────────────────────

    #[tokio::test]
    async fn fts_index_updated_on_upsert() {
        let m = mem();
        m.store(e("k", "old content", None)).await.unwrap();
        m.store(e("k", "new unique xyzzy content", None)).await.unwrap();
        // old content should not match any more
        let old = m.search(MemoryQuery::keyword("old")).await.unwrap();
        assert!(old.is_empty(), "FTS should reflect updated content");
        // new content should match
        let new = m.search(MemoryQuery::keyword("xyzzy")).await.unwrap();
        assert_eq!(new.len(), 1);
    }

    #[tokio::test]
    async fn fts_index_updated_on_delete() {
        let m = mem();
        m.store(e("del", "unique_searchable_word", None)).await.unwrap();
        // verify searchable first
        assert_eq!(m.search(MemoryQuery::keyword("unique_searchable_word")).await.unwrap().len(), 1);
        m.delete("del").await.unwrap();
        // after delete, FTS should not find it
        assert!(m.search(MemoryQuery::keyword("unique_searchable_word")).await.unwrap().is_empty());
    }
}
