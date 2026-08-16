//! OpenAI-compatible provider.
//!
//! Works with any endpoint that speaks the OpenAI Chat Completions API:
//! OpenAI, Ollama, OpenRouter, DeepSeek, xAI, Nous Portal, NVIDIA NIM,
//! LM Studio, and anything else with a `/v1/chat/completions` endpoint.

use std::pin::Pin;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use reqwest::Client;
use serde_json::Value;
use tracing::{debug, trace, warn};

use helios_core::{ChatRequest, Provider, StreamEvent, TokenUsage};

// -- Config -----------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct OpenAIConfig {
    pub base_url: String,
    pub api_key:  String,
    pub name:     String,
}

impl OpenAIConfig {
    pub fn openai(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.openai.com".into(),
            api_key:  api_key.into(),
            name:     "openai".into(),
        }
    }
    pub fn ollama(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key:  "ollama".into(),
            name:     "ollama".into(),
        }
    }
    pub fn openrouter(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://openrouter.ai/api".into(),
            api_key:  api_key.into(),
            name:     "openrouter".into(),
        }
    }
    pub fn groq(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.groq.com/openai".into(),
            api_key:  api_key.into(),
            name:     "groq".into(),
        }
    }

    /// DeepSeek — OpenAI-compatible, specialized for code + reasoning (R1).
    pub fn deepseek(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.deepseek.com".into(),
            api_key:  api_key.into(),
            name:     "deepseek".into(),
        }
    }

    /// xAI / Grok — OpenAI-compatible.
    pub fn xai(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.x.ai/v1".into(),
            api_key:  api_key.into(),
            name:     "xai".into(),
        }
    }

    /// Azure OpenAI — requires deployment ID in the model field.
    /// `base_url` should be the Azure endpoint without the deployment path,
    /// e.g. `https://<resource>.openai.azure.com/openai/deployments`.
    pub fn azure(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key:  api_key.into(),
            name:     "azure".into(),
        }
    }

    pub fn custom(name: impl Into<String>, base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self { name: name.into(), base_url: base_url.into(), api_key: api_key.into() }
    }
}

// -- Provider ---------------------------------------------------------------

pub struct OpenAIProvider {
    config:  OpenAIConfig,
    client:  Client,
    /// HTTP request timeout (set per-model at construction time).
    timeout: std::time::Duration,
}

impl OpenAIProvider {
    pub fn new(config: OpenAIConfig) -> Self {
        // Default 300s; callers use with_timeout() for reasoning models
        Self::with_timeout(config, std::time::Duration::from_secs(300))
    }

    /// Create with an explicit timeout — use `model_timeout::request_timeout(model)`.
    pub fn with_timeout(config: OpenAIConfig, timeout: std::time::Duration) -> Self {
        Self {
            client: Client::builder()
                .timeout(timeout)
                .build()
                .expect("Failed to build HTTP client"),
            timeout,
            config,
        }
    }
}

#[async_trait]
impl Provider for OpenAIProvider {
    fn name(&self) -> &str { &self.config.name }

    async fn stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = anyhow::Result<StreamEvent>> + Send>>> {
        // Azure OpenAI uses a deployment-scoped URL with api-version query param.
        // URL format: <endpoint>/<model>/chat/completions?api-version=2024-10-21
        let url = if self.config.name == "azure" {
            format!(
                "{}/{}/chat/completions?api-version=2024-10-21",
                self.config.base_url.trim_end_matches('/'),
                req.model,
            )
        } else if self.config.name == "xai" {
            // xAI base_url already includes /v1
            format!("{}/chat/completions", self.config.base_url.trim_end_matches('/'))
        } else {
            format!("{}/v1/chat/completions", self.config.base_url.trim_end_matches('/'))
        };

        let mut body = serde_json::json!({
            "model":       req.model,
            "messages":    req.messages,
            "stream":      true,
            "max_tokens":  req.max_tokens,
            // Request token usage in the final stream chunk.
            // Required by OpenRouter, Groq, and other proxies that don't send
            // usage automatically. Native OpenAI also honors this.
            "stream_options": { "include_usage": true },
        });
        if !req.tools.is_empty() {
            body["tools"] = serde_json::Value::Array(req.tools);
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = serde_json::json!(temp);
        }

        debug!("POST {} model={}", url, req.model);

        let mut req_builder = self.client.post(&url);

        // Azure uses api-key header; all others use Authorization: Bearer
        if self.config.name == "azure" {
            req_builder = req_builder.header("api-key", &self.config.api_key);
        } else {
            req_builder = req_builder.header("Authorization", format!("Bearer {}", self.config.api_key));
        }

        let response = req_builder
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("Provider error {status}: {text}");
        }

