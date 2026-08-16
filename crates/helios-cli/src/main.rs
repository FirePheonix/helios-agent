//! helios — a modular, self-improving AI agent.
//!
//! Usage:
//!   helios                          # interactive REPL
//!   helios "do this task"           # one-shot
//!   helios install                  # interactive module installer
//!   helios -m claude-opus-4-5       # choose model
//!   helios -p anthropic             # choose provider
//!   helios --resume <session-id>    # resume a session
//!   helios --list                   # list recent sessions
//!   helios gateway telegram         # run the Telegram gateway
//!   helios cron add "0 8 * * *" "Summarise tasks"   # add a cron job
//!   helios cron list                # list cron jobs
//!   helios cron remove <id>         # remove a cron job

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use rustyline::DefaultEditor;
use tracing::{info, warn};

use helios_core::{
    Agent, AgentEvent, LoopConfig, Session, SessionStore, ToolRouter,
    CompressionConfig, RecoveryConfig, SummarizingCompressor,
};
use helios_config::{Config, ModuleConfig, helios_home};
use helios_tools::GuardrailPolicy;
use helios_provider::{AnthropicProvider, BedrockProvider, OpenAIProvider, GeminiProvider, openai::OpenAIConfig};
use helios_provider::request_timeout as model_request_timeout;
use helios_tools::{
    TerminalTool, ReadFileTool, WriteFileTool, WebSearchTool, WebFetchTool, SessionSearchTool,
    ListFilesTool, DeleteFileTool, MoveFileTool, MakeDirTool, GlobTool,
    ListProcessesTool, KillProcessTool, ProcessRegistry,
    GuardrailChecker, GuardrailDecision, apply_output_limit, TOOL_OUTPUT_LIMITS,
};
use helios_mcp::discover_subprocess_tools;
use helios_managed::{DelegateTaskTool, IterationBudget};
use helios_plugins::{PluginInstaller, PluginRegistry, BUILTIN_CATALOG};

// ── Args ───────────────────────────────────────────────────────────────────

struct Args {
    model:    Option<String>,
    provider: Option<String>,
    resume:   Option<String>,
    oneshot:  Option<String>,
    list:     bool,
    install:  bool,
    yolo:     bool,
    /// `Some("telegram")` when `helios gateway telegram` is invoked
    gateway:  Option<String>,
    /// `Some(["add", "0 8 * * *", "prompt"])` / `Some(["list"])` / etc.
    cron:     Option<Vec<String>>,
    /// `Some(["install", "telegram"])` / `Some(["list"])` / `Some(["remove", "x"])`
    plugins:  Option<Vec<String>>,
}

fn parse_args() -> Args {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut a = Args {
        model: None, provider: None, resume: None,
        oneshot: None, list: false, install: false, yolo: false,
        gateway: None, cron: None, plugins: None,
    };
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "-m" | "--model"    => { i += 1; a.model    = raw.get(i).cloned(); }
            "-p" | "--provider" => { i += 1; a.provider = raw.get(i).cloned(); }
            "-r" | "--resume"   => { i += 1; a.resume   = raw.get(i).cloned(); }
            "--list" | "-l"     => a.list    = true,
            "install"           => a.install = true,
            "--plugin"          => {
                // helios install --plugin <name>  OR  helios --plugin <name>
                // Treat as: helios plugins install <name>
                let name = raw.get(i + 1).cloned().unwrap_or_default();
                a.plugins = Some(vec!["install".into(), name]);
                break;
            }
            "--yolo"            => a.yolo    = true,
            "gateway" => {
                // helios gateway <platform>
                a.gateway = raw.get(i + 1).cloned();
                break; // consume the rest as gateway args
            }
            "cron" => {
                // helios cron <subcommand> [args...]
                a.cron = Some(raw[i + 1..].to_vec());
                break;
            }
            "plugins" | "plugin" => {
                // helios plugins list | install <name> | remove <name>
                a.plugins = Some(raw[i + 1..].to_vec());
                break;
            }
            s if !s.starts_with('-') => {
                a.oneshot = Some(raw[i..].join(" "));
                break;
            }
            _ => {}
        }
        i += 1;
    }
    a
}

// ── Provider helpers ────────────────────────────────────────────────────────

fn detect_provider(cfg: &Config) -> String {
    use std::env::var;
    if var("ANTHROPIC_API_KEY").is_ok()     { return "anthropic".into(); }
    if var("OPENAI_API_KEY").is_ok()        { return "openai".into(); }
    if var("OPENROUTER_API_KEY").is_ok()    { return "openrouter".into(); }
    if var("GEMINI_API_KEY").is_ok()        { return "gemini".into(); }
    if var("GROQ_API_KEY").is_ok()          { return "groq".into(); }
    if var("DEEPSEEK_API_KEY").is_ok()      { return "deepseek".into(); }
    if var("XAI_API_KEY").is_ok()           { return "xai".into(); }
    if var("AZURE_OPENAI_API_KEY").is_ok()  { return "azure".into(); }
    if !cfg.effective_base_url().is_empty() { return "custom".into(); }
    let home = dirs_next::home_dir().unwrap_or_default();
    if home.join(".aws").join("credentials").exists() { return "bedrock".into(); }
    "ollama".into()
}

fn default_model(provider: &str) -> &'static str {
    match provider {
        "anthropic"  => "claude-opus-4-5",
        "bedrock"    => "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "openai"     => "gpt-4o",
        "openrouter" => "openai/gpt-4o",
        "gemini"     => "gemini-2.5-flash",
        "groq"       => "llama-3.3-70b-versatile",
        "deepseek"   => "deepseek-chat",
        "xai"        => "grok-3-latest",
        "azure"      => "gpt-4o",
        _            => "llama3.2",
    }
}

async fn build_provider(
    name:    &str,
    model:   &str,
    api_key: String,
    base_url: String,
) -> anyhow::Result<Arc<dyn helios_core::Provider>> {
    let timeout = model_request_timeout(model);
    Ok(match name {
        "anthropic" => Arc::new(AnthropicProvider::new(api_key)),
        "bedrock" => {
            let region = if base_url.is_empty() { "us-east-1".into() } else { base_url };
            Arc::new(BedrockProvider::new(region).await?)
        }
        "gemini" => Arc::new(GeminiProvider::new(api_key)),
        "groq"       => Arc::new(OpenAIProvider::with_timeout(OpenAIConfig::groq(api_key), timeout)),
        "deepseek"   => Arc::new(OpenAIProvider::with_timeout(OpenAIConfig::deepseek(api_key), timeout)),
        "xai"        => Arc::new(OpenAIProvider::with_timeout(OpenAIConfig::xai(api_key), timeout)),
        "azure"      => {
            let key = if api_key.is_empty() {
                std::env::var("AZURE_OPENAI_API_KEY").unwrap_or_default()
            } else { api_key };
            let endpoint = if base_url.is_empty() {
                std::env::var("AZURE_OPENAI_ENDPOINT").unwrap_or_default()
            } else { base_url };
            Arc::new(OpenAIProvider::with_timeout(OpenAIConfig::azure(key, endpoint), timeout))
        }
        "ollama" => {
            let url = if base_url.is_empty() { "http://localhost:11434".into() } else { base_url };
            Arc::new(OpenAIProvider::with_timeout(OpenAIConfig::ollama(url), timeout))
        }
        "openrouter" => Arc::new(OpenAIProvider::with_timeout(OpenAIConfig::openrouter(api_key), timeout)),
        _ => {
            let config = if base_url.is_empty() {
                OpenAIConfig::openai(api_key)
            } else {
                OpenAIConfig::custom(name.to_owned(), base_url, api_key)
            };
            Arc::new(OpenAIProvider::with_timeout(config, timeout))
        }
    })
}

