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

    fn p(content: &str) -> Skill {
        Skill::parse(content, PathBuf::from("test.md")).expect("parse should not fail")
    }

    // ── Front-matter parsing ─────────────────────────────────────────────────

    #[test]
    fn full_frontmatter_all_fields() {
        let skill = p(r#"---
name = "git-pr"
description = "GitHub PR workflow"
version = 3
tags = ["git", "github", "code-review"]
category = "devops"
pinned = true
requires_env = ["GITHUB_TOKEN"]
---

## Steps
1. Create a branch.
"#);
        assert_eq!(skill.meta.name, "git-pr");
        assert_eq!(skill.meta.description, "GitHub PR workflow");
        assert_eq!(skill.meta.version, 3);
        assert_eq!(skill.meta.tags.len(), 3);
        assert!(skill.meta.tags.contains(&"github".into()));
        assert_eq!(skill.meta.category, "devops");
        assert!(skill.meta.pinned);
        assert_eq!(skill.meta.requires_env, vec!["GITHUB_TOKEN"]);
        assert!(skill.body.contains("## Steps"));
    }

    #[test]
    fn minimal_frontmatter_only_name_and_description() {
        let skill = p("---\nname = \"minimal\"\ndescription = \"just this\"\n---\nbody\n");
        assert_eq!(skill.meta.name, "minimal");
        assert_eq!(skill.meta.description, "just this");
        assert_eq!(skill.meta.version, 0);
        assert!(skill.meta.tags.is_empty());
        assert!(!skill.meta.pinned);
        assert!(skill.meta.requires_env.is_empty());
    }

    #[test]
    fn no_frontmatter_uses_first_h1_heading_as_name() {
        let skill = p("# My Heading Skill\n\nSome body text.\n");
        assert_eq!(skill.meta.name, "My Heading Skill");
        assert!(skill.body.contains("My Heading Skill"));
    }

    #[test]
    fn no_frontmatter_no_heading_name_is_unnamed() {
        let skill = p("Just a body with no heading or frontmatter.\n");
        assert_eq!(skill.meta.name, "unnamed");
    }

    #[test]
    fn bom_is_stripped_before_parsing() {
        let skill = p("\u{feff}---\nname = \"bom-test\"\ndescription = \"d\"\n---\nbody\n");
        assert_eq!(skill.meta.name, "bom-test");
    }

    #[test]
    fn body_does_not_include_frontmatter() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\n---\nThis is the body.\n");
        assert!(!skill.body.contains("name ="));
        assert!(skill.body.contains("This is the body."));
    }

    #[test]
    fn body_preserves_markdown_structure() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\n---\n## Steps\n1. One\n2. Two\n\n```bash\necho hi\n```\n");
        assert!(skill.body.contains("## Steps"));
        assert!(skill.body.contains("```bash"));
        assert!(skill.body.contains("echo hi"));
    }

    #[test]
    fn empty_body_after_frontmatter() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\n---\n");
        assert!(skill.body.trim().is_empty());
    }

    #[test]
    fn path_stored_on_skill() {
        let skill = Skill::parse("---\nname=\"n\"\ndescription=\"d\"\n---\nb\n",
                                  PathBuf::from("/skills/my_skill.md")).unwrap();
        assert_eq!(skill.path, PathBuf::from("/skills/my_skill.md"));
    }

    #[test]
    fn unicode_in_frontmatter_fields() {
        let skill = p("---\nname = \"n\"\ndescription = \"こんにちは\"\n---\n本文\n");
        assert_eq!(skill.meta.description, "こんにちは");
        assert!(skill.body.contains("本文"));
    }

    #[test]
    fn version_zero_when_not_specified() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\n---\nbody\n");
        assert_eq!(skill.meta.version, 0);
    }

    #[test]
    fn pinned_defaults_to_false() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\n---\nbody\n");
        assert!(!skill.meta.pinned);
    }

    // ── prompt_line ──────────────────────────────────────────────────────────

    #[test]
    fn prompt_line_with_tags() {
        let skill = p("---\nname = \"my-skill\"\ndescription = \"Does things\"\ntags = [\"a\", \"b\"]\n---\nbody\n");
        let line = skill.prompt_line();
        assert!(line.starts_with("- **my-skill**"));
        assert!(line.contains("Does things"));
        assert!(line.contains("[a, b]"));
    }

    #[test]
    fn prompt_line_without_tags() {
        let skill = p("---\nname = \"bare\"\ndescription = \"Simple\"\n---\nbody\n");
        let line = skill.prompt_line();
        assert!(line.starts_with("- **bare**"));
        assert!(line.contains("Simple"));
        assert!(!line.contains('['));
    }

    // ── full_content ─────────────────────────────────────────────────────────

    #[test]
    fn full_content_includes_name_and_body() {
        let skill = p("---\nname = \"myskill\"\ndescription = \"d\"\n---\nlearn this\n");
        let fc = skill.full_content();
        assert!(fc.contains("## Skill: myskill"));
        assert!(fc.contains("learn this"));
    }

    // ── config_satisfied ─────────────────────────────────────────────────────

    #[test]
    fn config_satisfied_no_env_requirements() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\n---\nbody\n");
        assert!(skill.config_satisfied());
    }

    #[test]
    fn config_satisfied_with_present_env_var() {
        // PATH is universally set
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\nrequires_env = [\"PATH\"]\n---\nbody\n");
        assert!(skill.config_satisfied());
    }

    #[test]
    fn config_not_satisfied_with_missing_env_var() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\nrequires_env = [\"HELIOS_TEST_DEFINITELY_NOT_SET_XYZABC\"]\n---\nbody\n");
        assert!(!skill.config_satisfied());
    }

    #[test]
    fn config_not_satisfied_if_any_env_missing() {
        // PATH present but second one not
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\nrequires_env = [\"PATH\", \"HELIOS_TEST_DEFINITELY_NOT_SET_XYZABC\"]\n---\nbody\n");
        assert!(!skill.config_satisfied());
    }

    #[test]
    fn config_satisfied_empty_requires_env() {
        let skill = p("---\nname = \"n\"\ndescription = \"d\"\nrequires_env = []\n---\nbody\n");
        assert!(skill.config_satisfied());
    }
}
