//! Amazon Bedrock provider - uses the AWS SDK with profile-based credentials.
//! Converts the OpenAI-format ChatRequest into Bedrock Converse API calls
//! and streams results back as StreamEvents.

use std::collections::HashMap;
use std::pin::Pin;
use async_trait::async_trait;
use futures::Stream;
use tracing::debug;
use aws_sdk_bedrockruntime::Client;
use aws_sdk_bedrockruntime::types::{
    ContentBlock, ConversationRole, Message as BMessage,
    SystemContentBlock, Tool as BTool, ToolConfiguration,
    ToolInputSchema, ToolSpecification,
};
use aws_smithy_types::{Document, Number as SmithyNumber};
use helios_core::{ChatRequest, Provider, StreamEvent, TokenUsage};

pub struct BedrockProvider {
    /// Stored SDK config — used to create a fresh client per call.
    /// AWS Bedrock's HTTP/2 connections have a limited lifetime and can be
    /// reset by the server (GoAway). Recreating the client per call ensures
    /// we never reuse a stale connection.
    sdk_config: aws_config::SdkConfig,
    region:     String,
}

impl BedrockProvider {
    pub async fn new(region: impl Into<String>) -> anyhow::Result<Self> {
        let region_str = region.into();
        let sdk_config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new(region_str.clone()))
            .load()
            .await;
        Ok(Self { sdk_config, region: region_str })
    }

    /// Create a fresh Bedrock client for each request.
    ///
    /// AWS Bedrock's load balancer sends HTTP/2 GoAway frames on connections
    /// that have been used for too many requests or are being retired.
    /// Creating a new client per request ensures each API call gets a fresh
    /// TCP + TLS + HTTP/2 connection that hasn't seen GoAway.
    fn fresh_client(&self) -> Client {
        use aws_sdk_bedrockruntime::config::retry::RetryConfig;
        let retry_config = RetryConfig::standard().with_max_attempts(1);
        let client_config = aws_sdk_bedrockruntime::Config::builder()
            .behavior_version(aws_sdk_bedrockruntime::config::BehaviorVersion::latest())
            .credentials_provider(
                self.sdk_config.credentials_provider()
                    .expect("credentials must be configured")
                    .clone()
            )
            .region(self.sdk_config.region().cloned())
            .retry_config(retry_config)
            .build();
        Client::from_conf(client_config)
    }
}

/// Convert a `serde_json::Value` into an `aws_smithy_types::Document`.
/// The stable SDK doesn't expose `TryFrom<serde_json::Value>` so we do it manually.
fn json_to_doc(v: serde_json::Value) -> Document {
    match v {
        serde_json::Value::Null    => Document::Null,
        serde_json::Value::Bool(b) => Document::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Document::Number(SmithyNumber::NegInt(i))
            } else if let Some(u) = n.as_u64() {
                Document::Number(SmithyNumber::PosInt(u))
            } else {
                Document::Number(SmithyNumber::Float(n.as_f64().unwrap_or(0.0)))
            }
        }
        serde_json::Value::String(s) => Document::String(s),
        serde_json::Value::Array(arr) => {
            Document::Array(arr.into_iter().map(json_to_doc).collect())
        }
        serde_json::Value::Object(obj) => {
            let map: HashMap<String, Document> = obj
                .into_iter()
                .map(|(k, v)| (k, json_to_doc(v)))
                .collect();
            Document::Object(map)
        }
    }
}

#[async_trait]
impl Provider for BedrockProvider {
    fn name(&self) -> &str { "bedrock" }

