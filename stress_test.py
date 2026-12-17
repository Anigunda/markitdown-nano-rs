#!/usr/bin/env python3
"""Large-scale stress test & accuracy audit:
Original Python microsoft/markitdown (warm single process)
  vs
Native Rust markitdown-nano-rs (warm single process)

Tests BOTH:
1. All real Microsoft markitdown test fixtures (excluding audio/image/random.bin)
2. A generated 200-file multi-MB diverse corpus across DOCX, XLSX, PPTX, HTML, CSV, JSON, IPYNB, RSS, EPUB, ZIP
"""
import collections
import io
import json
import os
import re
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent
_orig_src = os.environ.get(
    "MARKITDOWN_ORIG_SRC",
    str(REPO_ROOT.parent / "markitdown/packages/markitdown/src"),
)
if Path(_orig_src).is_dir():
    sys.path.insert(0, _orig_src)

import openpyxl
from pptx import Presentation
from pptx.util import Inches
from markitdown import MarkItDown, StreamInfo

CORPUS_DIR = Path("/tmp/markitdown-stress-corpus")
PY_OUT_DIR = CORPUS_DIR / "out_py"
RS_OUT_DIR = CORPUS_DIR / "out_rs"
FILES_DIR = CORPUS_DIR / "files"
REAL_FIXTURES = Path(
    os.environ.get(
        "MARKITDOWN_TEST_FILES",
        str(REPO_ROOT.parent / "markitdown/packages/markitdown/tests/test_files"),
    )
)
RUST_BATCH_BIN = str(REPO_ROOT / "target/release/examples/batch_bench")

WORD_RE = re.compile(r"[\w\u3000-\u9fff\uac00-\ud7af]+", re.UNICODE)


def make_docx_bytes(doc_idx: int, num_sections: int = 20) -> bytes:
    """Build a realistic multi-section DOCX with headings, styled runs, tables, lists, hyperlinks."""
    parts = [
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>'
    ]
    parts.append(
        f'<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr>'
        f'<w:r><w:t>Quarterly Engineering Report #{doc_idx}</w:t></w:r></w:p>'
    )
    for s in range(num_sections):
        parts.append(
            f'<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr>'
            f'<w:r><w:t>Section {s + 1}: Subsystem Telemetry &amp; Benchmarks</w:t></w:r></w:p>'
        )
        parts.append(
            f'<w:p>'
            f'<w:r><w:t xml:space="preserve">Document {doc_idx} section {s + 1} evaluates throughput across </w:t></w:r>'
            f'<w:r><w:rPr><w:b/></w:rPr><w:t>distributed pipelines</w:t></w:r>'
            f'<w:r><w:t xml:space="preserve"> with </w:t></w:r>'
            f'<w:r><w:rPr><w:i/></w:rPr><w:t>deterministic verification</w:t></w:r>'
            f'<w:r><w:t xml:space="preserve"> and link </w:t></w:r>'
            f'<w:hyperlink r:id="rId1"><w:r><w:t>Documentation</w:t></w:r></w:hyperlink>'
            f'<w:r><w:t>.</w:t></w:r></w:p>'
        )
        # Add a 4x4 table every 4 sections
        if s % 4 == 0:
            parts.append("<w:tbl>")
            headers = ["Metric", "Baseline", "Candidate", "Delta"]
            parts.append(
                "<w:tr>"
                + "".join(f"<w:tc><w:p><w:r><w:t>{h}</w:t></w:r></w:p></w:tc>" for h in headers)
                + "</w:tr>"
            )
            for r in range(5):
                vals = [f"stage_{s}_{r}", f"{100 + r * 17}", f"{40 + r * 5}", f"-{55 + r}%"]
                parts.append(
                    "<w:tr>"
                    + "".join(f"<w:tc><w:p><w:r><w:t>{v}</w:t></w:r></w:p></w:tc>" for v in vals)
                    + "</w:tr>"
                )
            parts.append("</w:tbl>")
    parts.append("</w:body></w:document>")
    doc_xml = "".join(parts)

    styles_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style>'
        '<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/></w:style>'
        "</w:styles>"
    )
    rels_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" '
        'Target="https://example.com/docs" TargetMode="External"/>'
        "</Relationships>"
    )
    ct_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
        '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
        "</Types>"
    )
    root_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
        "</Relationships>"
    )
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", ct_xml)
        z.writestr("_rels/.rels", root_rels)
        z.writestr("word/document.xml", doc_xml)
        z.writestr("word/styles.xml", styles_xml)
        z.writestr("word/_rels/document.xml.rels", rels_xml)
    return buf.getvalue()


