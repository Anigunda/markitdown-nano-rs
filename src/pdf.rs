use std::collections::HashMap;

use crate::detect::{DocumentConverterResult, MarkItDownError, Result, StreamInfo};
use crate::html::{cleanup_markdown, format_markdown_table};

/// Pure-Rust PDF converter using `pdf-extract` with a deep `lopdf` page-by-page +
/// CJK UCS-2 / ToUnicode CMap / Form-XObject fallback and lightweight table/form cleanup.
pub fn convert_pdf(bytes: &[u8], _info: &StreamInfo) -> Result<DocumentConverterResult> {
    if bytes.starts_with(b"PK\x03\x04") {
        return Err(MarkItDownError::FileConversion(
            "Input starts with ZIP header, not PDF".into(),
        ));
    }

    // `pdf-extract` panics on predefined CJK UCS-2 encodings (UniJIS-UCS2-H, UniCNS-UCS2-H, etc.).
    // Route those directly to our deep `lopdf` UCS-2/CMap extractor to avoid panics and stderr noise.
    let has_unsupported_ucs2 = contains_any_subslice(
        bytes,
        &[
            b"UniJIS-UCS2-",
            b"UniCNS-UCS2-",
            b"UniGB-UCS2-",
            b"UniKS-UCS2-",
        ],
    );

    let primary = if has_unsupported_ucs2 {
        None
    } else {
        let bytes_owned = bytes.to_vec();
        std::panic::catch_unwind(move || pdf_extract::extract_text_from_mem(&bytes_owned))
            .ok()
            .and_then(|r| r.ok())
    };

    let raw = match primary {
        Some(text) if text.trim().len() >= 200 || bytes.len() <= 20_000 => text,
        Some(text) => match extract_with_lopdf(bytes) {
            Ok(fb) if fb.trim().len() > text.trim().len() => fb,
            _ => text,
        },
        None => extract_with_lopdf(bytes).map_err(|e| {
            MarkItDownError::FileConversion(format!(
                "PDF extraction error (primary & fallback): {e}"
            ))
        })?,
    };

    let cleaned = format_pdf_text(&raw);
    Ok(DocumentConverterResult::new(
        cleanup_markdown(&cleaned),
        None,
    ))
}

fn contains_any_subslice(haystack: &[u8], needles: &[&[u8]]) -> bool {
    needles
        .iter()
        .any(|n| haystack.windows(n.len()).any(|w| w == *n))
}

/// Page-by-page `lopdf` fallback with ToUnicode CMap, CJK UCS-2 (UTF-16BE), and Form XObject support.
fn extract_with_lopdf(bytes: &[u8]) -> std::result::Result<String, String> {
    let owned = bytes.to_vec();
    std::panic::catch_unwind(move || {
        let doc = lopdf::Document::load_mem(&owned).map_err(|e| e.to_string())?;
        let mut pages: Vec<(u32, lopdf::ObjectId)> = doc.get_pages().into_iter().collect();
        pages.sort_by_key(|(num, _)| *num);

        let mut out = Vec::with_capacity(pages.len());
        for (page_num, page_id) in pages {
            let built_in = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                doc.extract_text(&[page_num])
            }))
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();

            let page_text = if built_in.trim().len() >= 32 {
                built_in
            } else {
                let deep = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    extract_page_deep(&doc, page_id)
                }))
                .unwrap_or_default();
                if deep.trim().len() > built_in.trim().len() {
                    deep
                } else {
                    built_in
                }
            };

            let t = page_text.trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
        }
        Ok(out.join("\n\n"))
    })
    .map_err(|_| "lopdf panic".to_string())?
}

#[derive(Default)]
struct FontDecoder {
    is_ucs2: bool,
    code_bytes: usize,
    to_unicode: HashMap<u32, String>,
}

