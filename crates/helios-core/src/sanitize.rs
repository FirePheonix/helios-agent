//! Message sanitization — cleans messages before sending to the API.
//!
//! Providers return malformed content in the real world. Without sanitization,
//! these cause JSON parse errors, 400s, or silent model confusion.
//!
//! # What is sanitized
//!
//! 1. **Surrogate characters** (U+D800–U+DFFF) — lone surrogates are invalid
//!    UTF-8 / JSON. Some Windows terminal output and some provider responses
//!    contain them. Replaced with U+FFFD.
//!
//! 2. **Tool argument JSON repair** — if `FunctionCall.arguments` is not valid
//!    JSON, try to extract the first `{...}` object before giving up. Providers
//!    occasionally emit `"arguments": "{\n  \"key\": \"val\"\n}"` which is
//!    valid, but also sometimes `"arguments": "key=val"` which is not.
//!
//! 3. **Empty content + tool_calls** — Anthropic rejects assistant messages
//!    where `content = ""` and `tool_calls` is non-empty. Replace `""` with
//!    `null` (omit the content field) in that case.
//!
//! 4. **Stale large tool results** — tool results > 40 KB that are more than
//!    `stale_after` messages ago are replaced with a truncation notice.
//!    Prevents a single large `read_file` result from filling the context window
//!    for the rest of the session.

use tracing::warn;
use crate::types::{Message, Role, Content};

// ── Public API ──────────────────────────────────────────────────────────────

/// Sanitize a slice of messages in place before building a wire request.
///
/// Should be called from `Agent::build_wire_messages()` or equivalent.
pub fn sanitize_messages(messages: &mut Vec<Message>) {
    let len = messages.len();
    for (i, msg) in messages.iter_mut().enumerate() {
        // 1. Surrogate repair in text content
        repair_surrogates_in_content(msg);

        // 2. Tool argument JSON repair
        if let Some(ref mut calls) = msg.tool_calls {
            for call in calls.iter_mut() {
                call.function.arguments =
                    repair_tool_arguments(&call.function.arguments, &call.function.name);
            }
        }

        // 3. Empty content + tool_calls → null content
        if msg.role == Role::Assistant {
            if let Some(ref calls) = msg.tool_calls {
                if !calls.is_empty() && msg.content.as_text().is_empty() {
                    msg.api_content = Some(String::new()); // will be serialized as null via to_wire
                }
            }
        }

        // 4. Stale large tool results → truncation notice
        // Only for tool messages more than 20 messages ago
        if msg.role == Role::Tool {
            let age = len - i;
            if age > 20 {
                let content = msg.content.as_text();
                if content.len() > 40_000 {
                    let notice = format!(
                        "[Tool result truncated — {} chars, shown in earlier context]",
                        content.len()
                    );
                    msg.content = Content::Text(notice);
                }
            }
        }
    }
}

// ── Surrogate repair ────────────────────────────────────────────────────────

fn repair_surrogates_in_content(msg: &mut Message) {
    let text = msg.content.as_text().to_owned();
    if text.chars().any(is_surrogate) {
        let repaired = text.chars()
            .map(|c| if is_surrogate(c) { '\u{FFFD}' } else { c })
            .collect();
        msg.content = Content::Text(repaired);
    }
}

fn is_surrogate(c: char) -> bool {
    let n = c as u32;
    (0xD800..=0xDFFF).contains(&n)
}

// ── Tool argument repair ────────────────────────────────────────────────────

