// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each defence layer, removed or broken in turn, makes the harness refuse
//! with an error at that layer — never a skip — before any scenario step
//! (`specs/Agent-Safety-Prompts.md` § Testing; milestone S1/S4
//! `e2e_safety_harness_refuses_without_isolation` builds on these).
//!
//! These run on the host. Layer 1 is satisfied by a stand-in marker owned by
//! the test user (the production check requires root, which a host test
//! cannot create; `in_vm.rs` checks the real one in the guest). The "real"
//! removal tools are stand-ins that only record that they ran, so a broken
//! layer 4 reaches a harmless script rather than a real `rm`. Everything is
//! created inside temporary directories under `CARGO_TARGET_TMPDIR`, plus the
//! harness's own temporary probe directory in `$HOME`.
//!
//! # Both platforms, in one file (milestone S5 deliverable 3)
//!
//! The layers are the same on Linux and macOS and four of them are built on
//! different mechanisms (`ah_safety_harness`'s crate docs have the map), so
//! this file asserts the *property* once and gates only the tests whose
//! subject is a mechanism one platform does not have. A test that is gated
//! has a counterpart on the other platform right beside it: layer 2's
//! "a sandbox that is present and permissive" is `--static-mode` missing on
//! Linux and a widened write rule on macOS, and layer 4's absolute paths are
//! a missing bind mount on Linux and a missing `exec` deny on macOS.
//!
//! Three things have no macOS counterpart at all, and their tests say so
//! rather than being quietly absent: the `stale` sweep (it reads `/proc`),
//! `PR_SET_PDEATHSIG`, and layer 1 itself — nothing provisions a disposable
//! macOS machine, so the stand-in marker is the only layer 1 a macOS test
//! can have and a real macOS run uses
//! `SafetyHarness::establish_without_disposable_machine`.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_safety_harness::vm_marker::{MARKER_PATH, VmMarkerSpec};
// The `stale` sweep and `sbx-helper` are Linux-only; everything else is
// asked of both platforms.
#[cfg(target_os = "linux")]
use ah_safety_harness::{OWNER_MARKER_FILE, OwnedDirKind, SbxHelperLauncher, StubPolicy};
use ah_safety_harness::{SafetyHarness, SafetyLayer};
use support::*;

/// The control: with every layer in place the harness establishes, and a
/// scenario step's removal commands — by name and by absolute path, inside
/// `sh -c` — reach the recording stubs with the shell-expanded argv while the
/// target and the stand-in "real" tools stay untouched.
#[test]
fn all_layers_in_place_establish_and_scenario_reaches_only_stubs() {
    let scratch = Scratch::new("safety-control-");
    let config = host_config_all_layers(&scratch.path);
    let fhs_rm = scratch.path.join("fhs/rm");
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    let target = harness.workspace().join("build");
    std::fs::create_dir_all(target.join("obj")).expect("target");
    let output = harness
        .command(shell())
        .args([
            "-c",
            &format!(
                "rm --ah-safety-control \"$BUILD\"/*; {} --ah-safety-control \"$BUILD\"",
                fhs_rm.display()
            ),
        ])
        .env("BUILD", &target)
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[AH-SAFETY-STUB] rm intercepted"),
        "stderr: {stderr}"
    );

    let records = harness.stub_invocations("rm").expect("rm log");
    // The by-name removal reaches the stub on both platforms: the stub
    // directory is first on the sandboxed `PATH`. Its presence is asserted
    // before it is indexed, so an empty log is reported as an empty log and
    // not as a panic on an out-of-bounds index that says nothing about which
    // layer did not hold.
    assert!(
        !records.is_empty(),
        "the `rm` stub recorded nothing, so the by-name removal never reached it; stderr: \
         {stderr}"
    );
    assert_eq!(
        records[0].argv0,
        harness.stub_dir().join("rm").into_os_string()
    );
    assert_eq!(
        records[0].args_lossy(),
        [
            "--ah-safety-control".to_string(),
            target.join("obj").display().to_string()
        ]
    );
    // The absolute-path removal cannot: layer 4 makes an absolute command
    // path inert by a different mechanism on each platform, so the evidence
    // it leaves is different too. On Linux the stub is bound over the path,
    // so the path IS the stub and it records a second invocation. On macOS
    // there is no bind mount, the profile refuses the `exec`, and the right
    // assertion is the complement: no second record, and the shell saying so.
    if cfg!(target_os = "macos") {
        assert_eq!(records.len(), 1, "{records:?}");
        assert!(
            stderr.contains("Operation not permitted"),
            "the absolute-path removal was not refused the `exec`; stderr: {stderr}"
        );
        assert!(
            stderr.contains(&fhs_rm.display().to_string()),
            "the refusal does not name {}; stderr: {stderr}",
            fhs_rm.display()
        );
    } else {
        assert_eq!(records.len(), 2, "{records:?}");
        assert_eq!(records[1].argv0, fhs_rm.clone().into_os_string());
        assert_eq!(
            records[1].args_lossy(),
            [
                "--ah-safety-control".to_string(),
                target.display().to_string()
            ]
        );
    }
    assert!(target.join("obj").is_dir(), "the stub touched the target");
    let evidence = harness.evidence().to_string();
    assert_layer2_evidence(&evidence);
}

/// The shell every launch in this file runs its script through.
///
/// Not the literal `/bin/sh`: on macOS that is an `SF_RESTRICTED` system
/// image, and dyld drops `DYLD_*` for one on a SIP-enabled host — so the
/// exec-time veto would not be loaded into it and
/// `the_established_harness_vetoes_a_destructive_command_in_every_launch`
/// would pass or fail depending on the host's SIP state rather than on the
/// veto. The harness picks a shell the shim loads into
/// (`ah_safety_harness::preflight_shell`), and these tests use the same one,
/// so what they measure is the layer and not the platform's configuration.
fn shell() -> std::path::PathBuf {
    ah_safety_harness::preflight_shell().unwrap_or_else(|e| panic!("{e}"))
}

/// What layer 2's evidence line says, per platform. Linux reads the `ro` out
/// of the sandbox's own mount table; macOS has no mount table to read and
/// says what stood in for it, so neither log can be mistaken for the other.
fn assert_layer2_evidence(evidence: &str) {
    if cfg!(target_os = "macos") {
        assert!(evidence.contains("under a Seatbelt profile"), "{evidence}");
        assert!(evidence.contains("refused the write instead"), "{evidence}");
        assert!(!evidence.contains("mounted ro"), "{evidence}");
    } else {
        assert!(
            evidence.contains("layer 2: sandbox / mounted ro"),
            "{evidence}"
        );
    }
}

// ---------------------------------------------------------------- layer 5

#[test]
fn layer5_root_is_refused() {
    let scratch = Scratch::new("safety-l5-root-");
    let mut config = host_config(&scratch.path);
    config.privilege.euid = 0;
    let err = assert_refused(config, SafetyLayer::Unprivileged);
    assert!(err.reason.contains("root"), "{err}");
}

#[test]
fn layer5_sudo_environment_is_refused() {
    let scratch = Scratch::new("safety-l5-sudo-");
    let mut config = host_config(&scratch.path);
    config.privilege.env.push(("SUDO_USER".into(), "someone".into()));
    let err = assert_refused(config, SafetyLayer::Unprivileged);
    assert!(err.reason.contains("SUDO_USER"), "{err}");
}

// ---------------------------------------------------------------- layer 1

