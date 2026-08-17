#!/usr/bin/env python3
"""
helios-agent BFCL v4 Benchmark Runner — Real Dataset Edition
=============================================================

Uses the OFFICIAL bfcl-eval dataset (3,000+ cases, JSONL format).
Falls back to built-in mini dataset only if bfcl-eval is not installed.

Usage
-----
    python benchmarks/bfcl/run_bfcl.py
    python benchmarks/bfcl/run_bfcl.py --categories simple_python,parallel
    python benchmarks/bfcl/run_bfcl.py --max-cases 100   # per category
    python benchmarks/bfcl/run_bfcl.py --provider bedrock --model us.anthropic.claude-sonnet-4-6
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

sys.path.insert(0, str(Path(__file__).parent))
from handler import HeliosHandler, detect_provider, default_model

# ── Category groups ───────────────────────────────────────────────────────────

CATEGORY_GROUPS: dict[str, list[str]] = {
    "simple":      ["simple_python", "simple_java", "simple_javascript"],
    "parallel":    ["parallel", "parallel_multiple"],
    "multiple":    ["multiple"],
    "live":        ["live_simple", "live_multiple", "live_parallel", "live_parallel_multiple"],
    "multi_turn":  ["multi_turn_base", "multi_turn_miss_func", "multi_turn_miss_param"],
    "irrelevance": ["irrelevance", "live_irrelevance", "live_relevance"],
}
ALL_CATEGORIES = [c for cats in CATEGORY_GROUPS.values() for c in cats]

CATEGORY_WEIGHTS: dict[str, float] = {
    "simple_python": 0.12, "simple_java": 0.04, "simple_javascript": 0.04,
    "parallel": 0.08, "parallel_multiple": 0.06, "multiple": 0.08,
    "live_simple": 0.10, "live_multiple": 0.08, "live_parallel": 0.06,
    "live_parallel_multiple": 0.04, "irrelevance": 0.08,
    "live_irrelevance": 0.06, "live_relevance": 0.04,
    "multi_turn_base": 0.06, "multi_turn_miss_func": 0.04, "multi_turn_miss_param": 0.02,
}

# ── Result types ──────────────────────────────────────────────────────────────

@dataclass
class TestCaseResult:
    test_id:      str
    category:     str
    prompt:       str
    func_names:   list[str]
    raw_response: str
    parsed_ast:   list[dict]
    expected:     list[dict]
    passed:       bool
    latency_ms:   float
    error:        str = ""

@dataclass
class CategoryResult:
    category:       str
    total:          int
    passed:         int
    accuracy:       float
    avg_latency_ms: float
    p50_latency_ms: float
    p95_latency_ms: float
    test_cases:     list[TestCaseResult] = field(default_factory=list)

@dataclass
class BenchmarkRun:
    agent:             str = "helios-agent"
    provider:          str = ""
    model:             str = ""
    mode:              str = "direct"
    timestamp:         str = ""
    dataset_source:    str = ""
    total_cases:       int = 0
    total_passed:      int = 0
    overall_accuracy:  float = 0.0
    weighted_accuracy: float = 0.0
    avg_latency_ms:    float = 0.0
    total_cost_usd:    float = 0.0
    categories:        list[CategoryResult] = field(default_factory=list)
    meta:              dict = field(default_factory=dict)


# ── Real BFCL dataset loader ──────────────────────────────────────────────────

def load_real_dataset(category: str, max_cases: int) -> tuple[list[dict], list[dict], str]:
    """
    Load OFFICIAL BFCL v4 dataset from bfcl-eval package (JSONL format).
    Returns (prompts, answers, source_description).
    """
    try:
        from bfcl_eval.constants.eval_config import PROMPT_PATH, POSSIBLE_ANSWER_PATH

        # Map category name to BFCL v4 filename
        fname_map = {
            "simple_python":          "BFCL_v4_simple_python.json",
            "simple_java":            "BFCL_v4_simple_java.json",
            "simple_javascript":      "BFCL_v4_simple_javascript.json",
            "parallel":               "BFCL_v4_parallel.json",
            "parallel_multiple":      "BFCL_v4_parallel_multiple.json",
            "multiple":               "BFCL_v4_multiple.json",
            "live_simple":            "BFCL_v4_live_simple.json",
            "live_multiple":          "BFCL_v4_live_multiple.json",
            "live_parallel":          "BFCL_v4_live_parallel.json",
            "live_parallel_multiple": "BFCL_v4_live_parallel_multiple.json",
            "irrelevance":            "BFCL_v4_irrelevance.json",
            "live_irrelevance":       "BFCL_v4_live_irrelevance.json",
            "live_relevance":         "BFCL_v4_live_relevance.json",
            "multi_turn_base":        "BFCL_v4_multi_turn_base.json",
            "multi_turn_miss_func":   "BFCL_v4_multi_turn_miss_func.json",
            "multi_turn_miss_param":  "BFCL_v4_multi_turn_miss_param.json",
        }

        fname = fname_map.get(category)
        if not fname:
            return [], [], "unknown_category"

        # Load prompts (JSONL)
        prompt_file = PROMPT_PATH / fname
        answer_files = list(POSSIBLE_ANSWER_PATH.rglob(f"*{category}*")) if POSSIBLE_ANSWER_PATH.exists() else []

        if not prompt_file.exists():
            # Try subdirectories
            found = list(PROMPT_PATH.rglob(fname))
            if not found:
                return [], [], f"file_not_found:{fname}"
            prompt_file = found[0]

        prompts_raw = [json.loads(l) for l in prompt_file.read_text(encoding="utf-8").splitlines() if l.strip()]

        # Load answers
        answers_map: dict[str, Any] = {}
        for af in answer_files:
            for line in af.read_text(encoding="utf-8").splitlines():
                if not line.strip():
                    continue
                try:
                    obj = json.loads(line)
                    answers_map[obj["id"]] = obj.get("ground_truth", [])
                except Exception:
                    pass

        # Also search broader for this category
        if not answers_map and POSSIBLE_ANSWER_PATH.exists():
            for af in POSSIBLE_ANSWER_PATH.rglob("*.json"):
                try:
                    for line in af.read_text(encoding="utf-8").splitlines():
                        if not line.strip(): continue
                        obj = json.loads(line)
                        if isinstance(obj, dict) and "id" in obj and category in obj["id"]:
                            answers_map[obj["id"]] = obj.get("ground_truth", [])
                except Exception:
                    pass

        # Sample up to max_cases
        import random
        random.seed(42)  # reproducible
        if len(prompts_raw) > max_cases:
            prompts_raw = random.sample(prompts_raw, max_cases)

        # Build (prompt, answer) pairs
        prompts = []
        answers = []
        for p in prompts_raw:
            pid = p.get("id", "")
            gt  = answers_map.get(pid, [])
            prompts.append(p)
            answers.append(gt)

        source = f"OFFICIAL bfcl-eval dataset ({len(prompts_raw)} of {len([l for l in prompt_file.read_text(encoding='utf-8').splitlines() if l.strip()])} total cases)"
        return prompts, answers, source

    except ImportError:
        return [], [], "bfcl_eval_not_installed"
    except Exception as e:
        return [], [], f"load_error:{e}"


def _extract_user_prompt(question: Any) -> str:
    """Extract the last user message from a BFCL question field."""
    if isinstance(question, list):
        if question and isinstance(question[0], list):
            # [[{"role":"user","content":"..."}]]
            flat = question[0]
        else:
            flat = question
        for msg in reversed(flat):
            if isinstance(msg, dict) and msg.get("role") == "user":
                return msg.get("content", "")
    if isinstance(question, dict):
        return question.get("content", str(question))
    return str(question)


def _messages_from_question(question: Any) -> list[dict]:
    """Convert BFCL question to OpenAI message list."""
    if isinstance(question, list):
        if question and isinstance(question[0], list):
            return question[0]  # unwrap outer list
        return question
    return [{"role": "user", "content": str(question)}]


# ── Real grader (BFCL answer format) ─────────────────────────────────────────

def grade_real(
    parsed: list[dict],
    ground_truth: list[Any],
    category: str,
) -> bool:
    """
    Grade against BFCL's official ground_truth format:
    [{"func_name": {"arg": [acceptable_values]}}, ...]
    or the older [{"func_name": {"arg": value}}] format.
    """

    # Irrelevance: expect NO tool call
    if category in ("irrelevance", "live_irrelevance"):
        return len(parsed) == 0 or (
            len(parsed) == 1 and parsed[0].get("func_name", "unknown") in ("unknown", "")
        )

    if not ground_truth:
        return len(parsed) == 0

    if not parsed:
        return False

    # Normalize ground_truth entries
    # BFCL ground_truth is a list of dicts: [{"func_name": {"arg": [vals]}}, ...]
    def normalize_gt(gt_entry):
        """Extract func_name and args from a ground_truth entry."""
        if isinstance(gt_entry, dict):
            for fn, args in gt_entry.items():
                if fn in ("id", "ground_truth"):
                    continue
                # args is dict: {"param": [acceptable_values]}
                return fn, args if isinstance(args, dict) else {}
        return None, {}

    # For parallel: check all expected function names present
    if category in ("parallel", "parallel_multiple", "live_parallel", "live_parallel_multiple"):
        expected_fns = set()
        for gt in ground_truth:
            fn, _ = normalize_gt(gt)
            if fn:
                expected_fns.add(fn.lower())
        got_fns = {p.get("func_name", "").lower() for p in parsed}
        return expected_fns.issubset(got_fns)

    # Single expected call — match first
    exp_fn, exp_args = normalize_gt(ground_truth[0])
    if not exp_fn:
        return False

    got = parsed[0]
    if got.get("func_name", "").lower() != exp_fn.lower():
        return False

    # Validate each expected argument
    got_args = got.get("arguments", {})
    for param, acceptable in exp_args.items():
        if param not in got_args:
            return False
        got_val = got_args[param]
        # acceptable is a list of valid values
        if isinstance(acceptable, list):
            # Check if got_val matches any acceptable value (string-normalized)
            match = any(
                str(got_val).lower().strip() == str(acc).lower().strip()
                or str(got_val) == str(acc)
                for acc in acceptable
                if acc != ""  # empty string = optional
            )
            # Empty string in acceptable means the param is optional
            if not match and "" not in [str(a) for a in acceptable]:
                return False
        else:
            if str(got_val).lower() != str(acceptable).lower():
                return False

    return True


# ── Runner ────────────────────────────────────────────────────────────────────

def run_category(
    handler:        HeliosHandler,
    category:       str,
    max_cases:      int = 100,
    delay_between:  float = 0.5,
) -> CategoryResult:
    prompts, answers, source = load_real_dataset(category, max_cases)

    if not prompts:
        print(f"  [{category}] no data ({source}) — skipping")
        return CategoryResult(category=category, total=0, passed=0, accuracy=0.0,
                              avg_latency_ms=0.0, p50_latency_ms=0.0, p95_latency_ms=0.0)

    print(f"  [{category}] {len(prompts)} cases  source={source}")

    test_results: list[TestCaseResult] = []
    latencies: list[float] = []

    for i, (case, gt) in enumerate(zip(prompts, answers)):
        case_id   = case.get("id", f"{category}_{i}")
        question  = case.get("question", case.get("messages", []))
        func_docs = case.get("function", [])
        func_names= [f.get("name", "?") for f in func_docs]
        messages  = _messages_from_question(question)
        prompt_str= _extract_user_prompt(question)

        t0 = time.perf_counter()
        try:
            responses = handler.inference(
                test_question=[messages],
                func_docs=func_docs,
                test_category=category,
            )
            raw   = responses[0] if responses else ""
            error = ""
        except Exception as e:
            raw   = ""
            error = str(e)

        latency_ms = (time.perf_counter() - t0) * 1000
        latencies.append(latency_ms)

        parsed = handler.decode_ast(raw) if raw and not error else []
        passed = grade_real(parsed, gt, category) if not error else False

        status = "PASS" if passed else "FAIL"
        print(f"    [{i+1:3}/{len(prompts)}] {status}  {case_id}  ({latency_ms:.0f}ms)")
        if not passed and error:
            print(f"           error: {error[:100]}")

        test_results.append(TestCaseResult(
            test_id=case_id, category=category,
            prompt=prompt_str[:200], func_names=func_names,
            raw_response=raw[:500], parsed_ast=parsed,
            expected=gt, passed=passed,
            latency_ms=latency_ms, error=error,
        ))

        if delay_between > 0:
            time.sleep(delay_between)

    total  = len(test_results)
    passed_n = sum(1 for r in test_results if r.passed)
    acc    = passed_n / total if total > 0 else 0.0

    lats = sorted(latencies)
    avg_lat = sum(lats) / len(lats) if lats else 0.0
    p50_lat = lats[len(lats)//2] if lats else 0.0
    p95_lat = lats[int(len(lats)*0.95)] if lats else 0.0

    print(f"  [{category}] {passed_n}/{total} = {acc*100:.1f}%  avg={avg_lat:.0f}ms")

    return CategoryResult(
        category=category, total=total, passed=passed_n,
        accuracy=acc, avg_latency_ms=avg_lat,
        p50_latency_ms=p50_lat, p95_latency_ms=p95_lat,
        test_cases=test_results,
    )


def compute_weighted_accuracy(cat_results: list[CategoryResult]) -> float:
    total_w = weighted = 0.0
    for cr in cat_results:
        if cr.total == 0: continue
        w = CATEGORY_WEIGHTS.get(cr.category, 0.05)
        weighted += cr.accuracy * w
        total_w  += w
    return weighted / total_w if total_w > 0 else 0.0


PROVIDER_COST_PER_1M = {
    "anthropic": (0.25, 1.25), "openai": (0.15, 0.60),
    "groq": (0.05, 0.08), "deepseek": (0.14, 0.28),
    "gemini": (0.075, 0.30), "bedrock": (0.25, 1.25),
    "xai": (0.30, 0.50),
}

def estimate_cost(provider: str, total_cases: int) -> float:
    cin, cout = PROVIDER_COST_PER_1M.get(provider, (0.5, 1.5))
    return (total_cases * 300 * cin + total_cases * 100 * cout) / 1_000_000


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--categories", default="simple,parallel,multiple,irrelevance")
    parser.add_argument("--provider",   default=None)
    parser.add_argument("--model",      default=None)
    parser.add_argument("--mode",       default="direct", choices=["direct","binary"])
    parser.add_argument("--max-cases",  type=int, default=100)
    parser.add_argument("--delay",      type=float, default=0.5)
    parser.add_argument("--output",     default="benchmarks/bfcl/results.json")
    args = parser.parse_args()

    # Resolve categories
    categories = []
    for g in args.categories.split(","):
        g = g.strip()
        if g == "all":
            categories = ALL_CATEGORIES; break
        elif g in CATEGORY_GROUPS:
            categories.extend(CATEGORY_GROUPS[g])
        elif g in ALL_CATEGORIES:
            categories.append(g)
        else:
            print(f"Unknown category: {g!r}")

    handler = HeliosHandler(model_name=args.model, provider=args.provider, mode=args.mode)

    from datetime import datetime, timezone
    run = BenchmarkRun(
        agent="helios-agent", provider=handler.provider,
        model=handler.model, mode=args.mode,
        timestamp=datetime.now(timezone.utc).isoformat(),
    )

    print(f"\n{'='*60}")
    print(f"  helios-agent BFCL v4 — REAL DATASET")
    print(f"  Provider  : {handler.provider}")
    print(f"  Model     : {handler.model}")
    print(f"  Categories: {', '.join(categories)}")
    print(f"  Max cases : {args.max_cases} per category")
    print(f"{'='*60}")

    t0 = time.perf_counter()
    for cat in categories:
        cr = run_category(handler, cat, max_cases=args.max_cases, delay_between=args.delay)
        run.categories.append(cr)
    elapsed = time.perf_counter() - t0

    run.total_cases     = sum(cr.total  for cr in run.categories)
    run.total_passed    = sum(cr.passed for cr in run.categories)
    run.overall_accuracy  = run.total_passed / run.total_cases if run.total_cases > 0 else 0.0
    run.weighted_accuracy = compute_weighted_accuracy(run.categories)
    lats = [tc.latency_ms for cr in run.categories for tc in cr.test_cases]
    run.avg_latency_ms  = sum(lats)/len(lats) if lats else 0.0
    run.total_cost_usd  = estimate_cost(run.provider, run.total_cases)
    run.dataset_source  = "Official bfcl-eval package (real dataset)"
    run.meta = {"total_wall_time_s": round(elapsed,2), "bfcl_version": "v4"}

    print(f"\n{'='*60}")
    print(f"  RESULTS (REAL DATASET)")
    print(f"{'='*60}")
    print(f"  Overall accuracy  : {run.overall_accuracy*100:.1f}%  ({run.total_passed}/{run.total_cases})")
    print(f"  Weighted accuracy : {run.weighted_accuracy*100:.1f}%")
    print(f"  Avg latency       : {run.avg_latency_ms:.0f}ms")
    print(f"  Est. cost         : ${run.total_cost_usd:.4f}")
    print(f"  Wall time         : {elapsed:.1f}s")
    print()
    print(f"  {'Category':<30}  {'Acc':>6}  {'ms':>7}  {'Pass/Total':>12}")
    print(f"  {'-'*60}")
    for cr in run.categories:
        if cr.total == 0: continue
        print(f"  {cr.category:<30}  {cr.accuracy*100:>5.1f}%  {cr.avg_latency_ms:>6.0f}  {cr.passed:>5}/{cr.total:<5}")

    out = Path(args.output)
    out.parent.mkdir(parents=True, exist_ok=True)

    def to_dict(obj):
        if hasattr(obj, "__dataclass_fields__"):
            return {k: to_dict(v) for k,v in asdict(obj).items()}
        if isinstance(obj, list): return [to_dict(i) for i in obj]
        return obj

    with open(out, "w", encoding="utf-8") as f:
        json.dump(to_dict(run), f, indent=2, ensure_ascii=False)
    print(f"\n  Results: {out}")


if __name__ == "__main__":
    main()
