//! Plugin host — attach external tools to the agent loop.
//!
//! Two attachment models:
//!
//! ## 1. Subprocess tool (recommended)
//! Any process that speaks the helios tool protocol over stdin/stdout.
//! Works for Python, Node.js, Go, shell scripts — any language.
//!
//! ```text
//! Core ? Tool:   {"id":"1","method":"schema"}
//! Tool ? Core:   {"id":"1","result":{name, description, parameters}}
//!
//! Core ? Tool:   {"id":"2","method":"execute","params":{...}}
//! Tool ? Core:   {"id":"2","result":"<json string>"}
//! ```
//!
//! ## 2. Directory auto-discovery
//! Point [`discover_subprocess_tools`] at a directory and it will spawn
//! every executable it finds, call `schema`, and register the ones that
//! respond correctly. Drop a new script in the directory — it gets picked up
//! on next startup with no recompile needed.

pub mod subprocess;
pub mod discover;

pub use subprocess::SubprocessTool;
pub use discover::discover_subprocess_tools;
