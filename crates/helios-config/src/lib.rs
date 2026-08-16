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

// ── Compression config ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionConfig {
    #[serde(default = "yes")]
    pub enabled:        bool,
    /// Compress when estimated tokens exceed this fraction of context_window.
    #[serde(default = "default_threshold_pct")]
    pub threshold_pct:  f64,
    /// Number of early turns to protect from summarization.
    #[serde(default = "default_anchor_first")]
    pub anchor_first:   usize,
    /// Number of recent turns to protect from summarization.
    #[serde(default = "default_anchor_last")]
    pub anchor_last:    usize,
    /// Model context window in tokens.
    #[serde(default = "default_context_window")]
    pub context_window: usize,
    /// Model to use for summarization (empty = use agent's own model).
    #[serde(default)]
    pub model:          String,
}

fn default_threshold_pct()  -> f64   { 0.75 }
fn default_anchor_first()   -> usize { 3 }
fn default_anchor_last()    -> usize { 8 }
fn default_context_window() -> usize { 200_000 }

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled:        true,
            threshold_pct:  default_threshold_pct(),
            anchor_first:   default_anchor_first(),
            anchor_last:    default_anchor_last(),
            context_window: default_context_window(),
            model:          String::new(),
        }
    }
}

// ── Retry / recovery config ─────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryConfig {
    /// Max retries on rate-limit / provider error.
    #[serde(default = "default_max_retries")]
    pub max_retries:       usize,
    /// Base delay (ms) for exponential backoff.
    #[serde(default = "default_retry_base_ms")]
    pub retry_base_ms:     u64,
    /// Max retries for empty / dropped-tool-call nudge.
    #[serde(default = "default_max_nudge_retries")]
    pub max_nudge_retries: usize,
    /// Fallback model — tried once on terminal provider failure.
    #[serde(default)]
    pub fallback_model:    String,
}

fn default_max_retries()       -> usize { 4 }
fn default_retry_base_ms()     -> u64   { 500 }
fn default_max_nudge_retries() -> usize { 3 }

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries:       default_max_retries(),
            retry_base_ms:     default_retry_base_ms(),
            max_nudge_retries: default_max_nudge_retries(),
            fallback_model:    String::new(),
        }
    }
}

// ── Guardrails config ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailPolicy {
    /// Always run tools without asking.
    Auto,
    /// Ask for confirmation before running commands that match dangerous patterns.
    #[default]
    AskOnDangerous,
    /// Ask for confirmation before every tool call.
    AskAlways,
    /// Block all tool execution.
    DenyAll,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailsConfig {
    #[serde(default)]
    pub policy: GuardrailPolicy,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self { policy: GuardrailPolicy::AskOnDangerous }
    }
}

// ── Auxiliary model config ──────────────────────────────────────────────────

/// Configuration for the auxiliary model — used for side tasks that should
/// not consume the main agent's context or budget.
///
/// Side tasks: context compression, skill review, session title generation.
///
/// If not set, each side task falls back to the main agent's model.
/// Recommend a cheaper/faster model (e.g. `haiku`, `gpt-4o-mini`, `gemini-flash`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AuxModelConfig {
    /// Provider for aux tasks (empty = same as main provider).
    #[serde(default)]
    pub provider:  String,
    /// Model for compression summarisation (empty = main model).
    #[serde(default)]
    pub compression_model: String,
    /// Model for skill background review (empty = compression_model or main model).
    #[serde(default)]
    pub review_model: String,
    /// Model for session title generation (empty = compression_model or main model).
    #[serde(default)]
    pub title_model: String,
    /// API key for aux provider (empty = same as main api_key).
    #[serde(default)]
    pub api_key: String,
    /// Base URL for aux provider (empty = same as main base_url).
    #[serde(default)]
    pub base_url: String,
}

impl AuxModelConfig {
    /// Return the best available model for compression (priority order).
    pub fn effective_compression_model(&self, main_model: &str) -> String {
        if !self.compression_model.is_empty() { return self.compression_model.clone(); }
        main_model.to_owned()
    }

    /// Return the best available model for skill review.
    pub fn effective_review_model(&self, main_model: &str) -> String {
        if !self.review_model.is_empty() { return self.review_model.clone(); }
        self.effective_compression_model(main_model)
    }

    /// Return the best available model for title generation.
    pub fn effective_title_model(&self, main_model: &str) -> String {
        if !self.title_model.is_empty() { return self.title_model.clone(); }
        self.effective_compression_model(main_model)
    }
}

