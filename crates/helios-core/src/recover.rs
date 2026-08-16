//! Error recovery — makes the agent loop resilient to common provider failures.
//!
//! # What this handles
//!
//! | Condition                | Action                                               |
//! |--------------------------|------------------------------------------------------|
//! | HTTP 429 rate limit      | Exponential backoff with jitter, up to max_retries   |
//! | Empty response (no text, no tools) | Inject nudge message, retry up to 3x    |
//! | Dropped tool calls       | `finish_reason=tool_calls` but 0 calls -> nudge+retry|
//! | Stream closed mid-turn   | Issue continuation prompt, retry once                |
//! | Provider error / 5xx     | Try fallback_model if configured, else propagate     |
//!
//! # User-facing error messages
//!
//! Every error that surfaces to the user goes through `user_facing_error()`,
//! which translates raw provider error strings into clear, actionable messages.

use std::time::Duration;
use tracing::{info, warn};

// ── Classification ──────────────────────────────────────────────────────────

/// What went wrong and what the agent should do about it.
#[derive(Debug, Clone, PartialEq)]
pub enum FailoverReason {
    /// HTTP 429 -- wait and retry with the same model.
    RateLimit,
    /// Provider returned HTTP 5xx or a network error -- try fallback or fail.
    ProviderError,
    /// Model returned empty text with no tool calls.
    EmptyResponse,
    /// Model set finish_reason=tool_calls but produced no tool call structs.
    DroppedToolCalls,
    /// SSE stream closed before a Done event was received.
    StreamInterrupted,
    /// Context window exceeded.
    ContextExceeded,
    /// Unrecognised / unrecoverable.
    Unknown,
}

impl FailoverReason {
    /// Short lowercase label for logging.
    pub fn label(&self) -> &'static str {
        match self {
            FailoverReason::RateLimit        => "rate_limit",
            FailoverReason::ProviderError    => "provider_error",
            FailoverReason::EmptyResponse    => "empty_response",
            FailoverReason::DroppedToolCalls => "dropped_tool_calls",
            FailoverReason::StreamInterrupted=> "stream_interrupted",
            FailoverReason::ContextExceeded  => "context_exceeded",
            FailoverReason::Unknown          => "unknown",
        }
    }
}

/// Map an anyhow error string to a `FailoverReason`.
pub fn classify_error(err: &anyhow::Error) -> FailoverReason {
    let msg = err.to_string().to_lowercase();

    if msg.contains("429") || msg.contains("rate limit") || msg.contains("too many requests")
        || msg.contains("throttl")
    {
        FailoverReason::RateLimit
    } else if msg.contains("context")
        && (msg.contains("too long") || msg.contains("window") || msg.contains("exceed"))
    {
        FailoverReason::ContextExceeded
    } else if msg.contains("502") || msg.contains("503") || msg.contains("500")
           || msg.contains("connection") || msg.contains("timeout") || msg.contains("eof")
           || msg.contains("service error")    // Bedrock generic
           || msg.contains("dispatch failure") // AWS SDK (GoAway, etc.)
           || msg.contains("io error")
           || msg.contains("goaway")           // HTTP/2 GoAway from Bedrock
           || msg.contains("stream error")     // HTTP/2 stream reset
    {
        FailoverReason::ProviderError
    } else {
        FailoverReason::Unknown
    }
}

// ── User-facing error formatting ─────────────────────────────────────────────

/// Translate a raw provider error into a clear, actionable message for the user.
///
/// This is what gets shown in the terminal -- not the raw SDK error string.
pub fn user_facing_error(err: &anyhow::Error, reason: &FailoverReason, retries_done: usize) -> String {
    let raw = err.to_string();

    match reason {
        FailoverReason::RateLimit => format!(
            "Rate limit hit after {} retries.\n\
             The provider is throttling requests -- this is a temporary limit.\n\
             Try again in 30-60 seconds, or switch to a different provider:\n  \
             helios -p anthropic  (if ANTHROPIC_API_KEY is set)\n  \
             helios -p openai     (if OPENAI_API_KEY is set)\n  \
             helios -p ollama     (local, no rate limits)",
            retries_done
        ),

        FailoverReason::ProviderError => {
            // Detect specific Bedrock GoAway / connection reset
            let is_goaway = raw.to_lowercase().contains("goaway")
                || raw.to_lowercase().contains("service error")
                || raw.to_lowercase().contains("dispatch failure");

            if is_goaway {
                format!(
                    "Provider connection reset after {} retries (Bedrock HTTP/2 GoAway).\n\
                     This usually means the AWS account hit a concurrent-session limit.\n\
                     Wait 30 seconds and try again, or break the task into smaller steps:\n  \
                     helios \"step 1: read file X\"\n  \
                     helios \"step 2: summarize the content\"",
                    retries_done
                )
            } else {
                format!(
                    "Provider error after {} retries: {}\n\
                     Check your API key, network connection, and provider status.\n\
                     Set HELIOS_LOG=debug for detailed error information.",
                    retries_done, summarize_raw_error(&raw)
                )
            }
        }

        FailoverReason::ContextExceeded => format!(
            "Context window exceeded.\n\
             The conversation is too long for this model.\n\
             Try: helios -m claude-opus-4-5 (200K context)\n\
             Or increase the compression threshold:\n  \
             [compression]\n  threshold_pct = 0.6  # compress earlier"
        ),

        FailoverReason::Unknown => format!(
            "Unexpected error: {}\n\
             Set HELIOS_LOG=debug for detailed information.",
            summarize_raw_error(&raw)
        ),

        // These are handled inline in agent.rs, not surfaced as terminal errors
        FailoverReason::EmptyResponse | FailoverReason::DroppedToolCalls => {
            "Model returned an empty or incomplete response after multiple retries.\n\
             Try rephrasing your prompt or breaking the task into smaller steps.".into()
        }

        FailoverReason::StreamInterrupted => {
            format!(
                "The response stream was interrupted {} time(s) and could not be recovered.\n\
                 This usually means a network issue or the provider closing the connection.\n\
                 Try again -- if it keeps happening, check your network or switch providers.",
                retries_done
            )
        }
    }
}

