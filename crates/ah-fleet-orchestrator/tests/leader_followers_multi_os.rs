// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M27 integration tests for the leader/followers contract.
//!
//! These tests exercise [`ah_fleet_orchestrator::leader_followers`] end
//! to end against a mock 3-OS fleet (Linux leader, macOS + Windows
//! followers). They verify:
//!
//! - `integration_multi_os_run_everywhere_with_per_host_adapters`:
//!   every host receives a command wrapped in its OS-specific shell
//!   adapter (`bash -lc`, `zsh -lc`, `powershell -NoProfile -Command`)
//!   with the right working directory.
//! - `integration_multi_os_selector_excludes_correctly`:
//!   `--tag os=windows` runs only on the Windows follower.
//! - `integration_multi_os_partial_host_failure_aggregated`:
//!   a single-host non-zero exit is reflected in the outcome without
//!   masking the successful hosts.
//! - `integration_multi_os_host_lost_after_dispatch_is_unknown`:
//!   a follower lost after its command was dispatched is reported
//!   `unknown` (no exit code, dispatched once), apart from failures,
//!   and the run is not a success (specs/Multi-OS-Testing.md § Failure
//!   Modes, "Host lost mid-run").
//! - `integration_multi_os_sync_fence_marks_slow_follower_lagging`:
//!   a follower probe that exceeds the fence timeout is reported as
//!   `Lagging`, not as a transport error.

use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_fleet_orchestrator::{
    DispatchPhase, FleetConfig, FollowerSyncState, HostCommandRunner, HostRunOutcome,
    LeaderFollowersError, MockFollowerProbe, MockHostRunner, TestSelector, VmRole,
    adapt_command_for_host, run_everywhere, select_targets, workspace_for,
};
use async_trait::async_trait;

/// Build a 3-OS fleet config (Linux leader + macOS + Windows follower)
/// for the integration tests below.
fn fleet_linux_macos_windows() -> FleetConfig {
    let toml_str = r#"
[fleet]
name = "m27-int-fleet"

[[vms]]
name = "linux-leader"
hostname = "10.0.1.1"
username = "u"
os = "linux"
tags = ["os=linux"]
workspace = "/workspaces/proj"
role = "leader"

[[vms]]
name = "macos-follower"
hostname = "10.0.1.2"
username = "u"
os = "macos"
tags = ["os=macos"]
workspace = "/Volumes/ah-overlays/proj"

[[vms]]
name = "windows-follower"
hostname = "10.0.1.3"
username = "u"
os = "windows"
tags = ["os=windows"]
workspace = "S:\\proj"
"#;
    toml::from_str(toml_str).expect("fleet config should parse")
}

/// `integration_multi_os_run_everywhere_with_per_host_adapters`:
/// invoking `run_everywhere` with `--all` against a 3-OS fleet dispatches
/// the command via the correct shell adapter per host and returns
/// aggregated success.
#[tokio::test]
async fn integration_multi_os_run_everywhere_with_per_host_adapters() {
    let fleet = fleet_linux_macos_windows();
    let runner = Arc::new(MockHostRunner::new());

    runner.set_response("linux-leader", 0, "linux-out", "").await;
    runner.set_response("macos-follower", 0, "macos-out", "").await;
    runner.set_response("windows-follower", 0, "win-out", "").await;

    let outcome = run_everywhere(
        &fleet,
        "proj",
        &TestSelector::all(),
        "cargo test",
        runner.clone(),
    )
    .await
    .expect("run_everywhere should succeed");

    assert!(outcome.is_success(), "expected success; got: {:?}", outcome);
    assert_eq!(outcome.results.len(), 3);

    // Confirm each host saw the OS-correct shell adapter.
    let recorded = runner.recorded().await;
    let by_host: std::collections::HashMap<_, _> = recorded.into_iter().collect();

    let linux_cmd = by_host.get("linux-leader").expect("linux command recorded");
    let macos_cmd = by_host.get("macos-follower").expect("macos command recorded");
    let windows_cmd = by_host.get("windows-follower").expect("windows command recorded");

    assert!(linux_cmd.starts_with("bash -lc "), "linux: {}", linux_cmd);
    assert!(macos_cmd.starts_with("zsh -lc "), "macos: {}", macos_cmd);
    assert!(
        windows_cmd.starts_with("powershell -NoProfile -Command "),
        "windows: {}",
        windows_cmd
    );

    // Workspace mapping: Linux -> /workspaces/proj, macOS -> /Volumes/ah-overlays/proj,
    // Windows -> S:\proj.
    assert!(linux_cmd.contains("/workspaces/proj"));
    assert!(macos_cmd.contains("/Volumes/ah-overlays/proj"));
    assert!(windows_cmd.contains("S:\\proj"));
}