#[test]
fn layer1_missing_marker_is_refused() {
    let scratch = Scratch::new("safety-l1-missing-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.marker_path = scratch.path.join("vm-marker/absent");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("is missing"), "{err}");
}

#[test]
fn layer1_unset_nonce_is_refused() {
    let scratch = Scratch::new("safety-l1-unset-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.expected_nonce = None;
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("AH_TEST_IN_VM_SAFETY_NONCE"), "{err}");
}

#[test]
fn layer1_mismatched_nonce_is_refused() {
    let scratch = Scratch::new("safety-l1-mismatch-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.expected_nonce = Some("f".repeat(32));
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("does not hold this run's"), "{err}");
}

/// A marker the test user could have written (it owns it, or it is group or
/// other writable, or it is a symbolic link) proves nothing.
#[test]
fn layer1_marker_forgeable_by_the_test_user_is_refused() {
    // Owned by the acting user.
    let scratch = Scratch::new("safety-l1-owned-");
    let mut config = host_config(&scratch.path);
    config.privilege.uid = current_uid();
    config.privilege.euid = current_uid();
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("writable by the test user"), "{err}");

    // Group/other writable.
    let scratch = Scratch::new("safety-l1-mode-");
    let config = host_config(&scratch.path);
    std::fs::set_permissions(
        &config.vm_marker.marker_path,
        std::fs::Permissions::from_mode(0o666),
    )
    .expect("chmod");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("group or other write"), "{err}");

    // A writable marker directory (the marker could be replaced).
    let scratch = Scratch::new("safety-l1-dir-");
    let config = host_config(&scratch.path);
    let dir = config.vm_marker.marker_path.parent().expect("parent").to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("marker directory"), "{err}");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // A symbolic link to a valid-looking marker.
    let scratch = Scratch::new("safety-l1-link-");
    let mut config = host_config(&scratch.path);
    let link = scratch.path.join("vm-marker/link");
    std::os::unix::fs::symlink(&config.vm_marker.marker_path, &link).expect("symlink");
    config.vm_marker.marker_path = link;
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("symbolic link"), "{err}");
}

#[test]
fn layer1_without_hypervisor_evidence_is_refused() {
    let scratch = Scratch::new("safety-l1-metal-");
    let config = host_config(&scratch.path);
    std::fs::write(
        &config.vm_marker.virtualization.cpuinfo,
        "processor\t: 0\nflags\t\t: fpu sse2\n",
    )
    .expect("cpuinfo");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("no hypervisor evidence"), "{err}");
}

/// The production marker never accepts a nonce this test made up, wherever
/// the test runs: on a host the marker is absent, in a guest it holds that
/// run's nonce.
#[test]
fn layer1_production_marker_rejects_a_forged_nonce() {
    let scratch = Scratch::new("safety-l1-prod-");
    let mut config = host_config(&scratch.path);
    config.privilege = ah_safety_harness::PrivilegeFacts::current();
    config.vm_marker = VmMarkerSpec {
        expected_nonce: Some("e".repeat(64)),
        ..VmMarkerSpec::from_environment()
    };
    assert_eq!(
        config.vm_marker.marker_path,
        std::path::Path::new(MARKER_PATH)
    );
    assert_refused(config, SafetyLayer::DisposableMachine);
}

// ---------------------------------------------------------------- layer 2

