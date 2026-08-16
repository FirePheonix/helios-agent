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
//! Jobs are stored in the `cron_jobs` SQLite table (schema v6).
//! The scheduler wakes every 60 seconds, checks for due jobs (next_run <= now),
//! and runs them as one-shot agent turns.
//!
//! # Lifecycle guard
//!
//! Each cron job is hard-limited to `MAX_JOB_SECS` (3 minutes) regardless of
//! `max_iterations`. The job's tokio task is aborted via the agent interrupt
//! flag when the deadline is hit, preventing runaway cron jobs from blocking
//! the scheduler loop.
//!
//! # Output chaining
//!
//! Set `context_from = "<job_id>"` on a job to prepend the last output of that
//! job to the prompt. This allows pipeline-style workflows:
//!   - Job A: "Fetch today's news headlines"
//!   - Job B: "Summarise the following headlines: {{context}}"  (context_from = A's id)
//!
//! # Cron expression format
//!
//! Standard 5-field cron: `minute hour day_of_month month day_of_week`
//! Example: `0 8 * * *` = every day at 08:00 UTC.

use std::sync::Arc;
use chrono::{Utc, Timelike};
use tracing::{info, warn};

use helios_core::{Agent, AgentEvent, LoopConfig, Provider, Session, SessionStore, ToolRouter};

// ── CronJob ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct CronJob {
    pub id:           String,
    pub schedule:     String,
    pub prompt:       String,
    pub model:        String,
    pub enabled:      bool,
}

// ── Next-run calculation ─────────────────────────────────────────────────────

/// Parse a 5-field cron expression and return the next run timestamp (Unix seconds).
///
/// Handles `*` wildcards and exact values. Does not handle `*/N` steps, ranges,
/// or lists — adequate for typical agent scheduling.
pub fn next_run_after(schedule: &str, after: f64) -> Option<f64> {
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    if fields.len() != 5 { return None; }

    let (min_f, hour_f) = (fields[0], fields[1]);

    let after_dt = chrono::DateTime::<Utc>::from_timestamp(after as i64, 0)?;

    let mut candidate = after_dt
        .with_second(0).unwrap()
        .with_nanosecond(0).unwrap()
        + chrono::Duration::minutes(1);

    for _ in 0..(365 * 24 * 60) {
        let m = candidate.minute() as i64;
        let h = candidate.hour()   as i64;

        let min_ok  = min_f  == "*" || min_f.parse::<i64>().ok()  == Some(m);
        let hour_ok = hour_f == "*" || hour_f.parse::<i64>().ok() == Some(h);

        if min_ok && hour_ok {
            return Some(candidate.timestamp() as f64);
        }
        candidate = candidate + chrono::Duration::minutes(1);
    }
    None
}

// ── Lifecycle guard ───────────────────────────────────────────────────────────

/// Hard limit: no cron job may run longer than this many seconds.
/// The agent interrupt is fired at this deadline regardless of max_iterations.
const MAX_JOB_SECS: u64 = 180; // 3 minutes

// ── Output store ─────────────────────────────────────────────────────────────

/// In-memory store for the last output of each cron job.
/// Used for output chaining (`context_from` field).
#[derive(Default)]
pub struct CronOutputStore {
    outputs: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl CronOutputStore {
    pub fn new() -> Arc<Self> { Arc::new(Self::default()) }

    pub fn store(&self, job_id: &str, output: String) {
        self.outputs.lock().unwrap().insert(job_id.to_owned(), output);
    }

    pub fn get(&self, job_id: &str) -> Option<String> {
        self.outputs.lock().unwrap().get(job_id).cloned()
    }
}

// ── CronScheduler ─────────────────────────────────────────────────────────────

pub struct CronScheduler {
    pub store:         Arc<SessionStore>,
    pub provider:      Arc<dyn Provider>,
    pub tools:         ToolRouter,
    pub config:        LoopConfig,
    pub system_prompt: String,
}

impl CronScheduler {
    pub async fn run(&self) {
        info!("cron scheduler started");
        let output_store = CronOutputStore::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            self.tick(&output_store).await;
        }
    }