// ── Install command ─────────────────────────────────────────────────────────

async fn run_install(cfg: &mut Config) -> anyhow::Result<()> {
    println!("\n\x1b[1;36m Helios — Module Installer\x1b[0m");
    println!(" Toggle modules on/off. Press Enter to confirm each choice.\n");

    let modules = &mut cfg.modules;

    // Each module: (field_ref, name, description, currently_on)
    let items: &mut [(&str, &str, &mut bool)] = &mut [
        ("tools",   "Built-in tools       (terminal, read_file, write_file, web_fetch)", &mut modules.tools),
        ("memory",  "Persistent memory    (remember facts, preferences across sessions)", &mut modules.memory),
        ("skills",  "Skills & self-improve(SKILL.md loop — agent learns from every task)", &mut modules.skills),
        ("mcp",     "MCP plugin tools     (auto-discover subprocess tools in ~/.helios/tools/)", &mut modules.mcp),
        ("cron",    "Cron scheduler       (run prompts on a schedule — helios cron add ...)", &mut modules.cron),
        ("gateway", "Platform gateway     (Telegram bot — helios gateway telegram)", &mut modules.gateway),
    ];

    let mut rl = DefaultEditor::new()?;

    for (_, label, enabled) in items.iter_mut() {
        let status = if **enabled { "\x1b[32m[ON] \x1b[0m" } else { "\x1b[2m[off]\x1b[0m" };
        let prompt = format!(" {} {}  (y=on / n=off / Enter=keep): ", status, label);
        match rl.readline(&prompt) {
            Ok(line) => match line.trim() {
                "y" | "yes" | "1" => **enabled = true,
                "n" | "no"  | "0" => **enabled = false,
                _ => {}  // keep current
            },
            Err(_) => break,
        }
    }

    // Memory backend selection
    if cfg.modules.memory {
        println!("\n Memory backend:");
        println!("  1) sqlite    — local SQLite (default, zero setup)");
        println!("  2) obsidian  — append to your Obsidian vault");
        println!("  3) external  — custom subprocess (any language)");
        match rl.readline(" Choose [1/2/3, Enter=keep]: ") {
            Ok(line) => match line.trim() {
                "2" | "obsidian" => {
                    cfg.memory.backend = helios_config::MemoryBackend::Obsidian;
                    if let Ok(path) = rl.readline(" Vault path (e.g. ~/Documents/Obsidian): ") {
                        cfg.memory.path = path.trim().to_owned();
                    }
                }
                "3" | "external" => {
                    cfg.memory.backend = helios_config::MemoryBackend::External;
                    if let Ok(cmd) = rl.readline(" Command (e.g. python3 ~/.helios/memory_backend.py): ") {
                        cfg.memory.path = cmd.trim().to_owned();
                    }
                }
                _ => { cfg.memory.backend = helios_config::MemoryBackend::Sqlite; }
            },
            Err(_) => {}
        }
    }

    cfg.save()?;

    println!("\n\x1b[1;32m Configuration saved to {}/config.toml\x1b[0m",
             helios_home().display());
    if cfg.modules.cron {
        println!("\x1b[36m Note: use 'helios cron add <schedule> <prompt>' to schedule tasks.\x1b[0m");
    }
    if cfg.modules.gateway {
        println!("\x1b[36m Note: set TELEGRAM_BOT_TOKEN and run 'helios gateway telegram'.\x1b[0m");
        println!("\x1b[36m       For other platforms: helios plugins list\x1b[0m");
    }
    println!();
    println!(" Plugin manager:");
    println!("  \x1b[2mhelios plugins list              — see available plugins\x1b[0m");
    println!("  \x1b[2mhelios install --plugin telegram  — install a plugin\x1b[0m");
    println!();

    // Print summary
    println!(" Active modules:");
    let m = &cfg.modules;
    let tick = |on: bool| if on { "\x1b[32m[on] \x1b[0m" } else { "\x1b[2m[off]\x1b[0m" };
    println!("  {} tools    {} memory   {} skills", tick(m.tools), tick(m.memory), tick(m.skills));
    println!("  {} mcp      {} cron     {} gateway", tick(m.mcp), tick(m.cron), tick(m.gateway));
    println!();
    Ok(())
}

// ── Event display ──────────────────────────────────────────────────────────

fn print_event(event: &AgentEvent) {
    match event {
        AgentEvent::TextDelta { text } => {
            // Model output -> stdout (clean, scriptable)
            print!("{text}");
            let _ = io::stdout().flush();
        }
        AgentEvent::Thinking { text } => {
            // Thinking -> stderr (display-only, not content)
            eprint!("\x1b[2m{text}\x1b[0m");
            let _ = io::stderr().flush();
        }
        AgentEvent::ToolStart { name, args } => {
            // Tool status -> stderr
            let preview: serde_json::Value = serde_json::from_str(args).unwrap_or_default();
            let short = serde_json::to_string(&preview).unwrap_or_default();
            let short = if short.len() > 80 { &short[..80] } else { &short };
            eprintln!("\n\x1b[33m[tool] {name}\x1b[0m {short}");
        }
        AgentEvent::ToolDone { name, result_len } => {
            eprintln!("\x1b[2m       -> {name} done ({result_len} chars)\x1b[0m");
        }
        AgentEvent::TurnComplete { iteration, usage } => {
            if let Some(u) = usage {
                eprintln!("\x1b[2m [iter {iteration} | in:{} out:{}]\x1b[0m",
                       u.prompt_tokens, u.completion_tokens);
            }
        }
        AgentEvent::Done { .. } => {
            println!();
        }
        AgentEvent::Retrying { reason, attempt, message } => {
            // Yellow status line so the user knows what's happening during retries
            eprintln!("\x1b[33m[retrying] {message} (attempt {attempt}, reason: {reason})\x1b[0m");
        }
        AgentEvent::Error { message } => {
            // Multi-line friendly error -- each line indented and red
            eprintln!();
            eprintln!("\x1b[31m[error]\x1b[0m");
            for line in message.lines() {
                eprintln!("  \x1b[31m{line}\x1b[0m");
            }
            eprintln!();
        }
    }
}

// ── Guardrail prompt ────────────────────────────────────────────────────────

