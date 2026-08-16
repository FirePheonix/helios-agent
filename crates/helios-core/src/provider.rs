//! Provider trait — anything that can stream a chat completion response.

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;

use crate::types::{ChatRequest, StreamEvent};

/// Anything that can answer a chat request with a streaming response.
///
/// One implementation covers OpenAI + all OpenAI-compatible endpoints
/// (Ollama, OpenRouter, DeepSeek, xAI, Nous, etc.).
/// A second implementation covers the native Anthropic Messages API
/// (needed for proper prompt-cache control headers).
#[async_trait]
pub trait Provider: Send + Sync {
    /// Name of this provider (for logging and display)
    fn name(&self) -> &str;

    /// Stream a chat completion request.
    /// Returns a stream of `StreamEvent`s that the agent loop collects.
    async fn stream(
        &self,
        req: ChatRequest,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = anyhow::Result<StreamEvent>> + Send>>>;

    /// Whether this provider supports explicit prompt-cache control headers.
    /// If true, the loop will inject Anthropic-style cache_control markers.
    fn supports_prompt_caching(&self) -> bool { false }

    /// Whether to send an empty tools array or omit the tools field entirely
    /// when no tools are available. Some providers error on `"tools": []`.
    fn send_empty_tools_array(&self) -> bool { false }
}