    async fn stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = anyhow::Result<StreamEvent>> + Send>>> {
        // Convert OpenAI-format messages to Bedrock Converse format
        let mut system_blocks: Vec<SystemContentBlock> = Vec::new();
        let mut b_messages: Vec<BMessage> = Vec::new();

        for msg in &req.messages {
            let role = msg["role"].as_str().unwrap_or("user");
            let content = msg["content"].as_str().unwrap_or("");

            match role {
                "system" => {
                    system_blocks.push(
                        SystemContentBlock::Text(content.to_owned())
                    );
                }
                "user" => {
                    b_messages.push(
                        BMessage::builder()
                            .role(ConversationRole::User)
                            .content(ContentBlock::Text(content.to_owned()))
                            .build()?
                    );
                }
                "assistant" => {
                    // Check for tool_calls
                    if let Some(calls) = msg["tool_calls"].as_array() {
                        let mut parts = Vec::new();
                        // Only add text block if content is non-empty —
                        // Bedrock rejects empty text content blocks
                        if !content.is_empty() {
                            parts.push(ContentBlock::Text(content.to_owned()));
                        }
                        for call in calls {
                            let name  = call["function"]["name"].as_str().unwrap_or("");
                            let args  = call["function"]["arguments"].as_str().unwrap_or("{}");
                            let id    = call["id"].as_str().unwrap_or("");
                            let input: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::json!({}));
                            let doc   = json_to_doc(input);
                            parts.push(ContentBlock::ToolUse(
                                aws_sdk_bedrockruntime::types::ToolUseBlock::builder()
                                    .tool_use_id(id)
                                    .name(name)
                                    .input(doc)
                                    .build()?
                            ));
                        }
                        if !parts.is_empty() {
                            b_messages.push(
                                BMessage::builder()
                                    .role(ConversationRole::Assistant)
                                    .set_content(Some(parts))
                                    .build()?
                            );
                        }
                    } else if !content.is_empty() {
                        // Only push plain assistant messages with non-empty content
                        b_messages.push(
                            BMessage::builder()
                                .role(ConversationRole::Assistant)
                                .content(ContentBlock::Text(content.to_owned()))
                                .build()?
                        );
                    }
                    // Skip entirely if content is empty and no tool_calls
                    // (can happen from ephemeral/nudge messages in history)
                }
                "tool" => {
                    // Tool result - maps to user message with tool_result content
                    let call_id = msg["tool_call_id"].as_str().unwrap_or("");
                    let result  = msg["content"].as_str().unwrap_or("");
                    let result_content = aws_sdk_bedrockruntime::types::ToolResultContentBlock::Text(result.to_owned());
                    let tool_result = aws_sdk_bedrockruntime::types::ToolResultBlock::builder()
                        .tool_use_id(call_id)
                        .content(result_content)
                        .build()?;
                    b_messages.push(
                        BMessage::builder()
                            .role(ConversationRole::User)
                            .content(ContentBlock::ToolResult(tool_result))
                            .build()?
                    );
                }
                _ => {}
            }
        }

        // Build tool config
        let tool_config = if !req.tools.is_empty() {
            let mut specs = Vec::new();
            for t in &req.tools {
                let f = &t["function"];
                let name  = f["name"].as_str().unwrap_or("tool");
                let desc  = f["description"].as_str().unwrap_or("");
                let params = f["parameters"].clone();
                let schema_doc = json_to_doc(params);
                let spec = ToolSpecification::builder()
                    .name(name)
                    .description(desc)
                    .input_schema(ToolInputSchema::Json(schema_doc))
                    .build()?;
                specs.push(BTool::ToolSpec(spec));
            }
            let mut cfg_builder = ToolConfiguration::builder();
            for spec in specs { cfg_builder = cfg_builder.tools(spec); }
            Some(cfg_builder.build()?)
        } else {
            None
        };

        debug!("Bedrock converse model={}", req.model);

        // Build and send the streaming request
        // Use a fresh client per request to avoid stale HTTP/2 connections (GoAway)
        let client = self.fresh_client();
        let mut builder = client
            .converse_stream()
            .model_id(&req.model)
            .set_system(if system_blocks.is_empty() { None } else { Some(system_blocks) })
            .set_tool_config(tool_config);
        for msg in b_messages {
            builder = builder.messages(msg);
        }
        // max_tokens via inference config
        builder = builder.inference_config(
            aws_sdk_bedrockruntime::types::InferenceConfiguration::builder()
                .max_tokens(req.max_tokens as i32)
                .build()
        );

        let resp = builder.send().await
            .map_err(|e| anyhow::anyhow!("Bedrock error: {e}"))?;

