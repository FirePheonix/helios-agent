//! External subprocess memory backend.
//!
//! Delegates all memory operations to an external process speaking the
//! same Helios tool protocol (newline-delimited JSON-RPC over stdin/stdout).
//!
//! The process receives method calls:
//!   `store`  → params: MemoryEntry JSON
//!   `get`    → params: { key }
//!   `search` → params: MemoryQuery JSON
//!   `delete` → params: { key }
//!
//! This lets users plug in any backend — a Python script, a compiled
//! binary, or a bridge to a vector database.

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::warn;

use crate::memory::{Memory, MemoryEntry, MemoryQuery};

pub struct ExternalMemory {
    command: Vec<String>,
}

impl ExternalMemory {
    pub fn new(command: Vec<String>) -> Self {
        Self { command }
    }

    async fn rpc(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        if self.command.is_empty() {
            anyhow::bail!("external memory: no command configured");
        }

        let req = serde_json::json!({
            "id":     "1",
            "method": method,
            "params": params,
        })
        .to_string();

        let mut child = tokio::process::Command::new(&self.command[0])
            .args(&self.command[1..])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;

        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(req.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
        }
        drop(child.stdin.take());

        let mut stdout = child.stdout.take()
            .ok_or_else(|| anyhow::anyhow!("no stdout from external memory backend"))?;
        let mut buf = String::new();

        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stdout.read_to_string(&mut buf),
        ).await
         .map_err(|_| anyhow::anyhow!("external memory backend timed out"))??;

        let _ = child.wait().await;

        let resp: Value = serde_json::from_str(buf.trim())
            .map_err(|e| anyhow::anyhow!("external memory: bad response: {e}"))?;

        if let Some(err) = resp.get("error") {
            anyhow::bail!("external memory error: {err}");
        }
        Ok(resp["result"].clone())
    }
}

#[async_trait]
impl Memory for ExternalMemory {
    async fn store(&self, entry: MemoryEntry) -> anyhow::Result<()> {
        let params = serde_json::to_value(&entry)?;
        self.rpc("store", params).await?;
        Ok(())
    }

    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        let result = self.rpc("get", serde_json::json!({"key": key})).await?;
        if result.is_null() { return Ok(None); }
        let entry: MemoryEntry = serde_json::from_value(result)
            .map_err(|e| { warn!("external memory: get parse error: {e}"); e })?;
        Ok(Some(entry))
    }

    async fn search(&self, query: MemoryQuery) -> anyhow::Result<Vec<MemoryEntry>> {
        let params = serde_json::json!({
            "keyword": query.keyword,
            "tag":     query.tag,
            "limit":   query.limit,
        });
        let result = self.rpc("search", params).await?;
        let entries: Vec<MemoryEntry> = serde_json::from_value(result)
            .unwrap_or_default();
        Ok(entries)
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.rpc("delete", serde_json::json!({"key": key})).await?;
        Ok(())
    }
}
