# Configuration

All helios configuration lives in `~/.helios/config.toml`.

The file is created by `helios install` (interactive) or can be written by hand.
Every field has a sensible default -- you can start with an empty file.

Override `~/.helios` with the `HELIOS_HOME` environment variable.

---

## Full reference

```toml
# ── Provider ──────────────────────────────────────────────────────────────────
# Which LLM backend to use. Auto-detected from env vars if not set.
# Values: anthropic | openai | openrouter | bedrock | gemini | groq | ollama | <custom>
provider = ""

# Model name. Provider-specific default used if not set.
model = ""

# API key. Also read from ANTHROPIC_API_KEY, OPENAI_API_KEY, OPENROUTER_API_KEY,
# GEMINI_API_KEY, GROQ_API_KEY (in that order, first found wins).
api_key = ""

# Base URL override. Useful for local models or custom OpenAI-compat endpoints.
# Example: "http://localhost:11434" for Ollama
#          "https://api.groq.com/openai" for Groq
base_url = ""

# ── Agent loop ────────────────────────────────────────────────────────────────
max_iterations = 50   # max LLM calls per user turn (prevents infinite loops)
max_tokens     = 8192 # max tokens in each LLM response

# ── Modules ───────────────────────────────────────────────────────────────────
# Toggle with `helios install` or edit here directly.
[modules]
tools   = true    # built-in tools: terminal, read_file, write_file, web_fetch
memory  = false   # persistent memory (see [memory] section)
skills  = false   # SKILL.md self-improvement loop
mcp     = false   # MCP / subprocess plugin tools from ~/.helios/tools/
cron    = false   # scheduled task runner
gateway = false   # platform adapters (Telegram, ...)

# ── Memory ────────────────────────────────────────────────────────────────────
# Only used when modules.memory = true.
[memory]
# sqlite   -- local SQLite WAL database at ~/.helios/memory.db (default, zero setup)
# obsidian -- append to Obsidian vault daily notes at <path>/YYYY/MM/YYYY-MM-DD.md
# external -- any subprocess speaking the Helios tool protocol (JSON-RPC stdin/stdout)
backend = "sqlite"

# For backend = "obsidian": path = "/home/user/Documents/Obsidian/MyVault"
# For backend = "external": path = "python3 /home/user/.helios/memory_backend.py"
path = ""

# ── Context compression ────────────────────────────────────────────────────────
[compression]
enabled        = true    # auto-compress when approaching context window limit
threshold_pct  = 0.75    # trigger at 75% of context_window
anchor_first   = 3       # protect first N turns from summarization
anchor_last    = 8       # protect last N turns from summarization
context_window = 200000  # model's context window in tokens
model          = ""      # model for summarization (empty = use agent's model)

# ── Error recovery ────────────────────────────────────────────────────────────
[retry]
max_retries       = 4    # max retries on rate-limit / provider error
retry_base_ms     = 500  # base delay (ms) for exponential backoff
max_nudge_retries = 3    # max retries for empty / dropped-tool-call response
fallback_model    = ""   # tried once on terminal provider failure

# ── Tool guardrails ────────────────────────────────────────────────────────────
[guardrails]
# auto            -- always run tools without asking
# ask_on_dangerous -- ask Y/n before dangerous commands (default)
# ask_always      -- ask Y/n before every tool call
# deny_all        -- block all tool execution
policy = "ask_on_dangerous"

# ── Extra directories ─────────────────────────────────────────────────────────
# Additional directory to scan for SKILL.md files
skills_dir = ""

# Directory for MCP subprocess plugin tools (defaults to ~/.helios/tools/)
plugin_dir = ""
```

---

## Environment variable overrides

Every config field can be overridden by an environment variable. The env var
wins over the config file.

| Variable | Overrides |
|----------|-----------|
| `HELIOS_HOME` | Base directory (default `~/.helios`) |
| `HELIOS_PROVIDER` | `provider` |
| `HELIOS_MODEL` | `model` |
| `HELIOS_API_KEY` | `api_key` (checked before provider-specific vars) |
| `ANTHROPIC_API_KEY` | `api_key` (if provider = anthropic) |
| `OPENAI_API_KEY` | `api_key` (if provider = openai) |
| `OPENROUTER_API_KEY` | `api_key` (if provider = openrouter) |
| `GEMINI_API_KEY` | `api_key` (if provider = gemini) |
| `GROQ_API_KEY` | `api_key` (if provider = groq) |
| `HELIOS_BASE_URL` | `base_url` |
| `HELIOS_LOG` | Log level: `error`, `warn`, `info` (default), `debug`, `trace` |

---

## Provider defaults

| Provider | Default model |
|----------|---------------|
| `anthropic` | `claude-opus-4-5` |
| `bedrock` | `us.anthropic.claude-haiku-4-5-20251001-v1:0` |
| `openai` | `gpt-4o` |
| `openrouter` | `openai/gpt-4o` |
| `gemini` | `gemini-2.5-flash` |
| `groq` | `llama-3.3-70b-versatile` |
| `ollama` | `llama3.2` |

---

## Provider auto-detection

If `provider` is empty, helios checks in order:

1. `ANTHROPIC_API_KEY` present -> `anthropic`
2. `OPENAI_API_KEY` present -> `openai`
3. `OPENROUTER_API_KEY` present -> `openrouter`
4. `GEMINI_API_KEY` present -> `gemini`
5. `GROQ_API_KEY` present -> `groq`
6. `base_url` non-empty -> `custom`
7. `~/.aws/credentials` exists -> `bedrock`
8. fallback -> `ollama` (assumes `localhost:11434`)

