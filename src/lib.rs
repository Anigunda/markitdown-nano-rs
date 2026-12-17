#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod detect;
pub mod html;
pub mod office;
pub mod pdf;
pub mod text;

use std::fs;
use std::path::Path;

pub use detect::{
    ArchiveLimits, ConvertOptions, DocumentConverterResult, MarkItDownError, Result, StreamInfo,
};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[derive(Debug, Clone, Default)]
pub struct MarkItDown {
    pub options: ConvertOptions,
}

impl MarkItDown {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_options(options: ConvertOptions) -> Self {
        Self { options }
    }

    pub fn convert_path(
        &self,
        path: impl AsRef<Path>,
        stream_info: Option<StreamInfo>,
    ) -> Result<DocumentConverterResult> {
        let path = path.as_ref();
        let bytes = fs::read(path)?;
        let mut base = stream_info.unwrap_or_default();
        if base.local_path.is_none() {
            base.local_path = Some(path.to_path_buf());
        }
        if base.filename.is_none() {
            base.filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
        }
        if base.extension.is_none() {
            base.extension = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()));
        }
        self.convert_bytes(&bytes, base)
    }

    pub fn convert_uri(
        &self,
        uri: &str,
        stream_info: Option<StreamInfo>,
    ) -> Result<DocumentConverterResult> {
        if uri.starts_with("data:") {
            let (mime, data) = detect::parse_data_uri(uri)?;
            let mut info = stream_info.unwrap_or_default();
            if info.mimetype.is_none() {
                info.mimetype = mime;
            }
            return self.convert_bytes(&data, info);
        }
        if uri.starts_with("file:") {
            let path = detect::file_uri_to_path(uri)?;
            return self.convert_path(path, stream_info);
        }
        Err(MarkItDownError::UnsupportedFormat(format!(
            "Unsupported URI scheme: {uri}"
        )))
    }

    pub fn convert_bytes(
        &self,
        bytes: &[u8],
        stream_info: StreamInfo,
    ) -> Result<DocumentConverterResult> {
        self.convert_bytes_with_options(bytes, stream_info, &self.options)
    }

    pub fn convert_bytes_with_options(
        &self,
        bytes: &[u8],
        stream_info: StreamInfo,
        opts: &ConvertOptions,
    ) -> Result<DocumentConverterResult> {
        let info = detect::sniff_stream_info(bytes, &stream_info);
        let ext = info.ext_lower();

        // 1. Specific binary & structured formats (high priority)
        if info.matches(
            &[".docx"],
            &["application/vnd.openxmlformats-officedocument.wordprocessingml.document"],
        ) {
            return office::convert_docx(bytes, &info, opts);
        }
        if info.matches(
            &[".xlsx", ".xls"],
            &[
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "application/vnd.ms-excel",
            ],
        ) {
            return office::convert_excel(bytes, &info);
        }
        if info.matches(
            &[".pptx"],
            &["application/vnd.openxmlformats-officedocument.presentationml.presentation"],
        ) {
            return office::convert_pptx(bytes, &info, opts);
        }
        if info.matches(&[".epub"], &["application/epub+zip"]) {
            return office::convert_epub(bytes, &info, opts);
        }
        if info.matches(&[".msg"], &["application/vnd.ms-outlook"]) {
            return office::convert_outlook_msg(bytes, &info);
        }
        if info.matches(&[".pdf"], &["application/pdf"]) {
            return pdf::convert_pdf(bytes, &info);
        }
        if info.matches(&[".zip"], &["application/zip"]) {
            return text::convert_zip(bytes, &info, opts, self);
        }

        // 2. Specialized web formats (Wikipedia, Bing SERP)
        if info.matches(html::HTML_EXTS, html::HTML_MIMES) {
            if let Some(url) = info.url.as_deref() {
                if html::is_wikipedia_url(url) {
                    return html::convert_wikipedia(bytes, &info, opts);
                }
                if html::is_bing_serp_url(url) {
                    return html::convert_bing_serp(bytes, &info, opts);
                }
            }
            return html::convert_html(bytes, &info, opts);
        }

        // 3. Structured text formats (CSV, IPYNB, RSS/Atom)
        if info.matches(&[".csv"], &["text/csv", "application/csv"]) {
            return text::convert_csv(bytes, &info);
        }
        if ext == ".ipynb" {
            return text::convert_ipynb(bytes, &info);
        }
        if info.matches(
            &[".xml", ".rss", ".atom"],
            &[
                "text/xml",
                "application/xml",
                "application/rss+xml",
                "application/atom+xml",
            ],
        ) && html::is_rss_or_atom(bytes)
        {
            return html::convert_rss(bytes, &info, opts);
        }

        // 4. Generic plain text / JSON / Markdown fallback
        if info.matches(
            &[
                ".txt",
                ".md",
                ".markdown",
                ".json",
                ".xml",
                ".yaml",
                ".yml",
                ".toml",
                ".log",
            ],
            &["text/", "application/json", "application/markdown"],
        ) {
            return text::convert_plain_text(bytes, &info);
        }

        Err(MarkItDownError::UnsupportedFormat(format!(
            "No converter matched ext='{}' mime='{}'",
            ext,
            info.mime_lower()
        )))
    }
}