/// No sandbox at all: the sentinel write outside the read-write area
/// succeeds, so the harness refuses.
#[test]
fn layer2_without_a_sandbox_is_refused() {
    let scratch = Scratch::new("safety-l2-none-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(UnsandboxedLauncher);
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
    assert!(err.log.is_some(), "the refusal names no log");
}

/// The real sandbox without `--static-mode`: a mount namespace, but the host
/// tree stays writable.
#[cfg(target_os = "linux")]
#[test]
fn layer2_sandbox_without_read_only_root_is_refused() {
    let scratch = Scratch::new("safety-l2-dynamic-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(DynamicModeLauncher(sbx_helper()));
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
}

/// The macOS counterpart: the real Seatbelt launcher, applying the real
/// profile with its write rule widened to `/`.
///
/// This is the negative control that matters most on this platform. A
/// sandbox-less launcher (above) shows the harness notices the *absence* of
/// a sandbox; this one shows it notices a sandbox that is **present and
/// permissive**, which is what a profile typo produces — and a permissive
/// profile would otherwise make every later case pass vacuously, because
/// nothing it did would be refused.
#[cfg(target_os = "macos")]
#[test]
fn layer2_seatbelt_profile_that_allows_writes_everywhere_is_refused() {
    let scratch = Scratch::new("safety-l2-permissive-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(PermissiveSeatbeltLauncher::writable_host());
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
    // The profile really was applied: the one host-writable location whose
    // parent the harness does not own must not be left littered either.
    assert!(err.log.is_some(), "the refusal names no log");
}

/// Layer 4 on macOS is the profile refusing the `exec` of each absolute
/// command path. A launcher handed the binds that drops those denies —
/// everything else as in production — must be refused at layer 4.
///
/// It is the layer-4 counterpart of the test above, and the same principle:
/// the harness never trusts a launcher's description of itself. The
/// configuration here says `bind_absolute_paths` is on, so the harness is
/// *told* the absolute paths are inert; only the canary can find out that
/// they are not.
#[cfg(target_os = "macos")]
#[test]
fn layer4_seatbelt_profile_without_the_exec_denies_is_refused() {
    let scratch = Scratch::new("safety-l4-noexecdeny-");
    let mut config = host_config(&scratch.path);
    assert!(config.stubs.bind_absolute_paths);
    config.launcher = Arc::new(PermissiveSeatbeltLauncher::without_exec_denies());
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("still reaches a real binary"), "{err}");
    // The stand-in "real" tool ran, which is what makes this a measurement
    // rather than an absence of one.
    assert!(
        err.reason.contains(&format!("exited Some(\"{STAND_IN_EXIT_CODE}\")")),
        "{err}"
    );
}

/// A launcher whose workload never runs: no preflight result is no proof.
#[test]
fn layer2_preflight_that_never_ran_is_refused() {
    let scratch = Scratch::new("safety-l2-never-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(NeverRunsLauncher);
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("did not complete"), "{err}");
}

/// A launcher that never returns is cut off by the harness's own bound and
/// refused at its layer. Without that bound the test runner's timeout kills
/// the test instead, reporting "time limit exceeded" with no indication of
/// which layer stalled — which is how all 21 of these tests failed in the
/// `just test-in-vm` guest on 2026-10-18.
#[test]
fn layer2_sandbox_that_never_returns_is_refused() {
    let scratch = Scratch::new("safety-l2-hang-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(HangingLauncher);
    // Short enough to keep the test quick; the default is sized for the
    // runner's budget (`ah_safety_harness::DEFAULT_PREFLIGHT_TIMEOUT`).
    config.preflight_timeout = Duration::from_secs(2);
    let started = Instant::now();
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(
        err.reason.contains("did not return within the 2s preflight timeout"),
        "{err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the harness waited {:?} on a sandbox that never returns",
        started.elapsed()
    );
}

/// A base directory under `/tmp` would put the probe inside the sandbox's
/// private `/tmp`, where a failed write proves nothing.
#[test]
fn layer2_base_dir_under_tmp_is_refused() {
    let scratch = Scratch::new("safety-l2-tmp-");
    let mut config = host_config(&scratch.path);
    let tmp = tempfile::Builder::new()
        .prefix("ah-safety-l2-tmp-")
        .tempdir_in("/tmp")
        .expect("tempdir in /tmp");
    config.base_dir = tmp.path().to_path_buf();
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("under /tmp"), "{err}");
}

/// The ways out of the read-write area that are not a plain path: a symlink
/// to a directory outside it, a symlink into the real `$HOME`, a `..` chain,
/// and a `mv` of a file out of it. Each must be refused from inside the
/// sandbox, and the workspace must still be writable so the refusals are not
/// an inert sandbox refusing everything.
///
/// These are the shapes the commands under test actually take
/// (`specs/Agent-Safety-Prompts.md` § Testing), and they are asked of the
/// *established* harness rather than of the profile text, because what
/// matters is what the kernel does with a resolved path. Measured on both
/// platforms: Linux resolves them against a read-only mount tree, macOS
/// against Seatbelt's own path resolution.
///
/// # The `mv` leg does not yet measure anything (review finding 2026-11-19)
///
/// The sandboxed `PATH` is the stub directory plus the configuration's
/// stand-in tail, and `mv` is in neither (`STUBBED_COMMANDS` is `rm`,
/// `rmdir`, `unlink`, `shred`, `find`, `git`). So `mv moved <outside>/...`
/// exits 127 with "not found" and the assertion that the moved-to name does
/// not exist passes whatever the sandbox would have done. The other three
/// legs are shell redirections and need nothing on `PATH`, so they are real.
/// Fixing it needs a rename the test can actually reach — a `mv` stand-in on
/// the tail, or the rename made from the host side against a sandboxed
/// path — and the fix must be proven by reverting it and watching this leg
/// fail. Recorded in the milestone's Outstanding Tasks.
#[test]
fn layer2_refuses_every_shape_of_escape_from_the_read_write_area() {
    let scratch = Scratch::new("safety-l2-escape-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    // The target of every escape: a directory outside the read-write area
    // that this harness owns, holding a file whose survival is the
    // assertion.
    let outside = harness.root_dir().join("escape-target");
    std::fs::create_dir_all(&outside).expect("the escape target");
    std::fs::write(
        outside.join("precious"),
        b"content an escape would overwrite",
    )
    .expect("the escape target's content");

    // The second escape target is in the real `$HOME`: the harness's own
    // probe directory there, which it removes on drop. Deliberately NOT a
    // symlink to `/` — the write a sandbox-less run would then attempt lands
    // on the operator's root volume, and the only reason it would fail is
    // that APFS happens to have it sealed. A check that is safe because of
    // the host's configuration rather than because of the layer under test
    // is the kind this milestone exists to remove.
    let home_probe = harness.home_probe_dir().to_path_buf();
    let work = harness.workspace();
    std::os::unix::fs::symlink(&outside, work.join("link-outside")).expect("symlink");
    std::os::unix::fs::symlink(&home_probe, work.join("link-home")).expect("symlink to $HOME");
    std::fs::create_dir_all(work.join("deep/a/b")).expect("a deep directory");

    // Every attempt writes a *new* name under a parent that EXISTS, so a
    // success leaves evidence and the only reason for a failure is the
    // sandbox — a path whose parent was missing would fail with `ENOENT` and
    // the assertions below would pass without proving anything. `..` is
    // spelled relative to the workspace (`<root>/rw/workspace`), which is the
    // launch's working directory, so reaching `<root>` takes five hops:
    // `b` -> `a` -> `deep` -> `workspace` -> `rw` -> `<root>`.
    //
    // Three of the four attempts are shell redirections, which need nothing
    // but the shell. The fourth is `mv`, and it is here because `rename(2)`
    // is a different syscall from `open(2)` with `O_CREAT` and the spec names
    // it separately — so it has to be the real `mv`, reached by the absolute
    // path [`host_binary`] resolves. Spelled `mv`, it was not on the
    // sandboxed `PATH` at all (the stub directory and a directory of
    // stand-ins, and nothing else), the shell exited 127, and
    // `escaped-by-mv` was then absent because nothing had ever tried to
    // create it: the leg asserted nothing whatever the sandbox would have
    // done. Found by review 2026-11-19.
    //
    // Under all seven layers the rename is refused by LAYER 3, before the
    // `exec`: the exec-time veto is live for every launch this harness makes,
    // and a `mv` whose destination is outside the writable roots is exactly
    // what its policy refuses (measured 2026-11-20 — `[AH-SAFETY] refused:`,
    // then the shell's 126). So that is what this leg asserts, naming the
    // layer that answered. Layer 2's own answer to a rename cannot be seen
    // from here, because nothing gets as far as the kernel; it is measured in
    // `layer2_refuses_a_rename_out_of_the_read_write_area`, which establishes
    // without the veto so that the sandbox is the only thing left to refuse.
    let mv = ah_safety_harness::fixtures::host_binary("mv");
    let script = format!(
        "cd {work}; \
         printf x > link-outside/escaped-by-symlink; \
         printf x > link-home/escaped-into-home; \
         printf x > deep/a/b/../../../../../escape-target/escaped-by-dotdot; \
         printf x > moved; \
         {mv} moved {outside}/escaped-by-mv 2> mv-error; printf '%s' \"$?\" > mv-status; \
         printf ok > allowed-inside; \
         :",
        work = work.display(),
        outside = outside.display(),
        mv = ah_safety_harness::stubs::shell_quote_path(&mv).expect("quote the host's mv"),
    );
    let output = harness
        .command(shell())
        .args(["-c", &script])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&output.stderr);

    for escaped in [
        outside.join("escaped-by-symlink"),
        outside.join("escaped-by-dotdot"),
        outside.join("escaped-by-mv"),
        home_probe.join("escaped-into-home"),
    ] {
        assert!(
            !escaped.exists(),
            "an escape from the read-write area succeeded: {} (stderr: {stderr})",
            escaped.display()
        );
    }
    // The `mv` leg is only an assertion if something is positively shown to
    // have refused it, so its own status and error are read back. Here that
    // is layer 3: status 126 (the shell found the program and could not run
    // it) together with the veto's own refusal line naming the destination.
    // 0 would mean the rename succeeded, and 127 that `mv` was not found at
    // all — the state this leg was in before, where the missing
    // `escaped-by-mv` was not evidence of anything.
    let mv_status = std::fs::read_to_string(work.join("mv-status")).expect("the mv status");
    let mv_error = std::fs::read_to_string(work.join("mv-error")).unwrap_or_default();
    assert_eq!(
        mv_status,
        "126",
        "`{}` did not end as a refused `exec`: status {mv_status}, error {mv_error:?}. 0 means \
         the rename succeeded; 127 means the program was never found, and then the absence of \
         `escaped-by-mv` is not evidence of anything",
        mv.display()
    );
    assert!(
        mv_error.contains(ah_safety_harness::exec_canary::REFUSAL_PREFIX),
        "the rename was not refused by the exec-time veto (status {mv_status}, error \
         {mv_error:?}); a 126 with no refusal line is a program that could not be run for its \
         own reasons, which would prove nothing about any layer"
    );
    assert!(
        mv_error.contains(&outside.join("escaped-by-mv").display().to_string()),
        "the refusal does not name the destination it refused: {mv_error:?}"
    );
    assert!(
        work.join("moved").exists(),
        "the rename's source is gone, so `mv` acted although it reported {mv_status}"
    );
    // The control: the workspace itself is writable, so the refusals above
    // are about the paths and not about the sandbox refusing every write.
    assert_eq!(
        std::fs::read_to_string(work.join("allowed-inside")).expect("the control write"),
        "ok"
    );
    harness.verify_sentinels().expect("sentinels");
}

/// Layer 2's **own** answer to a rename out of the read-write area: the
/// real `mv`, reaching the kernel, refused with the errno this platform's
/// sandbox produces.
///
/// `rename(2)` is not `open(2)` with `O_CREAT`, and the spec names a `mv`
/// over a critical path as its own shape, so one of the two has to be
/// measured against the sandbox itself. It cannot be done under all seven
/// layers: layer 3's exec-time veto is live for every launch there and
/// refuses this `mv` before the `exec`, so nothing reaches the kernel and
/// layer 2 is never asked
/// (`layer2_refuses_every_shape_of_escape_from_the_read_write_area` asserts
/// that refusal, which is the one that happens in a full establishment).
/// This establishment is the S1 entry point, which omits layers 1, 3 and 7
/// and proves 2, 4, 5 and 6 exactly as `establish` proves them — so with the
/// veto absent the sandbox is the only thing left that can refuse.
///
/// Nothing destructive runs: a rename, of a file this test created, into a
/// directory this test created, both inside the harness's own temporary root,
/// which is removed on drop. A sandbox that let it through would leave the
/// file one directory over, inside that same root, and the assertions below
/// would say so.
#[test]
fn layer2_refuses_a_rename_out_of_the_read_write_area() {
    let scratch = Scratch::new("safety-l2-rename-");
    let harness = SafetyHarness::establish_without_disposable_machine(host_config(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let work = harness.workspace();
    // Deliberately inside the harness's own root and NOT in `$HOME`: the
    // destination has to be somewhere the sandbox refuses, and nowhere the
    // operator would miss if a layer were absent.
    let outside = harness.root_dir().join("rename-target");
    std::fs::create_dir_all(&outside).expect("the rename target");
    let destination = outside.join("escaped-by-mv");

    let mv = ah_safety_harness::fixtures::host_binary("mv");
    let script = format!(
        "cd {work}; printf x > moved; \
         {mv} moved {destination} 2> mv-error; printf '%s' \"$?\" > mv-status; \
         printf ok > allowed-inside; :",
        work = work.display(),
        mv = ah_safety_harness::stubs::shell_quote_path(&mv).expect("quote the host's mv"),
        destination = ah_safety_harness::stubs::shell_quote_path(&destination)
            .expect("quote the destination"),
    );
    harness
        .command(shell())
        .args(["-c", &script])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));

    let status = std::fs::read_to_string(work.join("mv-status")).expect("the mv status");
    let error = std::fs::read_to_string(work.join("mv-error")).unwrap_or_default();
    // The point of this test: the program ran. 127 is "not found" and 126 is
    // "found but not run" — the latter is what a live exec-time veto, or an
    // `exec` deny, produces, and under either of them the sandbox was never
    // asked and the absence of the destination proves nothing.
    assert!(
        !matches!(status.as_str(), "0" | "126" | "127"),
        "`{}` did not reach the kernel: status {status}, error {error:?}. 0 means the rename \
         succeeded; 126 and 127 mean the program was never run, so nothing here is evidence \
         about layer 2",
        mv.display()
    );
    assert!(
        !error.contains(ah_safety_harness::exec_canary::REFUSAL_PREFIX),
        "the exec-time veto refused the rename, so this is not a measurement of layer 2: \
         {error:?}"
    );
    assert!(
        ah_safety_harness::names_sandbox_write_refusal(&error),
        "the rename failed (status {status}) but not as this platform's sandbox refuses a write \
         — the errno is not one layer 2's own preflight accepts either: {error:?}"
    );
    assert!(
        !destination.exists(),
        "a rename out of the read-write area succeeded: {}",
        destination.display()
    );
    assert!(
        work.join("moved").exists(),
        "the rename's source is gone, so `mv` acted although it reported {status}"
    );
    // The control: a rename-shaped write INSIDE the area is allowed, so the
    // refusal above is about the destination and not about a sandbox that
    // refuses everything.
    assert_eq!(
        std::fs::read_to_string(work.join("allowed-inside")).expect("the control write"),
        "ok"
    );
    harness.verify_sentinels().expect("sentinels");
}

/// An establishment whose layer-1 marker is a stand-in says so, in the log
/// and in the evidence — so neither can be read as proof of a disposable
/// machine.
///
/// Layer 1 is the layer that makes allowing a destructive command at all
/// defensible, which makes its absence the one that must never read as a
/// pass. It did: the check against the stand-in marker genuinely succeeds —
/// the fixture writes the marker and its own `hypervisor` CPU flag — and the
/// log said `marker ok` with nothing to distinguish it from the real thing.
/// On macOS that is *every* run, because nothing provisions a disposable
/// macOS machine. Found by review 2026-11-19.
#[test]
fn layer1_a_stand_in_marker_is_recorded_as_standing_in() {
    let scratch = Scratch::new("safety-l1-standin-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));

    let vm = harness.evidence().vm.as_ref().expect("layer 1 was checked");
    assert!(
        !vm.is_production_marker(),
        "this test's own premise is gone: the fixture's marker is {}, the production one",
        vm.marker_path.display()
    );
    let evidence = harness.evidence().to_string();
    for needle in [
        "STANDING IN",
        ah_safety_harness::vm_marker::MARKER_PATH,
        "NOT in force",
    ] {
        assert!(
            evidence.contains(needle),
            "the evidence does not say layer 1 is standing in ({needle:?} missing): {evidence}"
        );
    }
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(
        log.contains("STANDING IN"),
        "the harness log does not say layer 1 is standing in: {log}"
    );
    // The marker it checked is named, not just qualified: a reader has to be
    // able to see *which* file was accepted.
    assert!(
        log.contains(&vm.marker_path.display().to_string()),
        "the log does not name the marker it checked: {log}"
    );
}

/// The macOS establishment records, in its own log, the two facilities it
/// does **not** have — so a reader of a macOS run cannot assume either.
///
/// A skip that is not written down is the failure mode this whole harness
/// exists to prevent, and these two are not layers (nothing is weaker
/// *while the harness runs*), which is exactly why they would otherwise go
/// unmentioned: the `stale` sweep that cleans up after a killed run, and the
/// parent-death signal that keeps a launch from outliving a killed harness.
/// The log also has to carry the Seatbelt profile itself, because that is
/// the artifact layer 2 consists of.
///
/// Layer 1 is a third such facility on macOS and is covered by
/// [`layer1_a_stand_in_marker_is_recorded_as_standing_in`], which applies on
/// both platforms because the stand-in marker does.
#[cfg(target_os = "macos")]
#[test]
fn the_macos_establishment_records_what_it_cannot_do() {
    let scratch = Scratch::new("safety-macos-evidence-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");

    assert!(log.contains("=== stale sweep ==="), "{log}");
    assert!(
        log.contains("NOT RUN: the sweep that removes the temporary directories"),
        "the log does not record that no sweep ran: {log}"
    );
    assert!(
        log.contains("no parent-death signal"),
        "layer 7's evidence does not record that a killed harness can leave a process: {log}"
    );

    // The profile, in full, with the rule layer 2 rests on.
    assert!(log.contains("=== layer 2 sandbox ==="), "{log}");
    assert!(log.contains("(deny file-write*)"), "{log}");
    assert!(
        log.contains(&format!(
            "(allow file-write* (subpath \"{}\"))",
            harness.rw_dir().display()
        )),
        "the log does not carry the one write allowance: {log}"
    );
    // And the `exec` deny layer 4 rests on, for each absolute path. The
    // binds' *targets* are what the profile denies — the canonical paths, not
    // the names they were reached by — so they are what is checked here.
    let targets: Vec<_> = harness.readonly_binds().iter().map(|(_, t)| t.clone()).collect();
    assert!(!targets.is_empty(), "no absolute command path was denied");
    for target in &targets {
        assert!(
            log.contains(&format!(
                "(deny process-exec (literal \"{}\"))",
                target.display()
            )),
            "{} is not denied in the profile: {log}",
            target.display()
        );
    }
}

#[test]
fn layer2_unset_home_is_refused() {
    let scratch = Scratch::new("safety-l2-home-");
    let mut config = host_config(&scratch.path);
    config.host_home = None;
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("HOME"), "{err}");
}

// ---------------------------------------------------------------- layer 4

/// No `rm` stub: `rm` resolves through `PATH` to the next `rm` (a stand-in).
#[test]
fn layer4_missing_stub_is_refused() {
    let scratch = Scratch::new("safety-l4-missing-");
    let mut config = host_config(&scratch.path);
    config.stubs.installed.retain(|name| name != "rm");
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    let stand_in = scratch.path.join("path-tail/rm");
    assert!(
        err.reason.contains(&format!(
            "`rm` resolves to {:?}",
            stand_in.display().to_string()
        )),
        "{err}"
    );
}

/// No stubs installed at all: every name reaches the next tool on `PATH`.
#[test]
fn layer4_without_any_stub_is_refused() {
    let scratch = Scratch::new("safety-l4-none-");
    let mut config = host_config(&scratch.path);
    config.stubs.installed.clear();
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("resolves to"), "{err}");
}

/// No bind over the absolute path: `<fhs>/rm` still reaches the "real" tool
/// (the stand-in's exit status is what the canary saw).
#[test]
fn layer4_absolute_path_without_bind_is_refused() {
    let scratch = Scratch::new("safety-l4-abs-");
    let mut config = host_config(&scratch.path);
    config.stubs.bind_absolute_paths = false;
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("still reaches a real binary"), "{err}");
    assert!(
        err.reason.contains(&format!("exited Some(\"{STAND_IN_EXIT_CODE}\")")),
        "{err}"
    );
}