def make_xlsx_file(path: Path, idx: int, sheets: int = 3, rows: int = 400):
    wb = openpyxl.Workbook()
    wb.remove(wb.active)
    for s in range(sheets):
        ws = wb.create_sheet(title=f"Ledger_{idx}_{s}")
        ws.append(["OrderID", "Region", "Category", "Units", "Revenue", "Status", "Notes"])
        for r in range(rows):
            ws.append([
                f"ORD-{idx:03d}-{s}-{r:04d}",
                ["US-East", "EU-West", "AP-South", "JP-Tokyo"][r % 4],
                ["Compute", "Storage", "Inference", "Networking"][r % 4],
                (r + 1) * 3,
                round(19.95 * (r + 1), 2),
                "Settled" if r % 3 else "Pending",
                f"Batch item {r} verified",
            ])
    wb.save(path)


def make_pptx_file(path: Path, idx: int, num_slides: int = 25):
    prs = Presentation()
    layout = prs.slide_layouts[1]
    for s in range(num_slides):
        slide = prs.slides.add_slide(layout)
        slide.shapes.title.text = f"Deck {idx} - Slide {s + 1}: Architecture Review"
        tf = slide.placeholders[1].text_frame
        tf.text = f"Primary milestone {s + 1} for deployment cluster {idx}"
        for b in range(4):
            p = tf.add_paragraph()
            p.text = f"Key takeaway {b + 1}: latency target under {10 + b * 5}ms with 99.99% uptime"
        if s % 3 == 0:
            tbl = slide.shapes.add_table(3, 3, Inches(1), Inches(4), Inches(6), Inches(1.5)).table
            tbl.cell(0, 0).text = "Service"
            tbl.cell(0, 1).text = "P50"
            tbl.cell(0, 2).text = "P99"
            for r in range(1, 3):
                tbl.cell(r, 0).text = f"worker-{s}-{r}"
                tbl.cell(r, 1).text = f"{r * 2}ms"
                tbl.cell(r, 2).text = f"{r * 9}ms"
        notes = slide.notes_slide.notes_text_frame
        notes.text = f"Speaker notes for slide {s + 1}: emphasize cost reduction and verification guarantees."
    prs.save(path)


def make_html_bytes(idx: int, sections: int = 40) -> bytes:
    parts = [f"<!DOCTYPE html><html><head><title>Article {idx}</title><style>body{{color:#111}}</style><script>var x=1;</script></head><body>"]
    parts.append(f"<h1>Deep Technical Analysis #{idx}</h1>")
    for s in range(sections):
        parts.append(f"<h2>Topic {s + 1}: Systems Performance</h2>")
        parts.append(
            f'<p>Paragraph {s + 1} discusses <strong>zero-copy parsing</strong>, '
            f'<em>memory locality</em>, and <a href="https://example.org/item/{idx}/{s}" title="Ref {s}">reference {s}</a>.</p>'
        )
        parts.append(f"<ul><li>Throughput benchmark #{s}</li><li>Memory footprint check #{s}</li></ul>")
        parts.append(f"<blockquote>Verified output invariant for document {idx} section {s}.</blockquote>")
        if s % 5 == 0:
            parts.append(
                "<table><thead><tr><th>Engine</th><th>Time</th><th>Memory</th></tr></thead>"
                f"<tbody><tr><td>Python</td><td>{400 + s}ms</td><td>180MB</td></tr>"
                f"<tr><td>Rust</td><td>{3 + (s % 4)}ms</td><td>8MB</td></tr></tbody></table>"
            )
    parts.append("</body></html>")
    return "\n".join(parts).encode("utf-8")


