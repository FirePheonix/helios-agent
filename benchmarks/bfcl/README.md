# helios-agent BFCL v4 Benchmark

Evaluates **helios-agent** on the [Berkeley Function Calling Leaderboard v4](https://gorilla.cs.berkeley.edu/leaderboard.html) and generates a full MDX report renderable as HTML.

## Quick start

```bash
# From the helios-agent root directory

# Quickest: simple + parallel categories, ~2 min, ~$0.01
python benchmarks/bfcl/run_full_benchmark.py --quick --html

# Default: simple + parallel + multiple + irrelevance, ~5 min
python benchmarks/bfcl/run_full_benchmark.py --html

# Full: all categories, ~20 min
python benchmarks/bfcl/run_full_benchmark.py --full --html

# Force a specific provider/model
python benchmarks/bfcl/run_full_benchmark.py --provider groq --model llama-3.3-70b-versatile --html
```

## What it produces

| File | Description |
|---|---|
| `benchmarks/bfcl/results.json` | Raw results (all test cases, scores, latencies) |
| `benchmarks/bfcl/report.mdx` | Full MDX report — embed in Next.js / Gatsby / Astro |
| `benchmarks/bfcl/report.html` | Standalone HTML — open in any browser |

## Requirements

```bash
pip install requests          # required
pip install bfcl-eval         # optional — gives full 3000+ case dataset
pip install boto3             # optional — only needed for Bedrock provider
```

Set your provider API key in the environment:

```bash
export ANTHROPIC_API_KEY=sk-...       # Anthropic Claude
export OPENAI_API_KEY=sk-...          # OpenAI
export GROQ_API_KEY=gsk_...           # Groq (free tier available)
export DEEPSEEK_API_KEY=sk-...        # DeepSeek
export GEMINI_API_KEY=AIza...         # Google Gemini
export XAI_API_KEY=xai-...            # xAI / Grok
# or configure AWS credentials for Bedrock
```

## Test categories

| Group | Categories | What it tests |
|---|---|---|
| `simple` | simple_python, simple_java, simple_javascript | Single function call with correct args |
| `parallel` | parallel, parallel_multiple | Multiple simultaneous function calls |
| `multiple` | multiple | Choosing between multiple available functions |
| `live` | live_simple, live_multiple, live_parallel, live_parallel_multiple | Real user-contributed test cases |
| `irrelevance` | irrelevance, live_irrelevance | Model should NOT call any function |
| `multi_turn` | multi_turn_base, multi_turn_miss_func, multi_turn_miss_param | Multi-turn conversations with tool history |

## Architecture

```
benchmarks/bfcl/
├── handler.py              ← helios BFCL model handler (direct API + binary proxy modes)
├── run_bfcl.py             ← benchmark runner (loads dataset, calls handler, grades results)
├── generate_report.py      ← MDX + HTML report generator with Chart.js visualisations
├── run_full_benchmark.py   ← one-command orchestrator (install deps → run → report)
└── README.md               ← this file
```

## Report features

The generated `.mdx` / `.html` report includes:

- **Executive summary** with pass/fail verdict
- **KPI cards**: overall accuracy, weighted accuracy, avg latency, estimated cost
- **Radar chart**: accuracy across all categories
- **Bar chart**: pass/fail counts per category
- **Latency distribution**: avg / p50 / p95 per category + full percentile table
- **Leaderboard comparison**: helios vs published BFCL v4 scores for Claude, GPT-4o, Gemini, Groq, DeepSeek
- **Per-test detail tables**: every test case with prompt, functions, result, latency
- **Methodology section**: grading logic, setup, how to reproduce

## Modes

**Direct mode** (default): Calls the configured provider API directly from Python. Fast, no binary overhead.

**Binary mode**: Routes prompts through the compiled `helios.exe` binary. Tests the full stack end-to-end.

```bash
python benchmarks/bfcl/run_full_benchmark.py --mode binary
```

## Smoke test (handler only)

```bash
python benchmarks/bfcl/handler.py
# Should print: PASS  location='San Francisco, CA'  unit='celsius'
```
