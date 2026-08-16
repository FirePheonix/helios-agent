//! Context compression — prevents context-window overflow on long sessions.
//!
//! # Problem
//!
//! Every model has a finite context window. Without compression, sessions that
//! exceed it crash with a provider error. hermes-agent has a full compressor;
//! helios had none until this module.
//!
//! # Architecture
//!
//! `TokenEstimator` — fast pre-call token estimation (no API round-trip).
//! `Compressor` trait — pluggable compression strategy.
//! `SummarizingCompressor` — the default: summarises the middle turns of a
//!   conversation using a cheap auxiliary LLM call, preserving anchor turns at
//!   the beginning and end intact.
//!
//! # When compression fires
//!
//! Before every API call in `Agent::run()`:
//!   1. `TokenEstimator::estimate()` counts rough token usage.
//!   2. If usage >= `threshold_pct` × `context_window`, compress.
//!   3. Acquire the SQLite compression lock to prevent concurrent compaction.
//!   4. Call `Compressor::compress()`, which replaces middle messages with a
//!      summary message and marks originals inactive in the DB.
//!   5. Release lock and continue with the compressed history.

use std::sync::Arc;
use async_trait::async_trait;
use tracing::{info, warn};

use crate::provider::Provider;
use crate::store::SessionStore;
use crate::types::{ChatRequest, Message, Role, Content};

// ── Token estimation ────────────────────────────────────────────────────────

/// Fast token estimator — no API round-trip.
///
/// Uses the `chars / 3.5` heuristic which is accurate to ±15% for English
/// prose and code mixed with JSON. Good enough for threshold detection.
pub struct TokenEstimator;

impl TokenEstimator {
    /// Estimate total tokens for a request (system prompt + all messages).
    pub fn estimate(system_prompt: &str, messages: &[Message]) -> usize {
        let system_chars: usize = system_prompt.len();
        let message_chars: usize = messages.iter().map(|m| {
            m.content.as_text().len()
                + m.tool_calls.as_ref().map_or(0, |tc| {
                    tc.iter().map(|c| c.function.arguments.len() + c.function.name.len()).sum::<usize>()
                })
                // Tool results tend to be large; count them
                + 50 // per-message overhead (role, JSON wrapping)
        }).sum();
        ((system_chars + message_chars) as f64 / 3.5) as usize
    }
}

// ── Compressor trait ────────────────────────────────────────────────────────

/// Compression strategy — reduces `session.messages` in place.
///
/// Called when token usage exceeds the configured threshold. The implementation
/// must preserve the role-alternation invariant (user → assistant → user → …).
#[async_trait]
pub trait Compressor: Send + Sync {
    /// Compress the conversation history in place.
    ///
    /// `anchor_first`: number of turns to keep intact at the start.
    /// `anchor_last`:  number of turns to keep intact at the end.
    ///
    /// Returns `Ok(true)` if compression happened, `Ok(false)` if skipped
    /// (e.g. nothing compressible), `Err` on failure.
    async fn compress(
        &self,
        messages:     &mut Vec<Message>,
        anchor_first: usize,
        anchor_last:  usize,
    ) -> anyhow::Result<bool>;
}

// ── Summarising compressor ──────────────────────────────────────────────────

/// Default compressor: calls an auxiliary LLM to summarise the middle turns.
///
/// Preserves the first `anchor_first` turns and last `anchor_last` turns
/// untouched. Replaces the middle with a single `system` message:
///
/// ```text
/// [Summary of prior conversation]
/// The user and assistant discussed the following topics:
/// - ...
/// ```
pub struct SummarizingCompressor {
    /// The provider used for the summarisation call (usually same as agent).
    pub provider: Arc<dyn Provider>,
    /// Model to use for summarisation (cheaper = better).
    pub model:    String,
}

impl SummarizingCompressor {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self { provider, model: model.into() }
    }

    /// Build the summarisation prompt from the messages to be compressed.
    fn build_summary_prompt(messages: &[Message]) -> String {
        let mut transcript = String::new();
        for msg in messages {
            let role = match msg.role {
                Role::User      => "User",
                Role::Assistant => "Assistant",
                Role::Tool      => "Tool",
                Role::System    => "System",
            };
            transcript.push_str(&format!("{}: {}\n", role, msg.content.as_text()));
        }
        format!(
            "You are summarising an AI conversation for context compression.\n\
             Produce a concise summary (max 400 words) capturing:\n\
             - Key facts, decisions, and conclusions reached\n\
             - Files or code that were created or modified\n\
             - Tasks completed and their outcomes\n\
             - Any important context the assistant needs to continue\n\n\
             Transcript to summarise:\n{}\n\n\
             Summary:",
            transcript
        )
    }
}

