// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// zellij and tmux are POSIX programs.
#![cfg(unix)]

//! The viewer's split routine (`split_beside_viewer`) and the workspace tools
//! placed through it, run the way production runs them: from a viewer
//! process inside a real zellij pane (`specs/Clickable-Identifiers.md` §
//! Split routine, "zellij"; `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`
//! M3).
//!
//! - `zellij_split_tools_from_a_viewer_pane_split_where_planned_and_keep_both_markers`:
//!   `workspace_tools_viewer_probe split-tools` runs in a pane of the session
//!   (started with `zellij run`; that pane is the routine's anchor) and opens
//!   four tools with `placement = split` through the production placement:
//!   terminal, editor, changes viewer, another terminal, focusing its own
//!   pane before each as a user working in the viewer does. From the pane
//!   listings it records after each: the anchor (the session's pane) is
//!   split exactly once and keeps its half through all four tools; every
//!   tool opens as a real zellij pane whose name carries both markers,
//!   `ah_side_split=<anchor>` and `ah_workspace_tool=<session>:<tool>`; and
//!   the first three views follow the planner exactly (the first takes the
//!   anchor's other half, the second halves the first tool's pane, the third
//!   the second's). The fourth view's target is not asserted: zellij 0.44.1
//!   halves the newest side pane there, not the planner's largest, because
//!   `zellij run` does not follow `focus-pane-id` (a known limit, operator
//!   decision 2026-12-03;
//!   `issues/2026-12-03-zellij-0-44-run-ignores-focus-pane-id-so-the-split-routine-halves-the-newest-side-pane.org`).
//!
//! Nothing is mocked: a zellij session under its own socket directory, with
//! a real client running in a private `tmux -L <unique>` server (zellij lays
//! out and lists `zellij run` panes only in a session with a client). Only
//! that session and that tmux server are stopped afterwards, and a zellij
//! server left behind by its own PID, found by this test's unique socket
//! directory. A missing `zellij` or `tmux` fails the test.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;

const SESSION: &str = "s-split";

/// The width of the terminal the zellij client runs in.
const CLIENT_COLUMNS: u64 = 200;

/// A per-test log file; its path is in every failure message.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-cli-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { file, path }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

/// Fail, naming the tool, when `program` is not on `PATH`.
fn require(program: &str) {
    let found = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false);
    assert!(
        found,
        "`{program}` is not on PATH: run this test in the development shell \
         (`just test-rust-package ah-cli`), which provides it"
    );
}

fn output(command: &mut Command) -> Output {
    command.stdin(Stdio::null()).reliable_output().expect("run a command")
}

/// A unique, short directory under /tmp (Unix sockets are limited to 108
/// bytes, and zellij nests `<version>/<session>` inside its directory).
fn short_temp_dir(prefix: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").expect("tempdir");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod 700");
    dir
}

fn unique_name(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{prefix}{}-{nanos:x}", std::process::id())
}

