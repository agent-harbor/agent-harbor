// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the `ah session join <TARGET>` command (Stage 2 — local dispatch).
//!
//! `ah session join` is the liberal front door to attaching to a session. Its
//! single positional `<TARGET>` is classified by the pure
//! [`ah_cli::session_join::classify_target`] into a WebUI permalink /
//! `agent-harbor://` share link / bare id+`--token` / local name-or-id, and a
//! `LocalSession` classification is dispatched down the **unchanged**
//! `ah session view <ID>` follower path.
//!
//! These tests cover three seams:
//!
//! 1. **clap parsing** — the positional target, `--token`/`--st`, `--server`,
//!    `--mode`, `--read-only`, and the local passthrough flags all parse into
//!    [`SessionJoinArgs`].
//! 2. **classification dispatch** — the exact args→[`JoinFlags`] mapping the
//!    command performs routes a bare id to `LocalSession` and a `/s/…?st=` URL
//!    to `RemoteShare`, so `ah session join <local-id>` reaches the same
//!    follower path as `ah session view <local-id>`.
//! 3. **remote deferral** — the real `ah` binary, run against a `RemoteShare`
//!    target, fails with the honest "not yet implemented" message (the S3/S4
//!    arms are intentionally deferred).
//!
//! @tag session-sharing cli

use ah_process_output::ReliableOutput;
use std::path::PathBuf;

use ah_cli::session_cmd::{SessionCommands, SessionJoinArgs};
use ah_cli::session_join::{JoinFlags, JoinTarget, classify_target};
use ah_rest_api_contract::sharing::ShareMode;
use clap::Parser;

/// A tiny parser wrapper so `SessionJoinArgs` can be exercised through the real
/// clap `Subcommand` derive without pulling in the whole `ah` CLI tree.
#[derive(Parser)]
struct TestCli {
    #[command(subcommand)]
    cmd: SessionCommands,
}

/// Parse `ah <argv…>` into a [`SessionJoinArgs`], asserting the `join` arm.
fn parse_join(argv: &[&str]) -> SessionJoinArgs {
    let cli = TestCli::try_parse_from(argv).expect("clap should parse the join args");
    match cli.cmd {
        SessionCommands::Join(args) => args,
        _ => panic!("expected SessionCommands::Join, got a different variant"),
    }
}

/// Reproduce the exact args→[`JoinFlags`] mapping `handle_session_join` performs
/// (an explicit `--server` wins over the flattened `--remote-server`), so a
/// parsed [`SessionJoinArgs`] can be classified without the config/network layer.
fn flags_for(args: &SessionJoinArgs) -> JoinFlags {
    let server = args.rest.server.clone().or_else(|| args.rest.remote_server.clone());
    JoinFlags {
        token: args.token.clone(),
        server,
        mode: args.mode.map(Into::into),
    }
}

#[test]
fn parses_bare_local_id_into_target() {
    let args = parse_join(&["ah", "join", "my-session"]);
    assert_eq!(args.target, "my-session");
    assert_eq!(args.token, None);
    assert_eq!(args.rest.server, None);
    assert!(args.mode.is_none());
    assert!(!args.read_only);
    // Local passthrough defaults mirror `ah session view`.
    assert_eq!(args.session_socket, None);
    assert_eq!(args.id, None);
    assert!(!args.remote_via_daemon);
    assert_eq!(args.daemon_socket, None);
    assert_eq!(args.predict_threshold_ms, 15);
}

#[test]
fn parses_token_and_server_flags() {
    // `--token`/`--server` steer a bare id toward a share.
    let args = parse_join(&[
        "ah",
        "join",
        "01ABCSESSION",
        "--token",
        "tok123",
        "--server",
        "https://ah.example.com",
    ]);
    assert_eq!(args.target, "01ABCSESSION");
    assert_eq!(args.token.as_deref(), Some("tok123"));
    assert_eq!(args.rest.server.as_deref(), Some("https://ah.example.com"));

    // `--st` is a visible alias of `--token`.
    let aliased = parse_join(&["ah", "join", "01ABCSESSION", "--st", "tok999"]);
    assert_eq!(aliased.token.as_deref(), Some("tok999"));
}