        // Consume the EventReceiver (uses .recv(), not Stream trait) inline to avoid naming private type
        let mut event_recv = resp.stream;
        let event_stream = async_stream::stream! {
            let mut tool_index: usize = 0;
            let mut input_tokens:  u64 = 0;
            let mut output_tokens: u64 = 0;
            // Bedrock sends Metadata (with usage) AFTER MessageStop.
            // Buffer the finish_reason here and emit Done only after we have usage.
            let mut pending_finish_reason: Option<String> = None;

            loop {
                let result = event_recv.recv().await;
                let event = match result {
                    // GoAway / connection close after MessageStop is expected — treat as end of stream.
                    Err(e) => {
                        let msg = e.to_string().to_lowercase();
                        if msg.contains("goaway") || msg.contains("no_error") || msg.contains("connection reset") {
                            // Graceful server-side close — flush pending Done if we have one
                            if let Some(reason) = pending_finish_reason.take() {
                                yield Ok(StreamEvent::Done {
                                    finish_reason: reason,
                                    usage: Some(TokenUsage {
                                        prompt_tokens:      input_tokens,
                                        completion_tokens:  output_tokens,
                                        total_tokens:       input_tokens + output_tokens,
                                        cache_read_tokens:  0,
                                        cache_write_tokens: 0,
                                    }),
                                });
                            }
                            break;
                        }
                        yield Err(anyhow::anyhow!("stream error: {e}"));
                        return;
                    }
                    Ok(None) => {
                        // Clean stream end — emit pending Done
                        if let Some(reason) = pending_finish_reason.take() {
                            yield Ok(StreamEvent::Done {
                                finish_reason: reason,
                                usage: Some(TokenUsage {
                                    prompt_tokens:      input_tokens,
                                    completion_tokens:  output_tokens,
                                    total_tokens:       input_tokens + output_tokens,
                                    cache_read_tokens:  0,
                                    cache_write_tokens: 0,
                                }),
                            });
                        }
                        break;
                    }
                    Ok(Some(e)) => e,
                };

            use aws_sdk_bedrockruntime::types::ConverseStreamOutput::*;
            match event {
                ContentBlockDelta(d) => {
                    if let Some(delta) = d.delta {
                        use aws_sdk_bedrockruntime::types::ContentBlockDelta::*;
                        match delta {
                            Text(t) => yield Ok(StreamEvent::TextDelta(t)),
                            ToolUse(tu) => {
                                yield Ok(StreamEvent::ToolCallArgsDelta {
                                    index: tool_index,
                                    fragment: tu.input,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                ContentBlockStart(s) => {
                    if let Some(start) = s.start {
                        use aws_sdk_bedrockruntime::types::ContentBlockStart::*;
                        match start {
                            ToolUse(tu) => {
                                tool_index = s.content_block_index as usize;
                                yield Ok(StreamEvent::ToolCallStart {
                                    index: tool_index,
                                    id:    tu.tool_use_id,
                                    name:  tu.name,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                Metadata(m) => {
                    if let Some(usage) = m.usage {
                        input_tokens  = usage.input_tokens as u64;
                        output_tokens = usage.output_tokens as u64;
                    }
                    // If MessageStop already arrived (pending_finish_reason is set),
                    // emit the Done event now that we have the token counts.
                    if let Some(reason) = pending_finish_reason.take() {
                        yield Ok(StreamEvent::Done {
                            finish_reason: reason,
                            usage: Some(TokenUsage {
                                prompt_tokens:      input_tokens,
                                completion_tokens:  output_tokens,
                                total_tokens:       input_tokens + output_tokens,
                                cache_read_tokens:  0,
                                cache_write_tokens: 0,
                            }),
                        });
                    }
                }
                MessageStop(ms) => {
                    let reason = match ms.stop_reason {
                        aws_sdk_bedrockruntime::types::StopReason::EndTurn        => "stop",
                        aws_sdk_bedrockruntime::types::StopReason::ToolUse        => "tool_calls",
                        aws_sdk_bedrockruntime::types::StopReason::MaxTokens      => "length",
                        _ => "stop",
                    };
                    // Don't emit Done yet — wait for the Metadata event that
                    // carries the token usage (it arrives after MessageStop in
                    // the Bedrock Converse stream). Store the reason and emit
                    // Done once Metadata (or stream end) is received.
                    pending_finish_reason = Some(reason.to_owned());
                }
                _ => {}
            }
        } // end loop
        }; // end async_stream::stream!

        Ok(Box::pin(event_stream))
    }
}
