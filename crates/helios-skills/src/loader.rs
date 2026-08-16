//! Skill loader — scans directories, filters, and builds the system prompt block.

use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

use helios_config::helios_home;
use crate::skill::Skill;

// ── SkillLoader ────────────────────────────────────────────────────────────

pub struct SkillLoader {
    /// Ordered list of directories to scan (priority: first wins on name collision).
    scan_dirs: Vec<PathBuf>,
}

impl SkillLoader {
    /// Construct with default scan directories.
    /// `extra_dir`: optional extra path from `config.skills_dir`.
    pub fn new(extra_dir: Option<&str>) -> Self {
        let mut dirs = Vec::new();

        // 1. $HELIOS_HOME/skills/  — user-owned (highest priority)
        dirs.push(helios_home().join("skills"));

        // 2. Extra configured directory
        if let Some(d) = extra_dir {
            if !d.is_empty() {
                dirs.push(PathBuf::from(d));
            }
        }

        Self { scan_dirs: dirs }
    }

    /// Load all active skills from all scan directories.
    /// Deduplicates by skill name — first directory wins.
    pub async fn load_active(&self) -> Vec<Skill> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut skills = Vec::new();

        for dir in &self.scan_dirs {
            if !dir.exists() { continue; }
            for skill in scan_dir(dir).await {
                if seen.contains(&skill.meta.name) { continue; }
                if !skill.config_satisfied() {
                    debug!("skill '{}' skipped — missing required env vars", skill.meta.name);
                    continue;
                }
                seen.insert(skill.meta.name.clone());
                skills.push(skill);
            }
        }

        info!("loaded {} active skills", skills.len());
        skills
    }

    /// Build the compact skills listing for the system prompt.
    /// This is always included — it tells the model what skills exist.
    pub async fn system_prompt_block(&self) -> String {
        let skills = self.load_active().await;
        if skills.is_empty() { return String::new(); }

        let mut block = String::from("\n## Available Skills\n");
        block.push_str("Use the `skill_write` tool to create or improve skills after tasks.\n\n");
        for s in &skills {
            block.push_str(&s.prompt_line());
            block.push('\n');
        }
        block
    }

    /// Get the full content of a skill by name (for on-demand injection).
    pub async fn get_skill(&self, name: &str) -> Option<Skill> {
        self.load_active().await
            .into_iter()
            .find(|s| s.meta.name == name)
    }
}

// ── Directory scanner ──────────────────────────────────────────────────────

async fn scan_dir(dir: &Path) -> Vec<Skill> {
    let mut skills = Vec::new();

    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return skills;
    };

    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();

        // Skip .archive directory
        if path.is_dir() {
            if path.file_name().map_or(false, |n| n == ".archive") { continue; }
            // Recurse one level into subdirectories (skill categories)
            let sub = scan_dir(&path);
            skills.extend(Box::pin(sub).await);
            continue;
        }

        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "md" { continue; }

        match tokio::fs::read_to_string(&path).await {
            Ok(content) => {
                match Skill::parse(&content, path.clone()) {
                    Ok(skill) => skills.push(skill),
                    Err(e) => warn!("skill parse error {:?}: {e}", path),
                }
            }
            Err(e) => warn!("cannot read skill {:?}: {e}", path),
        }
    }

    skills
}
