//! LLM provider implementations.
//!
//! - [`openai::OpenAIProvider`] — covers OpenAI, Ollama, OpenRouter, DeepSeek,
//!   xAI, Nous, NVIDIA, and any OpenAI-compatible endpoint.
//! - [`anthropic::AnthropicProvider`] — native Anthropic Messages API with
//!   proper prompt-cache control headers.

pub mod openai;
pub mod anthropic;
pub mod bedrock;

pub use openai::OpenAIProvider;
pub use anthropic::AnthropicProvider;
pub use bedrock::BedrockProvider;
