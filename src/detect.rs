use std::collections::HashSet;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use chardetng::EncodingDetector;
use encoding_rs::Encoding;
use thiserror::Error;
use url::Url;
use zip::ZipArchive;

#[derive(Debug, Error)]
pub enum MarkItDownError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Unsupported format: {0}")]
    UnsupportedFormat(String),
    #[error("File conversion error: {0}")]
    FileConversion(String),
    #[error("Archive limit exceeded: {0}")]
    ArchiveLimitExceeded(String),
    #[error("Resource limit exceeded: {0}")]
    ResourceLimitExceeded(String),
}

pub type Result<T> = std::result::Result<T, MarkItDownError>;

#[derive(Debug, Clone, Default)]
pub struct StreamInfo {
    pub mimetype: Option<String>,
    pub extension: Option<String>,
    pub charset: Option<String>,
    pub filename: Option<String>,
    pub local_path: Option<PathBuf>,
    pub url: Option<String>,
}

impl StreamInfo {
    pub fn ext_lower(&self) -> String {
        self.extension
            .as_deref()
            .map(|s| {
                let l = s.to_ascii_lowercase();
                if l.starts_with('.') {
                    l
                } else {
                    format!(".{l}")
                }
            })
            .unwrap_or_default()
    }

    pub fn mime_lower(&self) -> String {
        self.mimetype
            .as_deref()
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_ascii_lowercase())
            .unwrap_or_default()
    }

    pub fn matches(&self, exts: &[&str], mimes: &[&str]) -> bool {
        let ext = self.ext_lower();
        if !ext.is_empty() && exts.iter().any(|e| *e == ext) {
            return true;
        }
        let mime = self.mime_lower();
        !mime.is_empty() && mimes.iter().any(|m| mime.starts_with(m))
    }
}

#[derive(Debug, Clone)]
pub struct ArchiveLimits {
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
    pub max_compression_ratio: f64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_depth: 5,
            max_entries: 1000,
            max_entry_bytes: 50 * 1024 * 1024,
            max_total_bytes: 200 * 1024 * 1024,
            max_compression_ratio: 100.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ConvertOptions {
    pub keep_data_uris: bool,
    pub archive_limits: ArchiveLimits,
    pub current_depth: usize,
}

#[derive(Debug, Clone)]
pub struct DocumentConverterResult {
    pub markdown: String,
    pub title: Option<String>,
}

impl DocumentConverterResult {
    pub fn new(markdown: impl Into<String>, title: Option<String>) -> Self {
        Self {
            markdown: markdown.into(),
            title,
        }
    }
}

/// Decode raw bytes to UTF-8 text:
/// 1. Honor explicit charset hint if provided.
/// 2. Check BOMs (UTF-8, UTF-16LE, UTF-16BE).
/// 3. Full-buffer strict UTF-8 check FIRST (prevents misclassifying files with late non-ASCII >8 KiB).
/// 4. Fall back to `chardetng` + `encoding_rs` (handles CP932/Shift-JIS, Windows-1252, etc.).
pub fn decode_bytes(bytes: &[u8], charset_hint: Option<&str>) -> (String, String) {
    if bytes.is_empty() {
        return (String::new(), "utf-8".into());
    }
    if let Some(hint) = charset_hint {
        if let Some(enc) = Encoding::for_label(hint.trim().as_bytes()) {
            let (cow, _, _) = enc.decode(bytes);
            return (cow.into_owned(), enc.name().to_ascii_lowercase());
        }
    }
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        return (cow.into_owned(), enc.name().to_ascii_lowercase());
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        let label = if bytes.iter().all(|&b| b < 0x80) {
            "ascii"
        } else {
            "utf-8"
        };
        return (s.to_owned(), label.into());
    }
    let mut det = EncodingDetector::new();
    det.feed(bytes, true);
    let enc = det.guess(None, true);
    let (cow, _, _) = enc.decode(bytes);
    (cow.into_owned(), enc.name().to_ascii_lowercase())
}

