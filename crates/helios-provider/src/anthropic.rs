//! Native Anthropic Messages API provider.
//!
//! # Native web search
//!
//! When `HELIOS_ANTHROPIC_SEARCH=1` is set (or auto-detected on models that
//! support it), a `web_search_tool` is injected into every request.
//! Anthropic executes the search server-side â€” no separate API key or HTTP
//! call from helios. Results appear as `tool_result` blocks in the stream.
//!
//! Requires beta header: `web-search-2025-03-05`
//! Supported models: claude-3-5-sonnet-20241022+, claude-3-7-*, claude-opus-4-*
//!
//! # Prompt caching â€” 4 breakpoints
//!
//! 1. End of the static system prompt
//! 2. End of the tool schema array
//! 3. Last-but-one completed tool-call transaction
//! 4. Most recent completed tool-call transaction
//!
//! Set `HELIOS_CACHE_TTL=persistent` for 1-hour TTL (default: ephemeral/5min).

use std::pin::Pin;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use tracing::{debug, info, warn};

use helios_core::{ChatRequest, Provider, StreamEvent, TokenUsage};

const ANTHROPIC_API_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION:  &str = "2023-06-01";

/// Beta headers â€” comma-separated when multiple are needed
const BETA_CACHE:  &str = "prompt-caching-2024-07-31";
const BETA_SEARCH: &str = "web-search-2025-03-05";

pub struct AnthropicProvider {
    api_key:        String,
    client:         Client,
    cache_ttl:      String,
    /// Inject native web search tool into every request.
    native_search:  bool,
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        let cache_ttl = std::env::var("HELIOS_CACHE_TTL")
            .unwrap_or_else(|_| "ephemeral".into());

        // Enable native search if explicitly set, or auto-enable for supported models
        // (can always be overridden per-request)
        let native_search = std::env::var("HELIOS_ANTHROPIC_SEARCH")
            .map(|v| v == "1" || v.to_lowercase() == "true")
            .unwrap_or(true); // default ON â€” Anthropic search is free to declare

        if native_search {
            info!("Anthropic native web search enabled (set HELIOS_ANTHROPIC_SEARCH=0 to disable)");
        }

        Self {
            api_key:       api_key.into(),
            cache_ttl:     if cache_ttl == "persistent" { "persistent".into() } else { "ephemeral".into() },
            native_search,
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(600))
                .build()
                .expect("Failed to build HTTP client"),
        }
    }
}

/// Returns true if the model supports Anthropic's native web_search_tool.
fn supports_native_search(model: &str) -> bool {
    let m = model.to_lowercase();
    m.contains("claude-3-5-sonnet") && !m.contains("20240620") // 3-5 sonnet Oct 2024+
        || m.contains("claude-3-7")
        || m.contains("claude-opus-4")
        || m.contains("claude-sonnet-4")
        || m.contains("claude-haiku-4")
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &str { "anthropic" }
    fn supports_prompt_caching(&self) -> bool { true }

    async fn stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = anyhow::Result<StreamEvent>> + Send>>> {
        let use_search = self.native_search && supports_native_search(&req.model);

        // â”€â”€ Convert messages â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
        let (system_blocks, messages) = convert_messages_with_cache(&req.messages, &self.cache_ttl);

        // â”€â”€ Build tools array â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
        // Start with agent-registered tools (converted + cache breakpoint)
        let mut tools = build_tools_with_cache(&req.tools, &self.cache_ttl);

        // Inject Anthropic native web_search_tool if supported
        // It goes LAST in the array so it doesn't disturb existing cache breakpoints
        if use_search {
            tools.push(json!({
                "type": "web_search_tool",
                "name": "web_search",
                "max_uses": 5,
            }));
            debug!("Anthropic native web_search_tool injected");
        }

        // â”€â”€ Build request body â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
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

        // Extended thinking for supported models
        if is_thinking_model(&req.model) {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": 10000 });
            body["temperature"] = json!(1);
        }

        // â”€â”€ Beta headers â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
        // Combine cache + search beta headers if both are active
        let beta_header = if use_search {
            format!("{},{}", BETA_CACHE, BETA_SEARCH)
        } else {
            BETA_CACHE.to_owned()
        };

        debug!("POST {} model={} cache_ttl={} search={}", ANTHROPIC_API_URL, req.model, self.cache_ttl, use_search);

        let response = self.client
            .post(ANTHROPIC_API_URL)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("anthropic-beta", &beta_header)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let text   = response.text().await.unwrap_or_default();
            anyhow::bail!("Anthropic error {status}: {text}");
        }

        let byte_stream = response.bytes_stream();
        Ok(Box::pin(parse_anthropic_sse(byte_stream)))
    }
}

// â”€â”€ Cache helpers â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

fn cache_control(ttl: &str) -> Value {
    json!({"type": ttl})
}

