// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The review check of CLK-AREQ9 (`specs/Clickable-Identifiers.md` §
//! "Where the one filter sits"): identifiers are recognized in one place, the
//! recorder's annotation stage, and no viewer or relay contains identifier
//! detection of its own.
//!
//! A source scan, because the property is about where code is, not what it
//! does at run time. What it checks:
//!
//! 1. **One recognition point.** The registry's recognition entry points
//!    (`annotate_line*`, the candidate scanner, `Registry::resolve`) are
//!    called in the workspace's Rust sources only by
//!    `crates/ah-recorder/src/annotation_stage.rs` (and inside
//!    `crates/ah-identifiers`, which defines them). The resolver and byte
//!    scanner the stage replaced (`LinkResolver`, `TerminalLinkScanner`,
//!    `scan_path_tokens`, `resolve_activity_text`) exist nowhere.
//! 2. **ah serve (`crates/ah-rest-server/src`) recognizes nothing.** It does
//!    not use the identifier crate or invoke the stage, so the recorder
//!    connection (`handle_recorder_connection`) only relays the stage's
//!    batches. Two exemptions, both listed in [`REST_SERVER_STAGE_HOSTS`]:
//!    the mock executor endpoint of the WebUI's mock server, which stands in
//!    for the recorder, and the in-crate test modules, which produce the
//!    recorder's batches to feed the relay.
//!    `resolve_path_token`, the single-token lookup behind `POST
//!    /api/v1/sessions/{id}/resolve-path` (§ "Transport"), scans no text and
//!    is allowed.
//! 3. **ah-tui's viewers recognize nothing.** Only the recorder that ah-tui
//!    builds (`src/record.rs`, `ah agent record`) and the recorder stand-in
//!    of the TUI click-to-open E2E (`src/bin/click_to_open_harness.rs`) call
//!    the stage, and so does the test module of that recorder
//!    (`src/record/native_event_annotation_tests.rs`); no ah-tui source uses
//!    the identifier crate.
//! 4. **The WebUI.** No WebUI source scans text with an identifier-shaped
//!    regular expression (a global regex holding a URL scheme, hex digits, a
//!    file extension, a path run or a requirement id), except the terminal
//!    panel's own recognition, which still exists: the four files of
//!    [`WEBUI_TERMINAL_RECOGNITION`] are the ones the plan's milestone CLK7
//!    deletes or reduces (`test_webui_has_no_token_matchers` checks that),
//!    when the panel takes its links from the stage's spans. They are exempt
//!    here by name, and only while they exist: the check fails when one is
//!    gone and still listed, and at least one of them must still be seen
//!    matching, so the regex reader is shown to find what it looks for. The
//!    activity timeline, the file opener and every other WebUI source are
//!    checked.
//!
//! Its falsifying mutation: a resolver reintroduced in
//! `handle_recorder_connection` (constructing a stage, or calling the
//! identifier crate) fails check 1 or 2.

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under `dir` with one of `extensions`, skipping dependency and
/// build trees.
fn sources(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !matches!(name.as_str(), "node_modules" | "target" | "dist" | ".git") {
                    stack.push(path);
                }
            } else if extensions.iter().any(|ext| name.ends_with(ext)) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn rel(path: &Path) -> String {
    path.strip_prefix(repo_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The code of a Rust source with `//` comments removed, so a doc comment
/// that names a function is not a call of it.
fn rust_code(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .map(|line| match line.find("//") {
            // Keep `://` inside string literals (URLs).
            Some(at) if !line[..at].ends_with(':') => &line[..at],
            _ => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Calls of the registry's recognition entry points.
const RECOGNITION_ENTRY_POINTS: &[&str] = &[
    "annotate_line(",
    "annotate_line_with_misses(",
    "for_each_candidate(",
    "token::candidates(",
    ".resolve(&candidate",
];

/// The resolver and byte-stream scanner the stage replaced.
const RETIRED_RECOGNIZERS: &[&str] = &[
    "LinkResolver",
    "TerminalLinkScanner",
    "scan_path_tokens",
    "resolve_activity_text",
    "resolve_terminal_line",
    "link_resolver::",
];

/// Uses of the identifier crate (its registry, scanner and sources).
const IDENTIFIER_CRATE: &[&str] = &["ah_identifiers"];

/// Invocations of the annotation stage.
const STAGE_INVOCATIONS: &[&str] = &[
    "AnnotationStage",
    "SharedAnnotationStage",
    "StageConfig",
    "shared_stage_for_workspace",
    "annotation_stage::",
];

/// The files of `crates/ah-rest-server/src` allowed to invoke the stage, and
/// why.
const REST_SERVER_STAGE_HOSTS: &[(&str, &str)] = &[(
    "crates/ah-rest-server/src/mock_control.rs",
    "the mock server's `/__mock__/emit-link-spans` stands in for the recorder",
)];

/// The files of `crates/ah-tui/src` allowed to invoke the stage, and why.
const TUI_STAGE_HOSTS: &[(&str, &str)] = &[
    (
        "crates/ah-tui/src/record.rs",
        "the recorder (`ah agent record`)",
    ),
    (
        "crates/ah-tui/src/bin/click_to_open_harness.rs",
        "the recorder stand-in of the click-to-open E2E",
    ),
    (
        "crates/ah-tui/src/record/native_event_annotation_tests.rs",
        "the tests of the recorder's native-event annotation, which build the \
         stage the recorder (`record.rs`) hosts",
    ),
];

/// The WebUI terminal panel's own recognition, which milestone CLK7 of
/// `milestones/2026-11-16-Clickable-Identifiers.milestones.org` deletes or
/// reduces to rendering the stage's spans.
const WEBUI_TERMINAL_RECOGNITION: &[&str] = &[
    "webui/app/src/lib/terminal-smart-links.ts",
    "webui/shared/src/lib/session-link-directory.ts",
    "webui/shared/src/lib/terminal-buffer-text.ts",
    "webui/shared/src/lib/terminal-link-tokens.ts",
];

/// Occurrences of any of `needles` in `code`, as `needle` strings.
fn found<'a>(code: &str, needles: &[&'a str]) -> Vec<&'a str> {
    needles.iter().copied().filter(|needle| code.contains(needle)).collect()
}

#[test]
fn test_no_identifier_detection_outside_the_annotation_stage() {
    let root = repo_root();
    let mut violations: Vec<String> = Vec::new();

    // 1. One recognition point among all Rust sources.
    for path in sources(&root.join("crates"), &[".rs"]) {
        let name = rel(&path);
        if name.starts_with("crates/ah-identifiers/")
            || name == "crates/ah-recorder/tests/single_recognition_point.rs"
        {
            continue;
        }
        let code = rust_code(&path);
        let is_stage = name == "crates/ah-recorder/src/annotation_stage.rs";
        // Benchmarks measure the routine; they recognize nothing in a session.
        let is_bench = name.contains("/benches/");
        if !is_stage && !is_bench {
            for hit in found(&code, RECOGNITION_ENTRY_POINTS) {
                violations.push(format!("{name}: calls the recognition entry point `{hit}`"));
            }
        }
        for hit in found(&code, RETIRED_RECOGNIZERS) {
            violations.push(format!("{name}: uses the retired recognizer `{hit}`"));
        }
    }

    // 2. ah serve relays and recognizes nothing.
    for path in sources(&root.join("crates/ah-rest-server/src"), &[".rs"]) {
        let name = rel(&path);
        let code = rust_code(&path);
        for hit in found(&code, IDENTIFIER_CRATE) {
            violations.push(format!("{name}: uses the identifier crate (`{hit}`)"));
        }
        let host = REST_SERVER_STAGE_HOSTS.iter().any(|(file, _)| *file == name);
        let test_module = name.contains("/tests/") || name.ends_with("/tests.rs");
        if !host && !test_module {
            for hit in found(&code, STAGE_INVOCATIONS) {
                violations.push(format!("{name}: invokes the annotation stage (`{hit}`)"));
            }
        }
    }

    // 3. ah-tui: only the recorder runs the stage.
    for path in sources(&root.join("crates/ah-tui/src"), &[".rs"]) {
        let name = rel(&path);
        let code = rust_code(&path);
        for hit in found(&code, IDENTIFIER_CRATE) {
            violations.push(format!("{name}: uses the identifier crate (`{hit}`)"));
        }
        if !TUI_STAGE_HOSTS.iter().any(|(file, _)| *file == name) {
            for hit in found(&code, STAGE_INVOCATIONS) {
                violations.push(format!("{name}: invokes the annotation stage (`{hit}`)"));
            }
        }
    }

    // 4. The WebUI: identifier-shaped scanning regexes only in the matchers
    //    CLK7 retires.
    let mut matchers_found = Vec::new();
    for dir in ["webui/app/src", "webui/shared/src"] {
        for path in sources(&root.join(dir), &[".ts", ".tsx"]) {
            let name = rel(&path);
            if is_webui_test_or_fixture(&name) {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let scanning = identifier_scanning_regexes(&text);
            if scanning.is_empty() {
                continue;
            }
            if WEBUI_TERMINAL_RECOGNITION.contains(&name.as_str()) {
                matchers_found.push(name);
            } else {
                violations.push(format!(
                    "{name}: scans text with identifier-shaped regexes {scanning:?}"
                ));
            }
        }
    }
    for listed in WEBUI_TERMINAL_RECOGNITION {
        if !root.join(listed).is_file() {
            violations.push(format!(
                "{listed}: exempt as terminal-panel recognition CLK7 retires, but it is gone; \
                 remove it from WEBUI_TERMINAL_RECOGNITION"
            ));
        }
    }
    if matchers_found.is_empty()
        && WEBUI_TERMINAL_RECOGNITION.iter().any(|f| root.join(f).is_file())
    {
        violations.push(
            "the terminal panel's matchers exist but the regex reader found none of them: \
             the WebUI check is not seeing regexes"
                .to_string(),
        );
    }

    // The scan saw the code it is about (a vacuous pass on an empty tree is
    // not a pass).
    let stage = rust_code(&root.join("crates/ah-recorder/src/annotation_stage.rs"));
    assert!(
        stage.contains("annotate_line_with_misses("),
        "the stage itself calls the recognition routine"
    );
    let seam = rust_code(&root.join("crates/ah-rest-server/src/executor.rs"));
    assert!(
        seam.contains("async fn handle_recorder_connection("),
        "the recorder connection of ah serve is scanned"
    );

    assert!(
        violations.is_empty(),
        "identifier detection outside the annotation stage:\n  {}",
        violations.join("\n  ")
    );
}

fn is_webui_test_or_fixture(name: &str) -> bool {
    name.contains("/__tests__/")
        || name.contains("/__fixtures__/")
        || name.contains("/stories/")
        || name.contains(".test.")
        || name.contains(".stories.")
        || name.ends_with(".d.ts")
}

/// The regular-expression literals of a TypeScript source that scan text for
/// identifiers: global (`g`) regexes, which find every occurrence in a text
/// rather than validate one value, whose pattern holds a URL scheme, hex
/// digits, a file extension, a path run (a character class with `/`) or a
/// requirement id. A shape inside a negative lookaround (`(?!...)`,
/// `(?<!...)`) is one the regex refuses to match, not one it scans for, so
/// those groups are read as absent.
fn identifier_scanning_regexes(text: &str) -> Vec<String> {
    const SHAPES: &[&str] = &[
        "https?",
        "0-9A-Fa-f",
        "0-9a-f",
        "A-Fa-f",
        "a-fA-F",
        "\\.[a-z",
        "\\.([a-z",
        "\\.[A-Za-z",
        "AREQ",
    ];
    let mut out = Vec::new();
    for literal in regex_literals(text) {
        let Some(close) = literal.rfind('/') else {
            continue;
        };
        let (pattern, flags) = literal.split_at(close);
        if !flags.contains('g') {
            continue;
        }
        let pattern = without_negative_lookarounds(pattern);
        let pattern = pattern.as_str();
        let path_run =
            char_classes(pattern).any(|class| class.contains('/') && class.contains("A-Z"));
        if path_run || SHAPES.iter().any(|shape| pattern.contains(shape)) {
            out.push(literal.chars().take(60).collect());
        }
    }
    out
}

/// `pattern` with its negative lookaround groups (`(?!...)`, `(?<!...)`)
/// removed, nested groups, escapes and character classes included.
fn without_negative_lookarounds(pattern: &str) -> String {
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &pattern[i..];
        if rest.starts_with("(?!") || rest.starts_with("(?<!") {
            // Skip to the parenthesis that closes this group.
            let mut depth = 0usize;
            let mut in_class = false;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 1,
                    b'[' if !in_class => in_class = true,
                    b']' if in_class => in_class = false,
                    b'(' if !in_class => depth += 1,
                    b')' if !in_class => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        // Copy one token: a whole character class (so a `(?!` written inside
        // `[...]`, which is literal characters there, never starts a skipped
        // group and hides what follows it), an escape pair, or one character.
        let len = match bytes[i] {
            b'\\' => 2,
            b'[' => {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] != b']' {
                    j += if bytes[j] == b'\\' { 2 } else { 1 };
                }
                (j + 1).min(bytes.len()) - i
            }
            _ => 1,
        };
        let end = (i + len).min(bytes.len());
        // Patterns are ASCII where they matter; keep any multi-byte character whole.
        let end = (end..=pattern.len())
            .find(|&e| pattern.is_char_boundary(e))
            .unwrap_or(pattern.len());
        out.push_str(&pattern[i..end]);
        i = end;
    }
    out
}

/// The `[...]` classes of a regex pattern.
fn char_classes(pattern: &str) -> impl Iterator<Item = &str> {
    let bytes = pattern.as_bytes();
    let mut classes = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                classes.push(&pattern[start..i.min(bytes.len())]);
                i += 1;
            }
            _ => i += 1,
        }
    }
    classes.into_iter()
}

