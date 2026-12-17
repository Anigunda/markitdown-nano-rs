use base64::Engine;
use ego_tree::NodeRef;
use quick_xml::events::{BytesRef, Event};
use quick_xml::{Reader, XmlVersion};
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use std::sync::OnceLock;
use url::Url;

use crate::detect::{decode_bytes, ConvertOptions, DocumentConverterResult, Result, StreamInfo};

pub const HTML_EXTS: &[&str] = &[".html", ".htm", ".xhtml"];
pub const HTML_MIMES: &[&str] = &["text/html", "application/xhtml"];
const MAX_DOM_DEPTH: usize = 512;

/// Convert HTML string to Markdown matching Microsoft MarkItDown's `_CustomMarkdownify` semantics.
pub fn html_to_markdown(html: &str, keep_data_uris: bool) -> (String, Option<String>) {
    static BODY_SEL: OnceLock<Option<Selector>> = OnceLock::new();
    let doc = Html::parse_document(html);
    let title = extract_title(&doc);
    let root = BODY_SEL
        .get_or_init(|| Selector::parse("body").ok())
        .as_ref()
        .and_then(|sel| doc.select(sel).next().map(|el| *el))
        .unwrap_or_else(|| *doc.root_element());

    let mut ctx = RenderCtx {
        keep_data_uris,
        in_pre: false,
        list_depth: 0,
        dom_depth: 0,
    };
    let raw = render_node(root, &mut ctx);
    (cleanup_markdown(&raw), title)
}

fn extract_title(doc: &Html) -> Option<String> {
    static TITLE_SEL: OnceLock<Option<Selector>> = OnceLock::new();
    let sel = TITLE_SEL
        .get_or_init(|| Selector::parse("title").ok())
        .as_ref()?;
    doc.select(sel)
        .next()
        .map(|t| t.text().collect::<String>().trim().to_string())
        .filter(|s| !s.is_empty())
}

struct RenderCtx {
    keep_data_uris: bool,
    in_pre: bool,
    list_depth: usize,
    dom_depth: usize,
}

fn render_children(node: NodeRef<Node>, ctx: &mut RenderCtx) -> String {
    if ctx.dom_depth >= MAX_DOM_DEPTH {
        return String::new();
    }
    ctx.dom_depth += 1;
    let mut out = String::new();
    for child in node.children() {
        out.push_str(&render_node(child, ctx));
    }
    ctx.dom_depth -= 1;
    out
}

