// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pending registry tells a surface that lists its requests elsewhere
//! (a server's inbox) when they change, and when each was parked
//! (`specs/Inbox-Prioritization.md` § Inbox Items, `security_approval`).
//!
//! - A request that parks, and its resolution, each call the change hook.
//! - A request that times out calls it too, once it leaves.
//! - `list_pending_since` gives each pending request with when it parked.
//!
//! # Mocks
//!
//! None: the real registry, parked on a real thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ah_sudo_broker::{
    ApprovalDecider as _, ApprovalOutcome, PeerIdentity, PendingRegistry, SudoApprovalRequest,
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

fn counting(registry: &PendingRegistry) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    registry.on_change(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    calls
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_park_and_its_resolution_each_call_the_change_hook() {
    let registry = PendingRegistry::new();
    let calls = counting(&registry);
    let before = SystemTime::now();
    let parked = registry.clone();
    let decided = std::thread::spawn(move || parked.decide(&request(4)));
    // The hook runs after the park releases the registry's lock.
    wait_until("the park calls the hook", || {
        calls.load(Ordering::SeqCst) == 1
    });
    let pending = registry.list_pending_since();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0.id, 4);
    assert!(pending[0].1 >= before, "parked after the test began");

    assert!(registry.resolve(4, ApprovalOutcome::allow()));
    decided.join().expect("decide thread").expect("decided");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the resolution, once");
    assert!(registry.list_pending_since().is_empty());
    assert!(
        !registry.resolve(4, ApprovalOutcome::allow()),
        "already resolved"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a refused resolution changes nothing"
    );
}

#[test]
fn a_request_that_times_out_calls_the_change_hook_as_it_leaves() {
    let registry = PendingRegistry::with_timeout(Duration::from_millis(50));
    let calls = counting(&registry);
    let outcome = registry.decide(&request(5));
    assert!(outcome.is_err(), "a timed-out request fails closed");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the park and the departure"
    );
    assert!(registry.list_pending_since().is_empty());
}
