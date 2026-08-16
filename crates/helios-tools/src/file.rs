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

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use helios_core::Tool;
    use std::path::PathBuf;

    fn tmp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("helios_test_{name}_{}", std::process::id()))
    }

    // ── ReadFileTool ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn read_entire_file() {
        let path = tmp_path("read_all");
        tokio::fs::write(&path, "line1\nline2\nline3\n").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap()})).await.unwrap()
        ).unwrap();

        assert_eq!(r["total_lines"], 3);
        assert_eq!(r["lines_returned"], 3);
        assert!(r["content"].as_str().unwrap().contains("line1"));
        assert!(r["content"].as_str().unwrap().contains("line3"));

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn read_with_offset() {
        let path = tmp_path("read_offset");
        tokio::fs::write(&path, "A\nB\nC\nD\nE\n").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "offset": 3})).await.unwrap()
        ).unwrap();

        // offset 3 means start at line 3 (1-indexed), so C, D, E
        let content = r["content"].as_str().unwrap();
        assert!(!content.contains('A'));
        assert!(!content.contains('B'));
        assert!(content.contains('C'));
        assert!(r["lines_returned"].as_u64().unwrap() <= 3);

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn read_with_limit() {
        let path = tmp_path("read_limit");
        tokio::fs::write(&path, "1\n2\n3\n4\n5\n").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "limit": 2})).await.unwrap()
        ).unwrap();

        assert_eq!(r["lines_returned"], 2);
        assert_eq!(r["total_lines"], 5);

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn read_with_offset_and_limit() {
        let path = tmp_path("read_off_lim");
        tokio::fs::write(&path, "A\nB\nC\nD\nE\n").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "offset": 2, "limit": 2})).await.unwrap()
        ).unwrap();

        assert_eq!(r["lines_returned"], 2);
        let content = r["content"].as_str().unwrap();
        assert!(content.contains('B'));
        assert!(content.contains('C'));
        assert!(!content.contains('A'));
        assert!(!content.contains('D'));

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn read_nonexistent_file_returns_error_json() {
        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": "/no/such/file/xyz.txt"})).await.unwrap()
        ).unwrap();
        assert_eq!(r["error"], "read_failed");
        assert!(!r["message"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn read_missing_path_arg_errors() {
        let t = ReadFileTool;
        assert!(t.run(serde_json::json!({})).await.is_err());
    }

    #[tokio::test]
    async fn read_empty_file() {
        let path = tmp_path("read_empty");
        tokio::fs::write(&path, "").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap()})).await.unwrap()
        ).unwrap();

        assert_eq!(r["total_lines"], 0);
        assert_eq!(r["lines_returned"], 0);

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn read_unicode_content() {
        let path = tmp_path("read_uni");
        tokio::fs::write(&path, "こんにちは\n🌟\nПривет\n").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap()})).await.unwrap()
        ).unwrap();

        let content = r["content"].as_str().unwrap();
        assert!(content.contains("こんにちは"));
        assert!(content.contains("Привет"));

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn read_offset_beyond_eof_returns_empty() {
        let path = tmp_path("read_eof");
        tokio::fs::write(&path, "one\ntwo\n").await.unwrap();

        let t = ReadFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "offset": 999})).await.unwrap()
        ).unwrap();

        assert_eq!(r["lines_returned"], 0);

        tokio::fs::remove_file(&path).await.ok();
    }

    // ── WriteFileTool ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn write_creates_new_file() {
        let path = tmp_path("write_new");
        let t = WriteFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "content": "hello"})).await.unwrap()
        ).unwrap();

        assert_eq!(r["success"], true);
        assert_eq!(r["bytes_written"], 5);
        let content = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(content, "hello");

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn write_overwrites_existing_file() {
        let path = tmp_path("write_overwrite");
        tokio::fs::write(&path, "old content").await.unwrap();

        let t = WriteFileTool;
        t.run(serde_json::json!({"path": path.to_str().unwrap(), "content": "new"})).await.unwrap();

        let content = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(content, "new");

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn write_append_mode() {
        let path = tmp_path("write_append");
        tokio::fs::write(&path, "line1\n").await.unwrap();

        let t = WriteFileTool;
        t.run(serde_json::json!({"path": path.to_str().unwrap(), "content": "line2\n", "append": true})).await.unwrap();

        let content = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(content, "line1\nline2\n");

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn write_creates_parent_directories() {
        let dir = std::env::temp_dir().join(format!("helios_mkdir_{}", std::process::id()));
        let path = dir.join("sub").join("file.txt");

        let t = WriteFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "content": "created"})).await.unwrap()
        ).unwrap();

        assert_eq!(r["success"], true);
        assert!(path.exists());

        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    #[tokio::test]
    async fn write_empty_content() {
        let path = tmp_path("write_empty");
        let t = WriteFileTool;
        let r: serde_json::Value = serde_json::from_str(
            &t.run(serde_json::json!({"path": path.to_str().unwrap(), "content": ""})).await.unwrap()
        ).unwrap();
        assert_eq!(r["success"], true);
        assert_eq!(r["bytes_written"], 0);

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn write_unicode_content() {
        let path = tmp_path("write_uni");
        let t = WriteFileTool;
        let text = "こんにちは 🌟";
        t.run(serde_json::json!({"path": path.to_str().unwrap(), "content": text})).await.unwrap();
        let back = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(back, text);

        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn write_missing_path_errors() {
        assert!(WriteFileTool.run(serde_json::json!({"content": "v"})).await.is_err());
    }

    #[tokio::test]
    async fn write_missing_content_errors() {
        assert!(WriteFileTool.run(serde_json::json!({"path": "/tmp/x"})).await.is_err());
    }

    // ── tool metadata ────────────────────────────────────────────────────────

    #[test]
    fn read_tool_name_and_toolset() {
        let t = ReadFileTool;
        assert_eq!(t.name(), "read_file");
        assert_eq!(t.toolset(), "core");
    }

    #[test]
    fn write_tool_name_and_toolset() {
        let t = WriteFileTool;
        assert_eq!(t.name(), "write_file");
        assert_eq!(t.toolset(), "core");
    }

    #[test]
    fn read_tool_schema_has_required_path() {
        let schema = ReadFileTool.schema();
        let req = schema.parameters["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "path"));
    }

    #[test]
    fn write_tool_schema_has_required_fields() {
        let schema = WriteFileTool.schema();
        let req = schema.parameters["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "path"));
        assert!(req.iter().any(|v| v == "content"));
    }
}
