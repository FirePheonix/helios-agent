//! Built-in plugin catalog — plugins that can be installed with `helios install --plugin <name>`.
//!
//! Each entry describes a plugin and where to download it. The download URL
//! points to a `.tar.gz` archive containing the plugin files + `plugin.toml`.
//!
//! For now, plugins are config-only bundles (TOML + scripts). Compiled Rust
//! cdylib plugins are planned for a future release.

use crate::manifest::PluginType;

/// An entry in the built-in catalog.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub name:         &'static str,
    pub display_name: &'static str,
    pub description:  &'static str,
    pub plugin_type:  PluginType,
    pub version:      &'static str,
    /// Direct download URL for the plugin archive.
    /// Empty = bundled (no download needed), installed from built-in templates.
    pub download_url: &'static str,
    /// SHA-256 of the archive (hex). Empty = skip verification (bundled plugins).
    pub sha256:       &'static str,
    /// Environment variables the user must set.
    pub required_env: &'static [&'static str],
    /// Short usage hint shown after install.
    pub usage_hint:   &'static str,
}

/// The built-in catalog of available plugins.
pub static BUILTIN_CATALOG: &[CatalogEntry] = &[
    // ── Platform adapters ────────────────────────────────────────────────────
    CatalogEntry {
        name:         "telegram",
        display_name: "Telegram Gateway",
        description:  "Telegram bot adapter. Long-polling, per-chat sessions.",
        plugin_type:  PluginType::Platform,
        version:      "0.1.0",
        download_url: "",  // bundled — config only
        sha256:       "",
        required_env: &["TELEGRAM_BOT_TOKEN"],
        usage_hint:   "helios gateway telegram",
    },
    CatalogEntry {
        name:         "discord",
        display_name: "Discord Gateway",
        description:  "Discord bot adapter via discord.py webhook MCP bridge.",
        plugin_type:  PluginType::Platform,
        version:      "0.1.0",
        download_url: "",
        sha256:       "",
        required_env: &["DISCORD_BOT_TOKEN"],
        usage_hint:   "helios gateway discord",
    },
    CatalogEntry {
        name:         "slack",
        display_name: "Slack Gateway",
        description:  "Slack bot adapter via Slack Bolt webhook MCP bridge.",
        plugin_type:  PluginType::Platform,
        version:      "0.1.0",
        download_url: "",
        sha256:       "",
        required_env: &["SLACK_BOT_TOKEN", "SLACK_APP_TOKEN"],
        usage_hint:   "helios gateway slack",
    },
    CatalogEntry {
        name:         "whatsapp",
        display_name: "WhatsApp Cloud Gateway",
        description:  "WhatsApp Cloud API adapter.",
        plugin_type:  PluginType::Platform,
        version:      "0.1.0",
        download_url: "",
        sha256:       "",
        required_env: &["WHATSAPP_TOKEN", "WHATSAPP_PHONE_NUMBER_ID", "WHATSAPP_VERIFY_TOKEN"],
        usage_hint:   "helios gateway whatsapp",
    },

    // ── Memory backends ──────────────────────────────────────────────────────
    CatalogEntry {
        name:         "mem0",
        display_name: "Mem0 Memory Backend",
        description:  "Cloud-hosted long-term memory via mem0.ai API.",
        plugin_type:  PluginType::Memory,
        version:      "0.1.0",
        download_url: "",
        sha256:       "",
        required_env: &["MEM0_API_KEY"],
        usage_hint:   "Set [memory] backend = \"external\" and path = \"~/.helios/plugins/mem0/mem0_backend.py\"",
    },

    // ── Tool bundles ─────────────────────────────────────────────────────────
    CatalogEntry {
        name:         "brave-search",
        display_name: "Brave Search MCP Tool",
        description:  "Brave Search API as a standalone MCP tool script.",
        plugin_type:  PluginType::Tool,
        version:      "0.1.0",
        download_url: "",
        sha256:       "",
        required_env: &["BRAVE_API_KEY"],
        usage_hint:   "Installed to ~/.helios/tools/brave_search.py — enable mcp module",
    },
    CatalogEntry {
        name:         "github",
        display_name: "GitHub MCP Tools",
        description:  "GitHub API tools: repos, issues, PRs, file operations.",
        plugin_type:  PluginType::Tool,
        version:      "0.1.0",
        download_url: "",
        sha256:       "",
        required_env: &["GITHUB_TOKEN"],
        usage_hint:   "Installed to ~/.helios/tools/github.py — enable mcp module",
    },
];

/// Find a catalog entry by name (case-insensitive).
pub fn find(name: &str) -> Option<&'static CatalogEntry> {
    let lower = name.to_lowercase();
    BUILTIN_CATALOG.iter().find(|e| e.name == lower)
}
