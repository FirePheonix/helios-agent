# helios-agent

<div align="center">

![Rust](https://img.shields.io/badge/Rust-CE422B?style=for-the-badge&logo=rust&logoColor=white)
![SQLite](https://img.shields.io/badge/SQLite-003B57?style=for-the-badge&logo=sqlite&logoColor=white)
![AWS](https://img.shields.io/badge/AWS_Bedrock-FF9900?style=for-the-badge&logo=amazonaws&logoColor=white)
![Anthropic](https://img.shields.io/badge/Anthropic-191919?style=for-the-badge&logo=anthropic&logoColor=white)
![OpenAI](https://img.shields.io/badge/OpenAI-412991?style=for-the-badge&logo=openai&logoColor=white)
![Google Gemini](https://img.shields.io/badge/Gemini-4285F4?style=for-the-badge&logo=google&logoColor=white)
![Tokio](https://img.shields.io/badge/Tokio-async-ECD53F?style=for-the-badge&logo=rust&logoColor=black)
![MIT](https://img.shields.io/badge/license-MIT-green?style=for-the-badge)

</div>

A modular, self-improving AI agent in Rust. Fast, single-binary, and extensible.

---

## Why helios?

**helios is 5-14x faster than Python agents at every task** because it eliminates
the Python interpreter, venv activation, and per-turn system-prompt assembly
overhead. The difference is not from running inference faster -- the LLM is the
same. The difference is from getting out of the way.

| Task | helios | hermes (Python) | speedup |
|------|--------|-----------------|---------|
| Cold start | **49 ms** | 667 ms | **13.6x** |
| Simple text turn | **1,605 ms** | 7,964 ms | **5.0x** |
| Tool-use turn | **3,461 ms** | 31,376 ms | **9.1x** |
| Accuracy (12 questions) | **12/12** | **12/12** | same |

*Model: AWS Bedrock Claude Haiku 4.5. Same model, same region, same machine.
[Full benchmark details](docs/benchmarks.md).*

**helios is a 15.7 MB single static binary** with zero runtime dependencies.
Compare to hermes: 1,233 MB across 111,103 files.

---

## What it does

- **Agentic loop** -- calls an LLM, dispatches tool calls, loops until done
- **Context compression** -- auto-summarizes long sessions before they overflow
- **Error recovery** -- retries rate limits, nudges empty responses, fallback model
- **Self-improvement** -- after each session, generates SKILL.md files from what it learned
- **Persistent memory** -- stores facts across sessions (SQLite / Obsidian / external)
- **Full-text session search** -- find anything you've ever told it (FTS5 BM25)
- **Tool guardrails** -- Y/n confirmation before dangerous shell commands
- **Plug-and-play modules** -- everything beyond the core loop is optional

---

## Quick start

```sh
cargo build --release

# Interactive installer (choose your modules)
./target/release/helios install

# Start a session
./target/release/helios

# One-shot (clean answer to stdout, logs to stderr)
./target/release/helios "write a Rust function that reverses a string"

# Use a specific model/provider
./target/release/helios -m claude-opus-4-5 -p anthropic "explain this code"
```

---

## Architecture

11-crate Rust workspace. The core loop knows nothing about providers, tools,
memory, or skills. Everything is injected at startup.

```
helios-core       -- agent loop kernel, Provider/Tool traits, SessionStore
helios-config     -- typed config, module flags, helios_home()
helios-provider   -- OpenAI-compat, Anthropic, Bedrock, Gemini, Groq
helios-tools      -- terminal, read_file, write_file, web_fetch, session_search
helios-mcp        -- MCP/subprocess plugin host + auto-discovery
helios-memory     -- Memory trait: SQLite / Obsidian / External backends
helios-skills     -- SKILL.md loader, background reviewer, curator lifecycle
helios-cron       -- scheduled task runner
helios-gateway    -- Telegram adapter (Platform trait)
helios-managed    -- subagent delegation, IterationBudget
helios-cli        -- binary: REPL, one-shot, `helios install` checklist
```

[Full architecture docs](docs/architecture.md) | [How it works end-to-end](docs/how-it-works.md)

---

## Module system

The binary ships with only the core loop. Everything else is opt-in via
`helios install` (interactive checklist) or `~/.helios/config.toml`.

```
helios install

 [ON]  Built-in tools        (terminal, read_file, write_file, web_fetch)
 [off] Persistent memory     (remember facts, preferences across sessions)
 [off] Skills & self-improve (SKILL.md loop -- agent learns from every task)
 [off] MCP plugin tools      (auto-discover subprocess tools in ~/.helios/tools/)
 [off] Cron scheduler        (run prompts on a schedule)
 [off] Platform gateway      (Telegram, ...)

 Configuration saved to ~/.helios/config.toml
```

You can also run `/install` from within the REPL at any time.

---

## Configuration

`~/.helios/config.toml`:

```toml
provider = "anthropic"         # or openai / ollama / bedrock / gemini / groq
model    = "claude-opus-4-5"
api_key  = ""                  # or set ANTHROPIC_API_KEY env var

[modules]
tools   = true
memory  = false
skills  = false
mcp     = false

[memory]
backend = "sqlite"             # sqlite | obsidian | external
path    = ""                   # vault path or external command

[compression]
enabled        = true
threshold_pct  = 0.75          # compress at 75% of context window
context_window = 200000

[retry]
max_retries    = 4
fallback_model = ""            # e.g. "openai/gpt-4o-mini"

[guardrails]
policy = "ask_on_dangerous"    # auto | ask_on_dangerous | ask_always | deny_all
```

[Full configuration reference](docs/configuration.md)

---

## Providers

Auto-detected from environment variables:

| Provider | Env var | Default model |
|----------|---------|---------------|
| Anthropic | `ANTHROPIC_API_KEY` | `claude-opus-4-5` |
| OpenAI | `OPENAI_API_KEY` | `gpt-4o` |
| OpenRouter | `OPENROUTER_API_KEY` | `openai/gpt-4o` |
| Google Gemini | `GEMINI_API_KEY` | `gemini-2.5-flash` |
| Groq | `GROQ_API_KEY` | `llama-3.3-70b-versatile` |
| AWS Bedrock | `~/.aws/credentials` | `us.anthropic.claude-haiku-4-5-20251001-v1:0` |
| Ollama | *(fallback)* | `llama3.2` |
| Custom | `HELIOS_BASE_URL` | `gpt-4o` |

Any OpenAI-compatible endpoint works via `base_url`:
```toml
base_url = "http://localhost:11434"  # Ollama
base_url = "https://api.deepseek.com"  # DeepSeek
```

---

## Built-in tools

Registered when `modules.tools = true` (default):

| Tool | Description |
|------|-------------|
| `terminal` | Run shell commands (cross-platform, configurable timeout) |
| `read_file` | Read files with optional line offset/limit |
| `write_file` | Write/append files, auto-create parent dirs |
| `web_fetch` | Fetch URLs, strip HTML, 20K char cap |
| `session_search` | FTS5 full-text search across all past conversations |

---

## Memory tools

Registered when `modules.memory = true`:

| Tool | Description |
|------|-------------|
| `memory_store` | Save a key/content/tag entry |
| `memory_recall` | Retrieve a specific entry by key |
| `memory_search` | Full-text or tag search |
| `memory_delete` | Remove an entry |

Memory is also injected as a block into the system prompt at session start,
so the agent "just knows" your preferences without needing to call a tool.

**Backends:** SQLite (default, zero setup), Obsidian vault (appends to daily
notes), or any external process via JSON-RPC.

---

## Skills and self-improvement

When `modules.skills = true`:

1. Skills are Markdown files in `~/.helios/skills/` with YAML front-matter:
   ```markdown
   ---
   name: git-pr-workflow
   description: How to create and review GitHub pull requests
   version: 1
   tags: ["git", "github"]
   ---
   ## Steps
   1. Always create a branch before making changes...
   ```

2. After every session, `BackgroundReviewer` asks the model:
   *"Is there a reusable procedure from this session worth capturing?"*
   If yes, it writes a new SKILL.md automatically.

3. On next session, the skill appears in the system prompt. The agent knows
   the procedure without being told.

4. `Curator` archives skills unused for >90 days. Pinned skills are exempt.

The agent improves passively, without the user doing anything.

---

## MCP plugin tools

Drop scripts into `~/.helios/tools/` and they're auto-discovered on startup.
Supported: `.py` (python3), `.js` (node), `.rb` (ruby), `.sh` (sh),
or bare executables.

Protocol (JSON-RPC over stdin/stdout):
```json
// Core -> Tool
{"id":"0","method":"schema"}
// Tool -> Core
{"id":"0","result":"{\"name\":\"my_tool\",\"description\":\"...\",\"parameters\":{...}}"}

// Core -> Tool
{"id":"1","method":"execute","params":{"input":"hello"}}
// Tool -> Core
{"id":"1","result":"{\"output\":\"HELLO\"}"}
```

See `examples/tools/echo.py` for a working example.

---

## Session management

Sessions are persisted in `~/.helios/state.db` (SQLite WAL):

```sh
helios --list                   # list recent sessions
helios --resume <session-id>    # resume with full history
```

The session store uses:
- **SHA-256 prompt dedup** -- identical system prompts share one row (saves
  disk + guarantees byte-stable cache hits on Anthropic)
- **FTS5 full-text search** -- `session_search` tool lets the agent search
  its entire history by keyword
- **Per-model cost tracking** -- token usage and estimated cost per model
- **Compression locks** -- prevents concurrent compaction if multiple
  helios processes share the same state.db

---

## Subagent delegation

When `modules.gateway = true` (or added to the tool router manually), the
`delegate_task` tool is available:

```
"Research the top 3 Rust async runtimes and compare them briefly."
 -> agent delegates to a child helios session
 -> child has isolated history, capped iteration budget
 -> child's final response returned as tool result to parent
```

Child agents share an `IterationBudget` with the parent -- they can't
consume more iterations than allocated.

---

## CLI reference

```sh
helios                          # interactive REPL
helios "prompt"                 # one-shot (answer on stdout, logs on stderr)
helios install                  # interactive module installer
helios -m <model>               # choose model
helios -p <provider>            # choose provider
helios --resume <session-id>    # resume a previous session
helios --list                   # list recent sessions
helios --yolo                   # skip guardrail confirmations
```

**REPL commands:**

| Command | Action |
|---------|--------|
| `/exit`, `/quit` | Exit |
| `/sessions` | List 10 most recent sessions |
| `/install` | Re-run the module installer |

**Scripting:**

stdout is clean -- only model answer text:
```sh
answer=$(helios "What is 17 * 23?" 2>/dev/null)
echo "$answer"   # 391
```

---

## Extending helios

**Add a native Rust tool** -- implement `helios_core::Tool`:
```rust
#[async_trait]
impl Tool for MyTool {
    fn name(&self) -> &str { "my_tool" }
    fn schema(&self) -> ToolSchema { /* JSON Schema */ }
    async fn run(&self, args: Value) -> anyhow::Result<String> { /* ... */ }
}
// Register: tools.register(MyTool);
```

**Add a new LLM provider** -- implement `helios_core::Provider`:
```rust
#[async_trait]
impl Provider for MyProvider {
    fn name(&self) -> &str { "myprovider" }
    async fn stream(&self, req: ChatRequest)
        -> anyhow::Result<Pin<Box<dyn Stream<Item=anyhow::Result<StreamEvent>> + Send>>>
    { /* parse SSE stream, yield StreamEvents */ }
}
```

**Add an MCP subprocess tool** -- any language, JSON-RPC over stdin/stdout.
Drop it in `~/.helios/tools/`. No recompile needed.

[Contributing guide](docs/contributing.md)

---

## Benchmarks

Measured on AWS Bedrock Claude Haiku 4.5. Both agents use the same model,
same region, same machine. helios v0.1.0 vs hermes v0.20.0.

```
Speed (5-trial medians):
  Cold start:       helios  49ms  vs  hermes  667ms  (13.6x faster)
  Text turn:        helios 1605ms vs  hermes 7964ms  ( 5.0x faster)
  Tool-use turn:    helios 3461ms vs  hermes 31376ms ( 9.1x faster)

Accuracy (12 factual/reasoning questions):
  helios: 12/12    hermes: 12/12    (model determines accuracy, not the framework)

Self-improvement:
  helios: 4/4 (skill generation, format valid, cross-session awareness, persistence)

Memory:
  helios: 4/4 (store, recall, FTS search, system prompt injection)

Binary size:
  helios: 15.7 MB (1 file)    hermes: 1,233 MB (111,103 files)
```

[Full benchmark methodology and results](docs/benchmarks.md)

---

## Codebase stats

```
Lines of Rust:  6,269 (32 source files)
Tests:          230 (unit tests across 8 crates)
Crates:         11
Binary size:    15.7 MB (static, zero runtime deps)
```

---

## License

MIT
