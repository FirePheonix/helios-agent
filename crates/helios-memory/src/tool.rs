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

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::sqlite::SqliteMemory;
    use helios_core::Tool;

    fn backend() -> Arc<dyn Memory> {
        Arc::new(SqliteMemory::in_memory().unwrap())
    }

    // ── memory_store ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn store_tool_stores_and_returns_success() {
        let t = MemoryStoreTool { mem: backend() };
        let args = serde_json::json!({"key": "lang", "content": "Rust", "tag": "preference"});
        let r: serde_json::Value = serde_json::from_str(&t.run(args).await.unwrap()).unwrap();
        assert_eq!(r["success"], true);
        assert_eq!(r["key"], "lang");
    }

    #[tokio::test]
    async fn store_tool_missing_key_errors() {
        let t = MemoryStoreTool { mem: backend() };
        assert!(t.run(serde_json::json!({"content": "v"})).await.is_err());
    }

    #[tokio::test]
    async fn store_tool_missing_content_errors() {
        let t = MemoryStoreTool { mem: backend() };
        assert!(t.run(serde_json::json!({"key": "k"})).await.is_err());
    }

    #[tokio::test]
    async fn store_tool_optional_tag() {
        let t = MemoryStoreTool { mem: backend() };
        let r = t.run(serde_json::json!({"key": "k", "content": "v"})).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        assert_eq!(v["success"], true);
    }

    // ── memory_recall ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn recall_tool_found() {
        let mem = backend();
        // store directly
        mem.store(crate::memory::MemoryEntry {
            key: "editor".into(), content: "neovim".into(),
            tag: Some("pref".into()), stored_at: "2026-01-01".into(),
        }).await.unwrap();

        let t = MemoryRecallTool { mem };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"key": "editor"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["found"], true);
        assert_eq!(r["content"], "neovim");
        assert_eq!(r["tag"], "pref");
    }

    #[tokio::test]
    async fn recall_tool_not_found() {
        let t = MemoryRecallTool { mem: backend() };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"key": "ghost"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["found"], false);
        assert_eq!(r["key"], "ghost");
    }

    #[tokio::test]
    async fn recall_tool_missing_key_errors() {
        let t = MemoryRecallTool { mem: backend() };
        assert!(t.run(serde_json::json!({})).await.is_err());
    }

    // ── memory_search ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn search_tool_returns_matches() {
        let mem = backend();
        for i in 0..3 {
            mem.store(crate::memory::MemoryEntry {
                key: format!("k{i}"), content: format!("rust content {i}"),
                tag: None, stored_at: "2026".into(),
            }).await.unwrap();
        }
        let t = MemorySearchTool { mem };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"keyword": "rust", "limit": 10})).await.unwrap()
        ).unwrap();
        assert_eq!(r["count"], 3);
        assert_eq!(r["entries"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn search_tool_empty_result() {
        let t = MemorySearchTool { mem: backend() };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"keyword": "nomatch"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["count"], 0);
    }

    #[tokio::test]
    async fn search_tool_no_args_returns_all() {
        let mem = backend();
        mem.store(crate::memory::MemoryEntry {
            key: "a".into(), content: "v".into(), tag: None, stored_at: "t".into(),
        }).await.unwrap();
        let t = MemorySearchTool { mem };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({})).await.unwrap()
        ).unwrap();
        assert_eq!(r["count"], 1);
    }

    // ── memory_delete ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn delete_tool_removes_entry() {
        let mem = backend();
        mem.store(crate::memory::MemoryEntry {
            key: "bye".into(), content: "gone".into(), tag: None, stored_at: "t".into(),
        }).await.unwrap();
        let t = MemoryDeleteTool { mem: mem.clone() };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"key": "bye"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["success"], true);
        assert!(mem.get("bye").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_tool_missing_key_errors() {
        let t = MemoryDeleteTool { mem: backend() };
        assert!(t.run(serde_json::json!({})).await.is_err());
    }

    // ── tool names and toolsets ──────────────────────────────────────────────

    #[test]
    fn tool_names() {
        let m = backend();
        assert_eq!(MemoryStoreTool  { mem: m.clone() }.name(), "memory_store");
        assert_eq!(MemoryRecallTool { mem: m.clone() }.name(), "memory_recall");
        assert_eq!(MemorySearchTool { mem: m.clone() }.name(), "memory_search");
        assert_eq!(MemoryDeleteTool { mem: m.clone() }.name(), "memory_delete");
    }

    #[test]
    fn tool_toolsets_are_memory() {
        let m = backend();
        assert_eq!(MemoryStoreTool  { mem: m.clone() }.toolset(), "memory");
        assert_eq!(MemoryRecallTool { mem: m.clone() }.toolset(), "memory");
        assert_eq!(MemorySearchTool { mem: m.clone() }.toolset(), "memory");
        assert_eq!(MemoryDeleteTool { mem: m.clone() }.toolset(), "memory");
    }

    #[test]
    fn tool_schemas_have_required_fields() {
        let m = backend();
        // store requires key + content
        let store_params = MemoryStoreTool { mem: m.clone() }.schema().parameters;
        let required = store_params["required"].as_array().unwrap();
        assert!(required.iter().any(|v| v == "key"));
        assert!(required.iter().any(|v| v == "content"));

        // recall requires key
        let recall_params = MemoryRecallTool { mem: m.clone() }.schema().parameters;
        let req = recall_params["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "key"));
    }
}
