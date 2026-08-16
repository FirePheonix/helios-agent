//! helios-memory -- pluggable persistent memory for the Helios agent.
//!
//! # Architecture
//!
//! The [`Memory`] trait is the only interface the agent loop sees.
//! Backends are selected by [`helios_config::MemoryBackend`]:
//!
//! | Backend    | Description                                       |
//! |------------|---------------------------------------------------|
//! | `sqlite`   | Local SQLite WAL (default, zero-dependency)       |
//! | `obsidian` | Append to Obsidian vault daily notes              |
//! | `external` | Any subprocess speaking the Helios tool protocol  |
//!
//! # Runtime tools
//!
//! When the memory module is enabled, four tools are registered into the
//! agent's tool router so the agent can read and write memories mid-session:
//!
//! - `memory_store`  -- save or overwrite a memory entry
//! - `memory_recall` -- retrieve a specific entry by key
//! - `memory_search` -- full-text / tag search
//! - `memory_delete` -- remove an entry

pub mod memory;
pub mod sqlite;
pub mod obsidian;
pub mod external;
pub mod tool;

pub use memory::{Memory, MemoryEntry, MemoryQuery};
pub use sqlite::SqliteMemory;
pub use obsidian::ObsidianMemory;
pub use external::ExternalMemory;
pub use tool::{MemoryStoreTool, MemoryRecallTool, MemorySearchTool, MemoryDeleteTool};

use std::sync::Arc;
use helios_config::{Config, MemoryBackend};

/// Construct the configured memory backend, wrapped in `Arc` for tool sharing.
pub fn build(cfg: &Config) -> Arc<dyn Memory> {
    match cfg.memory.backend {
        MemoryBackend::Sqlite => {
            let path = helios_config::helios_home().join("memory.db");
            Arc::new(SqliteMemory::open(&path)
                .expect("failed to open memory database"))
        }
        MemoryBackend::Obsidian => {
            let vault = if cfg.memory.path.is_empty() {
                helios_config::helios_home().join("vault")
            } else {
                std::path::PathBuf::from(&cfg.memory.path)
            };
            Arc::new(ObsidianMemory::new(vault))
        }
        MemoryBackend::External => {
            let cmd = cfg.memory.path.split_whitespace()
                .map(str::to_owned)
                .collect();
            Arc::new(ExternalMemory::new(cmd))
        }
    }
}
