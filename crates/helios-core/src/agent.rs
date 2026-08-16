//! The agent loop — the core while-loop that drives every conversation turn.
//!
//! This module knows nothing about:
//! - What provider is being used
//! - What tools are registered
//! - What frontend is consuming events
//!
//! It only knows: call provider → collect stream → execute tool calls → loop.
//!
//! # What changed in this version
//!
//! - `LoopConfig` carries `CompressionConfig` and `RecoveryConfig`.
//! - `Agent` accepts an optional `Compressor` — if set, compression is checked
//!   before every API call and fires automatically when over threshold.
//! - `Agent::run()` applies message sanitization before every API call.
//! - Rate-limit and provider errors trigger exponential-backoff retry.
//! - Empty responses and dropped tool calls inject nudge messages and retry.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::compress::{CompressionConfig, Compressor, maybe_compress};
use crate::provider::Provider;
use crate::recover::{
    RecoveryConfig, classify_error, sleep_backoff, should_retry,
    is_empty_response, is_dropped_tool_call, is_output_cap_reached,
    user_facing_error,
    EMPTY_RESPONSE_NUDGE, DROPPED_TOOLCALL_NUDGE, CONTINUATION_NUDGE,
    LENGTH_CONTINUATION_NUDGE,
    FailoverReason,
};
use crate::sanitize::sanitize_messages;
use crate::store::SessionStore;
use crate::title::spawn_title_generation;
use crate::tools::ToolRouter;
use crate::types::{
    AgentEvent, ChatRequest, Message, StreamEvent, ToolCall, TurnResult,
};

// ── Config ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// LLM model identifier (e.g. "gpt-4o", "claude-opus-4-5")
    pub model:          String,
    /// Maximum LLM calls per user turn (prevents infinite loops)
    pub max_iterations: usize,
    /// Max tokens in LLM response
    pub max_tokens:     u32,
    /// Model temperature (None = provider default)
    pub temperature:    Option<f32>,
    /// Context compression settings
    pub compression:    CompressionConfig,
    /// Error recovery settings
    pub recovery:       RecoveryConfig,
    /// When true, allow one extra "grace" iteration after max_iterations is
    /// reached IF the last turn ended with pending tool calls. This prevents
    /// the agent from being cut off mid-tool-chain without a final answer.
    pub iteration_grace: bool,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            model:           String::from("gpt-4o"),
            max_iterations:  50,
            max_tokens:      8192,
            temperature:     None,
            compression:     CompressionConfig::default(),
            recovery:        RecoveryConfig::default(),
            iteration_grace: true,
        }
    }
}

// ── Session state ──────────────────────────────────────────────────────────

pub struct Session {
    pub id:            String,
    pub messages:      Vec<Message>,
    pub system_prompt: String,
    pub input_tokens:  u64,
    pub output_tokens: u64,
}

impl Session {
    pub fn new(system_prompt: impl Into<String>, _model: &str) -> Self {
        Self {
            id:            Uuid::new_v4().to_string(),
            messages:      Vec::new(),
            system_prompt: system_prompt.into(),
            input_tokens:  0,
            output_tokens: 0,
        }
    }
}

// ── Agent ──────────────────────────────────────────────────────────────────

/// The agent. Owns a provider, a tool router, a session store, and a config.
/// Call `run()` for each user turn.
pub struct Agent {
    pub provider:    Arc<dyn Provider>,
    pub tools:       ToolRouter,
    pub store:       Arc<SessionStore>,
    pub config:      LoopConfig,
    /// Optional context compressor — fires automatically when over threshold.
    pub compressor:  Option<Arc<dyn Compressor>>,
    /// Set to true from another thread to interrupt the current turn cleanly.
    pub interrupt:   Arc<AtomicBool>,
}