---

## Module configuration guide

### `modules.tools = true` (default)

Registers the four built-in tools in the agent's tool router:

- **`terminal`** -- runs shell commands via `sh -c` (Unix) or `cmd /C` (Windows).
  Supports `timeout` (default 30s) and `workdir` parameters.

- **`read_file`** -- reads file content with optional `offset` (1-indexed line
  start) and `limit` (max lines). Returns `{path, content, total_lines, lines_returned}`.

- **`write_file`** -- writes content to a file. Creates parent directories
  automatically. Supports `append` mode. Returns `{success, path, bytes_written}`.

- **`web_fetch`** -- fetches a URL, strips HTML tags, caps at 20K chars.
  Returns `{url, status, content_type, content, truncated}`.

- **`session_search`** -- FTS5 full-text search across all past sessions.
  Returns `{count, query, results}` with ranked snippets.

### `modules.memory = true`

Adds four memory tools and injects a memory block into the system prompt:

- **`memory_store`** -- save `{key, content, tag}` to the memory backend.
- **`memory_recall`** -- retrieve by exact key.
- **`memory_search`** -- full-text or tag search.
- **`memory_delete`** -- remove by key.

**Memory backends:**

- `sqlite` -- zero-dependency, stores in `~/.helios/memory.db`. FTS5 full-text
  search, triggered updates. Default.

- `obsidian` -- appends to `<vault>/YYYY/MM/YYYY-MM-DD.md` in the format
  `- [tag] **key**: content (timestamp)`. Retrieval scans the last 30 daily
  notes. Set `memory.path = "/path/to/vault"`.

- `external` -- any subprocess speaking JSON-RPC:
  ```
  Core -> Process:  {"id":"1","method":"store","params":{...}}
  Process -> Core:  {"id":"1","result": "ok"}
  ```
  Set `memory.path = "python3 ~/.helios/my_memory_backend.py"`.

### `modules.skills = true`

Enables the self-improvement loop:

1. At startup: `SkillLoader` scans `~/.helios/skills/` and injects a compact
   listing into the system prompt.
2. During a session: the agent can call `skill_write` to create new skills.
3. After a session: `BackgroundReviewer` asks the model "should a skill be
   created?" and writes it if appropriate.
4. On process exit: `Curator` archives skills unused for >90 days.

Place SKILL.md files in `~/.helios/skills/` to pre-populate the agent's
procedural memory. See `config.example.toml` for the skill file format.

### `modules.mcp = true`

Auto-discovers subprocess tools in `~/.helios/tools/` (or `config.plugin_dir`).

Supported script types: `.py` (python3), `.js` (node), `.rb` (ruby), `.sh` (sh),
or bare executables on Unix.

Each script must implement the JSON-RPC protocol:
```
Core -> Tool:  {"id":"0","method":"schema"}
Tool -> Core:  {"id":"0","result": "<ToolSchema JSON>"}

Core -> Tool:  {"id":"1","method":"execute","params":{...}}
Tool -> Core:  {"id":"1","result": "<result string>"}
```

See `examples/tools/echo.py` for a working example.

### `modules.cron = true`

Enables the cron scheduler. Jobs run as one-shot agent sessions on schedule.

```sh
helios cron add "0 8 * * *" "Summarise my tasks for today"
helios cron list
helios cron remove <id>
helios cron run <id>   # run immediately, ignore schedule
```

Cron expressions use standard 5-field format: `minute hour dom month dow`.

### `modules.gateway = true`

Enables platform adapters. Currently implemented: Telegram.

```sh
# Set your bot token (from @BotFather)
export TELEGRAM_BOT_TOKEN=1234567890:AAH...

# Start the gateway
helios gateway telegram
```

In Telegram, use bot commands: `/start` (new session), `/reset` (clear history),
`/session` (show session ID), `/help`.

---

## Guardrail policies

The `guardrails.policy` field controls whether dangerous terminal commands
require confirmation:

| Policy | Behavior |
|--------|----------|
| `ask_on_dangerous` | Prompt Y/n before commands matching dangerous patterns |
| `ask_always` | Prompt Y/n before every tool call |
| `auto` | Run everything without asking |
| `deny_all` | Block all tool execution |

**Dangerous patterns detected** (case-insensitive):
`rm -rf`, `rmdir /s`, `del /f`, `DROP TABLE`, `DROP DATABASE`,
fork bomb (`:(){:|:&}`), `chmod 777`, `chmod -R 777`, `> /dev/sda`,
`mkfs`, `format c:`, `/etc/passwd`, `/etc/shadow`, `c:\windows\system32`

Pass `--yolo` on the command line to bypass all guardrail checks.

---

## Compression tuning

The default compression threshold of 75% of 200K tokens means compression
fires when a session reaches ~150K tokens. For models with smaller context
windows, set `context_window` appropriately:

```toml
[compression]
context_window = 128000   # GPT-4o
context_window = 200000   # Claude claude-opus-4-5 / Haiku 4.5
context_window = 1000000  # Gemini 2.5 Pro
```

To disable compression entirely:
```toml
[compression]
enabled = false
```

To use a cheaper model for compression summarization (saves cost):
```toml
[compression]
model = "us.anthropic.claude-haiku-4-5-20251001-v1:0"
```