/// `integration_multi_os_selector_excludes_correctly`:
/// `--tag os=windows` selects only the Windows follower; Linux and macOS
/// receive no command.
#[tokio::test]
async fn integration_multi_os_selector_excludes_correctly() {
    let fleet = fleet_linux_macos_windows();
    let runner = Arc::new(MockHostRunner::new());

    let outcome = run_everywhere(
        &fleet,
        "proj",
        &TestSelector::tag("os", "windows"),
        "Get-Date",
        runner.clone(),
    )
    .await
    .expect("selector should match Windows");

    assert_eq!(outcome.results.len(), 1);
    assert_eq!(outcome.results[0].host, "windows-follower");

    let recorded = runner.recorded().await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, "windows-follower");
}

/// `integration_multi_os_partial_host_failure_aggregated`:
/// when one follower exits non-zero, the others' successes are still
/// reported and `is_success()` returns false with the failing host
/// named in `failures()`.
#[tokio::test]
async fn integration_multi_os_partial_host_failure_aggregated() {
    let fleet = fleet_linux_macos_windows();
    let runner = Arc::new(MockHostRunner::new());

    runner.set_response("linux-leader", 0, "ok", "").await;
    runner.set_response("macos-follower", 0, "ok", "").await;
    runner.set_response("windows-follower", 3, "", "Set-Location failed").await;

    let outcome = run_everywhere(&fleet, "proj", &TestSelector::all(), "true", runner)
        .await
        .expect("run_everywhere does not short-circuit on partial failure");

    assert!(!outcome.is_success(), "expected non-success");
    assert_eq!(outcome.failures(), vec!["windows-follower"]);

    // The two successful hosts must still appear with exit 0.
    let success_hosts: Vec<&str> = outcome
        .results
        .iter()
        .filter(|r| r.is_success())
        .map(|r| r.host.as_str())
        .collect();
    assert!(success_hosts.contains(&"linux-leader"));
    assert!(success_hosts.contains(&"macos-follower"));
}

/// `integration_multi_os_run_everywhere_empty_selector_errors`:
/// a selector that matches no hosts surfaces a structured error rather
/// than silently returning an empty result.
#[tokio::test]
async fn integration_multi_os_run_everywhere_empty_selector_errors() {
    let fleet = fleet_linux_macos_windows();
    let runner = Arc::new(MockHostRunner::new());

    let err = run_everywhere(
        &fleet,
        "proj",
        &TestSelector::host("does-not-exist"),
        "true",
        runner,
    )
    .await
    .expect_err("selector should fail");

    assert!(matches!(err, LeaderFollowersError::NoHostsMatched { .. }));
}

/// Verify the leader resolution + selection plumbing matches the M27
/// contract (explicit `role = "leader"` is picked over the
/// first-in-fleet fallback).
#[tokio::test]
async fn integration_multi_os_leader_selection_via_role_field() {
    let fleet = fleet_linux_macos_windows();
    let leader = fleet.leader().expect("leader present");
    assert_eq!(leader.name, "linux-leader");
    assert_eq!(leader.os, OperatingSystem::Linux);
    assert_eq!(leader.role, VmRole::Leader);

    let followers = fleet.followers();
    assert_eq!(followers.len(), 2);
    let follower_names: Vec<&str> = followers.iter().map(|f| f.name.as_str()).collect();
    assert!(follower_names.contains(&"macos-follower"));
    assert!(follower_names.contains(&"windows-follower"));
}

