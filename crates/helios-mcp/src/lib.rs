//! helios-mcp -- attach external tools to the agent loop via subprocess protocol.
//!
//! Any process that speaks the Helios tool protocol over stdin/stdout.
//! Works for Python, Node.js, Go, shell scripts -- any language.
//!
//! ```text
//! Core -> Tool:   {"id":"1","method":"schema"}
//! Tool -> Core:   {"id":"1","result":{name, description, parameters}}
//!
//! Core -> Tool:   {"id":"2","method":"execute","params":{...}}
//! Tool -> Core:   {"id":"2","result":"<json string>"}
//! ```
//!
//! Drop a new script in `~/.helios/tools/` and it gets picked up
//! on next startup with no recompile needed.

pub mod subprocess;
pub mod discover;

pub use subprocess::SubprocessTool;
pub use discover::discover_subprocess_tools;
