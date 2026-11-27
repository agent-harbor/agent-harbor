// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The viewer registry's routing, focus order, leases, process identity and
//! admission (Handling-AH-URL-Scheme.md, "Intent delivery to session viewers";
//! M9e, deliverable 1).
//!
//! Mocks, justified: the process table is a fake because a test cannot make the
//! operating system start a process with a chosen start time, nor reuse a pid on
//! demand. The clock is an integer argument so a lease can be expired exactly
//! at its boundary. Everything under test is real: the registry, the lease rule,
//! the liveness rule, the routing order and the admission.

use std::collections::HashMap;

use ah_desktop_focus::dashboard_registry::{Caller, LEASE_MS, ProcessTable, Refusal};
use ah_desktop_focus::viewer_registry::{ViewerRegistration, ViewerRegistry};

const OWNER_UID: u32 = 1004;

/// A process table whose start times the test chooses. A pid absent from it
/// has exited.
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

fn viewer(id: &str, pid: u32, start_time: u64, session: &str) -> ViewerRegistration {
    ViewerRegistration {
        id: id.to_string(),
        pid,
        process_start_time: start_time,
        uid: OWNER_UID,
        session_id: session.to_string(),
        title_beacon: format!("ah:{id}"),
    }
}

/// The ids a session's intent is routed to at `now`, in order.
fn routed(
    registry: &ViewerRegistry,
    session: &str,
    now: u64,
    procs: &FakeProcesses,
) -> Vec<String> {
    registry.route(session, now, procs).into_iter().map(|v| v.id.clone()).collect()
}

#[test]
fn a_viewer_is_routed_only_for_the_session_it_shows() {
    let procs = FakeProcesses::default().with(10, 100).with(11, 110);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    registry.register(&user_client(), viewer("a", 10, 100, "S1"), 0).unwrap();
    registry.register(&user_client(), viewer("b", 11, 110, "S2"), 0).unwrap();

    assert_eq!(routed(&registry, "S1", 0, &procs), vec!["a"]);
    assert_eq!(routed(&registry, "S2", 0, &procs), vec!["b"]);
    // A session with no viewer routes nowhere, so the caller can fall back.
    assert!(routed(&registry, "S3", 0, &procs).is_empty());
}

#[test]
fn the_most_recently_focused_viewer_comes_first() {
    let procs = FakeProcesses::default().with(10, 100).with(11, 110).with(12, 120);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    for (id, pid, start) in [("old", 10, 100), ("mid", 11, 110), ("new", 12, 120)] {
        registry.register(&user_client(), viewer(id, pid, start, "S1"), 0).unwrap();
    }
    // `old` was focused last, then `mid`, against the registration order; `new`
    // never was.
    registry.report_focus(&user_client(), "mid", 5).unwrap();
    registry.report_focus(&user_client(), "old", 9).unwrap();

    assert_eq!(
        routed(&registry, "S1", 9, &procs),
        vec!["old", "mid", "new"]
    );
}

#[test]
fn viewers_that_never_reported_focus_come_last_newest_first() {
    let procs = FakeProcesses::default().with(10, 100).with(11, 110).with(12, 120);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    for (id, pid, start) in [("first", 10, 100), ("second", 11, 110), ("third", 12, 120)] {
        registry.register(&user_client(), viewer(id, pid, start, "S1"), 0).unwrap();
    }

    assert_eq!(
        routed(&registry, "S1", 0, &procs),
        vec!["third", "second", "first"]
    );
}

#[test]
fn a_viewer_whose_lease_ran_out_is_not_routed_until_it_renews() {
    let procs = FakeProcesses::default().with(10, 100);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    registry.register(&user_client(), viewer("a", 10, 100, "S1"), 0).unwrap();

    // The lease holds exactly LEASE_MS and lapses one millisecond later.
    assert_eq!(routed(&registry, "S1", LEASE_MS, &procs), vec!["a"]);
    assert!(routed(&registry, "S1", LEASE_MS + 1, &procs).is_empty());

    registry.renew(&user_client(), "a", LEASE_MS + 1).unwrap();
    assert_eq!(routed(&registry, "S1", LEASE_MS + 1, &procs), vec!["a"]);
}

