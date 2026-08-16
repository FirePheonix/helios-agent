# helios-agent

A modular, self-improving AI agent in Rust.

The binary is minimal by default — only the core loop ships. Skills, memory,
MCP plugin tools, cron scheduling, and platform gateways are optional modules
you activate with `helios install`.

---

## Architecture

```
helios-agent/
  crates/
    helios-core      -- agent loop kernel, Provider/Tool traits, SessionStore
    helios-config    -- typed config, module flags, helios_home(), env overrides
    helios-provider  -- OpenAI-compat, Anthropic (prompt-cache), AWS Bedrock
    helios-tools     -- terminal, read_file, write_file, web_fetch
    helios-mcp       -- MCP/subprocess tool host + auto-discovery
    helios-memory    -- Memory trait: SQLite / Obsidian / External backends
    helios-skills    -- SKILL.md loader, self-improvement curator, skill_write tool
    helios-cron      -- Scheduled task runner (stub)
    helios-gateway   -- Platform adapters: Telegram, Discord, Slack, ... (stub)
    helios-managed   -- Subagent delegation + iteration budget (stub)
    helios-cli       -- Binary: REPL, one-shot, `helios install` checklist
```

### Dependency graph (simplified)

```
helios-cli
  helios-core  <-- helios-provider, helios-tools, helios-mcp, helios-memory, helios-skills
  helios-config
```

`helios-core` has zero knowledge of providers, tools, memory, or skills.
Everything is injected at startup by `helios-cli`.

---

## Quick start

```sh
cargo build --release
./target/release/helios install    # choose your modules
./target/release/helios            # start the REPL
./target/release/helios "do this"  # one-shot
```

---

## Module installer

```
helios install
```

Interactive checklist — toggle each module on/off and press Enter:

```
 [ON]  Built-in tools       (terminal, read_file, write_file, web_fetch)
 [off] Persistent memory    (remember facts, preferences across sessions)
 [off] Skills & self-improve(SKILL.md loop -- agent learns from every task)
 [off] MCP plugin tools     (auto-discover subprocess tools in ~/.helios/tools/)
 [off] Cron scheduler       (run prompts on a schedule -- coming soon)
 [off] Platform gateway     (Telegram, Discord, Slack -- coming soon)

 Configuration saved to ~/.helios/config.toml
```

You can also run `/install` from within the REPL at any time
(changes take effect on the next start).

---

## Config file

`~/.helios/config.toml` — created by `helios install`, or write it by hand:

```toml
provider       = "anthropic"       # openai / ollama / openrouter / bedrock
model          = "claude-opus-4-5"
api_key        = ""                # or set ANTHROPIC_API_KEY env var
base_url       = ""                # override endpoint
max_iterations = 50
max_tokens     = 8192

[modules]
tools   = true    # built-in terminal/file/web tools
memory  = false
skills  = false
mcp     = false
cron    = false
gateway = false

[memory]
backend = "sqlite"   # sqlite | obsidian | external
path    = ""         # vault path (obsidian) or command (external)
```

### Environment variable overrides

| Variable            | Overrides                |
|---------------------|--------------------------|
| `HELIOS_PROVIDER`   | `provider`               |
| `HELIOS_MODEL`      | `model`                  |
| `HELIOS_API_KEY`    | `api_key`                |
| `ANTHROPIC_API_KEY` | `api_key` (auto-detect)  |
| `OPENAI_API_KEY`    | `api_key` (auto-detect)  |
| `HELIOS_BASE_URL`   | `base_url`               |
| `HELIOS_HOME`       | `~/.helios/` directory   |
| `HELIOS_LOG`        | log level (e.g. `debug`) |

---

## CLI reference

```
helios                          # interactive REPL
helios "summarise my emails"    # one-shot
helios install                  # interactive module installer
helios -m claude-haiku-4-5      # choose model
helios -p openai                # choose provider
helios --resume <session-id>    # resume a previous session
helios --list                   # list recent sessions
```

### REPL slash commands

| Command      | What it does                      |
|--------------|-----------------------------------|
| `/exit`      | Exit                              |
| `/quit`      | Exit                              |
| `/sessions`  | List 10 most recent sessions      |
| `/install`   | Re-run the module installer       |

---

## Providers

| Provider    | Auto-detected from           | Default model                                    |
|-------------|------------------------------|--------------------------------------------------|
| `anthropic` | `ANTHROPIC_API_KEY`          | `claude-opus-4-5`                                |
| `openai`    | `OPENAI_API_KEY`             | `gpt-4o`                                         |
| `openrouter`| `OPENROUTER_API_KEY`         | `openai/gpt-4o`                                  |
| `bedrock`   | `~/.aws/credentials`         | `us.anthropic.claude-haiku-4-5-20251001-v1:0`    |
| `ollama`    | fallback (no keys found)     | `llama3.2`                                       |
| custom      | `HELIOS_BASE_URL` non-empty  | `gpt-4o`                                         |