/// Print a guardrail warning and prompt the user Y/n.
/// Returns `true` if the user approves.
fn guardrail_prompt(cmd: &str, reason: &str) -> bool {
    use std::io::{Write, BufRead};
    eprintln!("\n\x1b[33m[guardrail] Potentially dangerous command detected ({reason}):\x1b[0m");
    eprintln!("  {cmd}");
    eprint!("  Run anyway? [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let stdin = std::io::stdin();
    let _ = stdin.lock().read_line(&mut line);
    let answer = line.trim().to_lowercase();
    answer == "y" || answer == "yes"
}

// ── System prompt ──────────────────────────────────────────────────────────

async fn build_system_prompt(
    cfg: &Config,
    memory_block: Option<String>,
    skills_block: Option<String>,
) -> String {
    let mut prompt = format!(
        "You are Helios, a helpful AI assistant with access to tools.\n\
         Be concise and direct. When you use tools, briefly explain what you are doing.\n\n\
         Date: {}\nOS: {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        std::env::consts::OS,
    );

    if let Some(mem) = memory_block {
        if !mem.is_empty() { prompt.push_str(&mem); }
    }
    if let Some(skills) = skills_block {
        if !skills.is_empty() { prompt.push_str(&skills); }
    }

    // Remind the agent about skill writing if skills module is on
    if cfg.modules.skills {
        prompt.push_str(
            "\n\nAfter completing a non-trivial task, use the `skill_write` tool \
             to record what you learned as a reusable skill."
        );
    }

    prompt
}

// ── Main ───────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs → stderr so stdout is clean for scripting / one-shot capture
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_env("HELIOS_LOG")
                .add_directive("helios=info".parse().unwrap())
        )
        .with_target(false)
        .compact()
        .init();

    let args    = parse_args();
    let mut cfg = Config::load();

    // ── helios install ────────────────────────────────────────────────────
    if args.install {
        return run_install(&mut cfg).await;
    }

    // ── helios cron <subcommand> ──────────────────────────────────────────
    if let Some(ref cron_args) = args.cron {
        let db_path = helios_home().join("state.db");
        std::fs::create_dir_all(db_path.parent().unwrap())?;
        let store = Arc::new(SessionStore::open(&db_path)?);
        return run_cron_command(cron_args, &store);
    }

    // ── helios plugins <subcommand> / helios install --plugin <name> ───────
    if let Some(ref plugin_args) = args.plugins {
        return run_plugins_command(plugin_args).await;
    }

    // ── Provider ──────────────────────────────────────────────────────────
    let provider_name = {
        let from_arg = args.provider.as_deref().unwrap_or("").to_lowercase();
        let from_env = cfg.effective_provider();
        if !from_arg.is_empty() { from_arg }
        else if !from_env.is_empty() { from_env }
        else { detect_provider(&cfg) }
    };

    let cfg_model = cfg.effective_model();
    let model = args.model.as_deref()
        .or_else(|| if cfg_model.is_empty() { None } else { Some(cfg_model.as_str()) })
        .unwrap_or_else(|| default_model(&provider_name))
        .to_owned();

    let provider = build_provider(
        &provider_name,
        &model,
        cfg.effective_api_key(),
        cfg.effective_base_url(),
    ).await?;

    info!("provider={} model={}", provider_name, model);

    // ── Tool router ───────────────────────────────────────────────────────
    let mut tools = ToolRouter::new();

    // Built-in tools (always registered if tools module is on)
    if cfg.modules.tools {
        let proc_registry = ProcessRegistry::new();
        tools.register(TerminalTool     { registry: proc_registry.clone() });
        tools.register(ListProcessesTool { registry: proc_registry.clone() });
        tools.register(KillProcessTool  { registry: proc_registry });
        tools.register(ReadFileTool::default());
        tools.register(WriteFileTool::default());
        tools.register(ListFilesTool::default());
        tools.register(DeleteFileTool::default());
        tools.register(MoveFileTool::default());
        tools.register(MakeDirTool::default());
        tools.register(GlobTool::default());
        tools.register(WebSearchTool::default());
        tools.register(WebFetchTool::default());
    }

    // MCP / subprocess plugin tools
    if cfg.modules.mcp {
        let plugin_dir = if cfg.plugin_dir.is_empty() {
            helios_home().join("tools")
        } else {
            PathBuf::from(&cfg.plugin_dir)
        };
        if plugin_dir.exists() {
            let plugins = discover_subprocess_tools(&plugin_dir).await;
            info!("discovered {} MCP plugin tools", plugins.len());
            for p in plugins { tools.register_boxed(Box::new(p)); }
        }
    }

    // skills tool: skill_write
    if cfg.modules.skills {
        tools.register(SkillWriteToolWrapper);
    }

    // ── Memory ────────────────────────────────────────────────────────────
    // Build the backend once, share it between the system-prompt block
    // (read at startup) and the runtime tools (write/search during session).
    let memory_block = if cfg.modules.memory {
        let mem = helios_memory::build(&cfg);
        let block = mem.system_prompt_block().await;
        // Register the four memory tools sharing the same Arc backend
        tools.register_boxed(Box::new(helios_memory::MemoryStoreTool  { mem: mem.clone() }));
        tools.register_boxed(Box::new(helios_memory::MemoryRecallTool { mem: mem.clone() }));
        tools.register_boxed(Box::new(helios_memory::MemorySearchTool { mem: mem.clone() }));
        tools.register_boxed(Box::new(helios_memory::MemoryDeleteTool { mem: mem.clone() }));
        Some(block)
    } else {
        None
    };

    // ── Skills ────────────────────────────────────────────────────────────
    let skills_block = if cfg.modules.skills {
        let loader = helios_skills::SkillLoader::new(
            if cfg.skills_dir.is_empty() { None } else { Some(&cfg.skills_dir) }
        );
        Some(loader.system_prompt_block().await)
    } else {
        None
    };

    // ── Session store ─────────────────────────────────────────────────────
    let db_path = helios_home().join("state.db");
    std::fs::create_dir_all(db_path.parent().unwrap())?;
    let store = Arc::new(SessionStore::open(&db_path)?);

    // Register session_search tool now that we have the store
    if cfg.modules.tools {
        tools.register_boxed(Box::new(SessionSearchTool { store: store.clone() }));

        // Apply per-tool output limits
        for limit in TOOL_OUTPUT_LIMITS {
            tools.set_output_limit(limit.tool_name, limit.max_bytes);
        }
    }
    // ── --list ────────────────────────────────────────────────────────────
    if args.list {
        let sessions = store.list_sessions(20)?;
        if sessions.is_empty() {
            println!("No sessions yet.");
        } else {
            println!("{:<38}  {:<22}  {}", "ID", "Model", "Title");
            println!("{}", "-".repeat(80));
            for s in sessions {
                println!("{:<38}  {:<22}  {}",
                    &s.id[..36.min(s.id.len())],
                    &s.model[..22.min(s.model.len())],
                    s.title.as_deref().unwrap_or("(untitled)"));
            }
        }
        return Ok(());
    }

    // ── Agent ─────────────────────────────────────────────────────────────
    let system_prompt = build_system_prompt(&cfg, memory_block, skills_block).await;

    // Build compression config from helios-config
    let compression_cfg = CompressionConfig {
        enabled:        cfg.compression.enabled,
        threshold_pct:  cfg.compression.threshold_pct,
        anchor_first:   cfg.compression.anchor_first,
        anchor_last:    cfg.compression.anchor_last,
        context_window: cfg.compression.context_window,
        model:          cfg.compression.model.clone(),
    };

    // Build recovery config from helios-config
    let recovery_cfg = RecoveryConfig {
        max_retries:       cfg.retry.max_retries,
        retry_base_ms:     cfg.retry.retry_base_ms,
        max_nudge_retries: cfg.retry.max_nudge_retries,
        fallback_model:    cfg.retry.fallback_model.clone(),
    };

    let loop_cfg = LoopConfig {
        model:           model.clone(),
        max_iterations:  cfg.max_iterations,
        max_tokens:      cfg.max_tokens,
        temperature:     None,
        compression:     compression_cfg.clone(),
        recovery:        recovery_cfg,
        iteration_grace: true,
    };

    // delegate_task: lets the agent spawn a focused child agent.
    // Registered here (after loop_cfg) so the child inherits the same config.
    if cfg.modules.tools {
        let budget = IterationBudget::new(cfg.max_iterations);
        tools.register_boxed(Box::new(DelegateTaskTool {
            provider: provider.clone(),
            store:    store.clone(),
            config:   loop_cfg.clone(),
            budget,
            tools:    tools.clone_router(), // child inherits parent's tools
        }));
    }

    // ── Cron scheduler (background tokio task) ─────────────────────────────
    if cfg.modules.cron {
        let cron_system_prompt = build_system_prompt(&cfg, None, None).await;
        let cron_scheduler = helios_cron::CronScheduler {
            store:         store.clone(),
            provider:      provider.clone(),
            tools:         tools.clone_router(),
            config:        loop_cfg.clone(),
            system_prompt: cron_system_prompt,
        };
        tokio::spawn(async move {
            cron_scheduler.run().await;
        });
        info!("cron scheduler started");
    }

    // ── Telegram gateway ───────────────────────────────────────────────────
    if let Some(ref platform) = args.gateway {
        match platform.as_str() {
            "telegram" => {
                let token = std::env::var("TELEGRAM_BOT_TOKEN")
                    .context("TELEGRAM_BOT_TOKEN env var not set")?;
                let gw_system_prompt = build_system_prompt(&cfg, None, None).await;
                let gw_compressor_model = if compression_cfg.model.is_empty() {
                    model.clone()
                } else {
                    compression_cfg.model.clone()
                };
                let gw_compressor: Arc<dyn helios_core::Compressor> = Arc::new(
                    SummarizingCompressor::new(provider.clone(), gw_compressor_model)
                );
                let adapter = helios_gateway::TelegramAdapter {
                    token,
                    store:         store.clone(),
                    provider:      provider.clone(),
                    tools:         tools.clone_router(),
                    config:        loop_cfg.clone(),
                    system_prompt: gw_system_prompt,
                    compressor:    Some(gw_compressor),
                };
                use helios_gateway::Platform;
                eprintln!("\x1b[36m[helios] Starting Telegram gateway...\x1b[0m");
                return adapter.run().await;
            }
            other => {
                eprintln!("\x1b[31m[helios] Unknown gateway platform: {other}\x1b[0m");
                eprintln!("  Supported: telegram");
                return Ok(());
            }
        }
    }

    // Build the summarizing compressor (uses same provider, potentially cheaper model)
    let compressor_model = if compression_cfg.model.is_empty() {
        model.clone()
    } else {
        compression_cfg.model.clone()
    };
    let compressor = Arc::new(SummarizingCompressor::new(
        provider.clone(),
        compressor_model,
    ));

    let mut agent = Agent::new(provider, tools, store.clone(), loop_cfg)
        .with_compressor(compressor as Arc<dyn helios_core::Compressor>);

    // Build guardrail checker — map config policy to tools policy
    let is_interactive = args.oneshot.is_none();
    let guardrail_policy = match cfg.guardrails.policy {
        helios_config::GuardrailPolicy::Auto            => GuardrailPolicy::Auto,
        helios_config::GuardrailPolicy::AskOnDangerous  => GuardrailPolicy::AskOnDangerous,
        helios_config::GuardrailPolicy::AskAlways       => GuardrailPolicy::AskAlways,
        helios_config::GuardrailPolicy::DenyAll         => GuardrailPolicy::DenyAll,
    };
    let guardrail = GuardrailChecker::new(
        guardrail_policy,
        is_interactive,
        args.yolo,
    );
    let agent_interrupt = agent.interrupt.clone();

    // ── Session ────────────────────────────────────────────────────────────
    // P2a: Upsert system prompt for content-addressed dedup + cache-stable resume
    let prompt_hash = store.upsert_system_prompt(&system_prompt)?;

    let mut session = if let Some(sid) = &args.resume {
        let row = store.get_session(sid)?
            .with_context(|| format!("session not found: {sid}"))?;
        let messages = store.load_messages(sid)?;
        // On resume: try to load the exact original bytes for byte-stable cache hit
        let resume_prompt = row.system_prompt_hash
            .as_deref()
            .and_then(|h| store.load_system_prompt(h).ok().flatten())
            .or(row.system_prompt)
            .unwrap_or_else(|| system_prompt.clone());
        eprintln!("Resuming session {} ({} messages)", sid, messages.len());
        Session {
            id:            sid.clone(),
            messages,
            system_prompt: resume_prompt,
            input_tokens:  row.input_tokens as u64,
            output_tokens: row.output_tokens as u64,
        }
    } else {
        let s = Session::new(system_prompt, &agent.config.model);
        // Attach prompt hash once session is created (happens lazily in first agent.run)
        let _ = store.set_session_prompt_hash(&s.id, &prompt_hash); // may fail before session exists — ok
        s
    };

    // ── One-shot ───────────────────────────────────────────────────────────
    if let Some(input) = args.oneshot {
        agent.run(&mut session, &input, &mut |e| {
            if let AgentEvent::ToolStart { ref name, ref args } = e {
                let decision = guardrail.check(name, args, &mut |cmd, reason| {
                    guardrail_prompt(cmd, reason)
                });
                if let GuardrailDecision::Block(msg) = decision {
                    eprintln!("\x1b[31m[guardrail] blocked: {msg}\x1b[0m");
                    agent_interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
                    return;
                }
            }
            print_event(&e);
        }).await?;
        println!();
        maybe_run_background(&cfg, &session, agent.provider.clone(), &model).await;
        return Ok(());
    }

    // ── Interactive REPL ───────────────────────────────────────────────────
    // Count active skills for the banner
    let skill_count = if cfg.modules.skills {
        let loader = helios_skills::SkillLoader::new(
            if cfg.skills_dir.is_empty() { None } else { Some(&cfg.skills_dir) }
        );
        loader.load_active().await.len()
    } else {
        0
    };

    print_banner(
        &agent.config.model,
        &provider_name,
        &session.id,
        agent.tools.tool_count(),
        skill_count,
        &cfg.modules,
    );
    eprintln!("\x1b[2mType your message. /help for commands. /exit to quit.\x1b[0m\n");

    let mut rl = DefaultEditor::new()?;
    loop {
        match rl.readline("you> ") {
            Ok(line) => {
                let input = line.trim().to_owned();
                if input.is_empty() { continue; }

                // ── Slash commands ────────────────────────────────────────
                if input.starts_with('/') {
                    let handled = handle_slash(
                        &input, &mut cfg, &store, &session,
                        &agent, &provider_name,
                    ).await;
                    if handled == SlashResult::Exit { break; }
                    if handled != SlashResult::NotACommand { continue; }
                }

                let _ = rl.add_history_entry(&input);
                println!();
                agent.run(&mut session, &input, &mut |e| {
                    if let AgentEvent::ToolStart { ref name, ref args } = e {
                        let decision = guardrail.check(name, args, &mut |cmd, reason| {
                            guardrail_prompt(cmd, reason)
                        });
                        if let GuardrailDecision::Block(msg) = decision {
                            eprintln!("\x1b[31m[guardrail] blocked: {msg}\x1b[0m");
                            agent_interrupt.store(true, std::sync::atomic::Ordering::Relaxed);
                            return;
                        }
                    }
                    print_event(&e);
                }).await?;
                println!();
            }
            Err(rustyline::error::ReadlineError::Interrupted) |
            Err(rustyline::error::ReadlineError::Eof) => break,
            Err(e) => { warn!("readline: {e}"); break; }
        }
    }

    eprintln!("\nSession: {}", session.id);
    eprintln!("Tokens:  in={} out={}", session.input_tokens, session.output_tokens);

    maybe_run_background(&cfg, &session, agent.provider.clone(), &model).await;
    Ok(())
}

