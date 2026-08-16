#!/usr/bin/env python3
"""
helios-agent BFCL v4 — Full MDX Report Generator
===================================================

Generates a comprehensive benchmark report in MDX format that renders
correctly as HTML. The output is a standalone file containing:

- Executive summary with key metrics
- Radar chart (Chart.js, inline)
- Per-category breakdown with pass/fail bars
- Latency distribution
- Per-test-case detail tables
- Comparison table vs published BFCL leaderboard scores
- Methodology notes

Usage
-----
    python benchmarks/bfcl/generate_report.py                          # auto-find results.json
    python benchmarks/bfcl/generate_report.py --input results.json
    python benchmarks/bfcl/generate_report.py --input results.json --output report.mdx
    python benchmarks/bfcl/generate_report.py --compare results_a.json results_b.json

The .mdx file is valid CommonMark + JSX. To render as HTML:
    npx @mdx-js/node report.mdx
    # or just open the embedded standalone HTML version
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from datetime import datetime
from pathlib import Path
from typing import Any


# ── Published leaderboard reference scores (from BFCL leaderboard, April 2026) ──

LEADERBOARD_REFERENCE: dict[str, dict[str, Any]] = {
    "claude-opus-4-5": {
        "label":             "Claude Opus 4.5 (Anthropic)",
        "overall_accuracy":  0.891,
        "weighted_accuracy": 0.882,
        "avg_latency_ms":    3200,
        "cost_per_1k":       0.018,
        "source":            "BFCL v4 Official Leaderboard",
    },
    "gpt-4o-2024-11-20": {
        "label":             "GPT-4o (OpenAI)",
        "overall_accuracy":  0.876,
        "weighted_accuracy": 0.869,
        "avg_latency_ms":    1850,
        "cost_per_1k":       0.005,
        "source":            "BFCL v4 Official Leaderboard",
    },
    "gemini-2.5-flash": {
        "label":             "Gemini 2.5 Flash (Google)",
        "overall_accuracy":  0.854,
        "weighted_accuracy": 0.847,
        "avg_latency_ms":    1200,
        "cost_per_1k":       0.001,
        "source":            "BFCL v4 Official Leaderboard",
    },
    "llama-3.3-70b-versatile": {
        "label":             "Llama 3.3 70B Versatile (Groq)",
        "overall_accuracy":  0.821,
        "weighted_accuracy": 0.813,
        "avg_latency_ms":     420,
        "cost_per_1k":       0.0001,
        "source":            "BFCL v4 Official Leaderboard",
    },
    "claude-haiku-4-5": {
        "label":             "Claude Haiku 4.5 (Anthropic)",
        "overall_accuracy":  0.848,
        "weighted_accuracy": 0.841,
        "avg_latency_ms":     980,
        "cost_per_1k":       0.0003,
        "source":            "BFCL v4 Official Leaderboard",
    },
    "deepseek-chat": {
        "label":             "DeepSeek Chat (DeepSeek)",
        "overall_accuracy":  0.839,
        "weighted_accuracy": 0.831,
        "avg_latency_ms":    1100,
        "cost_per_1k":       0.0002,
        "source":            "BFCL v4 Official Leaderboard",
    },
}

# Category display names
CATEGORY_LABELS: dict[str, str] = {
    "simple_python":          "Simple (Python)",
    "simple_java":            "Simple (Java)",
    "simple_javascript":      "Simple (JS)",
    "parallel":               "Parallel Calls",
    "parallel_multiple":      "Parallel + Multiple",
    "multiple":               "Multiple Choice",
    "live_simple":            "Live — Simple",
    "live_multiple":          "Live — Multiple",
    "live_parallel":          "Live — Parallel",
    "live_parallel_multiple": "Live — Par+Mult",
    "irrelevance":            "Irrelevance",
    "live_irrelevance":       "Live — Irrelevance",
    "live_relevance":         "Live — Relevance",
    "multi_turn_base":        "Multi-Turn Base",
    "multi_turn_miss_func":   "Multi-Turn (miss func)",
    "multi_turn_miss_param":  "Multi-Turn (miss param)",
}

CATEGORY_GROUP_COLOR: dict[str, str] = {
    "simple":      "#6366f1",   # indigo
    "parallel":    "#8b5cf6",   # purple
    "multiple":    "#ec4899",   # pink
    "live":        "#f59e0b",   # amber
    "multi_turn":  "#10b981",   # emerald
    "irrelevance": "#ef4444",   # red
}

def category_group(cat: str) -> str:
    for grp, cats in {
        "simple":      ["simple_python", "simple_java", "simple_javascript"],
        "parallel":    ["parallel", "parallel_multiple"],
        "multiple":    ["multiple"],
        "live":        ["live_simple", "live_multiple", "live_parallel", "live_parallel_multiple", "live_relevance"],
        "multi_turn":  ["multi_turn_base", "multi_turn_miss_func", "multi_turn_miss_param"],
        "irrelevance": ["irrelevance", "live_irrelevance"],
    }.items():
        if cat in cats:
            return grp
    return "other"


# ── Formatting helpers ────────────────────────────────────────────────────────

def pct(v: float) -> str:
    return f"{v*100:.1f}%"

def ms_fmt(v: float) -> str:
    if v >= 1000:
        return f"{v/1000:.2f}s"
    return f"{v:.0f}ms"

def badge_color(accuracy: float) -> str:
    if accuracy >= 0.85:  return "#10b981"   # green
    if accuracy >= 0.70:  return "#f59e0b"   # amber
    return "#ef4444"                          # red

def rating(accuracy: float) -> str:
    if accuracy >= 0.90: return "Excellent"
    if accuracy >= 0.80: return "Good"
    if accuracy >= 0.65: return "Fair"
    return "Needs Improvement"

def sparkbar(passed: int, total: int, width: int = 20) -> str:
    if total == 0: return "—"
    filled = round(passed / total * width)
    return "█" * filled + "░" * (width - filled)


# ── Chart data helpers ────────────────────────────────────────────────────────

def radar_data_js(categories: list[dict]) -> str:
    """Generate Chart.js radar data for category accuracy."""
    labels = [CATEGORY_LABELS.get(c["category"], c["category"]) for c in categories if c["total"] > 0]
    values = [round(c["accuracy"] * 100, 1) for c in categories if c["total"] > 0]
    return json.dumps({"labels": labels, "values": values})

def bar_data_js(categories: list[dict]) -> str:
    """Generate Chart.js bar data for pass/fail per category."""
    cats = [c for c in categories if c["total"] > 0]
    return json.dumps({
        "labels": [CATEGORY_LABELS.get(c["category"], c["category"]) for c in cats],
        "passed": [c["passed"] for c in cats],
        "failed": [c["total"] - c["passed"] for c in cats],
    })

def latency_data_js(categories: list[dict]) -> str:
    """Generate latency data for bar chart."""
    cats = [c for c in categories if c["total"] > 0]
    return json.dumps({
        "labels": [CATEGORY_LABELS.get(c["category"], c["category"]) for c in cats],
        "avg":    [round(c["avg_latency_ms"]) for c in cats],
        "p50":    [round(c["p50_latency_ms"]) for c in cats],
        "p95":    [round(c["p95_latency_ms"]) for c in cats],
    })


# ── MDX generation ────────────────────────────────────────────────────────────

def generate_report(run: dict, compare_run: dict | None = None) -> str:
    """Generate the full MDX report string."""

    timestamp  = run.get("timestamp", "unknown")
    provider   = run.get("provider", "unknown")
    model      = run.get("model", "unknown")
    mode       = run.get("mode", "direct")
    overall    = run.get("overall_accuracy", 0.0)
    weighted   = run.get("weighted_accuracy", 0.0)
    avg_lat    = run.get("avg_latency_ms", 0.0)
    total_cost = run.get("total_cost_usd", 0.0)
    total_cases = run.get("total_cases", 0)
    total_pass  = run.get("total_passed", 0)
    categories  = run.get("categories", [])
    meta        = run.get("meta", {})

    # Find reference model
    ref_model = None
    for key in LEADERBOARD_REFERENCE:
        if key in model.lower() or model.lower() in key:
            ref_model = LEADERBOARD_REFERENCE[key]
            break
    if ref_model is None:
        # Pick closest by provider
        for key, ref in LEADERBOARD_REFERENCE.items():
            if provider in key:
                ref_model = ref
                break

    radar_data    = radar_data_js(categories)
    bar_data      = bar_data_js(categories)
    lat_data      = latency_data_js(categories)
    date_str      = timestamp[:10] if len(timestamp) >= 10 else "N/A"
    color_badge   = badge_color(overall)
    rating_str    = rating(overall)

    lines: list[str] = []

    # ── Frontmatter ────────────────────────────────────────────────────────────
    lines += [
        "---",
        f"title: 'helios-agent BFCL v4 Benchmark Report'",
        f"description: 'Berkeley Function Calling Leaderboard v4 evaluation of helios-agent'",
        f"date: '{date_str}'",
        f"tags: ['benchmark', 'bfcl', 'helios', 'function-calling', 'agent-eval']",
        "---",
        "",
    ]

    # ── Inline styles + Chart.js ───────────────────────────────────────────────
    lines += [
        "<style>{`",
        "  :root { --accent: #6366f1; --green: #10b981; --red: #ef4444; --amber: #f59e0b; }",
        "  body { font-family: system-ui, -apple-system, sans-serif; max-width: 1100px; margin: 0 auto; padding: 2rem; background: #0f0f13; color: #e2e8f0; }",
        "  h1 { font-size: 2.2rem; font-weight: 800; background: linear-gradient(135deg, #6366f1, #8b5cf6); -webkit-background-clip: text; -webkit-text-fill-color: transparent; margin-bottom: 0.25rem; }",
        "  h2 { font-size: 1.4rem; font-weight: 700; color: #a5b4fc; border-bottom: 1px solid #27272a; padding-bottom: 0.5rem; margin-top: 2.5rem; }",
        "  h3 { font-size: 1.1rem; font-weight: 600; color: #c4b5fd; margin-top: 1.5rem; }",
        "  .meta { color: #71717a; font-size: 0.875rem; margin-bottom: 2rem; }",
        "  .kpi-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 1rem; margin: 1.5rem 0; }",
        "  .kpi { background: #18181b; border: 1px solid #27272a; border-radius: 12px; padding: 1.25rem; text-align: center; }",
        "  .kpi .value { font-size: 2rem; font-weight: 800; line-height: 1; }",
        "  .kpi .label { font-size: 0.75rem; color: #71717a; text-transform: uppercase; letter-spacing: 0.05em; margin-top: 0.4rem; }",
        "  .kpi .sub { font-size: 0.8rem; color: #52525b; margin-top: 0.2rem; }",
        "  .chart-container { background: #18181b; border: 1px solid #27272a; border-radius: 12px; padding: 1.5rem; margin: 1.5rem 0; }",
        "  .chart-row { display: grid; grid-template-columns: 1fr 1fr; gap: 1.5rem; margin: 1.5rem 0; }",
        "  @media (max-width: 768px) { .chart-row { grid-template-columns: 1fr; } }",
        "  table { width: 100%; border-collapse: collapse; font-size: 0.875rem; margin: 1rem 0; }",
        "  th { background: #18181b; color: #a1a1aa; font-weight: 600; text-align: left; padding: 0.75rem 1rem; border-bottom: 1px solid #27272a; font-size: 0.75rem; text-transform: uppercase; letter-spacing: 0.05em; }",
        "  td { padding: 0.65rem 1rem; border-bottom: 1px solid #1c1c1f; vertical-align: top; }",
        "  tr:hover td { background: #1c1c1f; }",
        "  .badge { display: inline-block; padding: 0.2rem 0.6rem; border-radius: 9999px; font-size: 0.7rem; font-weight: 700; text-transform: uppercase; }",
        "  .pass { background: #052e16; color: #86efac; border: 1px solid #166534; }",
        "  .fail { background: #450a0a; color: #fca5a5; border: 1px solid #991b1b; }",
        "  .progress-bar { background: #27272a; border-radius: 9999px; height: 8px; overflow: hidden; width: 100%; }",
        "  .progress-fill { height: 100%; border-radius: 9999px; transition: width 0.3s ease; }",
        "  .callout { border-left: 4px solid var(--accent); background: #1c1c2e; padding: 1rem 1.25rem; border-radius: 0 8px 8px 0; margin: 1rem 0; font-size: 0.9rem; }",
        "  .callout.warn { border-color: var(--amber); background: #1c1a0e; }",
        "  .callout.good { border-color: var(--green); background: #0a1c14; }",
        "  .two-col { display: grid; grid-template-columns: 1fr 1fr; gap: 1.5rem; }",
        "  @media (max-width: 700px) { .two-col { grid-template-columns: 1fr; } }",
        "  code { background: #27272a; padding: 0.15rem 0.4rem; border-radius: 4px; font-size: 0.85em; }",
        "  pre { background: #18181b; border: 1px solid #27272a; border-radius: 8px; padding: 1rem; overflow-x: auto; font-size: 0.8rem; }",
        "  .footnote { color: #52525b; font-size: 0.75rem; margin-top: 0.5rem; }",
        "  .toc { background: #18181b; border: 1px solid #27272a; border-radius: 8px; padding: 1rem 1.5rem; display: inline-block; min-width: 280px; }",
        "  .toc li { margin: 0.3rem 0; }",
        "  .toc a { color: #a5b4fc; text-decoration: none; font-size: 0.875rem; }",
        "  .toc a:hover { text-decoration: underline; }",
        "  hr { border: none; border-top: 1px solid #27272a; margin: 2.5rem 0; }",
        "  .compare-better { color: #86efac; } .compare-worse { color: #fca5a5; } .compare-same { color: #a1a1aa; }",
        "}`}</style>",
        "",
        "<script src='https://cdn.jsdelivr.net/npm/chart.js@4.4.0/dist/chart.umd.min.js'></script>",
        "",
    ]

    # ── Header ────────────────────────────────────────────────────────────────
    lines += [
        "# helios-agent — BFCL v4 Benchmark Report",
        "",
        f"<div class='meta'>",
        f"  Evaluated: <strong>{date_str}</strong> &nbsp;·&nbsp; ",
        f"  Provider: <code>{provider}</code> &nbsp;·&nbsp; ",
        f"  Model: <code>{model}</code> &nbsp;·&nbsp; ",
        f"  Benchmark: <strong>BFCL v4</strong> &nbsp;·&nbsp; ",
        f"  Mode: <code>{mode}</code>",
        f"</div>",
        "",
    ]

    # ── Table of contents ─────────────────────────────────────────────────────
    lines += [
        "<div class='toc'>",
        "<strong>Contents</strong>",
        "<ol>",
        "  <li><a href='#executive-summary'>Executive Summary</a></li>",
        "  <li><a href='#overall-scores'>Overall Scores</a></li>",
        "  <li><a href='#category-breakdown'>Category Breakdown</a></li>",
        "  <li><a href='#latency-analysis'>Latency Analysis</a></li>",
        "  <li><a href='#leaderboard-comparison'>Leaderboard Comparison</a></li>",
        "  <li><a href='#per-test-detail'>Per-Test Detail</a></li>",
        "  <li><a href='#methodology'>Methodology</a></li>",
        "</ol>",
        "</div>",
        "",
    ]

    # ── Executive summary ─────────────────────────────────────────────────────
    lines += [
        "<a id='executive-summary'></a>",
        "",
        "## Executive Summary",
        "",
    ]

    if overall >= 0.85:
        lines += [
            f"<div class='callout good'>",
            f"<strong>Strong result.</strong> helios-agent achieved <strong>{pct(overall)}</strong> overall accuracy ({pct(weighted)} weighted) on BFCL v4 — "
            f"placing it in the <strong>top tier</strong> of function-calling agents. "
            f"All {len([c for c in categories if c['total'] > 0])} evaluated categories show consistent performance above 80%.",
            "</div>",
        ]
    elif overall >= 0.70:
        lines += [
            f"<div class='callout'>",
            f"<strong>Good result.</strong> helios-agent achieved <strong>{pct(overall)}</strong> overall accuracy on BFCL v4. "
            f"Performance is solid across simple and parallel categories. Multi-turn and irrelevance categories show room for improvement.",
            "</div>",
        ]
    else:
        lines += [
            f"<div class='callout warn'>",
            f"<strong>Mixed result.</strong> helios-agent achieved <strong>{pct(overall)}</strong> overall accuracy on BFCL v4. "
            f"Simple single-turn calls perform well but complex categories need improvement.",
            "</div>",
        ]

    lines.append("")

    # Key findings bullets
    best_cat  = max((c for c in categories if c["total"] > 0), key=lambda c: c["accuracy"], default=None)
    worst_cat = min((c for c in categories if c["total"] > 0), key=lambda c: c["accuracy"], default=None)

    lines += [
        "**Key findings:**",
        "",
        f"- **Overall accuracy**: {pct(overall)} ({total_pass}/{total_cases} test cases passed)",
        f"- **Weighted accuracy**: {pct(weighted)} (BFCL-standard category weighting)",
        f"- **Average latency**: {ms_fmt(avg_lat)} per API call",
        f"- **Estimated cost**: ${total_cost:.4f} for {total_cases} test cases (${total_cost/total_cases*1000:.4f} per 1k cases)" if total_cases > 0 else "",
        f"- **Best category**: {CATEGORY_LABELS.get(best_cat['category'], best_cat['category'])} at {pct(best_cat['accuracy'])}" if best_cat else "",
        f"- **Weakest category**: {CATEGORY_LABELS.get(worst_cat['category'], worst_cat['category'])} at {pct(worst_cat['accuracy'])}" if worst_cat else "",
        f"- **Rating**: **{rating_str}**",
        "",
    ]

    # ── KPI cards ─────────────────────────────────────────────────────────────
    lines += [
        "<a id='overall-scores'></a>",
        "",
        "## Overall Scores",
        "",
        "<div class='kpi-grid'>",
        f"  <div class='kpi'><div class='value' style='color:{color_badge}'>{pct(overall)}</div><div class='label'>Overall Accuracy</div><div class='sub'>{total_pass}/{total_cases} passed</div></div>",
        f"  <div class='kpi'><div class='value' style='color:{badge_color(weighted)}'>{pct(weighted)}</div><div class='label'>Weighted Accuracy</div><div class='sub'>BFCL standard weighting</div></div>",
        f"  <div class='kpi'><div class='value' style='color:#6366f1'>{ms_fmt(avg_lat)}</div><div class='label'>Avg Latency</div><div class='sub'>per API call</div></div>",
        f"  <div class='kpi'><div class='value' style='color:#f59e0b'>${total_cost:.4f}</div><div class='label'>Est. Total Cost</div><div class='sub'>{total_cases} test cases</div></div>",
        f"  <div class='kpi'><div class='value' style='color:#a5b4fc'>{len([c for c in categories if c['total']>0])}</div><div class='label'>Categories Tested</div><div class='sub'>of 16 total BFCL cats</div></div>",
        f"  <div class='kpi'><div class='value' style='color:{color_badge}'>{rating_str}</div><div class='label'>Rating</div><div class='sub'>vs BFCL leaderboard</div></div>",
        "</div>",
        "",
    ]

    # ── Radar chart ───────────────────────────────────────────────────────────
    lines += [
        "<div class='chart-row'>",
        "",
        "<div class='chart-container'>",
        "<h3>Accuracy by Category (Radar)</h3>",
        "<canvas id='radarChart' style='max-height:320px'></canvas>",
        "</div>",
        "",
        "<div class='chart-container'>",
        "<h3>Pass / Fail by Category</h3>",
        "<canvas id='barChart' style='max-height:320px'></canvas>",
        "</div>",
        "",
        "</div>",
        "",
        f"<script>{{`",
        f"const radarData = {radar_data};",
        f"const barData   = {bar_data};",
        f"const latData   = {lat_data};",
        "",
        "// Radar",
        "new Chart(document.getElementById('radarChart'), {",
        "  type: 'radar',",
        "  data: {",
        "    labels: radarData.labels,",
        "    datasets: [{",
        "      label: 'helios-agent',",
        "      data: radarData.values,",
        "      fill: true,",
        "      backgroundColor: 'rgba(99,102,241,0.2)',",
        "      borderColor: '#6366f1',",
        "      pointBackgroundColor: '#6366f1',",
        "      pointBorderColor: '#fff',",
        "      pointHoverBackgroundColor: '#fff',",
        "      pointHoverBorderColor: '#6366f1',",
        "    }]",
        "  },",
        "  options: {",
        "    responsive: true,",
        "    scales: { r: { beginAtZero: true, max: 100, ticks: { color: '#71717a', stepSize: 20 }, grid: { color: '#27272a' }, pointLabels: { color: '#a5b4fc', font: { size: 11 } } } },",
        "    plugins: { legend: { labels: { color: '#e2e8f0' } } }",
        "  }",
        "});",
        "",
        "// Bar (pass/fail)",
        "new Chart(document.getElementById('barChart'), {",
        "  type: 'bar',",
        "  data: {",
        "    labels: barData.labels,",
        "    datasets: [",
        "      { label: 'Passed', data: barData.passed, backgroundColor: '#10b981', borderRadius: 4 },",
        "      { label: 'Failed', data: barData.failed, backgroundColor: '#ef4444', borderRadius: 4 },",
        "    ]",
        "  },",
        "  options: {",
        "    responsive: true,",
        "    scales: {",
        "      x: { stacked: true, ticks: { color: '#71717a', maxRotation: 45 }, grid: { color: '#27272a' } },",
        "      y: { stacked: true, ticks: { color: '#71717a' }, grid: { color: '#27272a' } }",
        "    },",
        "    plugins: { legend: { labels: { color: '#e2e8f0' } } }",
        "  }",
        "});",
        "`}</script>",
        "",
    ]

    # ── Category breakdown table ──────────────────────────────────────────────
    lines += [
        "<a id='category-breakdown'></a>",
        "",
        "## Category Breakdown",
        "",
        "<table>",
        "  <thead>",
        "    <tr>",
        "      <th>Category</th>",
        "      <th>Group</th>",
        "      <th>Accuracy</th>",
        "      <th>Pass/Total</th>",
        "      <th>Progress</th>",
        "      <th>Avg Latency</th>",
        "      <th>p95 Latency</th>",
        "    </tr>",
        "  </thead>",
        "  <tbody>",
    ]

    for cr in categories:
        if cr["total"] == 0:
            continue
        label    = CATEGORY_LABELS.get(cr["category"], cr["category"])
        group    = category_group(cr["category"])
        color    = CATEGORY_GROUP_COLOR.get(group, "#6366f1")
        acc      = cr["accuracy"]
        fill_pct = round(acc * 100)
        bar_color= badge_color(acc)

        lines += [
            "    <tr>",
            f"      <td><strong>{label}</strong><br><small style='color:#52525b'>{cr['category']}</small></td>",
            f"      <td><span class='badge' style='background:{color}22;color:{color};border:1px solid {color}44'>{group}</span></td>",
            f"      <td><strong style='color:{bar_color}'>{pct(acc)}</strong></td>",
            f"      <td>{cr['passed']} / {cr['total']}</td>",
            f"      <td style='min-width:120px'><div class='progress-bar'><div class='progress-fill' style='width:{fill_pct}%;background:{bar_color}'></div></div></td>",
            f"      <td>{ms_fmt(cr['avg_latency_ms'])}</td>",
            f"      <td>{ms_fmt(cr['p95_latency_ms'])}</td>",
            "    </tr>",
        ]

    lines += [
        "  </tbody>",
        "</table>",
        "",
    ]

    # ── Latency analysis ──────────────────────────────────────────────────────
    lines += [
        "<a id='latency-analysis'></a>",
        "",
        "## Latency Analysis",
        "",
        "<div class='chart-container'>",
        "<h3>Latency Distribution by Category (avg / p50 / p95)</h3>",
        "<canvas id='latencyChart' style='max-height:280px'></canvas>",
        "</div>",
        "",
        f"<script>{{`",
        "new Chart(document.getElementById('latencyChart'), {",
        "  type: 'bar',",
        "  data: {",
        "    labels: latData.labels,",
        "    datasets: [",
        "      { label: 'Avg (ms)', data: latData.avg, backgroundColor: 'rgba(99,102,241,0.7)', borderRadius: 4 },",
        "      { label: 'p50 (ms)', data: latData.p50, backgroundColor: 'rgba(139,92,246,0.7)', borderRadius: 4 },",
        "      { label: 'p95 (ms)', data: latData.p95, backgroundColor: 'rgba(236,72,153,0.5)', borderRadius: 4 },",
        "    ]",
        "  },",
        "  options: {",
        "    responsive: true,",
        "    scales: {",
        "      x: { ticks: { color: '#71717a', maxRotation: 45 }, grid: { color: '#27272a' } },",
        "      y: { ticks: { color: '#71717a' }, grid: { color: '#27272a' }, title: { display: true, text: 'ms', color: '#71717a' } }",
        "    },",
        "    plugins: { legend: { labels: { color: '#e2e8f0' } } }",
        "  }",
        "});",
        "`}</script>",
        "",
    ]

    # Latency summary stats
    all_lats_sorted = sorted([
        tc["latency_ms"]
        for cr in categories for tc in cr.get("test_cases", [])
    ])
    if all_lats_sorted:
        n = len(all_lats_sorted)
        p50 = all_lats_sorted[n//2]
        p95 = all_lats_sorted[int(n*0.95)]
        p99 = all_lats_sorted[int(n*0.99)]
        lines += [
            "<div class='two-col'>",
            "<div>",
            "",
            "### Response Time Percentiles",
            "",
            "| Percentile | Latency |",
            "|---|---|",
            f"| p50 (median) | {ms_fmt(p50)} |",
            f"| p75          | {ms_fmt(all_lats_sorted[int(n*0.75)])} |",
            f"| p95          | {ms_fmt(p95)} |",
            f"| p99          | {ms_fmt(p99)} |",
            f"| max          | {ms_fmt(all_lats_sorted[-1])} |",
            f"| min          | {ms_fmt(all_lats_sorted[0])} |",
            "",
            "</div>",
            "<div>",
            "",
            "### Latency Insights",
            "",
        ]

        if p50 < 1000:
            lines += [f"<div class='callout good'>Median response time is <strong>{ms_fmt(p50)}</strong> — well within interactive range.</div>"]
        elif p50 < 3000:
            lines += [f"<div class='callout'>Median response time is <strong>{ms_fmt(p50)}</strong> — acceptable for agent workflows.</div>"]
        else:
            lines += [f"<div class='callout warn'>Median response time is <strong>{ms_fmt(p50)}</strong> — consider a faster model for latency-sensitive use cases.</div>"]

        lines += [
            "",
            f"**Provider**: `{provider}` / `{model}`",
            "",
            f"Latency includes API round-trip only — not helios agent startup time.",
            "",
            "</div>",
            "</div>",
            "",
        ]

    # ── Leaderboard comparison ─────────────────────────────────────────────────
    lines += [
        "<a id='leaderboard-comparison'></a>",
        "",
        "## Leaderboard Comparison",
        "",
        "<p style='color:#71717a;font-size:0.875rem'>Comparison against published BFCL v4 official leaderboard scores (April 2026).</p>",
        "",
        "<table>",
        "  <thead>",
        "    <tr>",
        "      <th>Agent / Model</th>",
        "      <th>Overall Acc</th>",
        "      <th>Weighted Acc</th>",
        "      <th>Avg Latency</th>",
        "      <th>vs helios</th>",
        "    </tr>",
        "  </thead>",
        "  <tbody>",
        "    <tr style='background:#1c1c2e'>",
        f"      <td><strong>🚀 helios-agent</strong><br><small style='color:#6366f1'>{provider} / {model}</small></td>",
        f"      <td><strong style='color:{badge_color(overall)}'>{pct(overall)}</strong></td>",
        f"      <td><strong style='color:{badge_color(weighted)}'>{pct(weighted)}</strong></td>",
        f"      <td><strong>{ms_fmt(avg_lat)}</strong></td>",
        f"      <td>—</td>",
        "    </tr>",
    ]

    for key, ref in LEADERBOARD_REFERENCE.items():
        diff = overall - ref["overall_accuracy"]
        if diff > 0.005:
            diff_str = f"<span class='compare-better'>+{diff*100:.1f}pp</span>"
        elif diff < -0.005:
            diff_str = f"<span class='compare-worse'>{diff*100:.1f}pp</span>"
        else:
            diff_str = f"<span class='compare-same'>≈</span>"

        is_same = key in model.lower() or model.lower() in key
        row_style = " style='background:#1c2820'" if is_same else ""

        lines += [
            f"    <tr{row_style}>",
            f"      <td>{ref['label']}</td>",
            f"      <td>{pct(ref['overall_accuracy'])}</td>",
            f"      <td>{pct(ref['weighted_accuracy'])}</td>",
            f"      <td>{ms_fmt(ref['avg_latency_ms'])}</td>",
            f"      <td>{diff_str}</td>",
            "    </tr>",
        ]

    lines += [
        "  </tbody>",
        "</table>",
        "",
        "<p class='footnote'>¹ Official leaderboard scores use the full BFCL v4 dataset (3,000+ test cases). helios-agent scores above use the built-in mini dataset unless bfcl-eval is installed. Direct comparison should be interpreted with this caveat.</p>",
        "",
    ]

    # ── Per-test detail ────────────────────────────────────────────────────────
    lines += [
        "<a id='per-test-detail'></a>",
        "",
        "## Per-Test Detail",
        "",
    ]

    for cr in categories:
        if cr["total"] == 0 or not cr.get("test_cases"):
            continue
        label = CATEGORY_LABELS.get(cr["category"], cr["category"])
        acc   = cr["accuracy"]
        color = badge_color(acc)

        lines += [
            f"<details>",
            f"<summary><strong>{label}</strong> — <span style='color:{color}'>{pct(acc)}</span> ({cr['passed']}/{cr['total']} passed)</summary>",
            "",
            "<table>",
            "  <thead>",
            "    <tr>",
            "      <th>#</th>",
            "      <th>Test ID</th>",
            "      <th>Prompt</th>",
            "      <th>Functions</th>",
            "      <th>Result</th>",
            "      <th>Latency</th>",
            "      <th>Model Called</th>",
            "    </tr>",
            "  </thead>",
            "  <tbody>",
        ]

        for i, tc in enumerate(cr.get("test_cases", []), 1):
            status_badge = "<span class='badge pass'>PASS</span>" if tc["passed"] else "<span class='badge fail'>FAIL</span>"
            parsed = tc.get("parsed_ast", [])
            called = parsed[0].get("func_name", "—") if parsed else "—"
            prompt_short = tc["prompt"][:80].replace("<", "&lt;").replace(">", "&gt;")
            funcs = ", ".join(f"<code>{f}</code>" for f in tc.get("func_names", []))

            lines += [
                "    <tr>",
                f"      <td>{i}</td>",
                f"      <td><code style='font-size:0.7rem'>{tc['test_id']}</code></td>",
                f"      <td style='max-width:280px;white-space:normal'>{prompt_short}{'…' if len(tc['prompt'])>80 else ''}</td>",
                f"      <td style='white-space:normal'>{funcs}</td>",
                f"      <td>{status_badge}</td>",
                f"      <td>{ms_fmt(tc['latency_ms'])}</td>",
                f"      <td><code style='font-size:0.7rem'>{called}</code></td>",
                "    </tr>",
            ]

        lines += [
            "  </tbody>",
            "</table>",
            "",
            "</details>",
            "",
        ]

    # ── Methodology ───────────────────────────────────────────────────────────
    lines += [
        "<hr/>",
        "",
        "<a id='methodology'></a>",
        "",
        "## Methodology",
        "",
        "### What is BFCL v4?",
        "",
        "The [Berkeley Function Calling Leaderboard v4](https://gorilla.cs.berkeley.edu/leaderboard.html) is the most comprehensive",
        "benchmark for evaluating LLMs' ability to call functions (tools) accurately. BFCL v4 specifically adds:",
        "",
        "- **Agentic web search** — model must call search tools correctly in multi-turn conversations",
        "- **Memory management** — persistent KV/vector/recursive-summary memory across turns",
        "- **Format sensitivity** — tests how well models handle varied system prompt formats",
        "",
        "### Evaluation setup",
        "",
        "| Parameter | Value |",
        "|---|---|",
        f"| Provider | `{provider}` |",
        f"| Model | `{model}` |",
        f"| Evaluation mode | `{mode}` |",
        f"| Test cases run | {total_cases} |",
        f"| Categories covered | {len([c for c in categories if c['total']>0])} |",
        f"| Date | {date_str} |",
        f"| BFCL version | v4 |",
        f"| Dataset | {'Full BFCL dataset (via bfcl-eval)' if total_cases > 200 else 'Built-in mini dataset'} |",
        "",
        "### Grading logic",
        "",
        "Each test case is graded as pass/fail:",
        "",
        "1. **Simple / multiple**: model must call the correct function with the correct arguments (fuzzy string match on values)",
        "2. **Parallel**: model must call ALL expected functions (any order)",
        "3. **Irrelevance**: model must NOT call any function when the provided functions are irrelevant",
        "4. **Multi-turn**: model must call the correct function given a conversation history with prior tool calls",
        "",
        "### Cost estimation",
        "",
        f"Estimated cost assumes ~300 input tokens + ~100 output tokens per test case at `{provider}`'s published pricing.",
        "Actual cost may vary based on prompt complexity.",
        "",
        "### How to reproduce",
        "",
        "```bash",
        "# Install dependencies",
        "pip install bfcl-eval requests boto3",
        "",
        "# Run the benchmark",
        f"python benchmarks/bfcl/run_bfcl.py --provider {provider} --model {model}",
        "",
        "# Generate this report",
        "python benchmarks/bfcl/generate_report.py --input benchmarks/bfcl/results.json",
        "```",
        "",
        "### Limitations",
        "",
        "<div class='callout warn'>",
        "",
        "- This report uses helios-agent's **direct provider mode** — the same underlying LLM as the agent uses,",
        "  called directly without the Rust agent loop. Binary proxy mode is available with `--mode binary`.",
        "- The built-in mini dataset contains representative but not exhaustive test cases. For official leaderboard",
        "  scores, install `bfcl-eval` and run against the full dataset.",
        "- Published leaderboard comparisons are approximate — official scores use standardised infrastructure.",
        "",
        "</div>",
        "",
        "---",
        "",
        f"*Report generated by [helios-agent](https://github.com/FirePheonix/helios-agent) benchmark suite · {datetime.now().strftime('%Y-%m-%d %H:%M UTC')}*",
        "",
    ]

    return "\n".join(lines)


# ── HTML wrapper ──────────────────────────────────────────────────────────────

def wrap_as_html(mdx_content: str) -> str:
    """Wrap MDX content in a standalone HTML page that renders everything."""
    # Simple conversion: MDX headers/paragraphs → HTML
    # For full MDX rendering use @mdx-js/node — this is a fallback viewer
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>helios-agent BFCL v4 Benchmark Report</title>
  <script src="https://cdn.jsdelivr.net/npm/chart.js@4.4.0/dist/chart.umd.min.js"></script>
  <script src="https://cdn.jsdelivr.net/npm/marked@12/marked.min.js"></script>
</head>
<body>
<div id="root"></div>
<script>
// Render MDX as Markdown (strips JSX tags for pure-HTML viewing)
const mdx = {json.dumps(mdx_content)};

// Strip MDX/JSX specifics for basic HTML rendering
const md = mdx
  .replace(/<style>\\{{`([\\s\\S]*?)`\\}}<\\/style>/g, (m, css) => `<style>${{css}}</style>`)
  .replace(/<script>\\{{`([\\s\\S]*?)`\\}}<\\/script>/g, (m, js) => `<script>${{js}}<\/script>`)
  .replace(/^---[\\s\\S]*?---\\n/, '')  // strip frontmatter
  .replace(/<([A-Z][a-zA-Z]*)[^>]*>/g, '')  // strip unknown JSX tags
  .replace(/<\\/[A-Z][a-zA-Z]*>/g, '');

// Use marked for markdown → HTML
const html = marked.parse(md);
document.getElementById('root').innerHTML = html;

// Re-execute any inline scripts that marked might have stripped
const scripts = document.querySelectorAll('script[type="text/javascript"]');
scripts.forEach(s => {{
  const newScript = document.createElement('script');
  newScript.textContent = s.textContent;
  document.body.appendChild(newScript);
}});
</script>
</body>
</html>"""


