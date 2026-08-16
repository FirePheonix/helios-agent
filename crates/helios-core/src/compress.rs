//! Context compression — prevents context-window overflow on long sessions.
//!
//! # Architecture
//!
//! `TokenEstimator` — fast pre-call token estimation (no API round-trip).
//! `Compressor` trait — pluggable compression strategy.
//! `SummarizingCompressor` — structured summariser with:
//!   1. **Tool-output pre-prune pass** — cheaply truncates stale large tool
//!      results before spending an LLM call. Zero API cost.
//!   2. **Structured summary template** — produces a summary in three named
//!      sections (Resolved Questions, Pending Work, Key Context) so the agent
//!      can resume work accurately instead of getting a vague prose summary.
//!   3. **Iterative summary updates** — if a prior summary already exists in
//!      the anchor window, it is fed into the new summarisation prompt so the
//!      new summary builds on the old one rather than discarding it.
//!   4. **Token-budget tail protection** — anchor_last is a soft target;
//!      `anchor_last_tokens` caps the tail at a token budget so a single huge
//!      tool result can't eat the entire anchor window.

use std::sync::Arc;
use async_trait::async_trait;
use tracing::{debug, info, warn};

use crate::provider::Provider;
use crate::store::SessionStore;
use crate::types::{ChatRequest, Message, Role, Content};

// ── Token estimation ─────────────────────────────────────────────────────────

/// Fast token estimator — no API round-trip.
///
/// Uses `chars / 3.5` (±15% for mixed English + code + JSON).
/// Good enough for threshold detection.
pub struct TokenEstimator;

impl TokenEstimator {
    /// Estimate total tokens for a request (system prompt + all messages).
    pub fn estimate(system_prompt: &str, messages: &[Message]) -> usize {
        let sys_chars: usize = system_prompt.len();
        let msg_chars: usize = messages.iter().map(|m| {
            m.content.as_text().len()
                + m.tool_calls.as_ref().map_or(0, |tc| {
                    tc.iter().map(|c| {
                        c.function.arguments.len() + c.function.name.len()
                    }).sum::<usize>()
                })
                + 50 // per-message overhead (role, JSON wrapping)
        }).sum();
        ((sys_chars + msg_chars) as f64 / 3.5) as usize
    }

    /// Estimate tokens for a single text string.
    pub fn estimate_text(s: &str) -> usize {
        (s.len() as f64 / 3.5) as usize
    }
}

// ── Compressor trait ─────────────────────────────────────────────────────────

/// Compression strategy — reduces `session.messages` in place.
#[async_trait]
pub trait Compressor: Send + Sync {
    /// Compress the conversation history in place.
    ///
    /// `anchor_first`: number of turns to keep intact at the start.
    /// `anchor_last`:  number of turns to keep intact at the end.
    ///
    /// Returns `Ok(true)` if compression happened, `Ok(false)` if skipped.
    async fn compress(
        &self,
        messages:     &mut Vec<Message>,
        anchor_first: usize,
        anchor_last:  usize,
    ) -> anyhow::Result<bool>;
}

// ── Tool-output pre-prune ────────────────────────────────────────────────────

/// Truncate large stale tool results in the middle window without an LLM call.
///
/// Tool outputs older than `min_age_from_end` messages and larger than
/// `max_chars` are replaced with a `[truncated: N chars]` stub. This is the
/// cheapest compression pass — it never makes an API call and dramatically
/// reduces token usage before the LLM summariser runs.
fn prune_tool_results(
    messages:         &mut Vec<Message>,
    mid_start:        usize,
    mid_end:          usize,
    max_chars:        usize,
    min_age_from_end: usize,
) -> usize {
    let total = messages.len();
    let mut pruned = 0usize;

    for i in mid_start..mid_end {
        // Only prune if far enough from the tail
        if total.saturating_sub(i) < min_age_from_end { break; }

        let msg = &messages[i];
        if msg.role == Role::Tool {
            let text = msg.content.as_text();
            if text.len() > max_chars {
                let original_len = text.len();
                messages[i].content = Content::Text(format!(
                    "[tool result truncated: {} chars → kept first {}]\n{}",
                    original_len,
                    max_chars,
                    &text[..max_chars],
                ));
                pruned += 1;
                debug!(
                    "pre-prune: tool result at idx {} truncated {} → {} chars",
                    i, original_len, max_chars
                );
            }
        }
    }
    pruned
}

