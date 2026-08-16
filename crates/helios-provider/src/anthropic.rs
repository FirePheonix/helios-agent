//! Native Anthropic Messages API provider.
//!
//! Uses the Anthropic Messages API directly (not the OpenAI compatibility
//! layer) so we get proper prompt-cache control headers, thinking blocks,
//! and accurate token usage including cache_read / cache_write tokens.

use std::pin::Pin;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::Value;
use tracing::{debug, warn};

use helios_core::{ChatRequest, Provider, StreamEvent, TokenUsage};

const ANTHROPIC_API_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION:  &str = "2023-06-01";
const ANTHROPIC_BETA:     &str = "prompt-caching-2024-07-31";

pub struct AnthropicProvider {
    api_key: String,
    client:  Client,
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            client:  Client::builder()
                .timeout(std::time::Duration::from_secs(300))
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
        // Convert OpenAI-format messages to Anthropic format
        let (system_content, messages) = convert_messages(&req.messages);

        // Convert tools to Anthropic format
        let tools: Vec<Value> = req.tools.iter().map(|t| {
            let f = &t["function"];
            serde_json::json!({
                "name":         f["name"],
                "description":  f["description"],
                "input_schema": f["parameters"],
            })
        }).collect();

        let mut body = serde_json::json!({
            "model":      req.model,
            "max_tokens": req.max_tokens,
            "stream":     true,
            "messages":   messages,
        });

        if let Some(sys) = system_content {
            // Inject cache_control on the system prompt for prefix caching
            body["system"] = serde_json::json!([{
                "type": "text",
                "text": sys,
                "cache_control": {"type": "ephemeral"},
            }]);
        }

        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = serde_json::json!(temp);
        }

        debug!("POST {} model={}", ANTHROPIC_API_URL, req.model);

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

// -- Message format conversion ----------------------------------------------

/// Convert OpenAI-format wire messages to Anthropic format.
/// Returns (system_prompt_text, non_system_messages).
fn convert_messages(messages: &[Value]) -> (Option<String>, Vec<Value>) {
    let mut system = None;
    let mut out = Vec::new();

    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("");
        match role {
            "system" => {
                system = msg["content"].as_str().map(str::to_owned);
            }
            "user" | "assistant" => {
                out.push(serde_json::json!({
                    "role": role,
                    "content": msg["content"],
                }));
            }
            "tool" => {
                // Convert OpenAI tool result to Anthropic tool_result block
                let tool_use_id = msg["tool_call_id"].as_str().unwrap_or("");
                let content     = msg["content"].as_str().unwrap_or("");
                out.push(serde_json::json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": content,
                    }]
                }));
            }
            _ => {}
        }
    }
    (system, out)
}

// -- Anthropic SSE parser ---------------------------------------------------

fn parse_anthropic_sse(
    byte_stream: impl Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
) -> impl Stream<Item = anyhow::Result<StreamEvent>> + Send {
    let mut buffer = String::new();
    let mut usage_buf: Option<TokenUsage> = None;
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

                // Anthropic sends "event: ..." and "data: ..." pairs
                if let Some(data) = line.strip_prefix("data: ") {
                    let v: Value = match serde_json::from_str(data) {
                        Ok(v) => v,
                        Err(e) => { warn!("Anthropic SSE parse: {e}"); continue; }
                    };

                    let event_type = v["type"].as_str().unwrap_or("");

                    match event_type {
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
                                "thinking" => {} // handled in delta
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
                                            index: v["index"].as_u64().unwrap_or(0) as usize,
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
                            if let Some(usage) = v.get("usage") {
                                usage_buf = Some(TokenUsage {
                                    prompt_tokens:      0, // in message_start
                                    completion_tokens:  usage["output_tokens"].as_u64().unwrap_or(0),
                                    total_tokens:       0,
                                    cache_read_tokens:  usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                                    cache_write_tokens: usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                                });
                            }
                            let stop_reason = v["delta"]["stop_reason"].as_str().unwrap_or("stop");
                            yield Ok(StreamEvent::Done {
                                finish_reason: stop_reason.to_owned(),
                                usage: usage_buf.take(),
                            });
                        }
                        "message_start" => {
                            // Capture input tokens from message_start usage
                            if let Some(usage) = v["message"]["usage"].as_object() {
                                let it = usage.get("input_tokens")
                                    .and_then(|v| v.as_u64()).unwrap_or(0);
                                usage_buf.get_or_insert_with(TokenUsage::default)
                                    .prompt_tokens = it;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