---

## Built-in tools

| Tool          | Description                                     |
|---------------|-------------------------------------------------|
| `terminal`    | Run shell commands (cross-platform)             |
| `read_file`   | Read files with optional line offset/limit      |
| `write_file`  | Write/append files, auto-create parent dirs     |
| `web_fetch`   | Fetch URLs, strip HTML, 20K char cap            |

---

## Memory tools (when `modules.memory = true`)

| Tool             | Description                              |
|------------------|------------------------------------------|
| `memory_store`   | Save a key/content/tag memory entry      |
| `memory_recall`  | Retrieve a specific entry by key         |
| `memory_search`  | Full-text or tag search across memories  |
| `memory_delete`  | Remove an entry by key                   |

Memory is also injected as a read block into the system prompt at startup.

---

## Skills (when `modules.skills = true`)

Skills are Markdown files the agent reads as procedural memory and can write
to improve itself.

### Skill file format

```markdown
---
name: git-pr-workflow
description: How to create and review GitHub pull requests
version: 1
tags: ["git", "github"]
category: devops
pinned: false
---

## Steps
1. Always create a feature branch before making changes.
2. Write atomic commits with imperative subject lines.
...
```

### Skill locations (priority order)

1. `~/.helios/skills/`     -- user-owned, agent writes here
2. `config.skills_dir`     -- extra configured directory
3. Recursive subdirectories of the above (one level)

### `skill_write` tool

The agent calls `skill_write` after completing a non-trivial task to record
what it learned. This closes the self-improvement loop.

### Curator lifecycle

```
active → (unused 30 days) → stale → (unused 90 days) → archived
```

Archived skills move to `~/.helios/skills/.archive/`. Pinned skills are exempt.

---

## MCP plugin tools (when `modules.mcp = true`)

Drop any script into `~/.helios/tools/` and it is auto-discovered on startup.

**Supported extensions:** `.py` (python3), `.js` (node), `.rb` (ruby), `.sh` (sh),
no extension on Unix (must be executable).

### Protocol (newline-delimited JSON-RPC over stdin/stdout)

```
Core -> Tool:  {"id":"0","method":"schema"}
Tool -> Core:  {"id":"0","result": "<ToolSchema JSON>"}

Core -> Tool:  {"id":"1","method":"execute","params":{...}}
Tool -> Core:  {"id":"1","result": "<result string>"}
```

### Minimal Python example (`~/.helios/tools/upcase.py`)

```python
#!/usr/bin/env python3
import sys, json

SCHEMA = {
    "name": "upcase",
    "description": "Convert text to uppercase",
    "parameters": {
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"]
    }
}

for line in sys.stdin:
    req = json.loads(line.strip())
    if req["method"] == "schema":
        print(json.dumps({"id": req["id"], "result": json.dumps(SCHEMA)}), flush=True)
    elif req["method"] == "execute":
        result = req["params"]["text"].upper()
        print(json.dumps({"id": req["id"], "result": json.dumps({"output": result})}), flush=True)
```

---

## Session storage

Sessions are persisted in `~/.helios/state.db` (SQLite WAL mode).

```
helios --list                   # list recent sessions
helios --resume <session-id>    # resume with full history
```

---

## Adding a native Rust tool

Implement `helios_core::Tool` in any crate, then register in `helios-cli`:

```rust
use async_trait::async_trait;
use helios_core::{Tool, ToolSchema};

pub struct MyTool;

#[async_trait]
impl Tool for MyTool {
    fn name(&self)     -> &str { "my_tool" }
    fn toolset(&self)  -> &str { "custom" }
    fn schema(&self)   -> ToolSchema {
        ToolSchema {
            name:        "my_tool".into(),
            description: "Does something useful".into(),
            parameters:  serde_json::json!({
                "type": "object",
                "properties": { "input": {"type": "string"} },
                "required": ["input"]
            }),
        }
    }
    async fn run(&self, args: serde_json::Value) -> anyhow::Result<String> {
        let input = args["input"].as_str().unwrap_or("");
        Ok(serde_json::json!({"output": input.to_uppercase()}).to_string())
    }
}
```

---

## Adding a new provider

Implement `helios_core::Provider` in `helios-provider`:

```rust
use async_trait::async_trait;
use std::pin::Pin;
use futures::Stream;
use helios_core::{ChatRequest, Provider, StreamEvent};

pub struct MyProvider;

#[async_trait]
impl Provider for MyProvider {
    fn name(&self) -> &str { "myprovider" }

    async fn stream(&self, req: ChatRequest)
        -> anyhow::Result<Pin<Box<dyn Stream<Item=anyhow::Result<StreamEvent>> + Send>>>
    {
        // ... call your API, parse the stream, yield StreamEvents
        todo!()
    }
}
```

Then add a match arm in `helios-cli/src/main.rs:build_provider()`.