/// Sniff StreamInfo from raw bytes + hints (magic bytes, ZIP interior inspection, extension).
pub fn sniff_stream_info(bytes: &[u8], base: &StreamInfo) -> StreamInfo {
    let mut info = base.clone();

    if info.extension.is_none() {
        if let Some(name) = info.filename.as_deref().or_else(|| {
            info.local_path
                .as_ref()
                .and_then(|p| p.file_name()?.to_str())
        }) {
            if let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) {
                info.extension = Some(format!(".{}", ext.to_ascii_lowercase()));
            }
        }
    }

    // Magic bytes detection
    if bytes.starts_with(b"%PDF-") {
        info.mimetype
            .get_or_insert_with(|| "application/pdf".into());
        info.extension.get_or_insert_with(|| ".pdf".into());
        return info;
    }

    // OLE2 / Compound Binary File (.xls or .msg)
    if bytes.len() >= 8 && bytes[..8] == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
        if info.ext_lower() == ".msg" || is_ole_msg(bytes) {
            info.mimetype
                .get_or_insert_with(|| "application/vnd.ms-outlook".into());
            info.extension.get_or_insert_with(|| ".msg".into());
        } else {
            info.mimetype
                .get_or_insert_with(|| "application/vnd.ms-excel".into());
            info.extension.get_or_insert_with(|| ".xls".into());
        }
        return info;
    }

    // ZIP-based formats (.docx, .xlsx, .pptx, .epub, .zip)
    if bytes.len() >= 4 && (&bytes[..4] == b"PK\x03\x04" || &bytes[..4] == b"PK\x05\x06") {
        if let Ok(mut z) = ZipArchive::new(Cursor::new(bytes)) {
            let mut names = HashSet::new();
            for i in 0..z.len().min(512) {
                if let Ok(f) = z.by_index(i) {
                    if let Ok(name) = f.name() {
                        names.insert(name.into_owned());
                    }
                }
            }
            if names.contains("word/document.xml")
                || names
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case("word/document.xml"))
            {
                info.mimetype = Some(
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                        .into(),
                );
                info.extension = Some(".docx".into());
                return info;
            }
            if names.contains("xl/workbook.xml") {
                info.mimetype = Some(
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".into(),
                );
                info.extension = Some(".xlsx".into());
                return info;
            }
            if names.contains("ppt/presentation.xml") {
                info.mimetype = Some(
                    "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                        .into(),
                );
                info.extension = Some(".pptx".into());
                return info;
            }
            if names.contains("META-INF/container.xml")
                && (names.contains("mimetype") || info.ext_lower() == ".epub")
            {
                info.mimetype = Some("application/epub+zip".into());
                info.extension = Some(".epub".into());
                return info;
            }
        }
        info.mimetype
            .get_or_insert_with(|| "application/zip".into());
        info.extension.get_or_insert_with(|| ".zip".into());
        return info;
    }

    // Extension-based MIME fill for text/web formats
    let ext = info.ext_lower();
    if info.mimetype.is_none() {
        let mime = match ext.as_str() {
            ".html" | ".htm" | ".xhtml" => Some("text/html"),
            ".csv" => Some("text/csv"),
            ".json" | ".ipynb" => Some("application/json"),
            ".xml" | ".rss" | ".atom" => Some("text/xml"),
            ".txt" | ".md" | ".markdown" => Some("text/plain"),
            ".docx" => {
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
            }
            ".xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            ".xls" => Some("application/vnd.ms-excel"),
            ".pptx" => {
                Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
            }
            ".epub" => Some("application/epub+zip"),
            ".pdf" => Some("application/pdf"),
            ".msg" => Some("application/vnd.ms-outlook"),
            ".zip" => Some("application/zip"),
            _ => None,
        };
        if let Some(m) = mime {
            info.mimetype = Some(m.into());
        }
    }

    // Content sniffing when no extension/MIME provided
    if info.mimetype.is_none() {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
        let trimmed = head.trim_start();
        if trimmed.starts_with("<!DOCTYPE html")
            || trimmed.starts_with("<!doctype html")
            || trimmed.starts_with("<html")
            || trimmed.starts_with("<HTML")
        {
            info.mimetype = Some("text/html".into());
            info.extension.get_or_insert_with(|| ".html".into());
        } else if trimmed.starts_with("<?xml")
            || trimmed.starts_with("<rss")
            || trimmed.starts_with("<feed")
        {
            info.mimetype = Some("text/xml".into());
            info.extension.get_or_insert_with(|| ".xml".into());
        } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
            info.mimetype = Some("application/json".into());
            info.extension.get_or_insert_with(|| ".json".into());
        } else if !bytes[..bytes.len().min(512)].contains(&0) {
            info.mimetype = Some("text/plain".into());
            info.extension.get_or_insert_with(|| ".txt".into());
        }
    }

    info
}