/// Verify workspace mapping per OS matches the spec exactly.
#[tokio::test]
async fn integration_multi_os_workspace_mapping_matches_spec() {
    assert_eq!(
        workspace_for(OperatingSystem::Linux, "myproj"),
        "/workspaces/myproj"
    );
    assert_eq!(
        workspace_for(OperatingSystem::Macos, "myproj"),
        "/Volumes/ah-overlays/myproj"
    );
    assert_eq!(
        workspace_for(OperatingSystem::Windows, "myproj"),
        "S:\\myproj"
    );
}

/// Verify per-host adapters wrap and quote the command consistently
/// across OSes.
#[tokio::test]
async fn integration_multi_os_per_host_adapters_wrap_correctly() {
    let linux = adapt_command_for_host(OperatingSystem::Linux, "/workspaces/p", "make -j4");
    let macos =
        adapt_command_for_host(OperatingSystem::Macos, "/Volumes/ah-overlays/p", "make -j4");
    let windows = adapt_command_for_host(OperatingSystem::Windows, "S:\\p", "msbuild");

    assert!(linux.starts_with("bash -lc "), "{}", linux);
    assert!(macos.starts_with("zsh -lc "), "{}", macos);
    assert!(
        windows.starts_with("powershell -NoProfile -Command "),
        "{}",
        windows
    );

    // All wrap the project payload literally.
    assert!(linux.contains("make -j4"));
    assert!(macos.contains("make -j4"));
    assert!(windows.contains("msbuild"));
}

/// `integration_multi_os_select_targets_for_all_three_oses`:
/// the OS-tag selector returns the corresponding host for each OS.
#[tokio::test]
async fn integration_multi_os_select_targets_for_all_three_oses() {
    let fleet = fleet_linux_macos_windows();

    for (tag, expected_name) in [
        ("linux", "linux-leader"),
        ("macos", "macos-follower"),
        ("windows", "windows-follower"),
    ] {
        let selector = TestSelector::tag("os", tag);
        let hosts = select_targets(&fleet.vms, &selector);
        assert_eq!(
            hosts.len(),
            1,
            "selector os={} matched {} hosts",
            tag,
            hosts.len()
        );
        assert_eq!(hosts[0].name, expected_name);
    }
}

/// `integration_multi_os_run_everywhere_propagates_transport_error`:
/// transport-level failures from the [`HostCommandRunner`] surface as
/// per-host `error` entries (not as a global failure). An untyped error
/// does not say whether the command was dispatched, so the host is
/// `unknown`, not `failed` (specs/Multi-OS-Testing.md § Failure Modes).
#[tokio::test]
async fn integration_multi_os_run_everywhere_propagates_transport_error() {
    // Custom runner that always fails for one host with a transport
    // error, and succeeds for the rest.
    #[derive(Debug)]
    struct PartialFailRunner {
        failing_host: String,
    }

    #[async_trait]
    impl HostCommandRunner for PartialFailRunner {
        async fn run(
            &self,
            vm: &ah_fleet_orchestrator::VmConfig,
            _adapted: &str,
        ) -> std::result::Result<(i32, String, String), LeaderFollowersError> {
            if vm.name == self.failing_host {
                Err(LeaderFollowersError::AdapterFailed {
                    host: vm.name.clone(),
                    message: "simulated SSH timeout".to_string(),
                })
            } else {
                Ok((0, "ok".to_string(), String::new()))
            }
        }
    }

    let fleet = fleet_linux_macos_windows();
    let runner = Arc::new(PartialFailRunner {
        failing_host: "macos-follower".to_string(),
    });

    let outcome = run_everywhere(&fleet, "proj", &TestSelector::all(), "true", runner)
        .await
        .unwrap();

    assert!(!outcome.is_success());
    let macos = outcome
        .results
        .iter()
        .find(|r| r.host == "macos-follower")
        .expect("macos result");
    assert!(macos.error.is_some(), "macos should have transport error");
    // An untyped runner error may have happened after dispatch, so the
    // command may have run: unknown, with no exit code, and not listed
    // among the failures.
    assert_eq!(macos.outcome, HostRunOutcome::Unknown);
    assert_eq!(macos.exit_code, None);
    assert_eq!(outcome.unknown(), vec!["macos-follower"]);
    assert!(
        outcome.failures().is_empty(),
        "got: {:?}",
        outcome.failures()
    );
    assert!(
        macos.error.as_ref().unwrap().contains("simulated SSH timeout"),
        "got: {:?}",
        macos.error
    );

    // The other two hosts must succeed.
    for name in ["linux-leader", "windows-follower"] {
        let r = outcome.results.iter().find(|r| r.host == name).unwrap();
        assert_eq!(r.exit_code, Some(0), "host {} should succeed", name);
        assert_eq!(r.outcome, HostRunOutcome::Passed);
        assert!(r.error.is_none());
    }
}

