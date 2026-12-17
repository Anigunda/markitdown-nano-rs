//! Deterministic mutation & chaos fuzzing suite.
//! Feeds 2,500+ randomized, truncated, bit-flipped, and adversarial inputs across all
//! 14 supported formats into `MarkItDown` and proves the crash-proof invariant:
//! ZERO panics, ZERO stack overflows, ZERO OOMs, and bounded runtime.

use std::io::{Cursor, Write};
use std::time::Instant;

use markitdown_nano::{ArchiveLimits, ConvertOptions, MarkItDown, StreamInfo};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push((self.next_u64() & 0xFF) as u8);
        }
        out
    }
}

fn mutate_bytes(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = seed.to_vec();
    if out.is_empty() {
        let n = rng.usize(64);
        return rng.bytes(n);
    }
    match rng.usize(5) {
        // Bit flips
        0 => {
            let flips = 1 + rng.usize(8);
            for _ in 0..flips {
                let idx = rng.usize(out.len());
                out[idx] ^= 1u8 << rng.usize(8);
            }
        }
        // Random truncation
        1 => {
            let new_len = rng.usize(out.len());
            out.truncate(new_len);
        }
        // Random byte splice / corruption
        2 => {
            let pos = rng.usize(out.len());
            let patch_len = 1 + rng.usize(32);
            let patch = rng.bytes(patch_len);
            for (i, b) in patch.into_iter().enumerate() {
                if pos + i < out.len() {
                    out[pos + i] = b;
                }
            }
        }
        // Insert NUL / invalid UTF-8 / XML metacharacters
        3 => {
            let specials: &[&[u8]] = &[
                b"\x00\x00",
                b"\xff\xfe\x80\x81",
                b"<<<<>>>>",
                b"../../../../etc/passwd",
                b"\\x00\\x1b",
                b"]]>",
            ];
            let pos = rng.usize(out.len());
            let tok = specials[rng.usize(specials.len())];
            out.splice(pos..pos, tok.iter().copied());
        }
        // Delete random slice
        _ => {
            let a = rng.usize(out.len());
            let b = (a + 1 + rng.usize(32)).min(out.len());
            out.drain(a..b);
        }
    }
    out
}

fn build_seed_corpus() -> Vec<(&'static str, Vec<u8>)> {
    let mut seeds: Vec<(&'static str, Vec<u8>)> = vec![
        (
            ".html",
            b"<html><head><title>T</title></head><body><h1>H</h1><p>A <a href='https://x.y'>L</a></p><table><tr><td>1</td></tr></table></body></html>".to_vec(),
        ),
        (".csv", b"a,b,c\n1,\"2,3\",4\n\xff\xfe,x,y\n".to_vec()),
        (
            ".ipynb",
            br##"{"cells":[{"cell_type":"markdown","source":["# H"]},{"cell_type":"code","source":["1+1"]}],"metadata":{"kernelspec":{"language":"python"}}}"##.to_vec(),
        ),
        (
            ".xml",
            b"<?xml version='1.0'?><rss><channel><title>F</title><item><title>I</title><description><![CDATA[<b>hi</b>]]></description></item></channel></rss>".to_vec(),
        ),
        (".json", r#"{"k": [1, 2, {"nested": "日本語🚀"}]}"#.as_bytes().to_vec()),
        (
            ".pdf",
            b"%PDF-1.4\n1 0 obj<< /Type /Catalog /Pages 2 0 R >>endobj\n2 0 obj<< /Type /Pages /Kids [3 0 R] /Count 1 >>endobj\n3 0 obj<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>endobj\n4 0 obj<< /Length 21 >>stream\nBT (Hello) Tj ET\nendstream\nendobj\n%%EOF".to_vec(),
        ),
        (
            ".msg",
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\x00\x00\x00\x00\x00\x00\x00\x00".to_vec(),
        ),
    ];

    // Minimal valid DOCX seed
    let mut docx_buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut docx_buf);
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(b"<w:document xmlns:w='http://schemas.openxmlformats.org/wordprocessingml/2006/main'><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>").unwrap();
        z.finish().unwrap();
    }
    seeds.push((".docx", docx_buf.into_inner()));

    // Minimal valid PPTX seed
    let mut pptx_buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut pptx_buf);
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("ppt/slides/slide1.xml", o).unwrap();
        z.write_all(b"<p:sld xmlns:p='http://schemas.openxmlformats.org/presentationml/2006/main' xmlns:a='http://schemas.openxmlformats.org/drawingml/2006/main'><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Slide</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>").unwrap();
        z.finish().unwrap();
    }
    seeds.push((".pptx", pptx_buf.into_inner()));

    // Minimal valid EPUB seed
    let mut epub_buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut epub_buf);
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/container.xml", o).unwrap();
        z.write_all(
            b"<container><rootfiles><rootfile full-path='content.opf'/></rootfiles></container>",
        )
        .unwrap();
        z.start_file("content.opf", o).unwrap();
        z.write_all(b"<package><metadata><title>Book</title></metadata><manifest><item id='c1' href='c1.xhtml'/></manifest><spine><itemref idref='c1'/></spine></package>").unwrap();
        z.start_file("c1.xhtml", o).unwrap();
        z.write_all(b"<html><body><h1>Ch 1</h1><p>Text</p></body></html>")
            .unwrap();
        z.finish().unwrap();
    }
    seeds.push((".epub", epub_buf.into_inner()));

    // Minimal valid ZIP seed
    let mut zip_buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut zip_buf);
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("a.txt", o).unwrap();
        z.write_all(b"nested text").unwrap();
        z.finish().unwrap();
    }
    seeds.push((".zip", zip_buf.into_inner()));

    seeds
}