// ── Post-session background tasks ───────────────────────────────────────────

async fn maybe_run_background(
    cfg:      &Config,
    session:  &Session,
    provider: Arc<dyn helios_core::Provider>,
    model:    &str,
) {
    if !cfg.modules.skills { return; }

    // Curator: manage stale/archived skills lifecycle
    let curator_task = tokio::spawn(async {
        helios_skills::Curator::default().run().await;
    });

    // Background review: generate new skills from this session
    let messages: Vec<(String, String)> = session.messages.iter()
        .filter(|m| !m.ephemeral)
        .map(|m| {
            let role = match m.role {
                helios_core::Role::User      => "User".into(),
                helios_core::Role::Assistant => "Assistant".into(),
                helios_core::Role::Tool      => "Tool".into(),
                helios_core::Role::System    => "System".into(),
            };
            (role, m.content.as_text().to_owned())
        })
        .collect();

    // Use a cheaper model for review if configured, else same model
    let review_model = if cfg.compression.model.is_empty() {
        model.to_owned()
    } else {
        cfg.compression.model.clone()
    };

    let reviewer = helios_skills::BackgroundReviewer {
        messages,
        provider,
        model: review_model,
    };

    let review_task = tokio::spawn(async move {
        reviewer.run().await;
    });

    // Wait for BOTH tasks — the reviewer makes an API call so it can take a few seconds.
    // This is acceptable on process exit; the REPL already returned to the user.
    let _ = curator_task.await;
    let _ = review_task.await;
}

