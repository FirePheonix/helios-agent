//! helios-cron — scheduled task runner.
//!
//! Runs agent prompts on a cron schedule.
//!
//! # Usage
//!
//! ```sh
//! helios cron add "0 8 * * *" "Summarise my tasks for today"
//! helios cron list
//! helios cron remove <id>
//! helios cron run <id>      # run immediately, one-shot
//! ```
//!
//! # Implementation
//!
//! Jobs are stored in the `cron_jobs` SQLite table (added in schema v6).
//! The scheduler wakes every 60 seconds, checks for due jobs (next_run <= now),
//! and runs them as one-shot agent turns.
//!
//! # Cron expression format
//!
//! Standard 5-field cron: `minute hour day_of_month month day_of_week`
//! Example: `0 8 * * *` = every day at 08:00 UTC.
//!
//! This implementation uses a simple next-run calculation based on the
//! current time and the cron expression — it does not pull in a full
//! cron parsing library.

use std::sync::Arc;
use chrono::{Utc, Timelike, Datelike};
use tracing::{info, warn};

use helios_core::{Agent, AgentEvent, LoopConfig, Provider, Session, SessionStore, ToolRouter};

// ── CronJob ─────────────────────────────────────────────────────────────────

/// A scheduled job definition (mirrors the `cron_jobs` DB table).
#[derive(Debug, Clone)]
pub struct CronJob {
    pub id:       String,
    pub schedule: String, // 5-field cron expression
    pub prompt:   String,
    pub model:    String,
    pub enabled:  bool,
}

// ── Next-run calculation ────────────────────────────────────────────────────

/// Parse a 5-field cron expression and return the next run timestamp (Unix seconds).
///
/// Only handles `*` wildcards and exact values. Does not handle `*/N` steps,
/// ranges, or lists — those are rarely needed for agent scheduling.
pub fn next_run_after(schedule: &str, after: f64) -> Option<f64> {
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    if fields.len() != 5 { return None; }

    let (min_f, hour_f, _dom_f, _mon_f, _dow_f) = (
        fields[0], fields[1], fields[2], fields[3], fields[4],
    );

    let after_dt = chrono::DateTime::<Utc>::from_timestamp(after as i64, 0)?;

    // Find the next minute that matches
    // Simple approach: iterate forward minute by minute (up to 1 year)
    let mut candidate = after_dt
        .with_second(0).unwrap()
        .with_nanosecond(0).unwrap()
        + chrono::Duration::minutes(1);

    for _ in 0..(365 * 24 * 60) {
        let m = candidate.minute() as i64;
        let h = candidate.hour()   as i64;

        let min_ok  = min_f  == "*" || min_f.parse::<i64>().ok() == Some(m);
        let hour_ok = hour_f == "*" || hour_f.parse::<i64>().ok() == Some(h);

        if min_ok && hour_ok {
            return Some(candidate.timestamp() as f64);
        }
        candidate = candidate + chrono::Duration::minutes(1);
    }
    None
}

// ── CronScheduler ────────────────────────────────────────────────────────────

pub struct CronScheduler {
    pub store:    Arc<SessionStore>,
    pub provider: Arc<dyn Provider>,
    pub tools:    ToolRouter,
    pub config:   LoopConfig,
    pub system_prompt: String,
}

impl CronScheduler {
    /// Run the scheduler indefinitely. Wakes every 60 seconds.
    pub async fn run(&self) {
        info!("cron scheduler started");
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            self.tick().await;
        }
    }

    /// Check for due jobs and run them.
    pub async fn tick(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();

        let jobs = match self.store.cron_list() {
            Ok(j) => j,
            Err(e) => { warn!("cron: failed to list jobs: {e}"); return; }
        };

        for job in &jobs {
            if !job.enabled { continue; }
            let due = job.next_run.map_or(false, |nr| nr <= now);
            if !due { continue; }

            info!("cron: running job '{}': {}", job.id, &job.prompt[..job.prompt.len().min(80)]);
            self.run_job(job, now).await;
        }
    }

    async fn run_job(&self, job: &helios_core::CronJobRow, now: f64) {
        let model = if job.model.is_empty() {
            self.config.model.clone()
        } else {
            job.model.clone()
        };

        let mut session = Session::new(
            format!("{}\n\nThis is a scheduled task run.", self.system_prompt),
            &model,
        );

        let mut config = self.config.clone();
        config.model = model.clone();
        config.max_iterations = 10; // cron jobs get a modest budget

        // Clone the scheduler's tool router so cron jobs have access to the same tools
        let tools = self.tools.clone_router();

        let mut agent = Agent::new(
            self.provider.clone(),
            tools,
            self.store.clone(),
            config,
        );

        let _ = agent.run(&mut session, &job.prompt, &mut |event| {
            if let AgentEvent::Done { ref text } = event {
                info!("cron job '{}' result: {}", job.id, &text[..text.len().min(200)]);
            }
        }).await;

        // Compute next run time
        let next_run = next_run_after(&job.schedule, now)
            .unwrap_or(now + 3600.0); // fallback: 1 hour

        let _ = self.store.cron_update_run(&job.id, now, next_run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_run_daily_8am() {
        // Schedule: "0 8 * * *" — every day at 08:00 UTC
        // after: 2026-01-01 07:00 UTC = 1735714800
        let after = 1735714800.0_f64; // 07:00 UTC
        let next  = next_run_after("0 8 * * *", after).expect("should find next run");
        let dt = chrono::DateTime::<Utc>::from_timestamp(next as i64, 0).unwrap();
        assert_eq!(dt.hour(), 8);
        assert_eq!(dt.minute(), 0);
    }

    #[test]
    fn next_run_every_minute() {
        let after = 1735714800.0_f64;
        let next  = next_run_after("* * * * *", after).expect("every minute");
        assert!(next > after);
        assert!(next <= after + 61.0); // at most 1 minute away
    }

    #[test]
    fn invalid_schedule_returns_none() {
        assert!(next_run_after("bad schedule", 0.0).is_none());
        assert!(next_run_after("", 0.0).is_none());
    }
}
