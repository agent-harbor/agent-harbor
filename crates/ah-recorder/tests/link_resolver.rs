// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 unit tests for the executor-side eager file-link resolver and the
//! terminal source-map scanner (`specs/Public/Click-To-Open-File.md`).

use ah_recorder::link_resolver::{LinkResolver, TerminalLinkScanner, WorkspaceIndex};
use ah_rest_api_contract::{LinkResolution, SPAN_ACTIVITY};
use std::collections::HashSet;

fn resolver(paths: &[&str], cwd: Option<&str>, modified: &[&str]) -> LinkResolver {
    let index = WorkspaceIndex::from_paths("/ws", paths.iter().copied());
    let modified: HashSet<String> = modified.iter().map(|s| s.to_string()).collect();
    LinkResolver::new(index, cwd.map(|s| s.to_string()), modified)
}

fn target_paths(targets: &[ah_rest_api_contract::LinkTarget]) -> Vec<String> {
    targets.iter().map(|t| t.path_str()).collect()
}

/// The eager filter resolves a cited partial-relative path (e.g. `src/foo.rs`)
/// by basename lookup then prefix filtering, excluding non-matching candidates.
#[test]
fn test_eager_resolve_relative_prefix_filter() {
    let r = resolver(
        &[
            "src/foo.rs",
            "other/foo.rs",
            "nested/src/foo.rs",
            "src/bar.rs",
        ],
        None,
        &[],
    );

    // Bare filename: all candidates sharing the basename.
    let bare = r.resolve("foo.rs");
    let bare_paths = target_paths(&bare);
    assert_eq!(bare_paths.len(), 3, "bare filename keeps all candidates");
    assert!(bare_paths.contains(&"other/foo.rs".to_string()));

    // Partial relative path: prefix filter keeps only candidates whose path
    // ends with the cited suffix, excluding `other/foo.rs`.
    let filtered = r.resolve("src/foo.rs");
    let filtered_paths = target_paths(&filtered);
    assert!(
        filtered_paths.contains(&"src/foo.rs".to_string()),
        "exact match retained: {filtered_paths:?}"
    );
    assert!(
        filtered_paths.contains(&"nested/src/foo.rs".to_string()),
        "suffix match retained: {filtered_paths:?}"
    );
    assert!(
        !filtered_paths.contains(&"other/foo.rs".to_string()),
        "prefix filter must exclude non-matching candidate: {filtered_paths:?}"
    );
}

/// A bare filename with multiple workspace matches emits a span carrying all
/// candidates ranked (cwd-first, session-modified, shortest path).
#[test]
fn test_eager_resolve_bare_filename_multi_target_span() {
    let r = resolver(
        &["foo.rs", "a/foo.rs", "z/deep/foo.rs"],
        Some("z"),
        &["a/foo.rs"],
    );

    let spans = r.resolve_activity_text("please check foo.rs for details");
    assert_eq!(spans.len(), 1, "one span for the bare filename token");
    let span = &spans[0];
    assert_eq!(span.kind, SPAN_ACTIVITY);
    assert_eq!(span.resolution(), LinkResolution::Ambiguous);

    let ranked = target_paths(&span.targets);
    assert_eq!(
        ranked,
        vec![
            "z/deep/foo.rs".to_string(), // under agent cwd `z` → first
            "a/foo.rs".to_string(),      // session-modified → next
            "foo.rs".to_string(),        // shortest / neither → last
        ],
        "candidates must be ranked cwd-first, then modified, then shortest"
    );

    // The span's char range points at the `foo.rs` token in the text.
    let text = "please check foo.rs for details";
    let slice: String = text
        .chars()
        .skip(span.start as usize)
        .take((span.end - span.start) as usize)
        .collect();
    assert_eq!(slice, "foo.rs");
}

/// When a terminal line is overwritten (`\r`), its link spans are re-emitted
/// against the new content anchored to the live line/anchor_byte.
#[test]
fn test_source_map_span_reemitted_on_line_overwrite() {
    let r = resolver(&["src/foo.rs", "lib/bar.rs"], None, &[]);
    let mut scanner = TerminalLinkScanner::new(r);

    // First the line cites src/foo.rs, then a carriage return overwrites it
    // with a citation of lib/bar.rs on the SAME live line.
    let emissions = scanner.push(b"edit src/foo.rs\rmove lib/bar.rs\n");

    assert_eq!(
        emissions.len(),
        2,
        "expected a pre-overwrite emission and a post-overwrite re-emission"
    );

    // First emission: the pre-\r content resolves to src/foo.rs.
    assert_eq!(emissions[0].line_index, 0);
    assert_eq!(emissions[0].anchor_byte, 0);
    assert_eq!(emissions[0].spans.len(), 1);
    assert_eq!(
        target_paths(&emissions[0].spans[0].targets),
        vec!["src/foo.rs"]
    );

    // Second emission: same live line, re-emitted against the overwritten
    // content resolving to lib/bar.rs.
    assert_eq!(
        emissions[1].line_index, 0,
        "re-emitted against the same live line"
    );
    assert_eq!(
        emissions[1].anchor_byte, 0,
        "anchored to the live line's byte"
    );
    assert_eq!(emissions[1].spans.len(), 1);
    assert_eq!(
        target_paths(&emissions[1].spans[0].targets),
        vec!["lib/bar.rs"]
    );
}

/// `:line:col` is parsed onto the span; URLs and flags produce no span.
#[test]
fn test_source_map_strips_line_col_and_rejects_non_paths() {
    let r = resolver(&["src/foo.rs"], None, &[]);

    let text = "open src/foo.rs:12:5 not https://example.com/x and --verbose or plainword";
    let spans = r.resolve_activity_text(text);

    assert_eq!(
        spans.len(),
        1,
        "only the real path token yields a span (URL/flag/word rejected): {spans:?}"
    );
    let span = &spans[0];
    assert_eq!(span.targets.len(), 1);
    let t = &span.targets[0];
    assert_eq!(t.path_str(), "src/foo.rs");
    assert_eq!(t.line_opt(), Some(12), ":line parsed onto the target");
    assert_eq!(t.col_opt(), Some(5), ":col parsed onto the target");

    // The span covers the whole `src/foo.rs:12:5` token.
    let slice: String = text
        .chars()
        .skip(span.start as usize)
        .take((span.end - span.start) as usize)
        .collect();
    assert_eq!(slice, "src/foo.rs:12:5");

    // Sanity: a URL alone and a flag alone resolve to nothing.
    assert!(r.resolve("https://example.com/x").is_empty());
    assert!(r.resolve("--verbose").is_empty());
    assert!(r.resolve("plainword").is_empty());
}