#[test]
fn a_recycled_pid_is_a_different_process_and_is_not_routed() {
    // The pid 10 now names a process that started later: the viewer is gone.
    let procs = FakeProcesses::default().with(10, 999);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    registry.register(&user_client(), viewer("a", 10, 100, "S1"), 0).unwrap();

    assert!(routed(&registry, "S1", 0, &procs).is_empty());
}

#[test]
fn showing_another_session_moves_the_viewer_to_its_routing() {
    let procs = FakeProcesses::default().with(10, 100);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    registry.register(&user_client(), viewer("a", 10, 100, "S1"), 0).unwrap();

    registry.show_session(&user_client(), "a", "S2", 1).unwrap();

    assert!(routed(&registry, "S1", 1, &procs).is_empty());
    assert_eq!(routed(&registry, "S2", 1, &procs), vec!["a"]);
}

#[test]
fn a_viewer_of_another_uid_is_refused_and_registers_nothing() {
    let procs = FakeProcesses::default().with(10, 100);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    let mut other = viewer("a", 10, 100, "S1");
    other.uid = OWNER_UID + 1;

    assert_eq!(
        registry.register(&user_client(), other, 0),
        Err(Refusal::OtherUser)
    );
    assert!(routed(&registry, "S1", 0, &procs).is_empty());
}

#[test]
fn an_unattested_or_sandboxed_caller_may_not_register_a_viewer() {
    let mut registry = ViewerRegistry::new(OWNER_UID);
    let unattested = Caller {
        uid: OWNER_UID,
        attested: false,
        sandboxed: false,
    };
    let sandboxed = Caller {
        uid: OWNER_UID,
        attested: true,
        sandboxed: true,
    };

    assert_eq!(
        registry.register(&unattested, viewer("a", 10, 100, "S1"), 0),
        Err(Refusal::Unattested)
    );
    assert_eq!(
        registry.register(&sandboxed, viewer("b", 11, 110, "S1"), 0),
        Err(Refusal::Sandboxed)
    );
}

#[test]
fn changing_or_focusing_an_unknown_viewer_is_refused() {
    let mut registry = ViewerRegistry::new(OWNER_UID);

    assert_eq!(
        registry.show_session(&user_client(), "nobody", "S1", 0),
        Err(Refusal::NotRegistered)
    );
    assert_eq!(
        registry.report_focus(&user_client(), "nobody", 0),
        Err(Refusal::NotRegistered)
    );
}

#[test]
fn deregistering_removes_the_viewer_at_once_and_reap_drops_the_dead() {
    let procs = FakeProcesses::default().with(10, 100).with(11, 110);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    registry.register(&user_client(), viewer("a", 10, 100, "S1"), 0).unwrap();
    registry.register(&user_client(), viewer("b", 11, 110, "S1"), 0).unwrap();

    assert!(registry.deregister("a"));
    assert!(!registry.deregister("a"));
    assert_eq!(routed(&registry, "S1", 0, &procs), vec!["b"]);

    // `b` never renews and its lease lapses; reap reports and drops it.
    assert_eq!(registry.reap(LEASE_MS + 1, &procs), vec!["b".to_string()]);
    assert!(routed(&registry, "S1", LEASE_MS + 1, &procs).is_empty());
}

#[test]
fn refocusing_within_one_millisecond_still_moves_the_viewer_first() {
    // Focus reports at the same clock reading must still order by the last
    // report, not by registration: the focus counter is exact.
    let procs = FakeProcesses::default().with(10, 100).with(11, 110);
    let mut registry = ViewerRegistry::new(OWNER_UID);
    registry.register(&user_client(), viewer("a", 10, 100, "S1"), 0).unwrap();
    registry.register(&user_client(), viewer("b", 11, 110, "S1"), 0).unwrap();

    registry.report_focus(&user_client(), "a", 5).unwrap();
    registry.report_focus(&user_client(), "b", 5).unwrap();
    registry.report_focus(&user_client(), "a", 5).unwrap();

    assert_eq!(routed(&registry, "S1", 5, &procs), vec!["a", "b"]);
}