#[async_trait]
impl Compressor for SummarizingCompressor {
    async fn compress(
        &self,
        messages:     &mut Vec<Message>,
        anchor_first: usize,
        anchor_last:  usize,
    ) -> anyhow::Result<bool> {
        let total = messages.len();
        let keep_start = anchor_first * 2; // turns → messages (user + assistant each)
        let keep_end   = anchor_last  * 2;

        if total <= keep_start + keep_end + 2 {
            // Nothing compressible — too few messages
            return Ok(false);
        }

        let mid_start = keep_start;
        let mid_end   = total.saturating_sub(keep_end);

        if mid_start >= mid_end {
            return Ok(false);
        }

        let middle: Vec<Message> = messages[mid_start..mid_end].to_vec();
        let summary_prompt = Self::build_summary_prompt(&middle);

        info!(
            "compressing {} middle messages ({} → {}) into a summary",
            middle.len(), mid_start, mid_end
        );

        // Call the auxiliary LLM for summarisation
        let req = ChatRequest {
            model:       self.model.clone(),
            messages:    vec![serde_json::json!({
                "role":    "user",
                "content": summary_prompt,
            })],
            tools:       vec![],
            max_tokens:  600,
            temperature: Some(0.3),
            stream:      true,
        };

        let summary_text = match self.provider.stream(req).await {
            Err(e) => {
                warn!("compression summarisation failed: {e} — skipping compression");
                return Ok(false);
            }
            Ok(mut stream) => {
                use futures::StreamExt;
                let mut text = String::new();
                while let Some(event) = stream.next().await {
                    match event? {
                        crate::types::StreamEvent::TextDelta(t) => text.push_str(&t),
                        crate::types::StreamEvent::Done { .. }  => break,
                        _ => {}
                    }
                }
                text
            }
        };

        if summary_text.trim().is_empty() {
            warn!("compression produced empty summary — skipping");
            return Ok(false);
        }

        // Replace the middle with a single ephemeral summary system message
        let summary_msg = Message {
            role:         Role::System,
            content:      Content::Text(format!(
                "[Summary of prior conversation]\n{}", summary_text.trim()
            )),
            tool_calls:   None,
            tool_call_id: None,
            name:         None,
            reasoning:    None,
            api_content:  None,
            ephemeral:    true, // do not persist — only lives in this session's in-memory history
        };

        let mut new_messages = messages[..mid_start].to_vec();
        new_messages.push(summary_msg);
        new_messages.extend_from_slice(&messages[mid_end..]);
        *messages = new_messages;

        info!(
            "compression complete: {} messages → {} messages",
            total, messages.len()
        );

        Ok(true)
    }
}

// ── Compression config ──────────────────────────────────────────────────────

/// Configuration for context compression.
#[derive(Debug, Clone)]
pub struct CompressionConfig {
    /// Enable compression (default: true).
    pub enabled:        bool,
    /// Trigger compression when estimated tokens exceed this % of context_window.
    pub threshold_pct:  f64,
    /// Number of early turns to keep intact (anchor).
    pub anchor_first:   usize,
    /// Number of recent turns to keep intact (anchor).
    pub anchor_last:    usize,
    /// Model context window in tokens.
    pub context_window: usize,
    /// Override model for summarisation (empty = use agent's own model).
    pub model:          String,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled:        true,
            threshold_pct:  0.75,
            anchor_first:   3,
            anchor_last:    8,
            context_window: 200_000,
            model:          String::new(),
        }
    }
}

impl CompressionConfig {
    /// Token count that triggers compression.
    pub fn trigger_tokens(&self) -> usize {
        (self.context_window as f64 * self.threshold_pct) as usize
    }
}

// ── Session compression with DB lock ───────────────────────────────────────

/// Try to compress a session in place, using the SQLite lock to prevent
/// concurrent compaction. Returns `true` if compression happened.
pub async fn maybe_compress(
    compressor: &dyn Compressor,
    config:     &CompressionConfig,
    store:      &SessionStore,
    session_id: &str,
    system_prompt: &str,
    messages:   &mut Vec<Message>,
) -> bool {
    if !config.enabled { return false; }

    let estimated = TokenEstimator::estimate(system_prompt, messages);
    let trigger   = config.trigger_tokens();

    if estimated < trigger {
        return false;
    }

    info!(
        "context at ~{} tokens (trigger {}), attempting compression",
        estimated, trigger
    );

    // Acquire the distributed compression lock (prevents concurrent compaction
    // when multiple processes share the same state.db)
    let lock_ttl = 120.0; // 2 minutes
    match store.acquire_compression_lock(session_id, lock_ttl) {
        Ok(true) => {
            // We hold the lock — compress
            let result = compressor.compress(
                messages,
                config.anchor_first,
                config.anchor_last,
            ).await;

            let _ = store.release_compression_lock(session_id);

            match result {
                Ok(did_compress) => did_compress,
                Err(e) => {
                    warn!("compression error: {e}");
                    false
                }
            }
        }
        Ok(false) => {
            // Another process is compressing — skip and proceed with current context
            info!("compression lock held by another process — skipping");
            false
        }
        Err(e) => {
            warn!("could not acquire compression lock: {e}");
            false
        }
    }
}