// ── Slash commands ──────────────────────────────────────────────────────────

#[derive(PartialEq)]
enum SlashResult {
    /// Command handled, continue the REPL loop
    Handled,
    /// User typed /exit or /quit
    Exit,
    /// Not a recognised slash command — pass to agent
    NotACommand,
}

async fn handle_slash(
    input:         &str,
    cfg:           &mut Config,
    store:         &helios_core::SessionStore,
    session:       &Session,
    agent:         &Agent,
    provider_name: &str,
) -> SlashResult {
    // Split into command + args
    let mut parts = input.splitn(2, ' ');
    let cmd  = parts.next().unwrap_or("").to_lowercase();
    let args = parts.next().unwrap_or("").trim();

    let b  = "\x1b[1m";
    let d  = "\x1b[2m";
    let r  = "\x1b[0m";
    let cy = "\x1b[96m";
    let yw = "\x1b[93m";
    let gr = "\x1b[92m";
    let rd = "\x1b[91m";
    let mg = "\x1b[95m";

    match cmd.as_str() {

        // ── Session ───────────────────────────────────────────────────────

        "/exit" | "/quit" | "/q" => return SlashResult::Exit,

        "/sessions" | "/history" => {
            let sessions = store.list_sessions(20).unwrap_or_default();
            if sessions.is_empty() {
                eprintln!("  {d}No sessions yet.{r}");
            } else {
                eprintln!("\n  {b}Recent sessions{r}");
                eprintln!("  {d}{}{r}", "-".repeat(74));
                for s in &sessions {
                    let title = s.title.as_deref().unwrap_or("(untitled)");
                    let id    = &s.id[..s.id.len().min(36)];
                    let model = &s.model[..s.model.len().min(26)];
                    eprintln!("  {cy}{id}{r}  {d}{model:26}{r}  {title}");
                }
                eprintln!("\n  {d}helios --resume <id>  to continue a session{r}");
            }
        }

        "/status" => {
            eprintln!("\n  {b}Session status{r}");
            eprintln!("  {d}{}{r}", "-".repeat(50));
            eprintln!("  {b}session {r} {cy}{}{r}", session.id);
            eprintln!("  {b}model   {r} {yw}{}{r}", agent.config.model);
            eprintln!("  {b}provider{r} {yw}{provider_name}{r}");
            eprintln!("  {b}messages{r} {}", session.messages.len());
            eprintln!("  {b}tokens  {r} in={} out={}", session.input_tokens, session.output_tokens);
            eprintln!("  {b}tools   {r} {} registered", agent.tools.tool_count());
            let iter = agent.config.max_iterations;
            let ctx  = agent.config.compression.context_window;
            eprintln!("  {b}limits  {r} max_iterations={iter}  context_window={ctx}");
        }

        "/clear" => {
            // Clear terminal screen
            eprint!("\x1b[2J\x1b[H");
        }

        "/compact" | "/compress" => {
            eprintln!("  {yw}Context compression runs automatically when the session approaches {:.0}% of the {}-token context window.{r}",
                agent.config.compression.threshold_pct * 100.0,
                agent.config.compression.context_window);
            eprintln!("  {d}Current message count: {}  Estimated tokens: ~{}{r}",
                session.messages.len(),
                helios_core::TokenEstimator::estimate(&session.system_prompt, &session.messages));
        }

        "/new" => {
            eprintln!("  {yw}Start a new terminal session to get a fresh conversation.{r}");
            eprintln!("  {d}Your current session ({}) is saved and resumable.{r}", &session.id[..16]);
        }

        "/branch" => {
            // /branch [N] [title] — branch current session from message N (default: all messages)
            let parts: Vec<&str> = args.splitn(2, ' ').collect();
            let n: usize = parts.first()
                .and_then(|s| s.parse().ok())
                .unwrap_or(session.messages.len());
            let branch_title = parts.get(1).copied();

            match store.branch_session(&session.id, n, branch_title) {
                Ok(new_id) => {
                    eprintln!("  {gr}Branched session created: {cy}{new_id}{r}");
                    eprintln!("  {d}helios --resume {new_id}  to continue the branch{r}");
                }
                Err(e) => eprintln!("  {rd}Branch failed: {e}{r}"),
            }
        }

        // ── Tools ─────────────────────────────────────────────────────────

        "/tools" => {
            eprintln!("\n  {b}Registered tools{r}  ({yw}{}{r} total)\n", agent.tools.tool_count());
            let schemas = agent.tools.api_schemas().await;
            // Group by toolset
            let mut by_set: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
            for s in &schemas {
                // toolset is not in the schema wire format, use name prefix heuristic
                let name = s["function"]["name"].as_str().unwrap_or("?");
                let desc = s["function"]["description"].as_str().unwrap_or("");
                let short_desc = if desc.len() > 60 { &desc[..60] } else { desc };
                by_set.entry("tools".into()).or_default()
                    .push(format!("  {gr}{name:20}{r}  {d}{short_desc}{r}"));
            }
            for line in by_set.values().flatten() {
                eprintln!("{line}");
            }
            if !cfg.modules.mcp {
                eprintln!("\n  {d}MCP plugins disabled. Run /install to enable ~/.helios/tools/ discovery.{r}");
            }
        }

        "/tool" => {
            // /tool <name> — show schema for a specific tool
            if args.is_empty() {
                eprintln!("  Usage: /tool <name>");
            } else {
                let schemas = agent.tools.api_schemas().await;
                let found = schemas.iter().find(|s| {
                    s["function"]["name"].as_str().unwrap_or("") == args
                });
                match found {
                    Some(s) => {
                        let params = serde_json::to_string_pretty(&s["function"]["parameters"])
                            .unwrap_or_default();
                        eprintln!("\n  {b}{}{r}", args);
                        eprintln!("  {}", s["function"]["description"].as_str().unwrap_or(""));
                        eprintln!("\n{params}");
                    }
                    None => eprintln!("  {rd}Tool '{args}' not found.{r}"),
                }
            }
        }

        // ── Model / Provider ──────────────────────────────────────────────

        "/model" => {
            if args.is_empty() {
                // Show current + options
                eprintln!("\n  {b}Current model{r}  {yw}{}{r}", agent.config.model);
                eprintln!("  {b}Provider     {r}  {yw}{provider_name}{r}\n");
                eprintln!("  {b}Change with:{r}");
                eprintln!("  {d}  Restart helios with -m <model> -p <provider>{r}");
                eprintln!("  {d}  Or set in ~/.helios/config.toml{r}\n");
                eprintln!("  {b}Provider defaults:{r}");
                eprintln!("  {d}  anthropic    claude-opus-4-5{r}");
                eprintln!("  {d}  openai       gpt-4o{r}");
                eprintln!("  {d}  bedrock      us.anthropic.claude-haiku-4-5-20251001-v1:0{r}");
                eprintln!("  {d}  gemini       gemini-2.5-flash{r}");
                eprintln!("  {d}  groq         llama-3.3-70b-versatile{r}");
                eprintln!("  {d}  ollama       llama3.2{r}");
            } else {
                eprintln!("  {yw}Model switching mid-session is not yet supported.{r}");
                eprintln!("  {d}Restart with: helios -m {args}{r}");
            }
        }

        "/provider" => {
            eprintln!("\n  {b}Active provider{r}  {yw}{provider_name}{r}");
            eprintln!("  {b}Active model   {r}  {yw}{}{r}\n", agent.config.model);
            eprintln!("  {d}Restart with: helios -p <provider>{r}");
        }

        // ── Skills ────────────────────────────────────────────────────────

        "/skills" => {
            if !cfg.modules.skills {
                eprintln!("  {yw}Skills module is disabled. Run /install to enable it.{r}");
            } else {
                let skills_dir = helios_config::helios_home().join("skills");
                if !skills_dir.exists() {
                    eprintln!("  {d}No skills directory yet (~/.helios/skills/).{r}");
                    eprintln!("  {d}Skills are created automatically after sessions.{r}");
                } else {
                    let loader = helios_skills::SkillLoader::new(
                        if cfg.skills_dir.is_empty() { None } else { Some(&cfg.skills_dir) }
                    );
                    let skills = loader.load_active().await;
                    if skills.is_empty() {
                        eprintln!("  {d}No active skills yet.{r}");
                    } else {
                        eprintln!("\n  {b}Active skills{r}  ({mg}{}{r} loaded)\n", skills.len());
                        for s in &skills {
                            let tags = if s.meta.tags.is_empty() {
                                String::new()
                            } else {
                                format!("  {d}[{}]{r}", s.meta.tags.join(", "))
                            };
                            eprintln!("  {gr}{:28}{r}  {}{tags}",
                                s.meta.name,
                                &s.meta.description[..s.meta.description.len().min(45)]);
                        }
                    }
                }
                if args == "archive" || args == "archived" {
                    let archive = helios_config::helios_home().join("skills").join(".archive");
                    if archive.exists() {
                        let count = std::fs::read_dir(&archive).map(|r| r.count()).unwrap_or(0);
                        eprintln!("\n  {d}{} skills archived in ~/.helios/skills/.archive/{r}", count);
                    }
                }
            }
        }

        "/skill" => {
            // /skill <name> — show full content of a specific skill
            if !cfg.modules.skills || args.is_empty() {
                eprintln!("  Usage: /skill <name>");
            } else {
                let loader = helios_skills::SkillLoader::new(
                    if cfg.skills_dir.is_empty() { None } else { Some(&cfg.skills_dir) }
                );
                match loader.get_skill(args).await {
                    Some(skill) => {
                        eprintln!("\n  {b}{}{r}  v{}", skill.meta.name, skill.meta.version);
                        eprintln!("  {d}{}{r}", skill.meta.description);
                        if !skill.meta.tags.is_empty() {
                            eprintln!("  {d}tags: {}{r}", skill.meta.tags.join(", "));
                        }
                        eprintln!("\n{}", skill.body);
                    }
                    None => eprintln!("  {rd}Skill '{args}' not found.{r}"),
                }
            }
        }

        "/learn" => {
            eprintln!("  {yw}To create a skill, describe what you want to learn and ask helios to write a skill for it.{r}");
            eprintln!("  {d}Example: 'Write a skill for how to set up a Rust project from scratch'{r}");
            eprintln!("  {d}Or skills are created automatically after non-trivial sessions.{r}");
        }

        "/curator" => {
            if !cfg.modules.skills {
                eprintln!("  {yw}Skills module is disabled. Run /install to enable it.{r}");
            } else {
                eprintln!("  {d}Running curator (stale > 30d, archive > 90d)...{r}");
                helios_skills::Curator::default().run().await;
                eprintln!("  {gr}Curator complete.{r}");
            }
        }

        // ── Memory ────────────────────────────────────────────────────────

        "/memory" => {
            if !cfg.modules.memory {
                eprintln!("  {yw}Memory module is disabled. Run /install to enable it.{r}");
            } else {
                let mem = helios_memory::build(cfg);
                let entries = mem.search(helios_memory::MemoryQuery::all(50)).await
                    .unwrap_or_default();
                if entries.is_empty() {
                    eprintln!("  {d}No memories stored yet.{r}");
                    eprintln!("  {d}Ask helios to 'remember' something, or use memory_store.{r}");
                } else {
                    eprintln!("\n  {b}Stored memories{r}  ({mg}{}{r} entries)\n", entries.len());
                    for e in &entries {
                        let tag_str = e.tag.as_deref().map(|t| format!(" {d}[{t}]{r}")).unwrap_or_default();
                        eprintln!("  {cy}{:30}{r}  {}{tag_str}",
                            &e.key[..e.key.len().min(30)],
                            &e.content[..e.content.len().min(50)]);
                    }
                }
            }
        }

        "/memory-search" | "/ms" => {
            if !cfg.modules.memory || args.is_empty() {
                eprintln!("  Usage: /memory-search <keyword>");
            } else {
                let mem = helios_memory::build(cfg);
                let results = mem.search(helios_memory::MemoryQuery::keyword(args)).await
                    .unwrap_or_default();
                if results.is_empty() {
                    eprintln!("  {d}No memories found for '{args}'.{r}");
                } else {
                    for e in &results {
                        eprintln!("  {cy}{}{r}  {}", e.key, e.content);
                    }
                }
            }
        }

        // ── Config / modules ──────────────────────────────────────────────

        "/config" => {
            eprintln!("\n  {b}Configuration{r}  {d}(~/.helios/config.toml){r}\n");
            eprintln!("  {b}provider       {r} {yw}{}{r}", cfg.effective_provider());
            eprintln!("  {b}model          {r} {yw}{}{r}", agent.config.model);
            eprintln!("  {b}max_iterations {r} {}", cfg.max_iterations);
            eprintln!("  {b}max_tokens     {r} {}", cfg.max_tokens);
            eprintln!("  {b}context_window {r} {}", cfg.compression.context_window);
            eprintln!("  {b}guardrails     {r} {:?}", cfg.guardrails.policy);
            eprintln!("  {b}fallback_model {r} {}", if cfg.retry.fallback_model.is_empty() { "(none)".into() } else { cfg.retry.fallback_model.clone() });
            eprintln!("\n  {b}Modules:{r}");
            let dot = |on: bool| if on { format!("{gr}enabled{r}") } else { format!("{d}disabled{r}") };
            eprintln!("    tools    {}  memory   {}  skills   {}", dot(cfg.modules.tools), dot(cfg.modules.memory), dot(cfg.modules.skills));
            eprintln!("    mcp      {}  cron     {}  gateway  {}", dot(cfg.modules.mcp), dot(cfg.modules.cron), dot(cfg.modules.gateway));
        }

        "/install" => {
            run_install(cfg).await.ok();
            eprintln!("\x1b[33m[helios] Restart required for module changes to take effect.\x1b[0m");
        }

        "/yolo" => {
            eprintln!("  {yw}YOLO mode: pass --yolo on the command line to skip all guardrail confirmations.{r}");
            eprintln!("  {d}Or set [guardrails] policy = \"auto\" in ~/.helios/config.toml{r}");
        }

        // ── Search ────────────────────────────────────────────────────────

        "/search" | "/find" => {
            if args.is_empty() {
                eprintln!("  Usage: /search <keyword>");
            } else {
                let results = store.search_messages(args, 15, None).unwrap_or_default();
                if results.is_empty() {
                    eprintln!("  {d}No results for '{args}'.{r}");
                } else {
                    eprintln!("\n  {b}Search results for '{args}'{r}  ({} matches)\n", results.len());
                    for r2 in &results {
                        let snippet = r2.snippet.replace('\n', " ");
                        let short   = if snippet.len() > 80 { &snippet[..80] } else { &snippet };
                        eprintln!("  {d}{:8}{r}  {cy}{}{r}  {short}",
                            &r2.session_id[..8], r2.role);
                    }
                    eprintln!("\n  {d}helios --resume <session-id> to continue any of these sessions{r}");
                }
            }
        }

        // ── Usage / cost ──────────────────────────────────────────────────

        "/usage" | "/cost" => {
            let usage = store.get_session_usage(&session.id).unwrap_or_default();
            if usage.is_empty() {
                eprintln!("  {d}No usage data for this session yet.{r}");
            } else {
                eprintln!("\n  {b}Token usage — current session{r}\n");
                for row in &usage {
                    eprintln!("  {b}{:30}{r}  in={yw}{:6}{r}  out={yw}{:6}{r}  cache_r={d}{}{r}  est_cost=${yw}{:.4}{r}",
                        &row.model[..row.model.len().min(30)],
                        row.prompt_tokens, row.completion_tokens,
                        row.cache_read_tokens, row.estimated_cost_usd);
                }
                let total_in:  u64 = usage.iter().map(|r| r.prompt_tokens).sum();
                let total_out: u64 = usage.iter().map(|r| r.completion_tokens).sum();
                let total_cost: f64= usage.iter().map(|r| r.estimated_cost_usd).sum();
                eprintln!("\n  {d}total: in={total_in}  out={total_out}  est_cost=${total_cost:.4}{r}");
            }
            eprintln!("\n  {b}Session totals:{r}  in={yw}{}{r}  out={yw}{}{r}",
                session.input_tokens, session.output_tokens);
        }

        // ── Help ──────────────────────────────────────────────────────────

        "/help" => {
            eprintln!("\n  {b}Helios slash commands{r}\n");
            let cmds = [
                ("Session",       vec![
                    ("/exit /quit /q",        "exit helios"),
                    ("/sessions",             "list recent sessions"),
                    ("/status",               "session + model + token info"),
                    ("/clear",                "clear terminal screen"),
                    ("/compact",              "show context window usage"),
                    ("/new",                  "hints to start a fresh session"),
                    ("/branch [N] [title]",   "fork this session from message N"),
                    ("/search <keyword>",     "full-text search past sessions"),
                    ("/usage",                "token + cost breakdown"),
                ]),
                ("Tools",         vec![
                    ("/tools",             "list all registered tools"),
                    ("/tool <name>",       "show schema for a specific tool"),
                    ("/install",           "re-run module installer"),
                    ("/yolo",              "about guardrail bypass"),
                ]),
                ("Model",         vec![
                    ("/model",             "show current model + switch hints"),
                    ("/model <name>",      "hints to switch model"),
                    ("/provider",          "show active provider"),
                    ("/config",            "show full configuration"),
                ]),
                ("Skills",        vec![
                    ("/skills",            "list active skills"),
                    ("/skill <name>",      "show full skill content"),
                    ("/learn",             "hints to create a skill"),
                    ("/curator",           "run the skills curator"),
                ]),
                ("Memory",        vec![
                    ("/memory",            "list all stored memories"),
                    ("/memory-search <q>", "search memories by keyword"),
                ]),
            ];
            for (category, entries) in &cmds {
                eprintln!("  {b}{cy}{category}{r}");
                for (cmd, desc) in entries {
                    eprintln!("    {b}{:28}{r} {d}{desc}{r}", cmd);
                }
                eprintln!();
            }
            eprintln!("  {d}CLI flags: helios -m <model> -p <provider> --resume <id> --list --yolo{r}\n");
        }

        _ => return SlashResult::NotACommand,
    }

    SlashResult::Handled
}

