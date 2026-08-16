//! File tools -- read, write, and full filesystem operations.

use async_trait::async_trait;
use serde_json::Value;
use helios_core::{Tool, ToolSchema};

// ── ReadFileTool ─────────────────────────────────────────────────────────────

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

        let slice: Vec<&str> = lines.iter().skip(offset).take(limit).copied().collect();

        Ok(serde_json::json!({
            "path":          path,
            "content":       slice.join("\n"),
            "total_lines":   total_lines,
            "lines_returned": slice.len(),
        }).to_string())
    }
}

// ── WriteFileTool ─────────────────────────────────────────────────────────────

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
                    "path":    { "type": "string", "description": "Path to write to" },
                    "content": { "type": "string", "description": "Content to write" },
                    "append":  { "type": "boolean", "description": "Append instead of overwriting", "default": false }
                },
                "required": ["path", "content"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let path    = args["path"].as_str().ok_or_else(|| anyhow::anyhow!("missing: path"))?;
        let content = args["content"].as_str().ok_or_else(|| anyhow::anyhow!("missing: content"))?;
        let append  = args["append"].as_bool().unwrap_or(false);

        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await
                    .map_err(|e| anyhow::anyhow!("failed to create parent dirs: {e}"))?;
            }
        }

        let bytes_written = content.len();
        let result: anyhow::Result<()> = if append {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new()
                .create(true).append(true).open(path).await?;
            file.write_all(content.as_bytes()).await.map_err(Into::into)
        } else {
            tokio::fs::write(path, content).await.map_err(Into::into)
        };

        match result {
            Ok(()) => Ok(serde_json::json!({ "success": true, "path": path, "bytes_written": bytes_written }).to_string()),
            Err(e) => Ok(serde_json::json!({ "error": "write_failed", "message": e.to_string(), "path": path }).to_string()),
        }
    }
}

// ── ListFilesTool ─────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct ListFilesTool;

#[async_trait]
impl Tool for ListFilesTool {
    fn name(&self) -> &str { "list_files" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "list_files".into(),
            description: "List files and directories in a path. Returns names, types, and sizes.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type":        "string",
                        "description": "Directory path to list (defaults to current directory)"
                    },
                    "recursive": {
                        "type":        "boolean",
                        "description": "List recursively (default false)",
                        "default":     false
                    },
                    "max_depth": {
                        "type":        "integer",
                        "description": "Maximum recursion depth when recursive=true (default 3)",
                        "default":     3
                    }
                },
                "required": []
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let path      = args["path"].as_str().unwrap_or(".");
        let recursive = args["recursive"].as_bool().unwrap_or(false);
        let max_depth = args["max_depth"].as_u64().unwrap_or(3) as usize;

        let mut entries = Vec::new();
        collect_entries(path, recursive, 0, max_depth, &mut entries).await;

        Ok(serde_json::json!({
            "path":    path,
            "entries": entries,
            "count":   entries.len(),
        }).to_string())
    }
}

fn collect_entries<'a>(
    path:      &'a str,
    recursive: bool,
    depth:     usize,
    max_depth: usize,
    out:       &'a mut Vec<serde_json::Value>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let mut rd = match tokio::fs::read_dir(path).await {
            Ok(r) => r,
            Err(_) => return,
        };
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name  = entry.file_name().to_string_lossy().into_owned();
            let fpath = entry.path();
            let meta  = tokio::fs::metadata(&fpath).await;
            let (kind, size) = match &meta {
                Ok(m) if m.is_dir()  => ("directory", 0u64),
                Ok(m) if m.is_file() => ("file", m.len()),
                _ => ("unknown", 0),
            };
            let fpath_str = fpath.to_string_lossy().into_owned();
            out.push(serde_json::json!({
                "name": name,
                "path": fpath_str,
                "type": kind,
                "size": size,
            }));
            if recursive && kind == "directory" && depth < max_depth {
                collect_entries(&fpath_str, recursive, depth + 1, max_depth, out).await;
            }
        }
    })
}

// ── DeleteFileTool ────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct DeleteFileTool;

#[async_trait]
impl Tool for DeleteFileTool {
    fn name(&self) -> &str { "delete_file" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "delete_file".into(),
            description: "Delete a file or empty directory.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path":      { "type": "string", "description": "Path to delete" },
                    "recursive": { "type": "boolean", "description": "Remove directory and all contents (default false)", "default": false }
                },
                "required": ["path"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let path      = args["path"].as_str().ok_or_else(|| anyhow::anyhow!("missing: path"))?;
        let recursive = args["recursive"].as_bool().unwrap_or(false);

        let meta = tokio::fs::metadata(path).await;
        let result = match meta {
            Err(e) => Err(e),
            Ok(m) if m.is_dir() && recursive => {
                tokio::fs::remove_dir_all(path).await
            }
            Ok(m) if m.is_dir() => {
                tokio::fs::remove_dir(path).await
            }
            Ok(_) => {
                tokio::fs::remove_file(path).await
            }
        };

        match result {
            Ok(()) => Ok(serde_json::json!({ "success": true, "path": path }).to_string()),
            Err(e) => Ok(serde_json::json!({ "error": "delete_failed", "message": e.to_string(), "path": path }).to_string()),
        }
    }
}

// ── MoveFileTool ──────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct MoveFileTool;