// ── Top-level config ─────────────────────────────────────────────────────────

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

    // ── Context compression ──────────────────────────────────────────────
    #[serde(default)]
    pub compression: CompressionConfig,

    // ── Error recovery / retry ───────────────────────────────────────────
    #[serde(default)]
    pub retry: RetryConfig,

    // ── Tool guardrails ──────────────────────────────────────────────────
    #[serde(default)]
    pub guardrails: GuardrailsConfig,

    // ── Auxiliary model ──────────────────────────────────────────────────
    /// Configuration for the cheaper model used for compression, review, titles.
    #[serde(default)]
    pub aux: AuxModelConfig,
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
            compression:    CompressionConfig::default(),
            retry:          RetryConfig::default(),
            guardrails:     GuardrailsConfig::default(),
            aux:            AuxModelConfig::default(),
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
        for var in &[
            "HELIOS_API_KEY",
            "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY",
            "GEMINI_API_KEY",    "GROQ_API_KEY",   "DEEPSEEK_API_KEY",
            "XAI_API_KEY",       "AZURE_OPENAI_API_KEY",
        ] {
            if let Ok(k) = std::env::var(var) { return k; }
        }
        self.api_key.clone()
    }

    pub fn effective_base_url(&self) -> String {
        std::env::var("HELIOS_BASE_URL")
            .unwrap_or_else(|_| self.base_url.clone())
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Config::default ──────────────────────────────────────────────────────

    #[test]
    fn default_config_has_sane_values() {
        let c = Config::default();
        assert_eq!(c.max_iterations, 50);
        assert_eq!(c.max_tokens, 8192);
        assert!(c.provider.is_empty());
        assert!(c.model.is_empty());
        assert!(c.api_key.is_empty());
    }

    #[test]
    fn default_modules_tools_on_rest_off() {
        let m = ModuleConfig::default();
        assert!(m.tools, "tools should be on by default");
        assert!(!m.memory);
        assert!(!m.skills);
        assert!(!m.mcp);
        assert!(!m.cron);
        assert!(!m.gateway);
    }

    #[test]
    fn default_memory_config_is_sqlite() {
        let m = MemoryConfig::default();
        assert_eq!(m.backend, MemoryBackend::Sqlite);
        assert!(m.path.is_empty());
    }

    // ── TOML deserialization ─────────────────────────────────────────────────

    #[test]
    fn deserialize_minimal_config() {
        let toml = r#"
provider = "anthropic"
model    = "claude-opus-4-5"
api_key  = "sk-test"
"#;
        let c: Config = toml::from_str(toml).unwrap();
        assert_eq!(c.provider, "anthropic");
        assert_eq!(c.model, "claude-opus-4-5");
        assert_eq!(c.api_key, "sk-test");
        // defaults should apply for unset fields
        assert_eq!(c.max_iterations, 50);
        assert_eq!(c.max_tokens, 8192);
    }

    #[test]
    fn deserialize_with_modules_section() {
        let toml = r#"
[modules]
tools   = true
memory  = true
skills  = false
mcp     = true
cron    = false
gateway = false
"#;
        let c: Config = toml::from_str(toml).unwrap();
        assert!(c.modules.tools);
        assert!(c.modules.memory);
        assert!(!c.modules.skills);
        assert!(c.modules.mcp);
    }

    #[test]
    fn deserialize_with_memory_section_sqlite() {
        let toml = r#"
[memory]
backend = "sqlite"
path    = ""
"#;
        let c: Config = toml::from_str(toml).unwrap();
        assert_eq!(c.memory.backend, MemoryBackend::Sqlite);
    }

    #[test]
    fn deserialize_with_memory_section_obsidian() {
        let toml = r#"
[memory]
backend = "obsidian"
path    = "/home/user/vault"
"#;
        let c: Config = toml::from_str(toml).unwrap();
        assert_eq!(c.memory.backend, MemoryBackend::Obsidian);
        assert_eq!(c.memory.path, "/home/user/vault");
    }

    #[test]
    fn deserialize_with_memory_section_external() {
        let toml = r#"
[memory]
backend = "external"
path    = "python3 /my/backend.py"
"#;
        let c: Config = toml::from_str(toml).unwrap();
        assert_eq!(c.memory.backend, MemoryBackend::External);
        assert_eq!(c.memory.path, "python3 /my/backend.py");
    }

    #[test]
    fn deserialize_custom_iterations_and_tokens() {
        let toml = "max_iterations = 10\nmax_tokens = 4096\n";
        let c: Config = toml::from_str(toml).unwrap();
        assert_eq!(c.max_iterations, 10);
        assert_eq!(c.max_tokens, 4096);
    }

    #[test]
    fn deserialize_empty_toml_uses_defaults() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c.max_iterations, 50);
        assert_eq!(c.max_tokens, 8192);
        assert!(c.modules.tools);
    }

    // ── Serialization roundtrip ──────────────────────────────────────────────

    #[test]
    fn config_serializes_and_deserializes() {
        let mut c = Config::default();
        c.provider = "anthropic".into();
        c.model    = "claude-3".into();
        c.modules.memory = true;
        c.memory.backend = MemoryBackend::Obsidian;
        c.memory.path    = "/vault".into();

        let text = toml::to_string(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();

        assert_eq!(back.provider, "anthropic");
        assert_eq!(back.model, "claude-3");
        assert!(back.modules.memory);
        assert_eq!(back.memory.backend, MemoryBackend::Obsidian);
        assert_eq!(back.memory.path, "/vault");
    }

    // ── effective_* with env var overrides ───────────────────────────────────
    // Note: env var tests use a temporary override strategy since we can't
    // easily remove env vars in all Rust test environments. We test the
    // fallback (from config) path instead.

    #[test]
    fn effective_provider_falls_back_to_config() {
        // Only testable if HELIOS_PROVIDER is not set in the test env
        // We test the field is returned correctly
        let mut c = Config::default();
        c.provider = "bedrock".into();
        // If HELIOS_PROVIDER not set, returns from config
        if std::env::var("HELIOS_PROVIDER").is_err() {
            assert_eq!(c.effective_provider(), "bedrock");
        }
    }

    #[test]
    fn effective_model_falls_back_to_config() {
        let mut c = Config::default();
        c.model = "gpt-4o".into();
        if std::env::var("HELIOS_MODEL").is_err() {
            assert_eq!(c.effective_model(), "gpt-4o");
        }
    }

    #[test]
    fn effective_api_key_falls_back_to_config() {
        let mut c = Config::default();
        c.api_key = "my-key".into();
        // Only falls back if none of the env vars are set
        let env_keys = ["HELIOS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"];
        if env_keys.iter().all(|k| std::env::var(k).is_err()) {
            assert_eq!(c.effective_api_key(), "my-key");
        }
    }

    #[test]
    fn effective_base_url_falls_back_to_config() {
        let mut c = Config::default();
        c.base_url = "http://localhost:11434".into();
        if std::env::var("HELIOS_BASE_URL").is_err() {
            assert_eq!(c.effective_base_url(), "http://localhost:11434");
        }
    }

    #[test]
    fn effective_api_key_empty_when_nothing_set() {
        let c = Config::default(); // api_key = ""
        let env_keys = ["HELIOS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"];
        if env_keys.iter().all(|k| std::env::var(k).is_err()) {
            assert_eq!(c.effective_api_key(), "");
        }
    }

    // ── MemoryBackend equality ───────────────────────────────────────────────

    #[test]
    fn memory_backend_eq() {
        assert_eq!(MemoryBackend::Sqlite,   MemoryBackend::Sqlite);
        assert_eq!(MemoryBackend::Obsidian, MemoryBackend::Obsidian);
        assert_eq!(MemoryBackend::External, MemoryBackend::External);
        assert_ne!(MemoryBackend::Sqlite,   MemoryBackend::Obsidian);
    }

    #[test]
    fn memory_backend_default_is_sqlite() {
        assert_eq!(MemoryBackend::default(), MemoryBackend::Sqlite);
    }

    // ── helios_home ──────────────────────────────────────────────────────────

    #[test]
    fn helios_home_returns_path() {
        // Just check it returns something non-empty
        let home = helios_home();
        assert!(!home.as_os_str().is_empty());
    }

    #[test]
    fn helios_home_uses_env_var_when_set() {
        std::env::set_var("HELIOS_HOME", "/tmp/test_helios_home_xyz");
        let home = helios_home();
        assert_eq!(home, std::path::PathBuf::from("/tmp/test_helios_home_xyz"));
        std::env::remove_var("HELIOS_HOME");
    }

    #[test]
    fn helios_home_without_env_ends_with_helios() {
        if std::env::var("HELIOS_HOME").is_err() {
            let home = helios_home();
            assert!(home.ends_with(".helios"), "expected path ending with .helios, got {:?}", home);
        }
    }
}
