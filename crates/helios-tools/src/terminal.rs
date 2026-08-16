//! Terminal tool — execute shell commands via the OS shell.

use std::process::Stdio;
use async_trait::async_trait;
use serde_json::Value;
use helios_core::{Tool, ToolSchema};

#[derive(Default)]
pub struct TerminalTool;

#[async_trait]
impl Tool for TerminalTool {
    fn name(&self) -> &str { "terminal" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "terminal".into(),
            description: "Execute shell commands. Returns stdout, stderr, and exit code. \
                          Use for running programs, installing packages, checking system state.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type":        "string",
                        "description": "Shell command to execute"
                    },
                    "timeout": {
                        "type":        "integer",
                        "description": "Max seconds to wait (default 30)",
                        "default":     30
                    },
                    "workdir": {
                        "type":        "string",
                        "description": "Working directory for the command"
                    }
                },
                "required": ["command"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let command = args["command"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: command"))?;
        let timeout_secs = args["timeout"].as_u64().unwrap_or(30);
        let workdir = args["workdir"].as_str();

        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        let shell_flag = if cfg!(windows) { "/C" } else { "-c" };

        let mut cmd = tokio::process::Command::new(shell);
        cmd.arg(shell_flag)
           .arg(command)
           .stdout(Stdio::piped())
           .stderr(Stdio::piped());

        if let Some(dir) = workdir {
            cmd.current_dir(dir);
        }

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(timeout_secs),
            cmd.output(),
        ).await;

        match result {
            Err(_) => Ok(serde_json::json!({
                "error":     "timeout",
                "message":   format!("command timed out after {timeout_secs}s"),
                "exit_code": -1,
            }).to_string()),
            Ok(Err(e)) => Ok(serde_json::json!({
                "error":   "spawn_failed",
                "message": e.to_string(),
            }).to_string()),
            Ok(Ok(output)) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let exit_code = output.status.code().unwrap_or(-1);
                Ok(serde_json::json!({
                    "stdout":    stdout.trim(),
                    "stderr":    stderr.trim(),
                    "exit_code": exit_code,
                }).to_string())
            }
        }
    }
}
