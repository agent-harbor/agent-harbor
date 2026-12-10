// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M4, deliverable 9, the real-process half of
//! `test_session_supervision_launch_inventory_surfaces_admitted_or_unmanaged`:
//! a launch surface that `PRODUCTION_LAUNCH_INVENTORY`
//! (`crates/ah-session-supervision/src/production_inventory.rs`) records as
//! `UnmanagedUntilRouted` runs its agent and claims no ledger row ("A surface
//! not yet routed stays unmanaged or `legacy_unmanaged` and claims no ledger
//! row"; §3.1, §3.2).
//!
//! - `test_session_supervision_unrouted_ask_claims_no_ledger_row`:
//!   `ah ask --only-agents --include claude` (`AskOrResearchLocalAgent`,
//!   `parallel_query::run_agent_command`) runs the agent's one-shot CLI and
//!   prints its answer, and the daemon's ledger holds no obligation.
//! - `test_session_supervision_unrouted_agent_start_claims_no_ledger_row`:
//!   `ah agent start --non-interactive` (`AcpOrGuiAgent`,
//!   `AgentStartArgs::run`) runs the agent, and the ledger holds no
//!   obligation, for its session or any other.
//!
//! Each test first checks that the inventory still records its surface as
//! unmanaged: when a surface is routed, its entry changes and this test must
//! change with it (a routed surface claims a row by design).
//!
//! The world (`common/supervised_daemon_world.rs`) is the real daemon of this
//! build in a delegated transient user service, serving the same namespace
//! the launches use, so a launch that registered with it, or wrote the
//! ledger in any way, would leave the row in its own `daemon.sqlite`.
//! Stand-ins, and why they are allowed:
//! - the **agent** is a `sh` script, behind `AH_CLAUDE_BINARY` (which `ah
//!   agent start` and the ask's availability probe read) and as `claude` on
//!   `PATH` (which the ask's dispatch runs), because no provider is reachable
//!   from the test (no credentials, no network). It records each run with its
//!   pid, which is the evidence that the launch ran;
//! - `ah ask` gets `DISPLAY` set to a name no server answers: the ask
//!   creates its display session before it selects providers, and with no
//!   display it starts a nested Wayland compositor, which an agent-only ask
//!   never uses. With `DISPLAY` set it starts nothing (`DisplaySession::
//!   ensure_linux`).
//!
//! Not exercised here, and why: the ACP and empty-start forms of `ah agent
//! start` need an agent that speaks ACP, which a script cannot stand in for
//! cheaply; the TUI (`TuiMultiplexerTask`) needs a multiplexer; the VM,
//! in-VM and cloud surfaces need a VM. `CloudVmOutbox`'s ledger half runs
//! against its simulator in `cloud_vm_session_launcher_m2.rs`
//! (`test_session_supervision_cloud_vm_outbox_launch_claims_no_ledger_row`).

#![cfg(target_os = "linux")]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;
#[path = "common/supervised_daemon_world.rs"]
mod supervised_daemon_world;

use std::ffi::OsString;
use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use ah_session_supervision::{
    ProductionLaunchClassification, ProductionLaunchSurface, production_launch_entry,
};
use failure_log::FailureLog;
use supervised_daemon_world::{PATIENCE, World, require_user_manager};

const SUITE: &str = "session-supervision-unrouted-surfaces";

/// What the stand-in agent prints as its answer.
const ANSWER: &str = "UNROUTED-SURFACE-AGENT-ANSWER";

/// Fail unless the inventory records `surface` as not routed yet.
fn require_unrouted(surface: ProductionLaunchSurface, log: &FailureLog) {
    let entry = production_launch_entry(surface).expect("the surface is inventoried");
    assert!(
        matches!(
            entry.classification,
            ProductionLaunchClassification::UnmanagedUntilRouted { .. }
        ),
        "{surface:?} is no longer recorded as unmanaged ({:?}); a routed surface claims a \
         ledger row, so this test must change with it; log: {}",
        entry.classification,
        log.path().display()
    );
}

/// Every obligation row in the daemon's ledger, as `session_id`s. The query
/// fails (and so does the test) if the table is missing, so an empty answer
/// is an empty table, not an unreadable ledger.
fn all_obligations(world: &World) -> Vec<String> {
    world.ledger_texts("SELECT session_id FROM session_obligations", "")
}

/// An agent that records its run, prints its answer naming its own pid, and
/// exits.
fn answering_agent(world: &World) {
    world.write_agent(&format!("echo \"{ANSWER}-$$\"\nexit 0\n"));
}

