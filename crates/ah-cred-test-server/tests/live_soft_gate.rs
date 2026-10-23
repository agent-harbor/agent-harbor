// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15 Tier 2a: the soft-credential gate can never reach a hard credential.
//!
//! Exact test name recorded in `Credential-Automation.milestones.org` §M15:
//! `test_soft_gate_never_probes_or_reads_hard_refs`.
//!
//! The Tier-2a CI job decrypts ONLY `soft_secret_refs` onto its runner, and the
//! suite it runs must neither require nor touch `hard_secret_refs`. These tests
//! pin that as a property of the `live_secret` API rather than of the workflow:
//!
//! * the soft gate's presence probe is asked about soft names only (a recording
//!   [`SecretPresence`] — the one substitution here, justified because it is the
//!   observation point: it records *which names* evaluation asks about, which
//!   the filesystem cannot report);
//! * on a real directory where every hard reference exists, the soft gate's
//!   readable set ([`SoftSecrets`]) contains no hard name and `read` returns the
//!   soft values only;
//! * the soft gate runs with hard refs entirely absent, while the hard and full
//!   gates over the same directory do not;
//! * `AH_LIVE_SOFT_CRED_TESTS` enables only the soft tier, `AH_LIVE_CRED_TESTS`
//!   both, and rotating lineages need `AH_LIVE_SOFT_CRED_INCLUDE_ROTATING`.
//!
//! All secret files hold invented fixture strings.

use std::cell::RefCell;

use ah_cred_test_server::live_secret::{
    LiveTier, SecretPresence, SkipReason, SoftGateEnv, evaluate_hard_live_gate, evaluate_live_gate,
    evaluate_soft_live_gate, evaluate_soft_live_gate_with,
};
use ah_cred_test_server::registry::{
    SecretTier, SoftSecretKind, TestAccountsRegistry, classify_secret_ref,
};

/// A presence probe that answers "present" for everything and records every
/// name it was asked about.
#[derive(Default)]
struct RecordingPresence {
    asked: RefCell<Vec<String>>,
}

impl SecretPresence for RecordingPresence {
    fn is_present(&self, name: &str) -> bool {
        self.asked.borrow_mut().push(name.to_string());
        true
    }
}

fn soft_env() -> SoftGateEnv {
    SoftGateEnv {
        soft_gate: Some("1".to_string()),
        ..SoftGateEnv::default()
    }
}

/// Write an invented fixture value for each name into `dir`.
fn write_fixtures(dir: &std::path::Path, names: &[String]) {
    for name in names {
        std::fs::write(dir.join(name), format!("fixture-value-for-{name}\n"))
            .expect("write fixture secret");
    }
}

