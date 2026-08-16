//! Session search tool — full-text search across all past conversation history.
//!
//! Powered by the FTS5 virtual table added in schema v3.
//! The agent can call `session_search` to find anything it has ever discussed.

use std::sync::Arc;
use async_trait::async_trait;
use serde_json::Value;

use helios_core::{Tool, ToolSchema, SessionStore};

pub struct SessionSearchTool {
    pub store: Arc<SessionStore>,
}

#[async_trait]
impl Tool for SessionSearchTool {
    fn name(&self)    -> &str { "session_search" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "session_search".into(),
            description:
                "Search your past conversation history by keyword. \
                 Returns relevant message snippets from previous sessions. \
                 Use this to recall facts, decisions, or code from past conversations."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search terms — words or phrases to find in past messages"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum results to return (default 10)",
                        "default": 10
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Restrict search to a specific session ID (optional)"
                    }
                },
                "required": ["query"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let query = args["query"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: query"))?;
        let limit = args["limit"].as_u64().unwrap_or(10) as usize;
        let session_filter = args["session_id"].as_str();

        let results = self.store.search_messages(query, limit, session_filter)?;

        if results.is_empty() {
            return Ok(serde_json::json!({
                "count":   0,
                "query":   query,
                "results": [],
            }).to_string());
        }

        let items: Vec<Value> = results.iter().map(|r| serde_json::json!({
            "session_id": r.session_id,
            "role":       r.role,
            "snippet":    r.snippet,
        })).collect();

        Ok(serde_json::json!({
            "count":   items.len(),
            "query":   query,
            "results": items,
        }).to_string())
    }
}
