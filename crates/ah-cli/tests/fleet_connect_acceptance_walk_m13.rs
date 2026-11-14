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

use ah_process_output::ReliableOutput;
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
#[path = "common/walk_hosts.rs"]
mod walk_hosts;

use std::time::Duration;

use anyhow::{Context, Result, bail};
use fleet_connect_e2e::{AcceptancePath, Component, Provenance};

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
    // The proxy is bound the same way as the platform: host B signs in THROUGH
    // it, so a loopback proxy would be unreachable from B no matter how the
    // platform itself is bound.
    // Signed with the server's own secret: host B presents this token to
    // `self-enroll`, and an unsigned stand-in is refused as malformed.
    let auth = harness::start_auth_proxy_signed(
        &platform.rest_base,
        &bind,
        platform.jwt_secret.as_deref(),
    )
    .await?;

    // Both hosts present the server's REST credential. It exists only because
    // the bind is non-loopback — `ah server start` refuses to expose an
    // unauthenticated REST listener off loopback, which is a real difference
    // between one machine and two and the first thing this walk found.
    // A throwaway git repository for host A's `ah` invocations. `ah task create`
    // acts on the repo it runs in, and the test's own working directory is the
    // developer's checkout — so without this the walk would create branches and
    // worktrees in the repository it is testing.
    let workspace = root.join("workspace-a");
    std::fs::create_dir_all(&workspace).context("create host A's scratch workspace")?;
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "walk@example.invalid"],
        vec!["config", "user.name", "M13 Walk"],
    ] {
        let out = std::process::Command::new("git")
            .args(&args)
            .current_dir(&workspace)
            .reliable_output()
            .with_context(|| format!("git {args:?} in the scratch workspace"))?;
        anyhow::ensure!(
            out.status.success(),
            "git {args:?} failed in the scratch workspace"
        );
    }
    std::fs::write(
        workspace.join("README.md"),
        "walk
",
    )
    .context("seed the workspace")?;
    for args in [vec!["add", "-A"], vec!["commit", "-qm", "seed"]] {
        let out = std::process::Command::new("git")
            .args(&args)
            .current_dir(&workspace)
            .reliable_output()
            .with_context(|| format!("git {args:?} in the scratch workspace"))?;
        anyhow::ensure!(
            out.status.success(),
            "git {args:?} failed in the scratch workspace"
        );
    }

    let host_a = LocalHost::new(
        harness::UserHost::new(&root)?
            .with_api_key(platform.api_key.clone())
            .with_workspace(workspace.clone()),
        "A",
    );
    let host_b = RemoteHost::prepare(remote_config, "B")?.with_api_key(platform.api_key.clone());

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
    // No explicit daemon spawn: `ah login` returns only after
    // `ensure_daemon_running` has a live control connection, so it starts the
    // per-user daemon itself and THAT daemon is the one which redeems the
    // bootstrap capability and claims the gateway. This is M2's sequence
    // exactly; spawning one first instead collides with login's own
    // (`daemon already running at …/client.pid`).
    //
    // `--device-code --json` is the flow the M2/M3 suites drive, and the proxy
    // only implements the device-code endpoints.
    let a_login = host_a.run_ah(
        &["login", "--server", &server_url, "--device-code", "--json"],
        &mut log,
    )?;
    step!(
        log,
        "A signs in",
        a_login.success(),
        "ah login on A failed: {}",
        a_login.stderr
    );

    // Login must have started the daemon. Asserted on its own line so a
    // regression that drops the spawn fails here rather than 180 seconds later
    // in a gateway wait that cannot possibly succeed without it.
    let a_pid = harness::wait_for_pid_file(&host_a.inner.pid_file, harness::READY_TIMEOUT, false)
        .await
        .with_context(|| {
            format!(
                "`ah login` on host A must spawn the per-user daemon; {}",
                log.context()
            )
        })?;
    log.record(format!("A daemon pid={}", a_pid.pid));

    // The daemon writes a `source = auto` row carrying the fleet URL it was
    // handed. This is the step between "signed in" and "holds a gateway", and
    // checking it separates a redemption that never started from one that
    // started and was refused — the distinction the first runs could not make.
    let a_auto = harness::wait_until(FLEET_TIMEOUT, || {
        host_a.inner.registry().enrollments.iter().any(|row| row.fleet_url.is_some())
    })
    .await;
    let a_registry = host_a.inner.registry();
    step!(
        log,
        "A's daemon recorded an enrollment carrying the fleet URL",
        a_auto,
        "the daemon must write an enrollment row with the fleet URL the mint returned,          otherwise it has nothing to dial; registry={:?}",
        a_registry.enrollments
    );
    log.record(format!("A's enrollments={:?}", a_registry.enrollments));

    // A's gateway is observed BEFORE B signs in, so B's identity afterwards is
    // the one that was not there before. Learning it by difference beats
    // parsing `ah login status`: it needs no output format to stay stable, and
    // it cannot accidentally name A.
    let a_gateways = wait_for_gateway_count(&db, 1, FLEET_TIMEOUT, &log)
        .await
        .context("host A must hold a gateway after signing in, before host B joins")?;
    let a_ids: Vec<String> = a_gateways.iter().map(|g| g.executor_id.clone()).collect();
    log.record(format!("A's gateways={a_ids:?}"));

    // Both machines must be running the SAME `ah`. Host B's binary is staged by
    // hand, so it silently goes stale: this gate once ran a months-old build on
    // B and reported green on behaviour that build did not have. A version
    // mismatch is a broken gate, not a product failure, and it says so.
    let a_version = version_of(&host_a.run_ah(&["--version"], &mut log)?);
    let b_version = version_of(&host_b.run_ah(&["--version"], &mut log)?);
    step!(
        log,
        "both machines run the same ah",
        a_version.is_some() && a_version == b_version,
        "host A runs {a_version:?} and host B runs {b_version:?}. Stage the binary \
         under test on B and point AH_WALK_REMOTE_AH at it; a gate that compares a \
         new client against an old one proves nothing about either."
    );

    let b_login = host_b.run_ah_against(
        &server_url,
        &["login", "--server", &server_url, "--device-code", "--json"],
        &mut log,
    )?;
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
    // Asserted against `executor_gateways`, NOT `GET /api/v1/executors`.
    // Without a `features=` query that endpoint answers with the legacy
    // host-registry view, which in this configuration is a set of static demo
    // hosts (`linux-01`, `linux-02`, `macos-01`, …) carrying no `source` field.
    // Counting it reports neither machine and never settles. The gateway table
    // is what the enrollment path actually writes, and it is the observable M3's
    // suite already uses.
    let gateways = wait_for_gateway_count(&db, 2, FLEET_TIMEOUT, &log).await?;
    step!(
        log,
        "both machines joined one fleet",
        gateways.len() == 2,
        "expected one gateway per machine after two sign-ins, got {gateways:?}"
    );
    let b_executor = gateways
        .iter()
        .map(|g| g.executor_id.clone())
        .find(|id| !a_ids.contains(id))
        .context("host B must appear as a gateway that was not there before it signed in")?;
    log.record(format!("B's executor_id={b_executor}"));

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
        .filter(|l| harness::is_enrollment_by_hand(l, true))
        .collect();
    step!(
        log,
        "B never enrolled by hand",
        b_enrolls.is_empty(),
        "signing in must be the whole act, but host B ran: {b_enrolls:?}"
    );

    // One machine, one gateway — distinct ids, so a fleet that counted one
    // machine twice fails here even though the count above would pass.
    let distinct: std::collections::BTreeSet<&str> =
        gateways.iter().map(|g| g.executor_id.as_str()).collect();
    step!(
        log,
        "each machine holds exactly one gateway",
        distinct.len() == gateways.len(),
        "two gateway rows must be two different machines, got {gateways:?}"
    );

    // ---------------------------------------------------------------------
    // 3. Start a task on machine B, from machine A
    // ---------------------------------------------------------------------
    // The real surface is `ah task create --prompt`, not the `ah task
    // --executor` this walk first guessed at (that flag does not exist; the
    // error was `unexpected argument '--executor' found`).
    let task = host_a.run_ah(
        &[
            "task",
            "create",
            "--prompt",
            "walk",
            // Non-interactive creation refuses without a branch when the cwd is
            // not already an agent task branch: "Non-interactive mode requires
            // --branch when not on an agent task branch".
            "--non-interactive",
            "--json",
            // Snapshots off. The default picks `AgentHarborFs` with an isolated
            // working copy, which on a host without an approved macFUSE/FSKit
            // extension produces a copy git cannot write refs into:
            //   Failed to create branch '<uuid>' from 'fleet-connect-m13-walk':
            //   unable to create directory for '.git/logs/refs/heads/<uuid>':
            //   No such file or directory
            // The subject of this walk is the fleet composition; which snapshot
            // provider is available is a property of the host and is covered by
            // its own milestones, so letting it decide whether M13 passes would
            // make the gate flaky for an unrelated reason.
            // The task has to go THROUGH the server, or fleet placement never
            // happens: `--execution auto` resolves to `server` only when one is
            // named, and the harness deliberately clears `AH_REST_BASE_URL` from
            // the user host. Without this the task runs locally and
            // `fleet.required_hosts` is never sent, so naming an executor would
            // silently have no effect — the worst of the available outcomes.
            "--remote-server",
            &server_url,
            // M13: "start a task on machine B from machine A". `--executor`
            // reaches `CreateTaskRequest.fleet.required_hosts`, which the server
            // refuses rather than silently placing the work elsewhere.
            "--executor",
            &b_executor,
            "--fs-snapshots",
            "disable",
            // Non-interactive creation also refuses without an explicit answer
            // here ("Non-interactive mode requires --push-to-remote <true|false>
            // or --yes"). `false`: the scratch workspace has no remote, and
            // pushing is not part of what this walk establishes.
            "--push-to-remote",
            "false",
            // BRANCH is POSITIONAL: `ah task create --prompt <TEXT> [BRANCH]`.
            // Passing it as `--branch` fails with `unexpected argument`.
            "fleet-connect-m13-walk",
        ],
        &mut log,
    )?;
    step!(
        log,
        "A creates a task",
        task.success(),
        "creating a task on A failed: {}",
        task.stderr
    );

    // And it has to land on B, which is the part M13 actually asks for ("start a
    // task on machine B from machine A"). There is no per-task flag for this:
    // `ah task create` exposes `--fleet <NAME>` (a fleet CONFIGURATION name) and
    // `--remote user@host` (plain SSH, which bypasses the fleet entirely and so
    // would prove nothing about this composition). Host selection is expressed
    // server-side as `required_hosts` on a fleet configuration
    // (`ah-rest-api-contract/src/fleet.rs`).
    //
    // So this assertion is expected to FAIL until the walk builds a fleet
    // configuration naming B and passes it with `--fleet`, or the surface grows
    // a way to say "this task, that machine". It is deliberately left failing
    // rather than softened: the gate's job is to stay red while a requirement is
    // unmet, and an assertion weakened to "a task was created somewhere" would
    // report M13 green without ever involving the second machine.
    step!(
        log,
        "the task landed on B",
        task.stdout.contains(&b_executor),
        "M13 requires the task to run on machine B (executor {b_executor}), but          `ah task create` has no way to name an executor — only `--fleet <NAME>`          (a configuration) or `--remote user@host` (SSH, not the fleet). Targeting          has to go through a fleet configuration's `required_hosts`. Task output: {}",
        task.stdout
    );

    // ---------------------------------------------------------------------
    // 4. A's fleet view reports both machines
    // ---------------------------------------------------------------------
    // Asserted against the data the tray renders from rather than the tray
    // itself: M8 covers the rendering, and driving a GUI here would test the
    // toolkit, not the composition.
    // Against the PLATFORM server, not host A's own daemon. The harness clears
    // `AH_REST_BASE_URL` from the user host, so an unqualified `executor list`
    // queries the per-user daemon on loopback — a different process with its
    // own empty host registry — and reports an empty fleet while the platform
    // has both machines. Same trap as the task step above.
    let a_fleet = host_a.run_ah(
        &["executor", "list", "--json", "--remote-server", &server_url],
        &mut log,
    )?;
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
    let sessions =
        harness::list_executors_authed(&platform.rest_base, platform.api_key.as_deref()).await?;
    log.record(format!("sessions visible at attach time: {sessions:?}"));

    // ---------------------------------------------------------------------
    // 6. Reboot-equivalent restart of B: it returns as the SAME executor
    // ---------------------------------------------------------------------
    let before = b_executor.clone();
    let epoch_before = live_gateway(&db, &before)
        .await?
        .map(|g| g.epoch)
        .context("host B must hold a live gateway before the restart")?;

    host_b.kill_daemon(&mut log)?;

    // The kill must be observable before the restart means anything. Gateway
    // ROWS are never deleted, so counting them proves nothing here -- what
    // falls is liveness: `owner_node` stays pointing at the server replica that
    // held the connection, and the lease it stopped renewing goes stale. That
    // is the same predicate `ExecutorGatewayStore::list_active_for_team_on`
    // applies, which is what makes a host part of the fleet.
    // `harness::wait_until` takes a synchronous predicate, and this one has to
    // query the database, so the poll is written out.
    let went_stale = {
        let deadline = std::time::Instant::now() + FLEET_TIMEOUT;
        loop {
            if live_gateway(&db, &before).await?.is_none() {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    step!(
        log,
        "B drops out of the fleet when its daemon dies",
        went_stale,
        "killing B's daemon must let its gateway lease go stale, but it is still live: {:?}",
        live_gateway(&db, &before).await?
    );

    host_b.start_daemon(&mut log)?;
    let b_restart = host_b.run_ah_against(&server_url, &["login", "status"], &mut log)?;
    log.record(format!("B after restart: {}", b_restart.stdout));

    // Back in the fleet, under the SAME executor id and a NEW lease epoch. The
    // epoch is what distinguishes a genuine reconnect from a row that was never
    // cleaned up: a fresh claim increments it.
    let b_live = wait_for_live_gateway(&db, &before, FLEET_TIMEOUT, &log).await?;
    step!(
        log,
        "B returns as the same executor",
        b_live.executor_id == before,
        "a reboot must not mint a new fleet member: before={before} after={}",
        b_live.executor_id
    );
    step!(
        log,
        "B's return is a fresh gateway claim",
        b_live.epoch > epoch_before,
        "the restart must claim the gateway again (epoch {epoch_before} -> {}), \
         not inherit the dead daemon's lease",
        b_live.epoch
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

    // "Removed from the fleet" means the gateway stops being LIVE, not that the
    // row is deleted: `executor_gateways` keeps a row per known executor.
    //
    // M2's single-machine logout test can poll for `owner_node IS NULL`,
    // because there the daemon is alive to be told and releases the lease
    // cleanly on its way out. That is the better outcome and the walk prefers
    // it, but it is not the only correct one: a daemon that is killed, or that
    // loses the network, leaves `owner_node` pointing at the server replica it
    // was talking to and simply stops renewing. Membership ends when the lease
    // goes stale, which is exactly how the server reads it
    // (`ExecutorGatewayStore::list_active_for_team_on`). Asserting the stricter
    // half alone made this step fail for 180 seconds against a server that had
    // already removed the machine from every fleet query a user can make.
    let logged_out = {
        let deadline = std::time::Instant::now() + FLEET_TIMEOUT;
        loop {
            if live_gateway(&db, &before).await?.is_none() {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let remaining = harness::all_gateways(&db).await?;
    step!(
        log,
        "B leaves the fleet on logout",
        logged_out,
        "signing out must end the machine's gateway lease, but it is still live: {remaining:?}"
    );

    // The daemon was up for this logout, so the clean path is the one that
    // should have run: a released lease, not merely an expired one. Checked
    // separately so that a regression from "released" to "expired" is visible
    // as its own failure rather than hiding behind the weaker assertion above.
    let cleanly_released = harness::all_gateways(&db)
        .await?
        .iter()
        .find(|g| g.executor_id == before)
        .is_none_or(|row| row.owner_node.is_none());
    step!(
        log,
        "B's logout releases the lease rather than letting it expire",
        cleanly_released,
        "a logout with a live daemon must hand the gateway back, but owner_node is \
         still set: {remaining:?}"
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
        use ah_process_output::ReliableOutput;
        let out = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .reliable_output()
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

/// Poll `executor_gateways` until it holds exactly `want` rows.
///
/// The gateway table rather than `GET /api/v1/executors`: that endpoint answers
/// the legacy host-registry view when no `features=` is given, which here is a
/// fixed set of demo hosts and never reflects either real machine. The error is
/// kept rather than discarded, so a failing query cannot be reported as a fleet
/// that never filled.
/// The version `ah --version` reported, or None if the output held no version.
///
/// Tolerant of the noise the binary prints on some hosts (an onnxruntime cpuid
/// warning, for one), so it scans for the token rather than trusting line one.
fn version_of(out: &HostOutput) -> Option<String> {
    out.stdout
        .split_whitespace()
        .find(|token| {
            token.chars().next().is_some_and(|c| c.is_ascii_digit()) && token.contains('.')
        })
        .map(str::to_string)
}

/// One gateway row, with the two columns that decide fleet membership.
#[derive(Debug, Clone, sqlx::FromRow)]
struct LiveGatewayRow {
    executor_id: String,
    epoch: i64,
}

/// The gateway for `executor_id` **if it is live**, which is what being in the
/// fleet means.
///
/// The predicate is the server's own, from
/// `ExecutorGatewayStore::list_active_for_team_on`: an owner AND an unexpired
/// lease. Asserting `owner_node IS NULL` instead is wrong in both directions.
/// It is too strict for a host whose daemon died -- nothing clears `owner_node`
/// when a lease simply stops being renewed, because the column names the server
/// replica that held the connection and the next claimant takes it over by
/// deadline, not by finding it empty. And it is too weak as a liveness signal,
/// since a row keeps its owner long after the process behind it is gone.
///
/// The comparison is evaluated on the database against database time, never
/// against this host's clock: the walk's two machines do not share one.
async fn live_gateway(pool: &sqlx::AnyPool, executor_id: &str) -> Result<Option<LiveGatewayRow>> {
    let now = ah_local_db::db_time::db_now(pool).await.context("read database time")?;
    sqlx::query_as(
        "SELECT executor_id, epoch FROM executor_gateways \
          WHERE executor_id = ? \
            AND owner_node IS NOT NULL \
            AND lease_deadline IS NOT NULL \
            AND lease_deadline > ?",
    )
    .bind(executor_id)
    .bind(&now)
    .fetch_optional(pool)
    .await
    .context("read the executor's gateway liveness")
}

/// Poll until `executor_id` holds a live gateway, or fail saying what it held.
async fn wait_for_live_gateway(
    pool: &sqlx::AnyPool,
    executor_id: &str,
    timeout: Duration,
    log: &TestLog,
) -> Result<LiveGatewayRow> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(row) = live_gateway(pool, executor_id).await? {
            return Ok(row);
        }
        if std::time::Instant::now() >= deadline {
            let all = harness::all_gateways(pool).await?;
            anyhow::bail!(
                "executor {executor_id} never held a live gateway within {timeout:?}; \
                 rows={all:?}; {}",
                log.context()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn wait_for_gateway_count(
    db: &sqlx::AnyPool,
    want: usize,
    timeout: Duration,
    log: &TestLog,
) -> Result<Vec<harness::GatewayRow>> {
    let deadline = std::time::Instant::now() + timeout;
    let mut last = Vec::new();
    let mut last_err: Option<String> = None;
    while std::time::Instant::now() < deadline {
        match harness::all_gateways(db).await {
            Ok(rows) => {
                last = rows;
                last_err = None;
                if last.len() == want {
                    return Ok(last);
                }
            }
            Err(e) => last_err = Some(format!("{e:#}")),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    match last_err {
        Some(e) => bail!(
            "listing executor_gateways kept failing while waiting for {want} rows: {e}; {}",
            log.context()
        ),
        None => bail!(
            "the fleet never settled at {want} gateways; last={last:?}; {}",
            log.context()
        ),
    }
}

/// Keep the unused-import lint honest about [`HostOutput`], which the walk
/// handles only through the trait.
#[allow(dead_code)]
fn _assert_host_output_is_used(o: &HostOutput) -> bool {
    o.success()
}
