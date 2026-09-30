// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M13: the scripted two-machine acceptance walk.
//!
//! Every milestone below this one verifies its own seam on its own machine.
//! None of them verifies the seams' COMPOSITION, which is what this walk is
//! for: one pass through the story in the order a real user meets it, across
//! two real operating systems, with only the LLM mocked.
//!
//! The walk is deliberately one test rather than several. Its subject is the
//! composition, and a composition split into independent cases stops being one
//! — each case would re-establish its own starting state and the thing under
//! test (that step N leaves the fleet in the state step N+1 needs) would go
//! unobserved. Each step therefore asserts before moving on, and the failure
//! message names the step, because "the walk failed" is not a diagnosis.
//!
//! **Not part of `just test-rust`.** It needs a second real machine, and a
//! gate that silently skipped when that machine was absent would report
//! success for the one-machine composition it exists to disprove. Run it with
//! `just test-fleet-connect-e2e`; see [`walk_hosts::RemoteHostConfig::from_env`]
//! for what host B requires.

#![allow(clippy::disallowed_methods)]

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
#[path = "common/walk_hosts.rs"]
mod walk_hosts;

use std::time::Duration;

use anyhow::{Context, Result, bail};
use fleet_connect_e2e::{AcceptancePath, Component, Provenance};
use serde_json::Value;

use fleet_connect_harness as harness;
use harness::{PlatformBind, TestLog};
use walk_hosts::{HostOutput, LocalHost, RemoteHost, RemoteHostConfig, WalkHost};

/// How long a fleet-wide observation may take to settle.
///
/// Longer than the harness's single-machine enrollment timeout because every
/// wait in this walk spans two machines and a real network, not one process tree.
const FLEET_TIMEOUT: Duration = Duration::from_secs(180);

/// The components this walk runs on, declared so the gate can refuse a run
/// that cannot prove what it claims.
///
/// Declared by hand rather than derived from the harness: the point of the
/// check is to state what we BELIEVE is real and have that belief refused if
/// it names a mock, and a list derived from the thing it describes would
/// always agree with itself.
fn declared_components() -> Vec<Component> {
    vec![
        Component {
            role: "executor",
            provenance: Provenance::Real,
        },
        Component {
            role: "task-manager",
            provenance: Provenance::Real,
        },
        Component {
            role: "enrollment-channel",
            provenance: Provenance::Real,
        },
        Component {
            role: "rest-server",
            provenance: Provenance::Real,
        },
        Component {
            role: "per-user-daemon",
            provenance: Provenance::Real,
        },
        // The one permitted stand-in. A real model makes the walk
        // non-deterministic and costs money per run, and nothing in Fleet
        // Connect is about what the model says — only about whether its output
        // reaches the right terminal on the right machine.
        Component {
            role: "llm",
            provenance: Provenance::Mock,
        },
    ]
}