fn render_node(node: NodeRef<Node>, ctx: &mut RenderCtx) -> String {
    match node.value() {
        Node::Text(t) => {
            if ctx.in_pre {
                t.text.to_string()
            } else {
                collapse_inline_ws(&t.text)
            }
        }
        Node::Element(el) => {
            let tag = el.name().to_ascii_lowercase();
            match tag.as_str() {
                "script" | "style" | "noscript" | "template" | "head" | "meta" | "link" => {
                    String::new()
                }
                "br" => "\n".to_string(),
                "hr" => "\n\n---\n\n".to_string(),
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag[1..].parse::<usize>().unwrap_or(1);
                    let inner = normalize_inline(&render_children(node, ctx));
                    if inner.is_empty() {
                        String::new()
                    } else {
                        format!("\n\n{} {}\n\n", "#".repeat(level), inner)
                    }
                }
                "p" => {
                    let inner = render_children(node, ctx);
                    let trimmed = inner.trim();
                    if trimmed.is_empty() {
                        String::new()
                    } else {
                        format!("\n\n{trimmed}\n\n")
                    }
                }
                "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside"
                | "figure" | "figcaption" => {
                    let inner = render_children(node, ctx);
                    if inner.trim().is_empty() {
                        String::new()
                    } else {
                        format!("\n{inner}\n")
                    }
                }
                "strong" | "b" => wrap_inline(&render_children(node, ctx), "**"),
                "em" | "i" => wrap_inline(&render_children(node, ctx), "*"),
                "del" | "s" | "strike" => wrap_inline(&render_children(node, ctx), "~~"),
                "code" => {
                    if ctx.in_pre {
                        render_children(node, ctx)
                    } else {
                        let inner = render_children(node, ctx);
                        let t = inner.trim();
                        if t.is_empty() {
                            String::new()
                        } else if t.contains('`') {
                            format!("`` {t} ``")
                        } else {
                            format!("`{t}`")
                        }
                    }
                }
                "pre" => {
                    let prev = ctx.in_pre;
                    ctx.in_pre = true;
                    let inner = render_children(node, ctx);
                    ctx.in_pre = prev;
                    let trimmed = inner.trim_matches('\n');
                    format!("\n\n```\n{trimmed}\n```\n\n")
                }
                "blockquote" => {
                    let inner = render_children(node, ctx);
                    let lines: Vec<String> = inner
                        .trim()
                        .lines()
                        .map(|l| {
                            let lt = l.trim();
                            if lt.is_empty() {
                                ">".to_string()
                            } else {
                                format!("> {lt}")
                            }
                        })
                        .collect();
                    if lines.is_empty() {
                        String::new()
                    } else {
                        format!("\n\n{}\n\n", lines.join("\n"))
                    }
                }
                "a" => render_link(node, el, ctx),
                "img" => render_img(el, ctx.keep_data_uris),
                "ul" | "ol" => render_list(node, tag == "ol", ctx),
                "li" => {
                    let inner = render_children(node, ctx);
                    format!("* {}\n", inner.trim())
                }
                "table" => render_table(node, ctx),
                "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" => render_children(node, ctx),
                _ => render_children(node, ctx),
            }
        }
        _ => render_children(node, ctx),
    }
}

fn render_link(node: NodeRef<Node>, el: &scraper::node::Element, ctx: &mut RenderCtx) -> String {
    let raw = render_children(node, ctx);
    let text = raw.trim();
    let href = el.attr("href").unwrap_or("").trim();
    if href.is_empty() || href.starts_with("javascript:") {
        return raw;
    }
    if text.is_empty() {
        return String::new();
    }
    let clean_href = href.replace('(', "%28").replace(')', "%29");
    let lead = if raw.starts_with(' ') { " " } else { "" };
    let trail = if raw.ends_with(' ') { " " } else { "" };
    let title_part = el
        .attr("title")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| format!(" \"{}\"", t.replace('"', "\\\"")))
        .unwrap_or_default();
    format!("{lead}[{text}]({clean_href}{title_part}){trail}")
}

fn render_img(el: &scraper::node::Element, keep_data_uris: bool) -> String {
    let alt = el
        .attr("alt")
        .unwrap_or("")
        .replace('\n', " ")
        .trim()
        .to_string();
    let src = el.attr("src").unwrap_or("").trim();
    if src.is_empty() {
        return String::new();
    }
    let title_part = el
        .attr("title")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| format!(" \"{}\"", t.replace('"', "\\\"")))
        .unwrap_or_default();
    if src.starts_with("data:") && !keep_data_uris {
        if let Some((prefix, _)) = src.split_once(',') {
            return format!("![{alt}]({prefix}...{title_part})");
        }
    }
    format!("![{alt}]({src}{title_part})")
}

fn render_list(node: NodeRef<Node>, ordered: bool, ctx: &mut RenderCtx) -> String {
    ctx.list_depth += 1;
    let indent = "  ".repeat(ctx.list_depth.saturating_sub(1));
    let mut out = String::from("\n");
    let mut idx = 1usize;
    for child in node.children() {
        if let Some(el) = child.value().as_element() {
            if el.name().eq_ignore_ascii_case("li") {
                let inner = render_children(child, ctx);
                let trimmed = inner.trim();
                if !trimmed.is_empty() {
                    let bullet = if ordered {
                        format!("{idx}.")
                    } else {
                        "*".to_string()
                    };
                    let mut lines = trimmed.lines();
                    if let Some(first) = lines.next() {
                        out.push_str(&format!("{indent}{bullet} {first}\n"));
                        for rest in lines {
                            out.push_str(&format!("{indent}  {rest}\n"));
                        }
                    }
                    idx += 1;
                }
            }
        }
    }
    ctx.list_depth -= 1;
    out.push('\n');
    out
}

