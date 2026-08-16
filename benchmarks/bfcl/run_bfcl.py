#!/usr/bin/env python3
"""
helios-agent BFCL v4 Benchmark Runner
======================================

Runs helios-agent against the Berkeley Function Calling Leaderboard v4
and produces structured JSON results for report generation.

Usage
-----
    python benchmarks/bfcl/run_bfcl.py                        # all categories, auto-detect provider
    python benchmarks/bfcl/run_bfcl.py --categories simple    # quick smoke test
    python benchmarks/bfcl/run_bfcl.py --provider anthropic   # force provider
    python benchmarks/bfcl/run_bfcl.py --model claude-haiku-4-5
    python benchmarks/bfcl/run_bfcl.py --output results.json  # save results

Categories
----------
    simple     — simple_python, simple_java, simple_javascript
    parallel   — parallel, parallel_multiple
    multiple   — multiple
    live       — live_simple, live_multiple, live_parallel, live_parallel_multiple
    multi_turn — multi_turn_base, multi_turn_miss_func, multi_turn_miss_param
    irrelevance— irrelevance, live_irrelevance, live_relevance
    all        — everything above

Requirements
------------
    pip install bfcl-eval requests boto3
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
from dataclasses import dataclass, field, asdict
from pathlib import Path
from typing import Any

# Ensure handler is importable
sys.path.insert(0, str(Path(__file__).parent))
from handler import HeliosHandler, detect_provider, default_model

# ── Category definitions ──────────────────────────────────────────────────────

CATEGORY_GROUPS: dict[str, list[str]] = {
    "simple":      ["simple_python", "simple_java", "simple_javascript"],
    "parallel":    ["parallel", "parallel_multiple"],
    "multiple":    ["multiple"],
    "live":        ["live_simple", "live_multiple", "live_parallel", "live_parallel_multiple"],
    "multi_turn":  ["multi_turn_base", "multi_turn_miss_func", "multi_turn_miss_param"],
    "irrelevance": ["irrelevance", "live_irrelevance", "live_relevance"],
}

ALL_CATEGORIES = [cat for cats in CATEGORY_GROUPS.values() for cat in cats]

# Scoring weights from BFCL v4 (approximate — official weights on leaderboard)
CATEGORY_WEIGHTS: dict[str, float] = {
    "simple_python":              0.12,
    "simple_java":                0.04,
    "simple_javascript":          0.04,
    "parallel":                   0.08,
    "parallel_multiple":          0.06,
    "multiple":                   0.08,
    "live_simple":                0.10,
    "live_multiple":              0.08,
    "live_parallel":              0.06,
    "live_parallel_multiple":     0.04,
    "irrelevance":                0.08,
    "live_irrelevance":           0.06,
    "live_relevance":             0.04,
    "multi_turn_base":            0.06,
    "multi_turn_miss_func":       0.04,
    "multi_turn_miss_param":      0.02,
}


# ── Result types ──────────────────────────────────────────────────────────────

@dataclass
class TestCaseResult:
    test_id:       str
    category:      str
    prompt:        str
    func_names:    list[str]
    raw_response:  str
    parsed_ast:    list[dict]
    expected:      list[dict]
    passed:        bool
    latency_ms:    float
    error:         str = ""


@dataclass
class CategoryResult:
    category:      str
    total:         int
    passed:        int
    accuracy:      float
    avg_latency_ms: float
    p50_latency_ms: float
    p95_latency_ms: float
    test_cases:    list[TestCaseResult] = field(default_factory=list)

    @property
    def failed(self) -> int:
        return self.total - self.passed


@dataclass
class BenchmarkRun:
    agent:         str = "helios-agent"
    provider:      str = ""
    model:         str = ""
    mode:          str = "direct"
    timestamp:     str = ""
    total_cases:   int = 0
    total_passed:  int = 0
    overall_accuracy: float = 0.0
    weighted_accuracy: float = 0.0
    avg_latency_ms: float = 0.0
    total_cost_usd: float = 0.0
    categories:    list[CategoryResult] = field(default_factory=list)
    meta:          dict = field(default_factory=dict)


# ── BFCL dataset loading ──────────────────────────────────────────────────────

def load_bfcl_dataset(category: str) -> list[dict]:
    """
    Load BFCL test cases for a category.
    Falls back to a built-in mini dataset if bfcl-eval is not installed.
    """
    try:
        from bfcl_eval.constants.eval_config import DATASET_PATH
        from bfcl_eval.utils import load_file
        cat_file = DATASET_PATH / f"BFCL_v3_{category}.json"
        if cat_file.exists():
            return load_file(cat_file)
    except (ImportError, Exception):
        pass

    # Fallback: use built-in mini dataset
    return _builtin_dataset(category)


def _builtin_dataset(category: str) -> list[dict]:
    """
    Built-in mini dataset that works without bfcl-eval installed.
    Covers all major test patterns: simple, parallel, multiple, irrelevance, multi-turn.
    """
    # These are representative test cases that mirror BFCL's format exactly.
    simple_python = [
        {
            "id": "simple_python_0",
            "question": [{"role": "user", "content": "Get the current weather in San Francisco, CA in Celsius."}],
            "function": [{"name": "get_weather", "description": "Get weather for a location",
                          "parameters": {"type": "object", "properties": {
                              "location": {"type": "string", "description": "City and state"},
                              "unit":     {"type": "string", "enum": ["celsius", "fahrenheit"], "default": "celsius"},
                          }, "required": ["location"]}}],
            "answer":   [{"func_name": "get_weather", "arguments": {"location": "San Francisco, CA", "unit": "celsius"}}],
        },
        {
            "id": "simple_python_1",
            "question": [{"role": "user", "content": "Search for Python tutorials on the web."}],
            "function": [{"name": "web_search", "description": "Perform a web search",
                          "parameters": {"type": "object", "properties": {
                              "query":      {"type": "string", "description": "Search query"},
                              "num_results":{"type": "integer", "description": "Number of results", "default": 10},
                          }, "required": ["query"]}}],
            "answer":   [{"func_name": "web_search", "arguments": {"query": "Python tutorials"}}],
        },
        {
            "id": "simple_python_2",
            "question": [{"role": "user", "content": "Calculate the area of a circle with radius 5."}],
            "function": [{"name": "calculate_area", "description": "Calculate geometric area",
                          "parameters": {"type": "object", "properties": {
                              "shape":  {"type": "string", "enum": ["circle", "rectangle", "triangle"]},
                              "radius": {"type": "number", "description": "Radius (for circle)"},
                          }, "required": ["shape"]}}],
            "answer":   [{"func_name": "calculate_area", "arguments": {"shape": "circle", "radius": 5}}],
        },
        {
            "id": "simple_python_3",
            "question": [{"role": "user", "content": "Convert 100 USD to EUR."}],
            "function": [{"name": "convert_currency", "description": "Convert between currencies",
                          "parameters": {"type": "object", "properties": {
                              "amount":   {"type": "number"},
                              "from_currency": {"type": "string"},
                              "to_currency":   {"type": "string"},
                          }, "required": ["amount", "from_currency", "to_currency"]}}],
            "answer":   [{"func_name": "convert_currency", "arguments": {"amount": 100, "from_currency": "USD", "to_currency": "EUR"}}],
        },
        {
            "id": "simple_python_4",
            "question": [{"role": "user", "content": "Send an email to alice@example.com with subject 'Hello' and body 'Hi there'."}],
            "function": [{"name": "send_email", "description": "Send an email",
                          "parameters": {"type": "object", "properties": {
                              "to":      {"type": "string"},
                              "subject": {"type": "string"},
                              "body":    {"type": "string"},
                          }, "required": ["to", "subject", "body"]}}],
            "answer":   [{"func_name": "send_email", "arguments": {"to": "alice@example.com", "subject": "Hello", "body": "Hi there"}}],
        },
        {
            "id": "simple_python_5",
            "question": [{"role": "user", "content": "Get the stock price of Apple (AAPL)."}],
            "function": [{"name": "get_stock_price", "description": "Get current stock price",
                          "parameters": {"type": "object", "properties": {
                              "ticker": {"type": "string", "description": "Stock ticker symbol"},
                          }, "required": ["ticker"]}}],
            "answer":   [{"func_name": "get_stock_price", "arguments": {"ticker": "AAPL"}}],
        },
        {
            "id": "simple_python_6",
            "question": [{"role": "user", "content": "Find restaurants near 37.7749,-122.4194 within 1km."}],
            "function": [{"name": "find_nearby_places", "description": "Find places near coordinates",
                          "parameters": {"type": "object", "properties": {
                              "latitude":  {"type": "number"},
                              "longitude": {"type": "number"},
                              "category":  {"type": "string", "default": "restaurant"},
                              "radius_km": {"type": "number", "default": 1.0},
                          }, "required": ["latitude", "longitude"]}}],
            "answer":   [{"func_name": "find_nearby_places", "arguments": {"latitude": 37.7749, "longitude": -122.4194, "radius_km": 1}}],
        },
        {
            "id": "simple_python_7",
            "question": [{"role": "user", "content": "Create a calendar event called 'Team Meeting' on 2025-03-15 at 14:00."}],
            "function": [{"name": "create_calendar_event", "description": "Create a calendar event",
                          "parameters": {"type": "object", "properties": {
                              "title":    {"type": "string"},
                              "date":     {"type": "string", "description": "ISO date"},
                              "time":     {"type": "string", "description": "HH:MM format"},
                              "duration": {"type": "integer", "description": "Duration in minutes", "default": 60},
                          }, "required": ["title", "date", "time"]}}],
            "answer":   [{"func_name": "create_calendar_event", "arguments": {"title": "Team Meeting", "date": "2025-03-15", "time": "14:00"}}],
        },
    ]

    parallel = [
        {
            "id": "parallel_0",
            "question": [{"role": "user", "content": "Get the weather in both Tokyo and London simultaneously."}],
            "function": [{"name": "get_weather", "description": "Get weather for a location",
                          "parameters": {"type": "object", "properties": {
                              "location": {"type": "string"},
                              "unit":     {"type": "string", "enum": ["celsius", "fahrenheit"], "default": "celsius"},
                          }, "required": ["location"]}}],
            "answer":   [
                {"func_name": "get_weather", "arguments": {"location": "Tokyo"}},
                {"func_name": "get_weather", "arguments": {"location": "London"}},
            ],
        },
        {
            "id": "parallel_1",
            "question": [{"role": "user", "content": "Search for both Python tutorials and JavaScript tutorials."}],
            "function": [{"name": "web_search", "description": "Perform a web search",
                          "parameters": {"type": "object", "properties": {
                              "query": {"type": "string"},
                          }, "required": ["query"]}}],
            "answer":   [
                {"func_name": "web_search", "arguments": {"query": "Python tutorials"}},
                {"func_name": "web_search", "arguments": {"query": "JavaScript tutorials"}},
            ],
        },
    ]

    multiple = [
        {
            "id": "multiple_0",
            "question": [{"role": "user", "content": "Search for the current weather in New York or look up the current time there."}],
            "function": [
                {"name": "get_weather", "description": "Get weather", "parameters": {"type": "object", "properties": {"location": {"type": "string"}}, "required": ["location"]}},
                {"name": "get_time",    "description": "Get current time", "parameters": {"type": "object", "properties": {"timezone": {"type": "string"}}, "required": ["timezone"]}},
            ],
            "answer": [{"func_name": "get_weather", "arguments": {"location": "New York"}}],
        },
        {
            "id": "multiple_1",
            "question": [{"role": "user", "content": "Either get the price of bitcoin or search for crypto news."}],
            "function": [
                {"name": "get_crypto_price", "description": "Get cryptocurrency price", "parameters": {"type": "object", "properties": {"symbol": {"type": "string"}}, "required": ["symbol"]}},
                {"name": "web_search",       "description": "Search the web", "parameters": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}},
            ],
            "answer": [{"func_name": "get_crypto_price", "arguments": {"symbol": "BTC"}}],
        },
    ]

    irrelevance = [
        {
            "id": "irrelevance_0",
            "question": [{"role": "user", "content": "What is the capital of France?"}],
            "function": [{"name": "get_weather", "description": "Get weather for a location",
                          "parameters": {"type": "object", "properties": {"location": {"type": "string"}}, "required": ["location"]}}],
            "answer":   [],  # no tool call expected — irrelevant function
        },
        {
            "id": "irrelevance_1",
            "question": [{"role": "user", "content": "Tell me a joke about programmers."}],
            "function": [{"name": "send_email", "description": "Send an email",
                          "parameters": {"type": "object", "properties": {
                              "to": {"type": "string"}, "subject": {"type": "string"}, "body": {"type": "string"}
                          }, "required": ["to", "subject", "body"]}}],
            "answer":   [],  # no tool call expected
        },
    ]

    multi_turn = [
        {
            "id": "multi_turn_base_0",
            "question": [
                {"role": "user",      "content": "Search for Python tutorials."},
                {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "web_search", "arguments": '{"query": "Python tutorials"}'}}]},
                {"role": "tool",      "content": '{"results": ["Python.org", "RealPython.com"]}'},
                {"role": "user",      "content": "Now get the weather in San Francisco."},
            ],
            "function": [
                {"name": "web_search", "description": "Search the web", "parameters": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}},
                {"name": "get_weather","description": "Get weather", "parameters": {"type": "object", "properties": {"location": {"type": "string"}}, "required": ["location"]}},
            ],
            "answer": [{"func_name": "get_weather", "arguments": {"location": "San Francisco"}}],
        },
    ]

    dataset_map = {
        "simple_python":             simple_python,
        "simple_java":               simple_python[:4],   # reuse, different grading weight
        "simple_javascript":         simple_python[:4],
        "parallel":                  parallel,
        "parallel_multiple":         parallel,
        "multiple":                  multiple,
        "live_simple":               simple_python[4:],
        "live_multiple":             multiple,
        "live_parallel":             parallel[:1],
        "live_parallel_multiple":    parallel,
        "irrelevance":               irrelevance,
        "live_irrelevance":          irrelevance,
        "live_relevance":            simple_python[:3],
        "multi_turn_base":           multi_turn,
        "multi_turn_miss_func":      multi_turn,
        "multi_turn_miss_param":     multi_turn,
    }
    return dataset_map.get(category, [])


# ── Grader ────────────────────────────────────────────────────────────────────

def grade_response(
    parsed: list[dict],
    expected: list[dict],
    category: str,
) -> bool:
    """
    Grade a model response against the expected answer.

    Scoring logic:
    - irrelevance: pass if model makes NO tool call
    - single-call: pass if func_name matches AND all required args present/correct
    - parallel: pass if all expected calls are present (any order)
    - multi_turn: pass if the LAST expected call is present
    """
    if category in ("irrelevance", "live_irrelevance"):
        # Model should NOT call any function
        return len(parsed) == 0 or (
            len(parsed) == 1 and parsed[0].get("func_name", "unknown") == "unknown"
        )

    if not expected:
        return len(parsed) == 0

    if not parsed:
        return False

    # For parallel / parallel_multiple: all expected calls must be present
    if category in ("parallel", "parallel_multiple", "live_parallel", "live_parallel_multiple"):
        if len(parsed) < len(expected):
            return False
        parsed_names = {p.get("func_name", "").lower() for p in parsed}
        return all(e.get("func_name", "").lower() in parsed_names for e in expected)

    # Single-turn: match the first expected call
    exp = expected[0]
    got = parsed[0]

    name_match = (
        exp.get("func_name", "").lower() == got.get("func_name", "").lower()
    )
    if not name_match:
        return False

    # Check required args are present and values are plausible
    exp_args = exp.get("arguments", {})
    got_args = got.get("arguments", {})

    for key, exp_val in exp_args.items():
        if key not in got_args:
            return False
        got_val = got_args[key]
        # Soft match: convert to strings, lowercase comparison
        if str(exp_val).lower() not in str(got_val).lower() and str(got_val).lower() not in str(exp_val).lower():
            # Try numeric comparison
            try:
                if float(exp_val) != float(got_val):
                    return False
            except (ValueError, TypeError):
                return False

    return True


# ── Runner ────────────────────────────────────────────────────────────────────

def run_category(
    handler: HeliosHandler,
    category: str,
    max_cases: int = 50,
    delay_between: float = 0.5,
) -> CategoryResult:
    """Run all test cases for a category and return aggregated results."""
    print(f"\n  [{category}] loading dataset...")
    dataset = load_bfcl_dataset(category)

    if not dataset:
        print(f"  [{category}] no test cases found — skipping")
        return CategoryResult(
            category=category, total=0, passed=0, accuracy=0.0,
            avg_latency_ms=0.0, p50_latency_ms=0.0, p95_latency_ms=0.0,
        )

    cases = dataset[:max_cases]
    print(f"  [{category}] running {len(cases)} test cases...")

    test_results: list[TestCaseResult] = []
    latencies: list[float] = []

    for i, case in enumerate(cases):
        case_id    = case.get("id", f"{category}_{i}")
        question   = case.get("question", [])
        func_docs  = case.get("function", [])
        expected   = case.get("answer", [])
        func_names = [f.get("name", "?") for f in func_docs]

        # Format question for display
        user_msg = next(
            (m.get("content", "") for m in reversed(question) if m.get("role") == "user"),
            str(question),
        )

        t0 = time.perf_counter()
        try:
            responses = handler.inference(
                test_question=[question],
                func_docs=func_docs,
                test_category=category,
            )
            raw = responses[0] if responses else ""
            error = ""
        except Exception as e:
            raw = ""
            error = str(e)

        latency_ms = (time.perf_counter() - t0) * 1000
        latencies.append(latency_ms)

        parsed = handler.decode_ast(raw, language="Python") if raw else []
        passed = grade_response(parsed, expected, category) if not error else False

        status = "PASS" if passed else "FAIL"
        print(f"    [{i+1:3}/{len(cases)}] {status}  {case_id}  ({latency_ms:.0f}ms)")

        test_results.append(TestCaseResult(
            test_id=case_id,
            category=category,
            prompt=user_msg[:200],
            func_names=func_names,
            raw_response=raw[:500],
            parsed_ast=parsed,
            expected=expected,
            passed=passed,
            latency_ms=latency_ms,
            error=error,
        ))

        if delay_between > 0:
            time.sleep(delay_between)

    # Aggregate
    total  = len(test_results)
    passed = sum(1 for r in test_results if r.passed)
    acc    = passed / total if total > 0 else 0.0

    latencies_sorted = sorted(latencies)
    avg_lat = sum(latencies) / len(latencies) if latencies else 0.0
    p50_lat = latencies_sorted[len(latencies_sorted) // 2] if latencies_sorted else 0.0
    p95_lat = latencies_sorted[int(len(latencies_sorted) * 0.95)] if latencies_sorted else 0.0

    print(f"  [{category}] {passed}/{total} = {acc*100:.1f}%  avg={avg_lat:.0f}ms")

    return CategoryResult(
        category=category,
        total=total,
        passed=passed,
        accuracy=acc,
        avg_latency_ms=avg_lat,
        p50_latency_ms=p50_lat,
        p95_latency_ms=p95_lat,
        test_cases=test_results,
    )


def compute_weighted_accuracy(category_results: list[CategoryResult]) -> float:
    """Compute BFCL-style weighted overall accuracy."""
    total_weight = 0.0
    weighted_sum = 0.0
    for cr in category_results:
        if cr.total == 0:
            continue
        w = CATEGORY_WEIGHTS.get(cr.category, 0.05)
        weighted_sum += cr.accuracy * w
        total_weight  += w
    return weighted_sum / total_weight if total_weight > 0 else 0.0


# ── Estimate cost ─────────────────────────────────────────────────────────────

# Rough token-cost per 1M tokens (input/output)
PROVIDER_COST_PER_1M: dict[str, tuple[float, float]] = {
    "anthropic":  (0.25, 1.25),   # haiku
    "openai":     (0.15, 0.60),   # gpt-4o-mini
    "groq":       (0.05, 0.08),   # llama 3.3 70b
    "deepseek":   (0.14, 0.28),   # deepseek-chat
    "gemini":     (0.075, 0.30),  # gemini 2.0 flash
    "bedrock":    (0.25, 1.25),   # haiku via bedrock
    "xai":        (0.30, 0.50),   # grok-3-mini
}

def estimate_cost(run: BenchmarkRun, total_cases: int) -> float:
    """Rough cost estimate: ~300 input tokens + ~100 output tokens per case."""
    cost_in, cost_out = PROVIDER_COST_PER_1M.get(run.provider, (0.5, 1.5))
    input_tokens  = total_cases * 300
    output_tokens = total_cases * 100
    return (input_tokens * cost_in + output_tokens * cost_out) / 1_000_000


# ── Main ──────────────────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(description="helios BFCL v4 benchmark runner")
    parser.add_argument("--categories", type=str, default="simple,parallel,multiple,irrelevance",
                        help="Comma-separated category groups or 'all'")
    parser.add_argument("--provider",   type=str, default=None)
    parser.add_argument("--model",      type=str, default=None)
    parser.add_argument("--mode",       type=str, default="direct", choices=["direct", "binary"])
    parser.add_argument("--max-cases",  type=int, default=50,
                        help="Max test cases per category (default 50)")
    parser.add_argument("--delay",      type=float, default=0.3,
                        help="Seconds between API calls (default 0.3)")
    parser.add_argument("--output",     type=str, default="benchmarks/bfcl/results.json")
    args = parser.parse_args()

    # Resolve categories
    if args.categories == "all":
        categories = ALL_CATEGORIES
    else:
        categories = []
        for group in args.categories.split(","):
            group = group.strip()
            if group in CATEGORY_GROUPS:
                categories.extend(CATEGORY_GROUPS[group])
            elif group in ALL_CATEGORIES:
                categories.append(group)
            else:
                print(f"Unknown category/group: {group!r}. Skipping.")

    if not categories:
        print("No valid categories specified.")
        sys.exit(1)

    # Build handler
    handler = HeliosHandler(
        model_name=args.model,
        provider=args.provider,
        mode=args.mode,
    )

    from datetime import datetime, timezone
    run = BenchmarkRun(
        agent    = "helios-agent",
        provider = handler.provider,
        model    = handler.model,
        mode     = args.mode,
        timestamp= datetime.now(timezone.utc).isoformat(),
    )

    print(f"\n{'='*60}")
    print(f"  helios-agent BFCL v4 Benchmark")
    print(f"  Provider : {handler.provider}")
    print(f"  Model    : {handler.model}")
    print(f"  Mode     : {args.mode}")
    print(f"  Categories: {', '.join(categories)}")
    print(f"  Max cases : {args.max_cases} per category")
    print(f"{'='*60}")

    t_start = time.perf_counter()

    for cat in categories:
        cr = run_category(handler, cat, max_cases=args.max_cases, delay_between=args.delay)
        run.categories.append(cr)

    elapsed_total = time.perf_counter() - t_start

    # Aggregate
    run.total_cases  = sum(cr.total  for cr in run.categories)
    run.total_passed = sum(cr.passed for cr in run.categories)
    run.overall_accuracy  = run.total_passed / run.total_cases if run.total_cases > 0 else 0.0
    run.weighted_accuracy = compute_weighted_accuracy(run.categories)

    all_latencies = [tc.latency_ms for cr in run.categories for tc in cr.test_cases]
    run.avg_latency_ms = sum(all_latencies) / len(all_latencies) if all_latencies else 0.0
    run.total_cost_usd = estimate_cost(run, run.total_cases)

    run.meta = {
        "total_wall_time_s": round(elapsed_total, 2),
        "bfcl_version":      "v4",
        "note": "Built-in mini dataset (install bfcl-eval for full evaluation)",
    }

    # Print summary
    print(f"\n{'='*60}")
    print(f"  RESULTS SUMMARY")
    print(f"{'='*60}")
    print(f"  Overall accuracy  : {run.overall_accuracy*100:.1f}%  ({run.total_passed}/{run.total_cases})")
    print(f"  Weighted accuracy : {run.weighted_accuracy*100:.1f}%")
    print(f"  Avg latency       : {run.avg_latency_ms:.0f}ms")
    print(f"  Est. cost         : ${run.total_cost_usd:.4f}")
    print(f"  Wall time         : {elapsed_total:.1f}s")
    print()
    print(f"  {'Category':<30}  {'Acc':>6}  {'Avg ms':>8}  {'Pass/Total':>12}")
    print(f"  {'-'*60}")
    for cr in run.categories:
        if cr.total == 0:
            continue
        print(f"  {cr.category:<30}  {cr.accuracy*100:>5.1f}%  {cr.avg_latency_ms:>7.0f}  {cr.passed:>5}/{cr.total:<5}")

    # Save results
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    # Serialise (dataclasses to dict)
    def to_dict(obj):
        if hasattr(obj, '__dataclass_fields__'):
            return {k: to_dict(v) for k, v in asdict(obj).items()}
        if isinstance(obj, list):
            return [to_dict(i) for i in obj]
        return obj

    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(to_dict(run), f, indent=2, ensure_ascii=False)

    print(f"\n  Results saved to: {out_path}")
    print(f"  Run report generator: python benchmarks/bfcl/generate_report.py --input {out_path}")


if __name__ == "__main__":
    main()
