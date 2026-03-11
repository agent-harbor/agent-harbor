// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test files print diagnostics to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! Documentation link validation test.
//!
//! Reads `docs/starting-points.md` and verifies that every relative markdown
//! link (i.e. `[text](relative/path)`) points to a file that exists on disk.
//!
//! This is a pure filesystem test — no network access required.  HTTP/HTTPS
//! URLs and anchor-only links (`#section`) are skipped.
//!
//! ## Test inventory (1 test)
//!
//! 1. `verify_docs_links_valid` — all relative links in `docs/starting-points.md`
//!    resolve to existing files.

use std::path::{Path, PathBuf};

/// Return the workspace root directory (two levels up from `CARGO_MANIFEST_DIR`
/// which points to `crates/ah-cli`).
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // crates/
        .expect("CARGO_MANIFEST_DIR should have a parent (crates/)")
        .parent() // repo root
        .expect("crates/ should have a parent (workspace root)")
        .to_path_buf()
}

/// Extract all markdown links from `content` and return `(link_text, link_target)` pairs.
///
/// Matches the standard markdown inline link syntax: `[text](target)`.
/// Only the target portion is used for validation; the text is kept for
/// diagnostic messages.
///
/// This uses a simple state-machine parser rather than pulling in a regex
/// dependency.  The grammar for inline links is:
///
/// ```text
/// '[' <text> ']' '(' <target> ')'
/// ```
///
/// We ignore nested brackets (images, etc.) because we only care about the
/// target path inside the parentheses.
fn extract_markdown_links(content: &str) -> Vec<(String, String)> {
    let mut links = Vec::new();
    let chars: Vec<char> = content.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        // Look for '['
        if chars[i] == '[' {
            // Find the matching ']'
            let text_start = i + 1;
            let mut bracket_depth = 1;
            let mut j = text_start;
            while j < len && bracket_depth > 0 {
                if chars[j] == '[' {
                    bracket_depth += 1;
                } else if chars[j] == ']' {
                    bracket_depth -= 1;
                }
                j += 1;
            }

            if bracket_depth == 0 {
                let text_end = j - 1; // position of the closing ']'
                // Check if immediately followed by '('
                if j < len && chars[j] == '(' {
                    let target_start = j + 1;
                    // Find matching ')', handling potential nested parens in URLs
                    let mut paren_depth = 1;
                    let mut k = target_start;
                    while k < len && paren_depth > 0 {
                        if chars[k] == '(' {
                            paren_depth += 1;
                        } else if chars[k] == ')' {
                            paren_depth -= 1;
                        }
                        k += 1;
                    }

                    if paren_depth == 0 {
                        let target_end = k - 1;
                        let text: String = chars[text_start..text_end].iter().collect();
                        let target: String = chars[target_start..target_end].iter().collect();
                        links.push((text.trim().to_string(), target.trim().to_string()));
                        i = k;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    links
}

/// Returns `true` if the link target is an absolute URL (http/https) and
/// should be skipped for filesystem validation.
fn is_absolute_url(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// Returns `true` if the link target is an anchor-only link (e.g. `#section`).
fn is_anchor_only(target: &str) -> bool {
    target.starts_with('#')
}

/// Strip the `#fragment` portion from a link target, returning just the file path.
///
/// For example, `../foo/bar.md#section` becomes `../foo/bar.md`.
/// If there is no fragment, returns the original string.
fn strip_fragment(target: &str) -> &str {
    match target.find('#') {
        Some(pos) => &target[..pos],
        None => target,
    }
}

/// Verify that all relative markdown links in `docs/starting-points.md` point
/// to files that exist on disk.
///
/// The test:
/// 1. Reads the documentation file.
/// 2. Extracts all `[text](target)` links.
/// 3. Skips absolute URLs (`http://`, `https://`) and anchor-only links (`#...`).
/// 4. For each relative link, resolves it relative to the `docs/` directory
///    and checks that the target file exists.
/// 5. Collects all broken links and fails with a single diagnostic message
///    listing every broken link (rather than failing on the first one).
#[test]
fn verify_docs_links_valid() {
    let root = workspace_root();
    let docs_dir = root.join("docs");
    let doc_path = docs_dir.join("starting-points.md");

    assert!(
        doc_path.exists(),
        "Documentation file not found: {}",
        doc_path.display()
    );

    let content = std::fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("Failed to read {}: {}", doc_path.display(), e));

    let links = extract_markdown_links(&content);
    assert!(
        !links.is_empty(),
        "No markdown links found in {} — the parser may be broken or the file is empty",
        doc_path.display()
    );

    let mut broken: Vec<String> = Vec::new();
    let mut checked = 0;
    let mut skipped_urls = 0;
    let mut skipped_anchors = 0;

    for (text, target) in &links {
        if is_absolute_url(target) {
            skipped_urls += 1;
            continue;
        }
        if is_anchor_only(target) {
            skipped_anchors += 1;
            continue;
        }

        let file_path = strip_fragment(target);
        if file_path.is_empty() {
            // Edge case: link was `#anchor` but already handled above,
            // or link target is empty.  Skip.
            continue;
        }

        let resolved = docs_dir.join(Path::new(file_path));
        checked += 1;

        if !resolved.exists() {
            broken.push(format!(
                "  [{}]({}) -> {}",
                text,
                target,
                resolved.display()
            ));
        }
    }

    println!("Link validation summary for {}:", doc_path.display());
    println!("  Total links found: {}", links.len());
    println!("  Relative links checked: {checked}");
    println!("  Absolute URLs skipped: {skipped_urls}");
    println!("  Anchor-only links skipped: {skipped_anchors}");
    println!("  Broken links: {}", broken.len());

    if !broken.is_empty() {
        panic!(
            "Found {} broken relative link(s) in {}:\n{}",
            broken.len(),
            doc_path.display(),
            broken.join("\n")
        );
    }
}

// ---------------------------------------------------------------------------
// Unit tests for the helper functions
// ---------------------------------------------------------------------------

#[cfg(test)]
mod helper_tests {
    use super::*;

    #[test]
    fn test_extract_markdown_links_basic() {
        let md = "[foo](bar.md) and [baz](../qux.rs)";
        let links = extract_markdown_links(md);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0], ("foo".to_string(), "bar.md".to_string()));
        assert_eq!(links[1], ("baz".to_string(), "../qux.rs".to_string()));
    }

    #[test]
    fn test_extract_markdown_links_with_anchors() {
        let md = "[section](#anchor) and [file](path/to/file.md#heading)";
        let links = extract_markdown_links(md);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].1, "#anchor");
        assert_eq!(links[1].1, "path/to/file.md#heading");
    }

    #[test]
    fn test_extract_markdown_links_with_urls() {
        let md = "[example](https://example.com) and [local](./file.md)";
        let links = extract_markdown_links(md);
        assert_eq!(links.len(), 2);
        assert!(is_absolute_url(&links[0].1));
        assert!(!is_absolute_url(&links[1].1));
    }

    #[test]
    fn test_strip_fragment_with_anchor() {
        assert_eq!(strip_fragment("file.md#section"), "file.md");
    }

    #[test]
    fn test_strip_fragment_without_anchor() {
        assert_eq!(strip_fragment("file.md"), "file.md");
    }

    #[test]
    fn test_strip_fragment_anchor_only() {
        assert_eq!(strip_fragment("#section"), "");
    }

    #[test]
    fn test_is_anchor_only() {
        assert!(is_anchor_only("#section"));
        assert!(!is_anchor_only("file.md#section"));
        assert!(!is_anchor_only("https://example.com#anchor"));
    }

    #[test]
    fn test_is_absolute_url() {
        assert!(is_absolute_url("https://example.com"));
        assert!(is_absolute_url("http://example.com"));
        assert!(!is_absolute_url("../file.md"));
        assert!(!is_absolute_url("#anchor"));
    }

    #[test]
    fn test_extract_no_links() {
        let md = "This is plain text with no links.";
        let links = extract_markdown_links(md);
        assert!(links.is_empty());
    }

    #[test]
    fn test_extract_image_links() {
        // Images use ![alt](path) — our parser will extract them too, which is
        // fine because we still want to validate that image paths exist.
        let md = "![logo](../assets/logo.png)";
        let links = extract_markdown_links(md);
        // The parser sees [logo] inside the ![...] construct.  That is acceptable
        // since the target path is the same.
        assert!(!links.is_empty());
    }

    #[test]
    fn test_extract_code_block_links_are_included() {
        // Links inside code blocks will be extracted.  This is a known
        // limitation of the simple parser, but it is harmless for the
        // docs/starting-points.md file which does not contain relative links
        // inside code blocks.
        let md = "```\n[fake](fake.md)\n```";
        let links = extract_markdown_links(md);
        assert_eq!(links.len(), 1);
    }
}
