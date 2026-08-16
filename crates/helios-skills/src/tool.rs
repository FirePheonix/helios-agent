//! `skill_write` tool -- lets the agent create or update SKILL.md files.
use serde_json::Value;
use tracing::info;

use helios_config::helios_home;

pub struct SkillWriteTool;

impl SkillWriteTool {
    pub fn schema_json() -> Value {
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "skill_write",
                "description": "Create or update a SKILL.md file to record a procedure, \
                                pattern, or lesson learned. Call this after completing a \
                                non-trivial task to build persistent procedural memory.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Unique kebab-case skill name (e.g. 'git-pr-workflow')"
                        },
                        "description": {
                            "type": "string",
                            "description": "One-line description of what this skill covers"
                        },
                        "tags": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Category tags (e.g. ['git', 'github'])"
                        },
                        "body": {
                            "type": "string",
                            "description": "Full markdown body: steps, tips, examples. Do NOT include front-matter here."
                        },
                        "version": {
                            "type": "integer",
                            "description": "Version number — increment when patching an existing skill",
                            "default": 1
                        }
                    },
                    "required": ["name", "description", "body"]
                }
            }
        })
    }

    pub async fn run(args: &Value) -> anyhow::Result<String> {
        let name        = args["name"].as_str().ok_or_else(|| anyhow::anyhow!("missing: name"))?;
        let description = args["description"].as_str().ok_or_else(|| anyhow::anyhow!("missing: description"))?;
        let body        = args["body"].as_str().ok_or_else(|| anyhow::anyhow!("missing: body"))?;
        let version     = args["version"].as_u64().unwrap_or(1);
        let tags: Vec<String> = args["tags"].as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();

        let path = write_skill_file(name, description, &tags, body, version).await?;

        info!("skill written: {:?}", path);
        Ok(serde_json::json!({
            "success": true,
            "path":    path.to_string_lossy(),
            "name":    name,
            "version": version,
        }).to_string())
    }
}

/// Write a skill file with clean TOML front-matter.
/// Exported so `BackgroundReviewer` can call it directly.
pub async fn write_skill_file(
    name:        &str,
    description: &str,
    tags:        &[String],
    body:        &str,
    version:     u64,
) -> anyhow::Result<std::path::PathBuf> {
    // Sanitise: strip any front-matter the model may have accidentally included in body
    let clean_body = strip_frontmatter_if_present(body);

    // Build TOML front-matter with properly quoted strings
    let tags_toml = if tags.is_empty() {
        "[]".to_owned()
    } else {
        format!("[{}]", tags.iter().map(|t| format!("\"{}\"", t.replace('"', "\\\""))).collect::<Vec<_>>().join(", "))
    };

    let content = format!(
        "---\nname = \"{}\"\ndescription = \"{}\"\nversion = {}\ntags = {}\n---\n\n{}\n",
        name.replace('"', "\\\""),
        description.replace('"', "\\\""),
        version,
        tags_toml,
        clean_body.trim(),
    );

    let skills_dir = helios_home().join("skills");
    tokio::fs::create_dir_all(&skills_dir).await?;

    let filename = format!("{}.md", name.replace(' ', "-").to_lowercase());
    let path = skills_dir.join(&filename);
    tokio::fs::write(&path, &content).await?;
    Ok(path)
}

/// Strip `---\n...\n---\n` front-matter from a string if present.
/// Prevents double-wrapping when the model writes front-matter into the body.
fn strip_frontmatter_if_present(s: &str) -> String {
    let s = s.trim_start_matches('\u{feff}');
    if !s.starts_with("---") { return s.to_owned(); }
    let after = &s[3..];
    if let Some(end) = after.find("\n---") {
        after[end + 4..].trim_start_matches('\n').to_owned()
    } else {
        s.to_owned()
    }
}