/// Strip SDK boilerplate from raw error strings, return the meaningful part.
fn summarize_raw_error(raw: &str) -> String {
    // Strip common AWS SDK prefixes
    let trimmed = raw
        .trim_start_matches("Bedrock error: ")
        .trim_start_matches("Provider error ")
        .trim_start_matches("dispatch failure: ")
        .trim_start_matches("service error")
        .trim();

    // If nothing meaningful remains, return a generic message
    if trimmed.is_empty() || trimmed == "service error" {
        "service error (no additional detail from provider)".into()
    } else {
        // Cap length for readability
        if trimmed.len() > 200 {
            format!("{}...", &trimmed[..200])
        } else {
            trimmed.to_owned()
        }
    }
}

// ── Recovery config ─────────────────────────────────────────────────────────

/// Configuration for error recovery behaviour.
#[derive(Debug, Clone)]
pub struct RecoveryConfig {
    /// Maximum provider-error retries (rate limits, 5xx, network errors).
    pub max_retries:       usize,
    /// Base delay (ms) for exponential backoff on rate limits.
    pub retry_base_ms:     u64,
    /// Maximum retries for empty / dropped-tool-call responses.
    pub max_nudge_retries: usize,
    /// Fallback model string -- tried once on terminal provider failure.
    /// Empty = no fallback (surface the error to the user).
    pub fallback_model:    String,
}

impl Default for RecoveryConfig {
    fn default() -> Self {
        Self {
            max_retries:       4,
            retry_base_ms:     500,
            max_nudge_retries: 3,
            fallback_model:    String::new(),
        }
    }
}

// ── Backoff ─────────────────────────────────────────────────────────────────

/// Compute sleep duration for retry `attempt` (1-indexed).
/// Formula: base * 2^(attempt-1) + jitter (+/-20%).
pub fn backoff_duration(attempt: usize, base_ms: u64) -> Duration {
    let exp = base_ms.saturating_mul(1u64 << (attempt - 1).min(6));
    let jitter_pct = if attempt % 2 == 0 { 1.2f64 } else { 0.85f64 };
    let ms = (exp as f64 * jitter_pct) as u64;
    Duration::from_millis(ms.min(30_000)) // cap at 30s
}

// ── Nudge messages ──────────────────────────────────────────────────────────

/// Injected when the model returns an empty response with no tool calls.
pub const EMPTY_RESPONSE_NUDGE: &str =
    "Your previous response was empty. Please provide your answer or \
     use a tool to continue.";

/// Injected when finish_reason=tool_calls but no tool calls were produced.
pub const DROPPED_TOOLCALL_NUDGE: &str =
    "You indicated you would use a tool but did not produce any tool calls. \
     Please either provide your answer in text or retry the tool call.";

/// Injected when the SSE stream was interrupted mid-response.
pub const CONTINUATION_NUDGE: &str =
    "Your previous response was cut off. Please continue from where you left off.";

// ── Recovery helpers ────────────────────────────────────────────────────────

/// Should we retry this error, and how many times?
pub fn should_retry(reason: &FailoverReason, attempt: usize, config: &RecoveryConfig) -> bool {
    match reason {
        FailoverReason::RateLimit | FailoverReason::ProviderError =>
            attempt <= config.max_retries,
        _ => false,
    }
}

/// Log a retrying message and sleep the appropriate backoff duration.
pub async fn sleep_backoff(reason: &FailoverReason, attempt: usize, config: &RecoveryConfig) {
    let dur = match reason {
        FailoverReason::RateLimit     => backoff_duration(attempt, config.retry_base_ms),
        FailoverReason::ProviderError => backoff_duration(attempt, config.retry_base_ms * 2),
        _ => Duration::from_millis(config.retry_base_ms),
    };
    // Use warn so the user sees these -- retries are always notable
    warn!(
        "retrying ({}/{}) after {:?} -- reason: {}",
        attempt,
        config.max_retries,
        dur,
        reason.label(),
    );
    tokio::time::sleep(dur).await;
}

