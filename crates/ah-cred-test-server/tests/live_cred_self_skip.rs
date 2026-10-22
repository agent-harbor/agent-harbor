// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M0 verification: the gated Tier-2 live-credential suite self-skips cleanly.
//!
//! Exact milestone test name: `test_live_cred_suite_self_skips_without_secrets`.
//!
//! This asserts the SKIP DECISION genuinely — not a trivial early return. It
//! drives `evaluate_live_gate` (the pure core the real gated tests call) across
//! the three states that must skip, checks the reported reason + the named
//! unavailable accounts, and — as a control — proves the gate WOULD run once
//! secrets are present, so the skip path is real and not always-on.

// The test prints the resolved skip message as a diagnostic (mirrors the
// self-skip convention in crates/ah-cli/tests/login_device_flow.rs).
#![allow(clippy::disallowed_methods)]

use ah_cred_test_server::live_secret::{
    SkipReason, evaluate_live_gate, gate_enabled, live_gate_from_env,
};
use ah_cred_test_server::registry::TestAccountsRegistry;

#[test]
fn test_live_cred_suite_self_skips_without_secrets() {
    let registry = TestAccountsRegistry::embedded();
    let all_ids = registry.account_ids();
    assert!(!all_ids.is_empty(), "registry must define accounts");

    // (1) Gate env unset -> skip with GateDisabled; EVERY account is unavailable.
    let decision = evaluate_live_gate(None, None, &registry);
    assert!(
        !decision.run,
        "must not run when AH_LIVE_CRED_TESTS is unset"
    );
    assert_eq!(decision.skip_reason, Some(SkipReason::GateDisabled));
    assert_eq!(
        decision.unavailable_accounts(),
        all_ids,
        "all accounts reported unavailable when the gate is disabled"
    );
    let msg = decision.skip_message().expect("skip message present");
    // The message must name the accounts so operators know what is missing.
    for id in &all_ids {
        assert!(
            msg.contains(id),
            "skip message must name account {id}: {msg}"
        );
    }

    // (2) Gate enabled but the secrets directory is empty -> skip with
    //     SecretsUnavailable; every account is still unavailable.
    let empty_dir = tempfile::tempdir().expect("tempdir");
    let decision = evaluate_live_gate(Some("1"), Some(empty_dir.path()), &registry);
    assert!(!decision.run, "must not run when secrets are absent");
    assert_eq!(decision.skip_reason, Some(SkipReason::SecretsUnavailable));
    assert_eq!(decision.unavailable_accounts(), all_ids);
    assert!(decision.available_accounts().is_empty());

    // (3) Gate enabled but the directory does not exist at all -> same skip.
    let missing = empty_dir.path().join("does-not-exist");
    let decision = evaluate_live_gate(Some("true"), Some(&missing), &registry);
    assert!(!decision.run);
    assert_eq!(decision.skip_reason, Some(SkipReason::SecretsUnavailable));

    // (Control) Populate the FIRST account's secrets -> that account becomes
    //           available and the gate flips to run. This proves (1)-(3) are a
    //           real presence check, not an unconditional skip.
    let dir = tempfile::tempdir().expect("tempdir");
    let first = &registry.accounts[0];
    for secret_ref in &first.secret_refs() {
        std::fs::write(dir.path().join(secret_ref), b"dummy-not-a-real-secret\n")
            .expect("write dummy secret");
    }
    let decision = evaluate_live_gate(Some("1"), Some(dir.path()), &registry);
    assert!(
        decision.run,
        "gate must run once an account's secrets are present"
    );
    assert_eq!(decision.skip_reason, None);
    assert!(decision.available_accounts().contains(&first.id));
    // Accounts without secrets are still reported unavailable.
    assert!(!decision.unavailable_accounts().contains(&first.id));

    // (Real environment) In CI / this dev shell `AH_LIVE_CRED_TESTS` is unset,
    // so the convenience that reads the real process env MUST self-skip. If a
    // future runner sets it AND provisions secrets, the suite may legitimately
    // run — assert only that when it is unset we skip via the real path.
    if !gate_enabled(std::env::var("AH_LIVE_CRED_TESTS").ok().as_deref()) {
        let env_decision = live_gate_from_env();
        assert!(!env_decision.run, "real-env gate must self-skip when unset");
        assert_eq!(env_decision.skip_reason, Some(SkipReason::GateDisabled));
        eprintln!(
            "{}",
            env_decision.skip_message().expect("real-env skip message")
        );
    }
}
