// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Finding the operating-system window that hosts a dashboard
//! (Handling-AH-URL-Scheme.md, "Finding and focusing the hosting window"; L7).
//!
//! The walk is the same on every system: start at the dashboard process, or at
//! the tmux client attached to its session when it runs in tmux, climb the
//! process ancestry to the first process that owns a top-level window, and
//! choose a window of that process. The choice is never a guess (L7): a title
//! beacon (`ah:<id>`) decides between several windows, and without one the
//! application is activated and no window is chosen.
//!
//! The per-OS enumerations (the windows, their pids and ids, the ancestry) are
//! supplied by the caller. The live enumeration is NEEDS-LIVE; this module is
//! the decision over what the enumeration returns.

use std::collections::{HashMap, HashSet};

/// A process-ancestry table: the parent of each process the caller knows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessTree {
    parents: HashMap<u32, u32>,
}

impl ProcessTree {
    /// Builds the table from `(child, parent)` pairs.
    pub fn new(edges: &[(u32, u32)]) -> Self {
        Self {
            parents: edges.iter().copied().collect(),
        }
    }

    /// The parent of `pid`, when the table knows it.
    pub fn parent(&self, pid: u32) -> Option<u32> {
        self.parents.get(&pid).copied()
    }
}

/// A top-level window as the enumeration reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFact {
    /// The stable window id (the `windowId` of the listing).
    pub id: String,
    /// The process that owns the window.
    pub pid: u32,
    /// The owning application's name.
    pub app: String,
    /// The window title; the beacon is searched here.
    pub title: String,
    /// Whether the window holds focus now.
    pub focused: bool,
}

/// What the locator knows about the dashboard's host.
#[derive(Debug, Clone, Copy)]
pub struct LocateRequest<'a> {
    /// The dashboard process.
    pub dashboard_pid: u32,
    /// The tmux client attached to the dashboard's session, when it runs in tmux.
    pub tmux_client_pid: Option<u32>,
    /// The title beacon the dashboard set, for example `ah:<id>`.
    pub beacon: Option<&'a str>,
    /// The process ancestry.
    pub tree: &'a ProcessTree,
    /// The windows the enumeration reports.
    pub windows: &'a [WindowFact],
}

/// The result of the search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostWindow {
    /// The window that hosts the dashboard.
    Window {
        /// The window id to raise.
        id: String,
    },
    /// The host application is known but no single window is: activate the
    /// application only (L7).
    ActivateApp {
        /// The owning process.
        pid: u32,
    },
    /// No process in the dashboard's ancestry owns a window (over SSH, or a
    /// headless host).
    NotFound,
}

/// Bounds the ancestry walk; a real process tree is far shallower.
const MAX_DEPTH: usize = 256;

/// Finds the window that hosts the dashboard. See the module documentation.
pub fn locate_host_window(request: &LocateRequest<'_>) -> HostWindow {
    let start = request.tmux_client_pid.unwrap_or(request.dashboard_pid);
    let Some(owner) = nearest_window_owner(start, request.tree, request.windows) else {
        return HostWindow::NotFound;
    };
    let owned: Vec<&WindowFact> = request.windows.iter().filter(|w| w.pid == owner).collect();

    if let Some(beacon) = request.beacon {
        let matching: Vec<&WindowFact> =
            owned.iter().copied().filter(|w| w.title.contains(beacon)).collect();
        match matching.as_slice() {
            [only] => {
                return HostWindow::Window {
                    id: only.id.clone(),
                };
            }
            [_, _, ..] => return HostWindow::ActivateApp { pid: owner },
            [] => {}
        }
    }
    match owned.as_slice() {
        // One window of the owning application is the host; there is nothing to guess.
        [only] => HostWindow::Window {
            id: only.id.clone(),
        },
        _ => HostWindow::ActivateApp { pid: owner },
    }
}

/// Climbs from `start` to the nearest process that owns a window. Stops at the
/// top of the table, and at a cycle.
fn nearest_window_owner(start: u32, tree: &ProcessTree, windows: &[WindowFact]) -> Option<u32> {
    let mut pid = start;
    let mut seen = HashSet::new();
    for _ in 0..MAX_DEPTH {
        if !seen.insert(pid) {
            return None;
        }
        if windows.iter().any(|w| w.pid == pid) {
            return Some(pid);
        }
        match tree.parent(pid) {
            Some(parent) if parent != 0 => pid = parent,
            _ => return None,
        }
    }
    None
}

/// One client of a tmux server, from `tmux list-clients -F
/// '#{client_pid} #{client_tty} #{session_name}'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxClient {
    /// The client process (the tmux client, a child of the terminal application).
    pub pid: u32,
    /// The client's terminal device.
    pub tty: String,
    /// The session the client is attached to. Session names may contain spaces.
    pub session: String,
}

/// Parses the recorded output of `tmux list-clients`. A malformed line is
/// skipped: it names no client, so it cannot choose a window.
pub fn parse_tmux_clients(output: &str) -> Vec<TmuxClient> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let pid = parts.next()?.parse::<u32>().ok()?;
            let tty = parts.next()?.to_string();
            let session = parts.next()?.to_string();
            if tty.is_empty() || session.is_empty() {
                return None;
            }
            Some(TmuxClient { pid, tty, session })
        })
        .collect()
}

/// The pid of the client attached to `session`, when one is. Two clients may
/// share a session; the first listed is taken, and nothing is guessed when none
/// matches.
pub fn tmux_client_for_session(clients: &[TmuxClient], session: &str) -> Option<u32> {
    clients.iter().find(|client| client.session == session).map(|client| client.pid)
}