#[test]
fn fuzz_2500_random_and_mutated_inputs_never_panic() {
    let md = MarkItDown::with_options(ConvertOptions {
        archive_limits: ArchiveLimits {
            max_entry_bytes: 2 * 1024 * 1024,
            max_total_bytes: 4 * 1024 * 1024,
            max_entries: 64,
            max_depth: 3,
            ..Default::default()
        },
        ..Default::default()
    });

    let exts: &[Option<&str>] = &[
        None,
        Some(".docx"),
        Some(".xlsx"),
        Some(".xls"),
        Some(".pptx"),
        Some(".pdf"),
        Some(".epub"),
        Some(".msg"),
        Some(".html"),
        Some(".xml"),
        Some(".rss"),
        Some(".csv"),
        Some(".ipynb"),
        Some(".json"),
        Some(".zip"),
        Some(".txt"),
    ];
    let headers: &[&[u8]] = &[
        b"",
        b"PK\x03\x04",
        b"%PDF-1.7\n",
        b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1",
        b"\xef\xbb\xbf",
        b"\xff\xfe",
        b"\xfe\xff",
        b"<?xml version=\"1.0\"?>",
        b"<!DOCTYPE html>",
        b"{\"cells\":",
    ];

    let mut rng = Rng(0xDEAD_BEEF_CAFE_BABE);
    let t0 = Instant::now();

    // 1. 1,500 structured-header + pure random byte streams across all extensions
    for i in 0..1500 {
        let hdr = headers[rng.usize(headers.len())];
        let body_len = rng.usize(384);
        let mut payload = Vec::with_capacity(hdr.len() + body_len);
        payload.extend_from_slice(hdr);
        payload.extend_from_slice(&rng.bytes(body_len));
        let ext = exts[i % exts.len()].map(str::to_string);
        let _ = md.convert_bytes(
            &payload,
            StreamInfo {
                extension: ext,
                ..Default::default()
            },
        );
    }

    // 2. 1,000 targeted bit-flip / splice / truncation mutations of real format seeds
    let seeds = build_seed_corpus();
    for i in 0..1000 {
        let (ext, base) = &seeds[i % seeds.len()];
        let mutated = mutate_bytes(base, &mut rng);
        let hint = if i % 4 == 0 {
            None
        } else {
            Some((*ext).to_string())
        };
        let _ = md.convert_bytes(
            &mutated,
            StreamInfo {
                extension: hint,
                ..Default::default()
            },
        );
    }

    // 3. 100 fuzzed data:/file: URIs
    let uri_prefixes = [
        "data:text/html;base64,",
        "data:text/plain;charset=utf-8,",
        "data:,",
        "data:;base64,!!!NOT_BASE64!!!",
        "file:///nonexistent/%ZZ/%2e%2e/foo",
    ];
    for i in 0..100 {
        let pref = uri_prefixes[i % uri_prefixes.len()];
        let tail_len = rng.usize(48);
        let tail: String = rng
            .bytes(tail_len)
            .into_iter()
            .map(|b| (0x20 + (b % 95)) as char)
            .collect();
        let uri = format!("{pref}{tail}");
        let _ = md.convert_uri(&uri, None);
    }

    assert!(
        t0.elapsed().as_secs() < 30,
        "Fuzz suite took unexpectedly long: {:?}",
        t0.elapsed()
    );
}

#[test]
fn adversarial_deep_html_and_deep_zip_recursion_never_overflow_stack() {
    let md = MarkItDown::new();

    // 1. 20,000 nested <div> tags — must NOT stack-overflow thanks to MAX_DOM_DEPTH
    let mut deep_html = String::with_capacity(20_000 * 11 + 64);
    for _ in 0..20_000 {
        deep_html.push_str("<div>");
    }
    deep_html.push_str("<h1>Deep</h1>");
    for _ in 0..20_000 {
        deep_html.push_str("</div>");
    }
    let res = md.convert_bytes(
        deep_html.as_bytes(),
        StreamInfo {
            extension: Some(".html".into()),
            ..Default::default()
        },
    );
    assert!(
        res.is_ok(),
        "deep HTML should succeed without stack overflow"
    );

    // 2. 15-level nested ZIP-in-ZIP — must hit ArchiveLimits::max_depth cleanly
    let mut cur = b"leaf content".to_vec();
    for lvl in 0..15 {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let name = if lvl == 0 { "leaf.txt" } else { "inner.zip" };
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&cur).unwrap();
            z.finish().unwrap();
        }
        cur = buf.into_inner();
    }
    let res = md.convert_bytes(
        &cur,
        StreamInfo {
            extension: Some(".zip".into()),
            ..Default::default()
        },
    );
    assert!(
        res.is_ok(),
        "nested ZIP should terminate cleanly at max_depth"
    );
}
