// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `llm-api-proxy raw-tls-mitm-launch` started by hand starts no session under
//! a third-party grant (`specs/Sandbox-Profiles.md` § "Third-party grants in
//! this release"; `ah_config_types::third_party_launch`): the third-party
//! trust class, from `--session-trust-class third-party-no-store` or from the
//! grant marker, is refused by the profile it needs, before the launch
//! creates anything or starts its child, on the local path and on the remote
//! relay (`--remote-proxy`). The control: the same launch with the trusted
//! class gets past this refusal (and stops at the later `--route` check).

use ah_process_output::ReliableOutput;
use std::process::Command;

const REFUSED_V1: &str = "third_party_launch_refused: third_party_native_minimal_v1: this \
                          release can't start a session under a third-party grant.";

/// A child that leaves a mark when it runs; every refused launch must not
/// start it.
fn child(mark: &std::path::Path) -> Vec<String> {
    vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("echo started > '{}'", mark.display()),
    ]
}

fn local_launch(
    trust_class: Option<&str>,
    grant: bool,
    out_dir: &std::path::Path,
    mark: &std::path::Path,
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    cmd.args(["raw-tls-mitm-launch", "--origin", "127.0.0.1:8443"])
        .arg("--out-dir")
        .arg(out_dir);
    if let Some(class) = trust_class {
        cmd.args(["--session-trust-class", class]);
    }
    cmd.arg("--").args(child(mark));
    if grant {
        cmd.env("AH_THIRD_PARTY_GRANT", "1");
    } else {
        cmd.env_remove("AH_THIRD_PARTY_GRANT");
    }
    cmd.reliable_output().expect("the launcher binary runs")
}

fn relay_launch(out_dir: &std::path::Path, mark: &std::path::Path) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    cmd.arg("raw-tls-mitm-launch")
        .arg("--out-dir")
        .arg(out_dir)
        .args(["--remote-proxy", "https://127.0.0.1:9"])
        .arg("--remote-proxy-ca")
        .arg(out_dir.join("no-ca.pem"))
        .args(["--remote-proxy-ca-sha256", "00"])
        .arg("--remote-proxy-credential-fifo")
        .arg(out_dir.join("no-fifo"))
        .args(["--session-trust-class", "third-party-no-store"])
        .arg("--")
        .args(child(mark))
        .env_remove("AH_THIRD_PARTY_GRANT");
    cmd.reliable_output().expect("the launcher binary runs")
}

fn entries(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("out dir readable")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_third_party_launch_of_the_proxy_is_refused_before_anything_starts() {
    let cases: [(&str, Option<&str>, bool); 2] = [
        (
            "--session-trust-class third-party-no-store",
            Some("third-party-no-store"),
            false,
        ),
        ("AH_THIRD_PARTY_GRANT", None, true),
    ];
    for (what, class, grant) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let out_dir = dir.path().join("out");
        std::fs::create_dir_all(&out_dir).expect("out dir");
        let mark = dir.path().join("started");
        let out = local_launch(class, grant, &out_dir, &mark);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(REFUSED_V1),
            "{what}: the launch is refused, naming the profile: {stderr}"
        );
        assert!(
            !out.status.success() && !mark.exists(),
            "{what}: the launch succeeded or started its child: {stderr}"
        );
        assert!(
            entries(&out_dir).is_empty(),
            "{what}: the refusal precedes every side effect; found {:?}",
            entries(&out_dir)
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out dir");
    let mark = dir.path().join("started");
    let out = relay_launch(&out_dir, &mark);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(REFUSED_V1),
        "the remote relay is refused, naming the profile: {stderr}"
    );
    assert!(
        !out.status.success() && !mark.exists(),
        "the remote relay succeeded or started its child: {stderr}"
    );

    // The control: the trusted class gets past this refusal; with no
    // `--route` the launch stops at that later check, before its child.
    let dir = tempfile::tempdir().expect("tempdir");
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out dir");
    let mark = dir.path().join("started");
    let out = local_launch(Some("trusted-local"), false, &out_dir, &mark);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("third_party_launch_refused"),
        "a trusted-local launch is not refused for a grant: {stderr}"
    );
}