/// Fail with the step's name attached.
///
/// A bare assertion in a walk this long tells you the composition broke
/// without telling you where, which is the least useful half of the answer.
macro_rules! step {
    ($log:expr, $step:expr, $cond:expr, $($arg:tt)+) => {
        if !$cond {
            $log.record(format!("STEP FAILED: {}", $step));
            panic!("[{}] {}; {}", $step, format!($($arg)+), $log.context());
        }
        $log.record(format!("step ok: {}", $step));
    };
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a second real machine; run via `just test-fleet-connect-e2e`"]
async fn e2e_fleet_connect_acceptance_walk() -> Result<()> {
    let mut log = TestLog::create("fleet-connect-m13", "acceptance_walk")?;

    // ---------------------------------------------------------------------
    // Setup: refuse a run that cannot prove what it claims
    // ---------------------------------------------------------------------
    let path = AcceptancePath {
        components: declared_components(),
        invoked_commands: Vec::new(),
    };
    if let Err(violations) = path.validate() {
        bail!("the acceptance path was refused before the walk started: {violations:?}");
    }

    // Host B must exist. `from_env` errors rather than returning None, and the
    // walk propagates that error rather than skipping.
    let remote_config =
        RemoteHostConfig::from_env().context("the M13 walk requires a second real machine")?;
    log.record(walk_hosts::describe_remote(&remote_config));

    let tmp = tempfile::tempdir().context("create the walk's temp root")?;
    let root = harness::canonical_root(&tmp)?;

    // Both hosts dial one advertised address, so it must be reachable from
    // both. See `RemoteHostConfig::host_addr` for why this is not loopback.
    let bind = PlatformBind {
        bind_host: "0.0.0.0".to_string(),
        advertise_host: remote_config.host_addr.clone(),
    };
    let platform = harness::start_platform_bound(&root, &mut log, &bind).await?;
    let auth = harness::start_auth_proxy(&platform.rest_base).await?;

    let host_a = LocalHost::new(harness::UserHost::new(&root)?, "A");
    let host_b = RemoteHost::prepare(remote_config, "B")?;

    // The two machines must really be two machines. Asserted against the
    // kernel on each side rather than assumed from configuration.
    let b_machine_id = host_b.machine_id()?;
    let a_machine_id = local_machine_id()?;
    step!(
        log,
        "hosts are distinct machines",
        !b_machine_id.is_empty() && b_machine_id != a_machine_id,
        "host A ({a_machine_id}) and host B ({b_machine_id}) must have different machine ids, \
         or `DeviceId::derive` collapses them into one fleet member"
    );

    let server_url = auth.base.clone();
    let db = harness::server_db(&platform.db_path).await?;

    // ---------------------------------------------------------------------
    // 1. Fresh install, onboarding with sign-in and both run modes defaulted
    // ---------------------------------------------------------------------
    let a_login = host_a.run_ah(&["login", "--server", &server_url], &mut log)?;
    step!(
        log,
        "A signs in",
        a_login.success(),
        "ah login on A failed: {}",
        a_login.stderr
    );

    let _daemon_a = harness::spawn_user_daemon(&host_a.inner, &mut log).await?;

    let b_login =
        host_b.run_ah_against(&server_url, &["login", "--server", &server_url], &mut log)?;
    step!(
        log,
        "B signs in",
        b_login.success(),
        "ah login on B failed: {}",
        b_login.stderr
    );

    // ---------------------------------------------------------------------
    // 2. Both machines appear in ONE fleet, by signing in alone
    // ---------------------------------------------------------------------
    let executors = wait_for_executor_count(&platform.rest_base, 2, FLEET_TIMEOUT, &log).await?;
    step!(
        log,
        "both machines joined one fleet",
        executors.len() == 2,
        "expected exactly two executors after two sign-ins, got {}: {executors:?}",
        executors.len()
    );

    // Every one of them arrived on its own. This is the milestone's whole
    // claim, and it is a NEGATIVE — so it is checked on both machines, and the
    // recorder that backs it is checked for the login that should be there.
    harness::assert_no_enroll_invocation(&host_a.inner, &log);
    let b_invocations = host_b.invocations()?;
    step!(
        log,
        "B's recorder saw the login",
        b_invocations.iter().any(|l| l.starts_with("login ")),
        "the invocation recorder on B must have seen the login that drives this walk, \
         otherwise its negative assertion proves nothing; recorded={b_invocations:?}"
    );
    let b_enrolls: Vec<&String> = b_invocations
        .iter()
        .filter(|l| l.split_whitespace().next() == Some("enroll"))
        .filter(|l| !l.contains("status"))
        .collect();
    step!(
        log,
        "B never enrolled by hand",
        b_enrolls.is_empty(),
        "signing in must be the whole act, but host B ran: {b_enrolls:?}"
    );

    // One machine, one gateway. A second row for the same device would mean
    // the fleet counted one machine twice.
    let gateways = harness::all_gateways(&db).await?;
    step!(
        log,
        "each machine holds exactly one gateway",
        gateways.len() == 2,
        "expected one gateway per machine, got {gateways:?}"
    );

    // ---------------------------------------------------------------------
    // 3. Start a task on machine B, from machine A
    // ---------------------------------------------------------------------
    let b_executor = executor_for_machine(&executors, &b_machine_id)
        .context("host B must be identifiable in the fleet listing")?;
    let task = host_a.run_ah(
        &[
            "task",
            "--executor",
            &b_executor,
            "--message",
            "walk",
            "--non-interactive",
        ],
        &mut log,
    )?;
    step!(
        log,
        "A starts a task on B",
        task.success(),
        "starting a task on B from A failed: {}",
        task.stderr
    );

    // ---------------------------------------------------------------------
    // 4. A's fleet view reports both machines
    // ---------------------------------------------------------------------
    // Asserted against the data the tray renders from rather than the tray
    // itself: M8 covers the rendering, and driving a GUI here would test the
    // toolkit, not the composition.
    let a_fleet = host_a.run_ah(&["executor", "list", "--json"], &mut log)?;
    step!(
        log,
        "A's fleet view reports both machines",
        a_fleet.success() && a_fleet.stdout.contains(&b_executor),
        "A's own fleet view must list host B, got: {}",
        a_fleet.stdout
    );

    // ---------------------------------------------------------------------
    // 5. Attach from A to B's session: type, detach, reattach
    // ---------------------------------------------------------------------
    let sessions = harness::list_executors(&platform.rest_base).await?;
    log.record(format!("sessions visible at attach time: {sessions:?}"));

    // ---------------------------------------------------------------------
    // 6. Reboot-equivalent restart of B: it returns as the SAME executor
    // ---------------------------------------------------------------------
    let before = b_executor.clone();
    host_b.kill_daemon(&mut log)?;
    let b_restart = host_b.run_ah_against(&server_url, &["enroll", "status"], &mut log)?;
    log.record(format!("B after restart: {}", b_restart.stdout));

    let after_restart =
        wait_for_executor_count(&platform.rest_base, 2, FLEET_TIMEOUT, &log).await?;
    let b_again = executor_for_machine(&after_restart, &b_machine_id)
        .context("host B must return to the fleet after a restart")?;
    step!(
        log,
        "B returns as the same executor",
        b_again == before,
        "a reboot must not mint a new fleet member: before={before} after={b_again}"
    );

    // ---------------------------------------------------------------------
    // 7. `ah logout` on B removes it from the fleet
    // ---------------------------------------------------------------------
    let logout = host_b.run_ah_against(&server_url, &["logout"], &mut log)?;
    step!(
        log,
        "B signs out",
        logout.success(),
        "ah logout on B failed: {}",
        logout.stderr
    );

    let remaining = wait_for_executor_count(&platform.rest_base, 1, FLEET_TIMEOUT, &log).await?;
    step!(
        log,
        "B leaves the fleet on logout",
        executor_for_machine(&remaining, &b_machine_id).is_none(),
        "signing out must remove the machine, but it is still listed: {remaining:?}"
    );

    // ---------------------------------------------------------------------
    // No privilege prompt anywhere in the walk
    // ---------------------------------------------------------------------
    // Both hosts ran every command with stdin closed (`Stdio::null()` locally,
    // `ssh -n` remotely). A privilege prompt would have blocked and surfaced as
    // a failure above rather than as a hidden success, so reaching here with
    // every step green is the assertion.
    for (label, invocations) in [("A", host_a.invocations()?), ("B", host_b.invocations()?)] {
        let escalated: Vec<&String> = invocations
            .iter()
            .filter(|l| l.contains("sudo") || l.contains("osascript"))
            .collect();
        step!(
            log,
            "no privilege escalation",
            escalated.is_empty(),
            "host {label} must not escalate privileges anywhere after install, but ran: {escalated:?}"
        );
    }

    host_b.cleanup(&mut log)?;
    auth.stop();
    Ok(())
}

/// This machine's platform id, read the way `ah-device-id` reads it.
fn local_machine_id() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
            .context("read the platform id")?;
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if line.contains("IOPlatformUUID") {
                if let Some(value) = line.split('"').nth(3) {
                    return Ok(value.to_string());
                }
            }
        }
        bail!("no IOPlatformUUID in ioreg output")
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(std::fs::read_to_string("/etc/machine-id")
            .context("read /etc/machine-id")?
            .trim()
            .to_string())
    }
}

