//! helios-config — typed configuration loading for the Helios agent.
//!
//! Config is read from `~/.helios/config.toml` (or `$HELIOS_HOME/config.toml`).
//! Every field can be overridden by an environment variable.
//!
//! # Config file example
//!
//! ```toml
//! provider       = "anthropic"          # or openai / ollama / openrouter / bedrock
//! model          = "claude-opus-4-5"
//! api_key        = "sk-..."             # or set ANTHROPIC_API_KEY / OPENAI_API_KEY
//! base_url       = ""                   # override API endpoint
//! max_iterations = 50
//! max_tokens     = 8192
//!
//! # Optional modules — set to true after running `helios install`
//! [modules]
//! tools   = true    # built-in terminal / file / web tools
//! memory  = false   # persistent memory
//! skills  = false   # SKILL.md self-improvement loop
//! mcp     = false   # MCP / subprocess plugin tools
//! cron    = false   # scheduled tasks
//! gateway = false   # platform adapters (Telegram, Discord, …)
//! ```

use std::path::PathBuf;
use serde::{Deserialize, Serialize};

// ── Paths ──────────────────────────────────────────────────────────────────

/// Returns `$HELIOS_HOME` if set, otherwise `~/.helios`.
pub fn helios_home() -> PathBuf {
    if let Ok(h) = std::env::var("HELIOS_HOME") {
        return PathBuf::from(h);
    }
    let base = dirs_next::home_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join(".helios")
}

// ── Module flags ────────────────────────────────────────────────────────────

/// Which optional modules are enabled for this installation.
/// Written by `helios install` and read at startup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleConfig {
    #[serde(default = "yes")]
    pub tools:   bool,
    #[serde(default)]
    pub memory:  bool,
    #[serde(default)]
    pub skills:  bool,
    #[serde(default)]
    pub mcp:     bool,
    #[serde(default)]
    pub cron:    bool,
    #[serde(default)]
    pub gateway: bool,
}

fn yes() -> bool { true }

impl Default for ModuleConfig {
    fn default() -> Self {
        Self {
            tools:   true,   // always on — terminal/file/web are the baseline
            memory:  false,
            skills:  false,
            mcp:     false,
            cron:    false,
            gateway: false,
        }
    }
}

// ── Memory backend config ───────────────────────────────────────────────────

/// Which memory backend to use (when `modules.memory = true`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MemoryBackend {
    /// SQLite WAL — zero-dependency, default.
    #[default]
    Sqlite,
    /// Obsidian vault — append to daily notes.
    Obsidian,
    /// External JSON-RPC subprocess (same protocol as MCP tools).
    External,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryConfig {
    #[serde(default)]
    pub backend: MemoryBackend,
    /// Path for external backend command or Obsidian vault root.
    #[serde(default)]
    pub path: String,
}

// ── Top-level config ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    // ── Provider ────────────────────────────────────────────────────────
    #[serde(default)]
    pub provider:  String,
    #[serde(default)]
    pub model:     String,
    #[serde(default)]
    pub api_key:   String,
    /// Base URL override for custom / local endpoints.
    #[serde(default)]
    pub base_url:  String,

    // ── Loop knobs ──────────────────────────────────────────────────────
    #[serde(default = "default_max_iter")]
    pub max_iterations: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,

    // ── Optional modules ────────────────────────────────────────────────
    #[serde(default)]
    pub modules: ModuleConfig,

    // ── Memory config ────────────────────────────────────────────────────
    #[serde(default)]
    pub memory: MemoryConfig,

    // ── Skills config ────────────────────────────────────────────────────
    /// Extra directory to scan for SKILL.md files (in addition to ~/.helios/skills/).
    #[serde(default)]
    pub skills_dir: String,

    // ── MCP plugin dir ───────────────────────────────────────────────────
    /// Directory to auto-discover subprocess tool plugins.
    #[serde(default)]
    pub plugin_dir: String,
}

fn default_max_iter()   -> usize { 50 }
fn default_max_tokens() -> u32   { 8192 }

impl Default for Config {
    fn default() -> Self {
        Self {
            provider:       String::new(),
            model:          String::new(),
            api_key:        String::new(),
            base_url:       String::new(),
            max_iterations: default_max_iter(),
            max_tokens:     default_max_tokens(),
            modules:        ModuleConfig::default(),
            memory:         MemoryConfig::default(),
            skills_dir:     String::new(),
            plugin_dir:     String::new(),
        }
    }
}

impl Config {
    /// Load config from `~/.helios/config.toml` (or `$HELIOS_HOME/config.toml`).
    /// Falls back to `Default` if the file doesn't exist.
    pub fn load() -> Self {
        let path = helios_home().join("config.toml");
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                    tracing::warn!("config parse error ({}): {e} — using defaults", path.display());
                    Self::default()
                }),
                Err(e) => {
                    tracing::warn!("cannot read config ({}): {e}", path.display());
                    Self::default()
                }
            }
        } else {
            Self::default()
        }
    }

    /// Save current config back to `~/.helios/config.toml`.
    pub fn save(&self) -> anyhow::Result<()> {
        let home = helios_home();
        std::fs::create_dir_all(&home)?;
        let text = toml::to_string_pretty(self)?;
        std::fs::write(home.join("config.toml"), text)?;
        Ok(())
    }

    // ── Env-var overrides ────────────────────────────────────────────────

    pub fn effective_provider(&self) -> String {
        std::env::var("HELIOS_PROVIDER")
            .unwrap_or_else(|_| self.provider.clone())
            .to_lowercase()
    }

    pub fn effective_model(&self) -> String {
        std::env::var("HELIOS_MODEL")
            .unwrap_or_else(|_| self.model.clone())
    }

    pub fn effective_api_key(&self) -> String {
        for var in &["HELIOS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"] {
            if let Ok(k) = std::env::var(var) { return k; }
        }
        self.api_key.clone()
    }

    pub fn effective_base_url(&self) -> String {
        std::env::var("HELIOS_BASE_URL")
            .unwrap_or_else(|_| self.base_url.clone())
    }
}
