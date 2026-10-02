// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M16** deliverable 2, at the one place only a subprocess can reach: the
//! **launch path's error handling**.
//!
//! # The gap this closes
//!
//! Census row LP04 replaced `run_raw_tls_mitm_launch`'s
//!
//! ```ignore
//! let session_trust = resolve_trust_class_from_flag_and_env(flag)?;
//! ```
//!
//! with `.unwrap_or_else(|_| SessionTrustClass::for_session(Absent))` and the whole
//! 673-test `llm-api-proxy` suite stayed green. The resolution *function* was by
//! then fully covered (row LP02b is CAUGHT); what had no probe at all was the
//! **call site that turns the floor's decision into a launch outcome**.
//!
//! That mutation is not "a typo falls back to a default". The resolver returns
//! `Err` in exactly two cases, and both are security decisions:
//!
//! - `Unknown` — a trust-class spelling this build does not know;
//! - `RelaxationUnderGrant` — a launcher asking for `trusted-local` while
//!   `AH_THIRD_PARTY_GRANT` marks the session as running under a third-party
//!   grant.
//!
//! Defaulting the **second** to `trusted-local` hands the session exactly the
//! relaxation the refusal exists to prevent: the floor's refusal becomes the
//! floor's bypass, and the agent gets the reversible response-path un-shield in a
//! session a third party can reach. Fail-open, in the one place it matters most.
//!
//! # Why this is a subprocess test and why it is cheap
//!
//! Reaching the call site means launching the binary. That used to be expensive
//! and non-deterministic, because the trust class was resolved ~150 lines into
//! `run_raw_tls_mitm_launch` — *after* it had generated a CA and written its
//! private key to `--out-dir`, spawned the capture-log task and bound the
//! notification socket. Moving the resolution to the **first statement** of that
//! function (which the same census row prompted) makes the refusal land before any
//! of it, so each refusing case costs one cheap process spawn and asserts a
//! stronger property than it otherwise could: **nothing was created.**
//!
//! # The two controls, and why "nothing was created" needs both
//!
//! *Nothing was created* is a count of an artefact that is absent, so it is
//! satisfied by a binary that creates nothing under any circumstances. Two
//! separate controls close that:
//!
//! - a **precedence** control (step 3) — the same invocation with only the trust
//!   class changed gets past this gate and is refused by the *later* `--route`
//!   check, which rules out "refuses everything" and pins the order
//!   trust class → `--route` → CA generation;
//! - an **artefact** control (step 4) — a launch that also supplies `--route`
//!   runs far enough to write exactly one `ca-key.pem`, mode `0600`. Without it
//!   the zero-entry assertions would be vacuous, because nothing in this file
//!   would ever have shown the launcher writing to `--out-dir` at all.
//!
//! The first version of the control asserted that an accepted class creates files
//! *without* supplying `--route`, and **failed** — not because the launcher never
//! writes, but because that invocation stops at the `--route` check first. That
//! failure is what produced the two-control split rather than one.

use std::process::Command;

/// The child command the launcher would run. Never reached in any case below —
/// every one of them must refuse first.
const CHILD: &str = "/bin/true";

fn launch(
    trust_class: &str,
    out_dir: &std::path::Path,
    grant: Option<&str>,
) -> std::process::Output {
    launch_with(trust_class, out_dir, grant, &[])
}

/// `extra` is appended before the `--` separator. Only the artefact-counting
/// positive control uses it, to supply the `--route` that lets the launch run far
/// enough to actually write something.
fn launch_with(
    trust_class: &str,
    out_dir: &std::path::Path,
    grant: Option<&str>,
    extra: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    cmd.args(["raw-tls-mitm-launch", "--origin", "127.0.0.1:8443"])
        .arg("--out-dir")
        .arg(out_dir)
        .args(["--secret-shield-mode", "on"])
        .args(["--shield-secret", "a-declared-secret-value-1234"])
        .args(["--session-trust-class", trust_class])
        .args(extra)
        .arg("--")
        .arg(CHILD);
    match grant {
        Some(v) => cmd.env("AH_THIRD_PARTY_GRANT", v),
        // Inherited env must not decide the answer, so the marker is explicitly
        // removed rather than merely not set.
        None => cmd.env_remove("AH_THIRD_PARTY_GRANT"),
    };
    cmd.output().expect("the launcher binary runs")
}

