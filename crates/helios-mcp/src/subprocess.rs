//! Subprocess tool -- wraps any process that speaks the helios tool protocol.
//!
//! The protocol is newline-delimited JSON-RPC over stdin/stdout.
//! A new process is spawned for every tool execution (stateless model).
//!
//! # Schema cache
//!
//! Tool schemas are probed once at startup and cached on disk at
//! `~/.helios/mcp_schema_cache/<hash>.json`. On subsequent startups the schema
//! is loaded from cache, making startup instant without probing all scripts.
//!
//! # Stdio watchdog
//!
//! Each `run_rpc` call has a per-tool configurable timeout (default 30s).
//! If the child process doesn't respond within the timeout:
//! - The process is killed with SIGKILL (Unix) or TerminateProcess (Windows)
//! - A structured error is returned to the agent (not a panic)
//! - A warning is logged so the user can diagnose stuck plugins

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, info, warn};

use helios_core::{Tool, ToolSchema};

// ── Schema cache ─────────────────────────────────────────────────────────────

fn schema_cache_dir() -> PathBuf {
    let base = std::env::var("HELIOS_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs_next::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".helios")
        });
    base.join("mcp_schema_cache")
}

fn cache_key(command: &[String]) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    command.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Try to load a cached schema. Returns `None` if not in cache.
fn load_cached_schema(command: &[String]) -> Option<ToolSchema> {
    let path = schema_cache_dir().join(format!("{}.json", cache_key(command)));
    let s = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&s).ok()
}

/// Persist a schema to the disk cache.
fn save_cached_schema(command: &[String], schema: &ToolSchema) {
    let dir = schema_cache_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        warn!("could not create schema cache dir: {e}");
        return;
    }
    let path = dir.join(format!("{}.json", cache_key(command)));
    if let Ok(s) = serde_json::to_string_pretty(schema) {
        let _ = std::fs::write(path, s);
    }
}

/// Invalidate the cache entry for a command (call when a plugin is updated).
pub fn invalidate_cached_schema(command: &[String]) {
    let path = schema_cache_dir().join(format!("{}.json", cache_key(command)));
    let _ = std::fs::remove_file(path);
}

// ── SubprocessTool ────────────────────────────────────────────────────────────

/// A tool backed by an external subprocess.
pub struct SubprocessTool {
    pub name:         String,
    pub schema:       ToolSchema,
    pub command:      Vec<String>,
    /// Per-call timeout in seconds (default 30).
    pub timeout_secs: u64,
}

impl SubprocessTool {
    /// Probe a command for its schema.
    ///
    /// Checks the disk cache first — if the schema is cached, returns
    /// immediately without spawning the process. Otherwise probes the process
    /// and stores the result in cache.
    pub async fn probe(command: Vec<String>) -> Option<Self> {
        // Fast path: load from cache
        if let Some(schema) = load_cached_schema(&command) {
            debug!("mcp schema cache hit: {} ({:?})", schema.name, command);
            return Some(Self {
                name:         schema.name.clone(),
                schema,
                command,
                timeout_secs: 30,
            });
        }

        // Slow path: probe the process
        let schema_json = run_rpc_with_timeout(&command, r#"{"id":"0","method":"schema"}"#, 15).await?;
        let schema: ToolSchema = serde_json::from_str(&schema_json)
            .map_err(|e| warn!("schema parse error from {:?}: {e}", command))
            .ok()?;

        info!("probed mcp tool: {} ({:?})", schema.name, command);
        save_cached_schema(&command, &schema);

        Some(Self {
            name:         schema.name.clone(),
            schema,
            command,
            timeout_secs: 30,
        })
    }

    /// Configure per-call timeout.
    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }
}

#[async_trait]
impl Tool for SubprocessTool {
    fn name(&self) -> &str { &self.name }
    fn toolset(&self) -> &str { "plugin" }
    fn schema(&self) -> ToolSchema { self.schema.clone() }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let request = serde_json::json!({
            "id":     "1",
            "method": "execute",
            "params": args,
        });

        run_rpc_with_timeout(&self.command, &request.to_string(), self.timeout_secs)
            .await
            .ok_or_else(|| anyhow::anyhow!(
                "subprocess tool '{}' did not respond (timeout {}s). \
                 Check that the plugin at {:?} is working correctly.",
                self.name, self.timeout_secs,
                self.command.first().unwrap_or(&"?".to_owned()),
            ))
    }
}

// ── RPC helper with watchdog ──────────────────────────────────────────────────

/// Spawn the command, write one JSON-RPC line to stdin, read the response,
/// and kill the process if it exceeds `timeout_secs`.
async fn run_rpc_with_timeout(command: &[String], request: &str, timeout_secs: u64) -> Option<String> {
    if command.is_empty() { return None; }

    let mut child = tokio::process::Command::new(&command[0])
        .args(&command[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true) // watchdog: kill if dropped before completion
        .spawn()
        .map_err(|e| warn!("failed to spawn {:?}: {e}", command))
        .ok()?;

    // Write request
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(request.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
    }
    drop(child.stdin.take());

    // Read response with timeout + watchdog kill
    let mut stdout = child.stdout.take()?;
    let mut buf = String::new();

    let read_result = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        stdout.read_to_string(&mut buf),
    ).await;

    match read_result {
        Err(_) => {
            warn!("mcp tool timeout ({}s): {:?} — killing process", timeout_secs, command);
            // kill_on_drop handles the kill when `child` is dropped
            drop(child);
            None
        }
        Ok(Err(e)) => {
            warn!("mcp tool read error from {:?}: {e}", command);
            None
        }
        Ok(Ok(_)) => {
            let _ = child.wait().await;
            let v: Value = serde_json::from_str(buf.trim())
                .map_err(|e| warn!("mcp response parse error: {e} — response: {:?}", &buf[..buf.len().min(200)]))
                .ok()?;
            v["result"].as_str().map(str::to_owned)
                .or_else(|| Some(v["result"].to_string()))
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_is_deterministic() {
        let cmd = vec!["python3".to_owned(), "/tmp/tool.py".to_owned()];
        let k1 = cache_key(&cmd);
        let k2 = cache_key(&cmd);
        assert_eq!(k1, k2);
    }

    #[test]
    fn different_commands_have_different_keys() {
        let a = cache_key(&["python3".to_owned(), "a.py".to_owned()]);
        let b = cache_key(&["python3".to_owned(), "b.py".to_owned()]);
        assert_ne!(a, b);
    }

    #[test]
    fn load_missing_schema_returns_none() {
        let cmd = vec!["nonexistent_tool_xyz_12345".to_owned()];
        assert!(load_cached_schema(&cmd).is_none());
    }
}
