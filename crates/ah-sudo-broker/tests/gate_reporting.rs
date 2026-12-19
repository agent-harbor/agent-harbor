// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A broker's escalations are reported to the session's recorder: each
//! request when it parks, and how it ended, so a surface on another host
//! lists it and takes it out (`specs/Sandboxing/Sudo-Broker.md` § Approval
//! transport).
//!
//! - A request is reported parked once it is pending, so a decision that
//!   answers the report finds it, and before the decider blocks on it.
//! - It is reported `approved` or `denied` by the decision it got, and
//!   `expired` when no decision came (a timeout, a dropped surface).
//! - The report never carries the decision's transient credential.
//!
//! # Mocks
//!
//! None: the real registry, parked on a real thread, behind the reporting
//! decider; the reporter is a recording of the calls.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_sudo_broker::{
    ApprovalDecider as _, ApprovalOutcome, Decision, GateOutcome, GateReporter, PeerIdentity,
    PendingRegistry, ReportingDecider, SudoApprovalRequest,
};

fn request(id: u64) -> SudoApprovalRequest {
    SudoApprovalRequest {
        id,
        session_id: "s-1".to_string(),
        requester: PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        },
        command: "systemctl restart docker".to_string(),
        reason: None,
        cwd: "/work".to_string(),
        run_as: "root".to_string(),
        armed: false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Parked(u64),
    Decided(u64, GateOutcome),
}

/// The calls, and for each park whether the request was pending (so
/// resolvable) when it was reported.
struct Recorded {
    registry: PendingRegistry<SudoApprovalRequest>,
    calls: Mutex<Vec<Call>>,
    pending_when_parked: Mutex<Vec<bool>>,
}

impl Recorded {
    fn on(registry: &PendingRegistry<SudoApprovalRequest>) -> Arc<Self> {
        Arc::new(Self {
            registry: registry.clone(),
            calls: Mutex::default(),
            pending_when_parked: Mutex::default(),
        })
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn pending_when_parked(&self) -> Vec<bool> {
        self.pending_when_parked.lock().unwrap().clone()
    }
}

impl GateReporter<SudoApprovalRequest> for Recorded {
    fn parked(&self, request: &SudoApprovalRequest) {
        let pending = self.registry.list_pending().iter().any(|r| r.id == request.id);
        self.pending_when_parked.lock().unwrap().push(pending);
        self.calls.lock().unwrap().push(Call::Parked(request.id));
    }
    fn decided(&self, request: &SudoApprovalRequest, outcome: GateOutcome) {
        self.calls.lock().unwrap().push(Call::Decided(request.id, outcome));
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_request_is_reported_parked_then_by_its_decision() {
    for (outcome, expected) in [
        (ApprovalOutcome::allow(), GateOutcome::Approved),
        (
            ApprovalOutcome {
                decision: Decision::Allow,
                credential: Some("hunter2".to_string()),
            },
            GateOutcome::Approved,
        ),
        (ApprovalOutcome::deny(), GateOutcome::Denied),
    ] {
        let registry = PendingRegistry::<SudoApprovalRequest>::new();
        let reporter = Recorded::on(&registry);
        let decider = ReportingDecider::new(registry.clone(), reporter.clone());
        let parked = std::thread::spawn(move || decider.decide(&request(7)));
        wait_until("the request is reported", || !reporter.calls().is_empty());
        assert_eq!(
            reporter.calls(),
            vec![Call::Parked(7)],
            "reported parked while it waits"
        );
        assert_eq!(
            reporter.pending_when_parked(),
            vec![true],
            "resolvable when reported"
        );
        assert!(registry.resolve(7, outcome.clone()));
        let got = parked.join().expect("decide").expect("an outcome");
        assert_eq!(got, outcome, "the decider passes the outcome through");
        assert_eq!(
            reporter.calls(),
            vec![Call::Parked(7), Call::Decided(7, expected)]
        );
    }
}

#[test]
fn a_request_nobody_decides_is_reported_expired() {
    let registry = PendingRegistry::<SudoApprovalRequest>::with_timeout(Duration::from_millis(50));
    let reporter = Recorded::on(&registry);
    let decider = ReportingDecider::new(registry, reporter.clone());
    assert!(decider.decide(&request(3)).is_err(), "fails closed");
    assert_eq!(
        reporter.calls(),
        vec![Call::Parked(3), Call::Decided(3, GateOutcome::Expired)]
    );
}

#[test]
fn the_outcome_names_match_the_decided_observation() {
    assert_eq!(GateOutcome::Approved.as_str(), "approved");
    assert_eq!(GateOutcome::Denied.as_str(), "denied");
    assert_eq!(GateOutcome::Expired.as_str(), "expired");
}
