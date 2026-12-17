use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use markitdown_nano::{ConvertOptions, MarkItDown, StreamInfo};

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 4 {
        eprintln!("Usage: batch_bench <manifest.json> <out_dir> <results.json>");
        std::process::exit(1);
    }
    let manifest_text = fs::read_to_string(&args[1]).expect("read manifest");
    let entries: Vec<serde_json::Value> =
        serde_json::from_str(&manifest_text).expect("parse manifest");
    let out_dir = PathBuf::from(&args[2]);
    fs::create_dir_all(&out_dir).expect("mkdir out_dir");

    let engine = MarkItDown::with_options(ConvertOptions::default());
    let mut results = Vec::with_capacity(entries.len());

    // Warmup on first entry
    if let Some(first) = entries.first() {
        let p = first["path"].as_str().unwrap();
        let url = first["url"].as_str().map(str::to_string);
        let _ = engine.convert_path(
            p,
            Some(StreamInfo {
                url,
                ..Default::default()
            }),
        );
    }

    let total_t0 = Instant::now();
    for entry in &entries {
        let id = entry["id"].as_str().unwrap();
        let path = entry["path"].as_str().unwrap();
        let format = entry["format"].as_str().unwrap();
        let url = entry["url"].as_str().map(str::to_string);
        let size_bytes = entry["size_bytes"].as_u64().unwrap_or(0);

        let t0 = Instant::now();
        let res = engine.convert_path(
            path,
            Some(StreamInfo {
                url,
                ..Default::default()
            }),
        );
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

        match res {
            Ok(doc) => {
                let out_path = out_dir.join(format!("{id}.md"));
                fs::write(&out_path, doc.markdown.as_bytes()).expect("write md");
                results.push(serde_json::json!({
                    "id": id,
                    "format": format,
                    "size_bytes": size_bytes,
                    "ok": true,
                    "ms": elapsed_ms,
                    "out_chars": doc.markdown.len(),
                    "error": null
                }));
            }
            Err(e) => {
                results.push(serde_json::json!({
                    "id": id,
                    "format": format,
                    "size_bytes": size_bytes,
                    "ok": false,
                    "ms": elapsed_ms,
                    "out_chars": 0,
                    "error": e.to_string()
                }));
            }
        }
    }
    let total_ms = total_t0.elapsed().as_secs_f64() * 1000.0;
    let payload = serde_json::json!({
        "total_ms": total_ms,
        "count": results.len(),
        "results": results,
    });
    fs::write(&args[3], serde_json::to_string_pretty(&payload).unwrap()).expect("write results");
}