/// Attempt to repair tool call arguments that are not valid JSON.
///
/// Strategy:
/// 1. If it parses as JSON already — return as-is.
/// 2. Try to find the first `{...}` block and parse that.
/// 3. Try to find the first `[...]` block.
/// 4. Give up and return `"{}"` with a warning.
pub fn repair_tool_arguments(args: &str, tool_name: &str) -> String {
    // Fast path: already valid
    if serde_json::from_str::<serde_json::Value>(args).is_ok() {
        return args.to_owned();
    }

    if args.trim().is_empty() {
        return "{}".to_owned();
    }

    // Try extracting first {...}
    if let Some(extracted) = extract_first_brace_block(args, '{', '}') {
        if serde_json::from_str::<serde_json::Value>(&extracted).is_ok() {
            warn!("tool '{}': repaired malformed arguments (extracted object)", tool_name);
            return extracted;
        }
    }

    // Try extracting first [...]
    if let Some(extracted) = extract_first_brace_block(args, '[', ']') {
        if serde_json::from_str::<serde_json::Value>(&extracted).is_ok() {
            warn!("tool '{}': repaired malformed arguments (extracted array)", tool_name);
            return extracted;
        }
    }

    warn!("tool '{}': could not repair arguments '{}' — using {{}}", tool_name, &args[..args.len().min(80)]);
    "{}".to_owned()
}

fn extract_first_brace_block(s: &str, open: char, close: char) -> Option<String> {
    let start = s.find(open)?;
    let mut depth = 0i32;
    let mut end   = None;
    for (i, c) in s[start..].char_indices() {
        if c == open  { depth += 1; }
        if c == close { depth -= 1; }
        if depth == 0 { end = Some(start + i + c.len_utf8()); break; }
    }
    end.map(|e| s[start..e].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_json_passthrough() {
        let r = repair_tool_arguments(r#"{"key":"val"}"#, "t");
        assert_eq!(r, r#"{"key":"val"}"#);
    }

    #[test]
    fn empty_args_returns_empty_object() {
        assert_eq!(repair_tool_arguments("", "t"), "{}");
        assert_eq!(repair_tool_arguments("   ", "t"), "{}");
    }

    #[test]
    fn extracts_json_from_prefix_text() {
        let r = repair_tool_arguments(r#"here is the json: {"a":1}"#, "t");
        assert_eq!(r, r#"{"a":1}"#);
    }

    #[test]
    fn extracts_json_array() {
        let r = repair_tool_arguments(r#"result: [1,2,3]"#, "t");
        assert_eq!(r, "[1,2,3]");
    }

    #[test]
    fn unfixable_falls_back_to_empty_object() {
        let r = repair_tool_arguments("key=val&other=thing", "t");
        assert_eq!(r, "{}");
    }

    #[test]
    fn surrogate_detection() {
        // is_surrogate checks U+D800..U+DFFF range via numeric cast
        // We can't construct those chars safely in Rust, so test boundary values
        assert!(!is_surrogate('\u{D7FF}')); // just below surrogate range
        assert!(!is_surrogate('\u{E000}')); // just above surrogate range
        assert!(!is_surrogate('A'));
        assert!(!is_surrogate('\u{FFFD}'));
    }

    #[test]
    fn stale_large_tool_result_truncated() {
        let mut msgs: Vec<Message> = Vec::new();
        // Need tool result age > 20, so add 21+ messages AFTER it
        // age = len - i (0-indexed), tool at index 0, then 21 fillers after it
        let big_result = "x".repeat(50_000);
        msgs.push(Message::tool_result("c1", "read_file", big_result));
        for _ in 0..21 {
            msgs.push(Message::user("filler"));
        }
        sanitize_messages(&mut msgs);
        let first = &msgs[0];
        assert!(first.content.as_text().contains("truncated"),
            "expected truncation notice, got: {}", first.content.as_text());
    }

    #[test]
    fn recent_large_tool_result_not_truncated() {
        let mut msgs: Vec<Message> = Vec::new();
        let big_result = "x".repeat(50_000);
        msgs.push(Message::tool_result("c1", "read_file", big_result.clone()));
        sanitize_messages(&mut msgs);
        // Only 1 message, well within the 20-message age window
        assert_eq!(msgs[0].content.as_text().len(), 50_000);
    }
}
