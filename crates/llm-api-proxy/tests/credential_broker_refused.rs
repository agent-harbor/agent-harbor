// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This release has no provider credential broker: `llm-api-proxy
//! credential-broker-serve` refuses before it reads its secret file or binds
//! anything, and `raw-tls-mitm-launch` refuses `--credential-broker` and
//! `--credential-broker-dir` in every trust class before the launch creates
//! anything. The controls: the same launch without a broker flag writes its CA
//! certificate, so the empty directories of the refused cases are not vacuous;
//! the broker's secret file is one the broker removes once it reads it.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Output};

/// What every refusal of this file says after the name of what asked.
const SENTENCE: &str = "this release has no provider credential broker.";

/// The last check before the launch writes its CA certificate, so a broker
/// flag is the only thing that stops the refused cases.
const ROUTE: [&str; 2] = ["--route", "api.test.local=https://127.0.0.1:1"];

fn refusal(named: &str) -> String {
    format!("credential_broker_refused: {named}: {SENTENCE}")
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// A `raw-tls-mitm-launch` with `extra` flags, the grant marker removed.
fn launch(out_dir: &Path, extra: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    cmd.args(["raw-tls-mitm-launch", "--origin", "127.0.0.1:8443"])
        .arg("--out-dir")
        .arg(out_dir)
        .args(extra)
        .args(ROUTE)
        .args(["--", "/bin/sh", "-c", "exit 0"])
        .env_remove("AH_THIRD_PARTY_GRANT");
    cmd.reliable_output().expect("the launcher binary runs")
}

#[cfg(unix)]
#[test]
fn credential_broker_serve_refuses_before_it_reads_or_binds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("broker");
    std::fs::create_dir(&dir).expect("handshake dir");
    // The broker zeroes and unlinks its secret file once it has read it, so a
    // file that is still there, unchanged, was not read.
    let secret = tmp.path().join("secret");
    std::fs::write(&secret, "not-a-credential").expect("secret file");
    // The port the command is told to bind is held here: a broker that got as
    // far as binding fails there and ends, so this test ends either way.
    let held = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
    let listen = held.local_addr().expect("held address").to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"))
        .args(["credential-broker-serve", "--listen", &listen, "--dir"])
        .arg(&dir)
        .arg("--secret-file")
        .arg(&secret)
        .env_remove("AH_THIRD_PARTY_GRANT")
        .reliable_output()
        .expect("the broker binary runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&refusal("credential-broker-serve")),
        "the command is refused, naming it: {stderr}"
    );
    assert!(!out.status.success(), "the command succeeded: {stderr}");
    assert_eq!(
        std::fs::read_to_string(&secret).ok().as_deref(),
        Some("not-a-credential"),
        "the secret file was read: {stderr}"
    );
    assert!(
        entries(&dir).is_empty() && !stderr.contains("bind the credential broker"),
        "the broker bound or published something: {:?}; {stderr}",
        entries(&dir)
    );
    drop(held);
}

#[test]
fn raw_tls_mitm_launch_refuses_the_broker_flags_in_every_trust_class() {
    let handshake = tempfile::tempdir().expect("tempdir");
    let handshake_dir = handshake.path().to_string_lossy().into_owned();
    let dir = handshake_dir.as_str();
    let cases: [(&str, Vec<&str>); 3] = [
        (
            "--credential-broker",
            vec!["--credential-broker", "127.0.0.1:1"],
        ),
        (
            "--credential-broker-dir",
            vec!["--credential-broker-dir", dir],
        ),
        (
            "--credential-broker and --credential-broker-dir",
            vec![
                "--credential-broker",
                "127.0.0.1:1",
                "--credential-broker-dir",
                dir,
            ],
        ),
    ];
    for class in [None, Some("trusted-local")] {
        for (named, flags) in &cases {
            let out_dir = tempfile::tempdir().expect("tempdir");
            let mut extra: Vec<&str> = flags.clone();
            if let Some(class) = class {
                extra.extend(["--session-trust-class", class]);
            }
            let out = launch(out_dir.path(), &extra);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(&refusal(named)),
                "class {class:?}, {named}: the launch is refused, naming the flag: {stderr}"
            );
            assert!(
                !out.status.success() && entries(out_dir.path()).is_empty(),
                "class {class:?}, {named}: the launch succeeded or created {:?}: {stderr}",
                entries(out_dir.path())
            );
        }
    }

    // The third-party class is refused too, by this release's refusal of every
    // launch under a third-party grant, which comes first.
    let out_dir = tempfile::tempdir().expect("tempdir");
    let out = launch(
        out_dir.path(),
        &[
            "--credential-broker-dir",
            dir,
            "--session-trust-class",
            "third-party-no-store",
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("third_party_launch_refused: third_party_native_minimal_v1")
            && !out.status.success()
            && entries(out_dir.path()).is_empty(),
        "the third-party class with a broker flag is refused before any effect: {stderr}"
    );

    // The control: without a broker flag the same launch writes its CA.
    let out_dir = tempfile::tempdir().expect("tempdir");
    let out = launch(out_dir.path(), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("credential_broker_refused")
            && entries(out_dir.path()).iter().any(|name| name == "ca.pem"),
        "without a broker flag the launch writes its CA certificate; got {:?}: {stderr}",
        entries(out_dir.path())
    );
    assert!(
        entries(handshake.path()).is_empty(),
        "no launch touched the handshake directory: {:?}",
        entries(handshake.path())
    );
}
