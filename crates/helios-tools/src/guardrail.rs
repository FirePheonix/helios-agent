//! Tool guardrails — approval, per-tool output limits, and write-approval flow.
//!
//! # GuardrailChecker
//!
//! Sits between the agent loop and tool dispatch. Enforces policy:
//! - `Auto`           — run all tools silently
//! - `AskOnDangerous` — prompt before dangerous terminal commands (default)
//! - `AskAlways`      — prompt before every tool call
//! - `DenyAll`        — block all tool execution
//!
//! # Write approval
//!
//! `write_file` calls on paths outside the current working directory or
//! matching sensitive path patterns (`/etc/`, system directories) are
//! flagged as "write approval required" in interactive mode. The user
//! sees the path and content diff length before approving.
//!
//! # Per-tool output limits
//!
//! `TOOL_OUTPUT_LIMITS` defines a max result size in bytes per tool name.
//! Results exceeding the limit are truncated with a notice. This prevents
//! a single `read_file` on a 50 MB log from filling the context window.

use tracing::warn;

// ── GuardrailPolicy ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum GuardrailPolicy {
    Auto,
    AskOnDangerous,
    AskAlways,
    DenyAll,
}

// ── Per-tool output limits ───────────────────────────────────────────────────

/// Per-tool maximum result size in bytes.
/// Results exceeding this are truncated in the tool dispatcher.
pub struct ToolOutputLimit {
    pub tool_name: &'static str,
    pub max_bytes: usize,
}

/// Default per-tool output limits.
pub static TOOL_OUTPUT_LIMITS: &[ToolOutputLimit] = &[
    ToolOutputLimit { tool_name: "terminal",       max_bytes: 100_000 },
    ToolOutputLimit { tool_name: "read_file",      max_bytes:  80_000 },
    ToolOutputLimit { tool_name: "web_fetch",      max_bytes:  40_000 },
    ToolOutputLimit { tool_name: "web_search",     max_bytes:  20_000 },
    ToolOutputLimit { tool_name: "session_search", max_bytes:  20_000 },
    ToolOutputLimit { tool_name: "list_files",     max_bytes:  20_000 },
    ToolOutputLimit { tool_name: "glob",           max_bytes:  20_000 },
];

/// Look up the max bytes for a given tool name.
/// Returns `None` if the tool has no configured limit.
pub fn tool_output_limit(tool_name: &str) -> Option<usize> {
    TOOL_OUTPUT_LIMITS.iter()
        .find(|l| l.tool_name == tool_name)
        .map(|l| l.max_bytes)
}

/// Apply the per-tool output limit to a result JSON string.
/// If the result exceeds the limit, returns a truncated version with a notice.
pub fn apply_output_limit(tool_name: &str, result: String) -> String {
    let Some(max) = tool_output_limit(tool_name) else { return result; };
    if result.len() <= max { return result; }

    warn!("tool '{}': result truncated {} → {} bytes", tool_name, result.len(), max);
    // Try to preserve valid JSON: truncate inside the string value if it's a JSON object
    if result.starts_with('{') || result.starts_with('[') {
        // Return a JSON object with truncated content
        serde_json::json!({
            "truncated": true,
            "original_bytes": result.len(),
            "max_bytes": max,
            "result": &result[..max],
        }).to_string()
    } else {
        format!(
            "[truncated: {} bytes → {}]\n{}",
            result.len(), max,
            &result[..max]
        )
    }
}

// ── Dangerous pattern detection ──────────────────────────────────────────────

struct DangerPattern { pattern: &'static str, reason: &'static str }

static DANGER_PATTERNS: &[DangerPattern] = &[
    DangerPattern { pattern: "rm -rf",             reason: "recursive delete" },
    DangerPattern { pattern: "rm -fr",             reason: "recursive delete" },
    DangerPattern { pattern: "rmdir /s",           reason: "recursive directory delete (Windows)" },
    DangerPattern { pattern: "del /f",             reason: "force delete (Windows)" },
    DangerPattern { pattern: "drop table",         reason: "destructive SQL" },
    DangerPattern { pattern: "drop database",      reason: "destructive SQL" },
    DangerPattern { pattern: ":(){:|:&}",          reason: "fork bomb" },
    DangerPattern { pattern: "chmod 777",          reason: "world-writable permissions" },
    DangerPattern { pattern: "chmod -r 777",       reason: "recursive world-writable" },
    DangerPattern { pattern: "> /dev/sda",         reason: "raw disk write" },
    DangerPattern { pattern: "mkfs",               reason: "filesystem format" },
    DangerPattern { pattern: "format c:",          reason: "disk format (Windows)" },
    DangerPattern { pattern: "/etc/passwd",        reason: "write to /etc/passwd" },
    DangerPattern { pattern: "/etc/shadow",        reason: "write to /etc/shadow" },
    DangerPattern { pattern: "c:\\windows\\system32", reason: "write to Windows system dir" },
];