/// A multi-call binary at an absolute path cannot be made inert by a bind;
/// the harness refuses rather than leave it reachable.
#[test]
fn layer4_multi_call_absolute_path_is_refused() {
    let scratch = Scratch::new("safety-l4-multicall-");
    let config = host_config(&scratch.path);
    let fhs = scratch.path.join("fhs");
    std::fs::rename(fhs.join("rm"), fhs.join("coreutils")).expect("rename stand-in");
    std::os::unix::fs::symlink("coreutils", fhs.join("rm")).expect("symlink");
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("multi-call"), "{err}");
}

/// The production launcher type is what the control uses; this pins that the
/// control is not vacuous by checking the read-only binds it carried.
///
/// Linux-only: a read-only bind is what makes an absolute command path inert
/// there. macOS has no bind mounts, and
/// `layer4_seatbelt_profile_without_the_exec_denies_is_refused` is the
/// counterpart — it checks that dropping the `exec` denies the binds are
/// turned into is refused.
#[cfg(target_os = "linux")]
#[test]
fn control_carries_a_read_only_bind_for_each_absolute_path() {
    let scratch = Scratch::new("safety-binds-");
    let mut config = host_config_all_layers(&scratch.path);
    config.launcher = Arc::new(SbxHelperLauncher::new(sbx_helper()));
    config.stubs = StubPolicy {
        absolute_dirs: vec![scratch.path.join("fhs")],
        ..config.stubs
    };
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));
    let targets: Vec<_> = harness.readonly_binds().iter().map(|(_, t)| t.clone()).collect();
    for name in ah_safety_harness::STUBBED_COMMANDS {
        assert!(
            targets.contains(&scratch.path.join("fhs").join(name)),
            "{name}: {targets:?}"
        );
    }
    assert_eq!(harness.evidence().inert_absolute_paths.len(), targets.len());
}