def make_csv_bytes(idx: int, rows: int = 2500) -> bytes:
    lines = ["id,name,department,score,comment"]
    for r in range(rows):
        lines.append(f'{idx * 10000 + r},"User {r}, Jr.",Engineering,{80 + (r % 20)},"Row {r} clean & verified"')
    return ("\n".join(lines) + "\n").encode("utf-8")


def make_ipynb_bytes(idx: int, num_cells: int = 40) -> bytes:
    cells = [{"cell_type": "markdown", "metadata": {}, "source": [f"# Analysis Notebook {idx}\n", "Automated benchmark exploration.\n"]}]
    for c in range(num_cells):
        cells.append({"cell_type": "markdown", "metadata": {}, "source": [f"## Experiment Step {c + 1}\n", f"Testing hypothesis {c + 1} on batch {idx}.\n"]})
        cells.append({"cell_type": "code", "metadata": {}, "execution_count": c + 1, "outputs": [], "source": [f"x_{c} = sum(range({100 + c}))\n", f"print('step', {c}, x_{c})\n"]})
    nb = {"nbformat": 4, "nbformat_minor": 5, "metadata": {"kernelspec": {"language": "python", "name": "python3"}}, "cells": cells}
    return json.dumps(nb).encode("utf-8")


def make_rss_bytes(idx: int, num_items: int = 80) -> bytes:
    items = []
    for i in range(num_items):
        items.append(
            f"<item><title>Release Update {idx}.{i}</title>"
            f"<pubDate>Mon, 16 Dec 2026 10:{i % 60:02d}:00 GMT</pubDate>"
            f"<link>https://example.com/posts/{idx}/{i}</link>"
            f"<description><![CDATA[<p>Summary of <strong>release {idx}.{i}</strong> with performance improvements.</p>]]></description></item>"
        )
    xml = (
        f'<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel>'
        f"<title>Engineering Feed #{idx}</title><description>Weekly updates</description>"
        + "".join(items)
        + "</channel></rss>"
    )
    return xml.encode("utf-8")


def make_epub_bytes(idx: int, chapters: int = 15) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("mimetype", "application/epub+zip")
        z.writestr(
            "META-INF/container.xml",
            '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">'
            '<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>',
        )
        manifest_items = []
        spine_items = []
        for c in range(chapters):
            cid = f"ch{c}"
            href = f"chapter_{c}.xhtml"
            manifest_items.append(f'<item id="{cid}" href="{href}" media-type="application/xhtml+xml"/>')
            spine_items.append(f'<itemref idref="{cid}"/>')
            xhtml = (
                f'<?xml version="1.0" encoding="utf-8"?><html xmlns="http://www.w3.org/1999/xhtml"><body>'
                f"<h1>Chapter {c + 1}: Volume {idx}</h1>"
                f"<p>This chapter explores <strong>compiled systems</strong> and <em>clean abstractions</em> in detail.</p>"
                f"<ul><li>Invariant {c}.1</li><li>Invariant {c}.2</li></ul>"
                f"<blockquote>Quote from chapter {c + 1}.</blockquote></body></html>"
            )
            z.writestr(f"OEBPS/{href}", xhtml)
        opf = (
            '<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0">'
            '<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">'
            f"<dc:title>Systems Handbook Vol. {idx}</dc:title>"
            f"<dc:creator>Author {idx}</dc:creator>"
            "<dc:language>en</dc:language></metadata>"
            f'<manifest>{"".join(manifest_items)}</manifest>'
            f'<spine>{"".join(spine_items)}</spine></package>'
        )
        z.writestr("OEBPS/content.opf", opf)
    return buf.getvalue()


