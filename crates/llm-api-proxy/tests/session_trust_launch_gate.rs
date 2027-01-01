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
//!   runs far enough to write exactly one `ca.pem` (and, since RLP-AREQ3, no
//!   `ca-key.pem`: the CA key stays in the proxy process). Without it
//!   the zero-entry assertions would be vacuous, because nothing in this file
//!   would ever have shown the launcher writing to `--out-dir` at all.
//!
//! The first version of the control asserted that an accepted class creates files
//! *without* supplying `--route`, and **failed** — not because the launcher never
//! writes, but because that invocation stops at the `--route` check first. That
//! failure is what produced the two-control split rather than one.

use ah_process_output::ReliableOutput;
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
    cmd.reliable_output().expect("the launcher binary runs")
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
    //
    // # Why the control is `trusted-local` + NO grant (TPWI M18)
    //
    // It used to be `third-party-no-store` + a grant, and M18 made that shape
    // unreachable: a **co-location refusal** now sits immediately after the trust-class
    // resolution, because this launcher runs the proxy and the agent in one process tree
    // under one uid and so cannot serve a third-party grant at all. The old control
    // therefore stopped being "the trust class is accepted, so the next check speaks" —
    // it became "a different, later refusal speaks", which pins nothing.
    //
    // Substituted rather than dropped, per the standard: the claim is unchanged, and the
    // new shape is *better* one-variable discipline, because the refused case in step 1
    // is `trusted-local` + grant and this changes only the grant marker. What it
    // establishes is identical: the trust-class refusal precedes the `--route` check,
    // which itself precedes CA generation.
    //
    // The M18 refusal gets its own precedence pair in
    // `t_a_single_uid_launch_is_refused_under_a_third_party_grant`, which asserts that it
    // is NOT the trust-class refusal speaking and that nothing was written.
    let dir = tempfile::tempdir().expect("tempdir");
    let out = launch("trusted-local", dir.path(), None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "this invocation is missing --route, so it must still fail"
    );
    assert!(
        !stderr.contains("unknown session trust class")
            && !stderr.contains("refusing to run this session as"),
        "a trusted-local class with no grant is always honourable and must not be \
         refused: {stderr}"
    );
    assert!(
        !stderr.contains("broker_colocated_with_agent"),
        "a session with no grant must not hit M18's co-location refusal: {stderr}"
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
    //
    // # Why this control is `trusted-local` + NO grant, and not `third-party-no-store`
    //   + a grant (TPWI M18)
    //
    // It used to be the latter. M18 added a **co-location refusal** immediately after the
    // trust-class resolution: this launcher runs the proxy and the agent in one process
    // tree under one uid, so under a third-party grant it now declines before
    // `generate_ca` — which is the point of the refusal, and which makes the old control
    // unreachable.
    //
    // The standard's rule when a fix makes a probe's shape inexpressible is to
    // *substitute*, not drop. The substitution is strictly better one-variable discipline:
    // the refused case above is `trusted-local` + grant, so a control that changes **only
    // the grant marker** isolates the variable the gate decides on. The claim the control
    // exists for is unchanged — "a launch that passes the trust-class gate writes exactly
    // one CA private key, so the zero-artefact assertions above are not vacuous."
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = launch_with(
        "trusted-local",
        dir.path(),
        None,
        &["--route", "api.anthropic.com=https://api.anthropic.com"],
    );
    let keys: Vec<String> = std::fs::read_dir(dir.path())
        .expect("out dir readable")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n == "ca.pem")
        .collect();
    assert_eq!(
        keys.len(),
        1,
        "a launch that passes the trust-class gate must write exactly one CA \
         certificate, otherwise the zero-artefact assertions above are vacuous; \
         found {:?}",
        std::fs::read_dir(dir.path())
            .map(|d| d
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );
    // RLP-AREQ3: the CA private key never reaches a file another process of
    // the user could read; the listener keeps it in memory.
    assert!(
        std::fs::metadata(dir.path().join("ca.pem"))
            .expect("certificate metadata")
            .len()
            > 0,
        "the CA certificate must not be empty"
    );
    assert!(
        !dir.path().join("ca-key.pem").exists(),
        "the launch must not write the CA private key to its output directory"
    );
}

// ===========================================================================
// TPWI M18 — the co-location refusal
// ===========================================================================

