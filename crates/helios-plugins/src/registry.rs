//! Plugin registry — tracks installed plugins in `~/.helios/plugins/`.

use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use tracing::info;

use helios_config::helios_home;
use crate::manifest::PluginManifest;

/// Metadata stored in `~/.helios/plugins/<name>/plugin.toml` after install.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPlugin {
    pub manifest:       PluginManifest,
    /// When the plugin was installed (ISO 8601).
    pub installed_at:   String,
    /// Where the plugin's files are installed.
    pub install_dir:    String,
}

pub struct PluginRegistry {
    pub plugins_dir: PathBuf,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self { plugins_dir: helios_home().join("plugins") }
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        Self { plugins_dir: dir }
    }

    pub fn plugin_dir(&self, name: &str) -> PathBuf {
        self.plugins_dir.join(name)
    }

    /// List all installed plugins.
    pub fn list_installed(&self) -> Vec<InstalledPlugin> {
        let mut result = Vec::new();
        let Ok(rd) = std::fs::read_dir(&self.plugins_dir) else { return result; };
        for entry in rd.flatten() {
            let manifest_path = entry.path().join("plugin.toml");
            if let Ok(s) = std::fs::read_to_string(&manifest_path) {
                if let Ok(p) = toml::from_str::<InstalledPlugin>(&s) {
                    result.push(p);
                }
            }
        }
        result.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
        result
    }

    /// Check if a plugin is installed.
    pub fn is_installed(&self, name: &str) -> bool {
        self.plugin_dir(name).join("plugin.toml").exists()
    }

    /// Load a specific installed plugin.
    pub fn get(&self, name: &str) -> Option<InstalledPlugin> {
        let path = self.plugin_dir(name).join("plugin.toml");
        let s = std::fs::read_to_string(path).ok()?;
        toml::from_str(&s).ok()
    }

    /// Write the installed plugin record.
    pub fn save(&self, plugin: &InstalledPlugin) -> anyhow::Result<()> {
        let dir = self.plugin_dir(&plugin.manifest.name);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("plugin.toml");
        let s = toml::to_string_pretty(plugin)?;
        std::fs::write(path, s)?;
        info!("plugin installed: {} v{}", plugin.manifest.name, plugin.manifest.version);
        Ok(())
    }

    /// Remove an installed plugin.
    pub fn remove(&self, name: &str) -> anyhow::Result<()> {
        let dir = self.plugin_dir(name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
            info!("plugin removed: {}", name);
        }
        Ok(())
    }
}

impl Default for PluginRegistry {
    fn default() -> Self { Self::new() }
}
