// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Finding the operating-system window that hosts a dashboard
//! (Handling-AH-URL-Scheme.md, "Finding and focusing the hosting window"; L7).
//!
//! Mocks, justified: no window manager, display or permission exists in CI, so
//! the window list and the process table are fixtures. They are the shape the
//! per-OS enumerations produce (`pid`, `ppid`, `app`, window id, title). The
//! tmux client list is a recorded `tmux list-clients -F` output. The ancestry
//! walk, the choice of window and the refusal to guess are the real code under
//! test. Live raises are NEEDS-LIVE and are not tested here.

use ah_desktop_focus::host_window::{
    HostWindow, LocateRequest, ProcessTree, TmuxClient, WindowFact, locate_host_window,
    parse_tmux_clients, tmux_client_for_session,
};

fn window(id: &str, pid: u32, title: &str) -> WindowFact {
    WindowFact {
        id: id.to_string(),
        pid,
        app: "Terminal".to_string(),
        title: title.to_string(),
        focused: false,
    }
}

fn locate(
    dashboard_pid: u32,
    tmux_client_pid: Option<u32>,
    beacon: Option<&str>,
    tree: &ProcessTree,
    windows: &[WindowFact],
) -> HostWindow {
    locate_host_window(&LocateRequest {
        dashboard_pid,
        tmux_client_pid,
        beacon,
        tree,
        windows,
    })
}

#[test]
fn a_dashboard_run_from_a_plain_shell_finds_its_terminal_window() {
    // shell 300 -> terminal app 200 -> launchd 1
    let tree = ProcessTree::new(&[(300, 200), (200, 1)]);
    let windows = [window("w-1", 200, "work — zsh")];
    assert_eq!(
        locate(300, None, Some("ah:d1"), &tree, &windows),
        HostWindow::Window {
            id: "w-1".to_string()
        }
    );
}

#[test]
fn inside_tmux_the_tmux_client_leads_to_the_terminal_window() {
    // The dashboard's ancestors end at the tmux server, reparented to launchd.
    // The client attached to its session is a child of the terminal app.
    let tree = ProcessTree::new(&[(400, 350), (350, 1), (260, 210), (210, 1)]);
    let windows = [
        window("w-shell", 210, "zsh"),
        window("w-beacon", 210, "ah:d2 · work"),
    ];
    assert_eq!(
        locate(400, Some(260), Some("ah:d2"), &tree, &windows),
        HostWindow::Window {
            id: "w-beacon".to_string()
        }
    );
    // Without the client, the walk ends at launchd and finds no window.
    assert_eq!(
        locate(400, None, Some("ah:d2"), &tree, &windows),
        HostWindow::NotFound
    );
}

#[test]
fn nested_tmux_uses_the_client_of_the_dashboards_own_session() {
    let recorded = "260 /dev/ttys004 outer\n270 /dev/ttys009 work\n";
    let clients = parse_tmux_clients(recorded);
    let client = tmux_client_for_session(&clients, "work").expect("the work session has a client");
    assert_eq!(
        client, 270,
        "the client of the session named by the dashboard"
    );
    // 270 -> terminal 210; 260 -> another terminal 211.
    let tree = ProcessTree::new(&[
        (270, 210),
        (210, 1),
        (260, 211),
        (211, 1),
        (400, 350),
        (350, 1),
    ]);
    let windows = [
        window("w-work", 210, "ah:d3"),
        window("w-outer", 211, "ah:other"),
    ];
    assert_eq!(
        locate(400, Some(client), Some("ah:d3"), &tree, &windows),
        HostWindow::Window {
            id: "w-work".to_string()
        }
    );
}

#[test]
fn a_session_without_a_client_is_not_guessed() {
    let clients = parse_tmux_clients("260 /dev/ttys004 outer\n");
    assert_eq!(tmux_client_for_session(&clients, "work"), None);
}

#[test]
fn over_ssh_there_is_no_local_window_to_find() {
    // sshd 800 -> launchd 1; the dashboard is a child of sshd and no window
    // belongs to any ancestor.
    let tree = ProcessTree::new(&[(900, 800), (800, 1)]);
    assert_eq!(
        locate(900, None, Some("ah:d4"), &tree, &[]),
        HostWindow::NotFound
    );
}

#[test]
fn duplicate_windows_are_decided_by_the_title_beacon() {
    let tree = ProcessTree::new(&[(300, 200), (200, 1)]);
    let windows = [
        window("w-a", 200, "project a"),
        window("w-b", 200, "project b ah:d5"),
    ];
    assert_eq!(
        locate(300, None, Some("ah:d5"), &tree, &windows),
        HostWindow::Window {
            id: "w-b".to_string()
        }
    );
}

#[test]
fn duplicate_windows_without_a_beacon_activate_the_application_only() {
    // L7: never raise a window that was guessed.
    let tree = ProcessTree::new(&[(300, 200), (200, 1)]);
    let windows = [
        window("w-a", 200, "project a"),
        window("w-b", 200, "project b"),
    ];
    assert_eq!(
        locate(300, None, None, &tree, &windows),
        HostWindow::ActivateApp { pid: 200 }
    );
}

#[test]
fn a_beacon_that_matches_none_of_several_windows_activates_the_application_only() {
    let tree = ProcessTree::new(&[(300, 200), (200, 1)]);
    let windows = [
        window("w-a", 200, "project a"),
        window("w-b", 200, "project b"),
    ];
    assert_eq!(
        locate(300, None, Some("ah:d6"), &tree, &windows),
        HostWindow::ActivateApp { pid: 200 }
    );
}

#[test]
fn one_window_of_the_owning_application_is_the_host_window() {
    let tree = ProcessTree::new(&[(300, 200), (200, 1)]);
    let windows = [window("only", 200, "untitled")];
    assert_eq!(
        locate(300, None, None, &tree, &windows),
        HostWindow::Window {
            id: "only".to_string()
        }
    );
}

#[test]
fn the_nearest_ancestor_that_owns_a_window_is_the_host() {
    // 300 -> 200 (owns a window) -> 100 (owns a window) -> 1
    let tree = ProcessTree::new(&[(300, 200), (200, 100), (100, 1)]);
    let windows = [window("near", 200, "a"), window("far", 100, "b")];
    assert_eq!(
        locate(300, None, None, &tree, &windows),
        HostWindow::Window {
            id: "near".to_string()
        }
    );
}

#[test]
fn a_cycle_in_the_process_table_ends_the_walk() {
    let tree = ProcessTree::new(&[(10, 11), (11, 10)]);
    assert_eq!(
        locate(10, None, Some("ah:d7"), &tree, &[]),
        HostWindow::NotFound
    );
}

#[test]
fn the_recorded_tmux_list_clients_output_is_parsed_with_its_session_names() {
    let recorded = "4101 /dev/ttys010 my work\n4102 /dev/ttys011 scratch\n";
    assert_eq!(
        parse_tmux_clients(recorded),
        vec![
            TmuxClient {
                pid: 4101,
                tty: "/dev/ttys010".to_string(),
                session: "my work".to_string()
            },
            TmuxClient {
                pid: 4102,
                tty: "/dev/ttys011".to_string(),
                session: "scratch".to_string()
            },
        ]
    );
    assert!(
        parse_tmux_clients("not a client line\n").is_empty(),
        "malformed lines are skipped"
    );
}
