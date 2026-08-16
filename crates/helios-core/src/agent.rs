//! The agent loop — the core while-loop that drives every conversation turn.
//!
//! This module knows nothing about:
//! - What provider is being used
//! - What tools are registered
//! - What frontend is consuming events
//!
//! It only knows: call provider → collect stream → execute tool calls → loop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::provider::Provider;
use crate::store::SessionStore;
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
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            model:          String::from("gpt-4o"),
            max_iterations: 50,
            max_tokens:     8192,
            temperature:    None,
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
    pub provider:  Arc<dyn Provider>,
    pub tools:     ToolRouter,
    pub store:     Arc<SessionStore>,
    pub config:    LoopConfig,
    /// Set to true from another thread to interrupt the current turn cleanly.
    pub interrupt: Arc<AtomicBool>,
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
            interrupt: Arc::new(AtomicBool::new(false)),
        }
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

        let mut iterations = 0usize;
        let mut final_text = String::new();

        loop {
            if self.interrupt.load(Ordering::Relaxed) {
                warn!("agent interrupted after {} iterations", iterations);
                break;
            }
            if iterations >= self.config.max_iterations {
                warn!("max iterations ({}) reached", self.config.max_iterations);
                break;
            }
            iterations += 1;
            debug!("iteration {}", iterations);

            // Build the wire message list (deep clone, never mutate stored)
            let wire_messages = self.build_wire_messages(session);

            // Get tool schemas (availability TTL-cached)
            let tool_schemas = self.tools.api_schemas().await;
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

            // Call the provider
            let stream = match self.provider.stream(req).await {
                Ok(s) => s,
                Err(e) => {
                    on_event(AgentEvent::Error { message: e.to_string() });
                    return Err(e);
                }
            };

            // Collect the stream
            let turn = collect_stream(stream, on_event).await?;

            // Update token counts
            if let Some(ref usage) = turn.usage {
                session.input_tokens  += usage.prompt_tokens;
                session.output_tokens += usage.completion_tokens;
            }

            on_event(AgentEvent::TurnComplete {
                iteration: iterations,
                usage: turn.usage.clone(),
            });

            // ── Text-only response: we are done ───────────────────────────
            if turn.tool_calls.is_empty() {
                session.messages.push(Message::assistant(&turn.text, None));
                final_text = turn.text.clone();
                on_event(AgentEvent::Done { text: turn.text });
                break;
            }

            // ── Tool calls: execute and continue ─────────────────────────
            //
            // IMPORTANT: append the assistant message BEFORE tool results.
            // The role-alternation invariant is:
            //   assistant(tool_calls) → tool → tool → assistant(tool_calls) → …
            // Violating this causes a 400 from most providers.
            let tool_calls = finalize_tool_calls(turn.tool_calls)?;
            session.messages.push(
                Message::assistant(&turn.text, Some(tool_calls.clone()))
            );

            for call in &tool_calls {
                on_event(AgentEvent::ToolStart {
                    name: call.function.name.clone(),
                    args: call.function.arguments.clone(),
                });

                let args = call.function.parse_args();
                let result = self.tools.dispatch(&call.function.name, args).await
                    .unwrap_or_else(|e| {
                        serde_json::json!({"error": e.to_string()}).to_string()
                    });

                on_event(AgentEvent::ToolDone {
                    name: call.function.name.clone(),
                    result_len: result.len(),
                });

                session.messages.push(
                    Message::tool_result(&call.id, &call.function.name, result)
                );
            }
            // → back to top of loop
        }

        // Persist to DB
        self.store.flush_messages(&session.id, &session.messages)?;
        if let Some(usage) = self.last_usage(session) {
            self.store.update_session_activity(
                &session.id,
                usage.0,
                usage.1,
            )?;
        }

        info!("turn complete: {} iterations, {} msgs in history",
              iterations, session.messages.len());

        Ok(final_text)
    }

    /// Build the wire-form messages array.
    /// - Prepends system message
    /// - Deep-clones each message via to_wire()
    /// - Canonicalizes tool call arguments (sort_keys) for cache stability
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
    let mut result = TurnResult::default();
    // Partial tool call accumulators indexed by tool_call index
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
                // Grow partial list if needed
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
                result.usage = usage;
            }
        }
    }

    // Convert partial tool calls to final ToolCall structs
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
/// Ensures argument JSON is valid; fills in missing IDs.
fn finalize_tool_calls(tool_calls: Vec<ToolCall>) -> anyhow::Result<Vec<ToolCall>> {
    tool_calls
        .into_iter()
        .enumerate()
        .map(|(i, mut tc)| {
            // Validate arguments are real JSON
            if !tc.function.arguments.is_empty() {
                let _: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                    .map_err(|e| anyhow::anyhow!(
                        "tool '{}' returned invalid JSON args: {e}", tc.function.name
                    ))?;
            } else {
                tc.function.arguments = "{}".into();
            }
            // Ensure ID is set
            if tc.id.is_empty() {
                tc.id = format!("call_{i}");
            }
            Ok(tc)
        })
        .collect()
}

// ── Partial tool call (during streaming) ────────────────────────────────────

#[derive(Default)]
struct PartialToolCall {
    id:        Option<String>,
    name:      String,
    arguments: String,
}