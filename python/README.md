# markitdown-nano-rs (Python Bindings)

Drop-in native Rust replacement for [Microsoft MarkItDown](https://github.com/microsoft/markitdown) powered by PyO3 + Rayon (GIL-released).

## Usage

```python
from markitdown_nano import MarkItDown

md = MarkItDown()

# Drop-in compatible single-file conversion
res = md.convert("report.docx")
print(res.markdown)      # or res.text_content

# Stream / bytes / URI conversion
res = md.convert(b"<h1>Hello</h1>", file_extension=".html")
res = md.convert("data:text/plain;base64,SGVsbG8h")

# Multi-core parallel batch conversion (releases the Python GIL across all CPU cores)
results = md.convert_batch(["a.docx", "b.xlsx", "c.pptx", "d.pdf"])
```
