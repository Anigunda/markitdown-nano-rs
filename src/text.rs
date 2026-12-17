use std::io::Cursor;
use std::path::Path;

use serde_json::Value;
use zip::ZipArchive;

use crate::detect::{
    decode_bytes, read_zip_entry_safe, ConvertOptions, DocumentConverterResult, MarkItDownError,
    Result, StreamInfo,
};
use crate::html::format_markdown_table;
use crate::MarkItDown;

pub fn convert_plain_text(bytes: &[u8], info: &StreamInfo) -> Result<DocumentConverterResult> {
    let (text, _) = decode_bytes(bytes, info.charset.as_deref());
    Ok(DocumentConverterResult::new(text, None))
}

pub fn convert_csv(bytes: &[u8], info: &StreamInfo) -> Result<DocumentConverterResult> {
    let (text, _) = decode_bytes(bytes, info.charset.as_deref());
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    for rec in rdr.records() {
        let rec =
            rec.map_err(|e| MarkItDownError::FileConversion(format!("CSV parse error: {e}")))?;
        rows.push(rec.iter().map(|s| s.to_string()).collect());
    }
    let md = format_markdown_table(&rows).trim().to_string();
    Ok(DocumentConverterResult::new(md, None))
}

pub fn convert_ipynb(bytes: &[u8], info: &StreamInfo) -> Result<DocumentConverterResult> {
    let (text, _) = decode_bytes(bytes, info.charset.as_deref());
    let root: Value = serde_json::from_str(&text)
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid ipynb JSON: {e}")))?;

    let lang = root
        .pointer("/metadata/kernelspec/language")
        .or_else(|| root.pointer("/metadata/language_info/name"))
        .and_then(Value::as_str)
        .unwrap_or("python");

    let mut title: Option<String> = root
        .pointer("/metadata/title")
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut parts = Vec::new();
    if let Some(cells) = root.get("cells").and_then(Value::as_array) {
        for cell in cells {
            let cell_type = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
            let source = match cell.get("source") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(""),
                _ => String::new(),
            };
            match cell_type {
                "markdown" => {
                    if title.is_none() {
                        for line in source.lines() {
                            if let Some(h) = line.trim().strip_prefix("# ") {
                                title = Some(h.trim().to_string());
                                break;
                            }
                        }
                    }
                    parts.push(source);
                }
                "code" => {
                    parts.push(format!("```{lang}\n{source}\n```"));
                }
                "raw" => {
                    parts.push(format!("```\n{source}\n```"));
                }
                _ => {}
            }
        }
    }

    Ok(DocumentConverterResult::new(
        parts.join("\n\n").trim().to_string(),
        title,
    ))
}

pub fn convert_zip(
    bytes: &[u8],
    info: &StreamInfo,
    opts: &ConvertOptions,
    engine: &MarkItDown,
) -> Result<DocumentConverterResult> {
    if opts.current_depth >= opts.archive_limits.max_depth {
        return Err(MarkItDownError::ArchiveLimitExceeded(format!(
            "Archive nesting depth limit ({}) exceeded",
            opts.archive_limits.max_depth
        )));
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid ZIP archive: {e}")))?;

    if archive.len() > opts.archive_limits.max_entries {
        return Err(MarkItDownError::ArchiveLimitExceeded(format!(
            "Archive entry count ({}) exceeds limit ({})",
            archive.len(),
            opts.archive_limits.max_entries
        )));
    }

    let names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            archive
                .by_index(i)
                .ok()?
                .name()
                .ok()
                .map(|s| s.into_owned())
        })
        .collect();

    let zip_name = info
        .filename
        .as_deref()
        .or_else(|| {
            info.local_path
                .as_ref()
                .and_then(|p| p.file_name()?.to_str())
        })
        .unwrap_or("archive.zip");
    let mut md = format!("Content from the zip file {zip_name}\n\n");
    let mut total_read = 0u64;
    let mut nested_opts = opts.clone();
    nested_opts.current_depth += 1;

    for name in names {
        if name.ends_with('/') || name.starts_with("__MACOSX/") {
            continue;
        }
        let data = read_zip_entry_safe(&mut archive, &name, &opts.archive_limits, &mut total_read)?;
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()));
        let child_info = StreamInfo {
            extension: ext,
            filename: Some(name.clone()),
            ..Default::default()
        };
        if let Ok(res) = engine.convert_bytes_with_options(&data, child_info, &nested_opts) {
            md.push_str(&format!("## File: {name}\n\n{}\n\n", res.markdown.trim()));
        }
    }

    Ok(DocumentConverterResult::new(md.trim().to_string(), None))
}
