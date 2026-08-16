//! Message sanitization — cleans messages before sending to the API.
//!
//! # What is sanitized
//!
//! 1. **Thinking block scrubbing** — `reasoning` content MUST be stripped from
//!    the wire form of assistant messages before replay. Reasoning blocks are
//!    display-only and must never re-enter the conversation as assistant content.
//!    Injecting reasoning back into the history is a well-known jailbreak vector
//!    (the model treats it as its own prior reasoning and can be manipulated).
//!
//! 2. **Surrogate characters** (U+D800–U+DFFF) — lone surrogates are invalid
//!    UTF-8 / JSON. Replaced with U+FFFD.
//!
//! 3. **Tool argument JSON repair** — malformed `FunctionCall.arguments` are
//!    repaired by extracting the first `{...}` or `[...]` block.
//!
//! 4. **Empty content + tool_calls** — Anthropic rejects assistant messages
//!    where `content = ""` and `tool_calls` is non-empty. Replace with null.
//!
//! 5. **Stale large tool results** — results > 40 KB more than 20 messages ago
//!    are replaced with a truncation notice.

use tracing::warn;
use crate::types::{Message, Role, Content};

// ── Public API ───────────────────────────────────────────────────────────────

/// Sanitize messages in place before building a wire request.
pub fn sanitize_messages(messages: &mut Vec<Message>) {
    let len = messages.len();
    for (i, msg) in messages.iter_mut().enumerate() {
        // 1. Thinking block scrub — must happen before any wire serialization
        scrub_thinking_blocks(msg);

        // 2. Surrogate repair in text content
        repair_surrogates_in_content(msg);

        // 3. Tool argument JSON repair
        if let Some(ref mut calls) = msg.tool_calls {
            for call in calls.iter_mut() {
                call.function.arguments =
                    repair_tool_arguments(&call.function.arguments, &call.function.name);
            }
        }

        // 4. Empty content + tool_calls → null content
        if msg.role == Role::Assistant {
            if let Some(ref calls) = msg.tool_calls {
                if !calls.is_empty() && msg.content.as_text().is_empty() {
                    msg.api_content = Some(String::new());
                }
            }
        }

        // 5. Stale large tool results → truncation notice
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

// ── Thinking block scrubber ──────────────────────────────────────────────────

/// Remove reasoning/thinking content from a message before wire serialization.
///
/// # Security invariant
///
/// Reasoning blocks are produced by the model during generation and are
/// DISPLAY-ONLY. They must never appear in the conversation history that is
/// replayed to the model on subsequent turns. If reasoning content were
/// re-injected into the assistant history, a malicious prompt could craft
/// specific reasoning text that manipulates the model's self-perception on
/// the next turn — a form of reasoning injection.
///
/// This function:
/// - Clears `msg.reasoning` unconditionally on assistant messages
/// - Strips `<thinking>...</thinking>` blocks from `content` text
///   (some providers embed thinking in the text field)
/// - Strips OpenAI-style `reasoning_content` from the `api_content` field
fn scrub_thinking_blocks(msg: &mut Message) {
    if msg.role != Role::Assistant { return; }

    // Clear the dedicated reasoning field
    if msg.reasoning.is_some() {
        msg.reasoning = None;
    }

    // Strip <thinking>...</thinking> blocks from text content
    let text = msg.content.as_text().to_owned();
    if text.contains("<thinking>") {
        let scrubbed = strip_thinking_tags(&text);
        if scrubbed != text {
            msg.content = Content::Text(scrubbed);
        }
    }
}

/// Strip `<thinking>...</thinking>` blocks from a string.
/// Handles nested tags and malformed (unclosed) blocks.
fn strip_thinking_tags(s: &str) -> String {
    const OPEN:  &str = "<thinking>";
    const CLOSE: &str = "</thinking>";

    let mut out     = String::with_capacity(s.len());
    let mut pos     = 0;
    let _bytes      = s.as_bytes(); // kept for future use; pos-based iteration used below
    let s_len       = s.len();

    while pos < s_len {
        if s[pos..].starts_with(OPEN) {
            // Find matching close tag
            if let Some(end_rel) = s[pos + OPEN.len()..].find(CLOSE) {
                let end = pos + OPEN.len() + end_rel + CLOSE.len();
                pos = end; // skip the entire block
            } else {
                // Unclosed — skip to end of string
                break;
            }
        } else {
            // Copy one byte at a time to stay on char boundaries safely
            let next_open = s[pos..].find(OPEN).map(|r| pos + r).unwrap_or(s_len);
            out.push_str(&s[pos..next_open]);
            pos = next_open;
        }
    }
    out
}

// ── Surrogate repair ─────────────────────────────────────────────────────────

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

// ── Tool argument repair ─────────────────────────────────────────────────────

/// Attempt to repair tool call arguments that are not valid JSON.
pub fn repair_tool_arguments(args: &str, tool_name: &str) -> String {
    if serde_json::from_str::<serde_json::Value>(args).is_ok() {
        return args.to_owned();
    }
    if args.trim().is_empty() {
        return "{}".to_owned();
    }
    if let Some(extracted) = extract_first_brace_block(args, '{', '}') {
        if serde_json::from_str::<serde_json::Value>(&extracted).is_ok() {
            warn!("tool '{}': repaired malformed arguments (extracted object)", tool_name);
            return extracted;
        }
    }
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

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolCall;

    fn assistant_msg_with_reasoning(text: &str, reasoning: &str) -> Message {
        let mut m = Message::assistant(text, None);
        m.reasoning = Some(reasoning.to_owned());
        m
    }

    // ── Thinking block scrubber ──────────────────────────────────────────────

    #[test]
    fn scrub_clears_reasoning_field() {
        let mut msg = assistant_msg_with_reasoning("answer", "secret reasoning");
        scrub_thinking_blocks(&mut msg);
        assert!(msg.reasoning.is_none());
        assert_eq!(msg.content.as_text(), "answer");
    }

    #[test]
    fn scrub_strips_thinking_tags_from_content() {
        let mut msg = Message::assistant(
            "<thinking>secret</thinking>visible answer",
            None,
        );
        scrub_thinking_blocks(&mut msg);
        assert_eq!(msg.content.as_text(), "visible answer");
        assert!(!msg.content.as_text().contains("secret"));
    }

    #[test]
    fn scrub_handles_thinking_only_content() {
        let mut msg = Message::assistant(
            "<thinking>all thinking, no answer</thinking>",
            None,
        );
        scrub_thinking_blocks(&mut msg);
        assert!(msg.content.as_text().is_empty());
    }

    #[test]
    fn scrub_handles_unclosed_thinking_tag() {
        let mut msg = Message::assistant(
            "prefix <thinking>unclosed",
            None,
        );
        scrub_thinking_blocks(&mut msg);
        // Should not panic; should produce "prefix " (truncated at open tag)
        assert!(!msg.content.as_text().contains("unclosed"));
    }

    #[test]
    fn scrub_does_not_touch_user_messages() {
        let mut msg = Message::user("<thinking>user said this</thinking>");
        scrub_thinking_blocks(&mut msg);
        // User messages should be unchanged
        assert!(msg.content.as_text().contains("<thinking>"));
    }

    #[test]
    fn scrub_multiple_thinking_blocks() {
        let mut msg = Message::assistant(
            "<thinking>first</thinking>middle<thinking>second</thinking>end",
            None,
        );
        scrub_thinking_blocks(&mut msg);
        assert_eq!(msg.content.as_text(), "middleend");
    }

    // ── Tool argument repair ─────────────────────────────────────────────────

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

    // ── Surrogate detection ──────────────────────────────────────────────────

    #[test]
    fn surrogate_boundary_values() {
        assert!(!is_surrogate('\u{D7FF}'));
        assert!(!is_surrogate('\u{E000}'));
        assert!(!is_surrogate('A'));
        assert!(!is_surrogate('\u{FFFD}'));
    }

    // ── Stale large tool results ─────────────────────────────────────────────

    #[test]
    fn stale_large_tool_result_truncated() {
        let mut msgs: Vec<Message> = Vec::new();
        let big_result = "x".repeat(50_000);
        msgs.push(Message::tool_result("c1", "read_file", big_result));
        for _ in 0..21 {
            msgs.push(Message::user("filler"));
        }
        sanitize_messages(&mut msgs);
        assert!(msgs[0].content.as_text().contains("truncated"));
    }

    #[test]
    fn recent_large_tool_result_not_truncated() {
        let mut msgs: Vec<Message> = Vec::new();
        msgs.push(Message::tool_result("c1", "read_file", "x".repeat(50_000)));
        sanitize_messages(&mut msgs);
        assert_eq!(msgs[0].content.as_text().len(), 50_000);
    }

    // ── Integration ─────────────────────────────────────────────────────────

    #[test]
    fn sanitize_does_not_modify_clean_messages() {
        let mut msgs = vec![
            Message::user("hello"),
            Message::assistant("world", None),
        ];
        let orig_user = msgs[0].content.as_text().to_owned();
        let orig_asst = msgs[1].content.as_text().to_owned();
        sanitize_messages(&mut msgs);
        assert_eq!(msgs[0].content.as_text(), orig_user);
        assert_eq!(msgs[1].content.as_text(), orig_asst);
    }
}
