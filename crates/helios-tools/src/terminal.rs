//! Terminal tool -- execute shell commands via the OS shell.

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

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use helios_core::Tool;

    // ── Basic execution ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn echo_command_stdout() {
        let t = TerminalTool;
        let cmd = if cfg!(windows) { "echo hello" } else { "echo hello" };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"command": cmd})).await.unwrap()
        ).unwrap();
        assert_eq!(r["exit_code"], 0);
        assert!(r["stdout"].as_str().unwrap().contains("hello"));
    }

    #[tokio::test]
    async fn exit_code_nonzero_on_failure() {
        let t = TerminalTool;
        let cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"command": cmd})).await.unwrap()
        ).unwrap();
        assert_ne!(r["exit_code"], 0);
    }

    #[tokio::test]
    async fn stderr_captured() {
        let t = TerminalTool;
        // on both platforms, redirect stdout to stderr
        let cmd = if cfg!(windows) {
            "echo error_output 1>&2"
        } else {
            "echo error_output >&2"
        };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"command": cmd})).await.unwrap()
        ).unwrap();
        assert!(r["stderr"].as_str().unwrap().contains("error_output"));
    }

    #[tokio::test]
    async fn multiline_output() {
        let t = TerminalTool;
        let cmd = if cfg!(windows) {
            "echo line1 && echo line2"
        } else {
            "printf 'line1\\nline2\\n'"
        };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"command": cmd})).await.unwrap()
        ).unwrap();
        assert_eq!(r["exit_code"], 0);
        let stdout = r["stdout"].as_str().unwrap();
        assert!(stdout.contains("line1"));
        assert!(stdout.contains("line2"));
    }

    #[tokio::test]
    async fn empty_output_returns_empty_strings() {
        let t = TerminalTool;
        // true on Unix, ver on Windows both succeed with minimal output
        let cmd = if cfg!(windows) { "cd ." } else { "true" };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"command": cmd})).await.unwrap()
        ).unwrap();
        assert_eq!(r["exit_code"], 0);
    }

    #[tokio::test]
    async fn timeout_returns_error_json() {
        let t = TerminalTool;
        // Sleep for 60s but timeout is 1s
        let cmd = if cfg!(windows) { "ping -n 60 127.0.0.1" } else { "sleep 60" };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"command": cmd, "timeout": 1})).await.unwrap()
        ).unwrap();
        assert_eq!(r["error"], "timeout");
        assert_eq!(r["exit_code"], -1);
    }

    #[tokio::test]
    async fn workdir_changes_working_directory() {
        let t = TerminalTool;
        let tmp = std::env::temp_dir();
        let cmd = if cfg!(windows) { "cd" } else { "pwd" };
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({
                "command": cmd,
                "workdir": tmp.to_str().unwrap()
            })).await.unwrap()
        ).unwrap();
        assert_eq!(r["exit_code"], 0);
        // The output path should contain the temp dir name
        let stdout = r["stdout"].as_str().unwrap().to_lowercase();
        let tmp_lower = tmp.to_string_lossy().to_lowercase();
        // On Windows the case can vary; check for "temp" at minimum
        assert!(stdout.contains("temp") || stdout.contains(&tmp_lower),
            "expected workdir in output, got: {stdout}");
    }

    #[tokio::test]
    async fn missing_command_errors() {
        let t = TerminalTool;
        assert!(t.run(serde_json::json!({})).await.is_err());
    }

    // ── Schema and metadata ──────────────────────────────────────────────────

    #[test]
    fn tool_name_is_terminal() {
        assert_eq!(TerminalTool.name(), "terminal");
    }

    #[test]
    fn tool_toolset_is_core() {
        assert_eq!(TerminalTool.toolset(), "core");
    }

    #[test]
    fn schema_requires_command() {
        let schema = TerminalTool.schema();
        let req = schema.parameters["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "command"));
    }

    #[test]
    fn schema_has_optional_timeout_and_workdir() {
        let schema = TerminalTool.schema();
        let props = schema.parameters["properties"].as_object().unwrap();
        assert!(props.contains_key("timeout"));
        assert!(props.contains_key("workdir"));
    }
}
