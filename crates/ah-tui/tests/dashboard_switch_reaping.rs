// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's dashboard switch leaves no zombie behind it.
//!
//! The FocusDashboard key runs `switch_to_dashboard_window`, which starts
//! `sh -c <tmux switch-client …>` without waiting for it, so that the viewer
//! never blocks on tmux. It used to drop the `std::process::Child` as well, and
//! `std` never waits on drop, so every press inside tmux left one `sh` zombie
//! of the viewer for the viewer's whole life
//! (`issues/2026-11-03-long-lived-ah-processes-leave-a-zombie-for-every-helper-they-start-and-drop.org`,
//! case 1).
//!
//! The rule, from `specs/Auto-Daemonization.md` § "Reaping what a long-lived
//! process spawns": a helper a long-lived process starts and lets go is reaped
//! once it exits.
//!
//! tmux is a stand-in on `PATH`: no real tmux server is reached. Each stand-in
//! call waits for a release file first, so every `sh` the switch starts is
//! still running when the test records it as a child, and only then allowed to
//! finish. This binary holds one test, so the process's children are exactly
//! what the test started.
//!
//! @tag tui
//! @spec specs/Auto-Daemonization.md

#![cfg(target_os = "linux")]

// An `AH_HOME` of this test process's own, set before `main` (see the module).
#[path = "support/user_config_home.rs"]
mod user_config_home;

use std::path::Path;
use std::time::{Duration, Instant};

use ah_test_process_tree::children::{assert_reaped_within_budget, children_of_this_process};
use ah_test_process_tree::write_executable;
use ah_tui::view_model::session_viewer_model::switch_to_dashboard_window;

/// FocusDashboard presses the test makes.
const PRESSES: usize = 3;

/// How long the switches may take to reach `switch-client` once released.
const SWITCH_BUDGET: Duration = Duration::from_secs(20);

/// The `tmux` stand-in: it logs every call, blocks until `release` exists, and
/// answers the queries the switch command makes (a dashboard target, one
/// client) so that the command runs through to `switch-client`.
fn tmux_stand_in(log: &Path, release: &Path) -> String {
    format!(
        r#"#!/bin/sh
echo "$*" >> '{log}'
while [ ! -e '{release}' ]; do sleep 0.02; done
case "$*" in
  *show-options*) echo 'ah-dashboard-session:0' ;;
  *list-clients*) echo 'client-0' ;;
esac
exit 0
"#,
        log = log.display(),
        release = release.display(),
    )
}

fn switch_client_calls(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("switch-client"))
        .count()
}

/// Every press starts one `sh`, and every one of them is reaped once the switch
/// it runs has finished — while the viewer (this process) keeps running.
#[test]
fn every_dashboard_switch_is_reaped_once_it_finishes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("create stand-in bin dir");
    let log = dir.path().join("tmux-calls.log");
    let release = dir.path().join("release");
    write_executable(bin.join("tmux"), tmux_stand_in(&log, &release)).expect("write tmux stand-in");

    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut search = vec![bin.clone()];
    search.extend(std::env::split_paths(&path));
    // One test in this binary, and no thread of it reads the environment yet.
    std::env::set_var("PATH", std::env::join_paths(search).expect("join PATH"));
    // What `switch_to_dashboard_window` takes as "running inside tmux". The
    // value names no server: every tmux call reaches the stand-in above.
    std::env::set_var("TMUX", "/nonexistent/ah-test-tmux-stand-in,1,0");
    std::env::set_var("TMUX_TEST_SOCKET", "ah-test-dashboard-switch-reaping");

    let mut spawned = Vec::new();
    for press in 0..PRESSES {
        let before = children_of_this_process();
        let started = Instant::now();
        switch_to_dashboard_window();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the dashboard switch must not block the viewer, press {press} took {:?}",
            started.elapsed()
        );
        // The stand-in holds the shell until `release` exists, so it is
        // running, and listed, now.
        let new: Vec<u32> = children_of_this_process().difference(&before).copied().collect();
        assert_eq!(
            new.len(),
            1,
            "press {press} should start exactly one `sh`, new children: {new:?}"
        );
        spawned.extend(new);
    }

    std::fs::write(&release, b"go\n").expect("release the stand-in");
    let deadline = Instant::now() + SWITCH_BUDGET;
    while switch_client_calls(&log) < PRESSES {
        assert!(
            Instant::now() < deadline,
            "the switch commands did not reach `switch-client` within {SWITCH_BUDGET:?}; \
             stand-in log: {}",
            log.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_reaped_within_budget(&spawned, "dashboard switch shells");
}