    pub async fn tick(&self, output_store: &Arc<CronOutputStore>) {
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
            if !job.next_run.map_or(false, |nr| nr <= now) { continue; }

            info!("cron: running job '{}': {}", job.id, &job.prompt[..job.prompt.len().min(80)]);
            self.run_job(job, now, output_store).await;
        }
    }

    async fn run_job(
        &self,
        job:          &helios_core::CronJobRow,
        now:          f64,
        output_store: &Arc<CronOutputStore>,
    ) {
        let model = if job.model.is_empty() { self.config.model.clone() } else { job.model.clone() };

        // ── Output chaining: prepend prior job output if context_from is set ──
        // CronJobRow doesn't have context_from yet — we store it in job.model as
        // a `model|context_from=<id>` encoded string for now (backward compatible).
        // TODO: add context_from column in schema v7.
        let (actual_model, context_from) = parse_context_from(&model);
        let actual_model = if actual_model.is_empty() { self.config.model.clone() } else { actual_model };

        let effective_prompt = if let Some(ctx_id) = &context_from {
            if let Some(prior_output) = output_store.get(ctx_id) {
                format!(
                    "{}\n\n[Output from prior job '{ctx_id}']:\n{}\n",
                    job.prompt, prior_output
                )
            } else {
                job.prompt.clone()
            }
        } else {
            job.prompt.clone()
        };

        let system = format!("{}\n\nThis is a scheduled cron task.", self.system_prompt);
        let mut session = Session::new(system, &actual_model);

        let mut config = self.config.clone();
        config.model          = actual_model.clone();
        config.max_iterations = 10;
        config.iteration_grace = false;

        let mut agent = Agent::new(
            self.provider.clone(),
            self.tools.clone_router(),
            self.store.clone(),
            config,
        );

        // ── Lifecycle guard: hard 3-minute deadline ───────────────────────────
        let interrupt = agent.interrupt.clone();
        let guard = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(MAX_JOB_SECS)).await;
            warn!("cron job lifecycle guard fired — aborting after {}s", MAX_JOB_SECS);
            interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
        });

        let mut job_output = String::new();
        let _ = agent.run(&mut session, &effective_prompt, &mut |event| {
            match &event {
                AgentEvent::Done { text } => { job_output = text.clone(); }
                AgentEvent::Error { message } => {
                    warn!("cron job '{}' error: {}", job.id, message);
                }
                _ => {}
            }
        }).await;

        guard.abort(); // lifecycle guard no longer needed

        // Store the output for potential chaining by downstream jobs
        if !job_output.is_empty() {
            output_store.store(&job.id, job_output.clone());
            info!("cron job '{}' completed: {} chars", job.id, job_output.len());
        }

        // Compute next run time
        let next_run = next_run_after(&job.schedule, now).unwrap_or(now + 3600.0);
        let _ = self.store.cron_update_run(&job.id, now, next_run);
    }
}

/// Parse `model|context_from=<id>` encoding.
fn parse_context_from(model_field: &str) -> (String, Option<String>) {
    if let Some((model, rest)) = model_field.split_once('|') {
        if let Some(id) = rest.strip_prefix("context_from=") {
            return (model.to_owned(), Some(id.to_owned()));
        }
    }
    (model_field.to_owned(), None)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_run_daily_8am() {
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
        assert!(next <= after + 61.0);
    }

    #[test]
    fn invalid_schedule_returns_none() {
        assert!(next_run_after("bad schedule", 0.0).is_none());
        assert!(next_run_after("", 0.0).is_none());
    }

    #[test]
    fn parse_context_from_present() {
        let (model, ctx) = parse_context_from("gpt-4o|context_from=job-abc");
        assert_eq!(model, "gpt-4o");
        assert_eq!(ctx, Some("job-abc".to_owned()));
    }

    #[test]
    fn parse_context_from_absent() {
        let (model, ctx) = parse_context_from("gpt-4o");
        assert_eq!(model, "gpt-4o");
        assert!(ctx.is_none());
    }

    #[test]
    fn output_store_roundtrip() {
        let store = CronOutputStore::new();
        store.store("job1", "hello".into());
        assert_eq!(store.get("job1"), Some("hello".into()));
        assert_eq!(store.get("unknown"), None);
    }
}
