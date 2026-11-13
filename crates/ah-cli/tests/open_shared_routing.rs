// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for `ah open` routing of `agent-harbor://shared/…` share links into the
//! terminal joiner (Session-Sharing "ah session join" S5).
//!
//! `ah open vim` accepts only `agent-harbor://` URLs and historically refused any
//! cross-machine host/token URL as "not supported locally". S5 carves out the
//! `shared/` action — an `agent-harbor://shared/<id>?st=<token>[&host=<origin>]`
//! link is a cross-machine session share, so it is routed to `ah session join`
//! (via [`ah_cli::session_cmd::join_from_open_url`]) BEFORE that generic bail. Every
//! other action keeps the local-only refusal unchanged.
//!
//! These assertions run the real `ah` binary and inspect its stderr to prove the
//! routing decision without a TTY-bound viewer: a `shared/` link reaches the
//! network resolve path (and fails with the joiner's own error), while a
//! non-`shared/` host/token URL still hits the original refusal.
//!
//! @tag session-sharing session-join cli

use ah_process_output::ReliableOutput;
use std::net::TcpListener;
use std::process::Command;

use assert_cmd::cargo::cargo_bin;

/// Run `ah open vim <uri>` in a throwaway `$AH_HOME`/`$HOME` with no ambient
/// remote-server configured, returning `(success, stderr)`.
fn run_open(uri: &str) -> (bool, String) {
    let home = tempfile::tempdir().expect("tempdir");
    let output = Command::new(cargo_bin("ah"))
        .args(["open", "vim", uri])
        .env("AH_HOME", home.path())
        .env("HOME", home.path())
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("NVIM_LISTEN_ADDRESS")
        .reliable_output()
        .expect("run ah open vim");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// An `agent-harbor://shared/<id>?st=<tok>&host=<origin>` link is routed to the
/// joiner: pointed at an unreachable origin it fails with the joiner's own
/// "could not reach the shared session" error — NOT the local-only host/token
/// refusal — proving it reached the network resolve path rather than the bail.
#[test]
fn shared_link_with_host_routes_to_joiner_and_reaches_network() {
    // A bound-then-dropped ephemeral port is (almost surely) closed, so the
    // resolve fails fast with a connection error.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let uri = format!("agent-harbor://shared/01ABCSESSION?st=tok&host=http://127.0.0.1:{port}");

    let (success, stderr) = run_open(&uri);
    assert!(
        !success,
        "join against an unreachable host must exit non-zero"
    );
    assert!(
        stderr.contains("could not reach the shared session"),
        "expected the joiner's unreachable-host error (routed to the join flow), got:\n{stderr}"
    );
    assert!(
        !stderr.contains("not supported locally"),
        "a shared/ link must NOT hit the generic host/token bail, got:\n{stderr}"
    );
}

/// An `agent-harbor://shared/<id>?st=<tok>` link with neither a `host=` param nor
/// a configured `remote-server` is routed to the joiner and fails with a clear
/// "no server origin" error — again, not the local-only refusal.
#[test]
fn shared_link_without_resolvable_origin_reports_clear_error() {
    let (success, stderr) = run_open("agent-harbor://shared/01ABCSESSION?st=tok");
    assert!(
        !success,
        "an unresolvable-origin share join must exit non-zero"
    );
    assert!(
        stderr.contains("no server origin for the shared session"),
        "expected the clear no-origin error, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("not supported locally"),
        "a shared/ link must NOT hit the generic host/token bail, got:\n{stderr}"
    );
}

/// A NON-`shared/` agent-harbor action carrying a token still hits the original
/// local-only refusal: only the `shared/` action gains cross-machine support.
#[test]
fn non_shared_token_url_still_refused_locally() {
    let (success, stderr) = run_open("agent-harbor://file/src/main.rs?token=abc");
    assert!(
        !success,
        "a non-shared host/token URL must still be refused"
    );
    assert!(
        stderr.contains("not supported locally"),
        "expected the unchanged local-only refusal for a non-shared action, got:\n{stderr}"
    );
}

/// A NON-`shared/` agent-harbor action carrying a `host=` param is likewise still
/// refused — the bail was not broadened, only the `shared/` action was carved out.
#[test]
fn non_shared_host_url_still_refused_locally() {
    let (success, stderr) = run_open("agent-harbor://open/foo?host=https://ah.example.com");
    assert!(!success, "a non-shared host URL must still be refused");
    assert!(
        stderr.contains("not supported locally"),
        "expected the unchanged local-only refusal for a non-shared action, got:\n{stderr}"
    );
}