#[allow(dead_code)]
fn active_modules_str(m: &ModuleConfig) -> String {
    let mut parts = Vec::new();
    if m.tools   { parts.push("tools"); }
    if m.memory  { parts.push("memory"); }
    if m.skills  { parts.push("skills"); }
    if m.mcp     { parts.push("mcp"); }
    if m.cron    { parts.push("cron"); }
    if m.gateway { parts.push("gateway"); }
    if parts.is_empty() { "none".into() } else { parts.join("+") }
}

// ── Banner ──────────────────────────────────────────────────────────────────

fn print_banner(
    model:       &str,
    provider:    &str,
    session_id:  &str,
    tool_count:  usize,
    skill_count: usize,
    modules:     &ModuleConfig,
) {
    // ANSI colour helpers
    let b  = "\x1b[1m";           // bold
    let d  = "\x1b[2m";           // dim
    let r  = "\x1b[0m";           // reset
    let cy = "\x1b[96m";          // cyan
    let yw = "\x1b[93m";          // yellow
    let gr = "\x1b[92m";          // green
    let mg = "\x1b[95m";          // magenta
    let bl = "\x1b[94m";          // blue

    // ── ASCII logo (small, tight) ─────────────────────────────────────────
    // Generated from "HELIOS" in a compact block font
    let logo = format!(
        "{cy}{b}\
 ██╗  ██╗███████╗██╗     ██╗ ██████╗ ███████╗\n\
 ██║  ██║██╔════╝██║     ██║██╔═══██╗██╔════╝\n\
 ███████║█████╗  ██║     ██║██║   ██║███████╗\n\
 ██╔══██║██╔══╝  ██║     ██║██║   ██║╚════██║\n\
 ██║  ██║███████╗███████╗██║╚██████╔╝███████║\n\
 ╚═╝  ╚═╝╚══════╝╚══════╝╚═╝ ╚═════╝ ╚══════╝{r}",
    );

    // ── Info panel (right of logo) ────────────────────────────────────────
    let short_session = &session_id[..session_id.len().min(16)];

    // Module flags as coloured dots
    let dot = |on: bool, name: &str| -> String {
        if on {
            format!("{gr}*{r} {name}")
        } else {
            format!("{d}.  {name}{r}")
        }
    };

    // Active tools panel
    let mut tool_lines = vec![
        format!("{b}Tools{r}  {yw}{tool_count}{r} registered"),
    ];
    if modules.memory  { tool_lines.push(format!("  {gr}+{r} memory (store/recall/search)")); }
    if modules.skills  { tool_lines.push(format!("  {gr}+{r} skills ({skill_count} loaded)")); }
    if modules.mcp     { tool_lines.push(format!("  {gr}+{r} mcp plugins")); }

    eprintln!();
    eprintln!("{}", logo);
    eprintln!();

    // ── Box ───────────────────────────────────────────────────────────────
    let w = 72usize;
    let top    = format!("{d}{}{r}", "-".repeat(w));
    let bottom = format!("{d}{}{r}", "-".repeat(w));

    // Helper: pad a line to width w inside the box
    let row = |left: &str, right: &str| {
        // strip ANSI for length calculation
        let ansi_re = |s: &str| {
            let mut out = String::new();
            let mut in_esc = false;
            for c in s.chars() {
                if c == '\x1b' { in_esc = true; continue; }
                if in_esc { if c == 'm' { in_esc = false; } continue; }
                out.push(c);
            }
            out
        };
        let l_vis = ansi_re(left).len();
        let r_vis = ansi_re(right).len();
        let gap = w.saturating_sub(l_vis + r_vis + 4);
        format!("  {left}{}{right}  ", " ".repeat(gap))
    };

    eprintln!("{top}");
    eprintln!("{}", row(
        &format!("{b}{cy}model{r}   {bl}{model}{r}"),
        &format!("{d}session {short_session}...{r}"),
    ));
    eprintln!("{}", row(
        &format!("{b}{cy}provider{r} {yw}{provider}{r}"),
        &format!("{d}~/.helios/state.db{r}"),
    ));
    eprintln!("{d}{}{r}", "-".repeat(w));

    // Module status row
    let mods = format!(
        "  {}   {}   {}   {}   {}   {}",
        dot(modules.tools,   "tools  "),
        dot(modules.memory,  "memory "),
        dot(modules.skills,  "skills "),
        dot(modules.mcp,     "mcp    "),
        dot(modules.cron,    "cron   "),
        dot(modules.gateway, "gateway"),
    );
    eprintln!("{mods}");
    eprintln!("{d}{}{r}", "-".repeat(w));

    // Tools + skills summary
    eprintln!("  {b}{yw}{tool_count}{r} tools registered{d}  |  {r}{b}{mg}{skill_count}{r} skills loaded{d}  |  {r}{d}/help for commands{r}");
    eprintln!("{bottom}");
    eprintln!();
}

