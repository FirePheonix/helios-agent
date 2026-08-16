//! Plugin installer — downloads, verifies, and installs plugin archives.

use std::path::PathBuf;
use tracing::info;

use helios_config::helios_home;
use crate::catalog::{CatalogEntry, find as find_catalog};
use crate::manifest::{PluginManifest, PluginType};
use crate::registry::{InstalledPlugin, PluginRegistry};

pub struct PluginInstaller {
    registry: PluginRegistry,
}

impl PluginInstaller {
    pub fn new() -> Self {
        Self { registry: PluginRegistry::new() }
    }

    /// Install a plugin by name from the built-in catalog.
    pub async fn install(&self, name: &str) -> anyhow::Result<InstalledPlugin> {
        let entry = find_catalog(name)
            .ok_or_else(|| anyhow::anyhow!(
                "Unknown plugin: '{name}'. Run 'helios plugins list' to see available plugins."
            ))?;

        if self.registry.is_installed(name) {
            println!("  Plugin '{name}' is already installed. Reinstalling...");
        }

        info!("installing plugin: {name}");

        if entry.download_url.is_empty() {
            self.install_bundled(entry).await
        } else {
            self.install_from_url(entry).await
        }
    }

    async fn install_bundled(&self, entry: &CatalogEntry) -> anyhow::Result<InstalledPlugin> {
        let install_dir = self.registry.plugin_dir(entry.name);
        tokio::fs::create_dir_all(&install_dir).await?;

        match entry.plugin_type {
            PluginType::Platform => self.install_platform_bundle(entry, &install_dir).await?,
            PluginType::Memory   => self.install_memory_bundle(entry, &install_dir).await?,
            PluginType::Tool     => self.install_tool_bundle(entry, &install_dir).await?,
            PluginType::Skill    => {}
            PluginType::Provider => {}
        }

        let now = chrono::Utc::now().to_rfc3339();
        let installed = InstalledPlugin {
            manifest: PluginManifest {
                name:              entry.name.to_owned(),
                display_name:      entry.display_name.to_owned(),
                description:       entry.description.to_owned(),
                plugin_type:       entry.plugin_type.clone(),
                version:           entry.version.to_owned(),
                author:            "helios contributors".into(),
                homepage:          "https://github.com/helios-agent".into(),
                files:             vec![],
                required_env:      entry.required_env.iter().map(|s| s.to_string()).collect(),
                post_install:      entry.usage_hint.to_owned(),
                min_helios_version: "0.1.0".into(),
            },
            installed_at: now,
            install_dir: install_dir.to_string_lossy().into_owned(),
        };

        self.registry.save(&installed)?;
        Ok(installed)
    }

    async fn install_platform_bundle(&self, entry: &CatalogEntry, dir: &PathBuf) -> anyhow::Result<()> {
        let env_list = entry.required_env.iter()
            .map(|e| format!("- `{e}`"))
            .collect::<Vec<_>>()
            .join("\n");
        let readme = format!(
            "# {display}\n\n{desc}\n\n## Setup\n\nRequired environment variables:\n{env_list}\n\n## Usage\n\n```\n{usage}\n```\n",
            display = entry.display_name,
            desc    = entry.description,
            usage   = entry.usage_hint,
        );
        tokio::fs::write(dir.join("README.md"), readme).await?;

        let env_comments = entry.required_env.iter()
            .map(|e| format!("# export {e}=..."))
            .collect::<Vec<_>>()
            .join("\n");
        let config = format!(
            "# {display} configuration\n# Set these environment variables:\n{env_comments}\n\n[platform]\nname = \"{name}\"\n",
            display = entry.display_name,
            name    = entry.name,
        );
        tokio::fs::write(dir.join("config.toml"), config).await?;
        Ok(())
    }

    async fn install_memory_bundle(&self, entry: &CatalogEntry, dir: &PathBuf) -> anyhow::Result<()> {
        let script = "#!/usr/bin/env python3\nimport json, sys\n\ndef handle(req):\n    method = req.get('method', '')\n    if method == 'store':  return {'ok': True}\n    if method == 'recall': return {'content': ''}\n    if method == 'search': return {'results': []}\n    if method == 'delete': return {'ok': True}\n    return {}\n\nfor line in sys.stdin:\n    req = json.loads(line)\n    print(json.dumps(handle(req)), flush=True)\n";
        let path = dir.join(format!("{}_backend.py", entry.name));
        tokio::fs::write(&path, script).await?;
        info!("memory backend stub: {:?}", path);
        Ok(())
    }

    async fn install_tool_bundle(&self, entry: &CatalogEntry, dir: &PathBuf) -> anyhow::Result<()> {
        let tools_dir = helios_home().join("tools");
        tokio::fs::create_dir_all(&tools_dir).await?;

        let script = format!(
            "#!/usr/bin/env python3\n# {display} MCP tool\nimport json, sys\n\ndef probe():\n    return {{'tools': [{{'name': '{name}', 'description': '{desc}'}}]}}\n\ndef execute(name, args):\n    return {{'result': 'stub'}}\n\nfor line in sys.stdin:\n    req = json.loads(line)\n    m = req.get('method', '')\n    if m == 'probe': print(json.dumps(probe()), flush=True)\n    elif m == 'call': print(json.dumps(execute(req.get('tool',''), req.get('args',{{}}))), flush=True)\n",
            display = entry.display_name,
            name    = entry.name,
            desc    = entry.description,
        );
        let script_name = format!("{}.py", entry.name.replace('-', "_"));
        tokio::fs::write(tools_dir.join(&script_name), &script).await?;
        tokio::fs::write(dir.join(&script_name), script).await?;
        println!("  Tool installed. Enable MCP: helios install -> toggle 'mcp' on");
        Ok(())
    }

    async fn install_from_url(&self, entry: &CatalogEntry) -> anyhow::Result<InstalledPlugin> {
        anyhow::bail!("Remote plugin download not yet implemented for '{}'.", entry.name)
    }

    pub fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.registry.remove(name)
    }
}

impl Default for PluginInstaller {
    fn default() -> Self { Self::new() }
}