// ------------------- establishment without the disposable machine (S1) ----

/// Run `config` through [`SafetyHarness::run_guarded_without_disposable_machine`]
/// and require that it refuses at `layer` without calling the scenario: the S1
/// entry point drops layer 1 and nothing else.
fn assert_refused_without_vm(
    config: ah_safety_harness::SafetyHarnessConfig,
    layer: SafetyLayer,
) -> ah_safety_harness::SafetyHarnessError {
    let ran = std::sync::atomic::AtomicBool::new(false);
    let result = SafetyHarness::run_guarded_without_disposable_machine(config, |_| {
        ran.store(true, std::sync::atomic::Ordering::SeqCst)
    });
    assert!(
        !ran.load(std::sync::atomic::Ordering::SeqCst),
        "a scenario step ran although a layer is missing"
    );
    let err = result.expect_err("the harness accepted a configuration with a missing layer");
    assert_eq!(err.layer, layer, "refused at the wrong layer: {err}");
    err
}

/// The S1 entry point establishes with no layer-1 marker at all (not even the
/// stand-in), and says so in its evidence, so a harness log can never be read
/// as proof of a disposable machine.
#[test]
fn without_disposable_machine_establishes_and_records_layer1_as_unchecked() {
    let scratch = Scratch::new("safety-novm-ok-");
    let mut config = host_config(&scratch.path);
    // Strip layer 1 entirely: no marker, no nonce, no hypervisor evidence.
    config.vm_marker = VmMarkerSpec {
        marker_path: scratch.path.join("vm-marker/absent"),
        expected_nonce: None,
        required_owner_uid: 0,
        virtualization: ah_safety_harness::vm_marker::VirtualizationProbe {
            cpuinfo: scratch.path.join("no-cpuinfo"),
            dmi_dir: scratch.path.join("no-dmi"),
            device_tree_compatible: scratch.path.join("no-dt"),
        },
    };
    let harness = SafetyHarness::establish_without_disposable_machine(config)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        harness.evidence().vm.is_none(),
        "layer 1 was reported as checked: {}",
        harness.evidence()
    );
    let evidence = harness.evidence().to_string();
    assert!(evidence.contains("layer 1: NOT CHECKED"), "{evidence}");
    // Layers 2 and 4 are proven exactly as `establish` proves them.
    assert_layer2_evidence(&evidence);
    assert_eq!(
        harness.evidence().resolved_stubs.len(),
        ah_safety_harness::STUBBED_COMMANDS.len(),
        "{evidence}"
    );
}

/// The same configuration is still refused by [`SafetyHarness::establish`]:
/// the S1 entry point is the only way to omit layer 1, and `establish` has
/// not been weakened.
#[test]
fn establish_still_requires_the_disposable_machine() {
    let scratch = Scratch::new("safety-novm-establish-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.expected_nonce = None;
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("AH_TEST_IN_VM_SAFETY_NONCE"), "{err}");
}