impl FontDecoder {
    fn decode(&self, raw: &[u8]) -> String {
        if raw.is_empty() {
            return String::new();
        }
        if !self.to_unicode.is_empty() {
            let step = if self.code_bytes == 2 && raw.len() >= 2 {
                2
            } else {
                1
            };
            let mut out = String::new();
            let mut i = 0;
            while i < raw.len() {
                if step == 2 && i + 1 < raw.len() {
                    let code = u16::from_be_bytes([raw[i], raw[i + 1]]) as u32;
                    if let Some(s) = self.to_unicode.get(&code) {
                        out.push_str(s);
                    } else if let Some(ch) = char::from_u32(code) {
                        if !ch.is_control() || ch == '\t' || ch == '\n' {
                            out.push(ch);
                        }
                    }
                    i += 2;
                } else {
                    let code = raw[i] as u32;
                    if let Some(s) = self.to_unicode.get(&code) {
                        out.push_str(s);
                    } else {
                        out.push(winansi_byte(raw[i]));
                    }
                    i += 1;
                }
            }
            return out;
        }
        if self.is_ucs2 || (raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF) {
            let slice = if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
                &raw[2..]
            } else {
                raw
            };
            let units: Vec<u16> = slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_be_bytes(pair))
                .collect();
            return String::from_utf16_lossy(&units);
        }
        raw.iter().map(|&b| winansi_byte(b)).collect()
    }
}

fn winansi_byte(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x85 => '\u{2026}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0xA0 => ' ',
        _ => b as char,
    }
}

fn extract_page_deep(doc: &lopdf::Document, page_id: lopdf::ObjectId) -> String {
    let fonts = collect_page_fonts(doc, page_id);
    let xobjects = collect_page_xobjects(doc, page_id);
    let Ok(content_bytes) = doc.get_page_content(page_id) else {
        return String::new();
    };
    let mut out = String::new();
    extract_content_stream(doc, &content_bytes, &fonts, &xobjects, &mut out, 0);
    out
}

