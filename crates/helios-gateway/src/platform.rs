//! The Platform trait — anything that can receive messages and run agent turns.

use async_trait::async_trait;

#[async_trait]
pub trait Platform: Send + Sync {
    /// Name of this platform (for logging).
    fn name(&self) -> &str;

    /// Run the platform adapter indefinitely (until interrupted).
    /// The adapter is responsible for creating sessions, routing messages,
    /// and sending responses.
    async fn run(&self) -> anyhow::Result<()>;
}
