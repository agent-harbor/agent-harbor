// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Primary selection, leases and admission of the dashboard registry
//! (Handling-AH-URL-Scheme.md, "The primary dashboard"; decisions L5 and L6).
//!
//! Mocks, justified: the process table is a fake because a test cannot make the
//! operating system start a process with a chosen start time, nor reuse a pid on
//! demand. The clock is an integer argument for the same reason, so a lease can
//! be expired exactly at its boundary. Everything under test is real: the
//! registry, the lease rule, the liveness rule, the selection and the admission.

use std::collections::HashMap;

use ah_desktop_focus::dashboard_registry::{
    Caller, DashboardRegistry, LEASE_MS, ProcessTable, Refusal, Registration, SessionKind,
};

const OWNER_UID: u32 = 1004;

/// A process table whose start times the test chooses. A pid absent from the
/// table is a process that has exited.
#[derive(Default)]
struct FakeProcesses(HashMap<u32, u64>);

impl FakeProcesses {
    fn with(mut self, pid: u32, start_time: u64) -> Self {
        self.0.insert(pid, start_time);
        self
    }
}

impl ProcessTable for FakeProcesses {
    fn start_time(&self, pid: u32) -> Option<u64> {
        self.0.get(&pid).copied()
    }
}

fn user_client() -> Caller {
    Caller {
        uid: OWNER_UID,
        attested: true,
        sandboxed: false,
    }
}

fn dashboard(id: &str, pid: u32, start_time: u64, kind: SessionKind) -> Registration {
    Registration {
        id: id.to_string(),
        pid,
        process_start_time: start_time,
        uid: OWNER_UID,
        session_kind: kind,
        title_beacon: format!("ah:{id}"),
    }
}

fn primary_id(registry: &DashboardRegistry, now: u64, procs: &FakeProcesses) -> Option<String> {
    registry.primary(now, procs).map(|r| r.id.clone())
}

#[test]
fn the_earliest_registered_live_local_dashboard_is_primary() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("late", 20, 200, SessionKind::LocalGui),
            5_000,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("early", 10, 100, SessionKind::LocalGui),
            1_000,
        )
        .unwrap();
    registry.renew(&user_client(), "late", 5_000).unwrap();
    registry.renew(&user_client(), "early", 5_000).unwrap();
    assert_eq!(
        primary_id(&registry, 5_000, &procs).as_deref(),
        Some("early")
    );
}

/// Two dashboards that register within the same millisecond keep their
/// arrival order. The ids are chosen so the first to register sorts last: the
/// daemon's ids are random, and ordering by id here once sent a target to the
/// second dashboard (the dashboard_registry_rpc push test, about half the time).
#[test]
fn registrations_in_the_same_millisecond_keep_their_arrival_order() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100);
    registry
        .register(
            &user_client(),
            dashboard("zz-first", 10, 100, SessionKind::LocalGui),
            1_000,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("aa-second", 10, 100, SessionKind::LocalGui),
            1_000,
        )
        .unwrap();
    assert_eq!(
        primary_id(&registry, 1_000, &procs).as_deref(),
        Some("zz-first")
    );
}

#[test]
fn a_local_dashboard_beats_an_earlier_remote_one() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("ssh", 10, 100, SessionKind::Remote),
            1_000,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("gui", 20, 200, SessionKind::LocalGui),
            2_000,
        )
        .unwrap();
    registry.renew(&user_client(), "ssh", 2_000).unwrap();
    registry.renew(&user_client(), "gui", 2_000).unwrap();
    assert_eq!(primary_id(&registry, 2_000, &procs).as_deref(), Some("gui"));
}

#[test]
fn with_only_remote_dashboards_the_earliest_live_one_is_primary() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("ssh-b", 20, 200, SessionKind::Remote),
            2_000,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("ssh-a", 10, 100, SessionKind::Remote),
            1_000,
        )
        .unwrap();
    registry.renew(&user_client(), "ssh-a", 2_000).unwrap();
    registry.renew(&user_client(), "ssh-b", 2_000).unwrap();
    assert_eq!(
        primary_id(&registry, 2_000, &procs).as_deref(),
        Some("ssh-a")
    );
}

#[test]
fn no_live_dashboard_means_no_primary() {
    let registry = DashboardRegistry::new(OWNER_UID);
    assert!(registry.primary(1_000, &FakeProcesses::default()).is_none());
}

#[test]
fn a_lease_is_live_for_ten_seconds_and_no_longer() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100);
    registry
        .register(
            &user_client(),
            dashboard("d", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    assert_eq!(LEASE_MS, 10_000, "the lease is ten seconds");
    assert!(
        registry.primary(LEASE_MS, &procs).is_some(),
        "live at the boundary"
    );
    assert!(
        registry.primary(LEASE_MS + 1, &procs).is_none(),
        "stale one millisecond later"
    );
}

#[test]
fn renewing_the_lease_keeps_a_dashboard_live() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100);
    registry
        .register(
            &user_client(),
            dashboard("d", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry.renew(&user_client(), "d", 9_000).unwrap();
    assert!(
        registry.primary(18_000, &procs).is_some(),
        "renewed at 9 s, live at 18 s"
    );
}

#[test]
fn a_stale_primary_is_replaced_at_once_by_the_next_earliest_live_dashboard() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("first", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("second", 20, 200, SessionKind::LocalGui),
            1_000,
        )
        .unwrap();
    registry.renew(&user_client(), "second", 9_000).unwrap();
    // "first" never renewed: its lease ran out at 10 s.
    assert_eq!(
        primary_id(&registry, 11_000, &procs).as_deref(),
        Some("second")
    );
}

