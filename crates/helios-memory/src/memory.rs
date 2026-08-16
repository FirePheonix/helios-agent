//! The Memory trait and entry types.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

// ── Types ──────────────────────────────────────────────────────────────────

/// A single memory entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// Unique key (e.g. "user_preference/editor").
    pub key: String,
    /// Natural-language content — what to remember.
    pub content: String,
    /// Optional category tag (e.g. "preference", "fact", "skill").
    pub tag: Option<String>,
    /// ISO-8601 timestamp when this was stored.
    pub stored_at: String,
}

/// A search query for memory retrieval.
#[derive(Debug, Clone, Default)]
pub struct MemoryQuery {
    /// Full-text keyword filter (empty = return all).
    pub keyword: String,
    /// Filter by tag.
    pub tag: Option<String>,
    /// Maximum results to return.
    pub limit: usize,
}

impl MemoryQuery {
    pub fn keyword(kw: impl Into<String>) -> Self {
        Self { keyword: kw.into(), limit: 20, ..Default::default() }
    }
    pub fn all(limit: usize) -> Self {
        Self { limit, ..Default::default() }
    }
}

// ── Trait ──────────────────────────────────────────────────────────────────

/// Persistent memory backend.
///
/// Implementations: [`SqliteMemory`], [`ObsidianMemory`], [`ExternalMemory`].
#[async_trait]
pub trait Memory: Send + Sync {
    /// Store or overwrite a memory entry.
    async fn store(&self, entry: MemoryEntry) -> anyhow::Result<()>;

    /// Retrieve a specific entry by key.
    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>>;

    /// Search / list entries matching a query.
    async fn search(&self, query: MemoryQuery) -> anyhow::Result<Vec<MemoryEntry>>;

    /// Delete an entry by key.
    async fn delete(&self, key: &str) -> anyhow::Result<()>;

    /// Format all relevant memories as a compact system-prompt block.
    /// This is what gets injected into the agent's system prompt.
    async fn system_prompt_block(&self) -> String {
        let entries = self.search(MemoryQuery::all(50)).await.unwrap_or_default();
        if entries.is_empty() {
            return String::new();
        }
        let mut block = String::from("\n## Memory\n");
        for e in &entries {
            if let Some(ref tag) = e.tag {
                block.push_str(&format!("- [{}] {}: {}\n", tag, e.key, e.content));
            } else {
                block.push_str(&format!("- {}: {}\n", e.key, e.content));
            }
        }
        block
    }
}
