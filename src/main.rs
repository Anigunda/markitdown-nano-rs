#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod mcp;

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use clap::Parser;
use markitdown_nano::{ConvertOptions, MarkItDown, StreamInfo};
use rayon::prelude::*;

#[derive(Parser, Debug)]
#[command(
    name = "markitdown",
    version,
    about = "Convert files or entire directories (DOCX, XLSX, XLS, PPTX, PDF, EPUB, MSG, HTML, CSV, IPYNB, RSS, ZIP, TXT) to Markdown — native Rust port of markitdown-nano with automatic multi-core batch conversion."
)]
struct Cli {
    /// Input file(s), directory(ies), or file:/data: URI. Reads from stdin if omitted.
    #[arg(value_name = "INPUT")]
    inputs: Vec<String>,

    /// Output file (single-file mode) or output directory (batch/folder mode). Writes to stdout if omitted.
    #[arg(short = 'o', long = "output")]
    output: Option<PathBuf>,

    /// Hint about file extension (e.g. .docx, .csv).
    #[arg(short = 'x', long = "extension")]
    extension: Option<String>,

    /// Hint about MIME type (e.g. text/html).
    #[arg(short = 'm', long = "mime-type")]
    mime_type: Option<String>,

    /// Hint about character set (e.g. utf-8, cp932).
    #[arg(short = 'c', long = "charset")]
    charset: Option<String>,

    /// Optional source URL hint (enables Wikipedia / Bing SERP extraction).
    #[arg(long = "url")]
    url: Option<String>,

    /// Keep full base64 data URIs in Markdown output instead of truncating.
    #[arg(long = "keep-data-uris")]
    keep_data_uris: bool,

    /// Worker threads for batch/directory mode (defaults to all CPU cores automatically).
    #[arg(short = 'j', long = "jobs")]
    jobs: Option<usize>,

    /// Suppress batch progress summary on stderr.
    #[arg(short = 'q', long = "quiet")]
    quiet: bool,

    /// Run as a Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio.
    #[arg(long = "mcp")]
    mcp: bool,
}

struct BatchTask {
    src: PathBuf,
    rel_out: PathBuf,
    size_bytes: u64,
}

fn main() {
    let cli = Cli::parse();
    if cli.mcp {
        mcp::run_mcp_stdio();
        return;
    }
    let opts = ConvertOptions {
        keep_data_uris: cli.keep_data_uris,
        ..Default::default()
    };
    let engine = MarkItDown::with_options(opts);
    let info = StreamInfo {
        extension: cli.extension,
        mimetype: cli.mime_type,
        charset: cli.charset,
        url: cli.url,
        ..Default::default()
    };

    // Zero-overhead single-file / URI / stdin fast path (never initializes rayon thread pool).
    if cli.inputs.is_empty() {
        let mut buf = Vec::new();
        if let Err(e) = io::stdin().read_to_end(&mut buf) {
            eprintln!("markitdown: failed reading stdin: {e}");
            process::exit(1);
        }
        emit_single(engine.convert_bytes(&buf, info), cli.output.as_deref());
        return;
    }

    if cli.inputs.len() == 1 {
        let target = &cli.inputs[0];
        if target.starts_with("data:") || target.starts_with("file:") {
            emit_single(
                engine.convert_uri(target, Some(info)),
                cli.output.as_deref(),
            );
            return;
        }
        if !Path::new(target).is_dir() {
            emit_single(
                engine.convert_path(target, Some(info)),
                cli.output.as_deref(),
            );
            return;
        }
    }

    // Multi-file or directory input: automatic multi-core parallel batch mode.
    run_batch(
        &engine,
        &cli.inputs,
        &info,
        cli.output.as_deref(),
        cli.jobs,
        cli.quiet,
    );
}

fn emit_single(
    res: markitdown_nano::Result<markitdown_nano::DocumentConverterResult>,
    out: Option<&Path>,
) {
    match res {
        Ok(doc) => {
            if let Some(out_path) = out {
                if let Err(e) = fs::write(out_path, doc.markdown.as_bytes()) {
                    eprintln!("markitdown: failed writing {}: {e}", out_path.display());
                    process::exit(1);
                }
            } else {
                let mut stdout = io::stdout().lock();
                let _ = stdout.write_all(doc.markdown.as_bytes());
                if !doc.markdown.ends_with('\n') {
                    let _ = stdout.write_all(b"\n");
                }
            }
        }
        Err(e) => {
            eprintln!("markitdown: error: {e}");
            process::exit(1);
        }
    }
}

