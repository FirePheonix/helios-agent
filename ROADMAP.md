# Helios Agent — Roadmap to Production Quality

> This document tracks everything needed to make helios a genuinely good agent.
> Written after a head-to-head benchmark against hermes-agent v0.20.0.
> Each section maps to a commit or commit series in this repo.

---

## Why this document exists

helios v0.1 has a clean loop, fast cold-start (45ms vs hermes's 667ms), and a
single-binary deployment story. But it breaks on real usage:

- Long sessions crash when the context window overflows (no compression)
- One bad provider response kills the entire session (no error recovery)
- Resumed sessions pay full prompt-token cost every turn (no cache dedup)
- The "self-improving" label is only partly true (skills written on demand,
  but no background review after sessions)
- You can't search your own conversation history (no FTS)

The goal of this roadmap is to fix those things in order of impact, then
build the features that make helios a platform rather than a prototype.

---

## Priority 1 — Makes helios not break on real usage

These two items are **blockers**. Without them, helios fails on any session
longer than a few turns or any provider that behaves imperfectly.

### P1a — Context Compression

**Status:** `[x] done`
**Commit:** `feat(core): context compression — token estimation + middle-turn summarization`

**What it does:**
- `TokenEstimator::estimate(messages, system_prompt)` — rough token count
  using the `(chars / 3.5)` heuristic, fast enough to run before every API call
- `Compressor` trait in `helios-core` — compresses a session in place
- `SummarizingCompressor` — calls a cheap auxiliary model (configurable,
  defaults to the same provider/model) to summarize the middle turns of a
  conversation, preserving the first 3 turns and last 8 turns as anchors
- `compression_locks` table (already in schema) used to prevent concurrent
  compression if multiple processes share the same state DB
- `Agent::run()` calls `maybe_compress()` before every API call

**Config:**
```toml
[compression]
enabled          = true
threshold_pct    = 75      # compress when estimated tokens > 75% of context window
anchor_first     = 3       # protect first N turns from summarization
anchor_last      = 8       # protect last N turns from summarization
model            = ""      # auxiliary model for summarization (empty = same as agent)
context_window   = 200000  # model's context window in tokens
```

**Architecture decision:** The `Compressor` trait lives in `helios-core` but
the default implementation lives in `helios-core` too (no new crate needed —
it reuses the existing `Provider` trait to make the summarization call).
Compression is injected into `Agent` as `Option<Arc<dyn Compressor>>`.

---

### P1b — Error Recovery

**Status:** `[x] done`
**Commit:** `feat(core): error recovery — retry, empty-response nudge, fallback model`

**What it does:**
- **Rate limit retry:** on HTTP 429, exponential backoff with jitter,
  up to `max_retries` attempts (default 4), configurable `retry_base_ms`
- **Empty response nudge:** when the model returns an empty string with no
  tool calls, inject a synthetic user message:
  `"Your previous response was empty. Please provide your answer."` and retry
  the turn (up to 3 times, then surface error)
- **Dropped tool call detection:** when the model returns a `finish_reason`
  of `tool_calls` but zero tool calls in the response, inject a nudge and retry
- **Fallback model:** if a provider error occurs and `config.fallback_model`
  is set, rebuild the provider with the fallback model and retry once
- **Stream interruption:** if the SSE stream closes mid-response without a
  `Done` event, issue a continuation prompt:
  `"Please continue your previous response from where you left off."`

**Config:**
```toml
[retry]
max_retries    = 4
retry_base_ms  = 500    # base delay for exponential backoff
fallback_model = ""     # e.g. "openai/gpt-4o-mini" — tried on terminal provider failure
```

---

## Priority 2 — Makes helios meaningfully better than a raw API call

These features are what separate an agent framework from a thin wrapper.

### P2a — System Prompt SHA-256 Dedup

**Status:** `[x] done`
**Commit:** `feat(core): system prompt content-addressing — SHA-256 dedup, cache-stable resume`

**What it does:**
- New `system_prompts` table in SQLite:
  `(hash TEXT PRIMARY KEY, content TEXT NOT NULL, created_at REAL)`
- `SessionStore::upsert_system_prompt(content)` → returns SHA-256 hex hash
- `sessions` table gains a `system_prompt_hash TEXT` column (in addition to
  keeping the inline `system_prompt` column for backwards compat)
- On session resume: `load_system_prompt(hash)` fetches the exact bytes that
  were used in the original session — guaranteeing a byte-stable prompt cache
  hit on Anthropic and OpenAI prefix-cached models
- If the hash is missing (old session without dedup): fall back to rebuilt prompt
- Multiple sessions with identical system prompts share one row in
  `system_prompts` — saves disk space at scale

**Why this matters economically:** Anthropic charges ~10× less for cache-read
tokens vs input tokens. A 10,000-token system prompt over 100 turns = $3.00
uncached vs $0.03 cached. The invariant guarantees the cache hit.

---

### P2b — Background Skill Review (Real Self-Improvement)

**Status:** `[x] done`
**Commit:** `feat(skills): background review — post-session LLM skill generation`

**What it does:**
- `BackgroundReviewer` in `helios-skills` — spawned as a detached tokio task
  after every completed session
- Makes one LLM call using a cheap model (same provider, same or cheaper model):
  `"Given this conversation, is there a reusable procedure worth capturing
   as a skill? If yes, produce a SKILL.md. If no, say NO_SKILL."`
- If the model says yes: calls `SkillWriteTool::run()` with the generated content
- If a skill with that name already exists: patches it (increments version,
  merges new knowledge into body)
- Records the creation/patch in `UsageMap` (`patch_count++`, `created_by=agent`)
- Non-blocking: fires and forgets in a tokio::spawn, never blocks the REPL

**The difference from before:** Before, `maybe_run_curator()` only managed
lifecycle (stale → archive). Now the agent actively generates new skills.
This is what "self-improving" actually means.

---

### P2c — FTS5 Session Search

**Status:** `[x] done`
**Commit:** `feat(core): FTS5 full-text search on session history + session_search tool`

**What it does:**
- New `messages_fts` FTS5 virtual table (unicode61 tokenizer) on the `messages`
  table, maintained by INSERT/UPDATE/DELETE triggers
- `SessionStore::search_messages(query, limit)` — BM25-ranked full-text search
  returning `(session_id, role, content_snippet, relevance_score)`
- `SessionSearchTool` in `helios-tools`:
  - tool name: `session_search`
  - args: `query` (required), `limit` (default 10), `session_id` (optional — restrict to one session)
  - returns ranked results with session IDs, timestamps, and content snippets
- Registered in `helios-cli` when `modules.tools = true`

**Why this matters:** "What did I tell you about my database schema three weeks
ago?" Without session search, the agent has no memory of past sessions. With it,
every past conversation becomes part of its accessible knowledge.

---

## Priority 3 — Production-ready quality

### P3a — Per-Model Cost Tracking

**Status:** `[x] done`
**Commit:** `feat(core): per-model usage table + cost estimation`

**What it does:**
- New `session_model_usage` table:
  `(session_id, model, provider, prompt_tokens, completion_tokens,
    cache_read_tokens, cache_write_tokens, api_calls, estimated_cost_usd)`
- `PricingTable` — hardcoded per-million-token rates for common models
  (gpt-4o, claude-opus/sonnet/haiku, llama3, etc.), falls back to 0 for unknown
- Updated after every turn in `Agent::run()`
- `helios --usage` subcommand: print cost breakdown for a session or last N sessions
- Token counts + cost shown in REPL exit summary

---

### P3b — Tool Guardrails

**Status:** `[x] done`
**Commit:** `feat(tools): tool guardrails — interactive approval for dangerous commands`

**What it does:**
- `GuardrailPolicy` enum in `helios-core`:
  `Auto` (always run), `AskOnDangerous` (default), `AskAlways`, `DenyAll`
- Dangerous pattern detection for the `terminal` tool:
  `rm -rf`, `DROP TABLE`, `format`, `del /f /s`, `:(){:|:&}` (fork bomb),
  `chmod 777`, `sudo`, direct writes to `/etc/`, `/System/`, `HKLM\` etc.
- When a dangerous command is detected: print warning + prompt user Y/n in REPL
- In non-interactive (one-shot) mode: dangerous commands are blocked unless
  `--yolo` flag is passed
- Policy configurable in `config.toml`:
  ```toml
  [guardrails]
  policy = "ask_on_dangerous"  # auto | ask_on_dangerous | ask_always | deny_all
  ```

---

### P3c — Message Sanitization

**Status:** `[x] done`
**Commit:** `feat(core): message sanitization — surrogate chars, malformed tool args`

**What it does:**
- `sanitize_messages(messages)` runs before every API call in `Agent::build_wire_messages()`
- **Surrogate character repair:** replaces lone UTF-16 surrogates (U+D800–U+DFFF)
  with `\uFFFD` — these appear from some providers and cause JSON parse errors
- **Tool argument JSON repair:** if `FunctionCall.arguments` is not valid JSON,
  attempts to extract the JSON object via regex before giving up
- **Empty content guard:** assistant messages with empty content string but
  tool_calls present: set content to `null` (Anthropic rejects `""` + tool_calls)
- **Tool result truncation in history:** tool results > 40K chars in the history
  are replaced with a truncation notice before sending (prevents context blowup
  from large file reads that happened 10 turns ago)

---

## Priority 4 — Platform and ecosystem

### P4a — Telegram Gateway

**Status:** `[x] done`
**Commit:** `feat(gateway): Telegram adapter — bot token, webhook/polling, multi-session`

**What it does:**
- `helios-gateway` crate implements the `Platform` trait
- `TelegramAdapter`:
  - Long-polling via Telegram Bot API (`getUpdates`)
  - One helios `Session` per Telegram `chat_id` — persisted in `gateway_routing`
    table (new in `helios-core` store)
  - Streaming: accumulates text deltas and edits the last Telegram message
    every 500ms (configurable `edit_interval_ms`)
  - Commands: `/start` (new session), `/reset` (clear history), `/session` (show ID)
  - Tool execution visible as "thinking..." message that gets replaced with result
- `gateway_routing` table: `(platform TEXT, chat_key TEXT, session_id TEXT, model TEXT)`
- Config: `TELEGRAM_BOT_TOKEN` env var or `config.toml [gateway.telegram]`
- Run: `helios gateway telegram`

---

### P4b — Subagent Delegation

**Status:** `[x] done`
**Commit:** `feat(managed): subagent delegation — IterationBudget, delegate tool`

**What it does:**
- `IterationBudget` in `helios-managed` — `Arc<AtomicUsize>` shared between
  parent and child agents; child cannot consume more than its allocated slice
- `DelegateTask` tool: args `task`, `model` (optional cheaper model), `budget`
  (max iterations), `tools` (tool whitelist)
- Creates a child `Agent` with:
  - New isolated `Session` (fresh UUID, fresh history)
  - Shared provider (same credentials)
  - Restricted `ToolRouter` (only whitelisted tools)
  - `IterationBudget` capped at parent's remaining / 2
- Child runs synchronously inside the parent's tool dispatch
- Returns child's final text response as the tool result
- Parent continues with the delegation result in its context

---

### P4c — Cron Scheduler

**Status:** `[x] done`
**Commit:** `feat(cron): scheduled task runner — cron expressions, persistent jobs`

**What it does:**
- `CronJob` struct: `id`, `schedule` (cron expression), `prompt`, `model`,
  `created_at`, `last_run`, `next_run`, `enabled`
- `cron_jobs` SQLite table in helios-core store
- `CronScheduler` — tokio task that wakes up every minute, checks for due jobs,
  runs them as one-shot agent turns
- CLI:
  - `helios cron add "0 8 * * *" "Summarise my tasks for today"`
  - `helios cron list`
  - `helios cron remove <id>`
  - `helios cron run <id>` (run immediately, one-shot)

---

### P4d — Additional Providers

**Status:** `[x] done`
**Commit:** `feat(provider): add Google Gemini + Groq providers`

**What it does:**
- `GeminiProvider` — Google Gemini API (REST, not SDK), native streaming via
  `streamGenerateContent`, handles `thinkingConfig` for Gemini 2.5 Pro thinking
- `GroqProvider` — Groq's OpenAI-compatible API at `api.groq.com/openai/v1`
  (thin wrapper over `OpenAIProvider` with Groq-specific config)
- Auto-detect: `GEMINI_API_KEY` → gemini, `GROQ_API_KEY` → groq
- Default models: gemini → `gemini-2.5-flash`, groq → `llama-3.3-70b-versatile`

---

## Implementation principles

### 1. The core loop stays lean
`helios-core/src/agent.rs` should stay under ~500 lines. New capabilities
(compression, error recovery, sanitization) are injected as trait objects or
called as pure functions — not wired directly into the loop.

### 2. Every feature is opt-out, not opt-in where possible
Context compression: enabled by default (would have been disabled = bug).
Error recovery: always on.
Guardrails: `ask_on_dangerous` by default.
Cost tracking: always on (just a table write).
Skills background review: enabled when `modules.skills = true`.

### 3. No new binary dependencies for P1/P2
Context compression reuses the `Provider` trait already in place.
FTS5 is built into SQLite (bundled). SHA-256 is already a workspace dep.
Error recovery is pure logic. No new crates for P1/P2.

### 4. The 15× startup advantage must not regress
Benchmark after every P4 feature. If cold-start exceeds 100ms, investigate.

### 5. Commit after every feature
Every item in this document maps to exactly one `git commit`. The commit
message matches the heading (e.g. `feat(core): context compression`).

---

## Schema evolution

```
v1 (current)   — sessions, messages, compression_locks
v2 (P2a)       — + system_prompts, + sessions.system_prompt_hash
v3 (P2c)       — + messages_fts (FTS5 virtual table + triggers)
v4 (P3a)       — + session_model_usage
v4 (P4a)       — + gateway_routing
v4 (P4c)       — + cron_jobs
```

All migrations are additive (`CREATE TABLE IF NOT EXISTS`, `ALTER TABLE ADD COLUMN`).
No destructive changes. Old DBs open fine on new versions.

---

## Progress tracker

| Item | Priority | Status |
|------|----------|--------|
| Context compression | P1a | `[ ]` |
| Error recovery | P1b | `[ ]` |
| System prompt SHA-256 dedup | P2a | `[ ]` |
| Background skill review | P2b | `[ ]` |
| FTS5 session search | P2c | `[ ]` |
| Per-model cost tracking | P3a | `[ ]` |
| Tool guardrails | P3b | `[ ]` |
| Message sanitization | P3c | `[ ]` |
| Telegram gateway | P4a | `[ ]` |
| Subagent delegation | P4b | `[ ]` |
| Cron scheduler | P4c | `[ ]` |
| Gemini + Groq providers | P4d | `[ ]` |