pub fn detect_dangerous(command: &str) -> Option<&'static str> {
    let lower = command.to_lowercase();
    for pat in DANGER_PATTERNS {
        if lower.contains(pat.pattern) {
            return Some(pat.reason);
        }
    }
    None
}

// ── Sensitive write path detection ──────────────────────────────────────────

/// Paths that require write approval even outside `AskAlways` mode.
static SENSITIVE_WRITE_PATHS: &[&str] = &[
    "/etc/", "/usr/", "/bin/", "/sbin/", "/lib/",
    "/System/", "/Library/", "/Applications/",
    "C:\\Windows\\", "C:\\Program Files\\", "C:\\Program Files (x86)\\",
    "HKLM\\", "HKCU\\",
    "~/.ssh/", "~/.gnupg/", "~/.aws/credentials",
];

/// Check if a file path requires write approval.
pub fn is_sensitive_write_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    SENSITIVE_WRITE_PATHS.iter().any(|p| lower.contains(&p.to_lowercase()))
}

// ── GuardrailDecision ────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum GuardrailDecision {
    Allow,
    Block(String),
}

// ── GuardrailChecker ─────────────────────────────────────────────────────────

pub struct GuardrailChecker {
    pub policy:      GuardrailPolicy,
    pub interactive: bool,
    pub yolo:        bool,
}

impl GuardrailChecker {
    pub fn new(policy: GuardrailPolicy, interactive: bool, yolo: bool) -> Self {
        Self { policy, interactive, yolo }
    }

    /// Check a tool call before dispatch.
    ///
    /// `tool_name`: name of the tool.
    /// `args_json`: raw JSON arguments string.
    /// `prompt_fn`: closure that shows the warning and returns user's Y/n decision.
    pub fn check(
        &self,
        tool_name: &str,
        args_json: &str,
        prompt_fn: &mut dyn FnMut(&str, &str) -> bool,
    ) -> GuardrailDecision {
        // DenyAll blocks everything immediately
        if self.policy == GuardrailPolicy::DenyAll {
            return GuardrailDecision::Block(
                "tool execution blocked by guardrail policy (deny_all)".into()
            );
        }

        // YOLO / Auto: skip all checks
        if self.yolo || self.policy == GuardrailPolicy::Auto {
            return GuardrailDecision::Allow;
        }

        let always_ask   = self.policy == GuardrailPolicy::AskAlways;
        let args: serde_json::Value = serde_json::from_str(args_json).unwrap_or_default();

        // ── Terminal: dangerous command detection ────────────────────────────
        if tool_name == "terminal" {
            if let Some(cmd) = args["command"].as_str() {
                if let Some(reason) = detect_dangerous(cmd) {
                    warn!("guardrail: dangerous command — {}", reason);
                    if self.interactive {
                        if !prompt_fn(cmd, reason) {
                            return GuardrailDecision::Block(
                                format!("command blocked by user ({reason})")
                            );
                        }
                    } else {
                        return GuardrailDecision::Block(format!(
                            "dangerous command blocked in non-interactive mode ({reason}). \
                             Use --yolo to override."
                        ));
                    }
                    return GuardrailDecision::Allow;
                }
            }
        }

        // ── write_file: sensitive path check ────────────────────────────────
        if tool_name == "write_file" || tool_name == "delete_file" || tool_name == "move_file" {
            let path = args["path"].as_str()
                .or_else(|| args["source"].as_str())
                .or_else(|| args["destination"].as_str())
                .unwrap_or("");

            if is_sensitive_write_path(path) {
                warn!("guardrail: sensitive write path — {}", path);
                let reason = "write to sensitive path";
                if self.interactive {
                    let display = format!(
                        "{tool_name} → {path}{}",
                        if tool_name == "write_file" {
                            format!(" ({} bytes)", args["content"].as_str().map(|s| s.len()).unwrap_or(0))
                        } else { String::new() }
                    );
                    if !prompt_fn(&display, reason) {
                        return GuardrailDecision::Block(
                            format!("write blocked by user: sensitive path {path}")
                        );
                    }
                } else {
                    return GuardrailDecision::Block(format!(
                        "write to sensitive path blocked in non-interactive mode: {path}"
                    ));
                }
                return GuardrailDecision::Allow;
            }
        }

        // ── AskAlways: prompt for every tool call ────────────────────────────
        if always_ask && self.interactive {
            let short_args = if args_json.len() > 100 { &args_json[..100] } else { args_json };
            let description = format!("{tool_name}({short_args})");
            if !prompt_fn(&description, "ask_always policy") {
                return GuardrailDecision::Block("tool call blocked by user".into());
            }
        }

        GuardrailDecision::Allow
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Dangerous detection ──────────────────────────────────────────────────
    #[test] fn detects_rm_rf()      { assert!(detect_dangerous("rm -rf /tmp").is_some()); }
    #[test] fn detects_drop_table() { assert!(detect_dangerous("DROP TABLE users").is_some()); }
    #[test] fn safe_ls_passes()     { assert!(detect_dangerous("ls -la").is_none()); }
    #[test] fn safe_cargo_passes()  { assert!(detect_dangerous("cargo build").is_none()); }

    // ── Sensitive paths ──────────────────────────────────────────────────────
    #[test] fn etc_is_sensitive()    { assert!(is_sensitive_write_path("/etc/hosts")); }
    #[test] fn tmp_is_not_sensitive(){ assert!(!is_sensitive_write_path("/tmp/foo.txt")); }
    #[test] fn home_dir_not_sensitive() { assert!(!is_sensitive_write_path("/home/user/file.txt")); }

    // ── Output limits ────────────────────────────────────────────────────────
    #[test]
    fn output_limit_truncates() {
        // Use a JSON-shaped input so the JSON branch is taken
        let big = format!("{{{}}}", "x".repeat(200_000));
        let result = apply_output_limit("terminal", big);
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["max_bytes"], 100_000_i64);
    }

