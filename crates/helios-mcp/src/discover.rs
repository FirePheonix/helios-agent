//! Auto-discovery of subprocess tools from a directory.
//!
//! Scans a directory for executables (or scripts with a known extension),
//! probes each one for a schema response, and returns the ones that respond.
//!
//! Usage:
//! ```ignore
//! let tools = discover_subprocess_tools("~/.helios/tools").await;
//! for tool in tools {
//!     router.register_boxed(Box::new(tool));
//! }
//! ```
//!
//! A minimal Python tool that works with this system:
//! ```text
//! #!/usr/bin/env python3
//! import sys, json
//!
//! SCHEMA = {
//!     "name": "my_tool",
//!     "description": "Does something useful",
//!     "parameters": {
//!         "type": "object",
//!         "properties": {"input": {"type": "string"}},
//!         "required": ["input"]
//!     }
//! }
//!
//! for line in sys.stdin:
//!     req = json.loads(line.strip())
//!     if req["method"] == "schema":
//!         print(json.dumps({"id": req["id"], "result": json.dumps(SCHEMA)}), flush=True)
//!     elif req["method"] == "execute":
//!         result = {"output": req["params"]["input"].upper()}
//!         print(json.dumps({"id": req["id"], "result": json.dumps(result)}), flush=True)
//! ```

use std::path::Path;
use tracing::{debug, info, warn};
use helios_core::Tool;
use crate::subprocess::SubprocessTool;

/// Scan `dir` for tool scripts / executables and probe each one.
/// Returns all tools that successfully respond to a `schema` request.
pub async fn discover_subprocess_tools(dir: impl AsRef<Path>) -> Vec<SubprocessTool> {
    let dir = dir.as_ref();
    let mut tools = Vec::new();

    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            debug!("tool discovery: cannot read {}: {e}", dir.display());
            return tools;
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() { continue; }

        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

        // Determine how to invoke the script
        let command: Vec<String> = match ext {
            "py"  => vec!["python3".into(), path.to_string_lossy().into()],
            "js"  => vec!["node".into(),    path.to_string_lossy().into()],
            "rb"  => vec!["ruby".into(),    path.to_string_lossy().into()],
            "sh"  => vec!["sh".into(),      path.to_string_lossy().into()],
            // Bare executable (compiled tool, no extension)
            "" => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let meta = match std::fs::metadata(&path) {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    if meta.permissions().mode() & 0o111 == 0 { continue; }
                }
                vec![path.to_string_lossy().into()]
            }
            _ => continue,
        };

        debug!("probing tool candidate: {:?}", command);
        match SubprocessTool::probe(command).await {
            Some(tool) => {
                info!("discovered plugin tool: {}", tool.name());
                tools.push(tool);
            }
            None => {
                warn!("candidate did not respond to schema probe: {}", path.display());
            }
        }
    }

    info!("tool discovery complete: {} plugin tools found in {}", tools.len(), dir.display());
    tools
}
