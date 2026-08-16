#!/usr/bin/env python3
"""
helios-agent BFCL v4 — One-command benchmark + report runner
=============================================================

Usage
-----
    python benchmarks/bfcl/run_full_benchmark.py
    python benchmarks/bfcl/run_full_benchmark.py --quick       # simple + parallel only, 20 cases each
    python benchmarks/bfcl/run_full_benchmark.py --full        # all categories, 50 cases each
    python benchmarks/bfcl/run_full_benchmark.py --provider anthropic --model claude-haiku-4-5
    python benchmarks/bfcl/run_full_benchmark.py --html        # also output HTML

What this does
--------------
1.  Installs bfcl-eval (if not already installed)
2.  Runs helios-agent against BFCL v4 test categories
3.  Generates a full MDX report
4.  Optionally generates a standalone HTML report
5.  Prints a summary to stdout

Output files
------------
    benchmarks/bfcl/results.json        — raw benchmark results
    benchmarks/bfcl/report.mdx          — full MDX report (embed in any MDX site)
    benchmarks/bfcl/report.html         — standalone HTML (open in any browser)
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import time
from pathlib import Path

BENCHMARKS_DIR = Path(__file__).parent
RESULTS_JSON   = BENCHMARKS_DIR / "results.json"
REPORT_MDX     = BENCHMARKS_DIR / "report.mdx"
REPORT_HTML    = BENCHMARKS_DIR / "report.html"


def install_deps():
    """Ensure required Python packages are available."""
    packages = ["requests"]
    for pkg in packages:
        try:
            __import__(pkg)
        except ImportError:
            print(f"  Installing {pkg}...")
            subprocess.run([sys.executable, "-m", "pip", "install", pkg, "-q"], check=True)

    # Try installing bfcl-eval (optional — we have a built-in mini dataset fallback)
    try:
        import bfcl_eval  # noqa: F401
        print("  bfcl-eval already installed.")
    except ImportError:
        print("  bfcl-eval not installed. Using built-in mini dataset.")
        print("  For full evaluation: pip install bfcl-eval")


def run_benchmark(args: argparse.Namespace) -> int:
    """Run the benchmark. Returns 0 on success."""
    script = str(BENCHMARKS_DIR / "run_bfcl.py")

    categories = args.categories
    if args.quick:
        categories = "simple,parallel"
    elif args.full:
        categories = "all"

    max_cases = args.max_cases
    if args.quick:
        max_cases = 20
    elif args.full:
        max_cases = 50

    cmd = [
        sys.executable, script,
        "--categories", categories,
        "--max-cases",  str(max_cases),
        "--delay",      str(args.delay),
        "--output",     str(RESULTS_JSON),
    ]
    if args.provider:
        cmd += ["--provider", args.provider]
    if args.model:
        cmd += ["--model", args.model]
    if args.mode:
        cmd += ["--mode", args.mode]

    print(f"\n{'='*60}")
    print(f"  Running BFCL v4 benchmark...")
    print(f"  Categories : {categories}")
    print(f"  Max cases  : {max_cases} per category")
    if args.provider:
        print(f"  Provider   : {args.provider}")
    if args.model:
        print(f"  Model      : {args.model}")
    print(f"{'='*60}\n")

    result = subprocess.run(cmd)
    return result.returncode


def generate_report(args: argparse.Namespace) -> int:
    """Generate MDX and optionally HTML reports."""
    script = str(BENCHMARKS_DIR / "generate_report.py")

    cmd = [
        sys.executable, script,
        "--input",  str(RESULTS_JSON),
        "--output", str(REPORT_MDX),
    ]
    if args.html:
        cmd.append("--html")

    print(f"\n{'='*60}")
    print(f"  Generating report...")
    print(f"{'='*60}\n")

    result = subprocess.run(cmd)
    return result.returncode


def print_final_summary():
    """Print final file locations."""
    print(f"\n{'='*60}")
    print(f"  BENCHMARK COMPLETE")
    print(f"{'='*60}")

    files = [
        ("Raw results (JSON)",   RESULTS_JSON),
        ("Full report (MDX)",    REPORT_MDX),
        ("Standalone HTML",      REPORT_HTML),
    ]
    for label, path in files:
        status = "[ok]" if path.exists() else "[--]"
        print(f"  {status}  {label}: {path}")

    print()
    if REPORT_HTML.exists():
        print(f"  Open the HTML report:")
        print(f"    Windows: start {REPORT_HTML}")
        print(f"    macOS:   open {REPORT_HTML}")
        print(f"    Linux:   xdg-open {REPORT_HTML}")
    print()
    if REPORT_MDX.exists():
        print(f"  Embed the MDX report in your site:")
        print(f"    Copy {REPORT_MDX} to your MDX-enabled site (Next.js, Gatsby, Astro, etc.)")
    print()


def main():
    parser = argparse.ArgumentParser(description="helios-agent BFCL v4 full benchmark runner")

    # Mode shortcuts
    mode_group = parser.add_mutually_exclusive_group()
    mode_group.add_argument("--quick", action="store_true",
                             help="Quick run: simple + parallel, 20 cases each (~2 min, ~$0.01)")
    mode_group.add_argument("--full",  action="store_true",
                             help="Full run: all categories, 50 cases each (~20 min, ~$0.10)")

    # Fine-grained control
    parser.add_argument("--categories", type=str,
                        default="simple,parallel,multiple,irrelevance",
                        help="Category groups to run (default: simple,parallel,multiple,irrelevance)")
    parser.add_argument("--max-cases", type=int, default=30,
                        help="Max test cases per category (default: 30)")
    parser.add_argument("--delay",     type=float, default=0.3,
                        help="Seconds between API calls (default: 0.3)")
    parser.add_argument("--provider",  type=str, default=None)
    parser.add_argument("--model",     type=str, default=None)
    parser.add_argument("--mode",      type=str, default="direct", choices=["direct", "binary"])

    # Output
    parser.add_argument("--html",      action="store_true",
                        help="Generate standalone HTML report (default: MDX only)")
    parser.add_argument("--report-only", action="store_true",
                        help="Skip benchmark, only regenerate report from existing results.json")

    args = parser.parse_args()

    t0 = time.perf_counter()

    print("\n" + "="*60)
    print("  helios-agent × BFCL v4 Benchmark Suite")
    print("="*60)

    # 1. Install dependencies
    print("\nStep 1/3: Checking dependencies...")
    install_deps()

    # 2. Run benchmark
    if not args.report_only:
        print("\nStep 2/3: Running benchmark...")
        rc = run_benchmark(args)
        if rc != 0:
            print(f"\nERROR: Benchmark run failed with exit code {rc}")
            sys.exit(rc)
    else:
        print("\nStep 2/3: Skipped (--report-only)")
        if not RESULTS_JSON.exists():
            print(f"ERROR: No results file found at {RESULTS_JSON}")
            print("Run without --report-only first.")
            sys.exit(1)

    # 3. Generate report
    print("\nStep 3/3: Generating report...")
    rc = generate_report(args)
    if rc != 0:
        print(f"\nERROR: Report generation failed with exit code {rc}")
        sys.exit(rc)

    elapsed = time.perf_counter() - t0
    print(f"\n  Total wall time: {elapsed:.1f}s")

    print_final_summary()


if __name__ == "__main__":
    main()
