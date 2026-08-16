//! LLM provider implementations.
//!
//! - [`openai::OpenAIProvider`] — covers OpenAI, Ollama, OpenRouter, DeepSeek,
//!   xAI, Nous, NVIDIA, and any OpenAI-compatible endpoint.
//! - [`anthropic::AnthropicProvider`] — native Anthropic Messages API with
//!   proper prompt-cache control headers.
//! - [`bedrock::BedrockProvider`] — AWS Bedrock Converse API.
//! - [`gemini::GeminiProvider`] — Google Gemini native REST API.
//! - [`model_timeout`] — per-model HTTP timeout registry.

pub mod openai;
pub mod anthropic;
pub mod bedrock;
pub mod gemini;
pub mod model_timeout;

pub use openai::OpenAIProvider;
pub use anthropic::AnthropicProvider;
pub use bedrock::BedrockProvider;
pub use gemini::GeminiProvider;
pub use model_timeout::request_timeout;
