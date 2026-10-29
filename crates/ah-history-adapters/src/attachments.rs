// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The text of an attachment, for search and for the transcript.
//!
//! An adapter hands every attachment it can read to [`extract_text`], which
//! returns its text when the attachment is text: any `text/*` type, JSON,
//! XML, YAML, CSV, Markdown and source files, and HTML (converted to
//! Markdown). Binary formats (images, PDFs, office documents) keep their name
//! and type only; extracting them needs a parser this crate does not carry
//! (recorded as outstanding in the plan). The text is bounded
//! ([`MAX_ATTACHMENT_TEXT_CHARS`]), and bytes that are not valid UTF-8 are
//! decoded lossily, with NULs and other control characters removed.

use ah_domain_types::conversation::HistoryAttachment;

use crate::markdown::html_to_markdown;
use crate::model::bounded;

/// The most bytes of one attachment an adapter downloads to read its text.
pub const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
/// The most characters of one attachment's text kept.
pub const MAX_ATTACHMENT_TEXT_CHARS: usize = 64 * 1024;

/// File name extensions read as text whatever their media type says.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "yaml", "yml", "toml", "xml", "log", "ini",
    "cfg", "conf", "rs", "py", "js", "ts", "tsx", "jsx", "go", "java", "kt", "c", "h", "cpp",
    "hpp", "cs", "rb", "sh", "sql", "diff", "patch", "eml", "ics", "vcf", "srt", "html", "htm",
];

/// Whether an attachment named `name` with `media_type` is text.
pub fn is_text(name: &str, media_type: Option<&str>) -> bool {
    let media = media_type.unwrap_or_default().to_ascii_lowercase();
    let media = media.split(';').next().unwrap_or_default().trim();
    if media.starts_with("text/")
        || matches!(
            media,
            "application/json"
                | "application/xml"
                | "application/x-yaml"
                | "application/yaml"
                | "application/javascript"
                | "application/x-sh"
                | "application/sql"
                | "application/xhtml+xml"
                | "message/rfc822"
        )
        || media.ends_with("+json")
        || media.ends_with("+xml")
    {
        return true;
    }
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| TEXT_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// The text of an attachment's `bytes`, when it is text (see the module
/// documentation).
pub fn extract_text(name: &str, media_type: Option<&str>, bytes: &[u8]) -> Option<String> {
    if !is_text(name, media_type) || bytes.is_empty() {
        return None;
    }
    let bytes = &bytes[..bytes.len().min(MAX_ATTACHMENT_BYTES)];
    let decoded = String::from_utf8_lossy(bytes);
    let cleaned: String = decoded
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r'))
        .collect();
    let html = media_type.is_some_and(|m| m.to_ascii_lowercase().contains("html"))
        || name.to_ascii_lowercase().ends_with(".html")
        || name.to_ascii_lowercase().ends_with(".htm");
    let text = if html {
        html_to_markdown(&cleaned)
    } else {
        cleaned.replace("\r\n", "\n")
    };
    let text = text.trim();
    (!text.is_empty()).then(|| bounded(text, MAX_ATTACHMENT_TEXT_CHARS))
}

/// An attachment of the model.
pub fn attachment(
    name: &str,
    media_type: Option<&str>,
    url: Option<&str>,
    text: Option<String>,
) -> HistoryAttachment {
    HistoryAttachment {
        name: if name.trim().is_empty() {
            "attachment".to_string()
        } else {
            name.trim().to_string()
        },
        media_type: media_type.map(str::to_string),
        url: url.map(str::to_string),
        extracted_text: text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text attachments are read (HTML as Markdown), binaries are not,
    /// control characters go, and the text is bounded.
    #[test]
    fn attachment_text_is_extracted_from_text_only() {
        assert_eq!(
            extract_text("notes.txt", Some("text/plain"), b"line one\r\nline\0 two").as_deref(),
            Some("line one\nline two")
        );
        assert_eq!(
            extract_text(
                "data.bin",
                Some("application/json; charset=utf-8"),
                b"{\"k\":1}"
            )
            .as_deref(),
            Some("{\"k\":1}")
        );
        assert_eq!(
            extract_text("page.html", None, b"<p>Hello <b>you</b></p>").as_deref(),
            Some("Hello **you**")
        );
        assert_eq!(
            extract_text("photo.jpg", Some("image/jpeg"), &[0xff, 0xd8]),
            None
        );
        assert_eq!(
            extract_text("report.pdf", Some("application/pdf"), b"%PDF-1.7"),
            None
        );
        assert_eq!(extract_text("empty.txt", Some("text/plain"), b"  "), None);
        let long = "y".repeat(MAX_ATTACHMENT_TEXT_CHARS + 10);
        let text = extract_text("long.md", None, long.as_bytes()).expect("text");
        assert!(text.ends_with("[…]"));
        assert!(text.chars().count() < MAX_ATTACHMENT_TEXT_CHARS + 10);
    }
}
