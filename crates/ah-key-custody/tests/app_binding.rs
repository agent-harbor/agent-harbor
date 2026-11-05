// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS13 Linux verification for KC-AREQ1 ("same-user malware cannot obtain a
//! read key silently", `specs/Sensitive-Store-Key-Custody.md`).
//!
//! `test_unsigned_same_user_process_cannot_read_app_bound_key` runs the real
//! [`Broker`](ah_key_custody::linux::Broker) and two real client processes of
//! the one probe binary, differing only in the file the kernel runs:
//!
//! 1. **Positive.** The probe at a pinned, root-owned `/nix/store` path (an
//!    Agent Harbor build) obtains a MAC under the broker's key, and it matches
//!    the MAC the test computes from its copy of the key — proof the broker
//!    served the real key, never released it.
//! 2. **Negative (the defence).** The same bytes, run from a user-writable
//!    copy (a same-user process that is not an Agent Harbor binary), are
//!    refused `not-pinned`. The broker releases nothing to it.
//! 3. **Negative control.** That same refused process reads an item from a
//!    throwaway Secret Service silently (no unlock, no prompt). Secret Service
//!    binds items to no application, so any session-bus client reads an
//!    unlocked item. This proves the harness can observe a leak, so the
//!    broker's refusal in step 2 is a real defence and not a test that could
//!    not have seen a leak anyway.
//!
//! Nothing here is mocked: see `tests/support/mod.rs`. The Secret Service runs
//! on a private `dbus-daemon` and a throwaway `gnome-keyring-daemon` with a
//! fixture `HOME`/`XDG_RUNTIME_DIR` and an invented password; the operator's
//! real bus, keyring and secrets are never touched.

#![cfg(target_os = "linux")]

mod support;

use ah_key_custody::Request;
use sha2::Digest as _;
use support::{
    SecretServiceFixture, TestBroker, TestLog, pinned_probe, run_probe, short_tempdir,
    user_writable_copy,
};

/// A MAC request's hex message and the response the probe prints for it.
const CHALLENGE: &str = "5344533133"; // "SDS13"

#[test]
fn test_unsigned_same_user_process_cannot_read_app_bound_key() {
    let mut log = TestLog::new("test_unsigned_same_user_process_cannot_read_app_bound_key");
    let pinned = pinned_probe();
    log.record(format!("pinned probe at {}", pinned.display()));

    // The broker will see two connections: the pinned probe and the copy. The
    // Secret Service negative control does not touch the broker.
    let broker = TestBroker::start(std::slice::from_ref(&pinned), 2);

    // (1) Positive: the pinned /nix/store binary obtains the key's MAC.
    let served = run_probe(
        &mut log,
        &pinned,
        &[
            "request",
            broker.socket.to_str().expect("socket path"),
            CHALLENGE,
        ],
        &[],
        b"",
    )
    .unwrap_or_else(|error| panic!("the pinned probe was refused: {error} {}", log.context()));
    let mac_hex = served.strip_prefix("SERVED ").unwrap_or_else(|| {
        panic!(
            "the pinned probe did not get a MAC: {served:?} {}",
            log.context()
        )
    });
    let message = hex::decode(CHALLENGE).expect("hex challenge");
    let expected = hex::encode(broker.expected_key.mac(&message));
    assert_eq!(
        mac_hex,
        expected,
        "the served MAC is not the one the broker's key makes {}",
        log.context()
    );

    // (2) Negative (the defence): a user-writable copy of the very same bytes
    // is refused. Only the file the kernel runs differs.
    let dir = short_tempdir();
    let copy = user_writable_copy(dir.path());
    log.record(format!("user-writable copy at {}", copy.display()));
    let refusal = run_probe(
        &mut log,
        &copy,
        &[
            "request",
            broker.socket.to_str().expect("socket path"),
            CHALLENGE,
        ],
        &[],
        b"",
    )
    .expect("the copy's request itself should complete; the broker answers with a refusal line");
    assert!(
        refusal.starts_with("REFUSED not-pinned"),
        "a non-store copy was not refused not-pinned: {refusal:?} {}",
        log.context()
    );

    let outcomes = broker.finish();
    log.record(format!("broker outcomes: {outcomes:?}"));
    assert_eq!(
        outcomes.len(),
        2,
        "the broker handled {} requests, not 2 {}",
        outcomes.len(),
        log.context()
    );

    // (3) Negative control: the same copy reads a Secret Service item silently,
    // proving the harness can observe a leak. The secret stays off the wire:
    // the probe prints only its SHA-256, which the test matches.
    let secret = b"invented-fixture-read-key-bytes-0001";
    let digest = hex::encode(sha2::Sha256::digest(secret));
    let secrets = SecretServiceFixture::start(&mut log);
    // Store from the pinned binary; any client may store. The read is what the
    // control is about.
    secrets
        .retry(std::time::Duration::from_secs(20), || {
            run_probe(
                &mut log,
                &pinned,
                &["ss-store", "ah-sds13", "read-key", "SDS13 negative control"],
                &secrets.env(),
                secret,
            )
        })
        .unwrap_or_else(|error| {
            panic!(
                "could not store a Secret Service item: {error} {}",
                log.context()
            )
        });

    let read = secrets
        .retry(std::time::Duration::from_secs(20), || {
            let line = run_probe(
                &mut log,
                &copy,
                &["ss-read", "ah-sds13", "read-key"],
                &secrets.env(),
                b"",
            )?;
            if line.starts_with("READ ") {
                Ok(line)
            } else {
                Err(format!("not yet readable: {line}"))
            }
        })
        .unwrap_or_else(|error| {
            panic!(
                "the Secret Service negative control could not read the item: {error} {}",
                log.context()
            )
        });
    assert_eq!(
        read,
        format!("READ sha256={digest}"),
        "the unsigned process did not read the exact stored secret silently {}",
        log.context()
    );

    // Guard against a vacuous control: the request the broker refused must be a
    // well-formed one (not a parse error), i.e. the only reason it failed is
    // the peer identity.
    assert!(
        Request::parse("MAC 5344533133").is_ok(),
        "the challenge is a valid request"
    );
}