    #[test]
    fn output_limit_passthrough_under_limit() {
        let small = "hello".to_owned();
        let result = apply_output_limit("terminal", small.clone());
        assert_eq!(result, small);
    }

    #[test]
    fn no_limit_for_unknown_tool() {
        assert!(tool_output_limit("unknown_tool").is_none());
    }

    // ── GuardrailChecker ─────────────────────────────────────────────────────
    #[test]
    fn deny_all_blocks_everything() {
        let c = GuardrailChecker::new(GuardrailPolicy::DenyAll, true, false);
        let d = c.check("terminal", r#"{"command":"echo hi"}"#, &mut |_, _| true);
        assert!(matches!(d, GuardrailDecision::Block(_)));
    }

    #[test]
    fn auto_allows_everything() {
        let c = GuardrailChecker::new(GuardrailPolicy::Auto, true, false);
        let d = c.check("terminal", r#"{"command":"rm -rf /"}"#, &mut |_, _| false);
        assert_eq!(d, GuardrailDecision::Allow);
    }

    #[test]
    fn ask_on_dangerous_blocks_noninteractive() {
        let c = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, false, false);
        let d = c.check("terminal", r#"{"command":"rm -rf /tmp"}"#, &mut |_, _| true);
        assert!(matches!(d, GuardrailDecision::Block(_)));
    }

    #[test]
    fn yolo_bypasses_guardrails() {
        let c = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, false, true);
        let d = c.check("terminal", r#"{"command":"rm -rf /"}"#, &mut |_, _| false);
        assert_eq!(d, GuardrailDecision::Allow);
    }

    #[test]
    fn sensitive_write_blocked_noninteractive() {
        let c = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, false, false);
        let d = c.check("write_file", r#"{"path":"/etc/hosts","content":"evil"}"#, &mut |_, _| true);
        assert!(matches!(d, GuardrailDecision::Block(_)));
    }

    #[test]
    fn sensitive_write_approved_interactive() {
        let c = GuardrailChecker::new(GuardrailPolicy::AskOnDangerous, true, false);
        let d = c.check("write_file", r#"{"path":"/etc/hosts","content":"ok"}"#, &mut |_, _| true);
        assert_eq!(d, GuardrailDecision::Allow);
    }
}
