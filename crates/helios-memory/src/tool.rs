//! Memory tools -- let the agent read and write persistent memory at runtime.
//!
//! Four tools are registered when the memory module is enabled:
//!
//! | Tool            | What it does                                      |
//! |-----------------|---------------------------------------------------|
//! | `memory_store`  | Save or overwrite a memory entry by key           |
//! | `memory_recall` | Retrieve a specific entry by key                  |
//! | `memory_search` | Full-text / tag search across all memories        |
//! | `memory_delete` | Remove a memory entry by key                      |
//!
//! The tools are thin wrappers around the [`Memory`] trait -- the same
//! backend (SQLite / Obsidian / External) is used for both the system-prompt
//! injection at startup and the runtime tool calls.

use std::sync::Arc;
use async_trait::async_trait;
use serde_json::Value;
use chrono::Utc;

use helios_core::{Tool, ToolSchema};
use crate::memory::{Memory, MemoryEntry, MemoryQuery};

// ── memory_store ────────────────────────────────────────────────────────────

pub struct MemoryStoreTool {
    pub mem: Arc<dyn Memory>,
}

#[async_trait]
impl Tool for MemoryStoreTool {
    fn name(&self) -> &str { "memory_store" }
    fn toolset(&self) -> &str { "memory" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "memory_store".into(),
            description: "Save a memory entry. Use this to remember facts, preferences, \
                          or anything the user wants recalled in future sessions.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "description": "Unique identifier (e.g. 'user/preferred_language', 'project/stack')"
                    },
                    "content": {
                        "type": "string",
                        "description": "What to remember"
                    },
                    "tag": {
                        "type": "string",
                        "description": "Optional category: 'preference', 'fact', 'project', 'person', etc."
                    }
                },
                "required": ["key", "content"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let key = args["key"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: key"))?;
        let content = args["content"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: content"))?;
        let tag = args["tag"].as_str().map(str::to_owned);

        let entry = MemoryEntry {
            key:       key.to_owned(),
            content:   content.to_owned(),
            tag,
            stored_at: Utc::now().to_rfc3339(),
        };
        self.mem.store(entry).await?;

        Ok(serde_json::json!({
            "success": true,
            "key": key,
        }).to_string())
    }
}

// ── memory_recall ───────────────────────────────────────────────────────────

pub struct MemoryRecallTool {
    pub mem: Arc<dyn Memory>,
}

#[async_trait]
impl Tool for MemoryRecallTool {
    fn name(&self) -> &str { "memory_recall" }
    fn toolset(&self) -> &str { "memory" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "memory_recall".into(),
            description: "Retrieve a specific memory by exact key.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "description": "The exact key used when storing"
                    }
                },
                "required": ["key"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let key = args["key"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: key"))?;

        match self.mem.get(key).await? {
            Some(e) => Ok(serde_json::json!({
                "found":     true,
                "key":       e.key,
                "content":   e.content,
                "tag":       e.tag,
                "stored_at": e.stored_at,
            }).to_string()),
            None => Ok(serde_json::json!({
                "found": false,
                "key":   key,
            }).to_string()),
        }
    }
}

// ── memory_search ───────────────────────────────────────────────────────────

pub struct MemorySearchTool {
    pub mem: Arc<dyn Memory>,
}

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str { "memory_search" }
    fn toolset(&self) -> &str { "memory" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "memory_search".into(),
            description: "Search stored memories by keyword or tag. \
                          Returns up to 20 matching entries.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "keyword": {
                        "type": "string",
                        "description": "Text to search for (leave empty to list all)"
                    },
                    "tag": {
                        "type": "string",
                        "description": "Filter by tag (optional)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max results to return (default 20)",
                        "default": 20
                    }
                }
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let query = MemoryQuery {
            keyword: args["keyword"].as_str().unwrap_or("").to_owned(),
            tag:     args["tag"].as_str().map(str::to_owned),
            limit:   args["limit"].as_u64().unwrap_or(20) as usize,
        };

        let entries = self.mem.search(query).await?;
        let results: Vec<Value> = entries.iter().map(|e| serde_json::json!({
            "key":       e.key,
            "content":   e.content,
            "tag":       e.tag,
            "stored_at": e.stored_at,
        })).collect();

        Ok(serde_json::json!({
            "count":   results.len(),
            "entries": results,
        }).to_string())
    }
}

// ── memory_delete ───────────────────────────────────────────────────────────

pub struct MemoryDeleteTool {
    pub mem: Arc<dyn Memory>,
}

#[async_trait]
impl Tool for MemoryDeleteTool {
    fn name(&self) -> &str { "memory_delete" }
    fn toolset(&self) -> &str { "memory" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "memory_delete".into(),
            description: "Delete a memory entry by key.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "description": "The key to delete"
                    }
                },
                "required": ["key"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let key = args["key"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: key"))?;
        self.mem.delete(key).await?;
        Ok(serde_json::json!({ "success": true, "key": key }).to_string())
    }
}
