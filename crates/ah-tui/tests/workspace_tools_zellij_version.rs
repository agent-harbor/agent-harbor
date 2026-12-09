// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in `zellij` is a POSIX shell script.
#![cfg(unix)]

//! Under a zellij older than 0.44 the viewer's split routine treats zellij as
//! a multiplexer that cannot split a chosen pane, as it treats GNU screen: a
//! workspace tool with `placement = split` opens in the viewer's built-in
//! split. From 0.44 on (`zellij action list-panes`, which finds, marks and
//! focuses the pane a split opened) the tool goes to zellij
//! (specs/Terminal-Multiplexers/Zellij.md § Detection and Version
//! Compatibility; `specs/Clickable-Identifiers.md` § Split routine; operator
//! decision 2026-12-03). A version that cannot be read counts as too old.
//!
//! - `zellij_below_0_44_cannot_split_and_split_tools_open_in_the_viewer`
//!
//! # Test doubles
//!
//! The `zellij` on `PATH` is a stand-in script that prints the version the
//! test sets (`zellij 0.43.1`, `zellij 0.44.1`) or fails `--version`, and
//! fails every other command. It is the only double: the decision function
//! (`ah_tui_multiplexer::outer_multiplexer_can_split`), the real zellij
//! backend (`ah_mux::ZellijMultiplexer`, which reads the version with
//! `zellij --version`) and the production port (`SessionWorkspaceTools`)
//! all run as shipped. A stand-in is needed because a host has one zellij
//! release installed (0.44.x in the development shell), and the behaviour
//! under 0.43 cannot be reached with it. The real zellij 0.44 path is
//! driven end to end by `ah-cli`'s `split_routine_zellij`.
//!
//! The test changes `PATH` and unsets the `ZELLIJ*` variables of its own
//! process, so the binary holds this one test.

use std::path::PathBuf;

use ah_config_types::workspace_tools::WorkspaceToolsKeys;
use ah_domain_types::SplitMode;
use ah_tui::workspace_tools::{
    SessionWorkspaceTools, ToolOpened, ToolOpening, ToolSession, ToolTarget, WorkspaceTool,
    WorkspaceTools as _,
};

/// The stand-in `zellij`: `--version` prints `zellij $FAKE_ZELLIJ_VERSION`,
/// or fails when that is `unreadable`; every other command fails at once.
const FAKE_ZELLIJ: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_ZELLIJ_LOG"
if [ "$1" = "--version" ]; then
  if [ "$FAKE_ZELLIJ_VERSION" = "unreadable" ]; then
    exit 1
  fi
  printf 'zellij %s\n' "$FAKE_ZELLIJ_VERSION"
  exit 0
fi
printf 'fake zellij: %s\n' "$*" >&2
exit 1
"#;

fn port(placement: &str) -> SessionWorkspaceTools {
    let keys: WorkspaceToolsKeys = serde_json::from_value(serde_json::json!({
        "workspace-tools": { "terminal": "bash -l", "placement": placement }
    }))
    .expect("keys");
    SessionWorkspaceTools::new(
        keys.resolve("/bin/sh"),
        ToolSession {
            session_id: "s-1".to_string(),
            workspace: PathBuf::from("/work"),
            editor: "vi".to_string(),
            ah: PathBuf::from("/opt/ah"),
        },
        ToolTarget::Multiplexer(Box::new(ah_mux::ZellijMultiplexer)),
        SplitMode::Vertical,
    )
}

/// The commands the stand-in was run with since the log was last cleared.
fn invocations(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn zellij_below_0_44_cannot_split_and_split_tools_open_in_the_viewer() {
    let dir = tempfile::tempdir().expect("tempdir");
    ah_test_process_tree::write_executable(dir.path().join("zellij"), FAKE_ZELLIJ)
        .expect("write the stand-in zellij");
    let log = dir.path().join("invocations.log");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&path));
    std::env::set_var("PATH", std::env::join_paths(paths).expect("PATH"));
    std::env::set_var("FAKE_ZELLIJ_LOG", &log);
    for var in ["ZELLIJ", "ZELLIJ_SESSION_NAME", "ZELLIJ_PANE_ID"] {
        std::env::remove_var(var);
    }

    // Too old, or unreadable: zellij cannot split a chosen pane, and a split
    // tool is hosted in the viewer's side split without asking zellij for
    // anything but its version.
    for version in ["0.43.1", "unreadable"] {
        std::env::set_var("FAKE_ZELLIJ_VERSION", version);
        let _ = std::fs::remove_file(&log);
        assert!(
            !ah_tui_multiplexer::outer_multiplexer_can_split(&ah_mux::ZellijMultiplexer),
            "zellij {version}: the split routine must not split it"
        );
        let opened = port("split").open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus);
        let Ok(ToolOpened::InViewer(hosted)) = &opened else {
            panic!("zellij {version}: a split tool opens in the viewer: {opened:?}");
        };
        assert_eq!(hosted.split_mode, SplitMode::Vertical, "zellij {version}");
        let asked = invocations(&log);
        assert!(
            asked.iter().all(|line| line == "--version"),
            "zellij {version}: zellij is asked for its version only: {asked:?}"
        );
    }

    // 0.44 and newer: the routine splits zellij, so the split tool goes to
    // zellij (the stand-in then fails it, which is reported as zellij's).
    for version in ["0.44.0", "0.44.1"] {
        std::env::set_var("FAKE_ZELLIJ_VERSION", version);
        assert!(
            ah_tui_multiplexer::outer_multiplexer_can_split(&ah_mux::ZellijMultiplexer),
            "zellij {version}: the split routine splits it"
        );
        let opened = port("split").open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus);
        assert!(
            !matches!(opened, Ok(ToolOpened::InViewer(_))),
            "zellij {version}: a split tool opens in zellij, not the viewer: {opened:?}"
        );
    }
}
