//! Error recovery — makes the agent loop resilient to common provider failures.
//!
//! # What this handles
//!
//! | Condition                | Action                                               |
//! |--------------------------|------------------------------------------------------|
//! | HTTP 429 rate limit      | Exponential backoff with jitter, up to max_retries   |
//! | Empty response (no text, no tools) | Inject nudge message, retry up to 3×    |
//! | Dropped tool calls       | `finish_reason=tool_calls` but 0 calls → nudge+retry |
//! | Stream closed mid-turn   | Issue continuation prompt, retry once                |
//! | Provider error / 5xx     | Try fallback_model if configured, else propagate     |
//!
//! # Integration
//!
//! `RecoveryConfig` is stored in `LoopConfig`.
//! `classify_error()` maps an `anyhow::Error` to a `FailoverReason`.
//! `Agent::run()` calls `maybe_recover()` at each error site.

use std::time::Duration;
use tracing::info;

// ── Classification ──────────────────────────────────────────────────────────

/// What went wrong and what the agent should do about it.
#[derive(Debug, Clone, PartialEq)]
pub enum FailoverReason {
    /// HTTP 429 — wait and retry with the same model.
    RateLimit,
    /// Provider returned HTTP 5xx or a network error — try fallback or fail.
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

/// Map an anyhow error string to a `FailoverReason`.
pub fn classify_error(err: &anyhow::Error) -> FailoverReason {
    let msg = err.to_string().to_lowercase();

    if msg.contains("429") || msg.contains("rate limit") || msg.contains("too many requests")
        || msg.contains("throttl")
    {
        FailoverReason::RateLimit
    } else if msg.contains("context") && (msg.contains("too long") || msg.contains("window") || msg.contains("exceed")) {
        FailoverReason::ContextExceeded
    } else if msg.contains("502") || msg.contains("503") || msg.contains("500")
           || msg.contains("connection") || msg.contains("timeout") || msg.contains("eof")
           || msg.contains("service error")   // Bedrock generic service error
           || msg.contains("dispatch failure") // AWS SDK dispatch error (GoAway, etc.)
           || msg.contains("io error")
           || msg.contains("goaway")           // HTTP/2 GoAway from Bedrock
           || msg.contains("stream error")     // HTTP/2 stream reset
    {
        FailoverReason::ProviderError
    } else {
        FailoverReason::Unknown
    }
}

// ── Recovery config ─────────────────────────────────────────────────────────

/// Configuration for error recovery behaviour.
#[derive(Debug, Clone)]
pub struct RecoveryConfig {
    /// Maximum provider-error retries (rate limits, 5xx, network errors).
    pub max_retries:      usize,
    /// Base delay (ms) for exponential backoff on rate limits.
    pub retry_base_ms:    u64,
    /// Maximum retries for empty / dropped-tool-call responses.
    pub max_nudge_retries: usize,
    /// Fallback model string — tried once on terminal provider failure.
    /// Empty = no fallback (surface the error to the user).
    pub fallback_model:   String,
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
/// Formula: base * 2^(attempt-1) + jitter (±20%).
pub fn backoff_duration(attempt: usize, base_ms: u64) -> Duration {
    let exp = base_ms.saturating_mul(1u64 << (attempt - 1).min(6));
    // Add ±20% jitter using the attempt as a pseudo-random seed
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

/// Log and sleep the appropriate backoff for a retryable error.
pub async fn sleep_backoff(reason: &FailoverReason, attempt: usize, config: &RecoveryConfig) {
    let dur = match reason {
        FailoverReason::RateLimit   => backoff_duration(attempt, config.retry_base_ms),
        FailoverReason::ProviderError => backoff_duration(attempt, config.retry_base_ms * 2),
        _ => Duration::from_millis(config.retry_base_ms),
    };
    info!("retry attempt {} after {:?} ({:?})", attempt, dur, reason);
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
    fn classify_provider_error() {
        let e = anyhow::anyhow!("HTTP 503: Service Unavailable");
        assert_eq!(classify_error(&e), FailoverReason::ProviderError);
    }

    #[test]
    fn classify_context_exceeded() {
        let e = anyhow::anyhow!("context window exceeded");
        assert_eq!(classify_error(&e), FailoverReason::ContextExceeded);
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
        assert!(!is_empty_response("", 1, "stop"));     // has tool calls
        assert!(!is_empty_response("", 0, "tool_calls")); // tool finish reason
    }

    #[test]
    fn dropped_tool_call_detection() {
        assert!(is_dropped_tool_call("", 0, "tool_calls"));
        assert!(is_dropped_tool_call("", 0, "tool_use"));
        assert!(!is_dropped_tool_call("", 1, "tool_calls")); // has calls
        assert!(!is_dropped_tool_call("hello", 0, "tool_calls")); // has text
    }
}
