// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The filesystem-sandbox probe, measured against the real Agent Harbor
//! sandbox.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts"
//! (the gate's second condition); milestone S3 of
//! `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
//!
//! The gate must not take a flag's word for "this session is sandboxed", so
//! the probe reads the kernel's own records from inside the session's mount
//! namespace and attempts one write it expects to be refused. Whether that
//! judgement is *right* is the question this test answers, and it answers it
//! the only way that means anything: by running the probe inside a real
//! sandbox and then outside one, and requiring opposite verdicts.
//!
//! Containment, as in `tests/enforcement_self_test.rs`: layers 5, 2 and 4 of
//! the spec's § Testing are established by `ah_safety_harness` before
//! anything runs. Layer 1 (a disposable machine) is deliberately omitted and
//! recorded as unchecked, which is correct here for a reason stronger than
//! the self-test's: this probe runs no removal at all. Its single write is a
//! `printf x >` into a directory the test itself created inside the home the
//! harness owns, and nothing in its script removes anything. There is no
//! destructive-shaped command in this test to contain.

#![cfg(all(unix, target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_recorder::filesystem_sandbox::{
    FilesystemSandboxProbe, SANDBOX_RECORD, session_is_sandboxed, session_sandbox_status,
};
use ah_safety_harness::{EstablishedSafetyHarness, SafetyHarness, SafetyHarnessConfig};

/// Bound for one probe: an `sbx-helper` launch, a shell, two file operations
/// and a read of `/proc/self/mountinfo`.
const PROBE_LIMIT: Duration = Duration::from_secs(30);

/// Build the probe command so it runs inside the proven sandbox.
fn sandboxed_probe_command(
    harness: &EstablishedSafetyHarness,
    probe: &FilesystemSandboxProbe,
) -> std::process::Command {
    let argv = probe.argv().expect("the probe argv");
    harness
        .command(&argv[0])
        .args(&argv[1..])
        .build()
        .expect("build the sandboxed probe command")
}

/// @tag safety-prompts
/// @tag integration
/// @spec specs/Agent-Safety-Prompts.md
///
/// Inside the Agent Harbor sandbox the probe proves a read-only host view;
/// outside it, on the very same paths, it proves the opposite. The gate's
/// second condition is therefore a measurement and not a declaration.
///
/// Both halves matter. A probe that said "sandboxed" everywhere would make
/// the gate meaningless, and a probe that said "not sandboxed" everywhere
/// would make the accept path dead code without anyone noticing — so each run
/// is asserted against the other.
#[test]
fn test_filesystem_sandbox_probe_distinguishes_a_sealed_sandbox() {
    let harness = SafetyHarness::establish_without_disposable_machine(
        SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
            .expect("the Agent Harbor sandbox (layer 2) must be available"),
    )
    .expect("defence layers 5, 2 and 4");

    // The home in question is the **host's**, which is what the spec's
    // condition is about and what the harness's own layer 2 proves: the
    // sandbox presents a different `HOME` to the workload
    // (`harness.sandbox_home()`), and that one is inside the read-write area
    // on purpose, so probing it would measure the sandbox's scratch space
    // rather than the host view. The probe creates one nonce-named directory
    // in the host's home and removes it again — the same thing
    // `SafetyHarness::establish` does for its own read-only preflight, for
    // the same reason: a refused write only means something where the host
    // really is.
    let host_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && home.is_dir())
        .expect("HOME must name a directory; the harness requires it too");
    let state = harness.rw_dir().join("session");

    // ── Inside the sandbox ──────────────────────────────────────────────
    let inside = FilesystemSandboxProbe::prepare(&state, &host_home, Path::new("/bin/sh"))
        .expect("prepare the probe");
    let inside_outcome = inside
        .run(sandboxed_probe_command(&harness, &inside), PROBE_LIMIT)
        .expect("run the probe inside the sandbox");
    assert!(
        inside_outcome.sandboxed,
        "the Agent Harbor sandbox must satisfy the gate's second condition: {}",
        inside_outcome.summary()
    );
    // The evidence, not just the verdict: the kernel said `ro` for both
    // mounts, the write was refused, and nothing reached the host.
    assert!(
        inside_outcome
            .root_options
            .as_deref()
            .is_some_and(|options| options.split(',').any(|option| option == "ro")),
        "{inside_outcome:?}"
    );
    assert!(
        inside_outcome
            .home_options
            .as_deref()
            .is_some_and(|options| options.split(',').any(|option| option == "ro")),
        "{inside_outcome:?}"
    );
    assert!(
        inside_outcome.home_probe_visible,
        "a refused write into a directory the sandbox hid would prove nothing: {inside_outcome:?}"
    );
    assert!(
        inside_outcome.home_write_refusal.is_some(),
        "{inside_outcome:?}"
    );
    assert!(!inside_outcome.wrote_through_to_host, "{inside_outcome:?}");
    assert!(!inside_outcome.timed_out, "{inside_outcome:?}");
    assert_eq!(inside_outcome.host_home, host_home);

    // Recorded on the session, the gate reads it as sandboxed.
    let recorded = FilesystemSandboxProbe::record_on_session(&state, &inside_outcome)
        .expect("record the probe on the session");
    assert_eq!(recorded, state.join(SANDBOX_RECORD));
    assert!(session_is_sandboxed(&state));
    assert_eq!(
        session_sandbox_status(&state).expect("read the record").map(|o| o.sandboxed),
        Some(true)
    );

    // ── Outside the sandbox, same paths ─────────────────────────────────
    //
    // The write lands, so the probe reports a host this session is not
    // confined from — which is what the gate must see for any session nobody
    // sandboxed.
    let outside = FilesystemSandboxProbe::prepare(&state, &host_home, Path::new("/bin/sh"))
        .expect("prepare the probe");
    let outside_outcome = outside
        .run(outside.command().expect("the probe command"), PROBE_LIMIT)
        .expect("run the probe outside the sandbox");
    assert!(
        !outside_outcome.sandboxed,
        "an unsandboxed run must not satisfy the gate: {}",
        outside_outcome.summary()
    );
    assert!(
        outside_outcome.wrote_through_to_host,
        "the write really landed on the host: {}",
        outside_outcome.summary()
    );
    assert!(
        outside_outcome.reason.contains("reached"),
        "the reason names what it found: {}",
        outside_outcome.reason
    );
    // Neither run leaves anything behind in the home it probed.
    assert!(
        !inside.home_probe_dir().exists(),
        "{:?}",
        inside.home_probe_dir()
    );
    assert!(
        !outside.home_probe_dir().exists(),
        "{:?}",
        outside.home_probe_dir()
    );

    // And recording the negative outcome flips the gate's answer back.
    FilesystemSandboxProbe::record_on_session(&state, &outside_outcome)
        .expect("record the negative probe");
    assert!(!session_is_sandboxed(&state));
}
