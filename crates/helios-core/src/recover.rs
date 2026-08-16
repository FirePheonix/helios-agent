//! Error recovery â€” makes the agent loop resilient to common provider failures.
//!
//! # What this handles
//!
//! | Condition                        | Action                                               |
//! |----------------------------------|------------------------------------------------------|
//! | HTTP 429 rate limit              | Exponential backoff with jitter, up to max_retries   |
//! | HTTP 401 / 403 auth error        | Surface immediately â€” retrying won't help            |
//! | HTTP 402 billing / quota         | Surface with billing link â€” retrying won't help      |
//! | Content policy blocked           | Surface with explanation â€” retrying won't help       |
//! | Output cap (max_tokens reached)  | Inject length-continuation nudge                     |
//! | Empty response (no text/tools)   | Inject nudge message, retry up to 3x                 |
//! | Dropped tool calls               | `finish_reason=tool_calls` but 0 calls -> nudge+retry|
//! | Stream closed mid-turn           | Issue continuation prompt, retry once                |
//! | Provider error / 5xx             | Try fallback_model if configured, else propagate     |
//!
//! # User-facing error messages
//!
//! Every error that surfaces to the user goes through `user_facing_error()`,
//! which translates raw provider error strings into clear, actionable messages.

use std::time::Duration;
use tracing::{info, warn};

// â”€â”€ Classification â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

/// What went wrong and what the agent should do about it.
#[derive(Debug, Clone, PartialEq)]
pub enum FailoverReason {
    /// HTTP 429 -- wait and retry with the same model.
    RateLimit,
    /// HTTP 401 / 403 -- bad or expired API key. Do NOT retry.
    AuthError,
    /// HTTP 402 / billing quota / credits exhausted. Do NOT retry.
    BillingError,
    /// Content policy violation -- model refused due to safety filters. Do NOT retry.
    ContentPolicyBlocked,
    /// Model hit its output token cap (`finish_reason=length`). Inject continuation.
    OutputCapReached,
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
            FailoverReason::RateLimit            => "rate_limit",
            FailoverReason::AuthError            => "auth_error",
            FailoverReason::BillingError         => "billing_error",
            FailoverReason::ContentPolicyBlocked => "content_policy_blocked",
            FailoverReason::OutputCapReached     => "output_cap_reached",
            FailoverReason::ProviderError        => "provider_error",
            FailoverReason::EmptyResponse        => "empty_response",
            FailoverReason::DroppedToolCalls     => "dropped_tool_calls",
            FailoverReason::StreamInterrupted    => "stream_interrupted",
            FailoverReason::ContextExceeded      => "context_exceeded",
            FailoverReason::Unknown              => "unknown",
        }
    }

    /// Whether this error is permanent (retrying will never help).
    pub fn is_permanent(&self) -> bool {
        matches!(self,
            FailoverReason::AuthError
            | FailoverReason::BillingError
            | FailoverReason::ContentPolicyBlocked
        )
    }
}