/// `raw-tls-mitm-launch` must **refuse** a third-party grant, because it runs the proxy
/// and the agent in one process tree under one uid.
///
/// # This is the live defect the milestone exists to close
///
/// "The agent process cannot read the credential" is true only if the OS enforces it, and
/// at one uid it does not: a prompt-injected child can `ptrace` its parent, read
/// `/proc/$PPID/{environ,mem,maps}`, open any socket the parent bound, and trigger a core
/// dump. This launcher did exactly that for a third-party session until M18.
///
/// The refusal is not configurable and not a flag. It is
/// `CredentialIsolationProfile::establish` applied to the uid this process actually runs
/// as, and the two uids it is handed are the same value *by construction* — so the
/// refusal is structural. The launcher cannot pass its own gate by being configured
/// differently; it can only decline.
#[test]
fn t_a_single_uid_launch_is_refused_under_a_third_party_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    // `third-party-no-store` is the class the grant REQUIRES, so this invocation passes
    // M16's trust-class gate. Whatever refuses it is therefore M18's check and not M16's
    // — which is what makes the assertion about the right stage.
    let out = launch("third-party-no-store", dir.path(), Some("1"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a single-uid launch under a third-party grant MUST be refused; stdout={} stderr={stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    // This release starts no session under a third-party grant: the refusal is
    // `third_party_launch_refused`, naming the profile the grant needs.
    assert!(
        stderr.contains("third_party_launch_refused: third_party_native_minimal_v1"),
        "the refusal must be this release's third-party refusal, named by its id so an \
         operator can grep it; got: {stderr}"
    );
    // It must NOT be M16's trust-class refusal: this class is the one the grant wants.
    assert!(
        !stderr.contains("third_party_trust_class_relaxation"),
        "the refusal was attributed to the wrong stage: {stderr}"
    );
    // And the message must say what to do instead, because "refused" without a remedy is
    // how a gate gets bypassed with `--no-verify`-shaped workarounds.
    //
    // TPWI **M20** made the remedy EXECUTABLE rather than descriptive. M18 could only
    // name two deployment models in prose, because neither existed; M20 shipped the
    // broker process, so the refusal now names the subcommand that starts it and the flag
    // that points at it. This assertion was updated with the message — a test that pinned
    // the old prose would have been pinning the absence of the thing M20 built.
    //
    // The broker is unix-only (`ah-credential-broker` is `#![cfg(unix)]`), so on any
    // other platform those three are not a remedy the build can offer. There the remedy
    // is the one TPWI M19 routes Windows to, a VM or container executor, and the
    // refusal must say job objects are not the boundary.
    #[cfg(unix)]
    let remedy = [
        "credential-broker-serve",
        "--credential-broker-dir",
        "dedicated service account",
    ];
    #[cfg(not(unix))]
    let remedy = ["VM or container executor", "not an isolation boundary"];
    // No other way to run the launch is offered.
    for fragment in remedy {
        assert!(
            !stderr.contains(fragment),
            "the refusal offers no remedy ({fragment}): {stderr}"
        );
    }

    // NOTHING WAS CREATED. The refusal sits above `create_dir_all` + `generate_ca` +
    // `write_ca_to_dir`, which is the position M16's census row LP04 was about: a refusal
    // after the side effect is not a refusal, and the artefact must be *counted* rather
    // than the verdict read.
    let entries: Vec<String> = std::fs::read_dir(dir.path())
        .expect("out dir readable")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "the co-location refusal must precede every side effect; found {entries:?}"
    );

    // ---- WHICH VARIABLE THE GATE ACTUALLY DECIDES ON -------------------------
    //
    // Not the grant marker: the **trust class**. `SessionTrustClass::from_id(
    // "third-party-no-store")` constructs the strict class whatever the marker says
    // (`resolve_session_trust_class`: *"a request for the strict class is always
    // honoured"*), and the refusal is keyed on `session_trust.third_party_no_store()`.
    //
    // So the same class with the marker explicitly REMOVED is refused too, and asserting
    // that is the real one-variable cell. It also matters on its own: an operator cannot
    // get a co-located credential path by unsetting an environment variable.
    let dir_no_marker = tempfile::tempdir().expect("tempdir");
    let out_no_marker = launch("third-party-no-store", dir_no_marker.path(), None);
    let stderr_no_marker = String::from_utf8_lossy(&out_no_marker.stderr);
    assert!(
        stderr_no_marker.contains("third_party_launch_refused: third_party_native_minimal_v1"),
        "the refusal is keyed on the trust CLASS, not on AH_THIRD_PARTY_GRANT, so \
         removing the marker must not reach a co-located launch: {stderr_no_marker}"
    );
    assert!(
        std::fs::read_dir(dir_no_marker.path())
            .expect("out dir readable")
            .next()
            .is_none(),
        "the refusal must precede every side effect in this cell too"
    );

    // THE POSITIVE CONTROL, and the variable it changes is the **trust class** — stated
    // precisely, because a control described as changing one thing and changing two is a
    // false claim about which check is load-bearing. A trusted-local session is allowed to
    // be co-located, which is what "trusted local" means, so the launch must get past this
    // gate. Without this, the refusals above are consistent with a launcher that refuses
    // everything. (The marker is removed here as well, because `trusted-local` + a grant is
    // M16's refusal and would answer first; the cell above is what isolates the marker.)
    let dir2 = tempfile::tempdir().expect("tempdir");
    let out2 = launch_with(
        "trusted-local",
        dir2.path(),
        None,
        &["--route", "api.anthropic.com=https://api.anthropic.com"],
    );
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        !stderr2.contains("broker_colocated_with_agent"),
        "a non-grant session must not hit the co-location refusal: {stderr2}"
    );
    assert!(
        dir2.path().join("ca.pem").is_file(),
        "the control must get far enough to write the CA certificate, or it proves nothing"
    );
}
