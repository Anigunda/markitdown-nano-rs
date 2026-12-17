use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use markitdown_nano::{ConvertOptions, MarkItDown};
use rayon::prelude::*;
use serde_json::{json, Value};

/// Run a spec-compliant MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
pub fn run_mcp_stdio() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let Ok(raw) = line else {
            break;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                let _ = writeln!(out, "{err_resp}");
                let _ = out.flush();
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);

        // JSON-RPC notifications (no `id`) require no response.
        let Some(req_id) = id else {
            continue;
        };

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "markitdown-nano-rs",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {}
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "tools": [
                        {
                            "name": "convert_to_markdown",
                            "description": "Convert a local file path, file:// URI, or data: URI (DOCX, XLSX, XLS, PPTX, PDF, EPUB, MSG, HTML, CSV, IPYNB, RSS/Atom, ZIP, JSON, TXT) to Markdown using native Rust.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "uri": {
                                        "type": "string",
                                        "description": "Local file path, file:// URI, or data: URI to convert."
                                    },
                                    "keep_data_uris": {
                                        "type": "boolean",
                                        "description": "Preserve full base64 image data URIs instead of truncating (default false)."
                                    }
                                },
                                "required": ["uri"]
                            }
                        },
                        {
                            "name": "convert_directory",
                            "description": "Recursively convert a directory of documents to Markdown in parallel across all CPU cores.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "path": {
                                        "type": "string",
                                        "description": "Local directory path to convert recursively."
                                    },
                                    "output_dir": {
                                        "type": "string",
                                        "description": "Optional output directory to write .md files into. If omitted, returns concatenated Markdown directly."
                                    },
                                    "keep_data_uris": {
                                        "type": "boolean",
                                        "description": "Preserve full base64 image data URIs (default false)."
                                    },
                                    "max_files": {
                                        "type": "integer",
                                        "description": "Maximum files to inline when output_dir is omitted (default 50)."
                                    }
                                },
                                "required": ["path"]
                            }
                        }
                    ]
                }
            }),
            "tools/call" => handle_tool_call(req_id, &params),
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        let _ = writeln!(out, "{response}");
        let _ = out.flush();
    }
}

fn handle_tool_call(id: Value, params: &Value) -> Value {
    let tool = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(json!({}));

    let result = match tool {
        "convert_to_markdown" => call_convert_to_markdown(&args),
        "convert_directory" => call_convert_directory(&args),
        _ => Err(format!("Unknown tool: {tool}")),
    };

    match result {
        Ok(text) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }
        }),
        Err(msg) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": msg }],
                "isError": true
            }
        }),
    }
}

fn call_convert_to_markdown(args: &Value) -> Result<String, String> {
    let uri = args
        .get("uri")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: 'uri'".to_string())?;
    let keep_data_uris = args
        .get("keep_data_uris")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let engine = MarkItDown::with_options(ConvertOptions {
        keep_data_uris,
        ..Default::default()
    });
    let res = if uri.starts_with("data:") || uri.starts_with("file:") {
        engine.convert_uri(uri, None)
    } else {
        engine.convert_path(uri, None)
    };
    res.map(|d| d.markdown).map_err(|e| e.to_string())
}

fn call_convert_directory(args: &Value) -> Result<String, String> {
    let dir_str = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required argument: 'path'".to_string())?;
    let dir = Path::new(dir_str);
    if !dir.is_dir() {
        return Err(format!("Directory does not exist: {dir_str}"));
    }
    let keep_data_uris = args
        .get("keep_data_uris")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let output_dir = args.get("output_dir").and_then(Value::as_str);
    let max_files = args
        .get("max_files")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .min(500) as usize;

    let mut files = Vec::new();
    collect_dir_files(dir, &mut files)?;
    files.sort();

    let engine = MarkItDown::with_options(ConvertOptions {
        keep_data_uris,
        ..Default::default()
    });

    if let Some(out_str) = output_dir {
        let out_root = Path::new(out_str);
        fs::create_dir_all(out_root)
            .map_err(|e| format!("Failed creating output_dir {out_str}: {e}"))?;
        let t0 = Instant::now();
        let ok = AtomicUsize::new(0);
        let errs = AtomicUsize::new(0);
        let bytes = AtomicU64::new(0);

        files.par_iter().for_each(|src| {
            let rel = src.strip_prefix(dir).unwrap_or(src);
            let mut dst = out_root.join(rel);
            dst.set_extension("md");
            if let Some(parent) = dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let sz = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
            match engine.convert_path(src, None) {
                Ok(doc) if fs::write(&dst, doc.markdown.as_bytes()).is_ok() => {
                    ok.fetch_add(1, Ordering::Relaxed);
                    bytes.fetch_add(sz, Ordering::Relaxed);
                }
                _ => {
                    errs.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        let elapsed = t0.elapsed().as_secs_f64();
        let mb = bytes.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
        Ok(format!(
            "Converted {}/{} files ({mb:.2} MB) into {out_str} in {elapsed:.2}s ({} errors, {} threads).",
            ok.load(Ordering::Relaxed),
            files.len(),
            errs.load(Ordering::Relaxed),
            rayon::current_num_threads()
        ))
    } else {
        let slice = &files[..files.len().min(max_files)];
        let rendered: Vec<String> = slice
            .par_iter()
            .map(|src| {
                let rel = src.strip_prefix(dir).unwrap_or(src);
                match engine.convert_path(src, None) {
                    Ok(doc) => format!("<!-- File: {} -->\n{}", rel.display(), doc.markdown.trim()),
                    Err(e) => format!("<!-- File: {} (ERROR: {e}) -->", rel.display()),
                }
            })
            .collect();
        Ok(rendered.join("\n\n"))
    }
}

fn collect_dir_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("Failed reading {}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                collect_dir_files(&p, out)?;
            } else if meta.is_file() {
                out.push(p);
            }
        }
    }
    Ok(())
}
