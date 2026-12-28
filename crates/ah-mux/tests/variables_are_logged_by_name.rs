// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Logs, spans and errors name the environment variables a pane is given and
//! never show their values. Everything down to `trace` is captured, for the
//! wrapper of `ah_mux::utils` and for a split of every backend that takes an
//! environment. The terminals are stand-ins that do nothing. With the same
//! stand-ins: a name that cannot stand in a shell command line is an error.

#![cfg(all(
    target_os = "linux",
    feature = "kitty",
    feature = "tilix",
    feature = "tmux",
    feature = "wezterm",
    feature = "zellij"
))]
#![allow(clippy::disallowed_methods)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use ah_mux::utils::build_env_wrapped_command;
use ah_mux::{
    KittyMultiplexer, TilixMultiplexer, TmuxMultiplexer, WezTermMultiplexer, ZellijMultiplexer,
};
use ah_mux_core::{CommandOptions, Multiplexer, MuxError, SplitDirection, WindowOptions};
use tracing::level_filters::LevelFilter;
use tracing_subscriber::fmt::format::FmtSpan;

const NAME: &str = "AH_PLANTED_NAME";
/// ` bash ` separates the variables from the command in the wrapped line, so
/// a value containing it is one a careless cut would leave in the log.
const VALUE: &str = "planted-one bash planted-two";

/// Every program a backend starts. It answers a version probe and otherwise
/// prints the id of a new pane.
const STAND_IN: &str = r#"#!/bin/sh
case "$*" in
*--version* | -V) echo "${0##*/} 20260331-000000-00000000" ;;
*) case "$0" in *zellij) echo terminal_7 ;; *) echo 7 ;; esac ;;
esac
"#;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// All that is logged while `action` runs, with the fields of every span.
fn log_of(action: impl FnOnce()) -> String {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::TRACE)
        .with_span_events(FmtSpan::FULL)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, action);
    let bytes = captured.0.lock().expect("log").clone();
    String::from_utf8(bytes).expect("a text log")
}

/// What is wrong with the log of `what`, without quoting it.
fn findings(what: &str, log: &str) -> Vec<String> {
    let mut findings = Vec::new();
    if log.contains("planted-") {
        findings.push(format!("{what} logs the value"));
    }
    // zellij takes the variables as its own and logs only that there are some.
    if what != "zellij" && !log.contains(NAME) {
        findings.push(format!("{what} does not log the name"));
    }
    findings
}

/// Split and return the outcome as text, the error included.
fn split(mux: &dyn Multiplexer) -> String {
    let result = mux.split_pane(
        None,
        Some(&"3".to_string()),
        SplitDirection::Vertical,
        None,
        &CommandOptions {
            env: Some(&[(NAME, VALUE)]),
            ..CommandOptions::default()
        },
        Some("true"),
    );
    format!("{result:?}")
}

/// A directory with the stand-ins, which is all of `PATH`.
fn stand_ins() -> tempfile::TempDir {
    let bin = tempfile::tempdir().expect("tempdir");
    for program in ["kitty", "tilix", "tmux", "wezterm", "zellij"] {
        ah_test_process_tree::write_executable(bin.path().join(program), STAND_IN)
            .expect("write a stand-in");
    }
    unsafe {
        std::env::set_var("PATH", bin.path());
        std::env::set_var("TMUX_TMPDIR", bin.path());
        std::env::remove_var("ZELLIJ_SESSION_NAME");
    }
    bin
}

/// A backend that would write a variable into a shell command line or script
/// opens no pane for a name that no shell assigns to, and says which it is.
/// tmux writes one for a large environment.
#[test]
#[serial_test::serial(env)]
fn a_name_that_no_shell_assigns_to_opens_no_pane() {
    let _bin = stand_ins();
    let long = "x".repeat(20_000);
    let env = [("AH_LONG", long.as_str()), ("A B", "1")];
    let options = CommandOptions {
        env: Some(&env),
        ..CommandOptions::default()
    };
    let window = WindowOptions {
        env: Some(&env),
        ..WindowOptions::default()
    };
    let pane = "3".to_string();
    let split = |mux: &dyn Multiplexer| {
        let direction = SplitDirection::Vertical;
        mux.split_pane(None, Some(&pane), direction, None, &options, Some("true"))
            .map(drop)
    };
    let tmux = TmuxMultiplexer::new().expect("tmux");
    let results = [
        ("tilix", split(&TilixMultiplexer::new().expect("tilix"))),
        (
            "wezterm",
            split(&WezTermMultiplexer::new().expect("wezterm")),
        ),
        ("tmux split", split(&tmux)),
        ("tmux window", tmux.open_window(&window).map(drop)),
        ("tmux respawn", tmux.respawn_pane(&pane, "true", &options)),
    ];
    for (about, result) in results {
        assert!(
            matches!(&result, Err(MuxError::ConfigurationError(text)) if text.contains("\"A B\"")),
            "{about}: {result:?}"
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn a_wrapped_command_logs_its_variables_by_name() {
    let log = log_of(|| {
        let line = build_env_wrapped_command("true", Some(&[(NAME, VALUE)])).expect("a valid name");
        assert!(line.contains(VALUE));
    });
    let findings = findings("the wrapper", &log);
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
#[serial_test::serial(env)]
fn a_split_logs_its_variables_by_name() {
    let bin = stand_ins();

    let kitty = KittyMultiplexer::with_socket_path("/nonexistent".to_string());
    let tmux = TmuxMultiplexer::new().expect("tmux");
    let backends: [Box<dyn Multiplexer>; 5] = [
        Box::new(kitty),
        Box::new(TilixMultiplexer::new().expect("tilix")),
        Box::new(tmux),
        Box::new(WezTermMultiplexer::new().expect("wezterm")),
        Box::new(ZellijMultiplexer::new().expect("zellij")),
    ];
    // Of every backend, so that one does not hide the others.
    let mut all = Vec::new();
    for mux in &backends {
        let mut outcome = String::new();
        let log = log_of(|| outcome = split(&**mux));
        if !outcome.starts_with("Ok") {
            all.push(format!("{} does not split", mux.id()));
        }
        all.extend(findings(mux.id(), &log));
        if outcome.contains("planted-") {
            all.push(format!("{} returns the value", mux.id()));
        }
    }

    // Programs that cannot be started: the error describes the command line.
    for program in ["kitty", "tilix", "tmux", "wezterm", "zellij"] {
        let file = bin.path().join(program);
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))
            .expect("make the stand-in unusable");
    }
    for mux in &backends {
        let mut outcome = String::new();
        let log = log_of(|| outcome = split(&**mux));
        if !outcome.starts_with("Err") {
            all.push(format!("{} splits without its program", mux.id()));
        }
        if outcome.contains("planted-") {
            all.push(format!("{}'s error has the value", mux.id()));
        }
        if log.contains("planted-") {
            all.push(format!("{} logs the value with its error", mux.id()));
        }
    }
    assert!(all.is_empty(), "{all:#?}");
}
