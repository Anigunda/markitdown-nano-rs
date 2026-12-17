use std::io::{Cursor, Write};

use markitdown_nano::{ConvertOptions, MarkItDown, StreamInfo};

#[test]
fn self_contained_html_csv_json_ipynb_rss_and_data_uri() {
    let md = MarkItDown::new();

    // HTML
    let html = b"<html><head><title>Demo</title></head><body><h1>Hello</h1><p>World <b>bold</b></p></body></html>";
    let res = md
        .convert_bytes(
            html,
            StreamInfo {
                extension: Some(".html".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.title.as_deref(), Some("Demo"));
    assert!(res.markdown.contains("# Hello"));
    assert!(res.markdown.contains("**bold**"));

    // CSV
    let csv = b"name,score\nAlice,99\nBob,87\n";
    let res = md
        .convert_bytes(
            csv,
            StreamInfo {
                extension: Some(".csv".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(res.markdown.contains("| name | score |"));
    assert!(res.markdown.contains("| Alice | 99 |"));

    // IPYNB
    let ipynb = br##"{"cells":[{"cell_type":"markdown","source":["# Title"]},{"cell_type":"code","source":["print(42)"]}],"metadata":{"kernelspec":{"language":"python"}}}"##;
    let res = md
        .convert_bytes(
            ipynb,
            StreamInfo {
                extension: Some(".ipynb".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(res.markdown.contains("# Title"));
    assert!(res.markdown.contains("```python\nprint(42)\n```"));

    // RSS
    let rss = br#"<rss><channel><title>Feed</title><item><title>Post 1</title><description>Summary here</description></item></channel></rss>"#;
    let res = md
        .convert_bytes(
            rss,
            StreamInfo {
                extension: Some(".rss".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(res.markdown.contains("# Feed"));
    assert!(res.markdown.contains("## Post 1"));

    // data: URI
    let res = md
        .convert_uri("data:text/plain;base64,SGVsbG8gUnVzdCE=", None)
        .unwrap();
    assert_eq!(res.markdown.trim(), "Hello Rust!");
}

#[test]
fn self_contained_docx_alt_text_fallback_dedup_tabs_and_cube_root() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();

        z.start_file("word/_rels/document.xml.rels", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img1.png"/>
</Relationships>"#,
        )
        .unwrap();

        z.start_file("word/media/img1.png", opts).unwrap();
        z.write_all(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
            .unwrap();

        z.start_file("word/document.xml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <w:r><w:t>Ticket</w:t></w:r><w:r><w:tab/><w:t>#1001</w:t></w:r>
    </w:p>
    <w:p>
      <mc:AlternateContent>
        <mc:Choice><w:r><w:t>Unique Textbox</w:t></w:r></mc:Choice>
        <mc:Fallback><w:r><w:t>Unique Textbox</w:t></w:r></mc:Fallback>
      </mc:AlternateContent>
    </w:p>
    <w:p>
      <w:r><w:drawing><wp:docPr descr="Skyline photo"/><a:blip r:embed="rId1"/></w:drawing></w:r>
    </w:p>
    <w:p>
      <m:oMath><m:rad><m:deg><m:r><m:t>3</m:t></m:r></m:deg><m:e><m:r><m:t>x</m:t></m:r></m:e></m:rad></m:oMath>
    </w:p>
  </w:body>
</w:document>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let md = MarkItDown::with_options(ConvertOptions::default());
    let res = md
        .convert_bytes(
            &buf.into_inner(),
            StreamInfo {
                extension: Some(".docx".into()),
                ..Default::default()
            },
        )
        .unwrap();

    assert!(
        res.markdown.contains("Ticket #1001"),
        "got: {}",
        res.markdown
    );
    assert_eq!(
        res.markdown.matches("Unique Textbox").count(),
        1,
        "mc:Fallback duplicated text: {}",
        res.markdown
    );
    assert!(
        res.markdown
            .contains("![Skyline photo](data:image/png;base64...)"),
        "missing alt text: {}",
        res.markdown
    );
    assert!(
        res.markdown.contains("$\\sqrt[3]{x}$"),
        "missing cube root: {}",
        res.markdown
    );
}

#[test]
fn self_contained_docx_tracked_changes_and_field_hyperlink() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("word/document.xml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr><w:rPrChange><w:rPr><w:b/></w:rPr></w:rPrChange></w:rPr>
        <w:t>Keep </w:t>
      </w:r>
      <w:del><w:r><w:delText>DELETED_TEXT</w:delText></w:r></w:del>
      <w:ins><w:r><w:t>inserted</w:t></w:r></w:ins>
    </w:p>
    <w:p>
      <w:r><w:fldChar w:fldCharType="begin"/></w:r>
      <w:r><w:instrText> HYPERLINK "https://example.org/spec" </w:instrText></w:r>
      <w:r><w:fldChar w:fldCharType="separate"/></w:r>
      <w:r><w:t>Spec Link</w:t></w:r>
      <w:r><w:fldChar w:fldCharType="end"/></w:r>
    </w:p>
    <w:tbl><w:tr><w:tc><w:p><w:del><w:r><w:t>Ghost</w:t></w:r></w:del></w:p></w:tc></w:tr></w:tbl>
  </w:body>
</w:document>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let md = MarkItDown::with_options(ConvertOptions::default());
    let res = md
        .convert_bytes(
            &buf.into_inner(),
            StreamInfo {
                extension: Some(".docx".into()),
                ..Default::default()
            },
        )
        .unwrap();

    assert!(
        res.markdown.contains("Keep inserted"),
        "got: {}",
        res.markdown
    );
    assert!(
        !res.markdown.contains("**Keep"),
        "rPrChange leaked bold: {}",
        res.markdown
    );
    assert!(
        !res.markdown.contains("DELETED_TEXT"),
        "w:del leaked: {}",
        res.markdown
    );
    assert!(
        !res.markdown.contains("| --- |"),
        "empty ghost table emitted: {}",
        res.markdown
    );
    assert!(
        res.markdown
            .contains("[Spec Link](https://example.org/spec)"),
        "field hyperlink missing: {}",
        res.markdown
    );
}

#[test]
fn cli_single_file_and_parallel_directory_batch_mode() {
    let bin = env!("CARGO_BIN_EXE_markitdown");
    let root = std::env::temp_dir().join(format!("markitdown-cli-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let in_dir = root.join("in");
    let sub_dir = in_dir.join("nested");
    let out_dir = root.join("out");
    std::fs::create_dir_all(&sub_dir).unwrap();

    let f1 = in_dir.join("page.html");
    let f2 = sub_dir.join("data.csv");
    std::fs::write(&f1, "<h1>Single CLI</h1><p>Fast path.</p>").unwrap();
    std::fs::write(&f2, "k,v\nalpha,1\nbeta,2\n").unwrap();

    // 1. Single-file CLI mode
    let out = std::process::Command::new(bin).arg(&f1).output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("# Single CLI"), "got: {stdout}");

    // 2. Recursive directory parallel batch mode (-o <out_dir>)
    let out = std::process::Command::new(bin)
        .args([in_dir.to_str().unwrap(), "-o", out_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let m1 = std::fs::read_to_string(out_dir.join("page.md")).unwrap();
    let m2 = std::fs::read_to_string(out_dir.join("nested/data.md")).unwrap();
    assert!(m1.contains("# Single CLI"), "m1: {m1}");
    assert!(m2.contains("| alpha | 1 |"), "m2: {m2}");

    // 3. Multi-file stdout mode with explicit -j 2
    let out = std::process::Command::new(bin)
        .args([f1.to_str().unwrap(), f2.to_str().unwrap(), "-j", "2"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let combined = String::from_utf8_lossy(&out.stdout);
    assert!(
        combined.contains("<!-- File:"),
        "missing file marker: {combined}"
    );
    assert!(
        combined.contains("| beta | 2 |"),
        "missing csv output: {combined}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cli_mcp_stdio_server_handshake_and_tools() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let bin = env!("CARGO_BIN_EXE_markitdown");
    let root = std::env::temp_dir().join(format!("markitdown-mcp-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let sample = root.join("hello.html");
    std::fs::write(&sample, "<h1>MCP Native Rust</h1><p>Zero Python!</p>").unwrap();

    let mut child = Command::new(bin)
        .arg("--mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        let reqs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            serde_json::json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"convert_to_markdown","arguments":{"uri": sample.to_str().unwrap()}}
            }),
            serde_json::json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"convert_directory","arguments":{"path": root.to_str().unwrap()}}
            }),
        ];
        for r in reqs {
            writeln!(stdin, "{r}").unwrap();
        }
    }

    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4, "expected 4 JSON-RPC responses: {lines:?}");
    assert_eq!(
        lines[0]["result"]["serverInfo"]["name"],
        "markitdown-nano-rs"
    );
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 2);
    assert!(lines[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("# MCP Native Rust"));
    assert!(lines[3]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Zero Python!"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn zip_rejects_windows_backslash_traversal_and_drive_prefix() {
    let md = MarkItDown::new();
    for bad_name in [
        "..\\..\\windows\\evil.txt",
        "C:\\Windows\\win.ini",
        "../etc/passwd",
    ] {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file(bad_name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"payload").unwrap();
            z.finish().unwrap();
        }
        let err = md
            .convert_bytes(
                &buf.into_inner(),
                StreamInfo {
                    extension: Some(".zip".into()),
                    ..Default::default()
                },
            )
            .expect_err(&format!("should reject unsafe ZIP path: {bad_name}"));
        assert!(
            err.to_string().contains("Unsafe archive member path"),
            "unexpected error for {bad_name}: {err}"
        );
    }
}
