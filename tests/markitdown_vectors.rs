use markitdown_nano::{ConvertOptions, MarkItDown, StreamInfo};
use std::path::PathBuf;

fn fixtures_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("MARKITDOWN_TEST_FILES") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    let sibling = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../markitdown/packages/markitdown/tests/test_files");
    if sibling.is_dir() {
        return Some(sibling);
    }
    None
}

fn fixture(name: &str) -> Option<PathBuf> {
    Some(fixtures_root()?.join(name))
}

fn check_vector(
    filename: &str,
    url: Option<&str>,
    keep_data_uris: bool,
    must_include: &[&str],
    must_not_include: &[&str],
) {
    let Some(path) = fixture(filename) else {
        eprintln!("Skipping {filename}: set MARKITDOWN_TEST_FILES to upstream tests/test_files");
        return;
    };
    let md = MarkItDown::with_options(ConvertOptions {
        keep_data_uris,
        ..Default::default()
    });
    let info = StreamInfo {
        url: url.map(str::to_string),
        ..Default::default()
    };
    let res = md
        .convert_path(path, Some(info))
        .unwrap_or_else(|e| panic!("Failed converting {filename}: {e}"));

    for needle in must_include {
        assert!(
            res.markdown.contains(needle),
            "[{filename}] missing expected substring:\n  {needle:?}\n--- actual output (first 1500 chars) ---\n{}",
            &res.markdown[..res.markdown.len().min(1500)]
        );
    }
    for forbidden in must_not_include {
        assert!(
            !res.markdown.contains(forbidden),
            "[{filename}] unexpectedly contained forbidden substring: {forbidden:?}"
        );
    }
}

#[test]
fn vector_docx() {
    check_vector(
        "test.docx",
        None,
        false,
        &[
            "314b0a30-5b04-470b-b9f7-eed2c2bec74a",
            "49e168b7-d2ae-407f-a055-2167576f39a1",
            "## d666f1f7-46cb-42bd-9a39-9a39cf2a509f",
            "# Abstract",
            "# Introduction",
            "AutoGen: Enabling Next-Gen LLM Applications via Multi-Agent Conversation",
            "data:image/png;base64...",
        ],
        &["data:image/png;base64,iVBORw0KGgoAAAANSU"],
    );
}

#[test]
fn vector_docx_keep_data_uris() {
    check_vector(
        "test.docx",
        None,
        true,
        &[
            "314b0a30-5b04-470b-b9f7-eed2c2bec74a",
            "# Abstract",
            "data:image/png;base64,iVBORw0KGgoAAAANSU",
        ],
        &["data:image/png;base64..."],
    );
}

#[test]
fn vector_xlsx_and_xls() {
    for f in ["test.xlsx", "test.xls"] {
        check_vector(
            f,
            None,
            false,
            &[
                "## 09060124-b5e7-4717-9d07-3c046eb",
                "6ff4173b-42a5-4784-9b19-f49caff4d93d",
                "affc7dad-52dc-4b98-9b5d-51e65d8a8ad0",
            ],
            &[],
        );
    }
}

#[test]
fn vector_pptx_all_cases() {
    check_vector(
        "test.pptx",
        None,
        false,
        &[
            "2cdda5c8-e50e-4db4-b5f0-9722a649f455",
            "04191ea8-5c73-4215-a1d3-1cfb43aaaf12",
            "44bf7d06-5e7a-4a40-a2e1-a2e42ef28c8a",
            "1b92870d-e3b5-4e65-8153-919f4ff45592",
            "AutoGen: Enabling Next-Gen LLM Applications via Multi-Agent Conversation",
            "a3f6004b-6f4f-4ea8-bee3-3741f4dc385f",
            "2003",
            "![This phrase of the caption is Human-written.](Picture4.jpg)",
        ],
        &["data:image/jpeg;base64,/9j/4AAQSkZJRgABAQE"],
    );
    check_vector(
        "test.pptx",
        None,
        true,
        &[
            "a3f6004b-6f4f-4ea8-bee3-3741f4dc385f",
            "2003",
            "![This phrase of the caption is Human-written.]",
            "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQE",
        ],
        &["![This phrase of the caption is Human-written.](Picture4.jpg)"],
    );
    check_vector(
        "pptx_empty_title_run.pptx",
        None,
        false,
        &[
            "AutoGen: Enabling Next-Gen LLM Applications",
            "Text after empty shape",
            "Preserved body text",
            "### Notes:\nPreserved speaker notes",
        ],
        &["Preserved slide title", "None"],
    );
    check_vector(
        "pptx_empty_body_run.pptx",
        None,
        false,
        &[
            "AutoGen: Enabling Next-Gen LLM Applications",
            "Text after empty shape",
            "# Preserved slide title",
            "### Notes:\nPreserved speaker notes",
        ],
        &["Preserved body text", "None"],
    );
    check_vector(
        "pptx_notes_empty_run.pptx",
        None,
        false,
        &[
            "AutoGen: Enabling Next-Gen LLM Applications",
            "Text after empty shape",
            "# Preserved slide title",
            "Preserved body text",
        ],
        &["Preserved speaker notes", "None"],
    );
    check_vector(
        "pptx_notes_missing_body_frame.pptx",
        None,
        false,
        &[
            "AutoGen: Enabling Next-Gen LLM Applications",
            "Text after empty shape",
            "# Preserved slide title",
            "Preserved body text",
        ],
        &["Preserved speaker notes", "None"],
    );
}

