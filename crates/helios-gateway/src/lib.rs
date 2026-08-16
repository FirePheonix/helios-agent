//! helios-gateway — platform adapter layer.
//!
//! The gateway connects the agent to external messaging platforms.
//! Each platform implements the [`Platform`] trait.
//!
//! # Currently implemented
//!
//! - [`telegram::TelegramAdapter`] — Telegram Bot API (long-polling)
//!
//! # Architecture
//!
//! ```text
//! helios-cli
//!   └── Gateway::run(platform, agent_factory)
//!         └── Platform::run(agent_factory)
//!               ├── receive message from platform
//!               ├── route to session via gateway_routing table
//!               ├── call agent.run()
//!               └── send response back to platform
//! ```

pub mod platform;
pub mod telegram;

pub use platform::Platform;
pub use telegram::TelegramAdapter;
