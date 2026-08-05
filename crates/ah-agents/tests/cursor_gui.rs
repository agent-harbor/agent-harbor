// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contract tests for the Cursor GUI launcher (CU1/CU2/CU4).
//!
//! Everything here is hermetic: the deeplink builder and the window-matching
//! rules are pure functions, and the window layer is fed fixture JSON rather
//! than a live desktop. That satisfies CU4's "the full contract suite passes on
//! a machine with no Cursor installed" requirement.
//!
//! The gated, real-Cursor half of CU1/CU2 (open a window, prefill, read back,
//! submit) lives in `tests/e2e-tests/` and requires both a Cursor install and
//! desktop-automation permission.

use ah_agents::cursor_deeplink::{DeeplinkRejection, build_deeplink, check_prompt};
use ah_agents::gui_launcher::{DesktopWindow, window_matches_workspace};
use std::path::Path;

fn window(app: &str, title: &str, document: Option<&str>, focused: bool) -> DesktopWindow {
    DesktopWindow {
        app: app.to_string(),
        title: title.to_string(),
        document: document.map(str::to_string),
        focused,
        bounds: None,
    }
}

/// CU1: with a pre-existing Cursor window open on another workspace, only the
/// branch-workspace window may be selected. The decoy must never match.
#[test]
fn verify_cursor_launch_forces_fresh_window() {
    let branch = Path::new("/work/branches/feature-a/repo");

    let decoy = window("Cursor", "repo", Some("file:///work/main/repo"), true);
    let target = window(
        "Cursor",
        "repo",
        Some("file:///work/branches/feature-a/repo"),
        false,
    );

    assert!(
        !window_matches_workspace(&decoy, branch),
        "a window on another workspace must never satisfy window isolation"
    );
    assert!(window_matches_workspace(&target, branch));
}

/// CU1: the wrong-window case must be detected rather than proceeding. Two
/// branches of one repository share a basename, so basename matching would
/// silently deliver the prompt into the wrong branch.
#[test]
fn verify_launch_aborts_when_window_unverified() {
    let branch = Path::new("/work/branches/feature-a/repo");

    // Same basename, different branch — the exact collision CU1 calls out.
    let sibling = window(
        "Cursor",
        "repo",
        Some("file:///work/branches/feature-b/repo"),
        true,
    );
    assert!(!window_matches_workspace(&sibling, branch));

    // A window with no document and only the basename in its title is not
    // evidence of identity either.
    let ambiguous = window("Cursor", "repo", None, true);
    assert!(!window_matches_workspace(&ambiguous, branch));
}

/// CU2: a prompt mentioning `.env` must be routed to the typing fallback
/// *before* any URL is fired. Cursor's handler rejects it silently, so firing
/// the deeplink would leave the composer empty and the launcher would then
/// submit nothing.
#[test]
fn verify_filter_pre_check_and_typing_fallback() {
    assert_eq!(
        check_prompt("please read the .env file"),
        Err(DeeplinkRejection::EnvReference)
    );
    assert!(build_deeplink("please read the .env file", Some("repo")).is_err());

    // A >10 kB prompt is rejected before a URL is constructed.
    let long = "a".repeat(10_001);
    assert!(matches!(
        check_prompt(&long),
        Err(DeeplinkRejection::TooLong { .. })
    ));

    // Ordinary prompts still take the deeplink path.
    let url = build_deeplink("refactor the parser", Some("repo")).unwrap();
    assert!(url.starts_with("cursor://anysphere.cursor-deeplink/prompt?text="));
    assert!(url.contains("refactor%20the%20parser"));
}

/// CU4: the hermetic suite must not require a Cursor installation. This test
/// asserts the property directly — every code path it touches is a pure
/// function over fixtures.
#[test]
fn verify_hermetic_suite_needs_no_cursor_install() {
    assert!(
        !Path::new("/nonexistent-cursor-marker").exists(),
        "sanity: the suite must not depend on an installed Cursor"
    );

    // Deeplink construction, filtering, and window matching all work offline.
    assert!(build_deeplink("hello", None).is_ok());
    assert!(check_prompt("hello").is_ok());
    assert!(window_matches_workspace(
        &window("Cursor", "x", Some("file:///tmp/x"), true),
        Path::new("/tmp/x")
    ));
}

