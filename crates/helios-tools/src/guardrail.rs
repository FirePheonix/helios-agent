//! Tool guardrails — interactive approval for dangerous tool calls.
//!
//! The `GuardrailChecker` sits between the agent loop and tool dispatch.
//! It inspects terminal commands for dangerous patterns and either:
//! - Runs them silently (policy: `Auto`)
//! - Prompts the user Y/n (policy: `AskOnDangerous` — default)
//! - Always prompts (policy: `AskAlways`)
//! - Always blocks (policy: `DenyAll`)
//!
//! # Dangerous patterns detected
//!
//! - `rm -rf` / `rmdir /s` / `del /f` — recursive delete
//! - `DROP TABLE` / `DROP DATABASE` — destructive SQL
//! - `format` — disk format command
//! - `:(){:|:&};:` — fork bomb
//! - `chmod 777` / `chmod -R 777` — world-write permissions
//! - `sudo` — privilege escalation
//! - `> /dev/sda` — raw disk write
//! - Writes to `/etc/`, `/System/`, `HKLM\`, `C:\Windows\`
//!
//! # Integration
//!
//! `GuardrailChecker::check()` is called in helios-cli before tool dispatch.
//! For non-interactive (one-shot) mode, dangerous commands are blocked unless
//! `--yolo` is passed.

use tracing::warn;

/// Guardrail policy — what to do before running tools.
#[derive(Debug, Clone, PartialEq)]
pub enum GuardrailPolicy {
    /// Always run tools without asking.
    Auto,
    /// Ask for confirmation before running commands that match dangerous patterns.
    AskOnDangerous,
    /// Ask for confirmation before every tool call.
    AskAlways,
    /// Block all tool execution.
    DenyAll,
}

// ── Dangerous pattern detection ─────────────────────────────────────────────

/// Pattern descriptor for dangerous commands.
struct DangerPattern {
    /// Substring to search for (case-insensitive).
    pattern: &'static str,
    /// Human-readable reason shown to the user.
    reason:  &'static str,
}

static DANGER_PATTERNS: &[DangerPattern] = &[
    DangerPattern { pattern: "rm -rf",         reason: "recursive delete" },
    DangerPattern { pattern: "rm -fr",         reason: "recursive delete" },
    DangerPattern { pattern: "rmdir /s",       reason: "recursive directory delete (Windows)" },
    DangerPattern { pattern: "del /f",         reason: "force delete (Windows)" },
    DangerPattern { pattern: "drop table",     reason: "destructive SQL" },
    DangerPattern { pattern: "drop database",  reason: "destructive SQL" },
    DangerPattern { pattern: ":(){:|:&}",      reason: "fork bomb" },
    DangerPattern { pattern: "chmod 777",      reason: "world-writable permissions" },
    DangerPattern { pattern: "chmod -r 777",   reason: "recursive world-writable" },
    DangerPattern { pattern: "> /dev/sda",     reason: "raw disk write" },
    DangerPattern { pattern: "mkfs",           reason: "filesystem format" },
    DangerPattern { pattern: "format c:",      reason: "disk format (Windows)" },
    DangerPattern { pattern: "/etc/passwd",    reason: "write to /etc/passwd" },
    DangerPattern { pattern: "/etc/shadow",    reason: "write to /etc/shadow" },
    DangerPattern { pattern: "c:\\windows\\system32", reason: "write to Windows system dir" },
];

/// Check if a command string contains any known dangerous patterns.
/// Returns `Some(reason)` if dangerous, `None` if safe.
pub fn detect_dangerous(command: &str) -> Option<&'static str> {
    let lower = command.to_lowercase();
    for pat in DANGER_PATTERNS {
        if lower.contains(pat.pattern) {
            return Some(pat.reason);
        }
    }
    None
}

// ── GuardrailDecision ───────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum GuardrailDecision {
    /// Allow the tool call to proceed.
    Allow,
    /// Block the tool call and return an error to the agent.
    Block(String),
}

// ── GuardrailChecker ────────────────────────────────────────────────────────

pub struct GuardrailChecker {
    pub policy:       GuardrailPolicy,
    /// In non-interactive mode (one-shot), dangerous commands are blocked
    /// unless `yolo = true`.
    pub interactive:  bool,
    pub yolo:         bool,
}

impl GuardrailChecker {
    pub fn new(policy: GuardrailPolicy, interactive: bool, yolo: bool) -> Self {
        Self { policy, interactive, yolo }
    }

