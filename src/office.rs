use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::Path;

use base64::Engine;
use calamine::{open_workbook_auto_from_rs, Data, Reader as CalamineReader};
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use zip::ZipArchive;

use crate::detect::{
    decode_bytes, percent_decode_str, read_zip_entry_safe, ConvertOptions, DocumentConverterResult,
    MarkItDownError, Result, StreamInfo,
};
use crate::html::{
    cleanup_markdown, decode_xml_ref, format_markdown_table, html_to_markdown, local_xml_name,
};

// ============================================================================
// DOCX Converter (pure Rust ZIP + XML + OMML LaTeX + images + tables)
// ============================================================================

pub fn convert_docx(
    bytes: &[u8],
    _info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid DOCX archive: {e}")))?;

    // Map case-insensitive ZIP paths for DOCX casing tolerance
    let mut path_map: HashMap<String, String> = HashMap::new();
    for i in 0..archive.len() {
        if let Ok(f) = archive.by_index(i) {
            if let Ok(name) = f.name() {
                let name = name.into_owned();
                path_map.insert(name.to_ascii_lowercase(), name);
            }
        }
    }

    let mut total_read = 0u64;
    let read_opt = |archive: &mut ZipArchive<Cursor<&[u8]>>,
                    path_map: &HashMap<String, String>,
                    key: &str,
                    total: &mut u64|
     -> Option<Vec<u8>> {
        let actual = path_map.get(&key.to_ascii_lowercase())?;
        read_zip_entry_safe(archive, actual, &opts.archive_limits, total).ok()
    };

    let doc_bytes = read_opt(
        &mut archive,
        &path_map,
        "word/document.xml",
        &mut total_read,
    )
    .ok_or_else(|| MarkItDownError::FileConversion("DOCX missing word/document.xml".into()))?;

    let rels: HashMap<String, String> = read_opt(
        &mut archive,
        &path_map,
        "word/_rels/document.xml.rels",
        &mut total_read,
    )
    .map(|b| parse_rels(&b))
    .unwrap_or_default();

    let style_levels: HashMap<String, usize> =
        read_opt(&mut archive, &path_map, "word/styles.xml", &mut total_read)
            .map(|b| parse_docx_heading_styles(&b))
            .unwrap_or_default();

    // Preload referenced images if needed
    let mut image_blobs: HashMap<String, (String, Vec<u8>)> = HashMap::new();
    for (rid, target) in &rels {
        let norm = normalize_rel_path("word", target);
        let lower = norm.to_ascii_lowercase();
        if let Some(mime) = image_mime_from_path(&lower) {
            if let Some(blob) = read_opt(&mut archive, &path_map, &norm, &mut total_read) {
                image_blobs.insert(rid.clone(), (mime.to_string(), blob));
            }
        }
    }

    let xml = String::from_utf8_lossy(&doc_bytes);
    let md = parse_docx_document(
        &xml,
        &rels,
        &style_levels,
        &image_blobs,
        opts.keep_data_uris,
    );
    Ok(DocumentConverterResult::new(cleanup_markdown(&md), None))
}