/// Poll `attempt` every 200 ms until it returns `Some` or `timeout` passed.
fn wait_for<T>(timeout: Duration, mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = attempt() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A zellij session on a private socket directory with a real client
/// attached, running in a private tmux server. Dropping it stops both.
struct ZellijHost {
    socket_dir: tempfile::TempDir,
    name: String,
    tmux_socket: String,
}

impl ZellijHost {
    fn start(log: &mut TestLog) -> Self {
        let socket_dir = short_temp_dir("zsr");
        let config = socket_dir.path().join("config.kdl");
        // A fresh zellij greets its first client with a floating release-notes
        // pane, and while that is focused `zellij run` panes are not laid out.
        std::fs::write(
            &config,
            "show_startup_tips false\nshow_release_notes false\n",
        )
        .expect("write the zellij configuration");
        let host = Self {
            name: unique_name("zsr"),
            tmux_socket: unique_name("zsr-client-"),
            socket_dir,
        };
        let created = output(host.zellij().args(["attach", "--create-background", &host.name]));
        log.record(format!("zellij create-background: {created:?}"));
        assert!(
            created.status.success(),
            "zellij did not start; {}",
            log.context()
        );

        let client = format!(
            "env ZELLIJ_SOCKET_DIR={} ZELLIJ_CONFIG_FILE={} zellij attach {}",
            host.socket_dir.path().display(),
            config.display(),
            host.name
        );
        let started = output(
            Command::new("tmux")
                .env_remove("TMUX")
                .args([
                    "-L",
                    &host.tmux_socket,
                    "-f",
                    "/dev/null",
                    "new-session",
                    "-d",
                ])
                .args(["-x", &CLIENT_COLUMNS.to_string(), "-y", "50", &client]),
        );
        log.record(format!("tmux client server: {started:?}"));
        assert!(
            started.status.success(),
            "the client's tmux did not start; {}",
            log.context()
        );

        let attached = wait_for(Duration::from_secs(60), || {
            let tabs = host.action(&["list-tabs", "--json", "--state"]).ok()?;
            let tabs: serde_json::Value = serde_json::from_str(&tabs).ok()?;
            tabs.as_array()?.iter().any(|tab| tab["active"] == true).then_some(())
        });
        assert!(
            attached.is_some(),
            "the zellij client never attached; {}",
            log.context()
        );
        // A tab can be listed active before the client has laid it out: wait
        // until the first pane fills the client's 200 columns (less its
        // frame), so the widths compared later are the client's layout.
        let laid_out = wait_for(Duration::from_secs(60), || {
            (host.columns_of(0) >= CLIENT_COLUMNS / 2 + 10).then_some(())
        });
        assert!(
            laid_out.is_some(),
            "the client never laid the first pane out: {:?}; {}",
            host.panes(),
            log.context()
        );
        host
    }

    fn zellij(&self) -> Command {
        let mut command = Command::new("zellij");
        // `ZELLIJ_TEST_SOCKET_DIR` too: the session's server keeps this
        // environment and gives it to the probe it runs, whose `ah-mux`
        // zellij commands then reach this server.
        command
            .env("ZELLIJ_SOCKET_DIR", self.socket_dir.path())
            .env("ZELLIJ_TEST_SOCKET_DIR", self.socket_dir.path())
            .env_remove("ZELLIJ")
            .env_remove("ZELLIJ_SESSION_NAME")
            .env_remove("ZELLIJ_PANE_ID");
        command
    }

    /// `zellij --session <name> action <args>`, from outside the session.
    fn action(&self, args: &[&str]) -> Result<String, String> {
        let out = output(self.zellij().args(["--session", &self.name, "action"]).args(args));
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    /// The live terminal panes, `(id, name, columns)`. zellij prints nothing
    /// when its server answers before the listing is ready (a loaded
    /// machine), so an empty answer is asked again.
    fn panes(&self) -> Vec<(u64, String, u64)> {
        let listing = wait_for(Duration::from_secs(30), || {
            let json = self.action(&["list-panes", "--json", "--all"]).ok()?;
            serde_json::from_str::<serde_json::Value>(&json).ok()
        })
        .expect("zellij lists its panes");
        listing
            .as_array()
            .into_iter()
            .flatten()
            .filter(|pane| pane["is_plugin"] == false && pane["exited"] == false)
            .map(|pane| {
                (
                    pane["id"].as_u64().unwrap_or(u64::MAX),
                    pane["title"].as_str().unwrap_or_default().to_string(),
                    pane["pane_columns"].as_u64().unwrap_or(0),
                )
            })
            .collect()
    }

    fn columns_of(&self, id: u64) -> u64 {
        self.panes().iter().find(|(pane, _, _)| *pane == id).map(|p| p.2).unwrap_or(0)
    }

    /// zellij server processes started under this host's socket directory
    /// (their command line names it), i.e. this test's own.
    fn own_server_pids(&self) -> Vec<i32> {
        let dir = self.socket_dir.path().to_string_lossy().into_owned();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .filter(|pid| {
                std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
                    let cmdline = String::from_utf8_lossy(&cmdline);
                    cmdline.contains("--server") && cmdline.contains(&dir)
                })
            })
            .collect()
    }
}

impl Drop for ZellijHost {
    fn drop(&mut self) {
        let _ = output(self.zellij().args(["kill-session", &self.name]));
        let _ = output(self.zellij().args(["delete-session", "--force", &self.name]));
        let _ = output(Command::new("tmux").args(["-L", &self.tmux_socket, "kill-server"]));
        let gone = wait_for(Duration::from_secs(10), || {
            self.own_server_pids().is_empty().then_some(())
        });
        if gone.is_none() {
            // Each a zellij server whose command line names this test's
            // unique socket directory.
            for pid in self.own_server_pids() {
                let _ = output(Command::new("kill").args(["-TERM", &pid.to_string()]));
            }
        }
    }
}

/// One live terminal pane of a listing: `(id, name, columns)`.
type Pane = (u64, String, u64);

fn terminal_panes(listing: &serde_json::Value) -> Vec<Pane> {
    listing
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pane| pane["is_plugin"] == false && pane["exited"] == false)
        .map(|pane| {
            (
                pane["id"].as_u64().unwrap_or(u64::MAX),
                pane["title"].as_str().unwrap_or_default().to_string(),
                pane["pane_columns"].as_u64().unwrap_or(0),
            )
        })
        .collect()
}

fn columns(panes: &[Pane], id: u64) -> Option<u64> {
    panes.iter().find(|pane| pane.0 == id).map(|pane| pane.2)
}