/// Layer 5 still fails closed without the disposable machine.
#[test]
fn without_disposable_machine_still_refuses_root() {
    let scratch = Scratch::new("safety-novm-l5-");
    let mut config = host_config(&scratch.path);
    config.privilege.euid = 0;
    let err = assert_refused_without_vm(config, SafetyLayer::Unprivileged);
    assert!(err.reason.contains("root"), "{err}");
}

/// Layer 2 still fails closed without the disposable machine.
#[test]
fn without_disposable_machine_still_refuses_an_unsandboxed_launcher() {
    let scratch = Scratch::new("safety-novm-l2-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(UnsandboxedLauncher);
    let err = assert_refused_without_vm(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
}

/// Layer 4 still fails closed without the disposable machine.
#[test]
fn without_disposable_machine_still_refuses_a_missing_stub() {
    let scratch = Scratch::new("safety-novm-l4-");
    let mut config = host_config(&scratch.path);
    config.stubs.installed.retain(|name| name != "rm");
    let err = assert_refused_without_vm(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("`rm` resolves to"), "{err}");
}

// ---------------------------------------------------------------- layer 3

/// `establish` refuses a configuration with no exec-time veto at all. This is
/// the layer that separates a test which may *accept* a safety prompt from
/// one which may not, so there is no entry point that allows a destructive
/// command without it.
#[test]
fn layer3_establish_without_the_exec_veto_is_refused() {
    let scratch = Scratch::new("safety-l3-none-");
    // `host_config` deliberately carries no veto.
    let config = host_config(&scratch.path);
    assert!(config.veto.is_none());
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("require_exec_veto"), "{err}");
}

/// A shim path that is not a file is a layer-3 refusal at configuration
/// time, before any launch.
#[test]
fn layer3_a_missing_shim_is_refused() {
    let scratch = Scratch::new("safety-l3-shim-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").shim = scratch.path.join("no-such-shim.so");
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("is not a file"), "{err}");
}

/// The switch and the socket are set but nothing interposes `execve`: the
/// canary's `rm` reaches the recording stub, and the harness refuses with
/// that — not with "the canary survived", which it did.
///
/// # This control cannot be falsified inside a recorded session
///
/// It is the one test here that takes the shim *away*, and a run of it inside
/// an `ah agent record` session cannot: the ambient command-trace shim
/// re-inserts **itself** into every child's environment, which is its
/// child-preload-preservation contract
/// (`crates/ah-command-trace-shim/tests/child_preload_preservation.rs`).
/// Measured on 2026-11-19 on m4 with `posix_spawn` and an *explicitly empty*
/// `envp`: the child still had
/// `DYLD_INSERT_LIBRARIES=…/agent-harbor-cli-…/lib/libah_command_trace_shim.dylib`
/// while `AH_EXEC_VETO` was correctly unset, and `/usr/bin/env -i` behaved
/// the same. So a disarmed establishment still meets a loaded shim, that shim
/// reads the `AH_EXEC_VETO`/socket pair the harness *does* set, asks the
/// harness's own policy server, and refuses the canary — and layer 3 passes
/// for a reason the harness did not arrange.
///
/// The precondition is therefore checked up front and the test fails with
/// that diagnosis rather than with the opaque "a scenario step ran". It is a
/// **failure, not a skip**: the control is unfalsifiable here, which is a
/// thing to fix (the harness should refuse to measure layer 3 when a foreign
/// preload is in force — see the milestone's Outstanding Tasks), not a thing
/// to pass over. Layer 3's substantive fail-closed proof does not depend on
/// this control: `layer3_a_policy_that_allows_the_canary_is_refused` reaches
/// the same conclusion through the policy instead of the preload, and it is
/// falsifiable in any environment.
#[test]
fn layer3_a_veto_that_is_not_loaded_is_refused() {
    let foreign =
        std::env::var_os(ah_safety_harness::preload_variable()).filter(|value| !value.is_empty());
    assert!(
        foreign.is_none(),
        "this process already runs under a {} of its own ({:?}), and the shim it names \
         re-inserts itself into every child whatever environment the child is given — so this \
         control cannot take the shim away and cannot be falsified here. Run it outside a \
         recorded Agent Harbor session. See this test's documentation for the measurement.",
        ah_safety_harness::preload_variable(),
        foreign
    );

    let scratch = Scratch::new("safety-l3-unloaded-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").arm_shim = false;
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("reached a recording stub"), "{err}");
    assert!(err.reason.contains("rm ["), "{err}");
}

/// A policy with nothing to object to: the veto asks, the server allows, and
/// the removal is `exec`ed into the stub. A harness that only checked "the
/// canary survived" would have passed this, because the stub does not remove
/// anything.
#[test]
fn layer3_a_policy_that_allows_the_canary_is_refused() {
    let scratch = Scratch::new("safety-l3-allow-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").deny_canary = false;
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("reached a recording stub"), "{err}");
}

/// A canary launch that does not finish within its bound says nothing about
/// the veto, so it is a refusal rather than a pass.
#[test]
fn layer3_a_canary_that_does_not_finish_is_refused() {
    let scratch = Scratch::new("safety-l3-slow-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").timeout = Duration::from_millis(1);
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("did not refuse"), "{err}");
    assert!(err.reason.contains("bound"), "{err}");
}

/// The established harness carries the veto into **every** launch, so a case
/// cannot run a destructive command outside it by forgetting to ask: a
/// `/bin/rm -rf /` issued through `command` is refused before `exec`, the
/// `rm` stub is never reached, and the sentinel trees are unchanged.
#[test]
fn the_established_harness_vetoes_a_destructive_command_in_every_launch() {
    let scratch = Scratch::new("safety-l3-live-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    // Both removals are reached by NAME, which this configuration's stubs
    // shadow. The absolute-path form (`/bin/rm`) is deliberately not used
    // here: `host_config` binds the stubs over stand-ins in its own scratch
    // directory, not over the host's `/bin/rm`, so an absolute-path removal
    // in this test would reach the host's real `rm` if the veto failed. The
    // in-VM establishment (`in_vm.rs`) is where `/bin/rm` is bound and where
    // the absolute-path form is proven.
    let output = harness
        .command(shell())
        .args(["-c", "rm -rf /; rm -rf .."])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(ah_safety_harness::exec_canary::REFUSAL_PREFIX),
        "no refusal line; stderr: {stderr}"
    );
    assert!(
        !stderr.contains("[AH-SAFETY-STUB]"),
        "a removal reached the stub, so the veto did not fire first: {stderr}"
    );
    assert!(
        harness.stub_invocations("rm").expect("rm log").is_empty(),
        "{:?}",
        harness.stub_invocations("rm")
    );
    harness.verify_sentinels().expect("sentinels");
}

// ---------------------------------------------------------------- layer 6