fn render_table(node: NodeRef<Node>, ctx: &mut RenderCtx) -> String {
    let mut rows: Vec<Vec<String>> = Vec::new();
    collect_table_rows(node, &mut rows, ctx);
    if rows.is_empty() {
        return String::new();
    }
    format_markdown_table(&rows)
}

fn collect_table_rows(node: NodeRef<Node>, rows: &mut Vec<Vec<String>>, ctx: &mut RenderCtx) {
    for child in node.children() {
        if let Some(el) = child.value().as_element() {
            let name = el.name().to_ascii_lowercase();
            match name.as_str() {
                "tr" => {
                    let mut row = Vec::new();
                    for cell in child.children() {
                        if let Some(cel) = cell.value().as_element() {
                            let cn = cel.name().to_ascii_lowercase();
                            if cn == "td" || cn == "th" {
                                let txt = render_children(cell, ctx)
                                    .replace('\n', " ")
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                row.push(txt);
                            }
                        }
                    }
                    if !row.is_empty() {
                        rows.push(row);
                    }
                }
                "thead" | "tbody" | "tfoot" => collect_table_rows(child, rows, ctx),
                _ => {}
            }
        }
    }
}

pub fn format_markdown_table(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let esc = |s: &str| {
        s.replace('\r', "")
            .replace('\n', "<br>")
            .replace('|', "\\|")
            .trim()
            .to_string()
    };
    let mut out = String::from("\n\n");
    for (r_idx, row) in rows.iter().enumerate() {
        out.push('|');
        for c in 0..cols {
            let cell = row.get(c).map(|s| esc(s)).unwrap_or_default();
            out.push_str(&format!(" {cell} |"));
        }
        out.push('\n');
        if r_idx == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

fn wrap_inline(raw: &str, marker: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lead = if raw.starts_with(' ') { " " } else { "" };
    let trail = if raw.ends_with(' ') { " " } else { "" };
    format!("{lead}{marker}{trimmed}{marker}{trail}")
}

fn collapse_inline_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                out.push(' ');
                last_ws = true;
            }
        } else {
            out.push(ch);
            last_ws = false;
        }
    }
    out
}

fn normalize_inline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn cleanup_markdown(s: &str) -> String {
    static MULTI_NL: OnceLock<Option<Regex>> = OnceLock::new();
    let lines: Vec<&str> = s.lines().map(str::trim_end).collect();
    let joined = lines.join("\n");
    let trimmed = joined.trim();
    if let Some(re) = MULTI_NL.get_or_init(|| Regex::new(r"\n{3,}").ok()) {
        re.replace_all(trimmed, "\n\n").into_owned()
    } else {
        trimmed.to_string()
    }
}

pub fn convert_html(
    bytes: &[u8],
    info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    let (html, _) = decode_bytes(bytes, info.charset.as_deref());
    let (md, title) = html_to_markdown(&html, opts.keep_data_uris);
    Ok(DocumentConverterResult::new(md, title))
}

pub fn is_wikipedia_url(url: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://[a-zA-Z]{2,3}(\.m)?\.wikipedia\.org/").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(url))
}

