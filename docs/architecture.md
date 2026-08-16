# Architecture

helios-agent is an 11-crate Rust workspace. Each crate has a single, clear
responsibility. No crate knows more than it needs to.

---

## Workspace layout

```
helios-agent/
  crates/
    helios-core       -- The kernel: agent loop, traits, session store
    helios-config     -- Typed config loading, module flags, helios_home()
    helios-provider   -- LLM backends: OpenAI-compat, Anthropic, Bedrock, Gemini
    helios-tools      -- Built-in tools: terminal, read_file, write_file, web_fetch
    helios-mcp        -- MCP/subprocess plugin host + auto-discovery
    helios-memory     -- Memory trait: SQLite / Obsidian / External backends
    helios-skills     -- SKILL.md loader, curator lifecycle, background reviewer
    helios-cron       -- Scheduled task runner (cron expression + tokio scheduler)
    helios-gateway    -- Platform adapters: Telegram (+ Platform trait)
    helios-managed    -- Subagent delegation: IterationBudget, DelegateTask tool
    helios-cli        -- Binary entry point: REPL, one-shot, `helios install`
```

---

## Dependency graph

```
helios-cli
  |-- helios-core        (agent loop, all traits, session store)
  |-- helios-config      (config loading, paths, module flags)
  |-- helios-provider    (OpenAI / Anthropic / Bedrock / Gemini / Groq)
  |-- helios-tools       (terminal, files, web, session_search, guardrails)
  |-- helios-mcp         (subprocess JSON-RPC plugin host)
  |-- helios-memory      (sqlite / obsidian / external + 4 runtime tools)
  |-- helios-skills      (skill loader, background reviewer, curator)

helios-memory    --> helios-core, helios-config
helios-skills    --> helios-core, helios-config
helios-tools     --> helios-core
helios-mcp       --> helios-core
helios-provider  --> helios-core
helios-gateway   --> helios-core, helios-config
helios-managed   --> helios-core, helios-config
helios-cron      --> helios-core, helios-config
helios-config    --> (no internal deps -- the only leaf)
helios-core      --> (no internal deps -- the only other leaf)
```

`helios-core` and `helios-config` depend on nothing internal. Everything else
depends on them. The CLI depends on everything.

---

## helios-core — the kernel

The kernel does exactly one thing: drive the agentic while-loop.

It knows nothing about:
- What provider is being called
- What tools are registered
- What frontend is consuming events
- Whether memory or skills are enabled

It only knows: **call provider → collect stream → dispatch tools → loop**.

### Agent::run() — the loop

```
Agent::run(session, user_input, on_event)
  1. Create session in DB if new
  2. Push user message
  3. LOOP:
     a. maybe_compress() -- if over token threshold, summarize middle turns
     b. sanitize_messages() -- repair surrogates, fix tool args, truncate stale results
     c. build_wire_messages() -- prepend system, canonicalize tool call args
     d. provider.stream(req) -- with retry on rate-limit / service errors
     e. collect_stream() -- accumulate TextDelta, ToolCallStart/ArgsDelta, Done
     f. on empty response: inject nudge message, retry (up to 3x)
     g. on dropped tool calls: inject nudge, retry
     h. if no tool calls: emit Done, break
     i. finalize_tool_calls() -- validate JSON args, fill missing IDs
     j. dispatch tools sequentially
     k. push tool results
     -- back to top of loop --
  4. flush_messages() -- delta-write new messages to SQLite
  5. update_session_activity() -- token counts, last_activity_at
```

### What's injected at startup (by helios-cli)

| Slot | Injected by CLI | Protocol |
|------|-----------------|----------|
| `Arc<dyn Provider>` | `build_provider()` | `Provider` trait |
| `ToolRouter` | manual registration | `Tool` trait |
| `Arc<SessionStore>` | `SessionStore::open()` | direct |
| `Arc<dyn Compressor>` | `SummarizingCompressor::new()` | `Compressor` trait |
| `on_event` closure | `print_event()` in CLI | `FnMut(AgentEvent)` |

---

## helios-core — session store schema

SQLite WAL mode. All tables use `IF NOT EXISTS` -- safe to run on every open.
Additive migrations via `run_migrations()` (ALTER TABLE ADD COLUMN).