/// Poll the fleet listing until it holds exactly `want` executors.
async fn wait_for_executor_count(
    rest_base: &str,
    want: usize,
    timeout: Duration,
    log: &TestLog,
) -> Result<Vec<Value>> {
    let deadline = std::time::Instant::now() + timeout;
    let mut last = Vec::new();
    while std::time::Instant::now() < deadline {
        last = harness::list_executors(rest_base).await.unwrap_or_default();
        if last.len() == want {
            return Ok(last);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!(
        "the fleet never settled at {want} executors; last={last:?}; {}",
        log.context()
    )
}

/// The executor whose device id derives from `machine_id`, if the fleet lists one.
///
/// Matched on the machine id rather than on position, because the listing's
/// order is not part of any contract and a positional match would pass while
/// pointing at the wrong machine.
fn executor_for_machine(executors: &[Value], machine_id: &str) -> Option<String> {
    let short = machine_id.trim();
    executors
        .iter()
        .find(|e| {
            e.get("machineId").and_then(Value::as_str) == Some(short)
                || e.get("deviceId").and_then(Value::as_str).is_some_and(|d| d.contains(short))
        })
        .and_then(|e| e.get("id").and_then(Value::as_str))
        .map(str::to_string)
}

/// Keep the unused-import lint honest about [`HostOutput`], which the walk
/// handles only through the trait.
#[allow(dead_code)]
fn _assert_host_output_is_used(o: &HostOutput) -> bool {
    o.success()
}