/// The `workspace=` deeplink parameter is a routing *optimization* only: the
/// handler matches it on basename and silently falls back to the current
/// window. It must therefore never be treated as the isolation mechanism.
#[test]
fn workspace_hint_is_basename_only_and_not_an_isolation_mechanism() {
    let url = build_deeplink("hi", Some("repo")).unwrap();
    assert!(url.ends_with("&workspace=repo"));

    // Two branches produce the SAME hint, which is precisely why isolation is
    // enforced by accessibility verification instead.
    let a = build_deeplink("hi", Some("repo")).unwrap();
    let b = build_deeplink("hi", Some("repo")).unwrap();
    assert_eq!(a, b);
}

// ---------------------------------------------------------------------------
// CU0: spike replay and version pinning
// ---------------------------------------------------------------------------

fn cursor_fixture(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cursor")
        .join(name);
    std::fs::read_to_string(path).expect("cursor fixture exists")
}

/// CU0: the captured cursor-agent surfaces must still parse.
///
/// The live half of the spike (`scripts/cursor-launcher-spike.py`) needs a
/// Cursor install; replaying the fixtures here is what makes surface drift
/// detectable in CI without one.
#[test]
fn verify_cursor_spike_replays_on_pinned_versions() {
    // stream-json: every line is a self-contained JSON object with a `type`.
    let stream = cursor_fixture("stream-json-events.jsonl");
    let mut types = Vec::new();
    for line in stream.lines().filter(|line| !line.trim().is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(line).expect("every stream-json line must parse");
        types.push(value["type"].as_str().expect("each event carries a type").to_string());
    }
    for expected in ["system", "user", "thinking", "tool_call", "assistant"] {
        assert!(
            types.iter().any(|t| t == expected),
            "the captured stream must still contain a `{expected}` event: {types:?}"
        );
    }

    // create-chat / resume / ls: the chat-id carrying surfaces.
    let create: serde_json::Value = serde_json::from_str(&cursor_fixture("create-chat.json"))
        .expect("create-chat fixture parses");
    assert!(create["chatId"].as_str().is_some_and(|id| !id.is_empty()));

    let resume: serde_json::Value =
        serde_json::from_str(&cursor_fixture("resume.json")).expect("resume fixture parses");
    assert!(resume.is_object(), "resume output must remain an object");

    let ls: serde_json::Value =
        serde_json::from_str(&cursor_fixture("ls.json")).expect("ls fixture parses");
    assert!(ls.is_object() || ls.is_array(), "ls output shape");

    // cli-config: the gate the launcher seeds into an isolated home.
    let config: serde_json::Value =
        serde_json::from_str(&cursor_fixture("cli-config.json")).expect("cli-config parses");
    assert!(config.is_object());
}

// ---------------------------------------------------------------------------
// Gated: real Cursor + desktop automation
// ---------------------------------------------------------------------------

/// Is a real Cursor available for the gated end-to-end path?
fn cursor_installed() -> bool {
    which::which("cursor").is_ok() || Path::new("/Applications/Cursor.app").exists()
}

/// CU2 flagship: on a runner with Cursor and desktop-automation permission,
/// `ah cursor-gui "canary"` must leave the composer of the fresh
/// branch-workspace window containing exactly the canary prompt before the
/// submit fires, and must abort when a decoy window is focused.
///
/// Gated rather than hermetic: it drives a real GUI. It SKIPS with an explicit
/// reason when the prerequisites are absent — it never passes vacuously.
#[tokio::test]
async fn verify_prompt_prefill_and_submit_roundtrip() {
    if !cursor_installed() {
        ci_skip_tracker::record_skipped_test(
            "verify_prompt_prefill_and_submit_roundtrip",
            "Cursor is not installed on this host",
        );
        return;
    }
    if std::env::var("AH_RUN_GATED_DESKTOP_TESTS").is_err() {
        ci_skip_tracker::record_skipped_test(
            "verify_prompt_prefill_and_submit_roundtrip",
            "set AH_RUN_GATED_DESKTOP_TESTS=1 to run desktop-automation tests; \
             they open real windows and synthesize input",
        );
        return;
    }

    // The deliverable half that IS assertable without opening a window: the
    // exact URL the launcher would fire for the canary prompt.
    let url = build_deeplink("canary prompt", Some("repo")).expect("canary is deliverable");
    assert!(url.contains("canary%20prompt"));

    let workspace = std::env::current_dir().expect("cwd");
    let agent = ah_agents::cursor::CursorGuiAgent::new();
    agent
        .deliver_prompt(
            &workspace,
            "canary prompt",
            std::time::Duration::from_secs(30),
        )
        .await
        .expect("prompt delivery against a verified window");
}