// ── skill_write tool wrapper ────────────────────────────────────────────────

/// Thin wrapper so `skill_write` appears as a proper Tool in the router.
struct SkillWriteToolWrapper;

#[async_trait::async_trait]
impl helios_core::Tool for SkillWriteToolWrapper {
    fn name(&self) -> &str { "skill_write" }
    fn toolset(&self) -> &str { "skills" }

    fn schema(&self) -> helios_core::ToolSchema {
        // Extract the inner function schema from the full API value
        let v = helios_skills::SkillWriteTool::schema_json();
        helios_core::ToolSchema {
            name:        "skill_write".into(),
            description: v["function"]["description"].as_str()
                .unwrap_or("Write a SKILL.md file").to_owned(),
            parameters:  v["function"]["parameters"].clone(),
        }
    }

    async fn run(&self, args: serde_json::Value) -> anyhow::Result<String> {
        helios_skills::SkillWriteTool::run(&args).await
    }
}

// ── Cron subcommand handler ─────────────────────────────────────────────────

/// Handle `helios cron <subcommand> [args...]`.
fn run_cron_command(args: &[String], store: &helios_core::SessionStore) -> anyhow::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("help");
    match sub {
        "add" => {
            // helios cron add "<schedule>" "<prompt>" [model]
            if args.len() < 3 {
                println!("Usage: helios cron add \"<schedule>\" \"<prompt>\" [model]");
                println!("  Example: helios cron add \"0 8 * * *\" \"Summarise my tasks\"");
                return Ok(());
            }
            let schedule = &args[1];
            let prompt   = &args[2];
            let model    = args.get(3).cloned().unwrap_or_default();
            let id       = uuid::Uuid::new_v4().to_string();

            // Validate schedule + compute first next_run
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            let next_run = helios_cron::next_run_after(schedule, now)
                .ok_or_else(|| anyhow::anyhow!("Invalid cron schedule: {schedule}"))?;

            store.cron_add(&id, schedule, prompt, &model, next_run)?;
            println!("Cron job added: {id}");
            println!("  Schedule: {schedule}");
            println!("  Prompt:   {prompt}");
        }
        "list" | "ls" => {
            let jobs = store.cron_list()?;
            if jobs.is_empty() {
                println!("No cron jobs. Add one with: helios cron add \"<schedule>\" \"<prompt>\"");
            } else {
                println!("{:<38}  {:<14}  {}", "ID", "Schedule", "Prompt");
                println!("{}", "-".repeat(80));
                for j in &jobs {
                    let prompt_short = if j.prompt.len() > 35 {
                        format!("{}...", &j.prompt[..35])
                    } else {
                        j.prompt.clone()
                    };
                    let enabled = if j.enabled { "" } else { " [disabled]" };
                    println!("{:<38}  {:<14}  {}{enabled}",
                        &j.id[..j.id.len().min(36)], j.schedule, prompt_short);
                }
            }
        }
        "remove" | "rm" | "delete" => {
            let id = args.get(1)
                .ok_or_else(|| anyhow::anyhow!("Usage: helios cron remove <id>"))?;
            store.cron_remove(id)?;
            println!("Cron job removed: {id}");
        }
        "help" | _ => {
            println!("helios cron — scheduled task runner\n");
            println!("  helios cron add \"<schedule>\" \"<prompt>\" [model]");
            println!("  helios cron list");
            println!("  helios cron remove <id>\n");
            println!("  Schedule format: minute hour day month weekday (5-field cron)");
            println!("  Examples:");
            println!("    helios cron add \"0 8 * * *\"  \"Summarise my tasks for today\"");
            println!("    helios cron add \"*/30 * * * *\" \"Check service health\"");
        }
    }
    Ok(())
}

