//! helios-memory — pluggable persistent memory for the Helios agent.
//!
//! # Architecture
//!
//! The [`Memory`] trait is the only interface the agent loop sees.
//! Backends are selected by [`helios_config::MemoryBackend`]:
//!
//! | Backend   | Description                                      |
//! |-----------|--------------------------------------------------|
//! | `sqlite`  | Local SQLite WAL (default, zero-dependency)      |
//! | `obsidian`| Append to Obsidian vault daily notes             |
//! | `external`| Any subprocess speaking the Helios tool protocol |
//!
//! # Memory model
//!
//! Memory entries are tagged key-value pairs with a natural-language
//! `content` field.  The agent can store, retrieve by key, and search
//! by keyword.  Full vector / semantic search is a future extension.
//!
//! # Usage from the agent
//!
//! Memory is injected into the **system prompt block** at the start of
//! each turn — not sent as messages, to preserve the byte-stable cache
//! prefix invariant.

pub mod memory;
pub mod sqlite;
pub mod obsidian;
pub mod external;

pub use memory::{Memory, MemoryEntry, MemoryQuery};
pub use sqlite::SqliteMemory;
pub use obsidian::ObsidianMemory;
pub use external::ExternalMemory;

use helios_config::{Config, MemoryBackend};

/// Construct the configured memory backend.
pub fn build(cfg: &Config) -> Box<dyn Memory> {
    match cfg.memory.backend {
        MemoryBackend::Sqlite => {
            let path = helios_config::helios_home().join("memory.db");
            Box::new(SqliteMemory::open(&path)
                .expect("failed to open memory database"))
        }
        MemoryBackend::Obsidian => {
            let vault = if cfg.memory.path.is_empty() {
                helios_config::helios_home().join("vault")
            } else {
                std::path::PathBuf::from(&cfg.memory.path)
            };
            Box::new(ObsidianMemory::new(vault))
        }
        MemoryBackend::External => {
            let cmd = cfg.memory.path.split_whitespace()
                .map(str::to_owned)
                .collect();
            Box::new(ExternalMemory::new(cmd))
        }
    }
}
