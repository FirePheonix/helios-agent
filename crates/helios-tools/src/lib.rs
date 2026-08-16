//! Built-in tools -- native Rust implementations of core tools.
//!
//! Each tool implements [`helios_core::Tool`] and can be registered
//! into a [`helios_core::ToolRouter`] with zero overhead.

pub mod terminal;
pub mod file;
pub mod web;
pub mod search;
pub mod guardrail;

pub use terminal::TerminalTool;
pub use file::{ReadFileTool, WriteFileTool};
pub use web::WebSearchTool;
pub use search::SessionSearchTool;
pub use guardrail::{GuardrailChecker, GuardrailDecision, GuardrailPolicy, detect_dangerous};

/// Register all built-in tools into a router (except session_search which needs a store).
pub fn register_all(router: &mut helios_core::ToolRouter) {
    router.register(TerminalTool::default());
    router.register(ReadFileTool::default());
    router.register(WriteFileTool::default());
    router.register(WebSearchTool::default());
}
