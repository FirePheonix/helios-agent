//! Native Anthropic Messages API provider.
//!
//! Uses the Anthropic Messages API directly (not the OpenAI compatibility
//! layer) so we get proper prompt-cache control headers, thinking blocks,
//! and accurate token usage including cache_read / cache_write tokens.
//!
//! # Prompt caching — 4 breakpoints
//!
//! Anthropic supports up to 4 cache breakpoints per request. We place them at:
//!
//! 1. End of the static system prompt (always, `ephemeral` or `persistent`)
//! 2. End of the tool schema array (when tools are present)
//! 3. Last-but-one completed tool-call transaction (assistant + tool-result pair)
//! 4. Most recent completed tool-call transaction
//!
//! This gives maximum cache reuse across consecutive turns in the same session.
//!
//! ## TTL variants
//!
//! `cache_ttl` controls how long Anthropic holds cached prefixes:
//! - `"ephemeral"` (default) — 5 minutes, no extra cost
//! - `"persistent"` — 1 hour, billed at 25% of write cost per hour
//!
//! Set `HELIOS_CACHE_TTL=persistent` for long coding sessions.

use std::pin::Pin;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use tracing::{debug, warn};

use helios_core::{ChatRequest, Provider, StreamEvent, TokenUsage};

const ANTHROPIC_API_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION:  &str = "2023-06-01";
const ANTHROPIC_BETA:     &str = "prompt-caching-2024-07-31";

pub struct AnthropicProvider {
    api_key:   String,
    client:    Client,
    cache_ttl: String, // "ephemeral" | "persistent"
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        let cache_ttl = std::env::var("HELIOS_CACHE_TTL")
            .unwrap_or_else(|_| "ephemeral".into());
        Self {
            api_key:   api_key.into(),
            cache_ttl: if cache_ttl == "persistent" { "persistent".into() } else { "ephemeral".into() },
            client:    Client::builder()
                .timeout(std::time::Duration::from_secs(600)) // longer for thinking models
                .build()
                .expect("Failed to build HTTP client"),
        }
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &str { "anthropic" }
    fn supports_prompt_caching(&self) -> bool { true }

    async fn stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = anyhow::Result<StreamEvent>> + Send>>> {
        // ── Convert messages ──────────────────────────────────────────────
        let (system_blocks, messages) = convert_messages_with_cache(&req.messages, &self.cache_ttl);

        // ── Convert tools with cache breakpoint on schema ─────────────────
        let tools = build_tools_with_cache(&req.tools, &self.cache_ttl);

        // ── Build request body ────────────────────────────────────────────
        let mut body = json!({
            "model":      req.model,
            "max_tokens": req.max_tokens,
            "stream":     true,
            "messages":   messages,
        });

        if !system_blocks.is_empty() {
            body["system"] = Value::Array(system_blocks);
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = json!(temp);
        }

        // Enable extended thinking for models that support it
        if is_thinking_model(&req.model) {
            body["thinking"] = json!({
                "type": "enabled",
                "budget_tokens": 10000,
            });
            // Thinking requires temperature=1
            body["temperature"] = json!(1);
        }

        debug!("POST {} model={} cache_ttl={}", ANTHROPIC_API_URL, req.model, self.cache_ttl);

        let response = self.client
            .post(ANTHROPIC_API_URL)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("anthropic-beta", ANTHROPIC_BETA)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("Anthropic error {status}: {text}");
        }

        let byte_stream = response.bytes_stream();
        Ok(Box::pin(parse_anthropic_sse(byte_stream)))
    }
}

// ── Cache helpers ──────────────────────────────────────────────────────────

fn cache_control(ttl: &str) -> Value {
    json!({"type": ttl})
}

/// Returns true if the model supports extended thinking.
fn is_thinking_model(model: &str) -> bool {
    model.contains("claude-3-7") || model.contains("claude-opus-4")
}

/// Build the system blocks array.
/// Breakpoint 1 goes on the last (or only) system block — the static prefix.
fn build_system_blocks(system_text: &str, ttl: &str) -> Vec<Value> {
    // Split on a magic comment if present for static/volatile split, otherwise treat all as static
    let marker = "\n\n<!-- VOLATILE -->\n";
    if let Some(split_pos) = system_text.find(marker) {
        let static_part  = &system_text[..split_pos];
        let volatile_part = &system_text[split_pos + marker.len()..];
        vec![
            // Breakpoint 1: end of static prefix
            json!({ "type": "text", "text": static_part,   "cache_control": cache_control(ttl) }),
            // Breakpoint 2: end of volatile tail (no cache — changes every turn)
            json!({ "type": "text", "text": volatile_part }),
        ]
    } else {
        // Single block — breakpoint 1 on entire system prompt
        vec![
            json!({ "type": "text", "text": system_text, "cache_control": cache_control(ttl) }),
        ]
    }
}