fn is_thinking_model(model: &str) -> bool {
    model.contains("claude-3-7") || model.contains("claude-opus-4")
}

fn build_system_blocks(system_text: &str, ttl: &str) -> Vec<Value> {
    let marker = "\n\n<!-- VOLATILE -->\n";
    if let Some(split_pos) = system_text.find(marker) {
        let static_part   = &system_text[..split_pos];
        let volatile_part = &system_text[split_pos + marker.len()..];
        vec![
            json!({ "type": "text", "text": static_part,   "cache_control": cache_control(ttl) }),
            json!({ "type": "text", "text": volatile_part }),
        ]
    } else {
        vec![ json!({ "type": "text", "text": system_text, "cache_control": cache_control(ttl) }) ]
    }
}

fn build_tools_with_cache(openai_tools: &[Value], ttl: &str) -> Vec<Value> {
    let mut tools: Vec<Value> = openai_tools.iter().map(|t| {
        let f = &t["function"];
        json!({
            "name":         f["name"],
            "description":  f["description"],
            "input_schema": f["parameters"],
        })
    }).collect();

    if let Some(last) = tools.last_mut() {
        last["cache_control"] = cache_control(ttl);
    }
    tools
}

// â”€â”€ Message conversion with cache breakpoints â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

fn convert_messages_with_cache(messages: &[Value], ttl: &str) -> (Vec<Value>, Vec<Value>) {
    let mut system_text = String::new();
    let mut raw: Vec<Value> = Vec::new();

    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("");
        match role {
            "system" => {
                if let Some(s) = msg["content"].as_str() { system_text = s.to_owned(); }
            }
            "user" | "assistant" => {
                raw.push(convert_single_message(msg));
            }
            "tool" => {
                let tool_use_id = msg["tool_call_id"].as_str().unwrap_or("");
                let content     = msg["content"].as_str().unwrap_or("");
                let block = json!({
                    "type":        "tool_result",
                    "tool_use_id": tool_use_id,
                    "content":     content,
                });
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

    // Place cache breakpoints on the last 2 completed tool-call transactions
    let mut transaction_ends: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i]["role"] == "assistant" && has_tool_use(&raw[i]) {
            let mut j = i + 1;
            while j < raw.len() && raw[j]["role"] == "user" && has_tool_result(&raw[j]) {
                j += 1;
            }
            if j > i + 1 { transaction_ends.push(j - 1); }
            i = j;
        } else {
            i += 1;
        }
    }

    for idx in transaction_ends.iter().rev().take(2) {
        if let Some(msg) = raw.get_mut(*idx) {
            inject_cache_control_on_last_block(msg, ttl);
        }
    }

    let system_blocks = if system_text.is_empty() { vec![] } else { build_system_blocks(&system_text, ttl) };
    (system_blocks, raw)
}

fn convert_single_message(msg: &Value) -> Value {
    let role = msg["role"].as_str().unwrap_or("user");
    if role == "assistant" {
        if let Some(calls) = msg["tool_calls"].as_array() {
            let mut content: Vec<Value> = Vec::new();
            let text = msg["content"].as_str().unwrap_or("");
            if !text.is_empty() { content.push(json!({ "type": "text", "text": text })); }
            for call in calls {
                let name  = call["function"]["name"].as_str().unwrap_or("");
                let args  = call["function"]["arguments"].as_str().unwrap_or("{}");
                let id    = call["id"].as_str().unwrap_or("");
                let input: Value = serde_json::from_str(args).unwrap_or(json!({}));
                content.push(json!({ "type": "tool_use", "id": id, "name": name, "input": input }));
            }
            return json!({ "role": "assistant", "content": content });
        }
    }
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

fn inject_cache_control_on_last_block(msg: &mut Value, ttl: &str) {
    if let Some(arr) = msg["content"].as_array_mut() {
        if let Some(last) = arr.last_mut() {
            last["cache_control"] = cache_control(ttl);
        }
    }
}

// â”€â”€ SSE parser â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

fn parse_anthropic_sse(
    byte_stream: impl Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
) -> impl Stream<Item = anyhow::Result<StreamEvent>> + Send {
    let mut buffer = String::new();
    let mut input_tokens:  u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut cache_read:    u64 = 0;
    let mut cache_write:   u64 = 0;
    let mut tool_index: usize  = 0;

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
                                    let name = block["name"].as_str().unwrap_or("");
                                    // web_search_tool results come back as tool_use blocks
                                    // with name "web_search" â€” treat them like any other tool
                                    tool_index = v["index"].as_u64().unwrap_or(0) as usize;
                                    yield Ok(StreamEvent::ToolCallStart {
                                        index: tool_index,
                                        id:    block["id"].as_str().unwrap_or("").to_owned(),
                                        name:  name.to_owned(),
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
