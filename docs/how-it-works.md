# How helios works

A walkthrough of what happens from the moment you type `helios "do this task"`
to when you see the answer.

---

## The full lifecycle of a one-shot session

```
helios "Write a Rust function that reverses a string"
```

### 1. Process startup (45ms)

The binary starts. It does four things before any LLM work:

1. **Tracing init** -- `tracing_subscriber::fmt().with_writer(stderr)` --
   all log lines go to stderr. Your terminal shows them; a pipe/script only
   sees the clean answer on stdout.

2. **Config load** -- `~/.helios/config.toml` is read. If it doesn't exist,
   defaults are used (provider auto-detected from env vars).

3. **Provider construction** -- `build_provider()` checks env vars in order:
   `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY`,
   `GROQ_API_KEY`, then `~/.aws/credentials` (Bedrock), then falls back to
   Ollama at `localhost:11434`.

4. **Session store** -- `SessionStore::open(~/.helios/state.db)` opens the
   SQLite database (WAL mode). `run_migrations()` adds any new columns from
   the current schema version.

### 2. Tool registration

The tool router is populated based on `config.modules`:

```
modules.tools = true (default):
  + TerminalTool     -- sh -c / cmd /C, timeout, workdir
  + ReadFileTool     -- line offset + limit slicing
  + WriteFileTool    -- auto-creates parent dirs, append mode
  + WebSearchTool    -- reqwest, HTML strip, 20K cap
  + SessionSearchTool -- FTS5 BM25 search across all history

modules.memory = true (if enabled):
  + MemoryStoreTool, MemoryRecallTool, MemorySearchTool, MemoryDeleteTool

modules.skills = true (if enabled):
  + SkillWriteTool   -- writes ~/.helios/skills/<name>.md

modules.mcp = true (if enabled):
  + discover_subprocess_tools(~/.helios/tools/) -- probes each script
```

Each tool implements one trait:

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;              // "terminal", "read_file", etc.
    fn schema(&self) -> ToolSchema;      // JSON Schema for parameters
    fn available(&self) -> bool { true } // hide tool when false (TTL-cached)
    async fn run(&self, args: Value) -> anyhow::Result<String>;
}
```

### 3. System prompt assembly

`build_system_prompt()` concatenates:

```
"You are Helios, a helpful AI assistant with access to tools.
Be concise and direct. When you use tools, briefly explain what you are doing.

Date: 2026-08-15 14:30
OS: windows"

[optional memory block -- if modules.memory = true and memories exist]
"## Memory
- [preference] editor: neovim
- [fact] project/stack: Rust + Axum"

[optional skills block -- if modules.skills = true and skills exist]
"## Available Skills
Use the `skill_write` tool to create or improve skills after tasks.

- **git-pr-workflow**: How to create and review GitHub pull requests [git, github]
- **python-venv-setup**: Create Python virtual environments [python, setup]"
```

The assembled prompt is SHA-256 hashed and stored in the `system_prompts`
table. On session resume, the exact original bytes are retrieved -- guaranteeing
a byte-stable cache hit on Anthropic (10x cheaper cache-read tokens).

### 4. The agent loop

```
Agent::run(session, "Write a Rust function that reverses a string", on_event)
```

**Iteration 1:**

The agent hasn't seen this question yet. It builds the wire messages:

```json
[
  {"role": "system", "content": "<assembled system prompt>"},
  {"role": "user",   "content": "Write a Rust function that reverses a string"}
]
```

Before the API call, `maybe_compress()` checks: is estimated token count
above 75% of the context window? No (this is a short conversation). Skip.

`sanitize_messages()` runs: any surrogate characters in content? Any malformed
tool call arguments? No. Skip.

`provider.stream(req)` fires the API call. The stream begins:

```
TextDelta("Here")
TextDelta(" is")
TextDelta(" a")
TextDelta(" Rust")
TextDelta(" function")
...
Done { finish_reason: "stop", usage: { prompt_tokens: 150, completion_tokens: 80 } }
```

Each `TextDelta` triggers `on_event(TextDelta)` which calls `print!("{text}")` --
the answer streams to stdout in real time.

No tool calls in the response. `turn.tool_calls.is_empty()` = true.

```
session.messages.push(Message::assistant("Here is a Rust function..."))
on_event(Done)  -->  println!() [adds newline after streaming text]
break
```

**DB flush:**
```
flush_messages(session_id, messages)  -- writes the 2 messages to SQLite
update_session_activity(input=150, output=80)
```

### 5. Background tasks (on exit)

```
maybe_run_background(cfg, session, provider, model)
  |
  |-- tokio::spawn Curator::run()
  |     -> scan ~/.helios/skills/, archive skills unused >90 days
  |
  |-- tokio::spawn BackgroundReviewer::run()
        -> build transcript from session.messages
        -> one LLM call: "Should a SKILL.md be created for this?"
        -> if yes: write ~/.helios/skills/<name>.md
        -> record in .usage.json
```

Both tasks are `await`ed before process exit -- so skills are written before
the terminal returns to your prompt.

---

## What happens on a tool-use turn

```
helios "List all .rs files in the current directory"
```

**Iteration 1:**

The model sees the tools in the schema and decides to use `terminal`:

```
TextDelta("I'll list all Rust files")  --> streaming to stdout
ToolCallStart { index: 0, id: "call_1", name: "terminal" }
ToolCallArgsDelta { index: 0, fragment: '{"command":"find . -name' }
ToolCallArgsDelta { index: 0, fragment: '\"*.rs\""}' }
Done { finish_reason: "tool_calls", ... }
```

`collect_stream()` accumulates the partial tool call into:
```
ToolCall { id: "call_1", function: { name: "terminal", arguments: '{"command":"find . -name \"*.rs\""}' } }
```

`finalize_tool_calls()` validates the JSON. Good.

`session.messages.push(Message::assistant("I'll list all Rust files", Some([call_1])))`

Tool dispatch:
```
on_event(ToolStart { name: "terminal", args: '{"command":"find . ..."}' })
  --> stderr: "[tool] terminal {"command":"find . -name \"*.rs\""}"