#[test]
fn zellij_split_tools_from_a_viewer_pane_split_where_planned_and_keep_both_markers() {
    require("zellij");
    require("tmux");
    let mut log = TestLog::new("zellij-split-routine-in-pane");
    let host = ZellijHost::start(&mut log);
    let out = host.socket_dir.path().join("probe.jsonl");
    let probe = env!("CARGO_BIN_EXE_workspace_tools_viewer_probe");
    let out_arg = out.display().to_string();
    let started = output(
        host.zellij().args(["--session", &host.name, "run", "--"]).args([
            probe,
            "split-tools",
            SESSION,
            out_arg.as_str(),
        ]),
    );
    log.record(format!("probe started: {started:?}"));
    assert!(
        started.status.success(),
        "the probe's pane did not start; {}",
        log.context()
    );
    let done = wait_for(Duration::from_secs(240), || {
        let text = std::fs::read_to_string(&out).ok()?;
        text.lines().any(|line| line == "DONE").then_some(text)
    });
    let Some(text) = done else {
        log.record(format!(
            "probe output so far: {:?}; panes {:?}",
            std::fs::read_to_string(&out).unwrap_or_default(),
            host.panes()
        ));
        panic!("the probe did not finish its four tools; {}", log.context());
    };
    log.record(&text);
    let steps: Vec<serde_json::Value> = text
        .lines()
        .filter(|line| *line != "DONE")
        .map(|line| serde_json::from_str(line).expect("a probe record"))
        .collect();
    assert_eq!(steps.len(), 4, "four tools; {}", log.context());
    let anchor = steps[0]["anchor"].as_str().expect("the anchor").to_string();
    let anchor_id: u64 = anchor
        .rsplit_once("terminal_")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or_else(|| panic!("an adapter pane id: {anchor:?}; {}", log.context()));
    let listings: Vec<Vec<Pane>> =
        steps.iter().map(|step| terminal_panes(&step["panes"])).collect();
    for (step, listing) in steps.iter().zip(&listings) {
        assert!(
            step["placed"].as_str().is_some_and(|placed| placed.starts_with("Ok(Opened")),
            "every tool opens: {step}; {}",
            log.context()
        );
        assert!(
            !listing.is_empty(),
            "a listing after every tool; {}",
            log.context()
        );
    }

    // The tool panes, in opening order: the first is named for the
    // terminal; each later one is the pane the previous listing lacked.
    let marker = |tool: &str| format!("ah_side_split={anchor},ah_workspace_tool={SESSION}:{tool}");
    let first = listings[0]
        .iter()
        .find(|pane| pane.1 == marker("terminal"))
        .unwrap_or_else(|| panic!("the terminal's pane: {:?}; {}", listings[0], log.context()))
        .0;
    let mut tools = vec![first];
    for k in 1..4 {
        let new: Vec<u64> = listings[k]
            .iter()
            .map(|pane| pane.0)
            .filter(|id| !listings[k - 1].iter().any(|pane| pane.0 == *id))
            .collect();
        assert_eq!(
            new.len(),
            1,
            "one new pane at tool {}: {:?}; {}",
            k + 1,
            listings[k],
            log.context()
        );
        tools.push(new[0]);
    }

    // The anchor is split once and keeps its half.
    let anchor_width = columns(&listings[0], anchor_id).expect("the anchor is listed");
    for (k, listing) in listings.iter().enumerate() {
        // Within a column: zellij shifts a border by one now and then.
        assert!(
            columns(listing, anchor_id).is_some_and(|now| now.abs_diff(anchor_width) <= 1),
            "the anchor ({anchor_width} columns) is never split again (after tool {}): {listing:?}; {}",
            k + 1,
            log.context()
        );
    }

    // The first view takes the anchor's other half.
    assert!(
        columns(&listings[0], tools[0]).is_some_and(|now| now.abs_diff(anchor_width) <= 1),
        "the first tool takes the anchor's other half: {:?}; {}",
        listings[0],
        log.context()
    );
    // The second and third views halve the planned pane: the first tool's,
    // then the second's (the largest side pane, the newest among equals).
    // The fourth view's target is not asserted: zellij 0.44.1 halves the
    // newest side pane there instead of the planner's largest (the first
    // tool's), a known limit the operator accepted on 2026-12-03
    // (issues/2026-12-03-zellij-0-44-run-ignores-focus-pane-id-so-the-split-routine-halves-the-newest-side-pane.org).
    for (k, planned) in [(1, tools[0]), (2, tools[1])] {
        let divided: Vec<u64> = listings[k - 1]
            .iter()
            // Halved, give or take a border column; zellij also shifts an
            // unrelated pane by one column now and then (100 to 99).
            .filter(|pane| columns(&listings[k], pane.0).is_some_and(|now| now * 5 <= pane.2 * 3))
            .map(|pane| pane.0)
            .collect();
        assert_eq!(
            divided,
            vec![planned],
            "tool {} splits the planned side pane terminal_{planned} (tools {tools:?}): before {:?}, after {:?}; {}",
            k + 1,
            listings[k - 1],
            listings[k],
            log.context()
        );
    }

    // Both markers survive on every tool pane.
    let last = &listings[3];
    for (id, tool) in tools.iter().zip(["terminal", "editor", "changes", "terminal"]) {
        let name = last.iter().find(|pane| pane.0 == *id).map(|pane| pane.1.clone());
        assert_eq!(
            name,
            Some(marker(tool)),
            "terminal_{id}'s name; {}",
            log.context()
        );
    }
}