#[test]
fn test_soft_gate_never_probes_or_reads_hard_refs() {
    let registry = TestAccountsRegistry::embedded();
    let hard = registry.secret_refs_of(SecretTier::Hard);
    assert!(!hard.is_empty(), "the registry must declare hard refs");

    // (1) Evaluation asks about soft names only — even with the rotating opt-in
    //     and with BOTH gate envs set.
    let presence = RecordingPresence::default();
    let env = SoftGateEnv {
        soft_gate: Some("1".to_string()),
        full_gate: Some("1".to_string()),
        include_rotating: Some("1".to_string()),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let gate = evaluate_soft_live_gate_with(&env, Some(dir.path()), &registry, &presence);
    assert!(gate.run());
    let asked = presence.asked.borrow().clone();
    assert!(!asked.is_empty());
    for name in &asked {
        assert_eq!(
            classify_secret_ref(name),
            Some(SecretTier::Soft),
            "the soft gate probed non-soft ref {name}"
        );
    }
    assert!(
        asked.iter().all(|n| !hard.contains(n)),
        "probed a hard ref: {asked:?}"
    );

    // (2) Real directory holding EVERY ref (soft and hard): the readable soft set
    //     holds no hard name, `get` cannot find one, and reads return soft values.
    let all_dir = tempfile::tempdir().expect("tempdir");
    write_fixtures(all_dir.path(), &registry.all_secret_refs());
    let gate = evaluate_soft_live_gate(&soft_env(), Some(all_dir.path()), &registry);
    let secrets = gate.secrets().expect("soft gate runs with soft refs present");
    for r in secrets.refs() {
        assert_eq!(classify_secret_ref(r.name()), Some(SecretTier::Soft));
        let value = secrets.read(r).expect("read soft ref");
        assert_eq!(value.expose(), format!("fixture-value-for-{}", r.name()));
        assert!(
            !format!("{value:?}").contains("fixture-value"),
            "Debug must redact"
        );
    }
    for name in &hard {
        assert!(
            secrets.get(name).is_none(),
            "hard ref {name} reachable via soft gate"
        );
    }
    // Rotating lineages are excluded without the opt-in.
    assert!(
        secrets.refs().iter().all(|r| r.kind() != SoftSecretKind::RotatingToken),
        "rotating refs need AH_LIVE_SOFT_CRED_INCLUDE_ROTATING"
    );
    assert!(!gate.decision.ref_present("codex-consumer-lineage"));

    // (3) Soft-only directory (hard refs ABSENT): the soft gate runs, the hard
    //     and full gates over the same directory self-skip.
    let soft_dir = tempfile::tempdir().expect("tempdir");
    write_fixtures(soft_dir.path(), &registry.secret_refs_of(SecretTier::Soft));
    let soft = evaluate_soft_live_gate(&soft_env(), Some(soft_dir.path()), &registry);
    assert!(soft.run(), "soft gate must run without hard refs");
    assert_eq!(soft.decision.tier, LiveTier::Soft);
    assert!(soft.decision.available_accounts().contains(&"claude".to_string()));
    let hard_gate = evaluate_hard_live_gate(Some("1"), Some(soft_dir.path()), &registry);
    assert!(!hard_gate.run, "hard gate must not run without hard refs");
    assert_eq!(hard_gate.skip_reason, Some(SkipReason::SecretsUnavailable));
    let full_gate = evaluate_live_gate(Some("1"), Some(soft_dir.path()), &registry);
    let full_available = full_gate.available_accounts();
    for acct in &registry.accounts {
        if !acct.hard_secret_refs.is_empty() {
            assert!(
                !full_available.contains(&acct.id),
                "{} has hard refs and must not be full-available without them",
                acct.id
            );
        }
    }

    // (4) With the rotating opt-in the lineage becomes readable — still soft.
    let env = SoftGateEnv {
        include_rotating: Some("1".to_string()),
        ..soft_env()
    };
    let gate = evaluate_soft_live_gate(&env, Some(soft_dir.path()), &registry);
    let lineage = gate
        .secrets()
        .and_then(|s| s.get("codex-consumer-lineage"))
        .expect("opted-in rotating lineage is readable");
    assert_eq!(lineage.kind(), SoftSecretKind::RotatingToken);
}

#[test]
fn test_soft_gate_env_tiers_and_self_skip() {
    let registry = TestAccountsRegistry::embedded();
    let soft_dir = tempfile::tempdir().expect("tempdir");
    write_fixtures(soft_dir.path(), &registry.secret_refs_of(SecretTier::Soft));

    // No gate env: soft gate self-skips, naming both env vars and every account.
    let gate = evaluate_soft_live_gate(&SoftGateEnv::default(), Some(soft_dir.path()), &registry);
    assert!(!gate.run());
    assert!(
        gate.secrets().is_none(),
        "a skipped gate exposes no secrets"
    );
    assert_eq!(gate.decision.skip_reason, Some(SkipReason::GateDisabled));
    let msg = gate.skip_message().expect("skip message");
    assert!(
        msg.contains("AH_LIVE_SOFT_CRED_TESTS") && msg.contains("AH_LIVE_CRED_TESTS"),
        "{msg}"
    );

    // AH_LIVE_CRED_TESTS alone enables the soft tier too.
    let env = SoftGateEnv {
        full_gate: Some("true".to_string()),
        ..SoftGateEnv::default()
    };
    assert!(evaluate_soft_live_gate(&env, Some(soft_dir.path()), &registry).run());

    // AH_LIVE_SOFT_CRED_TESTS does NOT enable the hard/full tiers (they read
    // AH_LIVE_CRED_TESTS only).
    let hard = evaluate_hard_live_gate(None, Some(soft_dir.path()), &registry);
    assert_eq!(hard.skip_reason, Some(SkipReason::GateDisabled));

    // Gate on but the directory empty or missing: SecretsUnavailable.
    let empty = tempfile::tempdir().expect("tempdir");
    let gate = evaluate_soft_live_gate(&soft_env(), Some(empty.path()), &registry);
    assert_eq!(
        gate.decision.skip_reason,
        Some(SkipReason::SecretsUnavailable)
    );
    assert!(gate.skip_message().expect("msg").contains("soft"));
    let gate = evaluate_soft_live_gate(&soft_env(), None, &registry);
    assert_eq!(
        gate.decision.skip_reason,
        Some(SkipReason::SecretsUnavailable)
    );

    // A single present soft ref is enough for its account (partial availability).
    let one = tempfile::tempdir().expect("tempdir");
    write_fixtures(one.path(), &["copilot-pat".to_string()]);
    let gate = evaluate_soft_live_gate(&soft_env(), Some(one.path()), &registry);
    assert!(gate.run());
    assert_eq!(
        gate.decision.available_accounts(),
        vec!["copilot".to_string()]
    );
    let refs: Vec<&str> =
        gate.secrets().expect("secrets").refs().iter().map(|r| r.name()).collect();
    assert_eq!(refs, vec!["copilot-pat"]);
}