fn extract_content_stream(
    doc: &lopdf::Document,
    stream_bytes: &[u8],
    fonts: &HashMap<String, FontDecoder>,
    xobjects: &HashMap<String, lopdf::ObjectId>,
    out: &mut String,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let Ok(content) = lopdf::content::Content::decode(stream_bytes) else {
        return;
    };
    let default_font = FontDecoder::default();
    let mut cur_font: &FontDecoder = &default_font;
    let mut last_y: Option<f64> = None;

    for op in &content.operations {
        match op.operator.as_str() {
            "Tf" => {
                if let Some(lopdf::Object::Name(name)) = op.operands.first() {
                    let key = String::from_utf8_lossy(name);
                    cur_font = fonts.get(key.as_ref()).unwrap_or(&default_font);
                }
            }
            "Td" | "TD" => {
                let dy = op.operands.get(1).and_then(obj_as_f64).unwrap_or(0.0);
                if dy.abs() > 1.0 && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            "Tm" => {
                if let Some(y) = op.operands.get(5).and_then(obj_as_f64) {
                    if let Some(prev) = last_y {
                        if (y - prev).abs() > 2.0 && !out.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    last_y = Some(y);
                }
            }
            "T*" => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            "ET" => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                last_y = None;
            }
            "Tj" | "'" | "\"" => {
                if (op.operator == "'" || op.operator == "\"") && !out.ends_with('\n') {
                    out.push('\n');
                }
                if let Some(lopdf::Object::String(bytes, _)) = op.operands.last() {
                    out.push_str(&cur_font.decode(bytes));
                }
            }
            "TJ" => {
                if let Some(lopdf::Object::Array(arr)) = op.operands.first() {
                    for item in arr {
                        match item {
                            lopdf::Object::String(bytes, _) => {
                                out.push_str(&cur_font.decode(bytes));
                            }
                            other => {
                                if let Some(kern) = obj_as_f64(other) {
                                    if kern < -120.0 && !out.ends_with(' ') && !out.ends_with('\n')
                                    {
                                        out.push(' ');
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "Do" => {
                if let Some(lopdf::Object::Name(name)) = op.operands.first() {
                    let key = String::from_utf8_lossy(name);
                    if let Some(&xobj_id) = xobjects.get(key.as_ref()) {
                        if let Ok(lopdf::Object::Stream(stream)) = doc.get_object(xobj_id) {
                            let is_form = stream
                                .dict
                                .get(b"Subtype")
                                .ok()
                                .and_then(|o| o.as_name().ok())
                                .is_some_and(|n| n == b"Form");
                            if is_form {
                                if let Ok(data) = stream.decompressed_content() {
                                    let mut sub_fonts = collect_dict_fonts(doc, &stream.dict);
                                    let sub_xobjs = collect_dict_xobjects(doc, &stream.dict);
                                    for (k, v) in fonts {
                                        sub_fonts.entry(k.clone()).or_insert_with(|| FontDecoder {
                                            is_ucs2: v.is_ucs2,
                                            code_bytes: v.code_bytes,
                                            to_unicode: v.to_unicode.clone(),
                                        });
                                    }
                                    extract_content_stream(
                                        doc,
                                        &data,
                                        &sub_fonts,
                                        &sub_xobjs,
                                        out,
                                        depth + 1,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn obj_as_f64(obj: &lopdf::Object) -> Option<f64> {
    match obj {
        lopdf::Object::Integer(i) => Some(*i as f64),
        lopdf::Object::Real(r) => Some(*r as f64),
        _ => None,
    }
}

fn collect_page_fonts(
    doc: &lopdf::Document,
    page_id: lopdf::ObjectId,
) -> HashMap<String, FontDecoder> {
    let mut map = HashMap::new();
    if let Ok(page_fonts) = doc.get_page_fonts(page_id) {
        for (name, fdict) in page_fonts {
            map.insert(
                String::from_utf8_lossy(&name).into_owned(),
                build_font_decoder(doc, fdict),
            );
        }
    }
    map
}

fn collect_dict_fonts(
    doc: &lopdf::Document,
    dict: &lopdf::Dictionary,
) -> HashMap<String, FontDecoder> {
    let mut map = HashMap::new();
    let Some(res) = resolve_dict(doc, dict.get(b"Resources").ok()) else {
        return map;
    };
    let Some(fdict) = resolve_dict(doc, res.get(b"Font").ok()) else {
        return map;
    };
    for (name, obj) in fdict.iter() {
        if let Some(fd) = resolve_dict(doc, Some(obj)) {
            map.insert(
                String::from_utf8_lossy(name).into_owned(),
                build_font_decoder(doc, fd),
            );
        }
    }
    map
}

fn collect_page_xobjects(
    doc: &lopdf::Document,
    page_id: lopdf::ObjectId,
) -> HashMap<String, lopdf::ObjectId> {
    if let Ok((Some(res), _)) = doc.get_page_resources(page_id) {
        if let Some(xdict) = resolve_dict(doc, res.get(b"XObject").ok()) {
            return xdict
                .iter()
                .filter_map(|(k, v)| {
                    v.as_reference()
                        .ok()
                        .map(|id| (String::from_utf8_lossy(k).into_owned(), id))
                })
                .collect();
        }
    }
    HashMap::new()
}

fn collect_dict_xobjects(
    doc: &lopdf::Document,
    dict: &lopdf::Dictionary,
) -> HashMap<String, lopdf::ObjectId> {
    let Some(res) = resolve_dict(doc, dict.get(b"Resources").ok()) else {
        return HashMap::new();
    };
    let Some(xdict) = resolve_dict(doc, res.get(b"XObject").ok()) else {
        return HashMap::new();
    };
    xdict
        .iter()
        .filter_map(|(k, v)| {
            v.as_reference()
                .ok()
                .map(|id| (String::from_utf8_lossy(k).into_owned(), id))
        })
        .collect()
}

fn resolve_dict<'a>(
    doc: &'a lopdf::Document,
    obj: Option<&'a lopdf::Object>,
) -> Option<&'a lopdf::Dictionary> {
    match obj? {
        lopdf::Object::Dictionary(d) => Some(d),
        lopdf::Object::Reference(id) => doc.get_object(*id).ok()?.as_dict().ok(),
        _ => None,
    }
}

fn build_font_decoder(doc: &lopdf::Document, fdict: &lopdf::Dictionary) -> FontDecoder {
    let mut dec = FontDecoder {
        is_ucs2: false,
        code_bytes: 1,
        to_unicode: HashMap::new(),
    };

    if let Ok(enc) = fdict.get(b"Encoding") {
        if let Ok(name) = enc.as_name() {
            let s = String::from_utf8_lossy(name);
            if s.contains("UCS2") || s.contains("UTF16") || s == "Identity-H" || s == "Identity-V" {
                dec.is_ucs2 = true;
                dec.code_bytes = 2;
            }
        }
    }
    if let Ok(sub) = fdict.get(b"Subtype").and_then(|o| o.as_name()) {
        if sub == b"Type0" {
            dec.code_bytes = 2;
        }
    }

    if let Ok(tu) = fdict.get(b"ToUnicode") {
        let stream_opt = match tu {
            lopdf::Object::Stream(s) => Some(s),
            lopdf::Object::Reference(id) => {
                doc.get_object(*id).ok().and_then(|o| o.as_stream().ok())
            }
            _ => None,
        };
        if let Some(stream) = stream_opt {
            if let Ok(data) = stream.decompressed_content() {
                parse_tounicode_cmap(&String::from_utf8_lossy(&data), &mut dec);
            }
        }
    }
    dec
}

/// Parse PDF `/ToUnicode` CMap `beginbfchar` and `beginbfrange` sections.
fn parse_tounicode_cmap(cmap: &str, dec: &mut FontDecoder) {
    let mut mode = 0u8; // 1=bfchar, 2=bfrange
    for raw_line in cmap.lines() {
        let line = raw_line.trim();
        if line.ends_with("beginbfchar") {
            mode = 1;
            continue;
        }
        if line.ends_with("beginbfrange") {
            mode = 2;
            continue;
        }
        if line.starts_with("endbfchar") || line.starts_with("endbfrange") {
            mode = 0;
            continue;
        }
        if mode == 0 {
            continue;
        }
        let hexes = extract_angle_hex_tokens(line);
        if mode == 1 && hexes.len() >= 2 {
            if hexes[0].len() >= 4 {
                dec.code_bytes = 2;
            }
            if let Ok(src) = u32::from_str_radix(&hexes[0], 16) {
                let dst = decode_hex_utf16be(&hexes[1]);
                if !dst.is_empty() {
                    dec.to_unicode.insert(src, dst);
                }
            }
        } else if mode == 2 && hexes.len() >= 3 {
            if hexes[0].len() >= 4 {
                dec.code_bytes = 2;
            }
            let (Some(start), Some(end)) = (
                u32::from_str_radix(&hexes[0], 16).ok(),
                u32::from_str_radix(&hexes[1], 16).ok(),
            ) else {
                continue;
            };
            if line.contains('[') {
                for (offset, h) in hexes[2..].iter().enumerate() {
                    let code = start.saturating_add(offset as u32);
                    if code > end {
                        break;
                    }
                    let dst = decode_hex_utf16be(h);
                    if !dst.is_empty() {
                        dec.to_unicode.insert(code, dst);
                    }
                }
            } else if let Ok(base) = u32::from_str_radix(&hexes[2], 16) {
                let span = end.saturating_sub(start).min(4096);
                for offset in 0..=span {
                    if let Some(ch) = char::from_u32(base + offset) {
                        dec.to_unicode.insert(start + offset, ch.to_string());
                    }
                }
            }
        }
    }
}

fn extract_angle_hex_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    for ch in line.chars() {
        if ch == '<' {
            in_tok = true;
            cur.clear();
        } else if ch == '>' && in_tok {
            in_tok = false;
            if !cur.is_empty() {
                out.push(cur.clone());
            }
        } else if in_tok && ch.is_ascii_hexdigit() {
            cur.push(ch);
        }
    }
    out
}

fn decode_hex_utf16be(hex: &str) -> String {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .filter_map(|i| {
            let end = (i + 2).min(hex.len());
            u8::from_str_radix(&hex[i..end], 16).ok()
        })
        .collect();
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&p| u16::from_be_bytes(p))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.len() == 1 {
        (bytes[0] as char).to_string()
    } else {
        String::new()
    }
}

/// Normalize extracted PDF text and detect form/table blocks (aligned multi-column lines).
fn format_pdf_text(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].trim_end();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push(String::new());
            i += 1;
            continue;
        }

        if looks_like_table_row(line) {
            let mut block: Vec<Vec<String>> = Vec::new();
            let mut j = i;
            while j < lines.len() {
                let l = lines[j].trim_end();
                if l.trim().is_empty() {
                    break;
                }
                let cols = split_wide_columns(l);
                if cols.len() >= 2 {
                    block.push(cols);
                    j += 1;
                } else {
                    break;
                }
            }
            if block.len() >= 2 {
                out.push(format_markdown_table(&block).trim().to_string());
                out.push(String::new());
                i = j;
                continue;
            }
        }

        out.push(trimmed.to_string());
        i += 1;
    }

    out.join("\n")
}

fn looks_like_table_row(line: &str) -> bool {
    split_wide_columns(line).len() >= 2
}

fn split_wide_columns(line: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut space_run = 0usize;
    for ch in line.trim().chars() {
        if ch == ' ' || ch == '\t' {
            space_run += 1;
            if space_run == 1 {
                cur.push(' ');
            }
        } else {
            if space_run >= 3 {
                let c = cur.trim().to_string();
                if !c.is_empty() {
                    cols.push(c);
                }
                cur.clear();
            }
            space_run = 0;
            cur.push(ch);
        }
    }
    let last = cur.trim().to_string();
    if !last.is_empty() {
        cols.push(last);
    }
    cols
}
