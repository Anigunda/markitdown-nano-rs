# markitdown-nano-rs

A blazing-fast, single-binary **Rust** port of [Microsoft MarkItDown](https://github.com/microsoft/markitdown) (202k ★), distilled in two stages:

1. **Stage 1 (`nanolize` → Python `markitdown-nano`)**: Distilled `microsoft/markitdown` from **44 files / 8,606 LOC / 66,716 tokens** down to **17 files / 3,339 LOC / 35,189 tokens (−47.3%)**, verified against **26/26 frozen `nanolize` checks** + fresh-venv installation.
2. **Stage 2 (`markitdown-nano-rs` in Rust)**: Ported the distilled nano core to pure native Rust — compiling to a **6.0 MB** zero-dependency CLI binary (with **automatic multi-core batch/folder conversion** + **built-in stdio MCP server**) AND a **2.5 MB** drop-in **`abi3-py39` Python wheel** (`PyO3` + `Rayon`, GIL-free) that hits **1,092.7 MB/s (202× faster than Python)** directly inside Python.

## Install

### Python (drop-in PyO3 wheel, Python 3.9+, zero dependencies)

```bash
pip install markitdown-nano-rs
```

```python
from markitdown_nano import MarkItDown

md = MarkItDown()
res = md.convert("report.docx")
print(res.markdown)

# Multi-core parallel batch conversion (releases the GIL across all CPU cores)
results = md.convert_batch(["a.docx", "b.xlsx", "c.pptx", "d.pdf"])
```

### Prebuilt CLI Binary (macOS / Linux / Windows)

Download the prebuilt binary + `SHA256SUMS.txt` from [GitHub Releases](https://github.com/Anigunda/markitdown-nano-rs/releases/latest), or install in one line on macOS / Linux:

```bash
# macOS (arm64/x86_64) & Linux (x86_64 musl / arm64)
VER="v0.1.0"
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)  TARGET="aarch64-apple-darwin" ;;
  Darwin-x86_64) TARGET="x86_64-apple-darwin" ;;
  Linux-x86_64)  TARGET="x86_64-unknown-linux-musl" ;;
  Linux-aarch64) TARGET="aarch64-unknown-linux-gnu" ;;
esac
curl -sSfL "https://github.com/Anigunda/markitdown-nano-rs/releases/download/${VER}/markitdown-nano-rs-${VER}-${TARGET}.tar.gz" | tar xz markitdown
./markitdown --help
```

*(Prefer building locally? See [Build from Source](#build-from-source) below.)*

## Headline Comparison

| Metric | Original `markitdown` (Python) | `markitdown-nano` (Python) | `markitdown-nano-rs` (Rust / PyO3) | Delta vs Original |
|---|---:|---:|---:|---:|
| **Source files** | 44 | 17 | **8** | **−81.8%** |
| **Runtime footprint** | 446 MB venv | 446 MB venv | **6.0 MB CLI / 2.5 MB `.whl`** | **−98.7% / −99.4%** |
| **12-format CLI batch** | 6,300.9 ms | 6,418.1 ms | **58.2 ms** | **108.3× faster** |
| **416 real HF Office/IPYNB (CLI auto-parallel)** | 38.41 s (1,187 MB RSS) | — | **0.22 s (108.7 MB RSS)** | **174.6× faster (`936 MB/s`)** |
| **416 real HF Office/IPYNB (Python PyO3 wheel)** | 38.41 s | — | **0.19 s (`1,093 MB/s`)** | **202.0× faster** |

## Benchmark (Apple Silicon, Median CLI Wall Time)

Measured by [`bench.py`](bench.py) on Microsoft's real `tests/test_files/` fixtures (includes CLI startup + file parsing + Markdown rendering):

| Format | Original Python | `markitdown-nano` (Python) | `markitdown-nano-rs` (Rust) | Speedup |
|---|---:|---:|---:|---:|
| DOCX | 400.0 ms | 423.7 ms | **4.7 ms** | **85.1×** |
| XLSX | 481.1 ms | 639.3 ms | **3.0 ms** | **163.0×** |
| XLS (legacy) | 500.3 ms | 477.9 ms | **2.6 ms** | **194.0×** |
| PPTX | 485.8 ms | 497.1 ms | **3.1 ms** | **155.2×** |
| PDF | 621.7 ms | 579.9 ms | **6.8 ms** | **91.7×** |
| EPUB | 471.7 ms | 493.0 ms | **2.7 ms** | **173.2×** |
| Outlook MSG | 507.2 ms | 480.5 ms | **2.5 ms** | **202.6×** |
| HTML | 496.8 ms | 503.2 ms | **3.0 ms** | **163.8×** |
| CSV (CP932) | 500.3 ms | 488.1 ms | **2.5 ms** | **203.6×** |
| RSS / Atom XML | 538.5 ms | 542.8 ms | **5.7 ms** | **93.7×** |
| Jupyter `.ipynb` | 479.4 ms | 481.8 ms | **2.5 ms** | **194.6×** |
| ZIP (nested multi-format) | 818.1 ms | 810.7 ms | **19.1 ms** | **42.8×** |
| **TOTAL (12 formats)** | **6,300.9 ms** | **6,418.1 ms** | **58.2 ms** | **108.3×** |

## Large-Scale Warm Stress Test & Accuracy Audit (533 Files, 25.93 MB)

To eliminate Python CLI startup bias and test accuracy at scale, [`stress_test.py`](stress_test.py) runs **1 warm Python process** vs **1 warm single-threaded Rust process** across **533 files** (all 33 real Microsoft document fixtures + 500 generated multi-section DOCX, 400-row multi-sheet XLSX, 25-slide PPTX, HTML, 2,500-row CSV, IPYNB, RSS, EPUB, and nested ZIP archives) and scores Word Recall / F1 against Original `microsoft/markitdown`:

| Format | Files | Size | Py Time | Rust Time | Speedup | Word Recall | Word F1 |
|---|---:|---:|---:|---:|---:|---:|---:|
| CSV | 61 | 9.89 MB | 644 ms | 125 ms | **5.1×** | 100.00% | **100.00%** |
| DOCX | 64 | 0.32 MB | 2,373 ms | 18 ms | **132.3×** | 99.99% | **99.99%** |
| EPUB | 51 | 0.31 MB | 317 ms | 10 ms | **32.2×** | 100.00% | **100.00%** |
| HTML / Wiki / SERP | 83 | 2.49 MB | 1,170 ms | 38 ms | **30.7×** | 99.95% | **99.96%** |
| IPYNB | 61 | 0.66 MB | 122 ms | 3 ms | **42.5×** | 100.00% | **100.00%** |
| JSON | 2 | 0.01 MB | 4 ms | <1 ms | **59.1×** | 100.00% | **100.00%** |
| Outlook MSG | 1 | 0.01 MB | 2 ms | <1 ms | **40.1×** | 100.00% | **100.00%** |
| PDF | 10 | 1.79 MB | 629 ms | 42 ms | **14.8×** | 99.08% | **97.53%** |
| PPTX | 56 | 5.50 MB | 1,890 ms | 42 ms | **45.1×** | 99.88% | **99.94%** |
| RSS / Atom | 51 | 1.32 MB | 547 ms | 15 ms | **35.4×** | 99.92% | **99.96%** |
| XLS (legacy) | 1 | 0.03 MB | 8 ms | <1 ms | **41.7×** | 100.00% | **100.00%** |
| XLSX | 51 | 2.64 MB | 11,647 ms | 165 ms | **70.7×** | 96.74% | **96.89%** |
| ZIP (nested) | 41 | 0.98 MB | 1,364 ms | 34 ms | **39.6×** | 99.86% | **99.92%** |
| **TOTAL** | **533** | **25.93 MB** | **20.79 s** | **0.52 s** | **40.0×** | — | **99.63%** |

- **Warm single-thread throughput**: **1.19 MB/s** (Python) → **47.52 MB/s** (Rust) (**40.0× faster** pure CPU, zero startup bias).
- **Zero crashes**: 533/533 files converted cleanly.
- **Why XLSX is 96.89% F1**: Pandas zero-pads float columns (`39.90` vs `39.9`); zero missing cells.
- **Why `pdf_cleanup_mixed.pdf` is the single lowest file (75.33% F1)**: Python's `pdfminer` glues prose words together without spaces (`largelanguagemodels`, `arebecomingacrucialbuildingblock...`), whereas Rust extracts properly spaced English words.

## Real-World Hugging Face 4-Dataset Load Test (2,420 H2H Docs + 10,000-Page Sweep)

Measured by [`hf_load_test.py`](hf_load_test.py) on **real, public, ungated Hugging Face datasets** (warm single-thread process, monitored with macOS `/usr/bin/time -l` for Peak RSS memory, P50/P99 latencies, and Word Recall / F1 accuracy):

| Hugging Face Dataset | Docs | Size | Py OK | Rs OK | Py Time | Rs Time | Speedup | Rs P50 / P99 | Word Recall | F1 vs Py |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| [`franktheglock/html-to-markdown-10000-pairs`](https://huggingface.co/datasets/franktheglock/html-to-markdown-10000-pairs) | 2,000 | 7.60 MB | 2,000 | **2,000** | 7.57 s | **0.18 s** | **41.7×** | 0.08 / 0.23 ms | **100.00%** | **100.00%** |
| [`arthrod/neurotic_docx_bench-fixtures`](https://huggingface.co/datasets/arthrod/neurotic_docx_bench-fixtures) | 200 | 17.41 MB | 200 | **200** | 10.32 s | **0.07 s** | **141.4×** | 0.19 / 2.81 ms | **97.42%** | **98.21%** |
| [`allenai/olmOCR-bench`](https://huggingface.co/datasets/allenai/olmOCR-bench) (arxiv, tables, multi-col, headers) | 120 | 26.29 MB | 120 | **120** | 9.05 s | **0.39 s** | **23.4×** | 1.73 / 15.84 ms | 91.46% | **90.39%** |
| [`pixparse/pdfa-eng-wds`](https://huggingface.co/datasets/pixparse/pdfa-eng-wds) (PDF/A stream) | 100 | 32.09 MB | 100 | **100** | 34.65 s | **2.71 s** | **12.8×** | 5.39 / 760.88 ms | 95%+ | **95.16%** |
| **TOTAL (1-Thread Head-to-Head)** | **2,420** | **79.53 MB** | **2,420** | **2,420** | **61.83 s** | **3.54 s** | **17.5×** | — | — | **98.97%** |
| **TOTAL (10-Thread Rayon Parallel)** | **2,420** | **79.53 MB** | — | **2,420** | **61.83 s** | **1.35 s** | **45.7×** | **58.81 MB/s** | **1,790 docs/s** | **242.3 MB RSS** |
| **10k HTML Endurance (1-Thread Rust)** | **10,000** | **36.31 MB** | — | **10,000** | — | **1.27 s** | **7,852 docs/s** | **28.51 MB/s** | — | **39.9 MB RSS** |
| **10k HTML Endurance (10-Thread Rayon)** | **10,000** | **36.31 MB** | — | **10,000** | — | **0.51 s** | **19,571 docs/s** | **71.06 MB/s** | — | **43.3 MB RSS** |

- **Peak RSS Memory (`/usr/bin/time -l`)**: **293.3 MB** (1-thread Python) → **131.1 MB** (1-thread Rust, **2.2× less memory**) and **242.3 MB** (10-thread Rayon, still lower than single-threaded Python); **43.3 MB** across 10,000 HTML pages on 10 threads.
- **Warm Throughput**: **1.29 MB/s (39.1 docs/s)** in Python → **22.45 MB/s (683 docs/s)** in 1-thread Rust → **58.81 MB/s (1,790 docs/s)** in 10-thread Rayon (**45.7× faster** overall; **19,571 docs/s** on 10,000 real HTML pages).
- **HTML Accuracy vs HF Ground-Truth Markdown (2,000 pages)**: Original Python F1 = **99.70%** | Rust F1 = **99.70%** (exact tie).
- **Wild-document reliability**: **2,420/2,420 (100%)** converted with **zero crashes/panics**. An initial wild-PDF pass caught `pdf-extract` panicking on 6/220 malformed PDFs (fixed via a deep `lopdf` page-by-page + CJK UCS-2 / `/ToUnicode` CMap / Form XObject fallback, lifting 100-doc `pdfa-eng-wds` F1 from 90.21% → **95.16%** and rescuing all 5 previously-0% PDFs to **96.1%–100.0%**). Wild-DOCX auditing caught `mc:Fallback` textbox duplication, `wp:docPr[@descr]` alt text, VML `imagedata` + TIFF/EMF/WMF embeds, `<w:tab/>` spacing, and OMML `\sqrt[n]{x}` root degrees (lifting real DOCX Word F1 from 95.94% → **98.21%**).

## Real-World Multi-Scenario, Reading-Order & Adversarial Audit (485 Files, 213.98 MB)

Measured by [`realworld_accuracy_audit.py`](realworld_accuracy_audit.py) across 7 messy production scenarios — scoring **Word Recall**, **Word F1**, **Bigram Reading-Order F1**, **Heading F1**, **Link F1**, and **Table Row fidelity**:

| Scenario | Docs | Size | Py Time | Rs Time | Speedup | Word F1 | Order F1 | Head / Link / Tbl |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| Real Spreadsheets (`KAKA22/SpreadsheetBench` `.xlsx`, data cells) | 150 | 5.36 MB | 24.23 s | **0.28 s** | **86.5×** | **92.30%** | **82.81%** | 100% / — / 90.0% |
| Real Presentations (`pptx-format-error-200` + `scientific-pptx`) | 100 | 170.42 MB | 6.85 s | **0.78 s** | **8.8×** | **95.37%** | **87.79%** | 59.5% / — / 90.7% |
| Redlined & Commented Word (`neurotic_docx_bench` tracked `.docx`) | 100 | 10.59 MB | 7.07 s | **0.06 s** | **113.2×** | **97.71%** | **95.83%** | 85.5% / 82.9% / 77.8% |
| Real Jupyter Notebooks (`stpete2/ipynb`, 66 `.ipynb`) | 66 | 31.49 MB | 0.26 s | **0.02 s** | **12.7×** | **100.00%** | **100.00%** | 100% / 100% / 100% |
| Multilingual & Malformed Web (CJK, RTL Arabic/Hebrew, Wiki, SERP, RSS/Atom) | 30 | 0.02 MB | 0.08 s | **<0.01 s** | **41.0×** | **99.69%** | **99.23%** | 96.7% / 100% / 100% |
| Encoding Chaos & Magic Sniffing (UTF-16/CP932/Win1252/GBK/Latin-1/no-ext) | 24 | 6.46 MB | 0.32 s | **<0.01 s** | **87.6×** | **87.35%\*** | **81.95%\*** | 87.5% / 44.4% / 87.7% |
| Adversarial & Chaos (3-level ZIP, path traversal, corrupt binaries, 250-div HTML) | 15 | 0.04 MB | 0.10 s | **<0.01 s** | **52.7×** | **94.72%** | **92.20%** | 100% / 66.7% / 91.2% |
| **TOTAL (485 real-world files, 1-thread)** | **485** | **213.98 MB** | **39.00 s** | **1.18 s** | **33.1×** | — | — | **21.5× less RSS** |
| **Main CLI Auto-Parallel (416 Office + IPYNB)** | **416** | **207.76 MB** | **38.41 s** | **0.22 s** | **174.6×** | **936 MB/s** | **1,874 docs/s** | **108.7 MB RSS** |

- **Peak RSS Memory (`/usr/bin/time -l`)**: **1,187.0 MB (1.19 GB)** in Python → **55.1 MB** in Rust (**21.5× less memory** on 214 MB of real PPTX/XLSX/DOCX/IPYNB).
- **Where Rust beat Original Python outright**:
  - **Jupyter Notebooks**: Rust converted **66/66**; Python crashed on `hfipynb_060` with `UnicodeDecodeError: 'ascii' codec`.
  - **Latin-1 CSV (`enc_csv_latin1`)**: Rust (`chardetng`) decoded `René | Montréal | Zoë | Zürich` cleanly; Python (`charset_normalizer`) produced mojibake (`Renķ | Montrķal | Zoļ | Z³rich`).
  - **Misnamed Office file (`disguised_docx.zip`)**: Rust sniffed the ZIP interior and extracted clean Word Markdown; Python dumped 142 KB of raw `[Content_Types].xml`. *(Both cases lowered the naive `F1 vs Python` score marked `*` because Rust was more accurate than Python!)*
  - **ZIP Path Traversal (`../../etc/passwd.txt`)**: Rust rejected it via `ArchiveLimits`; Python extracted it.
  - **Excel Spreadsheets**: Rust emits clean empty cells without pandas' synthetic `NaN` / `Unnamed: N` filler spam and formats Excel serial dates/times directly to ISO (`2021-01-13`, `11:30:00`).

## Safety, Fuzzing & Automated Verification

Every push and PR is gated in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) across **17 test suites** and **2,600+ fuzz inputs**:

- **22 Microsoft Upstream Fixtures** ([`tests/markitdown_vectors.rs`](tests/markitdown_vectors.rs)) — `9/9` suites passing against upstream `microsoft/markitdown` `tests/test_files/`
- **Unit, CLI, MCP & Security Suite** ([`tests/unit_smoke.rs`](tests/unit_smoke.rs)) — `6/6` suites covering DOCX tracked changes/field hyperlinks/OMML/alt-text, single-file & parallel directory CLI modes, stdio MCP JSON-RPC handshake/tools, and cross-platform POSIX/Windows ZIP path-traversal blocking
- **Deterministic Mutation & Chaos Fuzzer** ([`tests/fuzz_safety.rs`](tests/fuzz_safety.rs)) — **2,600** randomized, truncated, and bit-flipped inputs across all 14 formats + malformed URIs, plus a **20,000-nested-`<div>`** HTML stack-overflow test and **15-level nested ZIP** recursion test (**0 panics, 0 OOMs, 0 stack overflows**)
- **Compiler-Enforced Panic Ban** — `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` across the library, CLI, MCP server, and PyO3 crate (`0` Clippy warnings, `0` Rustdoc warnings)
- **Dependency Security** — Automated `RustSec` CVE audit (`quick-xml 0.42`, `zip 9.9`, **0 known vulnerabilities**)

## Supported Formats

- **Office & Ebooks**: `.docx` (headings, lists, tables, hyperlinks, OMML math, images), `.xlsx`, `.xls`, `.pptx` (slides, titles, tables, charts, images, speaker notes), `.epub`, `.msg` (Outlook OLE2/CFB)
- **PDF**: `.pdf` text and tabular/form cleanup
- **Web & Feeds**: `.html` / `.htm`, Wikipedia (`#mw-content-text`), Bing SERP (decodes `u=a1...` redirects), RSS & Atom XML
- **Structured Text & Archives**: `.csv` (auto-detects UTF-8, Shift-JIS/CP932, etc.), `.ipynb`, `.json` (UTF-8-first with late non-ASCII support), `.txt`, `.md`, recursive `.zip` (with `ArchiveLimits` zip-bomb & path-traversal protection)
- **URIs & Stdin**: `file://`, `data:`, stdin piping, and `--keep-data-uris`

## CLI Usage

```bash
# Convert a single file to stdout (zero thread-pool overhead, ~3-5 ms)
markitdown document.docx

# Write a single output file
markitdown presentation.pptx -o slides.md

# Convert an entire folder (or multiple folders/files) in parallel across all CPU cores automatically
markitdown ./docs/ -o ./markdown_out/

# Convert multiple folders/files with an explicit thread cap (-j) or quiet summary (-q)
markitdown ./reports/ ./slides/ -o ./out/ -j 4

# Preserve full base64 data URIs
markitdown document.docx --keep-data-uris

# Pipe from stdin with extension hint
cat data.csv | markitdown -x .csv
```

## Built-In Zero-Python MCP Server (`markitdown --mcp`)

Run the same 6.0 MB binary as a spec-compliant stdio Model Context Protocol (MCP) server for Claude Desktop, Cursor, or Antigravity — zero Python or Node runtime required:

```json
{
  "mcpServers": {
    "markitdown": {
      "command": "/path/to/markitdown",
      "args": ["--mcp"]
    }
  }
}
```

Exposes two tools:
- `convert_to_markdown(uri, keep_data_uris?)` — converts any local file path, `file://`, or `data:` URI
- `convert_directory(path, output_dir?, keep_data_uris?, max_files?)` — recursively converts an entire folder in parallel across all CPU cores

## Drop-In Python Bindings (PyO3 + Rayon, GIL-Free)

Install prebuilt wheels via `pip install markitdown-nano-rs` (Python 3.9–3.14+, zero dependencies):

```python
from markitdown_nano import MarkItDown

md = MarkItDown()

# Drop-in compatible single-file / stream / bytes / URI conversion (releases the GIL)
res = md.convert("report.docx")
print(res.markdown)      # or res.text_content

# Multi-core parallel batch conversion directly inside Python (1,093 MB/s on 416 real HF Office/IPYNB docs)
results = md.convert_batch(["a.docx", "b.xlsx", "c.pptx", "d.pdf"])
```

## Build from Source

```bash
# CLI binary
cargo build --release
./target/release/markitdown --help

# Python wheel locally (requires maturin)
cd python && maturin build --release
pip install target/wheels/markitdown_nano_rs-*.whl
```

## Architecture (`src/` + `python/`)

- `src/detect.rs` — magic-byte/ZIP/OLE2 sniffing, UTF-8-first + `chardetng`/`encoding_rs` decoding, `ArchiveLimits` safe ZIP extraction, URI parsing
- `src/html.rs` — HTML5 → Markdown renderer, Wikipedia, Bing SERP, RSS/Atom
- `src/text.rs` — PlainText, JSON, CSV, Jupyter Notebook, recursive ZIP
- `src/office.rs` — DOCX (tracked changes, field hyperlinks, OMML, images, tables), XLSX/XLS (`calamine` + ISO dates), PPTX (true slide order + `(top, left)` visual sorting), EPUB, Outlook MSG (`cfb`)
- `src/pdf.rs` — Pure-Rust PDF text & table/form extraction + deep `lopdf` CJK UCS-2 / `/ToUnicode` CMap / Form XObject fallback
- `src/mcp.rs` — Zero-dependency JSON-RPC 2.0 MCP server over stdio (`--mcp`)
- `src/lib.rs` / `src/main.rs` — Library API & `clap` CLI with auto-parallel Rayon batch mode
- `python/` — PyO3 + `maturin` `abi3-py39` Python wheel (`markitdown_nano`)

## License

MIT (matching upstream `microsoft/markitdown`).