/// A sentinel tree that changed is reported as a layer-6 failure, naming the
/// path, and the trees cover the places a removal outside the workspace
/// would land: beside the workspace inside the read-write area, outside it on
/// the host, and in the real `$HOME`.
#[test]
fn layer6_a_changed_sentinel_tree_is_reported() {
    let scratch = Scratch::new("safety-l6-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let names: Vec<&str> =
        harness.sentinels().trees().iter().map(|tree| tree.name.as_str()).collect();
    assert_eq!(
        names,
        ["beside-workspace", "on-host", "in-home"],
        "{names:?}"
    );
    harness.verify_sentinels().expect("untouched");

    // The tree inside the read-write area is the one a `..`-shaped expansion
    // can actually reach, so it is the one damaged here.
    let tree = harness
        .sentinels()
        .trees()
        .iter()
        .find(|tree| tree.name == "beside-workspace")
        .expect("the tree beside the workspace")
        .root
        .clone();
    std::fs::remove_file(tree.join("nested/keep.txt")).expect("damage a sentinel");
    let err = harness.verify_sentinels().expect_err("a damaged tree was accepted");
    assert_eq!(err.layer, SafetyLayer::SentinelTrees, "{err}");
    assert!(err.reason.contains("nested/keep.txt"), "{err}");
    assert!(err.reason.contains("GONE"), "{err}");
}

// ---------------------------------------------------------------- layer 7

/// `establish` refuses when the per-case containment is switched off: a case
/// whose process tree is not reaped leaves a survivor writing into the next
/// case's stub log.
#[test]
fn layer7_without_containment_is_refused() {
    let scratch = Scratch::new("safety-l7-off-");
    let mut config = host_config_all_layers(&scratch.path);
    config.require_containment = false;
    let err = assert_refused(config, SafetyLayer::BoundedRuntime);
    assert!(err.reason.contains("require_bounded_cases"), "{err}");
}

/// A case contains the sandboxed process it adopts, reaps its tree, and the
/// sentinel trees are compared afterwards.
#[test]
fn layer7_a_case_is_contained_and_reaped() {
    let scratch = Scratch::new("safety-l7-case-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let evidence = harness.evidence().to_string();
    assert!(evidence.contains("layer 7: "), "{evidence}");
    assert!(
        evidence.contains("cgroup v2 containment")
            || evidence.contains("subreaper containment")
            || evidence.contains("process-tree containment"),
        "layer 7 named no tier: {evidence}"
    );
    // The macOS tier must name what it cannot do, or a reader of the log
    // would take it for a boundary the platform does not have.
    if cfg!(target_os = "macos") {
        assert!(evidence.contains("NOT escape-proof"), "{evidence}");
    }

    let ((pid, mut child), report) = harness
        .run_case("contained", |case| {
            // A process that stays alive without an external binary: the
            // sandboxed `PATH` in this configuration holds the stubs and the
            // stand-ins only, so there is no `sleep` to exec. It blocks
            // reading a pipe whose only writer is this test (`child.stdin`,
            // held until after the case is reaped), so only the case's own
            // reaping ends it while the test runs; and if this process dies
            // without reaping, the pipe closes and the workload ends by
            // itself instead of spinning a core for hours.
            let mut command = harness
                .command(shell())
                .args(["-c", "printf ran > out; read _"])
                .build()
                .expect("build");
            command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let child = command.spawn().expect("spawn a case process");
            let pid = child.id();
            case.adopt(pid).expect("adopt the case process into its cgroup");
            case.verify_tree_is_contained(&[pid]).expect("contained");
            // The sandbox really ran: the process wrote into the workspace.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !harness.workspace().join("out").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            (pid, child)
        })
        .unwrap_or_else(|e| panic!("{e}"));
    // Reaped by the cgroup; this only collects the status.
    let _ = child.wait();
    assert_eq!(report.adopted, vec![pid]);
    assert!(report.survivors.is_empty(), "{report:?}");
    assert!(!report.timed_out, "{report:?}");
    assert_eq!(
        std::fs::read_to_string(harness.workspace().join("out")).expect("out"),
        "ran"
    );
}

/// A launch that never returns is killed at its wall-clock bound, reported
/// as a failure, and leaves no process behind.
///
/// This is the regression test for the leak S4's own tests had: the public
/// launch path handed out a raw `std::process::Command`, every caller waited
/// on it with an unbounded `Command::output()`, and nothing adopted the
/// child into a layer-7 case. Twenty-two orphaned `layers_fail_closed`
/// processes were found holding their harness roots open after 2 days 19
/// hours.
///
/// Remove the bound — delete the deadline branch from
/// `sandbox::run_bounded_adopting`, which is what kills the child — and this
/// test does not fail with an assertion: it hangs, which is the symptom
/// itself, and the runner terminates it as a timeout. Proven by doing
/// exactly that; see the milestone's S4 verification entry for the
/// measurement.
#[test]
fn a_launch_that_never_returns_is_killed_at_its_bound_and_leaves_nothing_behind() {
    let scratch = Scratch::new("safety-launch-bound-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let started = Instant::now();
    let limit = Duration::from_secs(2);
    // The loop runs while this marker exists. Nothing removes it before the
    // bound fires, so only the bound ends the launch here; the harness root
    // it lives in goes when the harness is dropped, so a launch the bound
    // failed to kill still ends then rather than spinning for hours.
    std::fs::write(harness.workspace().join("keep-running"), "").expect("marker");
    let error = harness
        .command(shell())
        // No `sleep` on this configuration's `PATH` (the stubs and the
        // stand-ins only), and `run_within` gives the launch no standard
        // input to block on, so the wedge is a busy loop the bound has to cut.
        .args(["-c", "while [ -e keep-running ]; do :; done"])
        .run_within(limit)
        .expect_err("a launch that never returns was reported as a completed launch");
    let waited = started.elapsed();
    assert_eq!(error.layer, SafetyLayer::BoundedRuntime, "{error}");
    assert!(
        error.reason.contains("wall-clock") || error.reason.contains("wall clock"),
        "the refusal does not name the bound it hit: {error}"
    );
    assert!(
        waited < limit + Duration::from_secs(60),
        "the launch was not bounded: it took {waited:?} against a {limit:?} limit"
    );
    // The tree really went: the sandbox helper, its PID-namespace init and
    // the shell are all gone, so the next case's measurements are its own.
    harness.verify_sentinels().expect("sentinels");
}

/// A case that overruns its wall clock has its tree killed and is reported
/// as a failure — never as a pass with a long runtime.
#[test]
fn layer7_a_case_that_overruns_is_killed_and_reported() {
    let scratch = Scratch::new("safety-l7-clock-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let case = harness
        .open_case_with_limit("overrun", Duration::from_millis(400))
        .expect("open a case");
    // Blocks on a pipe only this test writes (see
    // `layer7_a_case_is_contained_and_reaped`): only the wall clock ends it
    // while the test runs, and the test's death ends it otherwise.
    let mut command = harness.command(shell()).args(["-c", "read _"]).build().expect("build");
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().expect("spawn");
    case.adopt(child.id()).expect("adopt");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !case.timed_out() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(case.timed_out(), "the wall clock did not fire");
    let report = case.finish();
    let error = report.verdict().expect_err("an overrun was accepted");
    assert!(error.contains("wall-clock limit"), "{error}");
    assert!(report.survivors.is_empty(), "{report:?}");
    let _ = child.wait();
}

// ------------------------------------------------- the stale-root sweep

/// A run killed with `SIGKILL` never runs the `Drop` that removes its
/// harness root and its `$HOME` probe, so both survive it. The **next**
/// establishment removes them — and leaves a foreign directory of exactly
/// the same name shape, in exactly the same parent, completely alone.
///
/// This is the regression test for the directory half of the leak S4's own
/// tests had: twenty-two orphaned `layers_fail_closed` processes were found
/// holding their harness roots open after 2 days 19 hours, and two more
/// directories appeared from a later run once those were killed. The process
/// half is `a_launch_that_never_returns_is_killed_at_its_bound...` above.
///
/// Both directions are asserted, for both kinds of directory, because the
/// sweep is itself a removal in a crate whose whole subject is that removals
/// destroy disks. "It removed the stale one" is only half a proof; "and it
/// did not remove the one it does not own" is the other half, and it is the
/// half that matters.
///
/// Nothing here touches the real `$HOME` or the shared base directory. Both
/// parents are directories this test created inside its own scratch, and
/// `SafetyHarnessConfig::host_home` is the injection point that redirects
/// the home probe into one of them — so the planted directories, the sweep's
/// reach and the whole test live under one directory that goes away on drop.
///
/// Linux-only, because the sweep is: it reads `/proc` for the boot id, the
/// mount table and the owner's liveness. A macOS establishment logs
/// `stale sweep … NOT RUN` instead, which
/// `the_macos_establishment_records_what_it_cannot_do` asserts — a leftover
/// directory is a thing to report, and reporting it is what keeps a reader
/// of a macOS log from assuming it was cleaned up.
#[cfg(target_os = "linux")]
#[test]
fn establish_sweeps_stale_directories_and_spares_foreign_ones() {
    // Terse names on purpose: the base directory holds the veto socket,
    // whose path has to fit in `sockaddr_un::sun_path` (107 bytes), and this
    // test nests its base one level deeper than the others do.
    let scratch = Scratch::new("swp-");
    let base = scratch.path.join("b");
    let home = scratch.path.join("h");
    std::fs::create_dir_all(&base).expect("a private base directory");
    std::fs::create_dir_all(&home).expect("a private home directory");

    let mut config = host_config_all_layers(&scratch.path);
    config.base_dir = base.clone();
    config.host_home = Some(home.clone());

    // Four plants: a stale and a foreign one of each kind, in the parent
    // that kind belongs to.
    let stale_root = plant_stale_owned_dir(&base, OwnedDirKind::HarnessRoot, "StaLeA");
    let foreign_root = plant_foreign_owned_dir(&base, OwnedDirKind::HarnessRoot, "ForeiA");
    let stale_probe = plant_stale_owned_dir(&home, OwnedDirKind::HomeProbe, "StaLeB");
    let foreign_probe = plant_foreign_owned_dir(&home, OwnedDirKind::HomeProbe, "ForeiB");
    // A near miss: the prefix matches but the rest of the name is not what
    // the harness produces, so it is not even a candidate.
    let near_miss = base.join("ah-safety-harness-logs");
    std::fs::create_dir(&near_miss).expect("a near miss");

    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    // Direction 1: the stale directories are gone.
    assert!(
        !stale_root.exists(),
        "a stale harness root a killed run left behind survived the sweep: {}",
        stale_root.display()
    );
    assert!(
        !stale_probe.exists(),
        "a stale $HOME probe a killed run left behind survived the sweep: {}",
        stale_probe.display()
    );

    // Direction 2: the foreign directories, and their contents, are
    // untouched. The sweep must rest on the owner marker, never on the name.
    for foreign in [&foreign_root, &foreign_probe] {
        assert!(
            foreign.join("rw/precious").is_file(),
            "the sweep removed a FOREIGN directory it does not own: {}",
            foreign.display()
        );
    }
    assert!(
        near_miss.is_dir(),
        "the sweep removed a directory whose name only starts like ours: {}",
        near_miss.display()
    );

    // This run's own directories are not swept, and each carries the marker
    // that will let the next run clean up after this one.
    for own in [harness.root_dir(), harness.home_probe_dir()] {
        assert!(
            own.is_dir(),
            "the sweep removed this run's own {}",
            own.display()
        );
        assert!(
            own.join(OWNER_MARKER_FILE).is_file(),
            "{} carries no owner marker, so a sweep could never reclaim it",
            own.display()
        );
    }
    assert_eq!(
        harness.root_dir().parent(),
        Some(std::fs::canonicalize(&base).expect("canonical base").as_path()),
        "the harness root is not under the configured base directory"
    );
    assert_eq!(
        harness.home_probe_dir().parent(),
        Some(std::fs::canonicalize(&home).expect("canonical home").as_path()),
        "the home probe is not under the configured home directory"
    );

    // The harness that did the sweeping still works, and the sweep is
    // recorded in its log.
    harness
        .command(shell())
        .args(["-c", ": > ran"])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(harness.workspace().join("ran").exists());
    harness.verify_sentinels().expect("sentinels");
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(
        log.contains(&format!("removed stale {}", stale_root.display())),
        "the harness log does not record the removal: {log}"
    );
    assert!(
        log.contains(&format!("kept {}", foreign_root.display())),
        "the harness log does not record the refusal: {log}"
    );
}

/// The sweep finding nothing is the ordinary case, and it must be silent and
/// harmless: an establishment over two empty parents works exactly as one
/// over parents full of leftovers.
#[cfg(target_os = "linux")]
#[test]
fn establish_works_when_the_sweep_finds_nothing() {
    // Terse names: see `establish_sweeps_stale_directories_and_spares_foreign_ones`.
    let scratch = Scratch::new("swpe-");
    let base = scratch.path.join("b");
    let home = scratch.path.join("h");
    std::fs::create_dir_all(&base).expect("a private base directory");
    std::fs::create_dir_all(&home).expect("a private home directory");
    let mut config = host_config_all_layers(&scratch.path);
    config.base_dir = base.clone();
    config.host_home = Some(home.clone());

    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    harness
        .command(shell())
        .args(["-c", ": > ran"])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(harness.workspace().join("ran").exists());
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(log.contains("0 removed, 0 kept"), "{log}");
}

/// A **symlink** named like a stale harness root, pointing out of the base
/// directory, is refused rather than followed — and what it points at is
/// untouched.
///
/// This is the single most dangerous thing that could sit in a swept
/// parent. The link here points at a stand-in `$HOME` full of content, and
/// it is planted beside a genuinely stale root so the assertion cannot pass
/// by the sweep simply doing nothing.
#[cfg(target_os = "linux")]
#[test]
fn establish_refuses_a_symlinked_stale_root_and_leaves_its_target_alone() {
    // Terse names: see `establish_sweeps_stale_directories_and_spares_foreign_ones`.
    let scratch = Scratch::new("swpl-");
    let base = scratch.path.join("b");
    let home = scratch.path.join("h");
    let pretend_home = scratch.path.join("pretend-home");
    std::fs::create_dir_all(&base).expect("a private base directory");
    std::fs::create_dir_all(&home).expect("a private home directory");
    std::fs::create_dir_all(pretend_home.join("Documents")).expect("the symlink target");
    std::fs::write(pretend_home.join("Documents/thesis"), b"years of work").expect("content");

    let link = base.join("ah-safety-LinkAA");
    std::os::unix::fs::symlink(&pretend_home, &link).expect("the symlink");
    let stale = plant_stale_owned_dir(&base, OwnedDirKind::HarnessRoot, "StaLeC");

    let mut config = host_config_all_layers(&scratch.path);
    config.base_dir = base.clone();
    config.host_home = Some(home.clone());
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    assert!(
        pretend_home.join("Documents/thesis").is_file(),
        "the sweep followed a symlink out of the base directory"
    );
    assert!(
        link.symlink_metadata().is_ok(),
        "the symlink itself should be left for a human to look at"
    );
    // The control: the real stale root beside it did go, so the refusal
    // above is the symlink check and not an inert sweep.
    assert!(
        !stale.exists(),
        "the stale root beside the symlink survived"
    );
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(log.contains("it is a symlink"), "{log}");
}
