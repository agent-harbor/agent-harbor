// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The file kind's resolution and the terminal source map, on the annotation
//! stage (`specs/Clickable-Identifiers.md` § "The annotation stage", file kind
//! resolution; § "Source-map format").
//!
//! These cases first tested the executor-side resolver and its byte-stream
//! scanner (`LinkResolver`, `TerminalLinkScanner`), which the stage replaced.
//! Each keeps its inputs and expected results and now drives the stage, the
//! one place that recognizes identifiers: the workspace is a real directory
//! the stage's file-index source walks, and the terminal case feeds a real
//! vt100 grid (`TerminalState`).
//!
//! No mocks.

use std::path::Path;
use std::time::{Duration, Instant};

use ah_recorder::{AnnotationStage, StageConfig, TerminalState};
use ah_rest_api_contract::{
    LinkResolution, LinkSpan, LinkTarget, SPAN_ACTIVITY, SPAN_TERMINAL, SessionEvent,
};

/// A stage over a real workspace holding `paths`, with the agent in `cwd` and
/// the session having modified `modified`.
fn stage(dir: &Path, paths: &[&str], cwd: Option<&str>, modified: &[&str]) -> AnnotationStage {
    for path in paths {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, b"x").unwrap();
    }
    let mut config = StageConfig::for_workspace(dir);
    config.cwd_rel = cwd.map(str::to_string);
    let mut stage = AnnotationStage::new(config).expect("walk the workspace");
    for path in modified {
        stage.mark_modified(path);
    }
    stage
}

/// The activity `LinkSpans` spans the stage writes after a thought citing
/// `text`.
fn activity_spans(stage: &mut AnnotationStage, text: &str) -> Vec<LinkSpan> {
    let thought = SessionEvent::thought(text.to_string(), None, 1_000);
    stage
        .annotate_event(&thought)
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::LinkSpans(batch) => {
                assert_eq!(batch.source, SPAN_ACTIVITY);
                Some(batch.spans)
            }
            _ => None,
        })
        .flatten()
        .collect()
}

/// The targets a token resolves to, as the stage ranks them.
fn resolve(stage: &mut AnnotationStage, token: &str) -> Vec<LinkTarget> {
    activity_spans(stage, token)
        .into_iter()
        .filter(|span| span.start == 0 && span.end as usize == token.chars().count())
        .flat_map(|span| span.targets)
        .collect()
}

fn target_paths(targets: &[LinkTarget]) -> Vec<String> {
    targets.iter().map(|t| t.path_str()).collect()
}

/// A cited partial-relative path (`src/foo.rs`) resolves to the files ending
/// in its components, excluding a file that shares only the basename.
#[test]
fn test_eager_resolve_relative_prefix_filter() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = stage(
        dir.path(),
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
    let bare = resolve(&mut r, "foo.rs");
    let bare_paths = target_paths(&bare);
    assert_eq!(bare_paths.len(), 3, "bare filename keeps all candidates");
    assert!(bare_paths.contains(&"other/foo.rs".to_string()));

    // Partial relative path: only candidates whose path ends with the cited
    // components, excluding `other/foo.rs`.
    let filtered = resolve(&mut r, "src/foo.rs");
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
    let dir = tempfile::tempdir().unwrap();
    let mut r = stage(
        dir.path(),
        &["foo.rs", "a/foo.rs", "z/deep/foo.rs"],
        Some("z"),
        &["a/foo.rs"],
    );

    let spans = activity_spans(&mut r, "please check foo.rs for details");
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

/// When a terminal line is overwritten (`\r`), its link spans are emitted
/// again against the new content, on the same live line.
///
/// The byte scanner this case first tested re-emitted at the `\r` inside one
/// chunk, marking text the screen never displayed. The stage reads the grid
/// after each run, so the overwrite comes in a later chunk here (more than a
/// coalescing interval apart), which is when a screen shows both contents in
/// turn; the expectations are unchanged.
#[test]
fn test_source_map_span_reemitted_on_line_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = stage(dir.path(), &["src/foo.rs", "lib/bar.rs"], None, &[]);
    let mut grid = TerminalState::new(10, 80);
    let start = Instant::now();

    let mut emissions = Vec::new();
    for (n, chunk) in [&b"edit src/foo.rs"[..], &b"\rmove lib/bar.rs\n"[..]].into_iter().enumerate()
    {
        grid.process_data(chunk);
        let now = start + Duration::from_millis(100 * n as u64);
        emissions.extend(
            r.on_pty_output(chunk, &grid, now).into_iter().filter_map(|event| match event {
                SessionEvent::LinkSpans(batch) => {
                    assert_eq!(batch.source, SPAN_TERMINAL);
                    Some(batch.spans)
                }
                _ => None,
            }),
        );
    }

    assert_eq!(
        emissions.len(),
        2,
        "expected a pre-overwrite emission and a post-overwrite re-emission: {emissions:?}"
    );

    // First emission: the pre-\r content resolves to src/foo.rs.
    assert_eq!(emissions[0].len(), 1);
    assert_eq!(emissions[0][0].line, 0);
    assert_eq!(emissions[0][0].anchor_byte, 0);
    assert_eq!(target_paths(&emissions[0][0].targets), vec!["src/foo.rs"]);

    // Second emission: same live line, re-emitted against the overwritten
    // content resolving to lib/bar.rs.
    assert_eq!(emissions[1].len(), 1);
    assert_eq!(
        emissions[1][0].line, 0,
        "re-emitted against the same live line"
    );
    assert_eq!(
        emissions[1][0].anchor_byte, 0,
        "anchored to the live line's byte"
    );
    assert_eq!(target_paths(&emissions[1][0].targets), vec!["lib/bar.rs"]);
}

/// `:line:col` is parsed onto the span; URLs and flags produce no span.
#[test]
fn test_source_map_strips_line_col_and_rejects_non_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = stage(dir.path(), &["src/foo.rs"], None, &[]);

    let text = "open src/foo.rs:12:5 not https://example.com/x and --verbose or plainword";
    let spans = activity_spans(&mut r, text);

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
    assert!(resolve(&mut r, "https://example.com/x").is_empty());
    assert!(resolve(&mut r, "--verbose").is_empty());
    assert!(resolve(&mut r, "plainword").is_empty());
}
