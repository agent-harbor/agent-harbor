// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker hands decision requests to its decision service, and only from
//! a verified peer (`specs/Interactive-Login-Requests.md` APR-AREQ14).
//!
//! The clients are real processes: the probe pinned at a `/nix/store` path
//! (`nix-store --add`) and a user-writable copy of it. The decision service's
//! TPM and polkit are fakes, so what is observed is the broker's routing: who
//! reaches the service, and which process polkit is asked about.
//!
//! Run: `cargo nextest run -p ah-key-custody --test decision_broker`

#![cfg(target_os = "linux")]

mod support;

use std::sync::{Arc, Mutex};

use ah_key_custody::decision::{DecisionService, DecisionTpm, PersonCheck, StoredDecisionKey};
use ah_key_custody::{Refusal, RefusalCode, Request, Response};
use support::{TestBroker, TestLog, pinned_probe, short_tempdir, user_writable_copy};

/// A TPM that hands out one fixed key and a fixed signature.
struct FixedTpm;

impl DecisionTpm for FixedTpm {
    fn create(&self) -> Result<StoredDecisionKey, Refusal> {
        let mut public_key = vec![0x04];
        public_key.extend_from_slice(&[7; 64]);
        Ok(StoredDecisionKey::new(
            public_key,
            b"public".to_vec(),
            b"private".to_vec(),
            vec![1; 32],
        ))
    }

    fn sign(&self, _key: &StoredDecisionKey, _digest: &[u8; 32]) -> Result<[u8; 64], Refusal> {
        Ok([9; 64])
    }
}

/// A polkit that confirms and records which process it was asked about.
#[derive(Clone, Default)]
struct RecordingPerson(Arc<Mutex<Vec<i32>>>);

impl PersonCheck for RecordingPerson {
    fn confirm(&self, pid: i32, _prompt: &str) -> Result<(), Refusal> {
        self.0.lock().unwrap().push(pid);
        Ok(())
    }
}

fn line(request: &Request) -> String {
    request.encode()
}

/// A pinned Agent Harbor executable's decision requests reach the decision
/// service, and polkit is asked about that very process. A user-writable copy
/// of the same executable is refused before the service sees anything, so
/// polkit is never asked about it.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn decision_requests_reach_the_service_only_from_a_verified_peer() {
    let mut log = TestLog::new("decision_requests_reach_the_service_only_from_a_verified_peer");
    let pinned = pinned_probe();
    let copy_dir = short_tempdir();
    let copy = user_writable_copy(copy_dir.path());
    let keys_dir = short_tempdir();
    let person = RecordingPerson::default();
    let service = DecisionService::new(
        &keys_dir.path().join("decision-keys"),
        Box::new(FixedTpm),
        Box::new(person.clone()),
    )
    .expect("service");
    // Three connections: pinned create, pinned sign, copy sign.
    let broker = TestBroker::start_decisions(std::slice::from_ref(&pinned), 3, service);
    let socket = broker.socket.to_str().expect("UTF-8 socket path").to_string();

    let create = line(&Request::DecisionCreate {
        name: "codetracer".to_string(),
    });
    let sign = line(&Request::DecisionSign {
        name: "codetracer".to_string(),
        message: b"ah-approval-decision-v1\nreq\nchallenge\ndigest".to_vec(),
        prompt: "Approve approval request req".to_string(),
    });
    let run = |log: &mut TestLog, exe: &std::path::Path, request: &str| {
        support::run_probe(log, exe, &["line", &socket, request], &[], b"")
            .unwrap_or_else(|error| panic!("probe failed: {error}\n{}", log.context()))
    };

    let created = run(&mut log, &pinned, &create);
    assert!(
        matches!(Response::parse(&created), Ok(Response::DecisionKey(_))),
        "the pinned probe's DECISION-CREATE is served: {created}\n{}",
        log.context()
    );
    let signed = run(&mut log, &pinned, &sign);
    assert!(
        matches!(Response::parse(&signed), Ok(Response::Signature(_))),
        "the pinned probe's DECISION-SIGN is served: {signed}\n{}",
        log.context()
    );
    let refused = run(&mut log, &copy, &sign);
    match Response::parse(&refused) {
        Ok(Response::Refused(refusal)) => assert_eq!(refusal.code, RefusalCode::NotPinned),
        other => panic!("the copy is refused: {other:?}\n{}", log.context()),
    }

    let outcomes = broker.finish();
    let asked = person.0.lock().unwrap().clone();
    log.record(format!(
        "polkit asked about {asked:?}; outcomes {outcomes:?}"
    ));
    assert_eq!(
        asked.len(),
        1,
        "polkit is asked once, for the pinned probe's signature"
    );
    assert_eq!(
        Some(asked[0]),
        outcomes[1].judged_pid,
        "polkit is asked about the process that sent the request"
    );
}

/// A broker that holds no decision keys refuses decision requests `no-tpm`,
/// even from a verified peer.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn a_broker_without_decision_keys_refuses_decision_requests() {
    let mut log = TestLog::new("a_broker_without_decision_keys_refuses_decision_requests");
    let pinned = pinned_probe();
    let broker = TestBroker::start(std::slice::from_ref(&pinned), 1);
    let socket = broker.socket.to_str().expect("UTF-8 socket path").to_string();
    let create = line(&Request::DecisionCreate {
        name: "codetracer".to_string(),
    });
    let answer = support::run_probe(&mut log, &pinned, &["line", &socket, &create], &[], b"")
        .unwrap_or_else(|error| panic!("probe failed: {error}\n{}", log.context()));
    match Response::parse(&answer) {
        Ok(Response::Refused(refusal)) => assert_eq!(refusal.code, RefusalCode::NoTpm),
        other => panic!("refused no-tpm: {other:?}\n{}", log.context()),
    }
    broker.finish();
}