/// A refused trust class must fail the launch, and must do so **before** the
/// launcher creates anything.
#[test]
fn t_a_refused_trust_class_fails_the_launch_before_any_side_effect() {
    // ---- 1. the load-bearing case: relaxation under a grant ----
    //
    // This is the one a fail-open default would turn into a bypass.
    let dir = tempfile::tempdir().expect("tempdir");
    let out = launch("trusted-local", dir.path(), Some("1"));
    assert!(
        !out.status.success(),
        "asking for trusted-local under a grant MUST fail the launch; stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The refusal must be the trust-class one, not some unrelated failure — a test
    // that only checked the exit code would pass against a binary that cannot
    // start for any reason at all.
    assert!(
        stderr.contains("AH_THIRD_PARTY_GRANT") && stderr.contains("third-party-no-store"),
        "the refusal must name the marker and the required class, got: {stderr}"
    );

    // Nothing was created. The CA private key is the one that matters: before the
    // resolution was moved to the top of the launcher, a refused launch still left
    // one on disk.
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .expect("out dir readable")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        leftovers.is_empty(),
        "a refused launch left files behind: {leftovers:?}"
    );

    // ---- 2. an unrecognized spelling, with and without a grant ----
    for (spelling, grant) in [
        ("trusted_local", None),
        ("bogus", None),
        ("Trusted-Local", None),
        ("trusted-local-x", Some("1")),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = launch(spelling, dir.path(), grant);
        assert!(
            !out.status.success(),
            "{spelling:?} (grant={grant:?}) must fail the launch"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("unknown session trust class"),
            "{spelling:?} must be refused as unknown, got: {stderr}"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("readable").count(),
            0,
            "{spelling:?}: a refused launch left files behind"
        );
    }

    // ---- 3. the positive control, and the PRECEDENCE it pins ----
    //
    // Without a control, every assertion above is equally consistent with a binary
    // that refuses every invocation — which is exactly what "zero side effects on
    // refusal" is also satisfied by.
    //
    // The control is available here in an unusually strong form. None of the
    // invocations above supplies `--route`, which is a *later* required-argument
    // check in the same function. So each case above fails **both** the
    // trust-class gate and the `--route` check, and the same invocation with only
    // the trust class changed fails **only** the `--route` check. That pair is the
    // one fixture shape that can pin an ordering claim: an input failing both
    // checks, plus a control with everything else identical failing only the other
    // one.
    //
    // What it establishes, in order: the trust-class refusal precedes the
    // `--route` check, which itself precedes CA generation. So the trust class is
    // decided before the launcher validates its own arguments, let alone before it
    // writes a private key.
    let dir = tempfile::tempdir().expect("tempdir");
    let out = launch("third-party-no-store", dir.path(), Some("1"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "this invocation is missing --route, so it must still fail"
    );
    assert!(
        !stderr.contains("unknown session trust class")
            && !stderr.contains("refusing to run this session as"),
        "the strict class is always honourable and must not be refused: {stderr}"
    );
    assert!(
        stderr.contains("--route"),
        "with the trust class accepted, the NEXT check must be the one that speaks: {stderr}"
    );

    // And the mirror: the refused cases above must NOT have reached the `--route`
    // check, which is what makes this a precedence claim rather than two
    // independent refusals.
    let dir = tempfile::tempdir().expect("tempdir");
    let refused = launch("trusted-local", dir.path(), Some("1"));
    let refused_stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused_stderr.contains("--route"),
        "the trust-class refusal must win over the later --route check: {refused_stderr}"
    );

    // ---- 4. THE ARTEFACT-COUNTING POSITIVE CONTROL ----
    //
    // Everything above counts an artefact on the refusing side: zero entries in
    // `--out-dir`. That count is only evidence if a launch which is NOT refused
    // puts something there — otherwise "no CA private key was written on refusal"
    // is discharged by a binary that never writes one, which is the exact vacuity
    // the campaign standard names. Step 3's control shows a *later* check speaks,
    // which rules out "refuses everything" but not "writes nothing ever".
    //
    // So this one supplies `--route` as well, which is the last gate before
    // `create_dir_all` + `generate_ca` + `write_ca_to_dir`, and counts the key
    // itself. The launch is expected to fail afterwards (the child command does
    // not exist on every platform) and its exit status is deliberately NOT
    // asserted: the claim is about what reached the disk before the trust class
    // would have been consulted, not about the session succeeding.
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = launch_with(
        "third-party-no-store",
        dir.path(),
        Some("1"),
        &["--route", "api.anthropic.com=https://api.anthropic.com"],
    );
    let keys: Vec<String> = std::fs::read_dir(dir.path())
        .expect("out dir readable")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n == "ca-key.pem")
        .collect();
    assert_eq!(
        keys.len(),
        1,
        "a launch that passes the trust-class gate must write exactly one CA \
         private key, otherwise the zero-artefact assertions above are vacuous; \
         found {:?}",
        std::fs::read_dir(dir.path())
            .map(|d| d
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );
    // It is a private key, so its size is non-zero and — on unix — its mode is
    // owner-only. Both of those are what make leaving one behind on a refused
    // third-party launch the defect it is.
    let key = dir.path().join("ca-key.pem");
    assert!(
        std::fs::metadata(&key).expect("key metadata").len() > 0,
        "the CA private key must not be empty"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key).expect("key metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the CA private key must be owner-only");
    }
}
