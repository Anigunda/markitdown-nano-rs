#!/usr/bin/env python3
"""Warm single-process Python markitdown batch runner (exact mirror of Rust examples/batch_bench.rs)."""
import json
import os
import sys
import time
from pathlib import Path

_orig_src = os.environ.get(
    "MARKITDOWN_ORIG_SRC",
    str(Path(__file__).resolve().parent.parent / "markitdown/packages/markitdown/src"),
)
if Path(_orig_src).is_dir():
    sys.path.insert(0, _orig_src)
from markitdown import MarkItDown, StreamInfo


def main():
    if len(sys.argv) < 4:
        sys.exit("Usage: py_batch_bench.py <manifest.json> <out_dir> <results.json>")
    manifest = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
    out_dir = Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)

    md = MarkItDown()
    if manifest:
        try:
            first = manifest[0]
            si = StreamInfo(url=first.get("url")) if first.get("url") else None
            md.convert_local(first["path"], stream_info=si)
        except Exception:
            pass

    results = []
    t_total0 = time.perf_counter()
    for entry in manifest:
        fid = entry["id"]
        path = entry["path"]
        fmt = entry["format"]
        url = entry.get("url")
        size_bytes = entry.get("size_bytes", 0)
        t0 = time.perf_counter()
        try:
            si = StreamInfo(url=url) if url else None
            doc = md.convert_local(path, stream_info=si)
            ms = (time.perf_counter() - t0) * 1000.0
            (out_dir / f"{fid}.md").write_text(doc.markdown, encoding="utf-8")
            results.append({
                "id": fid, "format": fmt, "size_bytes": size_bytes,
                "ok": True, "ms": ms, "out_chars": len(doc.markdown), "error": None,
            })
        except Exception as e:
            ms = (time.perf_counter() - t0) * 1000.0
            results.append({
                "id": fid, "format": fmt, "size_bytes": size_bytes,
                "ok": False, "ms": ms, "out_chars": 0, "error": str(e)[:200],
            })
    total_ms = (time.perf_counter() - t_total0) * 1000.0
    Path(sys.argv[3]).write_text(
        json.dumps({"total_ms": total_ms, "count": len(results), "results": results}),
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
