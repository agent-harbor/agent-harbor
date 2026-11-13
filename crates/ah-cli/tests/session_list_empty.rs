// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session list` says so when it lists nothing.
//!
//! ## The defect
//!
//! With no session to list, `ah session list` printed nothing and exited 0,
//! and so did a filter that matched nothing (`--status running` while only a
//! failed session existed). An empty stdout read the same as "asked the wrong
//! daemon or server" and as "the filter excluded everything"
//! (`issues/2026-10-31-an-empty-ah-session-list-prints-nothing.org`).
//!
//! ## What is asserted
//!
//! Against a daemon of the test's own, with no session in it: stdout stays
//! empty (a script that counts rows still counts zero) and the exit status is
//! 0, while stderr says there are no sessions, names the local daemon it
//! asked, and — with a filter — names the filter that matched nothing; named
//! with `--server <URL>`, the same daemon is called "the server". With
//! `--json`, stdout is the unchanged empty page and stderr carries no note.
//! The wording itself is pinned by the unit tests of
//! `empty_session_list_note` in `crates/ah-cli/src/session_cmd.rs`; this test
//! checks the properties that make the note useful at the command boundary.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// Generous: the first command cold-starts a debug daemon on an empty home
/// (see `direct_session_activity.rs`'s warm-up for measurements under load).
const COMMAND_BUDGET: Duration = Duration::from_secs(300);

/// Run `ah <args>` against `daemon`, with a home and configuration of the
/// test's own so no operator config (and no `[servers]` catalog) applies.
fn run_ah(daemon: &PrivateDaemon, home: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    daemon.configure(&mut command);
    command
        .current_dir(home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env_remove("TMUX")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_SUPERVISOR_SESSION_ID")
        .env_remove("AH_PARENT_SESSION_ID")
        .args(args)
        .stdin(std::process::Stdio::null());
    let started = Instant::now();
    let output = command.reliable_output().expect("spawn ah");
    assert!(
        started.elapsed() < COMMAND_BUDGET,
        "`ah {}` took {:?}",
        args.join(" "),
        started.elapsed()
    );
    output
}

/// An empty `ah session list` says on stderr that there are no sessions, and
/// where it looked; a filter that matched nothing is named; `--json` is
/// unchanged.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[test]
fn test_an_empty_session_list_says_so_on_stderr_and_names_where_it_looked() {
    let scratch = tempfile::tempdir().expect("create scratch dir");
    let home = scratch.path().join("h");
    std::fs::create_dir_all(&home).expect("create the test home");
    let daemon = PrivateDaemon::new(home.join("ah"));
    std::fs::create_dir_all(daemon.home()).expect("create the daemon home");
    let mut log = FailureLog::new("session_list_empty", "empty_list");
    log.note(&format!("daemon log: {}", daemon.log_file().display()));

    // 1. `--json` first: it also brings the private daemon up, and its output
    //    must stay the plain empty page with nothing on stderr.
    let json = run_ah(&daemon, &home, &["--json", "session", "list"]);
    log.output("--json session list", &json);
    assert!(
        json.status.success(),
        "`ah --json session list` must succeed on an empty daemon; log={}",
        log.path().display()
    );
    let page: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("`--json` stdout is JSON");
    assert_eq!(
        page["items"],
        serde_json::json!([]),
        "an empty daemon lists no items: {page}"
    );
    assert_eq!(page["total"], serde_json::json!(0), "{page}");
    let json_stderr = String::from_utf8_lossy(&json.stderr);
    assert!(
        !json_stderr.to_lowercase().contains("no sessions"),
        "`--json` must not add the human note to stderr: {json_stderr}"
    );

    // 2. Plain: empty stdout, exit 0, and a note naming the local daemon.
    let plain = run_ah(&daemon, &home, &["session", "list"]);
    log.output("session list", &plain);
    assert!(
        plain.status.success(),
        "an empty `ah session list` exits 0; log={}",
        log.path().display()
    );
    assert!(
        plain.stdout.is_empty(),
        "stdout carries rows only, so an empty list leaves it empty: {:?}",
        String::from_utf8_lossy(&plain.stdout)
    );
    let stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(
        stderr.contains("No sessions"),
        "an empty `ah session list` must say there are no sessions; log={}",
        log.path().display()
    );
    assert!(
        stderr.contains("local daemon") && stderr.contains("http://127.0.0.1:"),
        "the note must name the local daemon it asked, with its address: {stderr}"
    );
    assert!(
        !stderr.contains("--status"),
        "no filter was given, so the note names none: {stderr}"
    );

    // 3. A filter that matched nothing is named, so "nothing is running" is
    //    told apart from "there are no sessions".
    let filtered = run_ah(&daemon, &home, &["session", "list", "--status", "running"]);
    log.output("session list --status running", &filtered);
    assert!(
        filtered.status.success() && filtered.stdout.is_empty(),
        "a filter that matches nothing still exits 0 with an empty stdout; log={}",
        log.path().display()
    );
    let filtered_stderr = String::from_utf8_lossy(&filtered.stderr);
    assert!(
        filtered_stderr.contains("No sessions") && filtered_stderr.contains("--status running"),
        "the note must name the filter that matched nothing: {filtered_stderr}"
    );

    // 4. The same daemon named as a server (`--server <URL>`) is a target the
    //    caller chose, so the note says "the server" with that address rather
    //    than "the local daemon".
    let url = stderr
        .split_whitespace()
        .find(|word| word.starts_with("http://127.0.0.1:"))
        .map(|word| word.trim_end_matches('.'))
        .expect("the plain note carries the daemon's address")
        .to_string();
    let remote = run_ah(&daemon, &home, &["session", "list", "--server", &url]);
    log.output("session list --server <URL>", &remote);
    let remote_stderr = String::from_utf8_lossy(&remote.stderr);
    assert!(
        remote.status.success() && remote.stdout.is_empty(),
        "`ah session list --server {url}` on an empty daemon exits 0 with an empty stdout: \
         {remote_stderr}; log={}",
        log.path().display()
    );
    assert!(
        remote_stderr.contains(&format!("No sessions on the server at {url}"))
            && !remote_stderr.contains("local daemon"),
        "an explicitly named server is called a server, with its address: {remote_stderr}"
    );
}