/// Check if a turn result is an "empty response" that deserves a nudge.
pub fn is_empty_response(text: &str, tool_calls_count: usize, finish_reason: &str) -> bool {
    text.trim().is_empty() && tool_calls_count == 0
        && !finish_reason.contains("tool")
}

/// Check if finish_reason signals tool use but no tool calls were parsed.
pub fn is_dropped_tool_call(text: &str, tool_calls_count: usize, finish_reason: &str) -> bool {
    tool_calls_count == 0
        && (finish_reason == "tool_calls" || finish_reason == "tool_use")
        && text.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_rate_limit() {
        let e = anyhow::anyhow!("HTTP 429: Too Many Requests");
        assert_eq!(classify_error(&e), FailoverReason::RateLimit);
    }

    #[test]
    fn classify_throttle() {
        let e = anyhow::anyhow!("ThrottlingException: Rate exceeded");
        assert_eq!(classify_error(&e), FailoverReason::RateLimit);
    }

    #[test]
    fn classify_provider_error() {
        let e = anyhow::anyhow!("HTTP 503: Service Unavailable");
        assert_eq!(classify_error(&e), FailoverReason::ProviderError);
    }

    #[test]
    fn classify_bedrock_service_error() {
        let e = anyhow::anyhow!("Bedrock error: service error");
        assert_eq!(classify_error(&e), FailoverReason::ProviderError);
    }

    #[test]
    fn classify_goaway() {
        let e = anyhow::anyhow!("dispatch failure: GoAway NO_ERROR");
        assert_eq!(classify_error(&e), FailoverReason::ProviderError);
    }

    #[test]
    fn classify_context_exceeded() {
        let e = anyhow::anyhow!("context window exceeded");
        assert_eq!(classify_error(&e), FailoverReason::ContextExceeded);
    }

    #[test]
    fn classify_unknown() {
        let e = anyhow::anyhow!("something completely unexpected");
        assert_eq!(classify_error(&e), FailoverReason::Unknown);
    }

    #[test]
    fn user_facing_rate_limit_mentions_alternatives() {
        let e = anyhow::anyhow!("429 Too Many Requests");
        let msg = user_facing_error(&e, &FailoverReason::RateLimit, 4);
        assert!(msg.contains("30-60 seconds"));
        assert!(msg.contains("anthropic") || msg.contains("openai"));
    }

    #[test]
    fn user_facing_goaway_mentions_wait() {
        let e = anyhow::anyhow!("Bedrock error: service error");
        let msg = user_facing_error(&e, &FailoverReason::ProviderError, 4);
        assert!(msg.contains("30 seconds") || msg.contains("smaller steps"));
    }

    #[test]
    fn user_facing_context_mentions_model() {
        let e = anyhow::anyhow!("context window exceeded");
        let msg = user_facing_error(&e, &FailoverReason::ContextExceeded, 0);
        assert!(msg.contains("claude") || msg.contains("context"));
    }

    #[test]
    fn summarize_strips_bedrock_prefix() {
        let raw = "Bedrock error: service error";
        let s = summarize_raw_error(raw);
        assert!(!s.starts_with("Bedrock error:"));
    }

    #[test]
    fn backoff_grows_exponentially() {
        let d1 = backoff_duration(1, 500);
        let d2 = backoff_duration(2, 500);
        let d3 = backoff_duration(3, 500);
        assert!(d2 > d1);
        assert!(d3 > d2);
    }

    #[test]
    fn backoff_capped_at_30s() {
        let d = backoff_duration(20, 500);
        assert!(d <= Duration::from_secs(30));
    }

    #[test]
    fn is_empty_response_detection() {
        assert!(is_empty_response("", 0, "stop"));
        assert!(is_empty_response("  ", 0, "stop"));
        assert!(!is_empty_response("hello", 0, "stop"));
        assert!(!is_empty_response("", 1, "stop"));
        assert!(!is_empty_response("", 0, "tool_calls"));
    }

    #[test]
    fn dropped_tool_call_detection() {
        assert!(is_dropped_tool_call("", 0, "tool_calls"));
        assert!(is_dropped_tool_call("", 0, "tool_use"));
        assert!(!is_dropped_tool_call("", 1, "tool_calls"));
        assert!(!is_dropped_tool_call("hello", 0, "tool_calls"));
    }

    #[test]
    fn failover_reason_labels() {
        assert_eq!(FailoverReason::RateLimit.label(), "rate_limit");
        assert_eq!(FailoverReason::ProviderError.label(), "provider_error");
        assert_eq!(FailoverReason::Unknown.label(), "unknown");
    }
}