def build_corpus():
    if CORPUS_DIR.exists():
        shutil.rmtree(CORPUS_DIR)
    FILES_DIR.mkdir(parents=True)
    PY_OUT_DIR.mkdir(parents=True)
    RS_OUT_DIR.mkdir(parents=True)

    manifest = []
    idx = 0

    def add(path: Path, fmt: str, url=None, tag="gen"):
        nonlocal idx
        idx += 1
        manifest.append({
            "id": f"{idx:04d}_{tag}_{fmt}",
            "path": str(path),
            "format": fmt,
            "url": url,
            "size_bytes": path.stat().st_size,
            "tag": tag,
        })

    # 1. ALL real Microsoft markitdown fixtures (every supported document/web/archive format!)
    real_urls = {
        "test_blog.html": "https://microsoft.github.io/autogen/blog/2023/04/21/LLM-tuning-math",
        "test_wikipedia.html": "https://en.wikipedia.org/wiki/Microsoft",
        "test_serp.html": "https://www.bing.com/search?q=microsoft+wikipedia",
    }
    skip_exts = {".jpg", ".png", ".wav", ".mp3", ".m4a", ".bin", ".py", ".md"}
    for f in sorted(REAL_FIXTURES.iterdir()):
        if f.is_file() and f.suffix.lower() not in skip_exts:
            ext = f.suffix.lower().lstrip(".")
            fmt_map = {"xml": "rss", "htm": "html"}
            fmt = fmt_map.get(ext, ext)
            add(f, fmt, url=real_urls.get(f.name), tag="real")

    # 2. Huge realistic generated corpus (500 files across 9 formats!)
    for i in range(60):
        p = FILES_DIR / f"doc_{i:03d}.docx"
        p.write_bytes(make_docx_bytes(i, num_sections=30))
        add(p, "docx")

    for i in range(50):
        p = FILES_DIR / f"sheet_{i:03d}.xlsx"
        make_xlsx_file(p, i, sheets=3, rows=400)
        add(p, "xlsx")

    for i in range(50):
        p = FILES_DIR / f"deck_{i:03d}.pptx"
        make_pptx_file(p, i, num_slides=25)
        add(p, "pptx")

    for i in range(80):
        p = FILES_DIR / f"page_{i:03d}.html"
        p.write_bytes(make_html_bytes(i, sections=50))
        add(p, "html")

    for i in range(60):
        p = FILES_DIR / f"data_{i:03d}.csv"
        p.write_bytes(make_csv_bytes(i, rows=2500))
        add(p, "csv")

    for i in range(60):
        p = FILES_DIR / f"nb_{i:03d}.ipynb"
        p.write_bytes(make_ipynb_bytes(i, num_cells=40))
        add(p, "ipynb")

    for i in range(50):
        p = FILES_DIR / f"feed_{i:03d}.xml"
        p.write_bytes(make_rss_bytes(i, num_items=80))
        add(p, "rss")

    for i in range(50):
        p = FILES_DIR / f"book_{i:03d}.epub"
        p.write_bytes(make_epub_bytes(i, chapters=15))
        add(p, "epub")

    for i in range(40):
        p = FILES_DIR / f"bundle_{i:03d}.zip"
        with zipfile.ZipFile(p, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("report.docx", make_docx_bytes(i, num_sections=10))
            z.writestr("page.html", make_html_bytes(i, sections=15))
            z.writestr("table.csv", make_csv_bytes(i, rows=300))
            z.writestr("notebook.ipynb", make_ipynb_bytes(i, num_cells=10))
        add(p, "zip")

    manifest_path = CORPUS_DIR / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    total_mb = sum(m["size_bytes"] for m in manifest) / (1024 * 1024)
    print(f"Built corpus: {len(manifest)} files ({sum(1 for m in manifest if m['tag']=='real')} real Microsoft fixtures + {sum(1 for m in manifest if m['tag']=='gen')} generated), total {total_mb:.2f} MB")
    return manifest, manifest_path


def word_f1(ref_text: str, cand_text: str):
    # Unescape markdown backslash-escaped punctuation (e.g. stage\_0\_0 == stage_0_0)
    ref_norm = re.sub(r"\\([_\*\[\]\(\)])", r"\1", ref_text)
    cand_norm = re.sub(r"\\([_\*\[\]\(\)])", r"\1", cand_text)
    ref_words = collections.Counter(w.lower() for w in WORD_RE.findall(ref_norm))
    cand_words = collections.Counter(w.lower() for w in WORD_RE.findall(cand_norm))
    if not ref_words and not cand_words:
        return 1.0, 1.0, 1.0
    overlap = sum((ref_words & cand_words).values())
    ref_tot = sum(ref_words.values())
    cand_tot = sum(cand_words.values())
    prec = overlap / cand_tot if cand_tot else 0.0
    rec = overlap / ref_tot if ref_tot else 0.0
    f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) else 0.0
    return rec, prec, f1


