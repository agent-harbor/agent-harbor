// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS21 Linux verification: the custody **service** refuses an unverified
//! peer on the socket, and serves the pinned `/nix/store` build.
//!
//! This composes the SDS13 broker harness (`tests/support/mod.rs`) with the
//! SDS21 service path ([`CustodyService`](ah_key_custody::CustodyService)): the
//! broker is bound with `bind_service` behind a content store that holds a
//! planted secret, and three real client processes of the one probe binary,
//! differing only in the file the kernel runs, drive it:
//!
//! 1. **Negative control (positive).** The probe at a pinned, root-owned
//!    `/nix/store` path — a genuine store file added with `nix-store --add`,
//!    standing in for the real Agent Harbor build — is **served**: its `MAC`
//!    served-proof returns the key's MAC, and its `FETCH` returns masked
//!    content on the *same socket*. This is the control that makes the
//!    refusals below non-vacuous: the socket does serve the store binary.
//! 2. A same-user client whose executable is a **copy of the AH binary at a
//!    user-writable path** is **refused** `not-pinned` — the peer gate stops
//!    it before the service ever answers, so it reaches neither the key nor
//!    the content.
//! 3. The same user-writable copy driving a `FETCH` is likewise **refused**
//!    `not-pinned`: no request type gets a user-writable copy past the gate.
//!
//! SDS13 already proved the non-store refusal and the `MAC` positive control;
//! SDS21 strengthens it to the served-store **content** positive control (a
//! budgeted, masked query over the socket) and re-asserts the user-writable
//! copy against the service path. Nothing is mocked; see `tests/support/mod.rs`.

#![cfg(target_os = "linux")]

mod support;

use ah_key_custody::{BudgetLimits, ContentStore};
use support::{TestBroker, TestLog, pinned_probe, short_tempdir, user_writable_copy};

const CHALLENGE: &str = "5344533231"; // "SDS21"

/// An invented credential in the documented `sk-ant-…` shape; not a real key.
const PLANTED_SECRET: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdEf";

#[test]
fn test_custody_service_refuses_unverified_peer() {
    let mut log = TestLog::new("test_custody_service_refuses_unverified_peer");
    let pinned = pinned_probe();
    log.record(format!("pinned probe at {}", pinned.display()));
    let socket_owner = short_tempdir();

    let mut content = ContentStore::new();
    content.insert(
        7,
        format!("entry 7: the key is {PLANTED_SECRET} do not leak it"),
    );

    // Four connections: pinned MAC, pinned FETCH, copy MAC, copy FETCH.
    let broker = TestBroker::start_service(
        std::slice::from_ref(&pinned),
        4,
        content,
        BudgetLimits {
            sessions: 100,
            snippets: 100,
            bytes: 1 << 20,
        },
    );
    let socket = broker.socket.to_str().expect("socket path").to_string();

    // (1a) Positive control: the pinned store binary's MAC is served, and it
    // is the MAC the broker's key makes — the key was used, never released.
    let served = support::run_probe(
        &mut log,
        &pinned,
        &["request", &socket, CHALLENGE],
        &[],
        b"",
    )
    .unwrap_or_else(|error| panic!("the pinned probe was refused: {error} {}", log.context()));
    let mac_hex = served.strip_prefix("SERVED ").unwrap_or_else(|| {
        panic!(
            "the pinned probe was not served: {served:?} {}",
            log.context()
        )
    });
    let expected = hex::encode(broker.expected_key.mac(&hex::decode(CHALLENGE).expect("hex")));
    assert_eq!(
        mac_hex,
        expected,
        "the served MAC is not the one the broker's key makes {}",
        log.context()
    );

    // (1b) Positive control: the pinned store binary's FETCH is served masked
    // content over the same socket. The planted secret is absent and replaced
    // by a typed placeholder — the service masks what it serves.
    let fetched = support::run_probe(&mut log, &pinned, &["fetch", &socket, "7"], &[], b"")
        .unwrap_or_else(|error| panic!("the pinned FETCH was refused: {error} {}", log.context()));
    let content_hex = fetched.strip_prefix("CONTENT ").unwrap_or_else(|| {
        panic!(
            "the pinned probe did not get content: {fetched:?} {}",
            log.context()
        )
    });
    let content_bytes = hex::decode(content_hex).expect("content hex");
    let content_text = String::from_utf8(content_bytes).expect("content utf8");
    assert!(
        !content_text.contains(PLANTED_SECRET),
        "the served content leaked the secret: {content_text:?} {}",
        log.context()
    );
    assert!(
        content_text.contains("[redacted:anthropic-key]"),
        "the served content was not masked: {content_text:?} {}",
        log.context()
    );

    // (2) A user-writable copy of the AH binary is refused not-pinned — on the
    // MAC path.
    let copy = user_writable_copy(socket_owner.path());
    log.record(format!("user-writable copy at {}", copy.display()));
    let refused_mac =
        support::run_probe(&mut log, &copy, &["request", &socket, CHALLENGE], &[], b"")
            .expect("the copy's request completes with a refusal line");
    assert!(
        refused_mac.starts_with("REFUSED not-pinned"),
        "a user-writable copy was not refused not-pinned on MAC: {refused_mac:?} {}",
        log.context()
    );

    // (3) The same user-writable copy is refused not-pinned on the FETCH path
    // too: no request type gets it past the peer gate to the content.
    let refused_fetch = support::run_probe(&mut log, &copy, &["fetch", &socket, "7"], &[], b"")
        .expect("the copy's fetch completes with a refusal line");
    assert!(
        refused_fetch.starts_with("REFUSED not-pinned"),
        "a user-writable copy was not refused not-pinned on FETCH: {refused_fetch:?} {}",
        log.context()
    );
    // The secret never appears in a refusal.
    assert!(
        !refused_fetch.contains(PLANTED_SECRET) && !refused_mac.contains(PLANTED_SECRET),
        "a refusal leaked the secret {}",
        log.context()
    );

    let outcomes = broker.finish();
    log.record(format!("broker outcomes: {outcomes:?}"));
    assert_eq!(
        outcomes.len(),
        4,
        "the broker handled {} requests, not 4 {}",
        outcomes.len(),
        log.context()
    );
}