// ── Plugin subcommand handler ───────────────────────────────────────────────

/// Handle `helios plugins <subcommand>` and `helios install --plugin <name>`.
async fn run_plugins_command(args: &[String]) -> anyhow::Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");

    match sub {
        "list" | "ls" => {
            let registry = PluginRegistry::new();
            let installed = registry.list_installed();
            let installed_names: std::collections::HashSet<&str> =
                installed.iter().map(|p| p.manifest.name.as_str()).collect();

            println!("\n\x1b[1mAvailable plugins\x1b[0m\n");
            println!("  {:<20}  {:<12}  {:<10}  {}",
                "Name", "Type", "Status", "Description");
            println!("  {}", "-".repeat(72));

            for entry in BUILTIN_CATALOG {
                let status = if installed_names.contains(entry.name) {
                    "\x1b[32minstalled\x1b[0m"
                } else {
                    "\x1b[2mavailable\x1b[0m"
                };
                let type_str = format!("{:?}", entry.plugin_type).to_lowercase();
                println!("  \x1b[96m{:<20}\x1b[0m  {:<12}  {:<10}  {}",
                    entry.name, type_str, status,
                    &entry.description[..entry.description.len().min(50)]);
            }

            if !installed.is_empty() {
                println!("\n\x1b[1mInstalled plugins\x1b[0m  ({} total)\n", installed.len());
                for p in &installed {
                    println!("  \x1b[92m{:<22}\x1b[0m  v{}  — {}",
                        p.manifest.name, p.manifest.version, p.manifest.description);
                }
            }

            println!("\n  \x1b[2mhelios install --plugin <name>  to install\x1b[0m");
            println!("  \x1b[2mhelios plugins remove <name>    to uninstall\x1b[0m\n");
        }

        "install" => {
            let name = args.get(1)
                .ok_or_else(|| anyhow::anyhow!("Usage: helios plugins install <name>"))?;

            println!("\n\x1b[1mInstalling plugin: {name}\x1b[0m");

            let installer = PluginInstaller::new();
            let installed = installer.install(name).await?;

            println!("\x1b[32m  Installed: {} v{}\x1b[0m", installed.manifest.name, installed.manifest.version);
            println!("  Location: {}", installed.install_dir);

            if !installed.manifest.required_env.is_empty() {
                println!("\n  \x1b[33mRequired environment variables:\x1b[0m");
                for env in &installed.manifest.required_env {
                    let val = std::env::var(env).map(|_| "\x1b[32mset\x1b[0m".to_owned())
                        .unwrap_or_else(|_| "\x1b[31mnot set\x1b[0m".to_owned());
                    println!("    {} — {}", env, val);
                }
            }

            if !installed.manifest.post_install.is_empty() {
                println!("\n  \x1b[36mUsage:\x1b[0m  {}", installed.manifest.post_install);
            }
            println!();
        }

        "remove" | "uninstall" | "rm" => {
            let name = args.get(1)
                .ok_or_else(|| anyhow::anyhow!("Usage: helios plugins remove <name>"))?;

            let installer = PluginInstaller::new();
            installer.remove(name)?;
            println!("  Plugin '{name}' removed.");
        }

        "help" | _ => {
            println!("\nhelios plugins — plugin manager\n");
            println!("  helios plugins list                  list available and installed plugins");
            println!("  helios install --plugin <name>       install a plugin");
            println!("  helios plugins remove <name>         remove an installed plugin\n");
            println!("  Available plugin types:");
            println!("    platform  — gateway adapters (telegram, discord, slack, whatsapp)");
            println!("    memory    — memory backends (mem0, ...)");
            println!("    tool      — MCP tool scripts (brave-search, github, ...)");
            println!("    skill     — SKILL.md skill files\n");
        }
    }
    Ok(())
}
