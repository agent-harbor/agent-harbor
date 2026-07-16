// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests M6 regression:
//! [`specs/Public/Interactive-Login-Requests.md` §"Guarantees That Fix Current
//! Bugs" #2/#3][spec] retired the globally reachable ad-hoc remote-view session
//! and the single global `ah-remote-view-state.json`. Surface state is now
//! request-id-keyed only, reached exclusively through the request-scoped,
//! owner-authorized `/novnc/{request_id}/…` proxy.
//!
//! [spec]: ../../../../specs/Public/Interactive-Login-Requests.md
//!
//! This is the `verify_no_global_remote_view_state_remains` acceptance test: a
//! structural scan asserting that no code path reads or writes the global
//! `ah-remote-view-state.json` — the global path constant, the CLI's
//! `state_path()`/`save_state`/`load_state`/`clear_state` for the ad-hoc
//! session, and the server-side global reader/route are all gone. It catches
//! accidental re-introduction of the global surface during cherry-picks or
//! backports. The request-id-keyed registry
//! (`ah_domain_types::login_surface` + `login_surface_registry`) is the only
//! surface-state substrate that remains.

use std::path::{Path, PathBuf};

/// Workspace crates whose `src/` must be free of the global remote-view state.
/// Resolved relative to this crate (`crates/ah-cli`).
fn crate_src_dirs() -> Vec<PathBuf> {
    let ah_cli = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates_root = ah_cli.parent().expect("crates/ dir");
    vec![
        ah_cli.join("src"),
        crates_root.join("ah-rest-server").join("src"),
    ]
}

/// Strip Rust line/doc comments so the scan flags only real *code* uses of the
/// removed global surface, not the doc prose that (legitimately) references the
/// removed names to explain the M6 removal. A line whose trimmed content begins
/// with `//`, `///`, `//!`, or `*` (block-comment continuation) is dropped.
fn strip_comment_lines(source: &str) -> String {
    source
        .lines()
        .filter(|line| {
            let t = line.trim_start();
            !(t.starts_with("//") || t.starts_with('*') || t.starts_with("/*"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Recursively collect every `.rs` file under `dir`.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    out
}

/// The global remote-view surface must be gone from the tree. Each forbidden
/// token names a piece of the removed global path; any occurrence is a
/// re-introduction of the globally reachable ad-hoc remote-view session M6
/// deleted.
#[test]
fn verify_no_global_remote_view_state_remains() {
    // The fixed global state-file name and the env var that redirected it were
    // the single-global substrate. The registry replaces them entirely, so no
    // source file may name either anymore.
    const FORBIDDEN_SUBSTRINGS: &[&str] =
        &["ah-remote-view-state.json", "AH_REMOTE_VIEW_STATE_PATH"];

    // The CLI's global ad-hoc-session state helpers and the server's global
    // status handler / route. These are function/route identifiers that only
    // existed to serve the single global session; the request-id-keyed registry
    // (`register_surface` / `load_entry` / `teardown_surface`) replaces them.
    const FORBIDDEN_IDENTS: &[&str] = &[
        "get_remote_view_status",
        "RemoteViewStartArgs",
        "RemoteViewStopArgs",
        "RemoteViewStatusArgs",
    ];

    let mut violations: Vec<String> = Vec::new();

    for dir in crate_src_dirs() {
        for file in rust_sources(&dir) {
            let Ok(raw) = std::fs::read_to_string(&file) else {
                continue;
            };
            // This test file itself names the forbidden tokens (in its own
            // assertions/data); skip it.
            if file.file_name().is_some_and(|n| n == "login_request_m6.rs") {
                continue;
            }
            let contents = strip_comment_lines(&raw);
            for token in FORBIDDEN_SUBSTRINGS.iter().chain(FORBIDDEN_IDENTS.iter()) {
                if contents.contains(token) {
                    violations.push(format!(
                        "{} contains forbidden token `{token}`",
                        file.display()
                    ));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "the global remote-view state / ad-hoc session must be fully removed (M6); \
         surface state is request-id-keyed only. Offending references:\n{}",
        violations.join("\n")
    );
}

/// The request-id-keyed registry — the replacement substrate — must still be
/// present, so the test above cannot pass merely by deleting all surface code.
#[test]
fn request_scoped_surface_registry_is_the_replacement() {
    let registry =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/use_cmd/desktop/login_surface_registry.rs");
    assert!(
        registry.exists(),
        "the request-id-keyed surface registry must exist as the replacement for the global state"
    );
    let contents = std::fs::read_to_string(&registry).expect("read registry source");
    for ident in ["register_surface", "teardown_surface", "load_surface"] {
        assert!(
            contents.contains(ident),
            "registry must expose `{ident}` (the request-scoped surface lifecycle)"
        );
    }
}