def run_python_batch(manifest):
    md = MarkItDown()
    # Warmup
    if manifest:
        first = manifest[0]
        try:
            md.convert_local(first["path"], stream_info=StreamInfo(url=first["url"]) if first["url"] else None)
        except Exception:
            pass

    results = {}
    t_total0 = time.perf_counter()
    for m in manifest:
        t0 = time.perf_counter()
        try:
            si = StreamInfo(url=m["url"]) if m["url"] else None
            res = md.convert_local(m["path"], stream_info=si)
            ms = (time.perf_counter() - t0) * 1000.0
            (PY_OUT_DIR / f"{m['id']}.md").write_text(res.markdown, encoding="utf-8")
            results[m["id"]] = {"ok": True, "ms": ms, "chars": len(res.markdown), "error": None}
        except Exception as e:
            ms = (time.perf_counter() - t0) * 1000.0
            results[m["id"]] = {"ok": False, "ms": ms, "chars": 0, "error": str(e)}
    total_ms = (time.perf_counter() - t_total0) * 1000.0
    return total_ms, results


def main():
    manifest, manifest_path = build_corpus()

    print("Running Original Python markitdown (warm single-process batch)...")
    py_total_ms, py_res = run_python_batch(manifest)
    print(f"  Python finished {len(manifest)} files in {py_total_ms / 1000:.2f}s")

    print("Running Rust markitdown-nano-rs (warm single-process batch)...")
    rs_json = CORPUS_DIR / "rs_results.json"
    subprocess.run([RUST_BATCH_BIN, str(manifest_path), str(RS_OUT_DIR), str(rs_json)], check=True)
    rs_data = json.loads(rs_json.read_text(encoding="utf-8"))
    rs_total_ms = rs_data["total_ms"]
    rs_res = {r["id"]: r for r in rs_data["results"]}
    print(f"  Rust finished {len(manifest)} files in {rs_total_ms / 1000:.2f}s")

    # Aggregate by format
    by_fmt = collections.defaultdict(lambda: {
        "n": 0, "bytes": 0, "py_ok": 0, "rs_ok": 0,
        "py_ms": 0.0, "rs_ms": 0.0, "recs": [], "precs": [], "f1s": [],
        "worst": (1.0, ""),
    })

    all_f1s = []
    worst_files = []
    for m in manifest:
        fid = m["id"]
        fmt = m["format"]
        g = by_fmt[fmt]
        g["n"] += 1
        g["bytes"] += m["size_bytes"]
        pr = py_res[fid]
        rr = rs_res[fid]
        g["py_ms"] += pr["ms"]
        g["rs_ms"] += rr["ms"]
        if pr["ok"]:
            g["py_ok"] += 1
        if rr["ok"]:
            g["rs_ok"] += 1
        if pr["ok"] and rr["ok"]:
            pt = (PY_OUT_DIR / f"{fid}.md").read_text(encoding="utf-8")
            rt = (RS_OUT_DIR / f"{fid}.md").read_text(encoding="utf-8")
            rec, prec, f1 = word_f1(pt, rt)
            g["recs"].append(rec)
            g["precs"].append(prec)
            g["f1s"].append(f1)
            all_f1s.append(f1)
            if f1 < g["worst"][0]:
                g["worst"] = (f1, f"{fid} ({Path(m['path']).name})")
            worst_files.append((f1, rec, prec, fmt, Path(m["path"]).name, len(pt), len(rt)))

    print("\n" + "=" * 108)
    print(f"{'Format':<8} | {'Files':>5} | {'Size MB':>7} | {'Py OK':>5} | {'Rs OK':>5} | {'Py Time':>9} | {'Rs Time':>8} | {'Speedup':>8} | {'Word Recall':>11} | {'Word F1':>8}")
    print("-" * 108)
    tot_files = tot_bytes = tot_py_ok = tot_rs_ok = 0
    for fmt in sorted(by_fmt):
        g = by_fmt[fmt]
        tot_files += g["n"]
        tot_bytes += g["bytes"]
        tot_py_ok += g["py_ok"]
        tot_rs_ok += g["rs_ok"]
        sp = g["py_ms"] / g["rs_ms"] if g["rs_ms"] > 0 else 0
        avg_rec = (sum(g["recs"]) / len(g["recs"]) * 100) if g["recs"] else 0.0
        avg_f1 = (sum(g["f1s"]) / len(g["f1s"]) * 100) if g["f1s"] else 0.0
        print(
            f"{fmt:<8} | {g['n']:5d} | {g['bytes']/1e6:7.2f} | {g['py_ok']:5d} | {g['rs_ok']:5d} | "
            f"{g['py_ms']:7.0f}ms | {g['rs_ms']:6.0f}ms | {sp:7.1f}x | {avg_rec:10.2f}% | {avg_f1:7.2f}%"
        )
    print("-" * 108)
    tot_sp = py_total_ms / rs_total_ms if rs_total_ms > 0 else 0
    overall_f1 = (sum(all_f1s) / len(all_f1s) * 100) if all_f1s else 0.0
    print(
        f"{'TOTAL':<8} | {tot_files:5d} | {tot_bytes/1e6:7.2f} | {tot_py_ok:5d} | {tot_rs_ok:5d} | "
        f"{py_total_ms:7.0f}ms | {rs_total_ms:6.0f}ms | {tot_sp:7.1f}x | {'':>11} | {overall_f1:7.2f}%"
    )
    print("=" * 108)
    py_mbps = (tot_bytes / (1024 * 1024)) / (py_total_ms / 1000.0)
    rs_mbps = (tot_bytes / (1024 * 1024)) / (rs_total_ms / 1000.0)
    print(f"Throughput (warm in-process, 1 thread): Python = {py_mbps:.2f} MB/s  |  Rust = {rs_mbps:.2f} MB/s  ({tot_sp:.1f}x faster)")

    # Print any errors or lowest-F1 files so we can inspect & improve!
    rs_errs = [(m["id"], Path(m["path"]).name, rs_res[m["id"]]["error"]) for m in manifest if not rs_res[m["id"]]["ok"]]
    if rs_errs:
        print(f"\nRust errors ({len(rs_errs)}):")
        for e in rs_errs[:10]:
            print(" ", e)

    worst_files.sort(key=lambda x: x[0])
    print("\nLowest 12 Word-F1 files (for accuracy inspection):")
    for f1, rec, prec, fmt, name, plen, rlen in worst_files[:12]:
        print(f"  F1={f1*100:6.2f}%  Rec={rec*100:6.2f}%  Prec={prec*100:6.2f}%  [{fmt:<5}] {name:<42} py={plen:7d}B rs={rlen:7d}B")


if __name__ == "__main__":
    main()