fn parse_rels(xml_bytes: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut rdr = Reader::from_reader(xml_bytes);
    let mut buf = Vec::new();
    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                if local_xml_name(e.name().as_ref()) == "Relationship" {
                    let mut id = None;
                    let mut target = None;
                    for a in e.attributes().flatten() {
                        let k = local_xml_name(a.key.as_ref());
                        if let Ok(v) = a.normalized_value(XmlVersion::Implicit1_0) {
                            if k == "Id" {
                                id = Some(v.into_owned());
                            } else if k == "Target" {
                                target = Some(v.into_owned());
                            }
                        }
                    }
                    if let (Some(i), Some(t)) = (id, target) {
                        map.insert(i, t);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

fn parse_docx_heading_styles(xml_bytes: &[u8]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    let mut rdr = Reader::from_reader(xml_bytes);
    let mut buf = Vec::new();
    let mut cur_id: Option<String> = None;
    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if name == "style" {
                    cur_id = attr_val(&e, "styleId");
                } else if name == "name" {
                    if let (Some(id), Some(val)) = (&cur_id, attr_val(&e, "val")) {
                        if let Some(lvl) = heading_level_from_name(&val) {
                            map.insert(id.clone(), lvl);
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if local_xml_name(e.name().as_ref()) == "name" {
                    if let (Some(id), Some(val)) = (&cur_id, attr_val(&e, "val")) {
                        if let Some(lvl) = heading_level_from_name(&val) {
                            map.insert(id.clone(), lvl);
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                if local_xml_name(e.name().as_ref()) == "style" {
                    cur_id = None;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

fn heading_level_from_name(name: &str) -> Option<usize> {
    let lower = name.trim().to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    let rest = lower.strip_prefix("heading")?.trim();
    rest.parse::<usize>().ok().filter(|&n| (1..=6).contains(&n))
}

fn parse_docx_document(
    xml: &str,
    rels: &HashMap<String, String>,
    style_levels: &HashMap<String, usize>,
    images: &HashMap<String, (String, Vec<u8>)>,
    keep_data_uris: bool,
) -> String {
    let mut rdr = Reader::from_str(xml);
    rdr.config_mut().trim_text(false);
    let mut buf = Vec::new();

    let mut out = String::new();
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();

    let mut in_p = false;
    let mut p_text = String::new();
    let mut p_heading: Option<usize> = None;
    let mut p_is_list = false;

    let mut in_r = false;
    let mut r_text = String::new();
    let mut r_bold = false;
    let mut r_italic = false;
    let mut r_strike = false;
    let mut in_t = false;
    let mut in_instr = false;
    let mut fld_state = 0u8; // 0=none, 1=instr, 2=display
    let mut fld_instr = String::new();
    let mut hyperlink_url: Option<String> = None;
    let mut hyperlink_text = String::new();
    let mut cur_img_alt = String::new();
    let mut skip_depth = 0usize;

    // OMML math accumulation
    let mut math_depth = 0usize;
    let mut math_buf = String::new();
    let mut rad_depth = 0usize;
    let mut in_rad_deg = false;
    let mut rad_deg_buf = String::new();

    let is_skipped_docx_tag = |name: &str| {
        matches!(
            name,
            "Fallback"
                | "del"
                | "moveFrom"
                | "rPrChange"
                | "pPrChange"
                | "tblPrChange"
                | "trPrChange"
                | "tcPrChange"
                | "sectPrChange"
        )
    };

    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if is_skipped_docx_tag(&name) {
                    skip_depth += 1;
                    buf.clear();
                    continue;
                }
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                if name == "oMath" || name == "oMathPara" {
                    math_depth += 1;
                    if math_depth == 1 {
                        math_buf.clear();
                    }
                    buf.clear();
                    continue;
                }
                if math_depth > 0 {
                    if name == "f" {
                        math_buf.push_str("\\frac{");
                    } else if name == "den" {
                        math_buf.push_str("}{");
                    } else if name == "sup" {
                        math_buf.push_str("^{");
                    } else if name == "sub" {
                        math_buf.push_str("_{");
                    } else if name == "rad" {
                        rad_depth += 1;
                        math_buf.push_str("\\sqrt");
                    } else if name == "deg" && rad_depth > 0 {
                        in_rad_deg = true;
                        rad_deg_buf.clear();
                    } else if name == "e" && rad_depth > 0 && !in_rad_deg {
                        math_buf.push('{');
                    } else if name == "d" {
                        math_buf.push_str("\\left(");
                    } else if name == "t" {
                        in_t = true;
                    }
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "tbl" => {
                        in_table = true;
                        table_rows.clear();
                    }
                    "tr" if in_table => cur_row.clear(),
                    "tc" if in_table => cur_cell.clear(),
                    "p" => {
                        in_p = true;
                        p_text.clear();
                        p_heading = None;
                        p_is_list = false;
                    }
                    "pStyle" if in_p => {
                        if let Some(v) = attr_val(&e, "val") {
                            p_heading = style_levels
                                .get(&v)
                                .copied()
                                .or_else(|| heading_level_from_name(&v));
                        }
                    }
                    "numPr" if in_p => p_is_list = true,
                    "hyperlink" if in_p => {
                        if let Some(id) = attr_val(&e, "id") {
                            hyperlink_url = rels.get(&id).cloned();
                            hyperlink_text.clear();
                        }
                    }
                    "drawing" | "pict" if in_p => cur_img_alt.clear(),
                    "docPr" if in_p => {
                        if let Some(d) = attr_val(&e, "descr") {
                            cur_img_alt = normalize_img_alt(&d);
                        }
                    }
                    "r" if in_p => {
                        in_r = true;
                        r_text.clear();
                        r_bold = false;
                        r_italic = false;
                        r_strike = false;
                    }
                    "t" if in_r => in_t = true,
                    "instrText" if in_r && fld_state == 1 => in_instr = true,
                    "fldChar" if in_r => {
                        if let Some(ft) = attr_val(&e, "fldCharType") {
                            handle_docx_fld_char(
                                &ft,
                                &mut fld_state,
                                &mut fld_instr,
                                &mut hyperlink_url,
                                &mut hyperlink_text,
                                &mut p_text,
                            );
                        }
                    }
                    "b" if in_r => {
                        r_bold = attr_val(&e, "val")
                            .map(|v| v != "0" && v != "false")
                            .unwrap_or(true);
                    }
                    "i" if in_r => {
                        r_italic = attr_val(&e, "val")
                            .map(|v| v != "0" && v != "false")
                            .unwrap_or(true);
                    }
                    "strike" | "dstrike" if in_r => {
                        r_strike = attr_val(&e, "val")
                            .map(|v| v != "0" && v != "false")
                            .unwrap_or(true);
                    }
                    "blip" if in_p => {
                        if let Some(embed) = attr_val(&e, "embed") {
                            if let Some((mime, blob)) = images.get(&embed) {
                                let alt = std::mem::take(&mut cur_img_alt);
                                let img_md =
                                    format_embedded_image(&alt, mime, blob, keep_data_uris);
                                p_text.push_str(&img_md);
                            }
                        }
                    }
                    "imagedata" if in_p => {
                        if let Some(rid) = attr_val(&e, "id").or_else(|| attr_val(&e, "relid")) {
                            if let Some((mime, blob)) = images.get(&rid) {
                                let alt = std::mem::take(&mut cur_img_alt);
                                let img_md =
                                    format_embedded_image(&alt, mime, blob, keep_data_uris);
                                p_text.push_str(&img_md);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                let name = local_xml_name(e.name().as_ref());
                if math_depth > 0 {
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "fldChar" if in_r => {
                        if let Some(ft) = attr_val(&e, "fldCharType") {
                            handle_docx_fld_char(
                                &ft,
                                &mut fld_state,
                                &mut fld_instr,
                                &mut hyperlink_url,
                                &mut hyperlink_text,
                                &mut p_text,
                            );
                        }
                    }
                    "pStyle" if in_p => {
                        if let Some(v) = attr_val(&e, "val") {
                            p_heading = style_levels
                                .get(&v)
                                .copied()
                                .or_else(|| heading_level_from_name(&v));
                        }
                    }
                    "docPr" if in_p => {
                        if let Some(d) = attr_val(&e, "descr") {
                            cur_img_alt = normalize_img_alt(&d);
                        }
                    }
                    "b" if in_r => {
                        r_bold = attr_val(&e, "val")
                            .map(|v| v != "0" && v != "false")
                            .unwrap_or(true);
                    }
                    "i" if in_r => {
                        r_italic = attr_val(&e, "val")
                            .map(|v| v != "0" && v != "false")
                            .unwrap_or(true);
                    }
                    "strike" | "dstrike" if in_r => {
                        r_strike = attr_val(&e, "val")
                            .map(|v| v != "0" && v != "false")
                            .unwrap_or(true);
                    }
                    "br" if in_r => r_text.push('\n'),
                    "tab" if in_r => r_text.push(' '),
                    "blip" if in_p => {
                        if let Some(embed) = attr_val(&e, "embed") {
                            if let Some((mime, blob)) = images.get(&embed) {
                                let alt = std::mem::take(&mut cur_img_alt);
                                let img_md =
                                    format_embedded_image(&alt, mime, blob, keep_data_uris);
                                p_text.push_str(&img_md);
                            }
                        }
                    }
                    "imagedata" if in_p => {
                        if let Some(rid) = attr_val(&e, "id").or_else(|| attr_val(&e, "relid")) {
                            if let Some((mime, blob)) = images.get(&rid) {
                                let alt = std::mem::take(&mut cur_img_alt);
                                let img_md =
                                    format_embedded_image(&alt, mime, blob, keep_data_uris);
                                p_text.push_str(&img_md);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                let txt = e.xml10_content();
                if in_instr {
                    fld_instr.push_str(&txt);
                } else if in_t {
                    if math_depth > 0 {
                        if in_rad_deg {
                            rad_deg_buf.push_str(&txt);
                        } else {
                            math_buf.push_str(&txt);
                        }
                    } else if in_r {
                        r_text.push_str(&txt);
                    }
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                let txt = decode_xml_ref(&e);
                if in_instr {
                    fld_instr.push_str(&txt);
                } else if in_t {
                    if math_depth > 0 {
                        if in_rad_deg {
                            rad_deg_buf.push_str(&txt);
                        } else {
                            math_buf.push_str(&txt);
                        }
                    } else if in_r {
                        r_text.push_str(&txt);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if is_skipped_docx_tag(&name) {
                    skip_depth = skip_depth.saturating_sub(1);
                    buf.clear();
                    continue;
                }
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                if math_depth > 0 {
                    if name == "oMath" || name == "oMathPara" {
                        math_depth -= 1;
                        if math_depth == 0 {
                            let eq = math_buf.trim();
                            if !eq.is_empty() {
                                let delim = if name == "oMathPara" { "$$" } else { "$" };
                                p_text.push_str(&format!("{delim}{eq}{delim}"));
                            }
                        }
                    } else if name == "deg" && in_rad_deg {
                        in_rad_deg = false;
                        let deg = rad_deg_buf.trim();
                        if !deg.is_empty() {
                            math_buf.push('[');
                            math_buf.push_str(deg);
                            math_buf.push(']');
                        }
                    } else if name == "rad" && rad_depth > 0 {
                        rad_depth -= 1;
                        math_buf.push('}');
                    } else if matches!(name.as_str(), "f" | "sup" | "sub") {
                        math_buf.push('}');
                    } else if name == "d" {
                        math_buf.push_str("\\right)");
                    } else if name == "t" {
                        in_t = false;
                    }
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "t" => in_t = false,
                    "instrText" => in_instr = false,
                    "drawing" | "pict" => cur_img_alt.clear(),
                    "r" if in_r => {
                        in_r = false;
                        if !r_text.is_empty() {
                            let mut styled = r_text.clone();
                            let trimmed = styled.trim();
                            if !trimmed.is_empty() && p_heading.is_none() {
                                let lead = if styled.chars().next().is_some_and(char::is_whitespace)
                                {
                                    " "
                                } else {
                                    ""
                                };
                                let trail =
                                    if styled.chars().last().is_some_and(char::is_whitespace) {
                                        " "
                                    } else {
                                        ""
                                    };
                                let mut inner = trimmed.to_string();
                                if r_bold {
                                    inner = format!("**{inner}**");
                                }
                                if r_italic {
                                    inner = format!("*{inner}*");
                                }
                                if r_strike {
                                    inner = format!("~~{inner}~~");
                                }
                                styled = format!("{lead}{inner}{trail}");
                            }
                            if hyperlink_url.is_some() {
                                hyperlink_text.push_str(&styled);
                            } else {
                                p_text.push_str(&styled);
                            }
                        }
                    }
                    "hyperlink" if hyperlink_url.is_some() => {
                        if let Some(url) = hyperlink_url.take() {
                            let t = hyperlink_text.trim();
                            if !t.is_empty() {
                                p_text.push_str(&format!("[{t}]({url})"));
                            }
                        }
                    }
                    "p" if in_p => {
                        in_p = false;
                        let line = p_text.trim();
                        if !line.is_empty() {
                            if in_table {
                                if !cur_cell.is_empty() {
                                    cur_cell.push(' ');
                                }
                                cur_cell.push_str(line);
                            } else if let Some(lvl) = p_heading {
                                out.push_str(&format!("{} {}\n\n", "#".repeat(lvl), line));
                            } else if p_is_list {
                                out.push_str(&format!("* {line}\n"));
                            } else {
                                out.push_str(&format!("{line}\n\n"));
                            }
                        }
                    }
                    "tc" if in_table => cur_row.push(cur_cell.trim().to_string()),
                    "tr" if in_table => {
                        if !cur_row.is_empty() {
                            table_rows.push(cur_row.clone());
                        }
                    }
                    "tbl" if in_table => {
                        in_table = false;
                        if table_rows
                            .iter()
                            .any(|row| row.iter().any(|c| !c.trim().is_empty()))
                        {
                            out.push_str(&format_markdown_table(&table_rows));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    out
}

fn handle_docx_fld_char(
    fld_type: &str,
    fld_state: &mut u8,
    fld_instr: &mut String,
    hyperlink_url: &mut Option<String>,
    hyperlink_text: &mut String,
    p_text: &mut String,
) {
    match fld_type {
        "begin" => {
            *fld_state = 1;
            fld_instr.clear();
        }
        "separate" => {
            if *fld_state == 1 {
                if let Some(url) = extract_field_hyperlink_url(fld_instr) {
                    *hyperlink_url = Some(url);
                    hyperlink_text.clear();
                    *fld_state = 2;
                } else {
                    *fld_state = 0;
                }
            }
        }
        "end" => {
            if *fld_state == 2 {
                if let Some(url) = hyperlink_url.take() {
                    let t = hyperlink_text.trim();
                    if !t.is_empty() {
                        p_text.push_str(&format!("[{t}]({url})"));
                    }
                }
            }
            *fld_state = 0;
            fld_instr.clear();
        }
        _ => {}
    }
}

fn extract_field_hyperlink_url(instr: &str) -> Option<String> {
    let idx = instr.to_ascii_uppercase().find("HYPERLINK")?;
    let rest = instr[idx + "HYPERLINK".len()..].trim();
    if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        let url = after_q[..end].trim();
        if !url.is_empty() {
            return Some(url.to_string());
        }
    } else if let Some(tok) = rest.split_whitespace().next() {
        if !tok.is_empty() && !tok.starts_with('\\') {
            return Some(tok.to_string());
        }
    }
    None
}

fn normalize_img_alt(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").trim().to_string()
}

fn format_embedded_image(alt: &str, mime: &str, blob: &[u8], keep_data_uris: bool) -> String {
    if keep_data_uris {
        let b64 = base64::engine::general_purpose::STANDARD.encode(blob);
        format!("![{alt}](data:{mime};base64,{b64})")
    } else {
        format!("![{alt}](data:{mime};base64...)")
    }
}

fn image_mime_from_path(lower: &str) -> Option<&'static str> {
    if lower.ends_with(".png") {
        Some("image/png")
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        Some("image/jpeg")
    } else if lower.ends_with(".gif") {
        Some("image/gif")
    } else if lower.ends_with(".webp") {
        Some("image/webp")
    } else if lower.ends_with(".svg") {
        Some("image/svg+xml")
    } else if lower.ends_with(".bmp") {
        Some("image/bmp")
    } else if lower.ends_with(".tif") || lower.ends_with(".tiff") {
        Some("image/tiff")
    } else if lower.ends_with(".emf") {
        Some("image/x-emf")
    } else if lower.ends_with(".wmf") {
        Some("image/x-wmf")
    } else {
        None
    }
}

// ============================================================================
// XLSX & Legacy XLS Converter (pure Rust via calamine)
// ============================================================================

pub fn convert_excel(bytes: &[u8], _info: &StreamInfo) -> Result<DocumentConverterResult> {
    let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| MarkItDownError::FileConversion(format!("Excel open error: {e}")))?;
    let sheets = wb.sheet_names().to_vec();
    let mut out = String::new();
    for sheet in sheets {
        if let Ok(range) = wb.worksheet_range(&sheet) {
            out.push_str(&format!("## {sheet}\n"));
            let mut rows: Vec<Vec<String>> = Vec::new();
            for row in range.rows() {
                let cells: Vec<String> = row.iter().map(format_excel_cell).collect();
                if cells.iter().any(|c| !c.is_empty()) {
                    rows.push(cells);
                }
            }
            if !rows.is_empty() {
                out.push_str(&format_markdown_table(&rows));
            }
            out.push('\n');
        }
    }
    Ok(DocumentConverterResult::new(cleanup_markdown(&out), None))
}

fn format_excel_cell(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", *f as i64)
            } else {
                f.to_string()
            }
        }
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => format_excel_datetime(dt.as_f64()),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("{e:?}"),
    }
}

/// Format an Excel 1900-epoch serial date/time float into ISO `YYYY-MM-DD`, `HH:MM:SS`,
/// or `YYYY-MM-DD HH:MM:SS` (matching pandas/openpyxl human-readable output).
fn format_excel_datetime(serial: f64) -> String {
    if !serial.is_finite() || serial < 0.0 {
        return serial.to_string();
    }
    let mut days = serial.floor() as i64;
    let mut secs = ((serial - serial.floor()) * 86_400.0).round() as i64;
    if secs >= 86_400 {
        days += 1;
        secs -= 86_400;
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if days == 0 {
        return format!("{h:02}:{m:02}:{s:02}");
    }
    // Excel 1900 epoch has a fictitious 1900-02-29 (serial 60).
    let unix_days = if days >= 60 {
        days - 25_569
    } else {
        days - 25_568
    };
    let (y, mo, d) = civil_from_days(unix_days);
    if secs == 0 {
        format!("{y:04}-{mo:02}-{d:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
    }
}

/// Howard Hinnant's exact civil-date conversion from days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

// ============================================================================
// PPTX Converter (slides, titles, body, tables, charts, images, speaker notes)
// ============================================================================

pub fn convert_pptx(
    bytes: &[u8],
    _info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid PPTX archive: {e}")))?;

    let mut total_read = 0u64;
    let slides = resolve_pptx_slide_order(&mut archive, &opts.archive_limits, &mut total_read);
    let mut out = String::new();

    for (idx, slide_path) in slides.into_iter().enumerate() {
        let slide_num = idx + 1;
        let slide_bytes = read_zip_entry_safe(
            &mut archive,
            &slide_path,
            &opts.archive_limits,
            &mut total_read,
        )?;

        // Load slide relationships (charts, images, notes)
        let fname = Path::new(&slide_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let rels_path = format!("ppt/slides/_rels/{fname}.rels");
        let rels: HashMap<String, String> = read_zip_entry_safe(
            &mut archive,
            &rels_path,
            &opts.archive_limits,
            &mut total_read,
        )
        .map(|b| parse_rels(&b))
        .unwrap_or_default();

        // Preload slide charts & images
        let mut chart_mds: HashMap<String, String> = HashMap::new();
        let mut img_blobs: HashMap<String, (String, String, Vec<u8>)> = HashMap::new();
        let mut notes_path: Option<String> = None;

        for (rid, target) in &rels {
            let norm = normalize_rel_path("ppt/slides", target);
            let lower = norm.to_ascii_lowercase();
            if lower.contains("charts/chart") && lower.ends_with(".xml") {
                if let Ok(cb) =
                    read_zip_entry_safe(&mut archive, &norm, &opts.archive_limits, &mut total_read)
                {
                    chart_mds.insert(rid.clone(), parse_pptx_chart(&cb));
                }
            } else if lower.contains("notesslides/") && lower.ends_with(".xml") {
                notes_path = Some(norm);
            } else if let Some(mime) = image_mime_from_path(&lower) {
                if let Ok(ib) =
                    read_zip_entry_safe(&mut archive, &norm, &opts.archive_limits, &mut total_read)
                {
                    let ext = Path::new(&norm)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("jpg")
                        .to_ascii_lowercase();
                    img_blobs.insert(rid.clone(), (mime.to_string(), ext, ib));
                }
            }
        }

        out.push_str(&format!("\n<!-- Slide number: {slide_num} -->\n"));
        let slide_xml = String::from_utf8_lossy(&slide_bytes);
        let slide_md = parse_pptx_slide(&slide_xml, &chart_mds, &img_blobs, opts.keep_data_uris);
        if !slide_md.trim().is_empty() {
            out.push_str(slide_md.trim());
            out.push('\n');
        }

        if let Some(np) = notes_path {
            if let Ok(nb) =
                read_zip_entry_safe(&mut archive, &np, &opts.archive_limits, &mut total_read)
            {
                let notes = parse_pptx_notes(&String::from_utf8_lossy(&nb));
                if !notes.is_empty() {
                    out.push_str(&format!("\n### Notes:\n{notes}\n"));
                }
            }
        }
    }

    Ok(DocumentConverterResult::new(cleanup_markdown(&out), None))
}

fn resolve_pptx_slide_order(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    limits: &crate::detect::ArchiveLimits,
    total_read: &mut u64,
) -> Vec<String> {
    let mut existing: HashMap<String, String> = HashMap::new();
    let mut fallback: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(f) = archive.by_index(i) {
            if let Ok(name) = f.name() {
                let name = name.into_owned();
                existing.insert(name.to_ascii_lowercase(), name.clone());
                if let Some(rest) = name.strip_prefix("ppt/slides/slide") {
                    if let Some(num_str) = rest.strip_suffix(".xml") {
                        if let Ok(num) = num_str.parse::<usize>() {
                            fallback.push((num, name));
                        }
                    }
                }
            }
        }
    }

    if let (Ok(pres_bytes), Ok(rels_bytes)) = (
        read_zip_entry_safe(archive, "ppt/presentation.xml", limits, total_read),
        read_zip_entry_safe(
            archive,
            "ppt/_rels/presentation.xml.rels",
            limits,
            total_read,
        ),
    ) {
        let rels = parse_rels(&rels_bytes);
        let mut rdr = Reader::from_reader(pres_bytes.as_slice());
        let mut buf = Vec::new();
        let mut ordered = Vec::new();
        loop {
            match rdr.read_event_into(&mut buf) {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    if local_xml_name(e.name().as_ref()) == "sldId" {
                        if let Some(rid) = attr_val(&e, "id") {
                            if let Some(target) = rels.get(&rid) {
                                let norm = normalize_rel_path("ppt", target);
                                if let Some(actual) = existing.get(&norm.to_ascii_lowercase()) {
                                    ordered.push(actual.clone());
                                }
                            }
                        }
                    }
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
        if !ordered.is_empty() {
            return ordered;
        }
    }

    fallback.sort_by_key(|(n, _)| *n);
    fallback.into_iter().map(|(_, p)| p).collect()
}

struct SlideBlock {
    top: i64,
    left: i64,
    order: usize,
    md: String,
}

fn parse_pptx_slide(
    xml: &str,
    charts: &HashMap<String, String>,
    images: &HashMap<String, (String, String, Vec<u8>)>,
    keep_data_uris: bool,
) -> String {
    let mut rdr = Reader::from_str(xml);
    rdr.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut blocks: Vec<SlideBlock> = Vec::new();
    let mut order_seq = 0usize;
    let mut fallback_depth = 0usize;

    let mut cur_top = i64::MAX;
    let mut cur_left = i64::MAX;
    let mut got_off = false;

    let mut in_sp = false;
    let mut is_title = false;
    let mut sp_paras: Vec<String> = Vec::new();
    let mut cur_p = String::new();
    let mut in_p = false;
    let mut in_t = false;

    let mut in_pic = false;
    let mut pic_name = String::new();
    let mut pic_descr = String::new();
    let mut pic_md: Option<String> = None;

    let mut in_frame = false;
    let mut frame_md = String::new();
    let mut in_tbl = false;
    let mut tbl_rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();

    let mut push_block = |top: i64, left: i64, md: String| {
        let trimmed = md.trim();
        if !trimmed.is_empty() {
            blocks.push(SlideBlock {
                top,
                left,
                order: order_seq,
                md: trimmed.to_string(),
            });
            order_seq += 1;
        }
    };

    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if name == "Fallback" {
                    fallback_depth += 1;
                    buf.clear();
                    continue;
                }
                if fallback_depth > 0 {
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "sp" => {
                        in_sp = true;
                        is_title = false;
                        sp_paras.clear();
                        cur_top = i64::MAX;
                        cur_left = i64::MAX;
                        got_off = false;
                    }
                    "graphicFrame" => {
                        in_frame = true;
                        frame_md.clear();
                        cur_top = i64::MAX;
                        cur_left = i64::MAX;
                        got_off = false;
                    }
                    "off" if (in_sp || in_pic || in_frame) && !got_off => {
                        if let Some(y) = attr_val(&e, "y").and_then(|v| v.parse::<i64>().ok()) {
                            cur_top = y;
                        }
                        if let Some(x) = attr_val(&e, "x").and_then(|v| v.parse::<i64>().ok()) {
                            cur_left = x;
                        }
                        got_off = true;
                    }
                    "ph" if in_sp => {
                        if let Some(t) = attr_val(&e, "type") {
                            if t == "title" || t == "ctrTitle" {
                                is_title = true;
                            }
                        }
                    }
                    "pic" => {
                        in_pic = true;
                        pic_name.clear();
                        pic_descr.clear();
                        pic_md = None;
                        cur_top = i64::MAX;
                        cur_left = i64::MAX;
                        got_off = false;
                    }
                    "cNvPr" if in_pic => {
                        if let Some(n) = attr_val(&e, "name") {
                            pic_name = n;
                        }
                        if let Some(d) = attr_val(&e, "descr") {
                            pic_descr = d;
                        }
                    }
                    "blip" | "svgBlip" if in_pic && pic_md.is_none() => {
                        if let Some(rid) = attr_val(&e, "embed") {
                            if let Some((mime, ext, blob)) = images.get(&rid) {
                                let out_ext = if ext == "svg" { "jpg" } else { ext.as_str() };
                                pic_md = Some(format_pptx_image(
                                    &pic_name,
                                    &pic_descr,
                                    mime,
                                    out_ext,
                                    blob,
                                    keep_data_uris,
                                ));
                            }
                        }
                    }
                    "chart" => {
                        if let Some(rid) = attr_val(&e, "id") {
                            if let Some(cm) = charts.get(&rid) {
                                if !cm.is_empty() {
                                    if in_frame {
                                        frame_md.push_str(cm);
                                        frame_md.push_str("\n\n");
                                    } else {
                                        push_block(cur_top, cur_left, cm.clone());
                                    }
                                }
                            }
                        }
                    }
                    "tbl" => {
                        in_tbl = true;
                        tbl_rows.clear();
                    }
                    "tr" if in_tbl => cur_row.clear(),
                    "tc" if in_tbl => cur_cell.clear(),
                    "p" if in_sp || in_tbl => {
                        in_p = true;
                        cur_p.clear();
                    }
                    "t" if in_p => in_t = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if fallback_depth > 0 {
                    buf.clear();
                    continue;
                }
                let name = local_xml_name(e.name().as_ref());
                match name.as_str() {
                    "off" if (in_sp || in_pic || in_frame) && !got_off => {
                        if let Some(y) = attr_val(&e, "y").and_then(|v| v.parse::<i64>().ok()) {
                            cur_top = y;
                        }
                        if let Some(x) = attr_val(&e, "x").and_then(|v| v.parse::<i64>().ok()) {
                            cur_left = x;
                        }
                        got_off = true;
                    }
                    "ph" if in_sp => {
                        if let Some(t) = attr_val(&e, "type") {
                            if t == "title" || t == "ctrTitle" {
                                is_title = true;
                            }
                        }
                    }
                    "cNvPr" if in_pic => {
                        if let Some(n) = attr_val(&e, "name") {
                            pic_name = n;
                        }
                        if let Some(d) = attr_val(&e, "descr") {
                            pic_descr = d;
                        }
                    }
                    "blip" | "svgBlip" if in_pic && pic_md.is_none() => {
                        if let Some(rid) = attr_val(&e, "embed") {
                            if let Some((mime, ext, blob)) = images.get(&rid) {
                                let out_ext = if ext == "svg" { "jpg" } else { ext.as_str() };
                                pic_md = Some(format_pptx_image(
                                    &pic_name,
                                    &pic_descr,
                                    mime,
                                    out_ext,
                                    blob,
                                    keep_data_uris,
                                ));
                            }
                        }
                    }
                    "chart" => {
                        if let Some(rid) = attr_val(&e, "id") {
                            if let Some(cm) = charts.get(&rid) {
                                if !cm.is_empty() {
                                    if in_frame {
                                        frame_md.push_str(cm);
                                        frame_md.push_str("\n\n");
                                    } else {
                                        push_block(cur_top, cur_left, cm.clone());
                                    }
                                }
                            }
                        }
                    }
                    "br" if in_p => cur_p.push('\n'),
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if fallback_depth > 0 {
                    buf.clear();
                    continue;
                }
                if in_t {
                    cur_p.push_str(&e.xml10_content());
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if fallback_depth > 0 {
                    buf.clear();
                    continue;
                }
                if in_t {
                    cur_p.push_str(&decode_xml_ref(&e));
                }
            }
            Ok(Event::End(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if name == "Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    buf.clear();
                    continue;
                }
                if fallback_depth > 0 {
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "t" => in_t = false,
                    "p" if in_p => {
                        in_p = false;
                        let trimmed = cur_p.trim();
                        if !trimmed.is_empty() {
                            if in_tbl {
                                if !cur_cell.is_empty() {
                                    cur_cell.push(' ');
                                }
                                cur_cell.push_str(trimmed);
                            } else if in_sp {
                                sp_paras.push(trimmed.to_string());
                            }
                        }
                    }
                    "tc" if in_tbl => cur_row.push(cur_cell.trim().to_string()),
                    "tr" if in_tbl => {
                        if !cur_row.is_empty() {
                            tbl_rows.push(cur_row.clone());
                        }
                    }
                    "tbl" if in_tbl => {
                        in_tbl = false;
                        let md = format_markdown_table(&tbl_rows);
                        if in_frame {
                            frame_md.push_str(&md);
                        } else {
                            push_block(cur_top, cur_left, md);
                        }
                    }
                    "graphicFrame" if in_frame => {
                        in_frame = false;
                        let md = std::mem::take(&mut frame_md);
                        push_block(cur_top, cur_left, md);
                    }
                    "sp" if in_sp => {
                        in_sp = false;
                        if !sp_paras.is_empty() {
                            let joined = sp_paras.join("\n");
                            let md = if is_title {
                                format!("# {}", joined.replace('\n', " "))
                            } else {
                                joined
                            };
                            push_block(cur_top, cur_left, md);
                        }
                    }
                    "pic" if in_pic => {
                        in_pic = false;
                        if let Some(md) = pic_md.take() {
                            push_block(cur_top, cur_left, md);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    blocks.sort_by_key(|b| (b.top, b.left, b.order));
    blocks
        .into_iter()
        .map(|b| b.md)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_pptx_image(
    pic_name: &str,
    pic_descr: &str,
    mime: &str,
    ext: &str,
    blob: &[u8],
    keep_data_uris: bool,
) -> String {
    let alt = pic_descr.split_whitespace().collect::<Vec<_>>().join(" ");
    let alt_final = if alt.is_empty() {
        pic_name.trim().to_string()
    } else {
        alt
    };
    if keep_data_uris {
        let b64 = base64::engine::general_purpose::STANDARD.encode(blob);
        format!("![{alt_final}](data:{mime};base64,{b64})")
    } else {
        let clean_name: String = pic_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        let stem = if clean_name.is_empty() {
            "Image".to_string()
        } else {
            clean_name
        };
        let ext_norm = if ext == "jpeg" { "jpg" } else { ext };
        format!("![{alt_final}]({stem}.{ext_norm})")
    }
}

fn parse_pptx_chart(xml_bytes: &[u8]) -> String {
    let xml = String::from_utf8_lossy(xml_bytes);
    let mut rdr = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut in_title = false;
    let mut title_parts = Vec::new();
    let mut in_ser = false;
    let mut in_tx = false;
    let mut in_cat = false;
    let mut in_val = false;
    let mut in_text = false;

    let mut categories: Vec<String> = Vec::new();
    let mut series: Vec<(String, Vec<String>)> = Vec::new();
    let mut cur_ser_name = String::new();
    let mut cur_ser_vals: Vec<String> = Vec::new();

    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match local_xml_name(e.name().as_ref()).as_str() {
                "title" => in_title = true,
                "ser" => {
                    in_ser = true;
                    cur_ser_name.clear();
                    cur_ser_vals.clear();
                }
                "tx" if in_ser => in_tx = true,
                "cat" if in_ser => in_cat = true,
                "val" if in_ser => in_val = true,
                "t" | "v" => in_text = true,
                _ => {}
            },
            Ok(Event::Text(e)) if in_text => {
                let txt = e.xml10_content();
                let s = txt.trim().to_string();
                if !s.is_empty() {
                    if in_title {
                        title_parts.push(s);
                    } else if in_tx {
                        cur_ser_name = s;
                    } else if in_cat && series.is_empty() {
                        categories.push(s);
                    } else if in_val {
                        cur_ser_vals.push(s);
                    }
                }
            }
            Ok(Event::End(e)) => match local_xml_name(e.name().as_ref()).as_str() {
                "title" => in_title = false,
                "tx" => in_tx = false,
                "cat" => in_cat = false,
                "val" => in_val = false,
                "t" | "v" => in_text = false,
                "ser" if in_ser => {
                    in_ser = false;
                    series.push((cur_ser_name.clone(), cur_ser_vals.clone()));
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let mut md = String::new();
    if !title_parts.is_empty() {
        md.push_str(&format!("### Chart: {}\n", title_parts.join(" ")));
    }
    if !series.is_empty() {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut header = vec!["Category".to_string()];
        for (idx, (name, _)) in series.iter().enumerate() {
            header.push(if name.is_empty() {
                format!("Series {}", idx + 1)
            } else {
                name.clone()
            });
        }
        rows.push(header);
        let n_rows = categories
            .len()
            .max(series.iter().map(|(_, v)| v.len()).max().unwrap_or(0));
        for r in 0..n_rows {
            let mut row = vec![categories.get(r).cloned().unwrap_or_default()];
            for (_, vals) in &series {
                row.push(vals.get(r).cloned().unwrap_or_default());
            }
            rows.push(row);
        }
        md.push_str(&format_markdown_table(&rows));
    }
    md
}

fn parse_pptx_notes(xml: &str) -> String {
    let mut rdr = Reader::from_str(xml);
    rdr.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut in_sp = false;
    let mut is_body = false;
    let mut in_p = false;
    let mut in_t = false;
    let mut cur_p = String::new();
    let mut lines = Vec::new();

    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match local_xml_name(e.name().as_ref()).as_str() {
                "sp" => {
                    in_sp = true;
                    is_body = false;
                }
                "ph" if in_sp => {
                    if attr_val(&e, "type").as_deref() == Some("body") {
                        is_body = true;
                    }
                }
                "p" if in_sp && is_body => {
                    in_p = true;
                    cur_p.clear();
                }
                "t" if in_p => in_t = true,
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if in_sp
                    && local_xml_name(e.name().as_ref()) == "ph"
                    && attr_val(&e, "type").as_deref() == Some("body")
                {
                    is_body = true;
                }
            }
            Ok(Event::Text(e)) if in_t => {
                cur_p.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(e)) if in_t => {
                cur_p.push_str(&decode_xml_ref(&e));
            }
            Ok(Event::End(e)) => match local_xml_name(e.name().as_ref()).as_str() {
                "t" => in_t = false,
                "p" if in_p => {
                    in_p = false;
                    let t = cur_p.trim();
                    if !t.is_empty() {
                        lines.push(t.to_string());
                    }
                }
                "sp" => {
                    in_sp = false;
                    is_body = false;
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    lines.join("\n")
}

// ============================================================================
// EPUB Converter
// ============================================================================

pub fn convert_epub(
    bytes: &[u8],
    _info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid EPUB archive: {e}")))?;
    let mut total_read = 0u64;

    let container = read_zip_entry_safe(
        &mut archive,
        "META-INF/container.xml",
        &opts.archive_limits,
        &mut total_read,
    )?;
    let opf_path = extract_epub_opf_path(&container)
        .ok_or_else(|| MarkItDownError::FileConversion("EPUB missing rootfile full-path".into()))?;
    let opf_bytes = read_zip_entry_safe(
        &mut archive,
        &opf_path,
        &opts.archive_limits,
        &mut total_read,
    )?;

    let (meta, manifest, spine) = parse_epub_opf(&opf_bytes);
    let base_dir = Path::new(&opf_path)
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("");

    let mut parts: Vec<String> = Vec::new();
    let mut meta_lines = Vec::new();
    let fields = [
        ("Title", "title"),
        ("Authors", "creator"),
        ("Language", "language"),
        ("Publisher", "publisher"),
        ("Date", "date"),
        ("Description", "description"),
        ("Identifier", "identifier"),
    ];
    let mut doc_title = None;
    for (label, key) in fields {
        if let Some(vals) = meta.get(key) {
            let joined = vals.join(", ");
            if !joined.is_empty() {
                if key == "title" {
                    doc_title = Some(joined.clone());
                }
                meta_lines.push(format!("**{label}:** {joined}"));
            }
        }
    }
    if !meta_lines.is_empty() {
        parts.push(meta_lines.join("\n"));
    }

    for idref in spine {
        if let Some(href) = manifest.get(&idref) {
            let decoded = percent_decode_str(href);
            let candidates = [
                normalize_rel_path(base_dir, &decoded),
                normalize_rel_path(base_dir, href),
            ];
            for cand in candidates {
                if let Ok(xhtml_bytes) =
                    read_zip_entry_safe(&mut archive, &cand, &opts.archive_limits, &mut total_read)
                {
                    let (html, _) = decode_bytes(&xhtml_bytes, None);
                    let (md, _) = html_to_markdown(&html, opts.keep_data_uris);
                    if !md.trim().is_empty() {
                        parts.push(md.trim().to_string());
                    }
                    break;
                }
            }
        }
    }

    Ok(DocumentConverterResult::new(
        cleanup_markdown(&parts.join("\n\n")),
        doc_title,
    ))
}

fn extract_epub_opf_path(xml: &[u8]) -> Option<String> {
    let mut rdr = Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                if local_xml_name(e.name().as_ref()) == "rootfile" {
                    if let Some(p) = attr_val(&e, "full-path") {
                        return Some(p);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

type EpubOpfData = (
    HashMap<String, Vec<String>>,
    HashMap<String, String>,
    Vec<String>,
);

fn parse_epub_opf(xml: &[u8]) -> EpubOpfData {
    let mut meta: HashMap<String, Vec<String>> = HashMap::new();
    let mut manifest: HashMap<String, String> = HashMap::new();
    let mut spine: Vec<String> = Vec::new();
    let mut rdr = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut cur_meta_tag: Option<String> = None;

    loop {
        match rdr.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_xml_name(e.name().as_ref());
                match name.as_str() {
                    "title" | "creator" | "language" | "publisher" | "date" | "description"
                    | "identifier" => cur_meta_tag = Some(name),
                    "item" => {
                        if let (Some(id), Some(href)) = (attr_val(&e, "id"), attr_val(&e, "href")) {
                            manifest.insert(id, href);
                        }
                    }
                    "itemref" => {
                        if let Some(idref) = attr_val(&e, "idref") {
                            spine.push(idref);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if name == "item" {
                    if let (Some(id), Some(href)) = (attr_val(&e, "id"), attr_val(&e, "href")) {
                        manifest.insert(id, href);
                    }
                } else if name == "itemref" {
                    if let Some(idref) = attr_val(&e, "idref") {
                        spine.push(idref);
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(tag) = &cur_meta_tag {
                    let s = e.xml10_content().trim().to_string();
                    if !s.is_empty() {
                        meta.entry(tag.clone()).or_default().push(s);
                    }
                }
            }
            Ok(Event::End(_)) => cur_meta_tag = None,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    (meta, manifest, spine)
}

// ============================================================================
// Outlook MSG Converter (pure Rust OLE2 via cfb)
// ============================================================================

pub fn convert_outlook_msg(bytes: &[u8], _info: &StreamInfo) -> Result<DocumentConverterResult> {
    let mut comp = cfb::CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| MarkItDownError::FileConversion(format!("Invalid MSG/OLE2 file: {e}")))?;

    let from = read_msg_prop(&mut comp, "0C1F");
    let to = read_msg_prop(&mut comp, "0E04");
    let subject = read_msg_prop(&mut comp, "0037");
    let body = read_msg_prop(&mut comp, "1000");

    let mut md = String::from("# Email Message\n\n");
    if let Some(v) = &from {
        md.push_str(&format!("**From:** {v}\n"));
    }
    if let Some(v) = &to {
        md.push_str(&format!("**To:** {v}\n"));
    }
    if let Some(v) = &subject {
        md.push_str(&format!("**Subject:** {v}\n"));
    }
    md.push_str("\n## Content\n\n");
    if let Some(b) = &body {
        md.push_str(b);
    }

    Ok(DocumentConverterResult::new(md.trim().to_string(), subject))
}

fn read_msg_prop(comp: &mut cfb::CompoundFile<Cursor<&[u8]>>, tag: &str) -> Option<String> {
    let u16_path = format!("/__substg1.0_{tag}001F");
    if let Ok(mut stream) = comp.open_stream(&u16_path) {
        let mut buf = Vec::new();
        if stream.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
            let units: Vec<u16> = buf
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_le_bytes(c))
                .collect();
            let s = String::from_utf16_lossy(&units)
                .trim_matches('\0')
                .trim()
                .to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    let ansi_path = format!("/__substg1.0_{tag}001E");
    if let Ok(mut stream) = comp.open_stream(&ansi_path) {
        let mut buf = Vec::new();
        if stream.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
            while buf.last() == Some(&0) {
                buf.pop();
            }
            let (s, _) = decode_bytes(&buf, None);
            let trimmed = s.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

// ============================================================================
// XML helpers
// ============================================================================

fn attr_val(e: &quick_xml::events::BytesStart<'_>, target: &str) -> Option<String> {
    for a in e.attributes().flatten() {
        if local_xml_name(a.key.as_ref()) == target {
            if let Ok(v) = a.normalized_value(XmlVersion::Implicit1_0) {
                return Some(v.into_owned());
            }
        }
    }
    None
}

fn normalize_rel_path(base_dir: &str, target: &str) -> String {
    let t = target.trim_start_matches('/');
    let combined = if target.starts_with('/') || base_dir.is_empty() {
        t.to_string()
    } else {
        format!("{base_dir}/{t}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}
