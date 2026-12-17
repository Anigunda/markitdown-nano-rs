#!/usr/bin/env python3
"""Real-World Multi-Scenario Accuracy, Reading-Order & Adversarial Audit.

Compares Original Python `microsoft/markitdown` vs Native Rust `markitdown-nano-rs` across:
  1. hf_xlsx_real          — 150 real spreadsheets from KAKA22/SpreadsheetBench
  2. hf_pptx_real          — 100 real presentations (XINLI1997/pptx-format-error-200 + Luohui1/scientific-pptx-templates)
  3. hf_docx_tracked       — 100 real tracked-changes + commented Word docs (arthrod/neurotic_docx_bench-fixtures)
  4. hf_ipynb_real         — 74 real Jupyter notebooks (stpete2/ipynb)
  5. real_web_multilingual — 30 CJK/RTL/malformed/entity/Wiki/SERP/RSS/Atom documents
  6. encoding_and_sniffing — 25 encoding (UTF-16/CP932/Win1252/GBK/BOM) & misnamed/extensionless sniffing tests
  7. adversarial_chaos     — 15 corrupt/truncated/path-traversal/nested-ZIP/deep-HTML resilience tests

Metrics per scenario:
  - Speed (Py vs Rs, speedup, P50/P99 ms, Peak RSS)
  - Unigram Word Recall & Word F1
  - Bigram Word F1 (reading-order fidelity)
  - Structural Fidelity (headings, links, table rows, code blocks)
  - Worst-case file diagnostics for bug discovery
"""
import collections
import concurrent.futures
import io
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
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent
BASE = Path("/tmp/markitdown-realworld-audit")
PY_BIN = os.environ.get("MARKITDOWN_PYTHON", sys.executable)
PY_RUNNER = str(REPO_ROOT / "py_batch_bench.py")
RS_RUNNER = str(REPO_ROOT / "target/release/examples/batch_bench")
HEADERS = {"User-Agent": "markitdown-nano-rs-realworld-audit"}

WORD_RE = re.compile(r"[\w\u0600-\u06ff\u0590-\u05ff\u3000-\u9fff\uac00-\ud7af]+", re.UNICODE)
HEADING_RE = re.compile(r"^#{1,6}\s+(.+)$", re.MULTILINE)
LINK_RE = re.compile(r"\[[^\]]*\]\((https?://[^)\s]+)\)")
TABLE_ROW_RE = re.compile(r"^\|.*\|$", re.MULTILINE)
CODE_FENCE_RE = re.compile(r"^```", re.MULTILINE)


def http_get_json(url: str):
    req = urllib.request.Request(url, headers=HEADERS)
    with urllib.request.urlopen(req, timeout=25) as r:
        return json.loads(r.read().decode("utf-8"))


def download_file(url: str, dst: Path) -> bool:
    if dst.exists() and dst.stat().st_size > 0:
        return True
    dst.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers=HEADERS)
    try:
        with urllib.request.urlopen(req, timeout=30) as r, dst.open("wb") as out:
            shutil.copyfileobj(r, out, length=65536)
        return dst.stat().st_size > 0
    except Exception:
        return False