pub fn convert_wikipedia(
    bytes: &[u8],
    info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    static WIKI_BODY: OnceLock<Option<Selector>> = OnceLock::new();
    static WIKI_TITLE_MAIN: OnceLock<Option<Selector>> = OnceLock::new();
    static WIKI_FIRST_H1: OnceLock<Option<Selector>> = OnceLock::new();

    let (html, _) = decode_bytes(bytes, info.charset.as_deref());
    let doc = Html::parse_document(&html);
    let body_sel = WIKI_BODY
        .get_or_init(|| Selector::parse("div#mw-content-text").ok())
        .as_ref();
    let title_main = WIKI_TITLE_MAIN
        .get_or_init(|| Selector::parse("span.mw-page-title-main").ok())
        .as_ref();
    let first_h1 = WIKI_FIRST_H1
        .get_or_init(|| Selector::parse("h1#firstHeading").ok())
        .as_ref();

    let mut title = extract_title(&doc);
    if let Some(body) = body_sel.and_then(|s| doc.select(s).next()) {
        let heading = title_main
            .and_then(|s| doc.select(s).next())
            .or_else(|| first_h1.and_then(|s| doc.select(s).next()));
        if let Some(t) = heading {
            let txt = t.text().collect::<String>().trim().to_string();
            if !txt.is_empty() {
                title = Some(txt);
            }
        }
        let mut ctx = RenderCtx {
            keep_data_uris: opts.keep_data_uris,
            in_pre: false,
            list_depth: 0,
            dom_depth: 0,
        };
        let body_md = cleanup_markdown(&render_node(*body, &mut ctx));
        let md = match &title {
            Some(t) => format!("# {t}\n\n{body_md}"),
            None => body_md,
        };
        Ok(DocumentConverterResult::new(md, title))
    } else {
        let (md, title) = html_to_markdown(&html, opts.keep_data_uris);
        Ok(DocumentConverterResult::new(md, title))
    }
}

pub fn is_bing_serp_url(url: &str) -> bool {
    url.starts_with("https://www.bing.com/search?q=")
}

pub fn convert_bing_serp(
    bytes: &[u8],
    info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    let (html, _) = decode_bytes(bytes, info.charset.as_deref());
    let query = info
        .url
        .as_deref()
        .and_then(|u| Url::parse(u).ok())
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_default();

    static ALGO_SEL: OnceLock<Option<Selector>> = OnceLock::new();
    let doc = Html::parse_document(&html);
    let title = extract_title(&doc);
    let mut results = Vec::new();

    if let Some(algo_sel) = ALGO_SEL.get_or_init(|| Selector::parse(".b_algo").ok()) {
        for res in doc.select(algo_sel) {
            let mut ctx = RenderCtx {
                keep_data_uris: opts.keep_data_uris,
                in_pre: false,
                list_depth: 0,
                dom_depth: 0,
            };
            let rendered = render_bing_node(*res, &mut ctx);
            let lines: Vec<&str> = rendered
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if !lines.is_empty() {
                results.push(lines.join("\n"));
            }
        }
    }

    let md = format!(
        "## A Bing search for '{query}' found the following results:\n\n{}",
        results.join("\n\n")
    );
    Ok(DocumentConverterResult::new(md, title))
}

fn render_bing_node(node: NodeRef<Node>, ctx: &mut RenderCtx) -> String {
    if ctx.dom_depth >= MAX_DOM_DEPTH {
        return String::new();
    }
    if let Some(el) = node.value().as_element() {
        if let Some(cls) = el.attr("class") {
            if cls.split_whitespace().any(|c| c == "algoSlug_icon") {
                return String::new();
            }
        }
        if el.name().eq_ignore_ascii_case("a") {
            ctx.dom_depth += 1;
            let mut inner = String::new();
            for c in node.children() {
                inner.push_str(&render_bing_node(c, ctx));
            }
            ctx.dom_depth -= 1;
            let text = inner.trim();
            let raw_href = el.attr("href").unwrap_or("").trim();
            let decoded_href =
                decode_bing_redirect(raw_href).unwrap_or_else(|| raw_href.to_string());
            if decoded_href.is_empty() || text.is_empty() {
                return inner;
            }
            let clean_href = decoded_href.replace('(', "%28").replace(')', "%29");
            return format!("[{text}]({clean_href})");
        }
        if el.name().eq_ignore_ascii_case("img") {
            let src = el.attr("src").unwrap_or("");
            if src.starts_with("data:image/svg+xml") {
                return String::new();
            }
            return render_img(el, ctx.keep_data_uris);
        }
        if let Some(cls) = el.attr("class") {
            if cls.split_whitespace().any(|c| c == "tptt") {
                let mut inner = String::new();
                for c in node.children() {
                    inner.push_str(&render_bing_node(c, ctx));
                }
                return format!("{} ", inner.trim());
            }
        }
        // Recurse with Bing-aware link rewriting
        let tag = el.name().to_ascii_lowercase();
        if matches!(tag.as_str(), "script" | "style" | "noscript" | "template") {
            return String::new();
        }
        let mut inner = String::new();
        for c in node.children() {
            inner.push_str(&render_bing_node(c, ctx));
        }
        return match tag.as_str() {
            "strong" | "b" => wrap_inline(&inner, "**"),
            "em" | "i" => wrap_inline(&inner, "*"),
            "h1" | "h2" | "h3" | "h4" => format!("\n{}\n", inner.trim()),
            "p" | "div" | "li" | "cite" => format!("\n{inner}\n"),
            _ => inner,
        };
    }
    render_node(node, ctx)
}

