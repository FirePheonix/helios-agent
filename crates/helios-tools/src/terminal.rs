//! Terminal tool -- execute shell commands via the OS shell.
//!
//! Supports both foreground (default) and background execution:
//!
//! - Foreground: waits for the command to complete, returns stdout/stderr/exit_code.
//! - Background (`background=true`): spawns the process detached, returns its PID
//!   immediately. Use `list_processes` and `kill_process` to manage background processes.

use std::process::Stdio;
use async_trait::async_trait;
use serde_json::Value;
use helios_core::{Tool, ToolSchema};
use crate::process_registry::ProcessRegistry;

// ── TerminalTool ─────────────────────────────────────────────────────────────

pub struct TerminalTool {
    pub registry: ProcessRegistry,
}

impl Default for TerminalTool {
    fn default() -> Self { Self { registry: ProcessRegistry::new() } }
}

#[async_trait]
impl Tool for TerminalTool {
    fn name(&self) -> &str { "terminal" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "terminal".into(),
            description: "Execute shell commands. Returns stdout, stderr, and exit code. \
                          Set background=true to run a long-lived process (server, watcher) \
                          without blocking. Use list_processes / kill_process to manage them.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type":        "string",
                        "description": "Shell command to execute"
                    },
                    "timeout": {
                        "type":        "integer",
                        "description": "Max seconds to wait for foreground commands (default 30)",
                        "default":     30
                    },
                    "workdir": {
                        "type":        "string",
                        "description": "Working directory for the command"
                    },
                    "background": {
                        "type":        "boolean",
                        "description": "Spawn detached in the background (default false). \
                                       Returns PID immediately. Use kill_process to stop it.",
                        "default":     false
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
        let workdir      = args["workdir"].as_str();
        let background   = args["background"].as_bool().unwrap_or(false);

        let shell      = if cfg!(windows) { "cmd" } else { "sh" };
        let shell_flag = if cfg!(windows) { "/C" } else { "-c" };

        let mut cmd = tokio::process::Command::new(shell);
        cmd.arg(shell_flag).arg(command);

        if let Some(dir) = workdir {
            cmd.current_dir(dir);
        }

        if background {
            // Detach: inherit nothing, let the child live after helios exits
            cmd.stdout(Stdio::null())
               .stderr(Stdio::null())
               .stdin(Stdio::null());

            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // Detach from process group
                unsafe { cmd.pre_exec(|| { libc::setsid(); Ok(()) }); }
            }

            match cmd.spawn() {
                Err(e) => Ok(serde_json::json!({
                    "error":   "spawn_failed",
                    "message": e.to_string(),
                }).to_string()),
                Ok(child) => {
                    let pid = child.id().unwrap_or(0);
                    self.registry.insert(crate::process_registry::ProcessEntry {
                        pid,
                        command: command.to_owned(),
                        child,
                    });
                    Ok(serde_json::json!({
                        "background": true,
                        "pid":        pid,
                        "command":    command,
                        "message":    format!("Process started in background (pid={pid}). Use kill_process to stop it."),
                    }).to_string())
                }
            }
        } else {
            // Foreground: capture output, apply timeout
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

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
                    let stdout    = String::from_utf8_lossy(&output.stdout);
                    let stderr    = String::from_utf8_lossy(&output.stderr);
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
}

// ── ListProcessesTool ────────────────────────────────────────────────────────

pub struct ListProcessesTool {
    pub registry: ProcessRegistry,
}

#[async_trait]
impl Tool for ListProcessesTool {
    fn name(&self) -> &str { "list_processes" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "list_processes".into(),
            description: "List background processes started with terminal(background=true).".into(),
            parameters:  serde_json::json!({ "type": "object", "properties": {} }),
        }
    }

    async fn run(&self, _args: Value) -> anyhow::Result<String> {
        let procs = self.registry.pids();
        Ok(serde_json::json!({
            "processes": procs.iter().map(|(pid, cmd)| serde_json::json!({
                "pid": pid, "command": cmd
            })).collect::<Vec<_>>(),
            "count": procs.len(),
        }).to_string())
    }
}

// ── KillProcessTool ──────────────────────────────────────────────────────────

pub struct KillProcessTool {
    pub registry: ProcessRegistry,
}

#[async_trait]
impl Tool for KillProcessTool {
    fn name(&self) -> &str { "kill_process" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "kill_process".into(),
            description: "Kill a background process by PID.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pid": {
                        "type":        "integer",
                        "description": "Process ID returned by terminal(background=true)"
                    }
                },
                "required": ["pid"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let pid = args["pid"].as_u64()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: pid"))? as u32;

        if self.registry.kill(pid) {
            Ok(serde_json::json!({ "success": true, "pid": pid }).to_string())
        } else {
            Ok(serde_json::json!({
                "success": false,
                "pid":     pid,
                "message": "Process not found or already terminated",
            }).to_string())
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use helios_core::Tool;

    fn tool() -> TerminalTool { TerminalTool::default() }

    #[tokio::test]
    async fn echo_command_stdout() {
        let r: serde_json::Value = serde_json::from_str(
            &tool().run(serde_json::json!({"command": "echo hello"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["exit_code"], 0);
        assert!(r["stdout"].as_str().unwrap().contains("hello"));
    }

    #[tokio::test]
    async fn exit_code_nonzero_on_failure() {
        let cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
        let r: serde_json::Value = serde_json::from_str(
            &tool().run(serde_json::json!({"command": cmd})).await.unwrap()
        ).unwrap();
        assert_ne!(r["exit_code"], 0);
    }

    #[tokio::test]
    async fn timeout_returns_error_json() {
        let cmd = if cfg!(windows) { "ping -n 60 127.0.0.1" } else { "sleep 60" };
        let r: serde_json::Value = serde_json::from_str(
            &tool().run(serde_json::json!({"command": cmd, "timeout": 1})).await.unwrap()
        ).unwrap();
        assert_eq!(r["error"], "timeout");
    }

    #[tokio::test]
    async fn background_process_returns_pid() {
        let cmd = if cfg!(windows) { "ping -n 10 127.0.0.1" } else { "sleep 10" };
        let r: serde_json::Value = serde_json::from_str(
            &tool().run(serde_json::json!({"command": cmd, "background": true})).await.unwrap()
        ).unwrap();
        assert_eq!(r["background"], true);
        assert!(r["pid"].as_u64().unwrap_or(0) > 0);
    }

    #[test]
    fn schema_requires_command() {
        let schema = TerminalTool::default().schema();
        let req = schema.parameters["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "command"));
    }
}