impl Agent {
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: ToolRouter,
        store: Arc<SessionStore>,
        config: LoopConfig,
    ) -> Self {
        Self {
            provider,
            tools,
            store,
            config,
            compressor:  None,
            interrupt:   Arc::new(AtomicBool::new(false)),
        }
    }

    /// Attach a compressor. Called by helios-cli during startup when
    /// compression is enabled in config.
    pub fn with_compressor(mut self, c: Arc<dyn Compressor>) -> Self {
        self.compressor = Some(c);
        self
    }

    /// Run a single user turn inside a session.
    ///
    /// `on_event` is called synchronously for every `AgentEvent` — wire it
    /// to whatever frontend you have (print to terminal, push to WebSocket,
    /// send to Telegram, collect into a Vec for tests, etc.).
    pub async fn run(
        &mut self,
        session: &mut Session,
        user_input: &str,
        on_event: &mut impl FnMut(AgentEvent),
    ) -> anyhow::Result<String> {
        self.interrupt.store(false, Ordering::Relaxed);

        // Ensure session exists in DB
        if self.store.get_session(&session.id)?.is_none() {
            self.store.create_session(
                &session.id,
                &self.config.model,
                "cli",
                Some(&session.system_prompt),
            )?;
        }

        session.messages.push(Message::user(user_input));

        let mut iterations        = 0usize;
        let mut final_text        = String::new();
        let mut nudge_count       = 0usize;   // empty/dropped-tool nudges this turn
        let mut provider_errors   = 0usize;   // consecutive provider errors
        let mut last_had_tool_calls = false;  // was last turn a tool-call turn?
        let mut grace_used        = false;    // grace iteration consumed?

        loop {
            if self.interrupt.load(Ordering::Relaxed) {
                warn!("agent interrupted after {} iterations", iterations);
                break;
            }
            if iterations >= self.config.max_iterations {
                // Grace call: if the last turn produced tool calls and we haven't
                // used the grace yet, allow one more iteration so the agent can
                // produce a final text response instead of being cut off silently.
                if self.config.iteration_grace && last_had_tool_calls && !grace_used {
                    grace_used = true;
                    warn!("max iterations ({}) reached — allowing one grace iteration to finish tool chain",
                          self.config.max_iterations);
                } else {
                    warn!("max iterations ({}) reached", self.config.max_iterations);
                    break;
                }
            }
            iterations += 1;
            debug!("iteration {}", iterations);

            // ── Context compression ───────────────────────────────────────
            if let Some(ref compressor) = self.compressor {
                maybe_compress(
                    compressor.as_ref(),
                    &self.config.compression,
                    &self.store,
                    &session.id,
                    &session.system_prompt,
                    &mut session.messages,
                ).await;
            }

            // ── Sanitize messages before building wire form ───────────────
            sanitize_messages(&mut session.messages);

            // ── Build the wire message list ───────────────────────────────
            let wire_messages = self.build_wire_messages(session);

            // ── Get tool schemas (TTL-cached availability) ────────────────
            let tool_schemas  = self.tools.api_schemas().await;
            let tools_for_req = if tool_schemas.is_empty() && !self.provider.send_empty_tools_array() {
                vec![]
            } else {
                tool_schemas
            };

            let req = ChatRequest {
                model:       self.config.model.clone(),
                messages:    wire_messages,
                tools:       tools_for_req,
                max_tokens:  self.config.max_tokens,
                temperature: self.config.temperature,
                stream:      true,
            };

            // ── Call the provider (with retry on rate-limit / 5xx) ────────
            let stream = loop {
                match self.provider.stream(req.clone()).await {
                    Ok(s) => {
                        provider_errors = 0;
                        break s;
                    }
                    Err(e) => {
                        let reason = classify_error(&e);

                        // Permanent errors (auth, billing, content policy) — surface immediately
                        if reason.is_permanent() {
                            let friendly = user_facing_error(&e, &reason, 0);
                            on_event(AgentEvent::Error { message: friendly });
                            return Err(e);
                        }

                        // Context exceeded → fire compression if available, else fail
                        if reason == FailoverReason::ContextExceeded {
                            if let Some(ref compressor) = self.compressor {
                                warn!("context exceeded — forcing compression");
                                on_event(AgentEvent::Retrying {
                                    reason:  "context_exceeded".into(),
                                    attempt: 0,
                                    message: "Context window full — compressing conversation history...".into(),
                                });
                                maybe_compress(
                                    compressor.as_ref(),
                                    &self.config.compression,
                                    &self.store,
                                    &session.id,
                                    &session.system_prompt,
                                    &mut session.messages,
                                ).await;
                                continue;
                            }
                        }

                        provider_errors += 1;
                        if should_retry(&reason, provider_errors, &self.config.recovery) {
                            on_event(AgentEvent::Retrying {
                                reason:  reason.label().into(),
                                attempt: provider_errors,
                                message: format!(
                                    "Provider error — retrying ({}/{})...",
                                    provider_errors,
                                    self.config.recovery.max_retries
                                ),
                            });
                            sleep_backoff(&reason, provider_errors, &self.config.recovery).await;
                            continue;
                        }

                        // Try fallback model once
                        if !self.config.recovery.fallback_model.is_empty()
                            && provider_errors == self.config.recovery.max_retries + 1
                        {
                            warn!("provider error — trying fallback model: {}",
                                  self.config.recovery.fallback_model);
                            on_event(AgentEvent::Retrying {
                                reason:  "fallback_model".into(),
                                attempt: provider_errors,
                                message: format!(
                                    "Switching to fallback model: {}",
                                    self.config.recovery.fallback_model
                                ),
                            });
                            let fallback_req = ChatRequest {
                                model: self.config.recovery.fallback_model.clone(),
                                ..req.clone()
                            };
                            match self.provider.stream(fallback_req).await {
                                Ok(s) => break s,
                                Err(e2) => {
                                    let friendly = user_facing_error(&e2, &classify_error(&e2), provider_errors);
                                    on_event(AgentEvent::Error { message: friendly });
                                    return Err(e2);
                                }
                            }
                        }

                        // All retries exhausted — emit friendly error
                        let friendly = user_facing_error(&e, &reason, provider_errors - 1);
                        on_event(AgentEvent::Error { message: friendly });
                        return Err(e);
                    }
                }
            };

            // ── Collect the stream ────────────────────────────────────────
            let turn = match collect_stream(stream, on_event).await {
                Ok(t) => t,
                Err(e) => {
                    // Stream interrupted — inject continuation nudge and retry
                    warn!("stream interrupted: {e}");
                    if nudge_count < self.config.recovery.max_nudge_retries {
                        nudge_count += 1;
                        on_event(AgentEvent::Retrying {
                            reason:  "stream_interrupted".into(),
                            attempt: nudge_count,
                            message: "Response stream was cut off — continuing...".into(),
                        });
                        session.messages.push(Message::user(CONTINUATION_NUDGE));
                        iterations -= 1;
                        continue;
                    }
                    let friendly = user_facing_error(&e, &FailoverReason::StreamInterrupted, nudge_count);
                    on_event(AgentEvent::Error { message: friendly });
                    return Err(e);
                }
            };

            // ── Update token counts ───────────────────────────────────────
            if let Some(ref usage) = turn.usage {
                session.input_tokens  += usage.prompt_tokens;
                session.output_tokens += usage.completion_tokens;
            }

            on_event(AgentEvent::TurnComplete {
                iteration: iterations,
                usage: turn.usage.clone(),
            });

            // ── Empty response nudge ──────────────────────────────────────
            if is_empty_response(&turn.text, turn.tool_calls.len(), &turn.finish_reason) {
                if nudge_count < self.config.recovery.max_nudge_retries {
                    warn!("empty response — nudging model (attempt {})", nudge_count + 1);
                    nudge_count += 1;
                    session.messages.push(Message::user(EMPTY_RESPONSE_NUDGE));
                    iterations -= 1;
                    continue;
                }
                // Exhausted nudges — surface as done with empty text
                on_event(AgentEvent::Done { text: String::new() });
                break;
            }

            // ── Output cap continuation ────────────────────────────────────
            // Model hit max_tokens — append the partial response and inject a
            // continuation nudge so the agent resumes naturally.
            if is_output_cap_reached(&turn.finish_reason) && !turn.text.is_empty() {
                if nudge_count < self.config.recovery.max_nudge_retries {
                    warn!("output cap reached — injecting length continuation nudge");
                    nudge_count += 1;
                    // Keep the partial text as an assistant message
                    session.messages.push(Message::assistant(&turn.text, None));
                    session.messages.push(Message::user(LENGTH_CONTINUATION_NUDGE));
                    final_text.push_str(&turn.text);
                    iterations -= 1;
                    continue;
                }
            }

            // ── Dropped tool call nudge ───────────────────────────────────
            if is_dropped_tool_call(&turn.text, turn.tool_calls.len(), &turn.finish_reason) {
                if nudge_count < self.config.recovery.max_nudge_retries {
                    warn!("dropped tool call — nudging model");
                    nudge_count += 1;
                    session.messages.push(Message::user(DROPPED_TOOLCALL_NUDGE));
                    iterations -= 1;
                    continue;
                }
            }

            // ── Text-only response: done ──────────────────────────────────
            if turn.tool_calls.is_empty() {
                last_had_tool_calls = false;
                session.messages.push(Message::assistant(&turn.text, None));
                final_text = turn.text.clone();

                // Async title generation on first completed exchange
                // (only when session has no title yet — identified by iterations==1)
                if iterations == 1 {
                    let user_msg = session.messages.iter()
                        .find(|m| m.role == crate::types::Role::User)
                        .map(|m| m.content.as_text().to_owned())
                        .unwrap_or_default();
                    spawn_title_generation(
                        self.provider.clone(),
                        self.config.model.clone(),
                        self.store.clone(),
                        session.id.clone(),
                        user_msg,
                        turn.text.clone(),
                    );
                }

                on_event(AgentEvent::Done { text: turn.text });
                break;
            }

            // ── Tool calls: execute and continue ─────────────────────────
            //
            // IMPORTANT: append the assistant message BEFORE tool results.
            // The role-alternation invariant:
            //   assistant(tool_calls) → tool → tool → assistant → ...
            // Violating this causes a 400 from most providers.
            last_had_tool_calls = true;
            let tool_calls = finalize_tool_calls(turn.tool_calls)?;
            session.messages.push(
                Message::assistant(&turn.text, Some(tool_calls.clone()))
            );

            for call in &tool_calls {
                on_event(AgentEvent::ToolStart {
                    name: call.function.name.clone(),
                    args: call.function.arguments.clone(),
                });

                let args   = call.function.parse_args();
                let result = self.tools.dispatch(&call.function.name, args).await
                    .unwrap_or_else(|e| {
                        serde_json::json!({"error": e.to_string()}).to_string()
                    });

                on_event(AgentEvent::ToolDone {
                    name:       call.function.name.clone(),
                    result_len: result.len(),
                });

                session.messages.push(
                    Message::tool_result(&call.id, &call.function.name, result)
                );
            }
            // → back to top of loop
        }

        // ── Persist to DB ─────────────────────────────────────────────────
        self.store.flush_messages(&session.id, &session.messages)?;
        if let Some(usage) = self.last_usage(session) {
            self.store.update_session_activity(&session.id, usage.0, usage.1)?;
        }

        info!("turn complete: {} iterations, {} msgs in history",
              iterations, session.messages.len());

        Ok(final_text)
    }

    /// Build the wire-form messages array.
    /// - Prepends system message
    /// - Deep-clones each message via to_wire()
    /// - Canonicalizes tool call arguments (sort_keys) for Anthropic cache stability
    fn build_wire_messages(&self, session: &Session) -> Vec<serde_json::Value> {
        let mut wire = vec![
            serde_json::json!({
                "role":    "system",
                "content": session.system_prompt,
            })
        ];

        for msg in &session.messages {
            let mut v = msg.to_wire();

            // Canonicalize tool call arguments in-place on the wire copy
            if let Some(calls) = v.get_mut("tool_calls").and_then(|c| c.as_array_mut()) {
                for call in calls {
                    if let Some(args) = call.pointer_mut("/function/arguments") {
                        if let Some(s) = args.as_str() {
                            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
                                *args = serde_json::Value::String(
                                    serde_json::to_string(&parsed).unwrap()
                                );
                            }
                        }
                    }
                }
            }

            wire.push(v);
        }
        wire
    }

    fn last_usage(&self, session: &Session) -> Option<(u64, u64)> {
        if session.input_tokens > 0 || session.output_tokens > 0 {
            Some((session.input_tokens, session.output_tokens))
        } else {
            None
        }
    }
}