/// Fail unless the daemon has created its ledger. Checked before the first
/// read: opening a missing file creates and migrates an empty ledger, which
/// would then answer "no obligation" for a path the daemon never wrote.
fn require_daemon_ledger(world: &World, log: &FailureLog) {
    let ledger = world.ledger_path();
    assert!(
        ledger.is_file(),
        "the daemon did not create its ledger at {}; log: {}",
        ledger.display(),
        log.path().display()
    );
}

/// Assert, after a grace period for a late writer, that the ledger holds no
/// obligation at all.
fn assert_no_obligation(world: &World, what: &str, log: &mut FailureLog) {
    std::thread::sleep(Duration::from_secs(3));
    let rows = all_obligations(world);
    log.note(&format!("obligations after {what}: {rows:?}"));
    assert!(
        rows.iter().all(|row| !row.starts_with('<')),
        "the ledger could not be read: {rows:?}; log: {}",
        log.path().display()
    );
    assert!(
        rows.is_empty(),
        "{what} claimed a ledger row: {rows:?}; log: {}",
        log.path().display()
    );
}

#[test]
fn test_session_supervision_unrouted_ask_claims_no_ledger_row() {
    const NAME: &str = "test_session_supervision_unrouted_ask_claims_no_ledger_row";
    let mut log = FailureLog::new(SUITE, NAME);
    require_unrouted(ProductionLaunchSurface::AskOrResearchLocalAgent, &log);
    require_user_manager();
    let mut world = World::new("ahua");
    answering_agent(&world);
    world.start_daemon(&mut log);
    require_daemon_ledger(&world, &log);
    assert_no_obligation(&world, "the daemon's start", &mut log);

    let bin = world.agent.parent().expect("the agent's directory").to_path_buf();
    let mut path = OsString::from(bin.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    let output = world
        .ah()
        .args([
            "ask",
            "--only-agents",
            "--include",
            "claude",
            "--non-interactive",
            "--json",
            "what is two and two",
        ])
        .env("PATH", path)
        .env("DISPLAY", ":ah-unrouted-surface-test-no-server")
        .env_remove("WAYLAND_DISPLAY")
        .reliable_output()
        .expect("run ah ask");
    log.output("ah ask --only-agents --include claude", &output);
    assert!(
        output.status.success(),
        "ah ask failed; log: {}",
        log.path().display()
    );

    // The launch ran: the stand-in recorded one run (the availability
    // probe's `--version` records nothing), and its answer, naming that
    // run's pid, is what the ask printed.
    let runs = world.started_agents();
    log.note(&format!("agent runs: {runs:?}"));
    assert_eq!(
        runs.len(),
        1,
        "the ask did not run the agent exactly once; log: {}",
        log.path().display()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("{ANSWER}-{}", runs[0].1)),
        "the ask did not print the agent's answer; log: {}",
        log.path().display()
    );

    assert_no_obligation(&world, "ah ask", &mut log);
}

#[test]
fn test_session_supervision_unrouted_agent_start_claims_no_ledger_row() {
    const NAME: &str = "test_session_supervision_unrouted_agent_start_claims_no_ledger_row";
    let mut log = FailureLog::new(SUITE, NAME);
    require_unrouted(ProductionLaunchSurface::AcpOrGuiAgent, &log);
    require_user_manager();
    let mut world = World::new("ahus");
    answering_agent(&world);
    world.start_daemon(&mut log);
    require_daemon_ledger(&world, &log);
    assert_no_obligation(&world, "the daemon's start", &mut log);

    let output = world
        .ah()
        .args([
            "agent",
            "start",
            "--agent",
            "claude",
            "--no-sandbox",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--prompt",
            "say something",
            "--cwd",
        ])
        .arg(&world.repo)
        .reliable_output()
        .expect("run ah agent start");
    log.output("ah agent start --non-interactive", &output);
    assert!(
        output.status.success(),
        "ah agent start failed; log: {}",
        log.path().display()
    );
    world.wait("the agent to have run", PATIENCE, &mut log, || {
        !world.started_agents().is_empty()
    });
    let runs = world.started_agents();
    log.note(&format!("agent runs: {runs:?}"));
    assert_eq!(
        runs.len(),
        1,
        "ah agent start did not run the agent exactly once; log: {}",
        log.path().display()
    );

    assert_no_obligation(&world, "ah agent start", &mut log);
}