# ---------------------------------------------------------------------------
# 1. Real HF XLSX spreadsheets (KAKA22/SpreadsheetBench)
# ---------------------------------------------------------------------------
def fetch_hf_xlsx(limit=150):
    print(f"[1/7] Fetching {limit} real spreadsheets from KAKA22/SpreadsheetBench...", flush=True)
    dst_dir = BASE / "files_xlsx"
    dst_dir.mkdir(parents=True, exist_ok=True)
    existing = sorted(dst_dir.glob("hfxlsx_*.xlsx"))
    if len(existing) >= limit:
        entries = [
            {"id": p.stem, "path": str(p), "format": "hf_xlsx_real", "url": None, "size_bytes": p.stat().st_size}
            for p in existing[:limit]
        ]
        print(f"      Reused {len(entries)} cached XLSX ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
        return entries

    tar_path = BASE / "spreadsheetbench_verified_400.tar.gz"
    url = "https://huggingface.co/datasets/KAKA22/SpreadsheetBench/resolve/main/spreadsheetbench_verified_400.tar.gz"
    assert download_file(url, tar_path), f"Failed downloading {url}"

    entries = []
    seen = set()
    with tarfile.open(tar_path, "r:gz") as tar:
        for m in tar:
            if not m.isfile() or not m.name.lower().endswith(".xlsx"):
                continue
            if "answer" in m.name.lower() or m.size > 3_000_000 or m.size < 100:
                continue
            fh = tar.extractfile(m)
            if fh is None:
                continue
            data = fh.read()
            if not data.startswith(b"PK\x03\x04"):
                continue
            sig = (len(data), data[:64])
            if sig in seen:
                continue
            seen.add(sig)
            idx = len(entries) + 1
            fid = f"hfxlsx_{idx:04d}"
            dst = dst_dir / f"{fid}.xlsx"
            dst.write_bytes(data)
            entries.append({
                "id": fid, "path": str(dst), "format": "hf_xlsx_real",
                "url": None, "size_bytes": len(data),
            })
            if len(entries) >= limit:
                break
    print(f"      Extracted {len(entries)} real XLSX ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


# ---------------------------------------------------------------------------
# 2. Real HF PPTX presentations (format-error + scientific templates)
# ---------------------------------------------------------------------------
def fetch_hf_pptx(per_source=50):
    print(f"[2/7] Fetching {per_source*2} real presentations from HF PPTX datasets...", flush=True)
    dst_dir = BASE / "files_pptx"
    dst_dir.mkdir(parents=True, exist_ok=True)
    tasks = []
    sources = [
        ("XINLI1997/pptx-format-error-200", "err"),
        ("Luohui1/scientific-pptx-templates", "sci"),
    ]
    for ds, tag in sources:
        items = http_get_json(f"https://huggingface.co/api/datasets/{ds}/tree/main?recursive=true")
        decks = [
            x for x in items
            if x.get("type") == "file" and x["path"].lower().endswith(".pptx")
            and 1_000 < x.get("size", 0) < 4_000_000
        ][:per_source]
        for i, x in enumerate(decks, 1):
            fid = f"hfpptx_{tag}_{i:03d}"
            quoted = urllib.parse.quote(x["path"])
            url = f"https://huggingface.co/datasets/{ds}/resolve/main/{quoted}"
            tasks.append((fid, url, dst_dir / f"{fid}.pptx"))

    entries = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
        futs = {pool.submit(download_file, url, dst): (fid, dst) for fid, url, dst in tasks}
        for fut in concurrent.futures.as_completed(futs):
            fid, dst = futs[fut]
            if fut.result():
                entries.append({
                    "id": fid, "path": str(dst), "format": "hf_pptx_real",
                    "url": None, "size_bytes": dst.stat().st_size,
                })
    entries.sort(key=lambda e: e["id"])
    print(f"      Downloaded {len(entries)} real PPTX ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


# ---------------------------------------------------------------------------
# 3. Real HF Tracked-Changes & Commented Word DOCX
# ---------------------------------------------------------------------------
def fetch_hf_docx_tracked(limit=100):
    print(f"[3/7] Fetching {limit} tracked-changes/commented DOCX from arthrod/neurotic_docx_bench-fixtures...", flush=True)
    dst_dir = BASE / "files_docx_tracked"
    dst_dir.mkdir(parents=True, exist_ok=True)
    tasks = []
    for sub in ("word/with_comments_tracking/docx", "word/tracking_without_comments/docx"):
        items = http_get_json(f"https://huggingface.co/api/datasets/arthrod/neurotic_docx_bench-fixtures/tree/main/{sub}")
        docs = [x for x in items if x["path"].endswith(".docx") and x.get("size", 0) < 3_000_000]
        for x in docs:
            if len(tasks) >= limit:
                break
            idx = len(tasks) + 1
            fid = f"hfdocxtrk_{idx:04d}"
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
                    "id": fid, "path": str(dst), "format": "hf_docx_tracked",
                    "url": None, "size_bytes": dst.stat().st_size,
                })
    entries.sort(key=lambda e: e["id"])
    print(f"      Downloaded {len(entries)} tracked DOCX ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


# ---------------------------------------------------------------------------
# 4. Real HF Jupyter Notebooks (stpete2/ipynb)
# ---------------------------------------------------------------------------
def fetch_hf_ipynb():
    print("[4/7] Fetching real Jupyter notebooks from stpete2/ipynb...", flush=True)
    dst_dir = BASE / "files_ipynb"
    dst_dir.mkdir(parents=True, exist_ok=True)
    items = http_get_json("https://huggingface.co/api/datasets/stpete2/ipynb/tree/main?recursive=true")
    nbs = [x for x in items if x.get("type") == "file" and x["path"].endswith(".ipynb") and x.get("size", 0) < 4_000_000]
    tasks = []
    for i, x in enumerate(nbs, 1):
        fid = f"hfipynb_{i:03d}"
        quoted = urllib.parse.quote(x["path"])
        url = f"https://huggingface.co/datasets/stpete2/ipynb/resolve/main/{quoted}"
        tasks.append((fid, url, dst_dir / f"{fid}.ipynb"))

    entries = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
        futs = {pool.submit(download_file, url, dst): (fid, dst) for fid, url, dst in tasks}
        for fut in concurrent.futures.as_completed(futs):
            fid, dst = futs[fut]
            if fut.result():
                entries.append({
                    "id": fid, "path": str(dst), "format": "hf_ipynb_real",
                    "url": None, "size_bytes": dst.stat().st_size,
                })
    entries.sort(key=lambda e: e["id"])
    print(f"      Downloaded {len(entries)} real IPYNB ({sum(e['size_bytes'] for e in entries)/1e6:.2f} MB)", flush=True)
    return entries


# ---------------------------------------------------------------------------
# 5. Real-world Multilingual, Malformed HTML, Wiki, Bing SERP, RSS & Atom
# ---------------------------------------------------------------------------
def build_multilingual_web_suite():
    print("[5/7] Building 30 multilingual/malformed web, Wiki, SERP, RSS & Atom scenarios...", flush=True)
    dst_dir = BASE / "files_web"
    dst_dir.mkdir(parents=True, exist_ok=True)
    cases = []

    def add(name, ext, content, url=None):
        p = dst_dir / f"{name}{ext}"
        data = content.encode("utf-8") if isinstance(content, str) else content
        p.write_bytes(data)
        cases.append({
            "id": name, "path": str(p), "format": "real_web_multilingual",
            "url": url, "size_bytes": len(data),
        })

    # CJK (Japanese, Chinese, Korean) + RTL (Arabic, Hebrew) + Emoji + entities
    add("web_cjk_ja", ".html", """<!doctype html><html lang="ja"><head><title>東京技術レポート</title>
<style>body{color:red;}</style><script>alert("noise_js_should_vanish");</script></head>
<body><h1>日本語ドキュメント変換テスト</h1>
<p>東京・大阪・京都のデータ処理速度は<strong>45倍</strong>向上しました &mdash; 詳細は<a href="https://example.jp/docs">公式ガイド</a>を参照。</p>
<table><tr><th>都市</th><th>人口</th><th>状態</th></tr><tr><td>東京</td><td>14,000,000</td><td>正常</td></tr><tr><td>大阪</td><td>2,750,000</td><td>正常</td></tr></table>
</body></html>""")

    add("web_cjk_zh_ko", ".html", """<html><head><title>多语言基准测试</title></head><body>
<h1>中文与한국어混合测试</h1>
<p>人工智能文档解析系统支持多种格式：<code>DOCX</code>、<code>XLSX</code> 和 <code>PDF</code>。</p>
<ul><li>한국어 텍스트 처리 정확도 검증</li><li>中文繁體與簡體：資料處理與轉換</li><li>Emoji test: 🚀 🔥 ✅ &amp; &lt;tag&gt; &copy; 2026</li></ul>
</body></html>""")

    add("web_rtl_arabic_hebrew", ".html", """<html dir="rtl"><head><title>تقرير عربي</title></head><body>
<h1>اختبار اللغة العربية والعبرية</h1>
<p>هذا نص تجريبي لاختبار تحويل المستندات من HTML إلى Markdown بدقة عالية.</p>
<p>שלום עולם — בדיקת המרת טקסט בעברית עם <a href="https://example.org/rtl">קישור חיצוני</a>.</p>
</body></html>""")

    # Severely malformed HTML5 (unclosed tags, script/style/svg/noscript noise, nested lists & blockquotes)
    add("web_malformed_noise", ".html", """<html><head><script>var secret_script_token = 999;</script>
<style>.hidden { display: none; font-family: "NoiseFont"; }</style></head>
<body>
<svg viewBox="0 0 100 100"><text>SVG_NOISE_TEXT</text><path d="M0 0 L10 10"/></svg>
<h1>Unclosed Tags &amp; Noise Test
<p>First paragraph never closed with <b>bold and <i>nested italic</b> still going
<p>Second paragraph with <a href="https://docs.rs/markitdown">Rust Docs</a> and <code>let x = 1 &lt; 2;</code>
<blockquote><p>Quoted insight line one<br>Quoted insight line two</blockquote>
<ol><li>Alpha<li>Beta<ul><li>Nested one<li>Nested two</ul><li>Gamma</ol>
<pre><code class="language-rust">fn main() {\n    println!("hello");\n}</code></pre>
</body>""")

    # Complex HTML table with colspan, linebreaks, links, inline formatting
    add("web_complex_table", ".html", """<html><body>
<h2>Quarterly Revenue Breakdown</h2>
<table>
<thead><tr><th>Region</th><th>Q1</th><th>Q2</th><th>Notes</th></tr></thead>
<tbody>
<tr><td><strong>North America</strong></td><td>$12.4M</td><td>$14.8M</td><td>See <a href="https://corp.example/na">NA Report</a></td></tr>
<tr><td><em>EMEA</em></td><td>$8.1M</td><td>$9.2M</td><td>Includes UK &amp; DACH</td></tr>
<tr><td>APAC</td><td>$6.7M</td><td>$8.9M</td><td>Fastest growth (+32.8%)</td></tr>
</tbody></table></body></html>""")

    # Wikipedia article layout
    add("web_wikipedia_style", ".html", """<html><head><title>Rust (programming language) - Wikipedia</title></head>
<body><div id="mw-navigation">Navigation menu should be skipped</div>
<h1 id="firstHeading">Rust (programming language)</h1>
<div id="mw-content-text"><div class="mw-parser-output">
<p><b>Rust</b> is a general-purpose programming language emphasizing performance, type safety, and concurrency.</p>
<h2>History<span class="mw-editsection">[edit]</span></h2>
<p>Software developer Graydon Hoare created Rust as a personal project in 2006.</p>
<ul><li>Zero-cost abstractions</li><li>Memory safety without garbage collection</li></ul>
</div></div></body></html>""", url="https://en.wikipedia.org/wiki/Rust_(programming_language)")

    # Bing SERP with base64 redirect URLs
    import base64
    b64_target = base64.urlsafe_b64encode(b"https://github.com/microsoft/markitdown").decode().rstrip("=")
    add("web_bing_serp", ".html", f"""<html><head><title>markitdown - Search</title></head>
<body><ol id="b_results">
<li class="b_algo"><h2><a href="https://www.bing.com/ck/a?u=a1{b64_target}&ntb=1">Microsoft MarkItDown</a></h2>
<div class="b_caption"><p>Python tool for converting files and office documents to Markdown.</p></div></li>
<li class="b_algo"><h2><a href="https://rust-lang.org">Rust Programming Language</a></h2>
<div class="b_caption"><p>A language empowering everyone to build reliable and efficient software.</p></div></li>
</ol></body></html>""", url="https://www.bing.com/search?q=markitdown")

    # RSS 2.0 + Atom 1.0 feeds with CDATA, HTML descriptions, multiple items
    add("web_rss2_cdata", ".xml", """<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel>
<title>Systems Engineering Weekly</title>
<description>Deep dives into compilers, parsers, and performance.</description>
<item><title>Zero-Copy Parsing in Rust</title><pubDate>Mon, 14 Dec 2026 10:00:00 GMT</pubDate>
<description><![CDATA[<p>Learn how <b>borrowing</b> eliminates allocations in <a href="https://example.com/zc">this guide</a>.</p>]]></description></item>
<item><title>Benchmarking PDF Extractors</title><pubDate>Tue, 15 Dec 2026 12:00:00 GMT</pubDate>
<description>Comparing pdfminer.six, pdf-extract, and lopdf across 220 real-world PDFs.</description></item>
</channel></rss>""")

    add("web_atom_feed", ".xml", """<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
<title>Cloud Release Notes</title>
<subtitle>Weekly updates and fixes</subtitle>
<entry><title>Release v2.4</title><updated>2026-12-16T08:00:00Z</updated>
<summary type="html">&lt;p&gt;Added &lt;strong&gt;multi-core&lt;/strong&gt; batch conversion.&lt;/p&gt;</summary></entry>
<entry><title>Release v2.3</title><updated>2026-12-09T08:00:00Z</updated>
<content>Improved DOCX table handling and OMML math rendering.</content></entry>
</feed>""")

    # 21 varied realistic HTML articles (different structures, lists, code, definitions, figures)
    for i in range(1, 22):
        add(f"web_article_{i:02d}", ".html", f"""<!doctype html><html><head><title>Article {i}: Engineering Postmortem</title></head>
<body><header><nav><a href="/home">Home</a> | <a href="/docs">Docs</a></nav></header>
<main><article>
<h1>Postmortem #{i}: Parser Throughput &amp; Accuracy</h1>
<p>On 2026-12-{1+(i%28):02d}, service cluster <code>prod-west-{i}</code> processed <strong>{i*1250:,}</strong> documents.</p>
<h2>Root Cause</h2>
<p>Legacy regex backtracking caused P99 latency to spike from <em>2.1ms</em> to <em>{i*45}ms</em>.</p>
<h3>Action Items</h3>
<ul><li>Replace quadratic parser loop with streaming state machine</li>
<li>Add regression test in <a href="https://github.com/org/repo/issues/{i}">issue #{i}</a></li>
<li>Verify memory RSS stays under {64 + i*4} MB</li></ul>
<pre><code>cargo test --release -- --nocapture</code></pre>
</article></main></body></html>""")

    print(f"      Built {len(cases)} multilingual/web/feed scenarios", flush=True)
    return cases


# ---------------------------------------------------------------------------
# 6. Encoding Chaos & Extension-less / Misnamed Magic-Byte Sniffing
# ---------------------------------------------------------------------------
def build_encoding_and_sniffing_suite(sample_docx: Path, sample_xlsx: Path, sample_pptx: Path):
    print("[6/7] Building 25 encoding-chaos & misnamed/extensionless sniffing scenarios...", flush=True)
    dst_dir = BASE / "files_encoding_sniff"
    dst_dir.mkdir(parents=True, exist_ok=True)
    cases = []

    def add(name, filename, data: bytes):
        p = dst_dir / filename
        p.write_bytes(data)
        cases.append({
            "id": name, "path": str(p), "format": "encoding_and_sniffing",
            "url": None, "size_bytes": len(data),
        })

    # Encodings: CSV, HTML, JSON, TXT across UTF-8-BOM, UTF-16LE/BE, Shift-JIS, Win1252, Latin1, GBK
    csv_ja = "製品名,価格,説明\nノートPC,120000,高性能モデル\nモニター,45000,4K対応ディスプレイ\n"
    add("enc_csv_utf8_bom", "enc_csv_utf8_bom.csv", csv_ja.encode("utf-8-sig"))
    add("enc_csv_shift_jis", "enc_csv_shift_jis.csv", csv_ja.encode("cp932"))
    add("enc_csv_utf16le", "enc_csv_utf16le.csv", csv_ja.encode("utf-16"))
    add("enc_csv_utf16be", "enc_csv_utf16be.csv", b"\xfe\xff" + csv_ja.encode("utf-16-be"))

    csv_eu = "Product,Currency,Note\nCafé Espresso,€4.50,“Freshly roasted — daily”\nCrème Brûlée,£6.00,Chef’s special\n"
    add("enc_csv_win1252", "enc_csv_win1252.csv", csv_eu.encode("cp1252"))
    add("enc_csv_latin1", "enc_csv_latin1.csv", "Nom,Ville,Pays\nRené,Montréal,Canada\nZoë,Zürich,Suisse\n".encode("latin-1"))

    csv_zh = "城市,温度,天气\n北京,18,晴朗\n上海,22,多云\n深圳,27,微风\n"
    add("enc_csv_gbk", "enc_csv_gbk.csv", csv_zh.encode("gbk"))

    html_ja = "<html><head><meta charset='shift_jis'><title>日本語テスト</title></head><body><h1>見出し</h1><p>シフトJISの本文データです。</p></body></html>"
    add("enc_html_shift_jis", "enc_html_shift_jis.html", html_ja.encode("cp932"))
    add("enc_html_win1252", "enc_html_win1252.html", "<html><body><h1>Café &amp; Bistro</h1><p>Price: €12 — “Best in town”</p></body></html>".encode("cp1252"))
    add("enc_html_utf8_bom", "enc_html_utf8_bom.html", "<html><body><h1>BOM Header</h1><p>UTF-8 with BOM works.</p></body></html>".encode("utf-8-sig"))

    # Late non-ASCII UTF-8 JSON (regression test: >10KB ASCII prefix then Japanese)
    big_json = json.dumps({"padding": "A" * 12000, "city": "東京", "note": "日本語データ"}, ensure_ascii=False).encode("utf-8")
    add("enc_json_late_utf8", "enc_json_late_utf8.json", big_json)
    add("enc_txt_win1252", "enc_txt_win1252.txt", "Smart quotes: “Hello” — €100 résumé naïve\n".encode("cp1252"))
    add("enc_txt_utf16le", "enc_txt_utf16le.txt", "UTF-16 Little Endian text with 日本語 and café.\n".encode("utf-16"))
    add("enc_txt_invalid_utf8", "enc_txt_invalid_utf8.txt", b"Valid ASCII prefix \xff\xfe bad bytes \x80\x81 valid suffix\n")

    # Misnamed & extension-less magic-byte sniffing!
    if sample_docx.exists():
        b = sample_docx.read_bytes()
        add("sniff_docx_noext", "mystery_docx_file", b)
        add("sniff_docx_as_bin", "disguised_docx.bin", b)
        add("sniff_docx_as_zip", "disguised_docx.zip", b)
    if sample_xlsx.exists():
        b = sample_xlsx.read_bytes()
        add("sniff_xlsx_noext", "mystery_xlsx_file", b)
        add("sniff_xlsx_as_bin", "disguised_xlsx.bin", b)
    if sample_pptx.exists():
        b = sample_pptx.read_bytes()
        add("sniff_pptx_noext", "mystery_pptx_file", b)
        add("sniff_pptx_as_dat", "disguised_pptx.dat", b)

    # Misnamed HTML, RSS, JSON, PDF (from HF olmocr cache if present)
    add("sniff_html_noext", "mystery_html_file", b"<!DOCTYPE html><html><body><h1>Sniffed HTML</h1><p>No file extension at all.</p></body></html>")
    add("sniff_rss_noext", "mystery_rss_file", b'<?xml version="1.0"?><rss version="2.0"><channel><title>Sniffed Feed</title><item><title>Item A</title></item></channel></rss>')
    add("sniff_json_noext", "mystery_json_file", b'{"service": "markitdown", "status": "ok", "count": 42}')
    olm = Path("/tmp/hf-markitdown-bench/files_olmocr/olmocr_tables_000.pdf")
    if olm.exists():
        add("sniff_pdf_noext", "mystery_pdf_file", olm.read_bytes())

    print(f"      Built {len(cases)} encoding & magic-sniffing scenarios", flush=True)
    return cases


# ---------------------------------------------------------------------------
# 7. Adversarial & Chaos Resilience Suite
# ---------------------------------------------------------------------------
def build_adversarial_suite(sample_docx: Path, sample_xlsx: Path):
    print("[7/7] Building 15 adversarial/chaos resilience scenarios...", flush=True)
    dst_dir = BASE / "files_chaos"
    dst_dir.mkdir(parents=True, exist_ok=True)
    cases = []

    def add(name, filename, data: bytes):
        p = dst_dir / filename
        p.write_bytes(data)
        cases.append({
            "id": name, "path": str(p), "format": "adversarial_chaos",
            "url": None, "size_bytes": len(data),
        })

    # 3-level nested ZIP containing HTML, CSV, JSON, DOCX, XLSX
    inner_buf = io.BytesIO()
    with zipfile.ZipFile(inner_buf, "w") as z:
        z.writestr("level3/note.html", "<h1>Deep Level 3</h1><p>Nested HTML inside 3 ZIPs.</p>")
        z.writestr("level3/metrics.csv", "k,v\nlatency_ms,2.5\naccuracy,99.1\n")
    mid_buf = io.BytesIO()
    with zipfile.ZipFile(mid_buf, "w") as z:
        z.writestr("level2/deep.zip", inner_buf.getvalue())
        z.writestr("level2/meta.json", '{"nested": true, "depth": 2}')
    outer_buf = io.BytesIO()
    with zipfile.ZipFile(outer_buf, "w") as z:
        z.writestr("level1/mid.zip", mid_buf.getvalue())
        if sample_docx.exists():
            z.writestr("level1/doc.docx", sample_docx.read_bytes())
        if sample_xlsx.exists():
            z.writestr("level1/sheet.xlsx", sample_xlsx.read_bytes())
    add("chaos_nested_3level_zip", "nested3.zip", outer_buf.getvalue())

    # Path traversal ZIP (must NOT write/escape or crash)
    trav_buf = io.BytesIO()
    with zipfile.ZipFile(trav_buf, "w") as z:
        z.writestr("../../etc/passwd.txt", "safe_payload_should_not_escape")
        z.writestr("normal/hello.txt", "Normal sibling entry")
    add("chaos_zip_path_traversal", "traversal.zip", trav_buf.getvalue())

    # Corrupt/truncated files (must return clean error or empty, NEVER panic/crash)
    add("chaos_corrupt_zip", "corrupt.zip", b"PK\x03\x04\x14\x00\x00\x00truncated_garbage_bytes")
    add("chaos_corrupt_docx", "corrupt.docx", b"PK\x03\x04not_a_real_docx_at_all")
    add("chaos_corrupt_xlsx", "corrupt.xlsx", b"PK\x03\x04not_a_real_xlsx")
    add("chaos_corrupt_pptx", "corrupt.pptx", b"PK\x03\x04not_a_real_pptx")
    add("chaos_corrupt_pdf", "corrupt.pdf", b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\ntruncated_xref")
    add("chaos_corrupt_epub", "corrupt.epub", b"PK\x03\x04corrupt_epub")
    add("chaos_corrupt_msg", "corrupt.msg", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1truncated_ole2")
    add("chaos_corrupt_ipynb", "corrupt.ipynb", b'{"cells": [{"cell_type": "code", "source": [UNCLOSED')

    # Empty 0-byte files across extensions
    for ext in ("txt", "html", "csv", "json"):
        add(f"chaos_empty_{ext}", f"empty.{ext}", b"")

    # Deeply nested HTML (250 nested divs — stack overflow test)
    deep_html = ("<div>" * 250) + "<h1>Survived 250 nested divs</h1><p>Payload intact.</p>" + ("</div>" * 250)
    add("chaos_deep_html_250", "deep250.html", deep_html.encode("utf-8"))

    print(f"      Built {len(cases)} adversarial/chaos scenarios", flush=True)
    return cases


# ---------------------------------------------------------------------------
# Metrics: Unigram F1, Bigram Reading-Order F1, Structural Fidelity
# ---------------------------------------------------------------------------
def tokenize(text: str):
    norm = re.sub(r"\\([_\*\[\]\(\)])", r"\1", text)
    return [w.lower() for w in WORD_RE.findall(norm)]


def counter_prf(rw: collections.Counter, cw: collections.Counter):
    if not rw and not cw:
        return 1.0, 1.0, 1.0
    ov = sum((rw & cw).values())
    rt, ct = sum(rw.values()), sum(cw.values())
    rec = ov / rt if rt else 0.0
    prec = ov / ct if ct else 0.0
    f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) else 0.0
    return rec, prec, f1


def score_pair(py_text: str, rs_text: str):
    pw = tokenize(py_text)
    rw = tokenize(rs_text)
    rec, prec, uni_f1 = counter_prf(collections.Counter(pw), collections.Counter(rw))

    # Bigram F1 measures reading-order preservation!
    pb = collections.Counter(zip(pw, pw[1:])) if len(pw) >= 2 else collections.Counter(pw)
    rb = collections.Counter(zip(rw, rw[1:])) if len(rw) >= 2 else collections.Counter(rw)
    _, _, bi_f1 = counter_prf(pb, rb)

    # Structural signals
    py_h = collections.Counter(h.strip().lower() for h in HEADING_RE.findall(py_text))
    rs_h = collections.Counter(h.strip().lower() for h in HEADING_RE.findall(rs_text))
    head_f1 = counter_prf(py_h, rs_h)[2] if (py_h or rs_h) else None

    py_l = collections.Counter(LINK_RE.findall(py_text))
    rs_l = collections.Counter(LINK_RE.findall(rs_text))
    link_f1 = counter_prf(py_l, rs_l)[2] if (py_l or rs_l) else None

    py_tbl = len(TABLE_ROW_RE.findall(py_text))
    rs_tbl = len(TABLE_ROW_RE.findall(rs_text))
    tbl_ratio = (min(py_tbl, rs_tbl) / max(py_tbl, rs_tbl)) if (py_tbl or rs_tbl) else None

    return {
        "rec": rec, "prec": prec, "uni_f1": uni_f1, "bi_f1": bi_f1,
        "head_f1": head_f1, "link_f1": link_f1, "tbl_ratio": tbl_ratio,
    }


def run_monitored(cmd):
    t0 = time.perf_counter()
    proc = subprocess.run(["/usr/bin/time", "-l", *cmd], capture_output=True, text=True)
    wall_s = time.perf_counter() - t0
    if proc.returncode != 0:
        raise RuntimeError(f"Command failed ({proc.returncode}): {proc.stderr[-600:]}")
    m = re.search(r"(\d+)\s+maximum resident set size", proc.stderr)
    rss_mb = int(m.group(1)) / (1024 * 1024) if m else 0.0
    return wall_s, rss_mb


def main():
    BASE.mkdir(parents=True, exist_ok=True)
    xlsx = fetch_hf_xlsx(limit=150)
    pptx = fetch_hf_pptx(per_source=50)
    docx_trk = fetch_hf_docx_tracked(limit=100)
    ipynb = fetch_hf_ipynb()
    web = build_multilingual_web_suite()
    sample_docx = Path(docx_trk[0]["path"]) if docx_trk else Path()
    sample_xlsx = Path(xlsx[0]["path"]) if xlsx else Path()
    sample_pptx = Path(pptx[0]["path"]) if pptx else Path()
    enc = build_encoding_and_sniffing_suite(sample_docx, sample_xlsx, sample_pptx)
    chaos = build_adversarial_suite(sample_docx, sample_xlsx)

    manifest = xlsx + pptx + docx_trk + ipynb + web + enc + chaos
    mpath = BASE / "manifest.json"
    mpath.write_text(json.dumps(manifest), encoding="utf-8")
    tot_mb = sum(e["size_bytes"] for e in manifest) / (1024 * 1024)
    print(f"\n=== REAL-WORLD MULTI-SCENARIO AUDIT: {len(manifest)} files, {tot_mb:.2f} MB ===", flush=True)

    py_out, rs_out = BASE / "out_py", BASE / "out_rs"
    py_res, rs_res = BASE / "py_results.json", BASE / "rs_results.json"

    print("Running Original Python markitdown...", flush=True)
    py_wall, py_rss = run_monitored([PY_BIN, PY_RUNNER, str(mpath), str(py_out), str(py_res)])
    py_data = json.loads(py_res.read_text())
    print(f"  Python done: {py_data['total_ms']/1000:.2f}s batch | Peak RSS: {py_rss:.1f} MB", flush=True)

    print("Running Native Rust markitdown-nano-rs...", flush=True)
    rs_wall, rs_rss = run_monitored([RS_RUNNER, str(mpath), str(rs_out), str(rs_res)])
    rs_data = json.loads(rs_res.read_text())
    print(f"  Rust done:   {rs_data['total_ms']/1000:.2f}s batch | Peak RSS: {rs_rss:.1f} MB", flush=True)

    py_map = {r["id"]: r for r in py_data["results"]}
    rs_map = {r["id"]: r for r in rs_data["results"]}

    order = [
        "hf_xlsx_real", "hf_pptx_real", "hf_docx_tracked", "hf_ipynb_real",
        "real_web_multilingual", "encoding_and_sniffing", "adversarial_chaos",
    ]
    groups = collections.defaultdict(lambda: {
        "n": 0, "bytes": 0, "py_ok": 0, "rs_ok": 0, "both_ok": 0,
        "py_ms": 0.0, "rs_ms": 0.0,
        "recs": [], "uni": [], "bi": [], "head": [], "link": [], "tbl": [],
        "worst": [], "rs_only_err": [], "py_only_err": [],
    })

    for e in manifest:
        fid = e["id"]
        fmt = e["format"]
        g = groups[fmt]
        pr, rr = py_map[fid], rs_map[fid]
        g["n"] += 1
        g["bytes"] += e["size_bytes"]
        g["py_ms"] += pr["ms"]
        g["rs_ms"] += rr["ms"]
        if pr["ok"]:
            g["py_ok"] += 1
        if rr["ok"]:
            g["rs_ok"] += 1
        if pr["ok"] and not rr["ok"]:
            g["rs_only_err"].append((fid, rr["error"]))
        if rr["ok"] and not pr["ok"]:
            g["py_only_err"].append((fid, pr["error"]))
        if pr["ok"] and rr["ok"]:
            g["both_ok"] += 1
            pt = (py_out / f"{fid}.md").read_text(encoding="utf-8", errors="replace")
            rt = (rs_out / f"{fid}.md").read_text(encoding="utf-8", errors="replace")
            sc = score_pair(pt, rt)
            g["recs"].append(sc["rec"])
            g["uni"].append(sc["uni_f1"])
            g["bi"].append(sc["bi_f1"])
            if sc["head_f1"] is not None:
                g["head"].append(sc["head_f1"])
            if sc["link_f1"] is not None:
                g["link"].append(sc["link_f1"])
            if sc["tbl_ratio"] is not None:
                g["tbl"].append(sc["tbl_ratio"])
            g["worst"].append((sc["uni_f1"], sc["bi_f1"], fid, len(pt), len(rt)))

    def avg(xs):
        return f"{sum(xs)/len(xs)*100:6.2f}%" if xs else "    N/A"

    print("\n" + "=" * 138)
    print(
        f"{'Scenario':<22} | {'Docs':>4} | {'MB':>6} | {'PyOK':>4} | {'RsOK':>4} | {'Py s':>6} | {'Rs s':>6} | "
        f"{'Speed':>6} | {'Recall':>7} | {'WordF1':>7} | {'OrderF1':>7} | {'HeadF1':>7} | {'LinkF1':>7} | {'TblRow':>7}"
    )
    print("-" * 138)
    for fmt in order:
        g = groups[fmt]
        ps, rs = g["py_ms"] / 1000.0, g["rs_ms"] / 1000.0
        sp = ps / rs if rs > 0 else 0.0
        print(
            f"{fmt:<22} | {g['n']:4d} | {g['bytes']/1e6:6.2f} | {g['py_ok']:4d} | {g['rs_ok']:4d} | "
            f"{ps:6.2f} | {rs:6.2f} | {sp:5.1f}x | {avg(g['recs'])} | {avg(g['uni'])} | {avg(g['bi'])} | "
            f"{avg(g['head'])} | {avg(g['link'])} | {avg(g['tbl'])}"
        )
    print("-" * 138)
    all_uni = [x for fmt in order if fmt != "adversarial_chaos" for x in groups[fmt]["uni"]]
    all_bi = [x for fmt in order if fmt != "adversarial_chaos" for x in groups[fmt]["bi"]]
    tot_ps, tot_rs = py_data["total_ms"] / 1000.0, rs_data["total_ms"] / 1000.0
    print(
        f"{'TOTAL (ALL 7)':<22} | {len(manifest):4d} | {tot_mb:6.2f} | "
        f"{sum(g['py_ok'] for g in groups.values()):4d} | {sum(g['rs_ok'] for g in groups.values()):4d} | "
        f"{tot_ps:6.2f} | {tot_rs:6.2f} | {tot_ps/tot_rs:5.1f}x | {'':>7} | {avg(all_uni)} | {avg(all_bi)} |"
    )
    print("=" * 138)
    print(f"Peak RSS Memory: Python = {py_rss:.1f} MB  |  Rust = {rs_rss:.1f} MB  ({py_rss/rs_rss:.1f}x less memory)")

    # Print diagnostics for worst files & errors per scenario
    print("\n--- DIAGNOSTICS (Worst Files & Rust-only Errors per Scenario) ---")
    for fmt in order:
        g = groups[fmt]
        g["worst"].sort()
        bad = [x for x in g["worst"] if x[0] < 0.90][:4]
        if bad or g["rs_only_err"] or g["py_only_err"]:
            print(f"\n[{fmt}] rs_only_err={len(g['rs_only_err'])} py_only_err={len(g['py_only_err'])}")
            for fid, err in g["rs_only_err"][:4]:
                print(f"  RS_ERR {fid}: {err[:120]}")
            for fid, err in g["py_only_err"][:4]:
                print(f"  PY_ERR {fid}: {err[:120]}")
            for uf, bf, fid, pl, rl in bad:
                print(f"  LOW_F1 {fid:<26} wordF1={uf*100:5.1f}% orderF1={bf*100:5.1f}% py_len={pl:<6} rs_len={rl:<6}")


if __name__ == "__main__":
    main()