/// Regular-expression literals of a TypeScript source: `/.../flags` where a
/// regex can start (after `=`, `(`, `,`, `:`, `!`, `&`, `|`, `?`, `;`, `{`,
/// `}`, `[` or `return`), not a comment or a division.
fn regex_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('*') || trimmed.starts_with("/*") {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        let mut prev_significant: Option<char> = None;
        let mut prev_word = String::new();
        while i < chars.len() {
            let c = chars[i];
            if c == '"' || c == '\'' || c == '`' {
                // Skip a string literal.
                let quote = c;
                i += 1;
                while i < chars.len() && chars[i] != quote {
                    i += if chars[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
                prev_significant = Some(quote);
                prev_word.clear();
                continue;
            }
            if c == '/' && chars.get(i + 1) == Some(&'/') {
                break;
            }
            let can_start = match prev_significant {
                None => true,
                Some(p) => "=(,:!&|?;{}[".contains(p) || prev_word == "return",
            };
            if c == '/' && can_start && chars.get(i + 1) != Some(&'*') {
                let start = i;
                i += 1;
                let mut in_class = false;
                while i < chars.len() {
                    match chars[i] {
                        '\\' => i += 1,
                        '[' => in_class = true,
                        ']' => in_class = false,
                        '/' if !in_class => break,
                        _ => {}
                    }
                    i += 1;
                }
                if i >= chars.len() {
                    break;
                }
                i += 1;
                while i < chars.len() && chars[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push(chars[start..i].iter().collect());
                prev_significant = Some('/');
                prev_word.clear();
                continue;
            }
            if c.is_alphanumeric() || c == '_' || c == '$' {
                prev_word.push(c);
                prev_significant = Some(c);
            } else if !c.is_whitespace() {
                prev_word.clear();
                prev_significant = Some(c);
            } else if !prev_word.is_empty() {
                // A word ended; keep it for the `return` check.
            }
            i += 1;
        }
    }
    out
}

#[test]
fn the_regex_literal_reader_finds_scanning_regexes_only() {
    let source = r#"
const URL_RE = /(?<![A-Za-z0-9_])https?:\/\/[A-Za-z0-9\-._~:/?#[\]@!$&()*+,;=%]+/g;
const PATH_RUN_RE = /[A-Za-z0-9_.~/+@%-]+/g;
const VALIDATE = /^https?:\/\/[^\s]*$/i;
const HALF = a / b / c;
// const COMMENTED = /0-9a-f/g;
const PLACEHOLDER = /\$\{options\.([A-Za-z0-9_.-]+)\}/g;
const RELATIVE_MD_LINK = /(?<!!)\[([^\]]+)\]\((?!https?:|mailto:|#)[^)\s]+\)/g;
const GUARDED_URL = /(?!mailto:)https?:\/\/\S+/g;
const CLASS_LOOKALIKE = /[(?!]0-9a-f)/g;
"#;
    let found = identifier_scanning_regexes(source);
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(found[0].contains("https?"));
    assert!(found[1].starts_with("/[A-Za-z0-9_.~/"));
    // A shape outside the negative lookaround is still scanned for.
    assert!(found[2].starts_with("/(?!mailto:)https?"), "{found:?}");
    // `(?!` inside a character class is literal text, not a lookaround, so
    // it hides nothing after it.
    assert!(found[3].starts_with("/[(?!]0-9a-f"), "{found:?}");
}
