//! Skill curator — lifecycle management for agent-created skills.
//!
//! State machine:
//! ```text
//! active → stale (unused > 30 days) → archived (unused > 90 days)
//! ```
//! Archived skills are moved to `$HELIOS_HOME/skills/.archive/`.
//! Pinned skills are never archived.
//! Usage is tracked in `$HELIOS_HOME/skills/.usage.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use helios_config::helios_home;

// ── Usage tracking ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageRecord {
    pub last_used: Option<String>,  // ISO-8601
    pub use_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageMap(pub HashMap<String, UsageRecord>);

impl UsageMap {
    pub fn path() -> PathBuf {
        helios_home().join("skills").join(".usage.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&self.0)?;
        std::fs::write(&path, json)?;
        Ok(())
    }

    pub fn record_use(&mut self, skill_name: &str) {
        let rec = self.0.entry(skill_name.to_owned()).or_default();
        rec.use_count += 1;
        rec.last_used = Some(Utc::now().to_rfc3339());
    }

    pub fn days_since_use(&self, skill_name: &str) -> Option<i64> {
        let rec = self.0.get(skill_name)?;
        let last = rec.last_used.as_deref()?;
        let ts: DateTime<Utc> = last.parse().ok()?;
        Some((Utc::now() - ts).num_days())
    }
}

// ── Curator ────────────────────────────────────────────────────────────────

pub struct Curator {
    skills_dir: PathBuf,
    archive_dir: PathBuf,
    stale_days:   i64,
    archive_days: i64,
}

impl Default for Curator {
    fn default() -> Self {
        let skills_dir = helios_home().join("skills");
        Self {
            archive_dir:  skills_dir.join(".archive"),
            skills_dir,
            stale_days:   30,
            archive_days: 90,
        }
    }
}

impl Curator {
    /// Run the curator pass — archive unused skills.
    /// Should be called at the end of each session (async, non-blocking).
    pub async fn run(&self) {
        let usage = UsageMap::load();

        let Ok(mut entries) = tokio::fs::read_dir(&self.skills_dir).await else {
            return;
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.is_dir() { continue; }
            if path.extension().and_then(|e| e.to_str()) != Some("md") { continue; }

            let Ok(content) = tokio::fs::read_to_string(&path).await else { continue };
            let Ok(skill) = crate::skill::Skill::parse(&content, path.clone()) else { continue };

            if skill.meta.pinned { continue; }

            let days = usage.days_since_use(&skill.meta.name)
                .unwrap_or(i64::MAX);

            if days >= self.archive_days {
                self.archive_skill(&path, &skill.meta.name).await;
            } else if days >= self.stale_days {
                info!("skill '{}' is stale ({} days unused)", skill.meta.name, days);
            }
        }
    }

    async fn archive_skill(&self, path: &Path, name: &str) {
        if let Err(e) = tokio::fs::create_dir_all(&self.archive_dir).await {
            warn!("cannot create archive dir: {e}");
            return;
        }
        let dest = self.archive_dir.join(path.file_name().unwrap_or_default());
        match tokio::fs::rename(path, &dest).await {
            Ok(()) => info!("archived skill '{}' -> {:?}", name, dest),
            Err(e) => warn!("failed to archive skill '{}': {e}", name),
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── UsageMap ────────────────────────────────────────────────────────────

    #[test]
    fn record_use_increments_count() {
        let mut u = UsageMap::default();
        u.record_use("skill-a");
        u.record_use("skill-a");
        u.record_use("skill-a");
        assert_eq!(u.0["skill-a"].use_count, 3);
    }

    #[test]
    fn record_use_sets_last_used_timestamp() {
        let mut u = UsageMap::default();
        u.record_use("skill-b");
        let ts = u.0["skill-b"].last_used.as_deref().expect("should have timestamp");
        // timestamp should be parseable as RFC3339
        let parsed = ts.parse::<DateTime<Utc>>();
        assert!(parsed.is_ok(), "last_used should be valid RFC3339: {ts}");
    }

    #[test]
    fn record_use_new_entry_starts_at_one() {
        let mut u = UsageMap::default();
        u.record_use("new-skill");
        assert_eq!(u.0["new-skill"].use_count, 1);
    }

    #[test]
    fn days_since_use_returns_none_for_unknown_skill() {
        let u = UsageMap::default();
        assert!(u.days_since_use("ghost").is_none());
    }

    #[test]
    fn days_since_use_never_used_returns_none() {
        let mut u = UsageMap::default();
        u.0.insert("no-use".into(), UsageRecord { last_used: None, use_count: 0 });
        assert!(u.days_since_use("no-use").is_none());
    }

    #[test]
    fn days_since_use_just_used_returns_zero() {
        let mut u = UsageMap::default();
        u.record_use("fresh");
        let days = u.days_since_use("fresh").expect("should have value");
        assert_eq!(days, 0, "just used should be 0 days ago");
    }

    #[test]
    fn days_since_use_old_timestamp() {
        let mut u = UsageMap::default();
        // Set a timestamp 100 days ago
        let old = Utc::now() - chrono::Duration::days(100);
        u.0.insert("old".into(), UsageRecord {
            last_used: Some(old.to_rfc3339()),
            use_count: 1,
        });
        let days = u.days_since_use("old").expect("should have value");
        assert!(days >= 99 && days <= 101, "expected ~100 days, got {days}");
    }

    #[test]
    fn days_since_use_invalid_timestamp_returns_none() {
        let mut u = UsageMap::default();
        u.0.insert("bad-ts".into(), UsageRecord {
            last_used: Some("not-a-timestamp".into()),
            use_count: 1,
        });
        assert!(u.days_since_use("bad-ts").is_none());
    }

    #[test]
    fn multiple_skills_tracked_independently() {
        let mut u = UsageMap::default();
        u.record_use("a");
        u.record_use("a");
        u.record_use("b");
        assert_eq!(u.0["a"].use_count, 2);
        assert_eq!(u.0["b"].use_count, 1);
        assert!(u.0.get("c").is_none());
    }

    #[test]
    fn usage_record_default() {
        let r = UsageRecord::default();
        assert_eq!(r.use_count, 0);
        assert!(r.last_used.is_none());
    }

    // ── Curator thresholds ──────────────────────────────────────────────────

    #[test]
    fn curator_default_thresholds() {
        let c = Curator::default();
        assert_eq!(c.stale_days, 30);
        assert_eq!(c.archive_days, 90);
    }
}