#[test]
fn vector_outlook_msg() {
    check_vector(
        "test_outlook_msg.msg",
        None,
        false,
        &[
            "# Email Message",
            "**From:** test.sender@example.com",
            "**To:** test.recipient@example.com",
            "**Subject:** Test Email Message",
            "## Content",
            "This is the body of the test email message",
        ],
        &[],
    );
}

#[test]
fn vector_pdf() {
    check_vector(
        "test.pdf",
        None,
        false,
        &["While there is contemporaneous exploration of multi-agent approaches"],
        &[],
    );
    check_vector(
        "pdf_cleanup_plain.pdf",
        None,
        false,
        &["While there is contemporaneous exploration of multi-agent approaches"],
        &["ZAVA AUTO REPAIR"],
    );
    check_vector(
        "pdf_cleanup_form.pdf",
        None,
        false,
        &["ZAVA AUTO REPAIR", "Gabriel Diaz", "5,738"],
        &["While there is contemporaneous exploration"],
    );
    check_vector(
        "pdf_cleanup_mixed.pdf",
        None,
        false,
        &[
            "ZAVA AUTO REPAIR",
            "Gabriel Diaz",
            "5,738",
            "While there is contemporaneous exploration of multi-agent approaches",
        ],
        &[],
    );
}

#[test]
fn vector_html_wikipedia_bing() {
    check_vector(
        "test_blog.html",
        Some("https://microsoft.github.io/autogen/blog/2023/04/21/LLM-tuning-math"),
        false,
        &[
            "Large language models (LLMs) are powerful tools that can generate natural language texts for various applications, such as chatbots, summarization, translation, and more. GPT-4 is currently the state of the art LLM in the world. Is model selection irrelevant? What about inference parameters?",
            "an example where high cost can easily prevent a generic complex",
        ],
        &[],
    );
    check_vector(
        "test_wikipedia.html",
        Some("https://en.wikipedia.org/wiki/Microsoft"),
        false,
        &[
            "Microsoft entered the operating system (OS) business in 1980 with its own version of [Unix]",
            "Microsoft was founded by [Bill Gates](/wiki/Bill_Gates \"Bill Gates\")",
        ],
        &[
            "You are encouraged to create an account and log in",
            "154 languages",
            "move to sidebar",
        ],
    );
    check_vector(
        "test_serp.html",
        Some("https://www.bing.com/search?q=microsoft+wikipedia"),
        false,
        &[
            "](https://en.wikipedia.org/wiki/Microsoft",
            "Microsoft Corporation is **an American multinational corporation and technology company headquartered** in Redmond",
            "1995–2007: Foray into the Web, Windows 95, Windows XP, and Xbox",
        ],
        &[
            "https://www.bing.com/ck/a?!&&p=",
            "data:image/svg+xml,%3Csvg%20width%3D",
        ],
    );
}

#[test]
fn vector_csv_json_rss_ipynb() {
    check_vector(
        "test_mskanji.csv",
        None,
        false,
        &[
            "| 名前 | 年齢 | 住所 |",
            "| --- | --- | --- |",
            "| 佐藤太郎 | 30 | 東京 |",
            "| 三木英子 | 25 | 大阪 |",
            "| 髙橋淳 | 35 | 名古屋 |",
        ],
        &[],
    );
    check_vector(
        "test.json",
        None,
        false,
        &[
            "5b64c88c-b3c3-4510-bcb8-da0b200602d8",
            "9700dc99-6685-40b4-9a3a-5e406dcb37f3",
        ],
        &[],
    );
    check_vector(
        "json_late_non_ascii.json",
        None,
        false,
        &[
            "5b64c88c-b3c3-4510-bcb8-da0b200602d8",
            "9700dc99-6685-40b4-9a3a-5e406dcb37f3",
            "\"notes\": \"Late Unicode: café, 日本語, 😀\"",
        ],
        &["\u{FFFD}", "cafÃ©"],
    );
    check_vector(
        "test_rss.xml",
        None,
        false,
        &[
            "# The Official Microsoft Blog",
            "## Ignite 2024: Why nearly 70% of the Fortune 500 now use Microsoft 365 Copilot",
            "In the case of AI, it is absolutely true that the industry is moving incredibly fast",
        ],
        &["<rss", "<feed"],
    );
    check_vector(
        "test_notebook.ipynb",
        None,
        false,
        &[
            "# Test Notebook",
            "```python",
            "print(\"markitdown\")",
            "```",
            "## Code Cell Below",
        ],
        &["nbformat", "nbformat_minor"],
    );
}

#[test]
fn vector_zip_and_epub() {
    check_vector(
        "test_files.zip",
        None,
        false,
        &[
            "314b0a30-5b04-470b-b9f7-eed2c2bec74a",
            "# Abstract",
            "2cdda5c8-e50e-4db4-b5f0-9722a649f455",
            "## 09060124-b5e7-4717-9d07-3c046eb",
            "Microsoft entered the operating system (OS) business in 1980 with its own version of [Unix]",
            "Microsoft was founded by [Bill Gates](/wiki/Bill_Gates \"Bill Gates\")",
        ],
        &[],
    );
    check_vector(
        "test.epub",
        None,
        false,
        &[
            "**Authors:** Test Author",
            "A test EPUB document for MarkItDown testing",
            "# Chapter 1: Test Content",
            "This is a **test** paragraph with some formatting",
            "* A bullet point",
            "* Another point",
            "# Chapter 2: More Content",
            "*different* style",
            "> This is a blockquote for testing",
        ],
        &[],
    );
}
