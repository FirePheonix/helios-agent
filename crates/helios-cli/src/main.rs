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
use helios_tools::{
    TerminalTool, ReadFileTool, WriteFileTool, WebSearchTool, SessionSearchTool,
    GuardrailChecker, GuardrailDecision,
};
use helios_mcp::discover_subprocess_tools;

// ── Args ───────────────────────────────────────────────────────────────────

struct Args {
    model:    Option<String>,
    provider: Option<String>,
    resume:   Option<String>,
    oneshot:  Option<String>,
    list:     bool,
    install:  bool,
    yolo:     bool,
}

fn parse_args() -> Args {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut a = Args { model: None, provider: None, resume: None,
                       oneshot: None, list: false, install: false, yolo: false };
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "-m" | "--model"    => { i += 1; a.model    = raw.get(i).cloned(); }
            "-p" | "--provider" => { i += 1; a.provider = raw.get(i).cloned(); }
            "-r" | "--resume"   => { i += 1; a.resume   = raw.get(i).cloned(); }
            "--list" | "-l"     => a.list    = true,
            "install"           => a.install = true,
            "--yolo"            => a.yolo    = true,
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
        _            => "llama3.2",
    }
}

async fn build_provider(
    name: &str,
    api_key: String,
    base_url: String,
) -> anyhow::Result<Arc<dyn helios_core::Provider>> {
    Ok(match name {
        "anthropic" => Arc::new(AnthropicProvider::new(api_key)),
        "bedrock" => {
            let region = if base_url.is_empty() { "us-east-1".into() } else { base_url };
            Arc::new(BedrockProvider::new(region).await?)
        }
        "gemini" => Arc::new(GeminiProvider::new(api_key)),
        "groq"   => Arc::new(OpenAIProvider::new(OpenAIConfig::groq(api_key))),
        "ollama" => {
            let url = if base_url.is_empty() { "http://localhost:11434".into() } else { base_url };
            Arc::new(OpenAIProvider::new(OpenAIConfig::ollama(url)))
        }
        "openrouter" => Arc::new(OpenAIProvider::new(OpenAIConfig::openrouter(api_key))),
        _ => {
            let config = if base_url.is_empty() {
                OpenAIConfig::openai(api_key)
            } else {
                OpenAIConfig::custom(name.to_owned(), base_url, api_key)
            };
            Arc::new(OpenAIProvider::new(config))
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
        ("cron",    "Cron scheduler       (run prompts on a schedule — stub, coming soon)", &mut modules.cron),
        ("gateway", "Platform gateway     (Telegram, Discord, Slack — stub, coming soon)", &mut modules.gateway),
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
    if cfg.modules.cron || cfg.modules.gateway {
        println!("\x1b[33m Note: cron and gateway are stubs -- they save the flag but\x1b[0m");
        println!("\x1b[33m       no runtime code activates yet. Coming in a future release.\x1b[0m");
    }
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
        cfg.effective_api_key(),
        cfg.effective_base_url(),
    ).await?;

    info!("provider={} model={}", provider_name, model);

    // ── Tool router ───────────────────────────────────────────────────────
    let mut tools = ToolRouter::new();

    // Built-in tools (always registered if tools module is on)
    if cfg.modules.tools {
        tools.register(TerminalTool::default());
        tools.register(ReadFileTool::default());
        tools.register(WriteFileTool::default());
        tools.register(WebSearchTool::default());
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
        model:         model.clone(),
        max_iterations: cfg.max_iterations,
        max_tokens:     cfg.max_tokens,
        temperature:    None,
        compression:    compression_cfg.clone(),
        recovery:       recovery_cfg,
    };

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
                match input.as_str() {
                    "/exit" | "/quit" => break,
                    "/help" => {
                        eprintln!("\x1b[1mCommands:\x1b[0m");
                        eprintln!("  /exit /quit     exit helios");
                        eprintln!("  /sessions       list 10 most recent sessions");
                        eprintln!("  /install        re-run the module installer");
                        eprintln!("  /help           show this message");
                        eprintln!("\x1b[1mCLI flags:\x1b[0m");
                        eprintln!("  -m <model>      choose model");
                        eprintln!("  -p <provider>   choose provider");
                        eprintln!("  --resume <id>   resume a past session");
                        eprintln!("  --list          list recent sessions");
                        eprintln!("  --yolo          skip guardrail confirmations");
                        continue;
                    }
                    "/sessions" => {
                        let sessions = store.list_sessions(10)?;
                        for s in sessions {
                            println!("  {} — {}", s.id, s.title.as_deref().unwrap_or("untitled"));
                        }
                        continue;
                    }
                    "/install" => {
                        run_install(&mut cfg).await?;
                        println!("\x1b[33m[helios] Restart required for module changes to take effect.\x1b[0m");
                        continue;
                    }
                    _ => {}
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

// ── Module display ──────────────────────────────────────────────────────────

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