        // Parse the SSE stream
        let byte_stream = response.bytes_stream();
        let event_stream = parse_sse_stream(byte_stream);

        Ok(Box::pin(event_stream))
    }
}

// -- SSE parser -------------------------------------------------------------

fn parse_sse_stream(
    byte_stream: impl Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
) -> impl Stream<Item = anyhow::Result<StreamEvent>> + Send {
    // We accumulate bytes into lines and parse each `data: {...}` line
    let mut buffer = String::new();
    // Track partial tool calls across chunks
    let mut partial_tools: Vec<PartialTool> = Vec::new();
    let mut usage_buf: Option<TokenUsage> = None;

    async_stream::stream! {
        futures::pin_mut!(byte_stream);
        while let Some(chunk) = byte_stream.next().await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => { yield Err(e.into()); return; }
            };
            buffer.push_str(&String::from_utf8_lossy(&chunk));

            // Process complete lines
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_owned();
                buffer.drain(..=pos);

                if line.is_empty() || line == "data: [DONE]" { continue; }
                if !line.starts_with("data: ") { continue; }

                let json_str = &line["data: ".len()..];
                let v: Value = match serde_json::from_str(json_str) {
                    Ok(v) => v,
                    Err(e) => { warn!("SSE parse error: {e} � line: {json_str}"); continue; }
                };

                // Usage (often on the final chunk)
                if let Some(usage) = v.get("usage").filter(|u| !u.is_null()) {
                    usage_buf = Some(TokenUsage {
                        prompt_tokens:     usage["prompt_tokens"].as_u64().unwrap_or(0),
                        completion_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
                        total_tokens:      usage["total_tokens"].as_u64().unwrap_or(0),
                        cache_read_tokens: usage
                            .pointer("/prompt_tokens_details/cached_tokens")
                            .and_then(|v| v.as_u64()).unwrap_or(0),
                        cache_write_tokens: 0,
                    });
                }

                let choices = match v["choices"].as_array() {
                    Some(c) if !c.is_empty() => c,
                    _ => continue,
                };
                let choice = &choices[0];
                let delta = &choice["delta"];
                let finish = choice["finish_reason"].as_str().unwrap_or("");

                // Text delta
                if let Some(text) = delta["content"].as_str() {
                    if !text.is_empty() {
                        trace!("text delta: {} chars", text.len());
                        yield Ok(StreamEvent::TextDelta(text.to_owned()));
                    }
                }

                // Thinking / reasoning delta (o-series, deepseek-r1, etc.)
                if let Some(thinking) = delta["reasoning_content"].as_str() {
                    if !thinking.is_empty() {
                        yield Ok(StreamEvent::ThinkingDelta(thinking.to_owned()));
                    }
                }

                // Tool call deltas
                if let Some(tool_deltas) = delta["tool_calls"].as_array() {
                    for td in tool_deltas {
                        let index = td["index"].as_u64().unwrap_or(0) as usize;
                        while partial_tools.len() <= index {
                            partial_tools.push(PartialTool::default());
                        }

                        // New tool call starting
                        if let Some(id) = td["id"].as_str() {
                            let name = td["function"]["name"].as_str().unwrap_or("").to_owned();
                            partial_tools[index].id   = id.to_owned();
                            partial_tools[index].name = name.clone();
                            yield Ok(StreamEvent::ToolCallStart {
                                index,
                                id:   id.to_owned(),
                                name,
                            });
                        }

                        // Arguments fragment
                        if let Some(frag) = td["function"]["arguments"].as_str() {
                            if !frag.is_empty() {
                                partial_tools[index].arguments.push_str(frag);
                                yield Ok(StreamEvent::ToolCallArgsDelta {
                                    index,
                                    fragment: frag.to_owned(),
                                });
                            }
                        }
                    }
                }

                // Finish
                if !finish.is_empty() {
                    yield Ok(StreamEvent::Done {
                        finish_reason: finish.to_owned(),
                        usage: usage_buf.take(),
                    });
                }
            }
        }

        // Emit any remaining usage if not yet emitted with a Done event
        if usage_buf.is_some() {
            yield Ok(StreamEvent::Done {
                finish_reason: "stop".into(),
                usage: usage_buf.take(),
            });
        }
    }
}

#[derive(Default)]
struct PartialTool {
    // id and name are yielded inline in ToolCallStart; only arguments need accumulation
    #[allow(dead_code)]
    id:        String,
    #[allow(dead_code)]
    name:      String,
    arguments: String,
}
