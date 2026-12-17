#!/usr/bin/env python3
"""Real-world Hugging Face 4-Dataset Load Test & Performance Monitor.
Downloads real documents from 4 public, ungated HF datasets into /tmp/hf-markitdown-bench:
  1. franktheglock/html-to-markdown-10000-pairs (2,000 real HTML head-to-head + 10,000 Rust sweep)
  2. allenai/olmOCR-bench (120 real PDFs: arxiv_math, tables, multi_column, headers_footers)
  3. pixparse/pdfa-eng-wds (100 real PDF/A documents streamed directly from WebDataset tar)
  4. arthrod/neurotic_docx_bench-fixtures (80 real Microsoft Word .docx documents)

Monitors: wall time, throughput (MB/s & docs/s), Peak RSS memory (/usr/bin/time -l),
P50/P95/P99 latency, success/crash rate, and per-dataset Word Recall / Precision / F1 accuracy.
"""
import collections
import concurrent.futures
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent
BASE = Path("/tmp/hf-markitdown-bench")
PY_BIN = os.environ.get("MARKITDOWN_PYTHON", sys.executable)
PY_RUNNER = str(REPO_ROOT / "py_batch_bench.py")
RS_RUNNER = str(REPO_ROOT / "target/release/examples/batch_bench")
HEADERS = {"User-Agent": "markitdown-nano-rs-hf-bench"}
WORD_RE = re.compile(r"[\w\u3000-\u9fff\uac00-\ud7af]+", re.UNICODE)


def http_get_json(url: str):
    req = urllib.request.Request(url, headers=HEADERS)
    with urllib.request.urlopen(req, timeout=20) as r:
        return json.loads(r.read().decode("utf-8"))


def download_file(url: str, dst: Path) -> bool:
    if dst.exists() and dst.stat().st_size > 0:
        return True
    dst.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers=HEADERS)
    try:
        with urllib.request.urlopen(req, timeout=30) as r, dst.open("wb") as out:
            shutil.copyfileobj(r, out, length=1024 * 64)
        return dst.stat().st_size > 0
    except Exception:
        return False


def fetch_html_dataset(limit_h2h=2000):
    print("[1/4] Downloading franktheglock/html-to-markdown-10000-pairs...", flush=True)
    raw_dir = BASE / "raw_html"
    files_dir = BASE / "files_html"
    gt_dir = BASE / "gt_html"
    files_dir.mkdir(parents=True, exist_ok=True)
    gt_dir.mkdir(parents=True, exist_ok=True)

    all_entries = []
    idx = 0
    for split in ("test.jsonl", "validation.jsonl", "train.jsonl"):
        p = raw_dir / split
        url = f"https://huggingface.co/datasets/franktheglock/html-to-markdown-10000-pairs/resolve/main/pairs/{split}"
        assert download_file(url, p), f"Failed downloading {url}"
        with p.open("r", encoding="utf-8") as fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                obj = json.loads(line)
                html = obj.get("html", "")
                gt_md = obj.get("markdown", "")
                if not html:
                    continue
                idx += 1
                fid = f"html_{idx:05d}"
                fp = files_dir / f"{fid}.html"
                if not fp.exists():
                    fp.write_text(html, encoding="utf-8")
                gp = gt_dir / f"{fid}.md"
                if not gp.exists():
                    gp.write_text(gt_md, encoding="utf-8")
                all_entries.append({
                    "id": fid, "path": str(fp), "format": "hf_html",
                    "url": None, "size_bytes": fp.stat().st_size, "gt_path": str(gp),
                })
    print(f"      Loaded {len(all_entries)} real HTML pages ({sum(e['size_bytes'] for e in all_entries)/1e6:.2f} MB)", flush=True)
    return all_entries[:limit_h2h], all_entries