```sql
sessions           -- one row per conversation
system_prompts     -- SHA-256 content-addressed prompt dedup
messages           -- every message, with active/reasoning flags
messages_fts       -- FTS5 virtual table (BM25, unicode61)
session_model_usage -- per-model token + cost tracking
gateway_routing    -- platform (chat_id) -> session_id routing
cron_jobs          -- scheduled job definitions
compression_locks  -- distributed lock for concurrent compaction prevention
```

Schema version history:
- **v1** -- sessions, messages, compression_locks
- **v2** -- system_prompts, sessions.system_prompt_hash
- **v3** -- messages_fts + 3 triggers
- **v4** -- session_model_usage, gateway_routing, cron_jobs

---

## helios-core — key design decisions

### 1. System prompt byte-stability

The system prompt is assembled once per session and stored in `system_prompts`
keyed by SHA-256. On session resume, the exact original bytes are reloaded.

**Why:** Anthropic charges ~10x less for cache-read tokens than input tokens.
If the system prompt changes byte-for-byte between turns, the cache miss costs
$0.03/turn instead of $0.0003/turn. Over 100 turns on a 10K-token prompt:
$3.00 vs $0.03. The invariant saves 90%+ on system prompt costs.

### 2. Ephemeral messages

Recovery nudge messages (`"Your previous response was empty..."`) are marked
`ephemeral: true`. They never reach the SQLite store. When you resume a session,
you won't see these internal scaffolding messages in the history.

### 3. Tool call argument canonicalization

Before sending tool call arguments to Anthropic, `build_wire_messages()`
re-serializes them with sorted keys (`serde_json::to_string()` produces
deterministic key order). This ensures the argument bytes are identical
across turns, which is required for Anthropic's prefix cache to hit on
tool call continuation turns.

### 4. Role-alternation invariant

OpenAI and most providers require messages to alternate:
`user → assistant(tool_calls) → tool → tool → assistant → user`

`Agent::run()` always appends the assistant message **before** tool results,
never after. Violating this causes HTTP 400 from most providers.

### 5. TTL-cached tool availability

`ToolRouter::api_schemas()` caches each tool's `available()` check for 30
seconds with a 60-second grace window. If a tool was available 20 seconds
ago and is now unavailable, it stays in the schema for the grace window.

This prevents mid-session tool disappearance: if Docker momentarily hiccups
between API calls, the `terminal` tool isn't removed from the model's schema
and then the next tool call doesn't fail with "unknown tool".

---

## helios-config — the single leaf

`helios-config` depends on nothing internal. It is the only crate that knows
about file paths and environment variables. Everything else gets config values
passed in; nothing reads the filesystem directly except `helios-config` and
`helios-cli`.

### Module flags

```toml
[modules]
tools   = true   # terminal, read_file, write_file, web_fetch, session_search
memory  = false  # memory_store, memory_recall, memory_search, memory_delete
skills  = false  # skill_write, background reviewer, curator
mcp     = false  # subprocess JSON-RPC plugin auto-discovery
cron    = false  # CronScheduler
gateway = false  # Telegram adapter (and future platforms)
```

All flags default to `false` except `tools` (always on -- the agent is useless
without basic tools). `helios install` is the interactive way to change these.

---

## helios-provider — LLM backends

| Provider | Class | Auto-detect env |
|----------|-------|-----------------|
| OpenAI-compat | `OpenAIProvider` | `OPENAI_API_KEY` |
| Anthropic | `AnthropicProvider` | `ANTHROPIC_API_KEY` |
| AWS Bedrock | `BedrockProvider` | `~/.aws/credentials` |
| Google Gemini | `GeminiProvider` | `GEMINI_API_KEY` |
| Groq | `OpenAIProvider(groq config)` | `GROQ_API_KEY` |
| Ollama | `OpenAIProvider(ollama config)` | fallback |
| OpenRouter | `OpenAIProvider(openrouter config)` | `OPENROUTER_API_KEY` |
| Custom | `OpenAIProvider(custom config)` | `HELIOS_BASE_URL` |