/// Map an anyhow error string to a `FailoverReason`.
pub fn classify_error(err: &anyhow::Error) -> FailoverReason {
    let msg = err.to_string().to_lowercase();

    // Auth errors â€” check before provider error (both can contain 401/403)
    if msg.contains("401") || msg.contains("403")
        || msg.contains("unauthorized") || msg.contains("authentication")
        || msg.contains("invalid api key") || msg.contains("invalid_api_key")
        || msg.contains("permission denied") || msg.contains("access denied")
        || msg.contains("not authorized") || msg.contains("forbidden")
    {
        return FailoverReason::AuthError;
    }

    // Billing / quota
    if msg.contains("402") || msg.contains("insufficient_quota")
        || msg.contains("billing") || msg.contains("quota exceeded")
        || msg.contains("exceeded your current quota")
        || msg.contains("payment required") || msg.contains("credits")
        || msg.contains("prepaid balance") || msg.contains("rate limit") && msg.contains("free tier")
    {
        return FailoverReason::BillingError;
    }

    // Content policy
    if msg.contains("content_policy_violation") || msg.contains("content policy")
        || msg.contains("safety") && (msg.contains("blocked") || msg.contains("refused"))
        || msg.contains("harmful") || msg.contains("violates")
        || msg.contains("moderation") || msg.contains("unsafe")
    {
        return FailoverReason::ContentPolicyBlocked;
    }

    // Rate limit
    if msg.contains("429") || msg.contains("rate limit") || msg.contains("too many requests")
        || msg.contains("throttl")
    {
        return FailoverReason::RateLimit;
    }

    // Context exceeded
    if msg.contains("context")
        && (msg.contains("too long") || msg.contains("window") || msg.contains("exceed"))
    {
        return FailoverReason::ContextExceeded;
    }

    // Provider / network errors
    if msg.contains("502") || msg.contains("503") || msg.contains("500")
        || msg.contains("connection") || msg.contains("timeout") || msg.contains("eof")
        || msg.contains("service error")
        || msg.contains("dispatch failure")
        || msg.contains("io error")
        || msg.contains("goaway")
        || msg.contains("stream error")
    {
        return FailoverReason::ProviderError;
    }

    FailoverReason::Unknown
}

// â”€â”€ User-facing error formatting â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