def fetch_olmocr_pdfs(per_cat=30):
    print(f"[2/4] Downloading allenai/olmOCR-bench ({per_cat}x4 = {per_cat*4} real PDFs)...", flush=True)
    dst_dir = BASE / "files_olmocr"
    dst_dir.mkdir(parents=True, exist_ok=True)
    tasks = []
    for sub in ("arxiv_math", "tables", "multi_column", "headers_footers"):
        items = http_get_json(f"https://huggingface.co/api/datasets/allenai/olmOCR-bench/tree/main/bench_data/pdfs/{sub}")
        pdfs = [x for x in items if x["path"].endswith(".pdf") and x.get("size", 0) < 3_000_000][:per_cat]
        for i, x in enumerate(pdfs):
            quoted = urllib.parse.quote(x["path"])
            url = f"https://huggingface.co/datasets/allenai/olmOCR-bench/resolve/main/{quoted}"
            dst = dst_dir / f"olmocr_{sub}_{i:03d}.pdf"
            tasks.append((f"olmocr_{sub}_{i:03d}", url, dst))

    entries = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
        futs = {pool.submit(download_file, url, dst): (fid, dst) for fid, url, dst in tasks}
        for fut in concurrent.futures.as_completed(futs):
            fid, dst = futs[fut]
            if fut.result():
                entries.append({
                    "id": fid, "path": str(dst), "format": "hf_olmocr_pdf",
                    "url": None, "size_bytes": dst.stat().st_size,
                })
    entries.sort(key=lambda e: e["id"])
    print(f"      Downloaded {len(entries)} real olmOCR PDFs ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


def fetch_pdfa_stream(limit=100):
    print(f"[3/4] Streaming {limit} real PDF/A files from pixparse/pdfa-eng-wds...", flush=True)
    dst_dir = BASE / "files_pdfa"
    dst_dir.mkdir(parents=True, exist_ok=True)
    existing = sorted(dst_dir.glob("pdfa_*.pdf"))
    if len(existing) >= limit:
        entries = [
            {"id": p.stem, "path": str(p), "format": "hf_pdfa_pdf", "url": None, "size_bytes": p.stat().st_size}
            for p in existing[:limit]
        ]
        print(f"      Reused {len(entries)} cached PDF/A files ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
        return entries

    url = "https://huggingface.co/datasets/pixparse/pdfa-eng-wds/resolve/main/pdfa-eng-train-0000.tar"
    req = urllib.request.Request(url, headers=HEADERS)
    entries = []
    with urllib.request.urlopen(req, timeout=60) as resp:
        with tarfile.open(fileobj=resp, mode="r|") as tar:
            for member in tar:
                if member.isfile() and member.name.lower().endswith(".pdf"):
                    fh = tar.extractfile(member)
                    if fh is None:
                        continue
                    data = fh.read()
                    if not data.startswith(b"%PDF-") or len(data) > 5_000_000:
                        continue
                    idx = len(entries) + 1
                    fid = f"pdfa_{idx:04d}"
                    dst = dst_dir / f"{fid}.pdf"
                    dst.write_bytes(data)
                    entries.append({
                        "id": fid, "path": str(dst), "format": "hf_pdfa_pdf",
                        "url": None, "size_bytes": len(data),
                    })
                    if len(entries) >= limit:
                        break
    print(f"      Streamed {len(entries)} real PDF/A files ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


def fetch_real_docx(limit=200):
    print(f"[4/4] Downloading {limit} real Word .docx files from arthrod/neurotic_docx_bench-fixtures...", flush=True)
    dst_dir = BASE / "files_docx"
    dst_dir.mkdir(parents=True, exist_ok=True)
    tasks = []
    for sub in ("word/clean/docx", "word/with_comments_clean/docx"):
        try:
            items = http_get_json(f"https://huggingface.co/api/datasets/arthrod/neurotic_docx_bench-fixtures/tree/main/{sub}")
        except Exception:
            continue
        docs = [x for x in items if x["path"].endswith(".docx") and x.get("size", 0) < 3_000_000]
        for x in docs:
            if len(tasks) >= limit:
                break
            idx = len(tasks) + 1
            fid = f"hfdocx_{idx:04d}"
            quoted = urllib.parse.quote(x["path"])
            url = f"https://huggingface.co/datasets/arthrod/neurotic_docx_bench-fixtures/resolve/main/{quoted}"
            tasks.append((fid, url, dst_dir / f"{fid}.docx"))
        if len(tasks) >= limit:
            break

    entries = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
        futs = {pool.submit(download_file, url, dst): (fid, dst) for fid, url, dst in tasks}
        for fut in concurrent.futures.as_completed(futs):
            fid, dst = futs[fut]
            if fut.result():
                entries.append({
                    "id": fid, "path": str(dst), "format": "hf_docx",
                    "url": None, "size_bytes": dst.stat().st_size,
                })
    entries.sort(key=lambda e: e["id"])
    print(f"      Downloaded {len(entries)} real DOCX files ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


def run_monitored(cmd):
    """Run command under macOS `/usr/bin/time -l` to capture exact Peak RSS (MB) and wall time."""
    t0 = time.perf_counter()
    proc = subprocess.run(["/usr/bin/time", "-l", *cmd], capture_output=True, text=True)
    wall_s = time.perf_counter() - t0
    if proc.returncode != 0:
        raise RuntimeError(f"Command failed ({proc.returncode}): {proc.stderr[-500:]}")
    rss_bytes = 0
    m = re.search(r"(\d+)\s+maximum resident set size", proc.stderr)
    if m:
        rss_bytes = int(m.group(1))
    return wall_s, rss_bytes / (1024 * 1024)


def word_f1(ref_text: str, cand_text: str):
    ref_norm = re.sub(r"\\([_\*\[\]\(\)])", r"\1", ref_text)
    cand_norm = re.sub(r"\\([_\*\[\]\(\)])", r"\1", cand_text)
    rw = collections.Counter(w.lower() for w in WORD_RE.findall(ref_norm))
    cw = collections.Counter(w.lower() for w in WORD_RE.findall(cand_norm))
    if not rw and not cw:
        return 1.0, 1.0, 1.0
    ov = sum((rw & cw).values())
    rt, ct = sum(rw.values()), sum(cw.values())
    prec = ov / ct if ct else 0.0
    rec = ov / rt if rt else 0.0
    f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) else 0.0
    return rec, prec, f1


def pct(vals, p):
    if not vals:
        return 0.0
    s = sorted(vals)
    k = min(len(s) - 1, int(len(s) * p / 100.0))
    return s[k]


def main():
    BASE.mkdir(parents=True, exist_ok=True)
    html_2k, html_all = fetch_html_dataset(limit_h2h=2000)
    olmocr = fetch_olmocr_pdfs(per_cat=30)
    pdfa = fetch_pdfa_stream(limit=100)
    hf_docx = fetch_real_docx(limit=200)

    h2h_manifest = html_2k + olmocr + pdfa + hf_docx
    h2h_path = BASE / "h2h_manifest.json"
    h2h_path.write_text(json.dumps(h2h_manifest), encoding="utf-8")
    tot_mb = sum(e["size_bytes"] for e in h2h_manifest) / (1024 * 1024)
    print(f"\n=== HEAD-TO-HEAD HF CORPUS: {len(h2h_manifest)} real documents, {tot_mb:.2f} MB ===", flush=True)

    py_out = BASE / "out_py"
    rs_out = BASE / "out_rs"
    py_res_path = BASE / "py_results.json"
    rs_res_path = BASE / "rs_results.json"

    print("Running Original Python markitdown (monitored with /usr/bin/time -l)...", flush=True)
    py_wall, py_rss = run_monitored([PY_BIN, PY_RUNNER, str(h2h_path), str(py_out), str(py_res_path)])
    py_data = json.loads(py_res_path.read_text(encoding="utf-8"))
    print(f"  Python done: {py_data['total_ms']/1000:.2f}s batch | {py_wall:.2f}s wall | Peak RSS: {py_rss:.1f} MB", flush=True)

    print("Running Native Rust markitdown-nano-rs (monitored with /usr/bin/time -l)...", flush=True)
    rs_wall, rs_rss = run_monitored([RS_RUNNER, str(h2h_path), str(rs_out), str(rs_res_path)])
    rs_data = json.loads(rs_res_path.read_text(encoding="utf-8"))
    print(f"  Rust done:   {rs_data['total_ms']/1000:.2f}s batch | {rs_wall:.2f}s wall | Peak RSS: {rs_rss:.1f} MB", flush=True)

    # Full 10,000-HTML Rust endurance run
    html_all_path = BASE / "html_10k_manifest.json"
    html_all_path.write_text(json.dumps(html_all), encoding="utf-8")
    rs_10k_out = BASE / "out_rs_10k"
    rs_10k_res = BASE / "rs_10k_results.json"
    print(f"\nRunning Rust ENDURANCE SWEEP on ALL {len(html_all)} real HTML pages...", flush=True)
    rs10k_wall, rs10k_rss = run_monitored([RS_RUNNER, str(html_all_path), str(rs_10k_out), str(rs_10k_res)])
    rs10k_data = json.loads(rs_10k_res.read_text(encoding="utf-8"))
    html10k_mb = sum(e["size_bytes"] for e in html_all) / (1024 * 1024)
    print(
        f"  Rust 10k HTML: {len(html_all)} pages ({html10k_mb:.2f} MB) in {rs10k_data['total_ms']/1000:.2f}s "
        f"| {len(html_all)/(rs10k_data['total_ms']/1000):.0f} docs/s | {html10k_mb/(rs10k_data['total_ms']/1000):.2f} MB/s "
        f"| Peak RSS: {rs10k_rss:.1f} MB",
        flush=True,
    )

    # Aggregate head-to-head metrics by dataset
    py_map = {r["id"]: r for r in py_data["results"]}
    rs_map = {r["id"]: r for r in rs_data["results"]}
    groups = collections.defaultdict(lambda: {
        "n": 0, "bytes": 0, "py_ok": 0, "rs_ok": 0,
        "py_ms": [], "rs_ms": [], "recs": [], "precs": [], "f1s": [], "gt_f1s_py": [], "gt_f1s_rs": [],
        "rs_errs": [],
    })

    for e in h2h_manifest:
        fid = e["id"]
        g = groups[e["format"]]
        pr = py_map[fid]
        rr = rs_map[fid]
        g["n"] += 1
        g["bytes"] += e["size_bytes"]
        g["py_ms"].append(pr["ms"])
        g["rs_ms"].append(rr["ms"])
        if pr["ok"]:
            g["py_ok"] += 1
        if rr["ok"]:
            g["rs_ok"] += 1
        else:
            g["rs_errs"].append((fid, rr["error"]))
        if pr["ok"] and rr["ok"]:
            pt = (py_out / f"{fid}.md").read_text(encoding="utf-8")
            rt = (rs_out / f"{fid}.md").read_text(encoding="utf-8")
            rec, prec, f1 = word_f1(pt, rt)
            g["recs"].append(rec)
            g["precs"].append(prec)
            g["f1s"].append(f1)
            if e.get("gt_path"):
                gt = Path(e["gt_path"]).read_text(encoding="utf-8")
                g["gt_f1s_py"].append(word_f1(gt, pt)[2])
                g["gt_f1s_rs"].append(word_f1(gt, rt)[2])

    print("\n" + "=" * 124)
    print(f"{'HF Dataset':<16} | {'Docs':>5} | {'Size MB':>7} | {'Py OK':>5} | {'Rs OK':>5} | {'Py Time':>8} | {'Rs Time':>8} | {'Speedup':>7} | {'Rs P50/P99 ms':>13} | {'Recall':>7} | {'F1 vs Py':>8}")
    print("-" * 124)
    for fmt in ("hf_html", "hf_docx", "hf_olmocr_pdf", "hf_pdfa_pdf"):
        if fmt not in groups:
            continue
        g = groups[fmt]
        py_s = sum(g["py_ms"]) / 1000.0
        rs_s = sum(g["rs_ms"]) / 1000.0
        sp = py_s / rs_s if rs_s > 0 else 0
        rec = sum(g["recs"]) / len(g["recs"]) * 100 if g["recs"] else 0
        f1 = sum(g["f1s"]) / len(g["f1s"]) * 100 if g["f1s"] else 0
        p50, p99 = pct(g["rs_ms"], 50), pct(g["rs_ms"], 99)
        print(
            f"{fmt:<16} | {g['n']:5d} | {g['bytes']/1e6:7.2f} | {g['py_ok']:5d} | {g['rs_ok']:5d} | "
            f"{py_s:7.2f}s | {rs_s:7.2f}s | {sp:6.1f}x | {p50:5.2f}/{p99:6.2f}ms | {rec:6.2f}% | {f1:7.2f}%"
        )
    print("-" * 124)
    tot_py_s = py_data["total_ms"] / 1000.0
    tot_rs_s = rs_data["total_ms"] / 1000.0
    all_f1 = [x for g in groups.values() for x in g["f1s"]]
    print(
        f"{'TOTAL (H2H)':<16} | {len(h2h_manifest):5d} | {tot_mb:7.2f} | "
        f"{sum(g['py_ok'] for g in groups.values()):5d} | {sum(g['rs_ok'] for g in groups.values()):5d} | "
        f"{tot_py_s:7.2f}s | {tot_rs_s:7.2f}s | {tot_py_s/tot_rs_s:6.1f}x | {'':>13} | {'':>7} | {sum(all_f1)/len(all_f1)*100:7.2f}%"
    )
    print("=" * 124)
    print(f"Peak RSS Memory (macOS /usr/bin/time -l): Python = {py_rss:.1f} MB  |  Rust = {rs_rss:.1f} MB  ({py_rss/rs_rss:.1f}x less memory)")
    print(f"Throughput (warm single-thread):          Python = {tot_mb/tot_py_s:.2f} MB/s ({len(h2h_manifest)/tot_py_s:.1f} docs/s)  |  Rust = {tot_mb/tot_rs_s:.2f} MB/s ({len(h2h_manifest)/tot_rs_s:.1f} docs/s)")

    if groups["hf_html"]["gt_f1s_py"]:
        gp = sum(groups["hf_html"]["gt_f1s_py"]) / len(groups["hf_html"]["gt_f1s_py"]) * 100
        gr = sum(groups["hf_html"]["gt_f1s_rs"]) / len(groups["hf_html"]["gt_f1s_rs"]) * 100
        print(f"HTML Accuracy vs HF Ground-Truth Markdown (2,000 pages): Original Python F1 = {gp:.2f}%  |  Rust F1 = {gr:.2f}%")

    for fmt, g in groups.items():
        if g["rs_errs"]:
            print(f"\nRust errors in {fmt} ({len(g['rs_errs'])}): sample={g['rs_errs'][:5]}")


if __name__ == "__main__":
    main()