ToolRouter::dispatch("terminal", {"command": "find . -name \"*.rs\""})
  --> TerminalTool::run() --> sh -c 'find . -name "*.rs"' --> ["src/main.rs", "src/lib.rs", ...]

on_event(ToolDone { name: "terminal", result_len: 156 })
  --> stderr: "       -> terminal done (156 chars)"

session.messages.push(Message::tool_result("call_1", "terminal", "{\"stdout\":\"src/main.rs\n...\"}"))
```

**Iteration 2:**

Wire messages now include the tool result. The model generates a final response:

```
TextDelta("I found 3 Rust files:\n- src/main.rs\n- src/lib.rs\n- src/tests.rs")
Done { finish_reason: "stop" }
```

This text streams to stdout. Loop ends.

---

## The Provider trait — how SSE streaming works

Every provider produces a `Pin<Box<dyn Stream<Item=Result<StreamEvent>> + Send>>`.

The OpenAI-compat provider parses Server-Sent Events line by line:

```
data: {"choices":[{"delta":{"content":"Hello"},"finish_reason":null}]}
data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"terminal","arguments":"{\"command\":"}}]},"finish_reason":null}]}
data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":200}}
data: [DONE]
```

This becomes:
```
StreamEvent::TextDelta("Hello")
StreamEvent::ToolCallStart { index: 0, id: "call_0", name: "terminal" }
StreamEvent::ToolCallArgsDelta { index: 0, fragment: "{\"command\":" }
StreamEvent::Done { finish_reason: "tool_calls", usage: ... }
```

`collect_stream()` accumulates these into a `TurnResult` with text + partial
tool call accumulators indexed by `index`.

---

## How error recovery works

If the Bedrock provider returns a service error mid-session:

```
provider.stream(req).await  -->  Err("Bedrock error: service error")
```

`classify_error()` maps `"service error"` to `FailoverReason::ProviderError`.

`should_retry(ProviderError, attempt=1, max_retries=4)` returns `true`.

`sleep_backoff(ProviderError, attempt=1, base_ms=500)`:
- delay = 500ms * 2^0 * 0.85 = 425ms
- `tokio::time::sleep(425ms).await`

Retry attempt 2. If it fails again: 1.2s, 3.4s, 9.6s. After 4 attempts,
if `fallback_model` is configured, try once more with that model. Otherwise
surface the error.

For a rate limit (HTTP 429), the same logic applies but with a longer base
delay (1000ms instead of 500ms).

---

## How context compression works

On a long session where the history grows large:

```
maybe_compress(compressor, config, store, session_id, system_prompt, &mut messages)
```

1. **Estimate tokens**: `TokenEstimator::estimate(system_prompt, messages)`
   = `(all_chars) / 3.5` -- roughly ±15% accurate.

2. **Check threshold**: if `estimated < 0.75 * 200_000` (default), skip.

3. **Acquire lock**: `store.acquire_compression_lock(session_id, 120s)`
   -- prevents two processes compressing the same session concurrently.

4. **Identify compressible window**:
   - Protect first `anchor_first * 2 = 6` messages (3 turns)
   - Protect last `anchor_last * 2 = 16` messages (8 turns)
   - Middle = everything else

5. **Summarize**: call the auxiliary LLM (same provider, same or cheaper model):

   ```
   "You are summarising an AI conversation for context compression.
   Produce a concise summary (max 400 words) capturing:
   - Key facts, decisions, and conclusions reached
   - Files or code that were created or modified
   - Tasks completed and their outcomes
   [transcript of middle messages]"
   ```

6. **Replace**: middle messages become one ephemeral `Message::system` with
   `[Summary of prior conversation]\n{summary text}`.

7. **Release lock** and continue.

The compressed session has far fewer tokens but retains all critical context.
The summary message is marked `ephemeral: true` -- it's never persisted to
SQLite, so the original messages remain in the DB for resume purposes.

---

## How the self-improvement loop works

After every completed session:

```
BackgroundReviewer {
    messages: [(role, content), ...],  // from session.messages
    provider: Arc<dyn Provider>,
    model: "same-or-cheaper",
}
.run().await
```

1. Build a transcript of up to 30 messages, 300 chars each.

2. One LLM call with this prompt:
   ```
   "You are reviewing a recent AI assistant conversation to decide if a
   reusable SKILL.md should be created or updated.

   A skill is only worth creating if it describes a REUSABLE PROCEDURE
   that would help in future tasks (not a one-off answer).

   [transcript]

   Decision:
   - If NO skill is needed, respond with exactly: NO_SKILL
   - If a skill SHOULD be created, respond with a complete SKILL.md..."
   ```

3. If response is `NO_SKILL`: done.

4. If response is a SKILL.md:
   - Parse front-matter (name, description, version, tags, body)
   - Check if `~/.helios/skills/<name>.md` already exists
   - If exists: read current version, set new version = current + 1
   - Call `SkillWriteTool::run(name, description, tags, body, version)`
   - Record `use_count++` in `.usage.json`

5. On next session with `modules.skills = true`:
   - `SkillLoader::load_active()` scans `~/.helios/skills/`
   - Finds the new skill, adds its `prompt_line()` to the system prompt
   - The model now "knows" the procedure without being explicitly told

This is what "self-improving" actually means -- not just the agent being able
to write skills on demand, but skills being generated passively after every
non-trivial session.
