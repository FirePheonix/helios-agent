//! Obsidian vault memory backend.
//!
//! Stores memories by appending to a daily note in an Obsidian vault.
//! The file is `<vault>/<YYYY>/<MM>/<YYYY-MM-DD>.md`.
//! Each entry is written as a markdown bullet under a `## Memory` section.
//!
//! Retrieval is done by scanning the last N daily notes.

use std::path::PathBuf;
use async_trait::async_trait;
use chrono::Local;

use crate::memory::{Memory, MemoryEntry, MemoryQuery};

pub struct ObsidianMemory {
    vault: PathBuf,
}

impl ObsidianMemory {
    pub fn new(vault: impl Into<PathBuf>) -> Self {
        Self { vault: vault.into() }
    }

    fn daily_note_path(&self) -> PathBuf {
        let now = Local::now();
        self.vault
            .join(now.format("%Y").to_string())
            .join(now.format("%m").to_string())
            .join(now.format("%Y-%m-%d.md").to_string())
    }
}

#[async_trait]
impl Memory for ObsidianMemory {
    async fn store(&self, entry: MemoryEntry) -> anyhow::Result<()> {
        let path = self.daily_note_path();
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        // Append to the daily note
        let tag_str = entry.tag.as_deref().unwrap_or("memory");
        let line = format!(
            "- [{tag_str}] **{}**: {} ({})\n",
            entry.key, entry.content, entry.stored_at
        );

        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true).append(true).open(&path).await?;
        file.write_all(line.as_bytes()).await?;
        Ok(())
    }

    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        // Scan recent daily notes for the key
        let results = self.search(MemoryQuery::keyword(key)).await?;
        Ok(results.into_iter().find(|e| e.key == key))
    }

    async fn search(&self, query: MemoryQuery) -> anyhow::Result<Vec<MemoryEntry>> {
        let limit = if query.limit == 0 { 20 } else { query.limit };
        let mut entries = Vec::new();

        // Scan up to 30 daily note files (≈ one month)
        for days_ago in 0..30usize {
            if entries.len() >= limit { break; }

            let date = Local::now() - chrono::Duration::days(days_ago as i64);
            let path = self.vault
                .join(date.format("%Y").to_string())
                .join(date.format("%m").to_string())
                .join(date.format("%Y-%m-%d.md").to_string());

            let Ok(text) = tokio::fs::read_to_string(&path).await else { continue };

            for line in text.lines() {
                if !line.starts_with("- [") { continue; }
                if !query.keyword.is_empty()
                    && !line.to_lowercase().contains(&query.keyword.to_lowercase()) {
                    continue;
                }
                // Parse: `- [tag] **key**: content (stored_at)`
                if let Some(e) = parse_obsidian_line(line) {
                    if query.tag.as_deref().map_or(true, |t| e.tag.as_deref() == Some(t)) {
                        entries.push(e);
                        if entries.len() >= limit { break; }
                    }
                }
            }
        }

        Ok(entries)
    }

    async fn delete(&self, _key: &str) -> anyhow::Result<()> {
        // Obsidian backend: we don't delete from markdown files.
        // A tombstone could be written, but for now this is a no-op.
        Ok(())
    }
}

fn parse_obsidian_line(line: &str) -> Option<MemoryEntry> {
    // Format: `- [tag] **key**: content (stored_at)`
    let rest = line.strip_prefix("- [")?;
    let (tag, rest) = rest.split_once(']')?;
    let rest = rest.trim().strip_prefix("**")?;
    let (key, rest) = rest.split_once("**:")?;
    let rest = rest.trim();
    let (content, stored_at) = if let Some(pos) = rest.rfind('(') {
        let c = rest[..pos].trim();
        let ts = rest[pos+1..].trim_end_matches(')').trim();
        (c, ts)
    } else {
        (rest, "")
    };
    Some(MemoryEntry {
        key: key.to_owned(),
        content: content.to_owned(),
        tag: Some(tag.to_owned()),
        stored_at: stored_at.to_owned(),
    })
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_obsidian_line ──────────────────────────────────────────────────

    #[test]
    fn parse_full_line() {
        let line = "- [preference] **editor**: neovim (2026-01-01T00:00:00Z)";
        let e = parse_obsidian_line(line).expect("should parse");
        assert_eq!(e.key, "editor");
        assert_eq!(e.content, "neovim");
        assert_eq!(e.tag.as_deref(), Some("preference"));
        assert_eq!(e.stored_at, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn parse_line_without_timestamp() {
        let line = "- [fact] **lang**: Rust";
        let e = parse_obsidian_line(line).expect("should parse");
        assert_eq!(e.key, "lang");
        assert_eq!(e.content, "Rust");
        assert_eq!(e.stored_at, "");
    }

    #[test]
    fn parse_line_with_spaces_in_content() {
        let line = "- [note] **project/status**: working on the CLI refactor (2026-01-02T10:00:00Z)";
        let e = parse_obsidian_line(line).expect("should parse");
        assert_eq!(e.key, "project/status");
        assert!(e.content.contains("CLI refactor"));
    }

    #[test]
    fn parse_line_key_with_slashes() {
        let line = "- [pref] **user/editor/theme**: dracula (ts)";
        let e = parse_obsidian_line(line).expect("should parse");
        assert_eq!(e.key, "user/editor/theme");
    }

    #[test]
    fn parse_line_not_a_memory_returns_none() {
        assert!(parse_obsidian_line("# Heading").is_none());
        assert!(parse_obsidian_line("regular paragraph text").is_none());
        assert!(parse_obsidian_line("- bullet without brackets").is_none());
        assert!(parse_obsidian_line("").is_none());
    }

    #[test]
    fn parse_line_missing_bold_markers_returns_none() {
        // Missing ** around key
        assert!(parse_obsidian_line("- [tag] key: content").is_none());
    }

    #[test]
    fn parse_line_empty_tag() {
        let line = "- [] **key**: val";
        let e = parse_obsidian_line(line).expect("should parse");
        assert_eq!(e.tag.as_deref(), Some(""));
    }

    #[test]
    fn parse_line_unicode_content() {
        let line = "- [fact] **greeting**: こんにちは (2026-01-01T00:00:00Z)";
        let e = parse_obsidian_line(line).expect("should parse");
        assert_eq!(e.content, "こんにちは");
    }

    // ── daily_note_path ──────────────────────────────────────────────────────

    #[test]
    fn daily_note_path_format() {
        let vault = std::path::PathBuf::from("myvault");
        let obs = ObsidianMemory::new(vault.clone());
        let path = obs.daily_note_path();
        // Should end in .md
        assert!(path.to_string_lossy().ends_with(".md"));
        // Should be nested under vault
        assert!(path.starts_with(&vault));
        // Should have exactly 3 more components: year / month / date.md
        let rel = path.strip_prefix(&vault).unwrap();
        let parts: Vec<_> = rel.components().collect();
        assert_eq!(parts.len(), 3, "expected year/month/date.md, got {:?}", path);
    }

    // ── delete is noop ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn delete_is_noop_returns_ok() {
        let obs = ObsidianMemory::new(std::path::PathBuf::from("/tmp/nonexistent_vault_xyz"));
        obs.delete("any_key").await.unwrap();
    }
}