All providers implement a single trait:

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    async fn stream(&self, req: ChatRequest)
        -> anyhow::Result<Pin<Box<dyn Stream<Item=anyhow::Result<StreamEvent>> + Send>>>;
    fn supports_prompt_caching(&self) -> bool { false }
    fn send_empty_tools_array(&self) -> bool { false }
}
```

`StreamEvent` is the common SSE abstraction: `TextDelta`, `ThinkingDelta`,
`ToolCallStart`, `ToolCallArgsDelta`, `Done`. Every provider normalizes its
wire format into this enum.

**Bedrock note:** `BedrockProvider` creates a fresh client per request to
avoid HTTP/2 GoAway frames (Bedrock's load balancer recycles connections
after ~30s idle). The `aws_config::SdkConfig` is cached; only the `Client`
is recreated.

---

## helios-memory — pluggable backends

```
Memory trait
  |-- SqliteMemory    -- FTS5 virtual table, upsert, BM25 keyword search
  |-- ObsidianMemory  -- append to <vault>/YYYY/MM/YYYY-MM-DD.md daily notes
  |-- ExternalMemory  -- JSON-RPC subprocess (same protocol as MCP tools)
```

Four tools wrap the trait for runtime access:
- `memory_store`   -- `store(key, content, tag)`
- `memory_recall`  -- `get(key)`
- `memory_search`  -- `search(keyword, tag, limit)`
- `memory_delete`  -- `delete(key)`

On startup, `Memory::system_prompt_block()` injects a compact listing of all
stored memories into the system prompt. The agent can also call the tools
mid-session to create, search, and delete memories in real time.

---

## helios-skills — self-improvement loop

```
SkillLoader        -- scans ~/.helios/skills/ + extra dir, deduplicates by name
BackgroundReviewer -- post-session LLM call: "should a SKILL.md be created?"
Curator            -- stale (30d) -> archived (90d) lifecycle manager
SkillWriteTool     -- agent calls this to write ~/.helios/skills/<name>.md
```

### Self-improvement lifecycle

```
1. Agent completes a session
2. maybe_run_background() spawns BackgroundReviewer
3. Reviewer builds a transcript (up to 30 messages, 300 chars each)
4. One LLM call: "Is there a reusable procedure here? Respond NO_SKILL or a SKILL.md"
5. If skill generated: write ~/.helios/skills/<name>.md (version: 1)
6. If skill already exists: patch it (version: N+1)
7. Record use_count in ~/.helios/skills/.usage.json
8. Curator runs: archive skills unused for >90 days (pinned skills exempt)
```

Skills are injected into the system prompt as a **compact listing** at session
start (names + descriptions only). Full content is only loaded when the agent
explicitly references a skill by name.

---

## helios-cli -- the binary

The CLI wires everything together. It is the only place that knows about:
- The filesystem (config paths, DB paths, skill dirs)
- User-facing output (ANSI colors, readline)
- Provider selection logic
- Module activation

**Startup sequence:**

```
1. tracing init (stderr writer -- stdout is clean for scripting)
2. parse_args()
3. Config::load() from ~/.helios/config.toml
4. early exit: helios install
5. detect_provider() -> build_provider()
6. build ToolRouter: register tools based on cfg.modules flags
7. SessionStore::open(~/.helios/state.db) + run_migrations()
8. register session_search tool (needs Arc<SessionStore>)
9. build_system_prompt() = base + memory_block + skills_block
10. upsert_system_prompt() -> SHA-256 hash
11. LoopConfig + CompressionConfig + RecoveryConfig
12. SummarizingCompressor::new(provider.clone(), model)
13. GuardrailChecker::new(policy, interactive, yolo)
14. Agent::new(provider, tools, store, loop_cfg).with_compressor(compressor)
15. one-shot or REPL loop
16. on exit: maybe_run_background() [curator + background reviewer, both awaited]
```

**stdout vs stderr split:**

| Channel | Content |
|---------|---------|
| stdout | Model answer text (TextDelta tokens only) |
| stderr | Logs, tool status, iter counters, REPL prompts, error messages |

This makes helios scriptable: `helios "prompt" 2>/dev/null` captures only
the clean answer. `hermes -z "prompt"` mixes everything.
