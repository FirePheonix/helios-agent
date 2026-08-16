//! helios-core — the agent loop kernel.
//!
//! # What lives here
//!
//! Only the irreducible minimum needed to run the agentic loop:
//! - Shared wire types (`types`)
//! - `Provider` trait — anything that streams chat completions
//! - `Tool` trait + `ToolRouter` — dispatch any registered tool
//! - `Agent` — the while-loop that calls provider, dispatches tools, loops
//! - `SessionStore` — SQLite WAL persistence
//!
//! # What does NOT live here
//!
//! Concrete providers  → `helios-provider`
//! Built-in tools      → `helios-tools`
//! MCP/subprocess host → `helios-mcp`
//! Config / paths      → `helios-config`
//! Memory backends     → `helios-memory`
//! Skills system       → `helios-skills`
//! Cron scheduler      → `helios-cron`
//! Platform gateway    → `helios-gateway`
//! Subagent delegation → `helios-managed`
//! CLI binary          → `helios-cli`

pub mod agent;
pub mod provider;
pub mod store;
pub mod tools;
pub mod types;

pub use agent::{Agent, LoopConfig, Session};
pub use provider::Provider;
pub use store::SessionStore;
pub use tools::{Tool, ToolRouter};
pub use types::{
    AgentEvent, ChatRequest, Content, FunctionCall, Message, Role,
    StreamEvent, ToolCall, ToolSchema, TokenUsage, TurnResult,
};
