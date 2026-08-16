# Contributing

helios-agent is a Rust workspace. Here's how to get oriented and make changes.

---

## Setup

```sh
# Prerequisites: Rust stable (1.94+), Python 3.11+ (for benchmarks)
rustup update stable
cargo build --release

# Verify the binary works
./target/release/helios --list
```

---

## Project structure

```
helios-agent/
  crates/             -- 11 Rust crates (one responsibility each)
  benchmarks/         -- Python benchmark suite (benchmarks/run.py)
  docs/               -- This documentation
  examples/tools/     -- Example MCP plugin scripts
  config.example.toml -- Annotated config reference
  ROADMAP.md          -- What was built and why
```

See [docs/architecture.md](architecture.md) for a full breakdown of every crate.

---

## Key invariants to preserve

### 1. helios-core stays lean

`helios-core/src/agent.rs` is the agent loop kernel. It must not import
anything from `helios-config`, `helios-provider`, `helios-tools`, etc.
Everything is injected. The loop file should stay under ~600 lines.

If you need to add a new agent behavior, ask: can it be expressed as a
trait injection? If yes, define the trait in `helios-core` and implement
it in a leaf crate.

### 2. Stdout is clean

Model answer text goes to stdout. Everything else (logs, tool status, REPL
prompts, iter counters) goes to stderr.

```rust
// CORRECT
print!("{text}");   // model answer, streaming
eprintln!("[tool] {name}");  // tool status

// WRONG -- breaks `helios "prompt" 2>/dev/null` scripting
println!("[tool] {name}");
```

### 3. System prompt is byte-stable

The system prompt must be identical byte-for-byte across all turns of a
session. Never mutate `session.system_prompt` mid-session. If you need to
add content mid-session (e.g. a skill requested by the user), add it as
a `user` message instead.

This is the most expensive invariant to violate -- one byte change on
Anthropic causes a full prompt cache miss, which at 10K tokens and 100
turns costs $2.97 instead of $0.03.

### 4. Messages are never double-persisted

`SessionStore::flush_messages()` counts existing rows to skip already-
persisted messages. This is idempotent: flushing the same `Vec<Message>`
three times stores each message exactly once.

Do not add a separate persistence mechanism. Do not track persisted
messages by index (fragile -- slicing breaks it). The COUNT(*) approach
is the right one.

### 5. Ephemeral messages never reach SQLite

Recovery nudges, synthetic messages, and anything marked `ephemeral: true`
must not appear in `load_messages()`. `flush_messages()` skips them.

When you add a new internal message type, set `ephemeral: true` if it
should not appear in a resumed session.

---

## Adding a new tool

1. Create `HeliosTool` in the appropriate crate (or inline in `helios-tools`):

```rust
use async_trait::async_trait;
use helios_core::{Tool, ToolSchema};

pub struct MyTool;

#[async_trait]
impl Tool for MyTool {
    fn name(&self)    -> &str { "my_tool" }
    fn toolset(&self) -> &str { "custom" }  // group name for enable/disable

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "my_tool".into(),
            description: "Does something useful".into(),
            parameters:  serde_json::json!({
                "type": "object",
                "properties": {
                    "input": { "type": "string", "description": "The input" }
                },
                "required": ["input"]
            }),
        }
    }

    async fn run(&self, args: serde_json::Value) -> anyhow::Result<String> {
        let input = args["input"].as_str()
            .ok_or_else(|| anyhow::anyhow!("missing: input"))?;
        // ... do work ...
        Ok(serde_json::json!({ "result": "done" }).to_string())
    }
}
```

2. Register in `helios-cli/src/main.rs`:

```rust
if cfg.modules.tools {
    tools.register(MyTool);
}
```

3. Add a test in the same file:

```rust
#[tokio::test]
async fn my_tool_does_the_thing() {
    let t = MyTool;
    let r: serde_json::Value = serde_json::from_str(
        &t.run(serde_json::json!({"input": "hello"})).await.unwrap()
    ).unwrap();
    assert_eq!(r["result"], "done");
}
```

---

## Adding a new provider

1. Create `MyProvider` in `helios-provider/src/myprovider.rs`:

