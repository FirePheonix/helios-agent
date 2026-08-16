//! Google Gemini provider — native REST API with streaming.
//!
//! Uses the `generateContent` / `streamGenerateContent` endpoint.
//! Supports Gemini 2.5 Pro/Flash including thinking blocks.
//!
//! # Auto-detection
//!
//! Set `GEMINI_API_KEY` in your environment. Provider will be auto-detected.
//!
//! # Default model
//!
//! `gemini-2.5-flash`

use std::pin::Pin;
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use tracing::{debug, warn};

use helios_core::{ChatRequest, Provider, StreamEvent, TokenUsage};

const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

pub struct GeminiProvider {
    api_key: String,
    client:  reqwest::Client,
}

impl GeminiProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            client:  reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(300))
                .build()
                .expect("http client"),
        }
    }
}

#[async_trait]
impl Provider for GeminiProvider {
    fn name(&self) -> &str { "gemini" }

    async fn stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = anyhow::Result<StreamEvent>> + Send>>> {
        // Convert OpenAI-format messages to Gemini format
        let mut system_instruction: Option<String> = None;
        let mut contents: Vec<Value> = Vec::new();

        for msg in &req.messages {
            let role = msg["role"].as_str().unwrap_or("user");
            let text = msg["content"].as_str().unwrap_or("");

            match role {
                "system" => {
                    system_instruction = Some(text.to_owned());
                }
                "user" | "tool" => {
                    contents.push(json!({
                        "role": "user",
                        "parts": [{"text": text}]
                    }));
                }
                "assistant" => {
                    // Handle tool calls
                    if let Some(calls) = msg["tool_calls"].as_array() {
                        let parts: Vec<Value> = calls.iter().map(|c| {
                            let name = c["function"]["name"].as_str().unwrap_or("");
                            let args: Value = serde_json::from_str(
                                c["function"]["arguments"].as_str().unwrap_or("{}")
                            ).unwrap_or(json!({}));
                            json!({"functionCall": {"name": name, "args": args}})
                        }).collect();
                        contents.push(json!({"role": "model", "parts": parts}));
                    } else {
                        contents.push(json!({
                            "role": "model",
                            "parts": [{"text": text}]
                        }));
                    }
                }
                _ => {}
            }
        }

        // Build tool declarations
        let tools: Vec<Value> = if !req.tools.is_empty() {
            let declarations: Vec<Value> = req.tools.iter().map(|t| {
                json!({
                    "name":        t["function"]["name"],
                    "description": t["function"]["description"],
                    "parameters":  t["function"]["parameters"],
                })
            }).collect();
            vec![json!({"functionDeclarations": declarations})]
        } else {
            vec![]
        };

        let mut body = json!({
            "contents":          contents,
            "generationConfig":  {
                "maxOutputTokens": req.max_tokens,
            },
        });
        if let Some(si) = system_instruction {
            body["systemInstruction"] = json!({"parts": [{"text": si}]});
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(temp) = req.temperature {
            body["generationConfig"]["temperature"] = json!(temp);
        }

        let url = format!(
            "{}/{}:streamGenerateContent?key={}&alt=sse",
            GEMINI_API_BASE, req.model, self.api_key
        );
        debug!("POST {}", &url[..url.len().min(80)]);

        let response = self.client.post(&url).json(&body).send().await?;
        if !response.status().is_success() {
            let status = response.status();
            let text   = response.text().await.unwrap_or_default();
            anyhow::bail!("Gemini error {status}: {text}");
        }

        let byte_stream = response.bytes_stream();
        Ok(Box::pin(parse_gemini_sse(byte_stream)))
    }
}

fn parse_gemini_sse(
    byte_stream: impl Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
) -> impl Stream<Item = anyhow::Result<StreamEvent>> + Send {
    let mut buffer  = String::new();
    let mut in_calls: Vec<(usize, String, String)> = Vec::new(); // (index, name, args_so_far)

    async_stream::stream! {
        futures::pin_mut!(byte_stream);
        while let Some(chunk) = byte_stream.next().await {
            let chunk = match chunk {
                Ok(c)  => c,
                Err(e) => { yield Err(e.into()); return; }
            };
            buffer.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_owned();
                buffer.drain(..=pos);
                if line.is_empty() || !line.starts_with("data: ") { continue; }

                let json_str = &line["data: ".len()..];
                let v: Value = match serde_json::from_str(json_str) {
                    Ok(v)  => v,
                    Err(e) => { warn!("Gemini SSE parse: {e}"); continue; }
                };

                // Extract candidates
                let Some(candidates) = v["candidates"].as_array() else { continue };
                let Some(candidate)  = candidates.first() else { continue };
                let finish = candidate["finishReason"].as_str().unwrap_or("");

                // Extract parts
                if let Some(parts) = candidate["content"]["parts"].as_array() {
                    for part in parts {
                        if let Some(text) = part["text"].as_str() {
                            if !text.is_empty() {
                                yield Ok(StreamEvent::TextDelta(text.to_owned()));
                            }
                        }
                        if let Some(thought) = part["thought"].as_bool() {
                            if thought {
                                if let Some(text) = part["text"].as_str() {
                                    yield Ok(StreamEvent::ThinkingDelta(text.to_owned()));
                                }
                            }
                        }
                        if let Some(fc) = part.get("functionCall") {
                            let name  = fc["name"].as_str().unwrap_or("").to_owned();
                            let args  = serde_json::to_string(&fc["args"]).unwrap_or_default();
                            let index = in_calls.len();
                            let id    = format!("call_{index}");
                            yield Ok(StreamEvent::ToolCallStart { index, id: id.clone(), name: name.clone() });
                            yield Ok(StreamEvent::ToolCallArgsDelta { index, fragment: args });
                            in_calls.push((index, name, id));
                        }
                    }
                }

                // Usage
                let usage = if !finish.is_empty() {
                    let input  = v["usageMetadata"]["promptTokenCount"].as_u64().unwrap_or(0);
                    let output = v["usageMetadata"]["candidatesTokenCount"].as_u64().unwrap_or(0);
                    Some(TokenUsage {
                        prompt_tokens:      input,
                        completion_tokens:  output,
                        total_tokens:       input + output,
                        cache_read_tokens:  0,
                        cache_write_tokens: 0,
                    })
                } else {
                    None
                };

                if !finish.is_empty() {
                    let reason = match finish {
                        "STOP"           => "stop",
                        "MAX_TOKENS"     => "length",
                        "FUNCTION_CALL"  => "tool_calls",
                        _                => "stop",
                    };
                    yield Ok(StreamEvent::Done {
                        finish_reason: reason.into(),
                        usage,
                    });
                }
            }
        }
    }
}