#[async_trait]
impl Tool for MoveFileTool {
    fn name(&self) -> &str { "move_file" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "move_file".into(),
            description: "Move or rename a file or directory.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "source":      { "type": "string", "description": "Source path" },
                    "destination": { "type": "string", "description": "Destination path" }
                },
                "required": ["source", "destination"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let src  = args["source"].as_str().ok_or_else(|| anyhow::anyhow!("missing: source"))?;
        let dest = args["destination"].as_str().ok_or_else(|| anyhow::anyhow!("missing: destination"))?;

        // Create parent dirs of destination if needed
        if let Some(parent) = std::path::Path::new(dest).parent() {
            if !parent.as_os_str().is_empty() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
        }

        match tokio::fs::rename(src, dest).await {
            Ok(()) => Ok(serde_json::json!({ "success": true, "source": src, "destination": dest }).to_string()),
            Err(e) => Ok(serde_json::json!({ "error": "move_failed", "message": e.to_string() }).to_string()),
        }
    }
}

// ── MakeDirTool ───────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct MakeDirTool;

#[async_trait]
impl Tool for MakeDirTool {
    fn name(&self) -> &str { "make_dir" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "make_dir".into(),
            description: "Create a directory (and all parent directories).".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory path to create" }
                },
                "required": ["path"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let path = args["path"].as_str().ok_or_else(|| anyhow::anyhow!("missing: path"))?;

        match tokio::fs::create_dir_all(path).await {
            Ok(()) => Ok(serde_json::json!({ "success": true, "path": path }).to_string()),
            Err(e) => Ok(serde_json::json!({ "error": "mkdir_failed", "message": e.to_string(), "path": path }).to_string()),
        }
    }
}

// ── GlobTool ──────────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str { "glob" }
    fn toolset(&self) -> &str { "core" }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "glob".into(),
            description: "Find files matching a glob pattern. Supports ** for recursive matching. \
                          Examples: '**/*.rs', 'src/**/*.ts', '*.json'.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type":        "string",
                        "description": "Glob pattern to match (e.g. '**/*.rs', 'src/*.ts')"
                    },
                    "base_dir": {
                        "type":        "string",
                        "description": "Base directory to search from (default: current directory)"
                    },
                    "max_results": {
                        "type":        "integer",
                        "description": "Maximum number of results to return (default 100)",
                        "default":     100
                    }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn run(&self, args: Value) -> anyhow::Result<String> {
        let pattern     = args["pattern"].as_str().ok_or_else(|| anyhow::anyhow!("missing: pattern"))?;
        let base_dir    = args["base_dir"].as_str().unwrap_or(".");
        let max_results = args["max_results"].as_u64().unwrap_or(100) as usize;

        // Build the full pattern with base dir
        let full_pattern = if pattern.starts_with('/') || pattern.contains(':') {
            pattern.to_owned()
        } else {
            format!("{}/{}", base_dir.trim_end_matches('/'), pattern)
        };

        // Use tokio::task::spawn_blocking for the glob walk (synchronous)
        let pattern_owned = full_pattern.clone();
        let results = tokio::task::spawn_blocking(move || -> Vec<String> {
            match glob::glob(&pattern_owned) {
                Err(_) => vec![],
                Ok(paths) => {
                    paths
                        .filter_map(|p| p.ok())
                        .take(max_results)
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect()
                }
            }
        }).await.unwrap_or_default();

        Ok(serde_json::json!({
            "pattern": pattern,
            "base_dir": base_dir,
            "matches":  results,
            "count":    results.len(),
        }).to_string())
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("helios_file_{name}_{}", std::process::id()))
    }

    #[tokio::test]
    async fn read_write_roundtrip() {
        let path = tmp("rw");
        WriteFileTool.run(serde_json::json!({"path": path.to_str().unwrap(), "content": "hello\nworld"})).await.unwrap();
        let r: serde_json::Value = serde_json::from_str(
            &ReadFileTool.run(serde_json::json!({"path": path.to_str().unwrap()})).await.unwrap()
        ).unwrap();
        assert_eq!(r["total_lines"], 2);
        tokio::fs::remove_file(&path).await.ok();
    }

    #[tokio::test]
    async fn list_files_returns_entries() {
        let dir = tmp("list_dir");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("a.txt"), "a").await.unwrap();
        tokio::fs::write(dir.join("b.txt"), "b").await.unwrap();
        let r: serde_json::Value = serde_json::from_str(
            &ListFilesTool.run(serde_json::json!({"path": dir.to_str().unwrap()})).await.unwrap()
        ).unwrap();
        assert!(r["count"].as_u64().unwrap() >= 2);
        tokio::fs::remove_dir_all(&dir).await.ok();
    }

    #[tokio::test]
    async fn delete_file_works() {
        let path = tmp("del");
        tokio::fs::write(&path, "x").await.unwrap();
        let r: serde_json::Value = serde_json::from_str(
            &DeleteFileTool.run(serde_json::json!({"path": path.to_str().unwrap()})).await.unwrap()
        ).unwrap();
        assert_eq!(r["success"], true);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn move_file_works() {
        let src  = tmp("mv_src");
        let dest = tmp("mv_dst");
        tokio::fs::write(&src, "data").await.unwrap();
        let r: serde_json::Value = serde_json::from_str(
            &MoveFileTool.run(serde_json::json!({"source": src.to_str().unwrap(), "destination": dest.to_str().unwrap()})).await.unwrap()
        ).unwrap();
        assert_eq!(r["success"], true);
        assert!(!src.exists());
        assert!(dest.exists());
        tokio::fs::remove_file(&dest).await.ok();
    }

    #[tokio::test]
    async fn make_dir_creates_nested() {
        let dir = tmp("mkdir_a").join("b").join("c");
        let r: serde_json::Value = serde_json::from_str(
            &MakeDirTool.run(serde_json::json!({"path": dir.to_str().unwrap()})).await.unwrap()
        ).unwrap();
        assert_eq!(r["success"], true);
        assert!(dir.exists());
        tokio::fs::remove_dir_all(tmp("mkdir_a")).await.ok();
    }
}
