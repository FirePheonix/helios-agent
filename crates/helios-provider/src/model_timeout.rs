//! Per-model HTTP timeout registry.
//!
//! Reasoning models (o1, o3, DeepSeek R1, Claude with extended thinking) can
//! spend minutes in the thinking phase before the first token arrives. A generic
//! 300-second timeout is too short for o3 and too long for a fast chat model.
//!
//! # Defaults by family
//!
//! | Model family                  | Timeout |
//! |-------------------------------|---------|
//! | o1, o1-mini, o1-preview       | 600s    |
//! | o3, o3-mini                   | 900s    |
//! | o4-mini                       | 900s    |
//! | DeepSeek R1 / R1-distill      | 600s    |
//! | Claude 3.7 / opus thinking    | 600s    |
//! | Grok-3 reasoning              | 600s    |
//! | Everything else               | 300s    |
//!
//! Override any model with the `HELIOS_REQUEST_TIMEOUT_SECS` environment variable.

use std::time::Duration;

/// Return the request timeout for the given model identifier.
///
/// The check is a prefix/substring match against well-known model names — it
/// does not need to be exhaustive; unknown models fall back to 300 seconds.
pub fn request_timeout(model: &str) -> Duration {
    // Environment variable override (per-session, any model)
    if let Ok(v) = std::env::var("HELIOS_REQUEST_TIMEOUT_SECS") {
        if let Ok(n) = v.parse::<u64>() {
            return Duration::from_secs(n);
        }
    }

    let m = model.to_lowercase();

    // o3 family — very deep reasoning, needs up to 15 minutes
    if m.starts_with("o3") || m.contains("/o3") || m.contains("o4-mini") {
        return Duration::from_secs(900);
    }

    // o1 family
    if m.starts_with("o1") || m.contains("/o1") {
        return Duration::from_secs(600);
    }

    // DeepSeek R1 and distillations
    if m.contains("deepseek-r1") || m.contains("deepseek_r1") {
        return Duration::from_secs(600);
    }

    // Claude extended thinking (3.7 sonnet, claude-opus-4)
    if m.contains("claude-3-7") || m.contains("claude-opus-4") {
        return Duration::from_secs(600);
    }

    // Grok reasoning models
    if m.contains("grok-3") && m.contains("think") {
        return Duration::from_secs(600);
    }

    // Default for all other models (chat, instruct, fast models)
    Duration::from_secs(300)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o3_gets_900s() {
        assert_eq!(request_timeout("o3"), Duration::from_secs(900));
        assert_eq!(request_timeout("o3-mini"), Duration::from_secs(900));
        assert_eq!(request_timeout("openai/o3"), Duration::from_secs(900));
    }

    #[test]
    fn o1_gets_600s() {
        assert_eq!(request_timeout("o1"), Duration::from_secs(600));
        assert_eq!(request_timeout("o1-mini"), Duration::from_secs(600));
        assert_eq!(request_timeout("o1-preview"), Duration::from_secs(600));
    }

    #[test]
    fn deepseek_r1_gets_600s() {
        assert_eq!(request_timeout("deepseek-r1"), Duration::from_secs(600));
        assert_eq!(request_timeout("deepseek-r1-distill-llama-70b"), Duration::from_secs(600));
    }

    #[test]
    fn claude_opus_thinking_gets_600s() {
        assert_eq!(request_timeout("claude-opus-4-5"), Duration::from_secs(600));
        assert_eq!(request_timeout("claude-3-7-sonnet-20250219"), Duration::from_secs(600));
    }

    #[test]
    fn default_chat_model_gets_300s() {
        assert_eq!(request_timeout("gpt-4o"), Duration::from_secs(300));
        assert_eq!(request_timeout("llama3.2"), Duration::from_secs(300));
        assert_eq!(request_timeout("gemini-2.5-flash"), Duration::from_secs(300));
        assert_eq!(request_timeout("claude-3-5-sonnet"), Duration::from_secs(300));
    }
}