#[test]
fn parses_full_permalink_positional() {
    let args = parse_join(&[
        "ah",
        "join",
        "https://ah.example.com/s/01ABCSESSION?st=tok123",
    ]);
    assert_eq!(
        args.target,
        "https://ah.example.com/s/01ABCSESSION?st=tok123"
    );
}

#[test]
fn parses_mode_and_read_only() {
    let args = parse_join(&[
        "ah",
        "join",
        "01ABCSESSION",
        "--mode",
        "drive",
        "--read-only",
    ]);
    assert_eq!(
        args.mode.map(Into::<ShareMode>::into),
        Some(ShareMode::Drive)
    );
    assert!(args.read_only);
}

#[test]
fn parses_local_passthrough_flags() {
    let args = parse_join(&[
        "ah",
        "join",
        "my-session",
        "--session-socket",
        "/run/ah/sess.sock",
        "--id",
        "exec-7",
        "--remote-via-daemon",
        "--daemon-socket",
        "/run/ah/daemon.sock",
        "--predict",
        "never",
        "--predict-threshold-ms",
        "42",
    ]);
    assert_eq!(
        args.session_socket,
        Some(PathBuf::from("/run/ah/sess.sock"))
    );
    assert_eq!(args.id.as_deref(), Some("exec-7"));
    assert!(args.remote_via_daemon);
    assert_eq!(
        args.daemon_socket,
        Some(PathBuf::from("/run/ah/daemon.sock"))
    );
    assert_eq!(args.predict_threshold_ms, 42);
}

#[test]
fn bare_id_classifies_to_local_session() {
    // The exact mapping the command performs must route a bare id to the local
    // follower path (i.e. the same target as `ah session view <id>`).
    let args = parse_join(&["ah", "join", "my-session"]);
    let flags = flags_for(&args);
    let target = classify_target(&args.target, &flags).expect("classify a bare id");
    assert_eq!(
        target,
        JoinTarget::LocalSession {
            name_or_id: "my-session".to_string()
        }
    );
}

#[test]
fn permalink_classifies_to_remote_share() {
    let args = parse_join(&[
        "ah",
        "join",
        "https://ah.example.com/s/01ABCSESSION?st=tok123",
    ]);
    let flags = flags_for(&args);
    let target = classify_target(&args.target, &flags).expect("classify a permalink");
    assert_eq!(
        target,
        JoinTarget::RemoteShare {
            base_url: Some("https://ah.example.com".to_string()),
            session_id: "01ABCSESSION".to_string(),
            token: "tok123".to_string(),
            mode_hint: None,
        }
    );
}

#[test]
fn bare_id_with_token_and_server_classifies_to_remote_share() {
    // `--server` (or `--remote-server`) supplies the origin for a token-based share.
    let args = parse_join(&[
        "ah",
        "join",
        "01ABCSESSION",
        "--st",
        "tok",
        "--remote-server",
        "https://rs.example.com",
        "--mode",
        "suggest",
    ]);
    let flags = flags_for(&args);
    let target = classify_target(&args.target, &flags).expect("classify id+token+server");
    assert_eq!(
        target,
        JoinTarget::RemoteShare {
            base_url: Some("https://rs.example.com".to_string()),
            session_id: "01ABCSESSION".to_string(),
            token: "tok".to_string(),
            mode_hint: Some(ShareMode::Suggest),
        }
    );
}

/// A `RemoteShare` target (a permalink) is a real, implemented path (S3 view /
/// S4 suggest+drive): running the `ah` binary against a permalink resolves the
/// capability token over the network. Pointed at an unreachable host it must fail
/// fast with a clear "could not reach the shared session" error and exit non-zero
/// — never silently succeed or hang.
#[test]
fn remote_share_target_reports_unreachable_server() {
    let home = tempfile::tempdir().expect("tempdir");
    let output = std::process::Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args([
            "session",
            "join",
            "https://ah.example.com/s/01ABCSESSION?st=tok123",
        ])
        .env("AH_HOME", home.path())
        .env("HOME", home.path())
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .reliable_output()
        .expect("run ah session join");

    assert!(
        !output.status.success(),
        "a remote share join against an unreachable server must exit non-zero; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("could not reach the shared session"),
        "expected the unreachable-server error on stderr, got:\n{stderr}"
    );
}
