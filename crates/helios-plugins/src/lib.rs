//! helios-plugins — plugin manifest, registry, and installer.
//!
//! # Architecture
//!
//! Plugins are distributed as archives (`.tar.gz`) containing:
//! - A `plugin.toml` manifest
//! - One or more files: Rust source (for future cdylib support), config files,
//!   MCP scripts (.py, .js), SKILL.md files, platform gateway configs, etc.
//!
//! Installed plugins live under `~/.helios/plugins/<name>/`.
//!
//! # Plugin types
//!
//! | Type          | What it installs                                     |
//! |---------------|------------------------------------------------------|
//! | `platform`    | Gateway adapter config + scripts (Discord, Slack, …) |
//! | `memory`      | Memory backend config                                |
//! | `tool`        | MCP script(s) dropped in `~/.helios/tools/`          |
//! | `skill`       | SKILL.md files in `~/.helios/skills/`                |
//! | `provider`    | Provider config (base_url, headers, etc.)            |
//!
//! # Usage
//!
//! ```sh
//! helios plugins list                  # show available + installed
//! helios install --plugin telegram     # install telegram platform adapter
//! helios install --plugin discord      # install discord platform adapter
//! helios install --plugin mem0         # install mem0 memory backend
//! helios install --plugin brave-search # install Brave search MCP tool
//! ```

pub mod manifest;
pub mod registry;
pub mod installer;
pub mod catalog;

pub use manifest::{PluginManifest, PluginType};
pub use registry::PluginRegistry;
pub use installer::PluginInstaller;
pub use catalog::{BUILTIN_CATALOG, CatalogEntry};
