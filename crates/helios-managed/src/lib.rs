//! helios-managed — subagent delegation and iteration budget management.
//!
//! # Status: stub
//!
//! This crate will provide:
//!
//! - **`IterationBudget`** — shared budget between a parent agent and its
//!   spawned subagents, so child agents cannot run forever independently.
//!
//! - **`DelegationContext`** — carries the parent session ID, model,
//!   provider, and toolset into a child agent spawn.
//!
//! - **`delegate` tool** — a built-in tool the agent can call to spin up
//!   a subagent for a focused sub-task, get back a structured result, and
//!   continue the parent turn.
//!
//! # Planned API
//!
//! ```ignore
//! // In the parent agent turn:
//! let result = delegate(DelegationContext {
//!     task:     "Research the latest Rust async runtimes and compare them.",
//!     model:    "claude-haiku-4-5",  // cheaper model for sub-tasks
//!     budget:   10,                  // max iterations for the child
//!     tools:    vec!["web_fetch"],   // restricted toolset
//! }).await?;
//! ```

/// Placeholder — will become the subagent delegation runtime.
pub struct ManagedAgent;

impl ManagedAgent {
    pub fn new() -> Self { Self }
}

impl Default for ManagedAgent {
    fn default() -> Self { Self::new() }
}