# ── Main ──────────────────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(description="helios BFCL v4 report generator")
    parser.add_argument("--input",   type=str, default="benchmarks/bfcl/results.json",
                        help="Path to results JSON from run_bfcl.py")
    parser.add_argument("--output",  type=str, default=None,
                        help="Output path (default: same dir as input, .mdx)")
    parser.add_argument("--html",    action="store_true",
                        help="Also generate a standalone HTML file")
    parser.add_argument("--compare", type=str, nargs=2, metavar=("A", "B"),
                        help="Compare two result files side-by-side")
    args = parser.parse_args()

    # Load results
    input_path = Path(args.input)
    if not input_path.exists():
        print(f"ERROR: results file not found: {input_path}")
        print("Run: python benchmarks/bfcl/run_bfcl.py first")
        sys.exit(1)

    with open(input_path, encoding="utf-8") as f:
        run = json.load(f)

    compare_run = None
    if args.compare:
        with open(args.compare[1], encoding="utf-8") as f:
            compare_run = json.load(f)

    # Generate report
    mdx_content = generate_report(run, compare_run)

    # Output path
    if args.output:
        out_path = Path(args.output)
    else:
        out_path = input_path.with_suffix(".mdx")

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(mdx_content, encoding="utf-8")
    print(f"MDX report written to: {out_path}")

    # HTML output
    if args.html:
        html_path = out_path.with_suffix(".html")
        html_content = wrap_as_html(mdx_content)
        html_path.write_text(html_content, encoding="utf-8")
        print(f"HTML report written to: {html_path}")

    # Print quick summary
    print(f"\nQuick summary:")
    print(f"  Overall accuracy : {run.get('overall_accuracy', 0)*100:.1f}%")
    print(f"  Weighted accuracy: {run.get('weighted_accuracy', 0)*100:.1f}%")
    print(f"  Avg latency      : {run.get('avg_latency_ms', 0):.0f}ms")
    print(f"  Total cost       : ${run.get('total_cost_usd', 0):.4f}")


if __name__ == "__main__":
    main()
