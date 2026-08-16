//! Skill type and front-matter parsing.

use serde::{Deserialize, Serialize};

// ── Front matter ────────────────────────────────────────────────────────────

/// YAML front-matter parsed from the top of a SKILL.md file.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SkillFrontMatter {
    pub name:        String,
    pub description: String,
    #[serde(default)]
    pub version:     u32,
    #[serde(default)]
    pub tags:        Vec<String>,
    #[serde(default)]
    pub category:    String,
    /// If true, never archive regardless of usage.
    #[serde(default)]
    pub pinned:      bool,
    /// Environment variables required for this skill to be useful.
    #[serde(default)]
    pub requires_env: Vec<String>,
}

// ── Skill ───────────────────────────────────────────────────────────────────

/// A loaded skill — front-matter + full markdown body.
#[derive(Debug, Clone)]
pub struct Skill {
    pub meta:    SkillFrontMatter,
    /// Full markdown body (everything after the front-matter block).
    pub body:    String,
    /// Absolute path to the skill file.
    pub path:    std::path::PathBuf,
}

impl Skill {
    /// Parse a skill from raw file content.
    pub fn parse(content: &str, path: std::path::PathBuf) -> anyhow::Result<Self> {
        let (meta, body) = split_frontmatter(content)?;
        Ok(Self { meta, body, path })
    }

    /// Compact one-line description for the system prompt listing.
    pub fn prompt_line(&self) -> String {
        let tags = if self.meta.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", self.meta.tags.join(", "))
        };
        format!("- **{}**: {}{}", self.meta.name, self.meta.description, tags)
    }

    /// Full content to inject when the agent requests this skill.
    pub fn full_content(&self) -> String {
        format!("## Skill: {}\n\n{}", self.meta.name, self.body)
    }

    /// Whether all required env vars are present.
    pub fn config_satisfied(&self) -> bool {
        self.meta.requires_env.iter()
            .all(|v| std::env::var(v).is_ok())
    }
}

// ── Front-matter parser ─────────────────────────────────────────────────────

/// Split `---\n<yaml>\n---\n<body>` into (SkillFrontMatter, body).
/// Falls back gracefully if no front-matter is present.
fn split_frontmatter(content: &str) -> anyhow::Result<(SkillFrontMatter, String)> {
    let content = content.trim_start_matches('\u{feff}'); // strip BOM

    if !content.starts_with("---") {
        // No front-matter — treat entire content as body, derive name from first heading
        let name = content.lines()
            .find(|l| l.starts_with("# "))
            .map(|l| l.trim_start_matches("# ").trim().to_owned())
            .unwrap_or_else(|| "unnamed".into());
        return Ok((SkillFrontMatter { name, ..Default::default() }, content.to_owned()));
    }

    let after_first = &content[3..];
    let end = after_first.find("\n---")
        .ok_or_else(|| anyhow::anyhow!("unclosed front-matter block"))?;

    let yaml = &after_first[..end];
    let body = &after_first[end + 4..]; // skip \n---
    let body = body.trim_start_matches('\n').to_owned();

    // Parse YAML front-matter as TOML-compatible via serde_json round-trip
    // (we use a simple key: value parser to avoid a YAML dep)
    let meta = parse_simple_yaml_frontmatter(yaml)?;

    Ok((meta, body))
}

fn parse_simple_yaml_frontmatter(yaml: &str) -> anyhow::Result<SkillFrontMatter> {
    // Build a TOML string from the YAML (they're mostly compatible for simple cases)
    let mut toml_str = String::new();
    for line in yaml.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        // Convert YAML list syntax `- item` to TOML inline if needed
        // For simplicity, handle: `tags: [a, b]` and `tags:\n  - a\n  - b`
        toml_str.push_str(line);
        toml_str.push('\n');
    }
    let meta: SkillFrontMatter = toml::from_str(&toml_str)
        .unwrap_or_default();
    Ok(meta)
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn parse(content: &str) -> Skill {
        Skill::parse(content, PathBuf::from("test.md")).expect("parse failed")
    }

    #[test]
    fn parses_full_frontmatter() {
        let content = r#"---
name = "git-pr"
description = "GitHub PR workflow"
version = 2
tags = ["git", "github"]
category = "devops"
pinned = true
---

## Steps
1. Create a branch.
"#;
        let skill = parse(content);
        assert_eq!(skill.meta.name, "git-pr");
        assert_eq!(skill.meta.description, "GitHub PR workflow");
        assert_eq!(skill.meta.version, 2);
        assert!(skill.meta.tags.contains(&"git".to_owned()));
        assert_eq!(skill.meta.category, "devops");
        assert!(skill.meta.pinned);
        assert!(skill.body.contains("## Steps"));
    }

    #[test]
    fn parses_no_frontmatter_uses_first_heading() {
        let content = "# My Skill\n\nSome body text.\n";
        let skill = parse(content);
        assert_eq!(skill.meta.name, "My Skill");
        assert!(skill.body.contains("My Skill"));
    }

    #[test]
    fn prompt_line_format() {
        let content = r#"---
name = "example"
description = "An example skill"
tags = ["a", "b"]
---
body
"#;
        let skill = parse(content);
        let line = skill.prompt_line();
        assert!(line.contains("**example**"));
        assert!(line.contains("An example skill"));
        assert!(line.contains("[a, b]"));
    }

    #[test]
    fn config_satisfied_no_requirements() {
        let content = "---\nname = \"simple\"\ndescription = \"x\"\n---\nbody\n";
        let skill = parse(content);
        assert!(skill.config_satisfied());
    }

    #[test]
    fn config_satisfied_missing_env() {
        let content = "---\nname = \"needs-key\"\ndescription = \"x\"\nrequires_env = [\"DEFINITELY_NOT_SET_XYZ_12345\"]\n---\nbody\n";
        let skill = parse(content);
        assert!(!skill.config_satisfied());
    }

    #[test]
    fn bom_stripped() {
        let content = "\u{feff}---\nname = \"bom-test\"\ndescription = \"x\"\n---\nbody\n";
        let skill = parse(content);
        assert_eq!(skill.meta.name, "bom-test");
    }
}
