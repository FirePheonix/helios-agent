//! Plugin manifest — `plugin.toml` schema.

use serde::{Deserialize, Serialize};

/// What kind of capability the plugin provides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginType {
    /// Platform gateway adapter (Discord, Slack, WhatsApp, …)
    Platform,
    /// Memory backend (mem0, honcho, byterover, …)
    Memory,
    /// MCP tool script(s) (.py, .js, …)
    Tool,
    /// SKILL.md skill files
    Skill,
    /// Provider config override
    Provider,
}

/// The `plugin.toml` manifest embedded in every plugin archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Machine-readable identifier — used for install/remove.
    pub name:        String,
    /// Human-readable display name.
    pub display_name: String,
    /// One-line description shown in `helios plugins list`.
    pub description: String,
    /// Plugin type determines where files are installed.
    pub plugin_type: PluginType,
    /// Semver version string.
    pub version:     String,
    /// Author / maintainer.
    #[serde(default)]
    pub author:      String,
    /// Homepage or repo URL.
    #[serde(default)]
    pub homepage:    String,
    /// List of files included in the archive (relative paths).
    #[serde(default)]
    pub files:       Vec<String>,
    /// Environment variables the plugin requires (shown during install).
    #[serde(default)]
    pub required_env: Vec<String>,
    /// Optional post-install message shown to the user.
    #[serde(default)]
    pub post_install: String,
    /// Minimum helios version required.
    #[serde(default)]
    pub min_helios_version: String,
}

impl PluginManifest {
    /// Parse from TOML string.
    pub fn from_toml(s: &str) -> anyhow::Result<Self> {
        toml::from_str(s).map_err(Into::into)
    }

    /// Serialize to TOML string.
    pub fn to_toml(&self) -> anyhow::Result<String> {
        toml::to_string_pretty(self).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_toml() {
        let m = PluginManifest {
            name:              "telegram".into(),
            display_name:      "Telegram Gateway".into(),
            description:       "Telegram bot adapter for helios".into(),
            plugin_type:       PluginType::Platform,
            version:           "0.1.0".into(),
            author:            "helios contributors".into(),
            homepage:          "https://github.com/helios-agent".into(),
            files:             vec!["telegram.config.toml".into()],
            required_env:      vec!["TELEGRAM_BOT_TOKEN".into()],
            post_install:      "Run: helios gateway telegram".into(),
            min_helios_version: "0.1.0".into(),
        };
        let toml_str = m.to_toml().unwrap();
        let back: PluginManifest = PluginManifest::from_toml(&toml_str).unwrap();
        assert_eq!(back.name, "telegram");
        assert_eq!(back.plugin_type, PluginType::Platform);
    }
}