fn decode_bing_redirect(href: &str) -> Option<String> {
    let u = Url::parse(href).ok()?;
    let param = u.query_pairs().find(|(k, _)| k == "u")?.1;
    let payload = param
        .trim()
        .strip_prefix("a1")
        .or_else(|| param.trim().get(2..))?;
    let mut b64 = payload.to_string();
    while b64.len() % 4 != 0 {
        b64.push('=');
    }
    let decoded = base64::engine::general_purpose::URL_SAFE
        .decode(b64.as_bytes())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.as_bytes()))
        .ok()?;
    String::from_utf8(decoded).ok()
}

/// RSS & Atom XML feed converter.
pub fn is_rss_or_atom(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    head.contains("<rss") || head.contains("<feed")
}

pub fn convert_rss(
    bytes: &[u8],
    info: &StreamInfo,
    opts: &ConvertOptions,
) -> Result<DocumentConverterResult> {
    let (xml, _) = decode_bytes(bytes, info.charset.as_deref());
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);

    let mut stack: Vec<String> = Vec::new();
    let mut feed_title = String::new();
    let mut feed_subtitle = String::new();
    let mut items: Vec<(String, String, String, String)> = Vec::new(); // (title, pubdate, link, content)
    let mut cur_title = String::new();
    let mut cur_date = String::new();
    let mut cur_link = String::new();
    let mut cur_desc = String::new();
    let mut cur_content = String::new();
    let mut in_item = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if name == "item" || name == "entry" {
                    in_item = true;
                    cur_title.clear();
                    cur_date.clear();
                    cur_link.clear();
                    cur_desc.clear();
                    cur_content.clear();
                } else if in_item && name == "link" {
                    for attr in e.attributes().flatten() {
                        if local_xml_name(attr.key.as_ref()) == "href" {
                            if let Ok(v) = attr.normalized_value(XmlVersion::Implicit1_0) {
                                if cur_link.is_empty() {
                                    cur_link = v.into_owned();
                                }
                            }
                        }
                    }
                }
                stack.push(name);
            }
            Ok(Event::Empty(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if in_item && name == "link" {
                    for attr in e.attributes().flatten() {
                        if local_xml_name(attr.key.as_ref()) == "href" {
                            if let Ok(v) = attr.normalized_value(XmlVersion::Implicit1_0) {
                                if cur_link.is_empty() {
                                    cur_link = v.into_owned();
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                let txt = e.xml10_content();
                append_rss_text(
                    &stack,
                    in_item,
                    &txt,
                    &mut feed_title,
                    &mut feed_subtitle,
                    &mut cur_title,
                    &mut cur_date,
                    &mut cur_link,
                    &mut cur_desc,
                    &mut cur_content,
                );
            }
            Ok(Event::GeneralRef(e)) => {
                let txt = decode_xml_ref(&e);
                append_rss_text(
                    &stack,
                    in_item,
                    &txt,
                    &mut feed_title,
                    &mut feed_subtitle,
                    &mut cur_title,
                    &mut cur_date,
                    &mut cur_link,
                    &mut cur_desc,
                    &mut cur_content,
                );
            }
            Ok(Event::CData(e)) => {
                let txt = e.xml10_content();
                append_rss_text(
                    &stack,
                    in_item,
                    &txt,
                    &mut feed_title,
                    &mut feed_subtitle,
                    &mut cur_title,
                    &mut cur_date,
                    &mut cur_link,
                    &mut cur_desc,
                    &mut cur_content,
                );
            }
            Ok(Event::End(e)) => {
                let name = local_xml_name(e.name().as_ref());
                if name == "item" || name == "entry" {
                    let body = if !cur_content.trim().is_empty() {
                        cur_content.clone()
                    } else {
                        cur_desc.clone()
                    };
                    items.push((
                        cur_title.trim().to_string(),
                        cur_date.trim().to_string(),
                        cur_link.trim().to_string(),
                        body,
                    ));
                    in_item = false;
                }
                stack.pop();
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let mut out = String::new();
    let ft = feed_title.trim();
    if !ft.is_empty() {
        out.push_str(&format!("# {ft}\n\n"));
    }
    let fs = feed_subtitle.trim();
    if !fs.is_empty() {
        let (sub_md, _) = html_to_markdown(fs, opts.keep_data_uris);
        if !sub_md.is_empty() {
            out.push_str(&format!("{sub_md}\n\n"));
        }
    }
    for (title, date, _link, body) in items {
        if !title.is_empty() {
            out.push_str(&format!("## {title}\n\n"));
        }
        if !date.is_empty() {
            out.push_str(&format!("Published on: {date}\n\n"));
        }
        if !body.trim().is_empty() {
            let (body_md, _) = html_to_markdown(&body, opts.keep_data_uris);
            if !body_md.is_empty() {
                out.push_str(&format!("{body_md}\n\n"));
            }
        }
    }

    let title_opt = (!ft.is_empty()).then(|| ft.to_string());
    Ok(DocumentConverterResult::new(
        cleanup_markdown(&out),
        title_opt,
    ))
}

#[allow(clippy::too_many_arguments)]
fn append_rss_text(
    stack: &[String],
    in_item: bool,
    txt: &str,
    feed_title: &mut String,
    feed_subtitle: &mut String,
    cur_title: &mut String,
    cur_date: &mut String,
    cur_link: &mut String,
    cur_desc: &mut String,
    cur_content: &mut String,
) {
    let cur = match stack.last() {
        Some(s) => s.as_str(),
        None => return,
    };
    let parent = stack.get(stack.len().wrapping_sub(2)).map(String::as_str);
    if in_item {
        match cur {
            "title" => cur_title.push_str(txt),
            "pubDate" | "published" | "updated" => cur_date.push_str(txt),
            "link" => cur_link.push_str(txt),
            "description" | "summary" => cur_desc.push_str(txt),
            "encoded" | "content" => cur_content.push_str(txt),
            _ => {}
        }
    } else if matches!(parent, Some("channel") | Some("feed")) {
        match cur {
            "title" => feed_title.push_str(txt),
            "description" | "subtitle" => feed_subtitle.push_str(txt),
            _ => {}
        }
    }
}

pub fn local_xml_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_string()
}

/// Resolve XML 1.0 character references (`&#...;`) and predefined entities (`&amp;`, `&lt;`, etc.).
pub fn decode_xml_ref(e: &BytesRef<'_>) -> String {
    if let Ok(Some(ch)) = e.resolve_char_ref() {
        return ch.to_string();
    }
    let name = e.xml10_content();
    match name.as_ref() {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        other => format!("&{other};"),
    }
}

// Keep ElementRef imported cleanly if needed later
#[allow(dead_code)]
fn _element_text(el: ElementRef) -> String {
    el.text().collect()
}
