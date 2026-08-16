//! helios-cron — scheduled task runner for the Helios agent.
//!
//! # Status: stub
//!
//! This crate is scaffolded and reserved. Scheduled tasks will allow the
//! agent to run user-defined prompts on a cron-like schedule — e.g.
//! "summarise my emails every morning at 08:00".
//!
//! # Planned API
//!
//! ```ignore
//! let mut scheduler = CronScheduler::new(agent, store);
//! scheduler.add(CronJob {
//!     id:       "morning-brief",
//!     schedule: "0 8 * * *",   // cron expression
//!     prompt:   "Give me a brief summary of today's tasks.",
//! });
//! scheduler.run().await; // runs forever, fires jobs at schedule
//! ```

/// Placeholder — will become a full cron scheduler.
pub struct CronScheduler;

impl CronScheduler {
    pub fn new() -> Self { Self }
}

impl Default for CronScheduler {
    fn default() -> Self { Self::new() }
}
