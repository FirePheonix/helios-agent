//! Built-in tools -- native Rust implementations of core tools.

pub mod terminal;
pub mod file;
pub mod web;
pub mod search;
pub mod guardrail;
pub mod process_registry;

pub use terminal::{TerminalTool, ListProcessesTool, KillProcessTool};
pub use file::{ReadFileTool, WriteFileTool, ListFilesTool, DeleteFileTool, MoveFileTool, MakeDirTool, GlobTool};
pub use web::{WebSearchTool, WebFetchTool};
pub use search::SessionSearchTool;
pub use guardrail::{GuardrailChecker, GuardrailDecision, GuardrailPolicy, detect_dangerous,
                    apply_output_limit, tool_output_limit, is_sensitive_write_path, TOOL_OUTPUT_LIMITS};
pub use process_registry::ProcessRegistry;

/// Register all built-in tools into a router (except session_search which needs a store).
pub fn register_all(router: &mut helios_core::ToolRouter, registry: &ProcessRegistry) {
    let reg = registry.clone();
    router.register(TerminalTool     { registry: reg.clone() });
    router.register(ListProcessesTool { registry: reg.clone() });
    router.register(KillProcessTool  { registry: reg });
    router.register(ReadFileTool::default());
    router.register(WriteFileTool::default());
    router.register(ListFilesTool::default());
    router.register(DeleteFileTool::default());
    router.register(MoveFileTool::default());
    router.register(MakeDirTool::default());
    router.register(GlobTool::default());
    router.register(WebSearchTool::default());
    router.register(WebFetchTool::default());
}
