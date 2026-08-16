//! Subprocess tool � wraps any process that speaks the helios tool protocol.
//!
//! The protocol is simple newline-delimited JSON-RPC over stdin/stdout.
//! A new process is spawned for every tool execution (stateless model).
//! For long-running tool servers, see the persistent variant below.

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, warn};

use helios_core::{Tool, ToolSchema};

// -- SubprocessTool ---------------------------------------------------------

/// A tool backed by an external subprocess.
///
/// Each `execute()` call spawns the process fresh, sends one JSON-RPC
/// request on stdin, reads one JSON-RPC response from stdout, then exits.
///
/// For the tool to work it must:
/// 1. Accept JSON on stdin: `{"id":"1","method":"execute","params":{...}}`
/// 2. Print JSON on stdout: `{"id":"1","result":"<json string>"}`
/// 3. Exit cleanly.
pub struct SubprocessTool {
    /// Display name (overrides schema name if set)
    pub name:    String,
    /// Cached schema (fetched once at construction via [`SubprocessTool::probe`])
    pub schema:  ToolSchema,
    /// Command to spawn (e.g. `["python3", "/path/to/tool.py"]`)
    pub command: Vec<String>,
}

impl SubprocessTool {
    /// Probe a command for its schema. Returns None if it doesn't respond.
    pub async fn probe(command: Vec<String>) -> Option<Self> {
        let schema_json = run_rpc(&command, r#"{"id":"0","method":"schema"}"#).await?;
        let schema: ToolSchema = serde_json::from_str(&schema_json)
            .map_err(|e| { warn!("schema parse error from {:?}: {e}", command); e })
            .ok()?;
        debug!("probed subprocess tool: {} ({:?})", schema.name, command);
        Some(Self { name: schema.name.clone(), schema, command })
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

        let raw = run_rpc(&self.command, &request.to_string()).await
            .ok_or_else(|| anyhow::anyhow!("subprocess tool '{}' did not respond", self.name))?;

        // raw is the value inside "result" key
        Ok(raw)
    }
}

// -- RPC helper -------------------------------------------------------------

/// Spawn the command, write one JSON line to stdin, read one JSON line from stdout.
async fn run_rpc(command: &[String], request: &str) -> Option<String> {
    if command.is_empty() { return None; }

    let mut child = tokio::process::Command::new(&command[0])
        .args(&command[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| warn!("failed to spawn {:?}: {e}", command))
        .ok()?;

    // Write request
    let stdin = child.stdin.as_mut()?;
    let _ = stdin.write_all(request.as_bytes()).await;
    let _ = stdin.write_all(b"\n").await;
    drop(child.stdin.take());

    // Read response with timeout
    let mut stdout = child.stdout.take()?;
    let mut buf = String::new();
    let read_result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        stdout.read_to_string(&mut buf),
    ).await;

    let _ = child.wait().await;

    match read_result {
        Err(_) => { warn!("subprocess tool timeout: {:?}", command); None }
        Ok(Err(e)) => { warn!("subprocess read error: {e}"); None }
        Ok(Ok(_)) => {
            // Parse JSON-RPC response, return the "result" field
            let v: Value = serde_json::from_str(buf.trim())
                .map_err(|e| warn!("subprocess response parse error: {e}"))
                .ok()?;
            v["result"].as_str().map(str::to_owned)
                .or_else(|| Some(v["result"].to_string()))
        }
    }
}