/// Place a cache breakpoint on the last tool in the schema array (breakpoint 2 slot).
fn build_tools_with_cache(openai_tools: &[Value], ttl: &str) -> Vec<Value> {
    let mut tools: Vec<Value> = openai_tools.iter().map(|t| {
        let f = &t["function"];
        json!({
            "name":         f["name"],
            "description":  f["description"],
            "input_schema": f["parameters"],
        })
    }).collect();

    // Cache breakpoint on the last tool — tool schemas rarely change within a session
    if let Some(last) = tools.last_mut() {
        last["cache_control"] = cache_control(ttl);
    }
    tools
}

// ── Message format conversion with cache breakpoints ──────────────────────

/// Convert OpenAI-format wire messages to Anthropic format, injecting up to
/// 2 cache breakpoints on the last two completed tool-call transactions
/// (breakpoints 3 and 4).
///
/// A "completed transaction" is an assistant message with tool_calls followed
/// immediately by one or more tool-result user messages.
fn convert_messages_with_cache(messages: &[Value], ttl: &str) -> (Vec<Value>, Vec<Value>) {
    let mut system_text = String::new();
    let mut raw: Vec<Value> = Vec::new();

    // First pass: extract system and build flat message list
    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("");
        match role {
            "system" => {
                if let Some(s) = msg["content"].as_str() {
                    system_text = s.to_owned();
                }
            }
            "user" | "assistant" => {
                raw.push(convert_single_message(msg));
            }
            "tool" => {
                // Merge consecutive tool results into one user message
                let tool_use_id = msg["tool_call_id"].as_str().unwrap_or("");
                let content     = msg["content"].as_str().unwrap_or("");
                let block = json!({
                    "type":        "tool_result",
                    "tool_use_id": tool_use_id,
                    "content":     content,
                });
                // Append to last user message if it already has tool_results, else push new
                if let Some(last) = raw.last_mut() {
                    if last["role"] == "user" {
                        if let Some(arr) = last["content"].as_array_mut() {
                            arr.push(block);
                            continue;
                        }
                    }
                }
                raw.push(json!({ "role": "user", "content": [block] }));
            }
            _ => {}
        }
    }

    // Second pass: find the last 2 completed tool-call transactions and mark them
    // A transaction boundary = assistant message with tool_use blocks
    let mut transaction_ends: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let msg = &raw[i];
        // An assistant message with tool_use content = start of a transaction
        if msg["role"] == "assistant" && has_tool_use(msg) {
            // Walk forward past all the tool-result user messages
            let mut j = i + 1;
            while j < raw.len() {
                if raw[j]["role"] == "user" && has_tool_result(&raw[j]) {
                    j += 1;
                } else {
                    break;
                }
            }
            // j-1 is the last tool-result message of this transaction
            if j > i + 1 {
                transaction_ends.push(j - 1);
            }
            i = j;
        } else {
            i += 1;
        }
    }

    // Place cache breakpoints on the last 2 transaction ends (breakpoints 3 & 4)
    let bp_indices: Vec<usize> = transaction_ends.iter()
        .rev()
        .take(2)
        .copied()
        .collect();

    for idx in &bp_indices {
        if let Some(msg) = raw.get_mut(*idx) {
            inject_cache_control_on_last_block(msg, ttl);
        }
    }

    let system_blocks = if system_text.is_empty() {
        vec![]
    } else {
        build_system_blocks(&system_text, ttl)
    };

    (system_blocks, raw)
}

/// Convert a single non-system OpenAI message to Anthropic format.
fn convert_single_message(msg: &Value) -> Value {
    let role = msg["role"].as_str().unwrap_or("user");

    // Assistant with tool_calls
    if role == "assistant" {
        if let Some(calls) = msg["tool_calls"].as_array() {
            let mut content: Vec<Value> = Vec::new();
            let text = msg["content"].as_str().unwrap_or("");
            if !text.is_empty() {
                content.push(json!({ "type": "text", "text": text }));
            }
            for call in calls {
                let name  = call["function"]["name"].as_str().unwrap_or("");
                let args  = call["function"]["arguments"].as_str().unwrap_or("{}");
                let id    = call["id"].as_str().unwrap_or("");
                let input: Value = serde_json::from_str(args).unwrap_or(json!({}));
                content.push(json!({
                    "type":        "tool_use",
                    "id":          id,
                    "name":        name,
                    "input":       input,
                }));
            }
            return json!({ "role": "assistant", "content": content });
        }
    }

    // Plain user or assistant
    json!({ "role": role, "content": msg["content"] })
}