/// `integration_multi_os_host_lost_after_dispatch_is_unknown`: through
/// the crate's public API, a follower whose connection drops after
/// dispatch is `unknown` with no exit code and is not resent, a follower
/// lost before dispatch is `failed`, and the run is not a success.
#[tokio::test]
async fn integration_multi_os_host_lost_after_dispatch_is_unknown() {
    let fleet = fleet_linux_macos_windows();
    let runner = Arc::new(MockHostRunner::new());
    runner
        .set_host_lost(
            "macos-follower",
            DispatchPhase::AfterDispatch,
            "QUIC stream reset",
        )
        .await;
    runner
        .set_host_lost(
            "windows-follower",
            DispatchPhase::BeforeDispatch,
            "CONNECT refused",
        )
        .await;

    let outcome = run_everywhere(
        &fleet,
        "proj",
        &TestSelector::all(),
        "make install",
        runner.clone(),
    )
    .await
    .unwrap();

    assert!(!outcome.is_success());
    assert_eq!(outcome.passed(), vec!["linux-leader"]);
    assert_eq!(outcome.unknown(), vec!["macos-follower"]);
    assert_eq!(outcome.failures(), vec!["windows-follower"]);

    let macos = outcome.results.iter().find(|r| r.host == "macos-follower").unwrap();
    assert_eq!(macos.outcome, HostRunOutcome::Unknown);
    assert_eq!(macos.exit_code, None);

    let dispatched: Vec<String> = runner.recorded().await.into_iter().map(|(h, _)| h).collect();
    assert_eq!(
        dispatched.iter().filter(|h| *h == "macos-follower").count(),
        1
    );
    assert!(!dispatched.iter().any(|h| h == "windows-follower"));
}

/// `integration_multi_os_sync_fence_marks_slow_follower_lagging`:
/// using the [`MockFollowerProbe`] directly (independent of a real
/// `FencedSyncManager`), verify a slow probe is bounded by the fence
/// timeout and surfaces as `Lagging`.
///
/// We exercise the probe layer directly here because constructing a
/// real `FencedSyncManager` requires a live Mutagen project; the
/// async-timeout semantics that determine lagging-vs-in-sync are owned
/// by `fs_snapshot_and_sync` and tested end-to-end in
/// `integration_multi_os_fence_timeout_handling` (pending: needs a
/// real Mutagen daemon — see milestone file).
#[tokio::test]
async fn integration_multi_os_sync_fence_marks_slow_follower_lagging() {
    use ah_fleet_orchestrator::FollowerProbe;

    let fleet = fleet_linux_macos_windows();
    let probe = MockFollowerProbe::new();

    // macos-follower is fine, windows-follower is slow.
    probe.set_state("macos-follower", FollowerSyncState::InSync).await;
    probe.set_delay("windows-follower", Duration::from_secs(5)).await;

    let followers = fleet.followers();

    // Race each follower's probe against a 100ms deadline.
    let timeout = Duration::from_millis(100);
    let mut states = Vec::new();
    for follower in &followers {
        let state = match tokio::time::timeout(timeout, probe.probe(follower, "snap-1")).await {
            Ok(s) => s,
            Err(_) => FollowerSyncState::Lagging,
        };
        states.push((follower.name.clone(), state));
    }

    let macos_state = &states.iter().find(|(n, _)| n == "macos-follower").unwrap().1;
    let windows_state = &states.iter().find(|(n, _)| n == "windows-follower").unwrap().1;

    assert!(matches!(macos_state, FollowerSyncState::InSync));
    assert!(
        matches!(windows_state, FollowerSyncState::Lagging),
        "expected Lagging for slow follower, got {:?}",
        windows_state
    );
}
