//! File tools - read and write files.

use async_trait::async_trait;
use serde_json::Value;
use helios_core::{Tool, ToolSchema};

// -- Read -------------------------------------------------------------------

#[derive(Default)]
pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str { "read_file" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "read_file".into(),
            description: "Read the contents of a file. Returns the file content as text.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type":        "string",
                        "description": "Absolute or relative path to the file"
                    },
                    "offset": {
                        "type":        "integer",
                        "description": "Line number to start reading from (1-indexed, optional)"
                    },
                    "limit": {
                        "type":        "integer",
                        "description": "Maximum number of lines to return (optional)"
                    }
                },
                "required": ["path"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let path = args["path"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: path"))?;

        let content = match tokio::fs::read_to_string(path).await {
            Ok(s) => s,
            Err(e) => return Ok(serde_json::json!({
                "error":   "read_failed",
                "message": e.to_string(),
                "path":    path,
            }).to_string()),
        };

        let lines: Vec<&str> = content.lines().collect();
        let total_lines = lines.len();

        let offset = args["offset"].as_u64().map(|n| (n as usize).saturating_sub(1)).unwrap_or(0);
        let limit  = args["limit"].as_u64().map(|n| n as usize).unwrap_or(usize::MAX);

        let slice: Vec<&str> = lines.iter()
            .skip(offset)
            .take(limit)
            .copied()
            .collect();

        Ok(serde_json::json!({
            "path":        path,
            "content":     slice.join("\n"),
            "total_lines": total_lines,
            "lines_returned": slice.len(),
        }).to_string())
    }
}

// -- Write ------------------------------------------------------------------

#[derive(Default)]
pub struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str { "write_file" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "write_file".into(),
            description: "Write content to a file. Creates the file and any missing parent directories. \
                          Overwrites existing content unless append=true.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type":        "string",
                        "description": "Path to write to"
                    },
                    "content": {
                        "type":        "string",
                        "description": "Content to write"
                    },
                    "append": {
                        "type":        "boolean",
                        "description": "Append to file instead of overwriting (default false)",
                        "default":     false
                    }
                },
                "required": ["path", "content"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let path = args["path"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: path"))?;
        let content = args["content"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing required argument: content"))?;
        let append = args["append"].as_bool().unwrap_or(false);

        // Create parent dirs if needed
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await
                    .map_err(|e| anyhow::anyhow!("failed to create parent dirs: {e}"))?;
            }
        }

        let bytes_written = content.len();
        let result = if append {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new()
                .create(true).append(true).open(path).await?;
            file.write_all(content.as_bytes()).await?;
            Ok(())
        } else {
            tokio::fs::write(path, content).await
        };

        match result {
            Ok(()) => Ok(serde_json::json!({
                "success":       true,
                "path":          path,
                "bytes_written": bytes_written,
            }).to_string()),
            Err(e) => Ok(serde_json::json!({
                "error":   "write_failed",
                "message": e.to_string(),
                "path":    path,
            }).to_string()),
        }
    }
}