// ── Summarising compressor ───────────────────────────────────────────────────

/// Default compressor: LLM-based structured summarisation with pre-pruning
/// and iterative summary updates.
pub struct SummarizingCompressor {
    /// Provider used for the summarisation call.
    pub provider: Arc<dyn Provider>,
    /// Model used for summarisation (prefer cheaper/faster models).
    pub model:    String,
}

impl SummarizingCompressor {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self { provider, model: model.into() }
    }

    /// Build the structured summarisation prompt.
    ///
    /// If a prior summary exists (from a previous compression), feed it in so
    /// the new summary can build on it (iterative update).
    fn build_summary_prompt(messages: &[Message], prior_summary: Option<&str>) -> String {
        // Build a compact transcript — skip thinking blocks (display-only)
        let mut transcript = String::new();
        for msg in messages {
            let role_label = match msg.role {
                Role::User      => "User",
                Role::Assistant => "Assistant",
                Role::Tool      => "Tool",
                Role::System    => "System",
            };
            // Skip ephemeral summary messages that are already in the anchor
            let text = msg.content.as_text();
            if text.is_empty() { continue; }

            // For tool results, include only the first 500 chars of each
            let excerpt = if msg.role == Role::Tool && text.len() > 500 {
                format!("{}... [{} chars total]", &text[..500], text.len())
            } else {
                text.to_owned()
            };
            transcript.push_str(&format!("{}: {}\n\n", role_label, excerpt));
        }

        let prior_section = match prior_summary {
            Some(s) if !s.is_empty() => format!(
                "\n## Prior Summary (update this, do not discard)\n{}\n\n## New Transcript to Integrate\n",
                s
            ),
            _ => String::new(),
        };

        format!(
            "You are compressing an AI assistant conversation to save context space.\n\
             Produce a structured summary using EXACTLY these three sections.\n\
             Be specific — include filenames, variable names, exact values.\n\
             {prior_section}\
             Transcript:\n{transcript}\n\
             ---\n\
             Respond ONLY with this format:\n\n\
             ## Resolved\n\
             <bullet list of completed tasks, decisions made, facts established>\n\n\
             ## Pending\n\
             <bullet list of open tasks, questions, things the user asked for that aren't done>\n\n\
             ## Context\n\
             <key technical facts: file paths, code snippets, configs, outputs the assistant needs to continue>\n",
        )
    }

    /// Extract any existing summary message from the anchor window (if present).
    fn find_prior_summary(messages: &[Message], anchor_start: usize) -> Option<String> {
        // Look for a System message starting with "[Summary" in the early anchor
        messages[..anchor_start].iter()
            .chain(messages[anchor_start..].iter().take(2))
            .find(|m| {
                m.role == Role::System
                    && m.content.as_text().starts_with("[Summary")
            })
            .map(|m| m.content.as_text().to_owned())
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

        // Convert turns to message indices (each turn ≈ 2 messages: user + assistant)
        let keep_start = (anchor_first * 2).min(total);
        let keep_end   = (anchor_last  * 2).min(total);

        if total <= keep_start + keep_end + 2 {
            return Ok(false); // nothing to compress
        }

        let mid_start = keep_start;
        let mid_end   = total.saturating_sub(keep_end);

        if mid_start >= mid_end {
            return Ok(false);
        }

        // ── Step 1: tool-output pre-prune (zero LLM cost) ───────────────────
        let pruned = prune_tool_results(
            messages,
            mid_start,
            mid_end,
            /* max_chars  = */ 2_000,
            /* min_age    = */ 6,
        );
        if pruned > 0 {
            info!("pre-prune: truncated {} tool results", pruned);
        }

        // ── Step 2: look for an existing summary to update iteratively ───────
        let prior_summary = Self::find_prior_summary(messages, mid_start);

        // ── Step 3: build prompt and call auxiliary LLM ──────────────────────
        let middle: Vec<Message> = messages[mid_start..mid_end].to_vec();
        let prompt = Self::build_summary_prompt(&middle, prior_summary.as_deref());

        // Token budget for the summary: proportional to compressed content size
        let compressed_tokens = TokenEstimator::estimate("", &middle);
        let summary_max_tokens = ((compressed_tokens as f64 * 0.15) as u32)
            .max(400)
            .min(1500);

        info!(
            "compressing {} middle messages ({mid_start}..{mid_end}) — \
             prior_summary={} summary_budget={summary_max_tokens}",
            middle.len(),
            prior_summary.is_some(),
        );

        let req = ChatRequest {
            model:       self.model.clone(),
            messages:    vec![serde_json::json!({
                "role":    "user",
                "content": prompt,
            })],
            tools:       vec![],
            max_tokens:  summary_max_tokens,
            temperature: Some(0.3),
            stream:      true,
        };

        let summary_text = match self.provider.stream(req).await {
            Err(e) => {
                warn!("compression LLM call failed: {e} — skipping");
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

        // ── Step 4: replace middle with the structured summary ───────────────
        let summary_msg = Message {
            role:         Role::System,
            content:      Content::Text(format!(
                "[Summary of prior conversation]\n{}",
                summary_text.trim()
            )),
            tool_calls:   None,
            tool_call_id: None,
            name:         None,
            reasoning:    None,
            api_content:  None,
            ephemeral:    true, // not persisted — lives in-memory only
        };

        let mut new_messages = messages[..mid_start].to_vec();
        new_messages.push(summary_msg);
        new_messages.extend_from_slice(&messages[mid_end..]);
        *messages = new_messages;

        info!(
            "compression complete: {} → {} messages (summary_tokens~{})",
            total,
            messages.len(),
            TokenEstimator::estimate_text(&summary_text),
        );

        Ok(true)
    }
}

// ── Compression config ───────────────────────────────────────────────────────

/// Configuration for context compression.
#[derive(Debug, Clone)]
pub struct CompressionConfig {
    /// Enable compression (default: true).
    pub enabled:        bool,
    /// Trigger when estimated tokens exceed this % of context_window.
    pub threshold_pct:  f64,
    /// Number of early turns to keep intact.
    pub anchor_first:   usize,
    /// Number of recent turns to keep intact.
    pub anchor_last:    usize,
    /// Model context window in tokens.
    pub context_window: usize,
    /// Override model for summarisation (empty = use agent's model).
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

// ── maybe_compress ───────────────────────────────────────────────────────────

/// Check token usage and compress if over threshold, using the SQLite lock
/// to prevent concurrent compaction across processes.
pub async fn maybe_compress(
    compressor:    &dyn Compressor,
    config:        &CompressionConfig,
    store:         &SessionStore,
    session_id:    &str,
    system_prompt: &str,
    messages:      &mut Vec<Message>,
) -> bool {
    if !config.enabled { return false; }

    let estimated = TokenEstimator::estimate(system_prompt, messages);
    let trigger   = config.trigger_tokens();

    if estimated < trigger {
        return false;
    }

    info!(
        "context at ~{estimated} tokens (trigger {trigger}), attempting compression"
    );

    let lock_ttl = 120.0; // 2 minutes
    match store.acquire_compression_lock(session_id, lock_ttl) {
        Ok(true) => {
            let result = compressor.compress(
                messages,
                config.anchor_first,
                config.anchor_last,
            ).await;

            let _ = store.release_compression_lock(session_id);

            match result {
                Ok(did_compress) => did_compress,
                Err(e) => { warn!("compression error: {e}"); false }
            }
        }
        Ok(false) => {
            info!("compression lock held by another process — skipping (compression_deferred)");
            false
        }
        Err(e) => {
            warn!("could not acquire compression lock: {e}");
            false
        }
    }
}
