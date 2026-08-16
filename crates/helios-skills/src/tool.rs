//! `skill_write` tool — lets the agent create or update SKILL.md files.
//!
//! This is what closes the self-improvement loop: after completing a task
//! the agent can call this tool to persist what it learned as a skill.

use async_trait::async_trait;
use serde_json::Value;
use tracing::info;

use helios_config::helios_home;

// We implement the Tool trait from helios-core, but helios-skills must not
// depend on helios-core to keep the dependency graph clean.
// Instead we expose a plain async function; helios-cli wraps it as a Tool.

/// Write (create or overwrite) a skill file at `$HELIOS_HOME/skills/<name>.md`.
///
/// Called by the agent via the `skill_write` tool.
pub struct SkillWriteTool;

impl SkillWriteTool {
    /// The JSON schema for this tool (returned to the agent in the tools array).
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
                            "description": "Full markdown body: steps, tips, examples"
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

    /// Execute the skill write — returns a JSON result string.
    pub async fn run(args: &Value) -> anyhow::Result<String> {
        let name = args["name"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: name"))?;
        let description = args["description"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: description"))?;
        let body = args["body"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: body"))?;
        let version = args["version"].as_u64().unwrap_or(1);
        let tags: Vec<String> = args["tags"].as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();

        let tags_toml = if tags.is_empty() {
            String::from("[]")
        } else {
            format!("[{}]", tags.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", "))
        };

        let content = format!(
            "---\nname: {name}\ndescription: {description}\nversion: {version}\ntags: {tags_toml}\n---\n\n{body}\n"
        );

        let skills_dir = helios_home().join("skills");
        tokio::fs::create_dir_all(&skills_dir).await?;

        let filename = format!("{}.md", name.replace(' ', "-").to_lowercase());
        let path = skills_dir.join(&filename);
        tokio::fs::write(&path, &content).await?;

        info!("skill written: {:?}", path);

        Ok(serde_json::json!({
            "success": true,
            "path": path.to_string_lossy(),
            "name": name,
            "version": version,
        }).to_string())
    }
}