/// Translate a raw provider error into a clear, actionable message for the user.
pub fn user_facing_error(err: &anyhow::Error, reason: &FailoverReason, retries_done: usize) -> String {
    let raw = err.to_string();

    match reason {
        FailoverReason::RateLimit => format!(
            "Rate limit hit after {} retries.\n\
             The provider is throttling requests â€” this is a temporary limit.\n\
             Try again in 30-60 seconds, or switch to a different provider:\n  \
             helios -p anthropic  (if ANTHROPIC_API_KEY is set)\n  \
             helios -p openai     (if OPENAI_API_KEY is set)\n  \
             helios -p groq       (if GROQ_API_KEY is set â€” very generous free tier)\n  \
             helios -p ollama     (local, no rate limits)",
            retries_done
        ),

        FailoverReason::AuthError => format!(
            "Authentication failed â€” your API key is missing, invalid, or expired.\n\
             Check your environment variables or ~/.helios/config.toml:\n\
             \n\
             Provider       Env var\n\
             anthropic  â†’   ANTHROPIC_API_KEY\n\
             openai     â†’   OPENAI_API_KEY\n\
             groq       â†’   GROQ_API_KEY\n\
             deepseek   â†’   DEEPSEEK_API_KEY\n\
             xai        â†’   XAI_API_KEY\n\
             \n\
             Raw error: {}",
            summarize_raw_error(&raw)
        ),

        FailoverReason::BillingError => format!(
            "Billing or quota error â€” your account may have run out of credits.\n\
             Check your usage and billing at your provider's dashboard:\n  \
             Anthropic   â†’ https://console.anthropic.com/settings/billing\n  \
             OpenAI      â†’ https://platform.openai.com/account/billing\n  \
             Groq        â†’ https://console.groq.com/usage\n  \
             DeepSeek    â†’ https://platform.deepseek.com/usage\n\
             \n\
             Raw error: {}",
            summarize_raw_error(&raw)
        ),

        FailoverReason::ContentPolicyBlocked => format!(
            "The model refused to respond due to content policy or safety filters.\n\
             The request may contain content that violates the provider's usage policy.\n\
             Try rephrasing the request or switching to a less restrictive provider:\n  \
             helios -p groq      (permissive defaults)\n  \
             helios -p ollama    (local, no content filtering)\n\
             \n\
             Raw error: {}",
            summarize_raw_error(&raw)
        ),

        FailoverReason::OutputCapReached => format!(
            "The model hit its output token limit ({} retries).\n\
             Consider increasing max_tokens in ~/.helios/config.toml:\n  \
             max_tokens = 16384\n\
             Or break the task into smaller steps.",
            retries_done
        ),

        FailoverReason::ProviderError => {
            let is_goaway = raw.to_lowercase().contains("goaway")
                || raw.to_lowercase().contains("service error")
                || raw.to_lowercase().contains("dispatch failure");

            if is_goaway {
                format!(
                    "Provider connection reset after {} retries (Bedrock HTTP/2 GoAway).\n\
                     This usually means the AWS account hit a concurrent-session limit.\n\
                     Wait 30 seconds and try again, or break the task into smaller steps.",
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

        FailoverReason::EmptyResponse | FailoverReason::DroppedToolCalls => {
            "Model returned an empty or incomplete response after multiple retries.\n\
             Try rephrasing your prompt or breaking the task into smaller steps.".into()
        }

        FailoverReason::StreamInterrupted => {
            format!(
                "The response stream was interrupted {} time(s) and could not be recovered.\n\
                 This usually means a network issue or the provider closing the connection.\n\
                 Try again â€” if it keeps happening, check your network or switch providers.",
                retries_done
            )
        }
    }
}

/// Strip SDK boilerplate from raw error strings, return the meaningful part.
fn summarize_raw_error(raw: &str) -> String {
    let trimmed = raw
        .trim_start_matches("Bedrock error: ")
        .trim_start_matches("Provider error ")
        .trim_start_matches("Anthropic error ")
        .trim_start_matches("dispatch failure: ")
        .trim_start_matches("service error")
        .trim();

    if trimmed.is_empty() || trimmed == "service error" {
        "service error (no additional detail from provider)".into()
    } else if trimmed.len() > 200 {
        format!("{}...", &trimmed[..200])
    } else {
        trimmed.to_owned()
    }
}

// â”€â”€ Recovery config â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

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

// â”€â”€ Backoff â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

pub fn backoff_duration(attempt: usize, base_ms: u64) -> Duration {
    let exp = base_ms.saturating_mul(1u64 << (attempt - 1).min(6));
    let jitter_pct = if attempt % 2 == 0 { 1.2f64 } else { 0.85f64 };
    let ms = (exp as f64 * jitter_pct) as u64;
    Duration::from_millis(ms.min(30_000))
}

// â”€â”€ Nudge messages â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

pub const EMPTY_RESPONSE_NUDGE: &str =
    "Your previous response was empty. Please provide your answer or \
     use a tool to continue.";

pub const DROPPED_TOOLCALL_NUDGE: &str =
    "You indicated you would use a tool but did not produce any tool calls. \
     Please either provide your answer in text or retry the tool call.";

pub const CONTINUATION_NUDGE: &str =
    "Your previous response was cut off. Please continue from where you left off.";

/// Injected when finish_reason=length (output cap reached).
pub const LENGTH_CONTINUATION_NUDGE: &str =
    "Your previous response was cut off because the output reached the token limit. \
     Please continue your response from where you left off.";

// â”€â”€ Recovery helpers â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

/// Should we retry this error, and how many times?
pub fn should_retry(reason: &FailoverReason, attempt: usize, config: &RecoveryConfig) -> bool {
    if reason.is_permanent() { return false; }
    match reason {
        FailoverReason::RateLimit | FailoverReason::ProviderError =>
            attempt <= config.max_retries,
        _ => false,
    }
}

pub async fn sleep_backoff(reason: &FailoverReason, attempt: usize, config: &RecoveryConfig) {
    let dur = match reason {
        FailoverReason::RateLimit     => backoff_duration(attempt, config.retry_base_ms),
        FailoverReason::ProviderError => backoff_duration(attempt, config.retry_base_ms * 2),
        _ => Duration::from_millis(config.retry_base_ms),
    };
    warn!(
        "retrying ({}/{}) after {:?} -- reason: {}",
        attempt, config.max_retries, dur, reason.label(),
    );
    tokio::time::sleep(dur).await;
}

pub fn is_empty_response(text: &str, tool_calls_count: usize, finish_reason: &str) -> bool {
    text.trim().is_empty() && tool_calls_count == 0
        && !finish_reason.contains("tool")
}

pub fn is_dropped_tool_call(text: &str, tool_calls_count: usize, finish_reason: &str) -> bool {
    tool_calls_count == 0
        && (finish_reason == "tool_calls" || finish_reason == "tool_use")
        && text.trim().is_empty()
}

/// Check if the turn ended because the model hit the output token cap.
pub fn is_output_cap_reached(finish_reason: &str) -> bool {
    finish_reason == "length" || finish_reason == "max_tokens"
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
    fn classify_auth_401() {
        let e = anyhow::anyhow!("Anthropic error 401: invalid api key");
        assert_eq!(classify_error(&e), FailoverReason::AuthError);
    }

    #[test]
    fn classify_auth_403() {
        let e = anyhow::anyhow!("Provider error 403: Forbidden");
        assert_eq!(classify_error(&e), FailoverReason::AuthError);
    }

    #[test]
    fn classify_billing() {
        let e = anyhow::anyhow!("You exceeded your current quota, please check your plan and billing details");
        assert_eq!(classify_error(&e), FailoverReason::BillingError);
    }

    #[test]
    fn classify_content_policy() {
        let e = anyhow::anyhow!("content_policy_violation: Your request was rejected as a result of our safety system");
        assert_eq!(classify_error(&e), FailoverReason::ContentPolicyBlocked);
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
    fn permanent_errors_do_not_retry() {
        assert!(FailoverReason::AuthError.is_permanent());
        assert!(FailoverReason::BillingError.is_permanent());
        assert!(FailoverReason::ContentPolicyBlocked.is_permanent());
        assert!(!FailoverReason::RateLimit.is_permanent());
        assert!(!FailoverReason::ProviderError.is_permanent());
    }

    #[test]
    fn should_retry_rate_limit() {
        let cfg = RecoveryConfig::default();
        assert!(should_retry(&FailoverReason::RateLimit, 1, &cfg));
        assert!(!should_retry(&FailoverReason::AuthError, 1, &cfg));
        assert!(!should_retry(&FailoverReason::BillingError, 1, &cfg));
    }

    #[test]
    fn user_facing_auth_mentions_env_vars() {
        let e = anyhow::anyhow!("401 unauthorized");
        let msg = user_facing_error(&e, &FailoverReason::AuthError, 0);
        assert!(msg.contains("ANTHROPIC_API_KEY") || msg.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn user_facing_billing_mentions_dashboard() {
        let e = anyhow::anyhow!("402 billing");
        let msg = user_facing_error(&e, &FailoverReason::BillingError, 0);
        assert!(msg.contains("billing") || msg.contains("credits"));
    }

    #[test]
    fn user_facing_content_policy_mentions_rephrase() {
        let e = anyhow::anyhow!("content_policy_violation");
        let msg = user_facing_error(&e, &FailoverReason::ContentPolicyBlocked, 0);
        assert!(msg.contains("rephrasing") || msg.contains("policy"));
    }

    #[test]
    fn is_output_cap_reached_detection() {
        assert!(is_output_cap_reached("length"));
        assert!(is_output_cap_reached("max_tokens"));
        assert!(!is_output_cap_reached("stop"));
        assert!(!is_output_cap_reached("tool_calls"));
    }

    #[test]
    fn user_facing_rate_limit_mentions_alternatives() {
        let e = anyhow::anyhow!("429 Too Many Requests");
        let msg = user_facing_error(&e, &FailoverReason::RateLimit, 4);
        assert!(msg.contains("30-60 seconds"));
        assert!(msg.contains("groq") || msg.contains("anthropic"));
    }

    #[test]
    fn user_facing_context_mentions_model() {
        let e = anyhow::anyhow!("context window exceeded");
        let msg = user_facing_error(&e, &FailoverReason::ContextExceeded, 0);
        assert!(msg.contains("claude") || msg.contains("context"));
    }

    #[test]
    fn summarize_strips_prefixes() {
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
        assert_eq!(FailoverReason::AuthError.label(), "auth_error");
        assert_eq!(FailoverReason::BillingError.label(), "billing_error");
        assert_eq!(FailoverReason::ContentPolicyBlocked.label(), "content_policy_blocked");
        assert_eq!(FailoverReason::ProviderError.label(), "provider_error");
        assert_eq!(FailoverReason::Unknown.label(), "unknown");
    }
}