fn run_batch(
    engine: &MarkItDown,
    inputs: &[String],
    base_info: &StreamInfo,
    out_dir: Option<&Path>,
    jobs: Option<usize>,
    quiet: bool,
) {
    let tasks = match collect_batch_tasks(inputs) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("markitdown: {e}");
            process::exit(1);
        }
    };
    if tasks.is_empty() {
        if !quiet {
            eprintln!("markitdown: no files found in inputs");
        }
        return;
    }

    let execute = || {
        let threads = rayon::current_num_threads();
        let t0 = Instant::now();

        if let Some(dir) = out_dir {
            // Pre-create all unique output directories once to avoid redundant syscalls per file.
            let mut dirs_to_create: HashSet<PathBuf> = HashSet::new();
            dirs_to_create.insert(dir.to_path_buf());
            for task in &tasks {
                if let Some(parent) = dir.join(&task.rel_out).parent() {
                    dirs_to_create.insert(parent.to_path_buf());
                }
            }
            for d in dirs_to_create {
                if let Err(e) = fs::create_dir_all(&d) {
                    eprintln!("markitdown: failed creating {}: {e}", d.display());
                    process::exit(1);
                }
            }

            let ok_count = AtomicUsize::new(0);
            let err_count = AtomicUsize::new(0);
            let ok_bytes = AtomicU64::new(0);

            tasks.par_iter().for_each(|task| {
                match engine.convert_path(&task.src, Some(base_info.clone())) {
                    Ok(doc) => {
                        let dst = dir.join(&task.rel_out);
                        if let Err(e) = fs::write(&dst, doc.markdown.as_bytes()) {
                            eprintln!("markitdown: write error ({}): {e}", dst.display());
                            err_count.fetch_add(1, Ordering::Relaxed);
                        } else {
                            ok_count.fetch_add(1, Ordering::Relaxed);
                            ok_bytes.fetch_add(task.size_bytes, Ordering::Relaxed);
                        }
                    }
                    Err(e) => {
                        eprintln!("markitdown: error ({}): {e}", task.src.display());
                        err_count.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });

            let elapsed = t0.elapsed().as_secs_f64();
            let ok = ok_count.load(Ordering::Relaxed);
            let errs = err_count.load(Ordering::Relaxed);
            let mb = ok_bytes.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
            if !quiet {
                let mb_s = if elapsed > 0.0 { mb / elapsed } else { 0.0 };
                let docs_s = if elapsed > 0.0 {
                    ok as f64 / elapsed
                } else {
                    0.0
                };
                eprintln!(
                    "markitdown: converted {ok}/{} files ({mb:.2} MB) in {elapsed:.2}s — {mb_s:.2} MB/s, {docs_s:.0} docs/s ({threads} threads)",
                    tasks.len()
                );
            }
            if errs > 0 {
                process::exit(1);
            }
        } else {
            let results: Vec<(&Path, markitdown_nano::Result<String>)> = tasks
                .par_iter()
                .map(|task| {
                    let r = engine
                        .convert_path(&task.src, Some(base_info.clone()))
                        .map(|d| d.markdown);
                    (task.src.as_path(), r)
                })
                .collect();

            let mut stdout = io::stdout().lock();
            let mut errs = 0usize;
            for (src, res) in results {
                match res {
                    Ok(md) => {
                        let _ = writeln!(stdout, "<!-- File: {} -->", src.display());
                        let _ = stdout.write_all(md.as_bytes());
                        if !md.ends_with('\n') {
                            let _ = stdout.write_all(b"\n");
                        }
                        let _ = stdout.write_all(b"\n");
                    }
                    Err(e) => {
                        eprintln!("markitdown: error ({}): {e}", src.display());
                        errs += 1;
                    }
                }
            }
            if errs > 0 {
                process::exit(1);
            }
        }
    };

    if let Some(n) = jobs {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(n.max(1))
            .build()
            .unwrap_or_else(|e| {
                eprintln!("markitdown: failed creating thread pool: {e}");
                process::exit(1);
            });
        pool.install(execute);
    } else {
        execute();
    }
}

fn collect_batch_tasks(inputs: &[String]) -> Result<Vec<BatchTask>, String> {
    let multi_roots = inputs.len() > 1;
    let mut raw: Vec<(PathBuf, PathBuf, u64)> = Vec::new();

    for input in inputs {
        let p = PathBuf::from(input);
        if !p.exists() {
            return Err(format!("input path does not exist: {}", p.display()));
        }
        if p.is_dir() {
            let root_prefix = if multi_roots {
                p.file_name().map(PathBuf::from).unwrap_or_default()
            } else {
                PathBuf::new()
            };
            walk_dir(&p, &p, &root_prefix, &mut raw)?;
        } else {
            let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let name = p
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("output"));
            raw.push((p, with_md_ext(&name), size));
        }
    }

    raw.sort_by(|a, b| a.0.cmp(&b.0));

    // Ensure unique relative output paths so distinct inputs with identical filenames never overwrite.
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(raw.len());
    let mut tasks = Vec::with_capacity(raw.len());
    for (src, rel, size_bytes) in raw {
        let rel_out = dedup_rel_path(rel, &mut seen);
        tasks.push(BatchTask {
            src,
            rel_out,
            size_bytes,
        });
    }
    Ok(tasks)
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    prefix: &Path,
    out: &mut Vec<(PathBuf, PathBuf, u64)>,
) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed reading {}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with('.') {
                continue;
            }
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            walk_dir(root, &path, prefix, out)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel_prefixed = if prefix.as_os_str().is_empty() {
                rel.to_path_buf()
            } else {
                prefix.join(rel)
            };
            out.push((path, with_md_ext(&rel_prefixed), meta.len()));
        }
    }
    Ok(())
}

fn with_md_ext(rel: &Path) -> PathBuf {
    let mut p = rel.to_path_buf();
    p.set_extension("md");
    p
}

fn dedup_rel_path(rel: PathBuf, seen: &mut HashSet<PathBuf>) -> PathBuf {
    if seen.insert(rel.clone()) {
        return rel;
    }
    let parent = rel.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = rel
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("doc")
        .to_string();
    let mut idx = 2usize;
    loop {
        let candidate = parent.join(format!("{stem}_{idx}.md"));
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}