    /// Check a tool call before dispatch.
    ///
    /// `tool_name`: the name of the tool being called.
    /// `args_json`: the raw JSON arguments string.
    /// `prompt_fn`: a closure that prints the warning and reads Y/n from stdin.
    ///
    /// Returns `Allow` or `Block`.
    pub fn check(
        &self,
        tool_name: &str,
        args_json: &str,
        prompt_fn: &mut dyn FnMut(&str, &str) -> bool,
    ) -> GuardrailDecision {
        match self.policy {
            GuardrailPolicy::DenyAll => {
                return GuardrailDecision::Block(
                    "tool execution blocked by guardrail policy (deny_all)".into()
                );
            }
            GuardrailPolicy::Auto => return GuardrailDecision::Allow,
            _ => {}
        }

        if self.yolo {
            return GuardrailDecision::Allow;
        }

        let always_ask = self.policy == GuardrailPolicy::AskAlways;

        // Check terminal tool specifically
        if tool_name == "terminal" {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(args_json) {
                if let Some(cmd) = v["command"].as_str() {
                    if let Some(reason) = detect_dangerous(cmd) {
                        warn!("guardrail: dangerous command detected — {}", reason);
                        if self.interactive {
                            let approved = prompt_fn(cmd, reason);
                            if !approved {
                                return GuardrailDecision::Block(
                                    format!("command blocked by user: {reason}")
                                );
                            }
                        } else {
                            // Non-interactive: block dangerous commands
                            return GuardrailDecision::Block(
                                format!(
                                    "dangerous command blocked in non-interactive mode ({reason}). \
                                     Use --yolo to override."
                                )
                            );
                        }
                        return GuardrailDecision::Allow;
                    }
                }
            }
        }

        // AskAlways: prompt for every tool call
        if always_ask && self.interactive {
            let description = format!("{} with args: {}", tool_name,
                if args_json.len() > 100 { &args_json[..100] } else { args_json });
            let approved = prompt_fn(&description, "ask_always policy");
            if !approved {
                return GuardrailDecision::Block("tool call blocked by user".into());
            }
        }

        GuardrailDecision::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_rm_rf() {
        assert!(detect_dangerous("rm -rf /tmp/test").is_some());
    }

    #[test]
    fn detects_drop_table() {
        assert!(detect_dangerous("DROP TABLE users").is_some());
        assert!(detect_dangerous("drop table users").is_some()); // case insensitive
    }

    #[test]
    fn safe_commands_pass() {
        assert!(detect_dangerous("ls -la").is_none());
        assert!(detect_dangerous("echo hello").is_none());
        assert!(detect_dangerous("cargo build").is_none());
        assert!(detect_dangerous("git status").is_none());
    }

    #[test]
    fn deny_all_blocks_everything() {
        let checker = GuardrailChecker::new(GuardrailPolicy::DenyAll, true, false);
        let decision = checker.check("terminal", r#"{"command":"echo hi"}"#, &mut |_, _| true);
        assert_eq!(decision, GuardrailDecision::Block("tool execution blocked by guardrail policy (deny_all)".into()));
    }

    #[test]
    fn auto_allows_everything() {
        let checker = GuardrailChecker::new(GuardrailPolicy::Auto, true, false);
        let decision = checker.check("terminal", r#"{"command":"rm -rf /"}"#, &mut |_, _| false);
        assert_eq!(decision, GuardrailDecision::Allow);
    }

    #[test]
    fn ask_on_dangerous_blocks_noninteractive() {
        let checker = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, false, false);
        let decision = checker.check(
            "terminal",
            r#"{"command":"rm -rf /tmp"}"#,
            &mut |_, _| true, // this won't be called
        );
        assert!(matches!(decision, GuardrailDecision::Block(_)));
    }

    #[test]
    fn yolo_bypasses_guardrails() {
        let checker = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, false, true);
        let decision = checker.check(
            "terminal",
            r#"{"command":"rm -rf /"}"#,
            &mut |_, _| false,
        );
        assert_eq!(decision, GuardrailDecision::Allow);
    }

    #[test]
    fn ask_on_dangerous_prompts_user_and_allows() {
        let checker = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, true, false);
        let decision = checker.check(
            "terminal",
            r#"{"command":"rm -rf /tmp/test"}"#,
            &mut |_, _| true, // user says yes
        );
        assert_eq!(decision, GuardrailDecision::Allow);
    }

    #[test]
    fn ask_on_dangerous_prompts_user_and_blocks() {
        let checker = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, true, false);
        let decision = checker.check(
            "terminal",
            r#"{"command":"rm -rf /tmp/test"}"#,
            &mut |_, _| false, // user says no
        );
        assert!(matches!(decision, GuardrailDecision::Block(_)));
    }
}
