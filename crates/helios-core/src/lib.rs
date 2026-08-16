//! helios-core — the agent loop kernel.
//!
//! # What lives here
//!
//! - Shared wire types (`types`)
//! - `Provider` trait — anything that streams chat completions
//! - `Tool` trait + `ToolRouter` — dispatch any registered tool
//! - `Agent` — the while-loop that calls provider, dispatches tools, loops
//! - `SessionStore` — SQLite WAL persistence
//! - `compress` — context compression (prevents context-window overflow)
//! - `recover`  — error recovery (rate limits, empty responses, fallback model)
//! - `sanitize` — message sanitization (surrogates, malformed tool args)

pub mod agent;
pub mod compress;
pub mod provider;
pub mod recover;
pub mod sanitize;
pub mod store;
pub mod title;
pub mod tools;
pub mod types;

pub use agent::{Agent, LoopConfig, Session};
pub use compress::{
    CompressionConfig, Compressor, SummarizingCompressor, TokenEstimator,
};
pub use provider::Provider;
pub use recover::{
    FailoverReason, RecoveryConfig, classify_error,
    EMPTY_RESPONSE_NUDGE, DROPPED_TOOLCALL_NUDGE, CONTINUATION_NUDGE,
};
pub use sanitize::sanitize_messages;
pub use store::{SessionStore, SearchResult, ModelUsageRow, CronJobRow};
pub use title::spawn_title_generation;
pub use tools::{Tool, ToolRouter};
pub use types::{
    AgentEvent, ChatRequest, Content, FunctionCall, Message, Role,
    StreamEvent, ToolCall, ToolSchema, TokenUsage, TurnResult,
};
