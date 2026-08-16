//! helios-gateway — platform adapter layer for the Helios agent.
//!
//! # Status: stub
//!
//! The gateway connects the agent to external messaging platforms.
//! Each platform adapter implements the [`Platform`] trait, which
//! receives messages and routes them into the agent loop.
//!
//! # Planned platforms
//!
//! - CLI (already in helios-cli, will be unified here)
//! - Telegram
//! - Discord
//! - Slack
//! - WhatsApp
//! - Custom WebSocket server (for web dashboard)
//!
//! # Planned API
//!
//! ```ignore
//! #[async_trait]
//! pub trait Platform: Send + Sync {
//!     fn name(&self) -> &str;
//!     async fn run(&self, agent: Arc<Mutex<Agent>>) -> anyhow::Result<()>;
//! }
//! ```

/// Placeholder — will become the platform adapter trait + runtime.
pub struct Gateway;

impl Gateway {
    pub fn new() -> Self { Self }
}

impl Default for Gateway {
    fn default() -> Self { Self::new() }
}