fn is_ole_msg(bytes: &[u8]) -> bool {
    let cursor = Cursor::new(bytes);
    if let Ok(comp) = cfb::CompoundFile::open(cursor) {
        for entry in comp.walk() {
            let name = entry.name();
            if name == "__properties_version1.0" || name.starts_with("__substg1.0_") {
                return true;
            }
        }
    }
    false
}

/// Safely read a single ZIP entry while enforcing `ArchiveLimits`.
pub fn read_zip_entry_safe(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    name: &str,
    limits: &ArchiveLimits,
    total_read: &mut u64,
) -> Result<Vec<u8>> {
    // Cross-platform path traversal guard (blocks POSIX `/`, Windows `\`, drive prefixes, and NUL).
    let normalized = name.replace('\\', "/");
    let has_drive_prefix = normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':';
    if name.contains('\0') || has_drive_prefix {
        return Err(MarkItDownError::ArchiveLimitExceeded(format!(
            "Unsafe archive member path: {name}"
        )));
    }
    for comp in Path::new(&normalized).components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(MarkItDownError::ArchiveLimitExceeded(format!(
                "Unsafe archive member path: {name}"
            )));
        }
    }
    let mut entry = archive
        .by_name(name)
        .map_err(|e| MarkItDownError::FileConversion(format!("Missing ZIP entry '{name}': {e}")))?;

    let declared_size = entry.size();
    let compressed = entry.compressed_size().max(1);
    if declared_size > limits.max_entry_bytes {
        return Err(MarkItDownError::ArchiveLimitExceeded(format!(
            "Entry '{name}' exceeds max entry bytes ({declared_size} > {})",
            limits.max_entry_bytes
        )));
    }
    if (declared_size as f64) / (compressed as f64) > limits.max_compression_ratio
        && declared_size > 1024 * 1024
    {
        return Err(MarkItDownError::ArchiveLimitExceeded(format!(
            "Entry '{name}' exceeds max compression ratio"
        )));
    }

    let cap = limits
        .max_entry_bytes
        .min(limits.max_total_bytes.saturating_sub(*total_read));
    let mut buf = Vec::with_capacity((declared_size as usize).min(1024 * 1024));
    let mut limited = (&mut entry).take(cap.saturating_add(1));
    limited.read_to_end(&mut buf)?;
    if (buf.len() as u64) > cap {
        return Err(MarkItDownError::ArchiveLimitExceeded(format!(
            "Archive byte limit exceeded while reading '{name}'"
        )));
    }
    *total_read += buf.len() as u64;
    Ok(buf)
}

pub fn parse_data_uri(uri: &str) -> Result<(Option<String>, Vec<u8>)> {
    let rest = uri
        .strip_prefix("data:")
        .ok_or_else(|| MarkItDownError::FileConversion("Invalid data URI".into()))?;
    let (meta, payload) = rest
        .split_once(',')
        .ok_or_else(|| MarkItDownError::FileConversion("Data URI missing comma".into()))?;
    let is_base64 = meta.ends_with(";base64");
    let mime = meta
        .strip_suffix(";base64")
        .unwrap_or(meta)
        .split(';')
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let data = if is_base64 {
        let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(cleaned)
            .map_err(|e| MarkItDownError::FileConversion(format!("Bad base64 in data URI: {e}")))?
    } else {
        percent_decode(payload)
    };
    Ok((mime, data))
}

pub fn file_uri_to_path(uri: &str) -> Result<PathBuf> {
    let parsed = Url::parse(uri)
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid file URI: {e}")))?;
    parsed
        .to_file_path()
        .map_err(|_| MarkItDownError::FileConversion(format!("Cannot map URI to path: {uri}")))
}

pub fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

pub fn percent_decode_str(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode(input)).into_owned()
}