// ── Stream collector ────────────────────────────────────────────────────────

/// Accumulate all stream events into a TurnResult.
async fn collect_stream(
    mut stream: std::pin::Pin<Box<dyn futures::Stream<Item = anyhow::Result<StreamEvent>> + Send>>,
    on_event: &mut impl FnMut(AgentEvent),
) -> anyhow::Result<TurnResult> {
    let mut result  = TurnResult::default();
    let mut partial: Vec<PartialToolCall> = Vec::new();

    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta(text) => {
                on_event(AgentEvent::TextDelta { text: text.clone() });
                result.text.push_str(&text);
            }
            StreamEvent::ThinkingDelta(text) => {
                on_event(AgentEvent::Thinking { text: text.clone() });
                result.thinking.push_str(&text);
                // NOT added to result.text — thinking is display-only
            }
            StreamEvent::ToolCallStart { index, id, name } => {
                while partial.len() <= index {
                    partial.push(PartialToolCall::default());
                }
                partial[index].id   = Some(id);
                partial[index].name = name;
            }
            StreamEvent::ToolCallArgsDelta { index, fragment } => {
                if let Some(p) = partial.get_mut(index) {
                    p.arguments.push_str(&fragment);
                }
            }
            StreamEvent::Done { finish_reason, usage } => {
                result.finish_reason = finish_reason;
                result.usage         = usage;
            }
        }
    }

    result.tool_calls = partial
        .into_iter()
        .enumerate()
        .filter(|(_, p)| !p.name.is_empty())
        .map(|(i, p)| ToolCall {
            id:   p.id.unwrap_or_else(|| format!("call_{i}")),
            kind: "function".into(),
            function: crate::types::FunctionCall {
                name:      p.name,
                arguments: p.arguments,
            },
        })
        .collect();

    Ok(result)
}

/// Validate and finalize tool calls from a turn.
fn finalize_tool_calls(tool_calls: Vec<ToolCall>) -> anyhow::Result<Vec<ToolCall>> {
    use crate::sanitize::repair_tool_arguments;
    tool_calls
        .into_iter()
        .enumerate()
        .map(|(i, mut tc)| {
            // Repair arguments using sanitizer (handles empty + malformed)
            tc.function.arguments = repair_tool_arguments(
                &tc.function.arguments,
                &tc.function.name,
            );
            if tc.function.arguments.is_empty() {
                tc.function.arguments = "{}".into();
            }
            if tc.id.is_empty() {
                tc.id = format!("call_{i}");
            }
            Ok(tc)
        })
        .collect()
}

// ── Partial tool call ───────────────────────────────────────────────────────

#[derive(Default)]
struct PartialToolCall {
    id:        Option<String>,
    name:      String,
    arguments: String,
}
