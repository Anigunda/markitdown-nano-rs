#!/usr/bin/env python3
"""Side-by-side benchmark:
1. Original microsoft/markitdown (Python, 44 files / 8,606 LOC / 66,716 tokens)
2. markitdown-nano (Python rewritten via NVIDIA nanolize, 17 files / 3,339 LOC / 35,189 tokens)
3. markitdown-nano-rs (Native Rust single binary)
"""
import os
import subprocess
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent
ORIG_SRC = os.environ.get(
    "MARKITDOWN_ORIG_SRC",
    str(REPO_ROOT.parent / "markitdown/packages/markitdown/src"),
)
NANO_SRC = os.environ.get(
    "MARKITDOWN_NANO_SRC",
    str(REPO_ROOT.parent / "nanolize-runs/markitdown/candidate-wt/packages/markitdown/src"),
)
PY_BIN = os.environ.get("MARKITDOWN_PYTHON", sys.executable)
RUST_BIN = str(REPO_ROOT / "target/release/markitdown")
FIXTURES = Path(
    os.environ.get(
        "MARKITDOWN_TEST_FILES",
        str(REPO_ROOT.parent / "markitdown/packages/markitdown/tests/test_files"),
    )
)

BENCH_FILES = [
    ("test.docx", "DOCX"),
    ("test.xlsx", "XLSX"),
    ("test.xls", "XLS"),
    ("test.pptx", "PPTX"),
    ("test.pdf", "PDF"),
    ("test.epub", "EPUB"),
    ("test_outlook_msg.msg", "MSG"),
    ("test_blog.html", "HTML"),
    ("test_mskanji.csv", "CSV (CP932)"),
    ("test_rss.xml", "RSS/XML"),
    ("test_notebook.ipynb", "IPYNB"),
    ("test_files.zip", "ZIP (multi)"),
]


def bench_cli(cmd, env=None, runs=5):
    times = []
    # 1 warmup
    r = subprocess.run(cmd, env=env, capture_output=True)
    if r.returncode != 0:
        return None, r.stderr.decode("utf-8", errors="ignore")[:200]
    out_len = len(r.stdout)
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        times.append((time.perf_counter() - t0) * 1000.0)
    times.sort()
    return times[len(times) // 2], out_len


def main():
    base_env = os.environ.copy()
    orig_env = {**base_env, "PYTHONPATH": ORIG_SRC}
    nano_env = {**base_env, "PYTHONPATH": NANO_SRC}

    print(f"{'Format':<14} | {'Orig Py (ms)':>12} | {'Nano Py (ms)':>12} | {'Rust (ms)':>10} | {'Speedup vs Orig':>15}")
    print("-" * 76)
    tot_orig = tot_nano = tot_rust = 0.0
    for fname, label in BENCH_FILES:
        fpath = str(FIXTURES / fname)
        t_orig, _ = bench_cli([PY_BIN, "-m", "markitdown", fpath], env=orig_env, runs=3)
        t_nano, _ = bench_cli([PY_BIN, "-m", "markitdown", fpath], env=nano_env, runs=3)
        t_rust, _ = bench_cli([RUST_BIN, fpath], env=base_env, runs=5)
        if t_orig and t_nano and t_rust:
            tot_orig += t_orig
            tot_nano += t_nano
            tot_rust += t_rust
            speedup = t_orig / t_rust
            print(f"{label:<14} | {t_orig:10.1f}ms | {t_nano:10.1f}ms | {t_rust:8.1f}ms | {speedup:13.1f}x")
        else:
            print(f"{label:<14} | ERR orig={t_orig} nano={t_nano} rust={t_rust}")
    print("-" * 76)
    print(f"{'TOTAL (12)':<14} | {tot_orig:10.1f}ms | {tot_nano:10.1f}ms | {tot_rust:8.1f}ms | {tot_orig / tot_rust:13.1f}x")

    rust_size_mb = Path(RUST_BIN).stat().st_size / (1024 * 1024)
    print(f"\nRust release binary size: {rust_size_mb:.2f} MB (zero Python / runtime dependencies)")


if __name__ == "__main__":
    main()
