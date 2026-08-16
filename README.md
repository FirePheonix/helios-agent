# hermes-rust

A lightweight, extensible AI agent written in Rust.

## Architecture

```
hermes-core         — agent loop, traits, session store (SQLite)
hermes-providers    — OpenAI-compat + native Anthropic providers  
hermes-tools        — built-in tools: terminal, file I/O, web fetch
hermes-plugin-host  — attach external tools via subprocess JSON-RPC
hermes-cli          — interactive REPL + one-shot binary
```

## Build

```bash
cargo build --release
# binary at: target/release/hermes
```

## Config

Create `~/.hermes/config.toml`:

```toml
provider = "openai"          # openai | anthropic | ollama | openrouter | custom
model    = "gpt-4o"
api_key  = "sk-..."          # or set OPENAI_API_KEY env var

# For Ollama (local):
# provider = "ollama"
# base_url = "http://localhost:11434"
# model    = "llama3.2"

# For Anthropic:
# provider = "anthropic"
# api_key  = "sk-ant-..."   # or set ANTHROPIC_API_KEY

max_iterations = 50
max_tokens     = 8192

# Directory scanned for plugin tools at startup
plugin_dir = ""              # default: ~/.hermes/tools/
```

## Usage

```bash
# Interactive session
hermes

# One-shot
hermes "list all .rs files in the current directory"

# Specify model
hermes -m claude-opus-4-5 --provider anthropic

# Resume a session
hermes --list                  # show recent sessions
hermes --resume <session-id>

# Env vars (override config)
OPENAI_API_KEY=sk-... hermes
HERMES_PROVIDER=ollama HERMES_MODEL=llama3.2 hermes
HERMES_LOG=debug hermes        # verbose logging
```

## Plugin Tools

Drop any script into `~/.hermes/tools/` and it will be auto-discovered.

The protocol: your script reads one JSON-RPC request from stdin, writes
one JSON-RPC response to stdout, then exits.

### Python example (`~/.hermes/tools/weather.py`):

```python
#!/usr/bin/env python3
import sys, json, urllib.request

SCHEMA = {
    "name": "weather",
    "description": "Get current weather for a city",
    "parameters": {
        "type": "object",
        "properties": {
            "city": {"type": "string", "description": "City name"}
        },
        "required": ["city"]
    }
}

for line in sys.stdin:
    req = json.loads(line.strip())
    if req["method"] == "schema":
        print(json.dumps({"id": req["id"], "result": json.dumps(SCHEMA)}), flush=True)
    elif req["method"] == "execute":
        city = req["params"].get("city", "London")
        url  = f"https://wttr.in/{city}?format=j1"
        try:
            with urllib.request.urlopen(url, timeout=10) as r:
                data = json.loads(r.read())
            temp = data["current_condition"][0]["temp_C"]
            desc = data["current_condition"][0]["weatherDesc"][0]["value"]
            result = {"city": city, "temp_c": temp, "description": desc}
        except Exception as e:
            result = {"error": str(e)}
        print(json.dumps({"id": req["id"], "result": json.dumps(result)}), flush=True)
```

Make it executable: `chmod +x ~/.hermes/tools/weather.py`

## Built-in Tools

| Tool         | Description                                          |
|--------------|------------------------------------------------------|
| `terminal`   | Run shell commands (stdout, stderr, exit code)       |
| `read_file`  | Read file contents (with optional offset/limit)      |
| `write_file` | Write or append to files (creates parent dirs)       |
| `web_fetch`  | Fetch a URL and return its text content              |

## Extending

### Add a native Rust tool

```rust
use hermes_core::{Tool, ToolSchema};
use async_trait::async_trait;

struct MyTool;

#[async_trait]
impl Tool for MyTool {
    fn name(&self) -> &str { "my_tool" }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name:        "my_tool".into(),
            description: "Does something".into(),
            parameters:  serde_json::json!({
                "type": "object",
                "properties": {
                    "input": {"type": "string"}
                },
                "required": ["input"]
            }),
        }
    }
    async fn run(&self, args: serde_json::Value) -> anyhow::Result<String> {
        let input = args["input"].as_str().unwrap_or("");
        Ok(serde_json::json!({"result": input.to_uppercase()}).to_string())
    }
}

// Register it:
router.register(MyTool);
```

### Add a new provider

```rust
use hermes_core::{Provider, ChatRequest, StreamEvent};
use async_trait::async_trait;

struct MyProvider;

#[async_trait]
impl Provider for MyProvider {
    fn name(&self) -> &str { "my-provider" }
    async fn stream(&self, req: ChatRequest)
        -> anyhow::Result<std::pin::Pin<Box<dyn futures::Stream<Item=anyhow::Result<StreamEvent>> + Send>>>
    {
        // Call your API, return an SSE stream
        todo!()
    }
}
```