```rust
use std::pin::Pin;
use async_trait::async_trait;
use futures::Stream;
use helios_core::{ChatRequest, Provider, StreamEvent};

pub struct MyProvider { /* credentials, http client */ }

#[async_trait]
impl Provider for MyProvider {
    fn name(&self) -> &str { "myprovider" }

    async fn stream(&self, req: ChatRequest)
        -> anyhow::Result<Pin<Box<dyn Stream<Item=anyhow::Result<StreamEvent>> + Send>>>
    {
        // 1. Convert req.messages to your API's format
        // 2. POST to your API with streaming enabled
        // 3. Parse the response stream into StreamEvents
        // 4. Yield: TextDelta, ThinkingDelta, ToolCallStart,
        //           ToolCallArgsDelta, Done
        todo!()
    }
}
```

2. Re-export in `helios-provider/src/lib.rs`:
```rust
pub mod myprovider;
pub use myprovider::MyProvider;
```

3. Add to `helios-cli/src/main.rs`:
```rust
fn detect_provider(cfg: &Config) -> String {
    // ...
    if std::env::var("MY_API_KEY").is_ok() { return "myprovider".into(); }
    // ...
}

fn default_model(provider: &str) -> &'static str {
    match provider {
        "myprovider" => "my-model-name",
        // ...
    }
}

async fn build_provider(name: &str, api_key: String, base_url: String)
    -> Arc<dyn Provider>
{
    match name {
        "myprovider" => Arc::new(MyProvider::new(api_key)),
        // ...
    }
}
```

---

## Adding a new memory backend

1. Implement `Memory` trait in `helios-memory/src/mybackend.rs`:

```rust
use async_trait::async_trait;
use helios_memory::{Memory, MemoryEntry, MemoryQuery};

pub struct MyBackend { /* connection */ }

#[async_trait]
impl Memory for MyBackend {
    async fn store(&self, entry: MemoryEntry) -> anyhow::Result<()> { todo!() }
    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> { todo!() }
    async fn search(&self, query: MemoryQuery) -> anyhow::Result<Vec<MemoryEntry>> { todo!() }
    async fn delete(&self, key: &str) -> anyhow::Result<()> { todo!() }
}
```

2. Add a variant to `helios-config`:
```rust
pub enum MemoryBackend { Sqlite, Obsidian, External, My }
```

3. Add a match arm in `helios-memory/src/lib.rs`:
```rust
MemoryBackend::My => Arc::new(MyBackend::new(&cfg.memory.path)),
```

---

## Running the tests

```sh
# All tests
cargo test --all

# Specific crate
cargo test -p helios-core
cargo test -p helios-memory

# With output
cargo test -- --nocapture
```

Current test count: 230 unit tests across 8 crates. All pass with zero
warnings on rustc stable.

---

## Running the benchmarks

```sh
# Prerequisites: Python 3.11+, pip install toml
# Needs at least one provider configured (ANTHROPIC_API_KEY, etc.)

# Single suite
py benchmarks/run.py --suite speed
py benchmarks/run.py --suite accuracy

# Head-to-head vs hermes (requires hermes in PATH)
py benchmarks/run.py --compare

# Bedrock free-tier: add inter-call pause
HELIOS_BENCH_PAUSE=5 py benchmarks/run.py --suite toolchain
```

See [docs/benchmarks.md](benchmarks.md) for full results and methodology.

---

## Commit style

Each commit should map to one logical change. The convention:

```
feat(crate):    new capability
fix(crate):     bug fix
refactor(crate):code cleanup, no behavior change
test(crate):    new tests
docs:           documentation changes
chore:          build system, deps, CI
```

Example: `feat(memory): add Obsidian vault backend`

No merge commits. Rebase onto master before opening a PR.

---

## Adding documentation

Docs live in `docs/`. Each file is standalone Markdown.

| File | Content |
|------|---------|
| `architecture.md` | Crate layout, dependency graph, key design decisions |
| `how-it-works.md` | End-to-end walkthrough of a session |
| `benchmarks.md` | Benchmark methodology and results |
| `configuration.md` | Full config reference with all fields |
| `contributing.md` | This file |

When adding a significant new feature, update the relevant doc file.
When the benchmark results change (new provider, new feature), update
`benchmarks.md`.