fn has_tool_use(msg: &Value) -> bool {
    msg["content"].as_array()
        .map(|arr| arr.iter().any(|b| b["type"] == "tool_use"))
        .unwrap_or(false)
}

fn has_tool_result(msg: &Value) -> bool {
    msg["content"].as_array()
        .map(|arr| arr.iter().any(|b| b["type"] == "tool_result"))
        .unwrap_or(false)
}

/// Inject `cache_control` on the last content block of a message.
fn inject_cache_control_on_last_block(msg: &mut Value, ttl: &str) {
    if let Some(arr) = msg["content"].as_array_mut() {
        if let Some(last) = arr.last_mut() {
            last["cache_control"] = cache_control(ttl);
        }
    }
}

// ── Anthropic SSE parser ──────────────────────────────────────────────────

fn parse_anthropic_sse(
    byte_stream: impl Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
) -> impl Stream<Item = anyhow::Result<StreamEvent>> + Send {
    let mut buffer = String::new();
    let mut input_tokens:  u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut cache_read:    u64 = 0;
    let mut cache_write:   u64 = 0;
    let mut tool_index: usize = 0;

    async_stream::stream! {
        futures::pin_mut!(byte_stream);
        while let Some(chunk) = byte_stream.next().await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => { yield Err(e.into()); return; }
            };
            buffer.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_owned();
                buffer.drain(..=pos);

                if line.is_empty() { continue; }
                if let Some(data) = line.strip_prefix("data: ") {
                    let v: Value = match serde_json::from_str(data) {
                        Ok(v) => v,
                        Err(e) => { warn!("Anthropic SSE parse: {e}"); continue; }
                    };

                    match v["type"].as_str().unwrap_or("") {
                        "message_start" => {
                            if let Some(u) = v["message"]["usage"].as_object() {
                                input_tokens  = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                                cache_read    = u.get("cache_read_input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                                cache_write   = u.get("cache_creation_input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                            }
                        }

                        "content_block_start" => {
                            let block = &v["content_block"];
                            match block["type"].as_str().unwrap_or("") {
                                "tool_use" => {
                                    tool_index = v["index"].as_u64().unwrap_or(0) as usize;
                                    yield Ok(StreamEvent::ToolCallStart {
                                        index: tool_index,
                                        id:    block["id"].as_str().unwrap_or("").to_owned(),
                                        name:  block["name"].as_str().unwrap_or("").to_owned(),
                                    });
                                }
                                _ => {}
                            }
                        }

                        "content_block_delta" => {
                            let delta = &v["delta"];
                            match delta["type"].as_str().unwrap_or("") {
                                "text_delta" => {
                                    if let Some(text) = delta["text"].as_str() {
                                        yield Ok(StreamEvent::TextDelta(text.to_owned()));
                                    }
                                }
                                "input_json_delta" => {
                                    if let Some(frag) = delta["partial_json"].as_str() {
                                        yield Ok(StreamEvent::ToolCallArgsDelta {
                                            index:    tool_index,
                                            fragment: frag.to_owned(),
                                        });
                                    }
                                }
                                "thinking_delta" => {
                                    if let Some(text) = delta["thinking"].as_str() {
                                        yield Ok(StreamEvent::ThinkingDelta(text.to_owned()));
                                    }
                                }
                                _ => {}
                            }
                        }

                        "message_delta" => {
                            if let Some(u) = v.get("usage") {
                                output_tokens = u["output_tokens"].as_u64().unwrap_or(0);
                            }
                            let stop_reason = v["delta"]["stop_reason"].as_str().unwrap_or("stop");
                            yield Ok(StreamEvent::Done {
                                finish_reason: stop_reason.to_owned(),
                                usage: Some(TokenUsage {
                                    prompt_tokens:      input_tokens,
                                    completion_tokens:  output_tokens,
                                    total_tokens:       input_tokens + output_tokens,
                                    cache_read_tokens:  cache_read,
                                    cache_write_tokens: cache_write,
                                }),
                            });
                        }

                        _ => {}
                    }
                }
            }
        }
    }
}