#[test]
fn a_recycled_pid_is_not_the_dashboard() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    // Pid 10 now belongs to a different process, started at 999.
    let procs = FakeProcesses::default().with(10, 999);
    registry
        .register(
            &user_client(),
            dashboard("old", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry.renew(&user_client(), "old", 1_000).unwrap();
    assert!(
        registry.primary(1_000, &procs).is_none(),
        "the start time names another process"
    );
}

#[test]
fn reaping_removes_only_registrations_that_are_no_longer_live() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("dead", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("live", 20, 200, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry.renew(&user_client(), "live", 9_000).unwrap();
    let reaped = registry.reap(12_000, &procs);
    assert_eq!(reaped, vec!["dead".to_string()]);
    assert_eq!(
        primary_id(&registry, 12_000, &procs).as_deref(),
        Some("live")
    );
}

#[test]
fn an_explicit_claim_holds_until_it_is_released_or_its_dashboard_exits() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("early", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("claimed", 20, 200, SessionKind::LocalGui),
            1_000,
        )
        .unwrap();
    registry.renew(&user_client(), "early", 1_000).unwrap();
    registry.renew(&user_client(), "claimed", 1_000).unwrap();
    registry.claim_primary(&user_client(), "claimed", 1_000, &procs).unwrap();
    assert_eq!(
        primary_id(&registry, 1_000, &procs).as_deref(),
        Some("claimed")
    );

    registry.release_claim(&user_client(), "claimed").unwrap();
    assert_eq!(
        primary_id(&registry, 1_000, &procs).as_deref(),
        Some("early")
    );

    registry.claim_primary(&user_client(), "claimed", 1_000, &procs).unwrap();
    // The claimant's lease runs out while "early" keeps renewing: the claim goes
    // with the claimant and the earliest live dashboard is primary again.
    registry.renew(&user_client(), "early", 10_000).unwrap();
    assert_eq!(
        primary_id(&registry, 1_000 + LEASE_MS + 1, &procs).as_deref(),
        Some("early")
    );
}

#[test]
fn a_claim_on_a_dead_or_unknown_dashboard_is_refused() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100);
    registry
        .register(
            &user_client(),
            dashboard("d", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    assert_eq!(
        registry.claim_primary(&user_client(), "d", 20_000, &procs),
        Err(Refusal::NotLive),
        "the lease ran out before the claim"
    );
    assert_eq!(
        registry.claim_primary(&user_client(), "nobody", 0, &procs),
        Err(Refusal::NotRegistered)
    );
}

#[test]
fn the_registry_is_per_user_and_refuses_another_uid() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100);
    let other_user = Caller {
        uid: 2001,
        attested: true,
        sandboxed: false,
    };
    let mut other_dashboard = dashboard("theirs", 10, 100, SessionKind::LocalGui);
    other_dashboard.uid = 2001;
    assert_eq!(
        registry.register(&other_user, other_dashboard, 0),
        Err(Refusal::OtherUser),
        "a dashboard of another uid is never admitted"
    );
    assert!(registry.primary(0, &procs).is_none());
}

#[test]
fn an_unattested_client_cannot_register_or_renew_or_claim() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100);
    let unattested = Caller {
        uid: OWNER_UID,
        attested: false,
        sandboxed: false,
    };
    assert_eq!(
        registry.register(
            &unattested,
            dashboard("d", 10, 100, SessionKind::LocalGui),
            0
        ),
        Err(Refusal::Unattested)
    );
    registry
        .register(
            &user_client(),
            dashboard("d", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    assert_eq!(
        registry.renew(&unattested, "d", 1_000),
        Err(Refusal::Unattested)
    );
    assert_eq!(
        registry.claim_primary(&unattested, "d", 1_000, &procs),
        Err(Refusal::Unattested)
    );
    assert_eq!(
        registry.release_claim(&unattested, "d"),
        Err(Refusal::Unattested)
    );
}

#[test]
fn a_sandboxed_process_cannot_register_a_window_for_the_handler_to_raise() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let sandboxed = Caller {
        uid: OWNER_UID,
        attested: true,
        sandboxed: true,
    };
    assert_eq!(
        registry.register(
            &sandboxed,
            dashboard("d", 10, 100, SessionKind::LocalGui),
            0
        ),
        Err(Refusal::Sandboxed)
    );
}

#[test]
fn a_registration_must_name_the_uid_of_its_caller() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let mut spoofed = dashboard("d", 10, 100, SessionKind::LocalGui);
    spoofed.uid = 2001;
    assert_eq!(
        registry.register(&user_client(), spoofed, 0),
        Err(Refusal::OtherUser),
        "the uid in the request must not differ from the caller's"
    );
}

#[test]
fn deregistering_the_claimant_drops_its_claim_and_promotes_at_once() {
    let mut registry = DashboardRegistry::new(OWNER_UID);
    let procs = FakeProcesses::default().with(10, 100).with(20, 200);
    registry
        .register(
            &user_client(),
            dashboard("early", 10, 100, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry
        .register(
            &user_client(),
            dashboard("claimed", 20, 200, SessionKind::LocalGui),
            0,
        )
        .unwrap();
    registry.claim_primary(&user_client(), "claimed", 0, &procs).unwrap();

    // The claimant's process is still alive and its lease current: only the
    // closed connection says it is gone, and that is enough.
    assert!(registry.deregister("claimed"));
    assert_eq!(primary_id(&registry, 0, &procs).as_deref(), Some("early"));
    assert!(
        !registry.deregister("claimed"),
        "a second removal finds nothing"
    );
    // A later registration under the old id is not the old claimant.
    registry
        .register(
            &user_client(),
            dashboard("claimed", 20, 200, SessionKind::LocalGui),
            1,
        )
        .unwrap();
    assert_eq!(primary_id(&registry, 1, &procs).as_deref(), Some("early"));
}
