// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pool changes admission, not dispatch (VAR-AREQ3; decisions Q120 and
//! Q121 of `specs/Vault-Account-Credentials.md`; milestone M27.2 of
//! `milestones/Credential-Automation.milestones.org`).
//!
//! - `dispatch_golden_unchanged_with_pool_disabled`: a fixed, seeded set of
//!   scenarios (600 selections) runs through the proxy host's real selection
//!   ([`candidate_order_admitted`] behind [`held_after_pool`]) with the pool
//!   disabled; the chosen account and the full selection trace of every
//!   scenario are byte-identical to the recorded golden
//!   (`tests/fixtures/pool_admission_dispatch.golden`). The golden was
//!   recorded with the pool disabled, where the held set is exactly the
//!   pre-change one; M27.2 changes none of the ranking code that consumes it
//!   (`candidate_order_admitted` and below), so it is the pre-change dispatch.
//! - `dispatch_golden_unchanged_with_pool_enabled_when_no_member_differs`: the
//!   same scenarios with the pool enabled, where no pool member could change
//!   the outcome (every held account is held by its shared limit, or has no
//!   unused usable member): the trace is the golden.
//! - `no_new_dispatcher_symbol`: the selection's public entry points, as a
//!   grep of the two selection modules finds them, are exactly the known
//!   set: a second dispatch entry point fails the test (Q121).
//!
//! `AH_UPDATE_GOLDEN=1` rewrites the golden; it is only ever meant to be run
//! on the code before a change, never to accept a changed dispatch.
//!
//! # Mocks
//!
//! None of the selection is mocked. The pool's view of the members in use
//! (`InUse`) stands in for the claim owner's claim store: it is the input of
//! the hook, and these tests vary exactly that input.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use ah_account_limits::WindowKind;
use ah_credentials::kind::CredentialKind;
use ah_credentials::pool_admission::{HoldCause, PoolMemberUse};
use ah_credentials::vault_account::{CredentialReuse, EntryState, LocalCredential};
use ah_credentials::{
    Account, AdmissionInputs, AgentSoftware, HolderRecord, InMemoryLimitSnapshots, LaunchClass,
    LiveSessionCounts, OverdueBoostSettings, RateLimitInfo, RotationState,
};
use chrono::{DateTime, Duration, Utc};
use llm_api_proxy::remote::selection::{
    OrderInputs, SelectionSettings, candidate_order_admitted, held_after_pool,
};

/// The number of seeded scenarios; each is one selection.
const SCENARIOS: u64 = 600;

/// A small deterministic generator (SplitMix64), so the scenario set is fixed
/// by its seed on every platform and toolchain.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_800_000_000, 0).expect("timestamp")
}

fn holder(device: &str) -> HolderRecord {
    serde_json::from_value(serde_json::json!({
        "device": device,
        "since": "2026-11-01T00:00:00Z",
    }))
    .expect("a holder record")
}

fn window(used_percent: u8, reset_in_minutes: i64, seconds: u32) -> RateLimitInfo {
    RateLimitInfo {
        requests_used: None,
        requests_limit: None,
        requests_remaining: None,
        reset_at: Some(now() + Duration::minutes(reset_in_minutes)),
        window_seconds: Some(seconds),
        observed_at: now() - Duration::minutes(1),
        usage_percent: Some(used_percent),
        available_resets: 0,
        reset_expiries: Vec::new(),
    }
}

/// One seeded scenario: the accounts (each with its pool), the live load,
/// the usage windows, the held accounts with their causes and the launch.
struct Scenario {
    accounts: Vec<Account>,
    live: LiveSessionCounts,
    limits: InMemoryLimitSnapshots,
    holds: BTreeMap<String, HoldCause>,
    launch_class: LaunchClass,
    cap: u32,
}

fn scenario(rng: &mut Rng) -> Scenario {
    let count = 1 + rng.below(6) as usize;
    let mut accounts = Vec::new();
    let mut live = LiveSessionCounts::new();
    let mut limits = InMemoryLimitSnapshots::new();
    let mut holds = BTreeMap::new();
    for index in 0..count {
        let name = format!("acct-{index}");
        let mut account = Account::new(name.clone(), AgentSoftware::Claude);
        let members = 1 + rng.below(3);
        for member in 0..members {
            account.credentials.push(LocalCredential {
                id: format!("c-{index}-{member}"),
                label: format!("m{member}"),
                kind: CredentialReuse::NonReusable,
                credential_kind: Some(CredentialKind::RotatingToken),
                holder: (rng.below(4) != 0).then(|| holder(&format!("dev-{member}"))),
                state: EntryState::Active,
                in_vault: true,
                primary: member == 0,
                ..LocalCredential::default()
            });
        }
        if rng.below(3) == 0 {
            account.credentials.push(LocalCredential {
                id: format!("k-{index}"),
                label: "api-key".into(),
                kind: CredentialReuse::Reusable,
                credential_kind: Some(CredentialKind::StaticKey),
                state: EntryState::Active,
                in_vault: true,
                ..LocalCredential::default()
            });
        }
        live.insert(name.clone(), rng.below(4) as u32);
        if rng.below(2) == 0 {
            limits.insert(
                AgentSoftware::Claude,
                &name,
                WindowKind::Rolling5h,
                "",
                window(rng.below(101) as u8, 1 + rng.below(300) as i64, 5 * 3600),
            );
        }
        if rng.below(2) == 0 {
            limits.insert(
                AgentSoftware::Claude,
                &name,
                WindowKind::Weekly,
                "",
                window(
                    rng.below(101) as u8,
                    60 + rng.below(10_000) as i64,
                    7 * 86_400,
                ),
            );
        }
        match rng.below(5) {
            0 => {
                holds.insert(name.clone(), HoldCause::SharedLimit);
            }
            1 => {
                holds.insert(name.clone(), HoldCause::TriedMember);
            }
            _ => {}
        }
        accounts.push(account);
    }
    let launch_class = match rng.below(3) {
        0 => LaunchClass::Interactive,
        1 => LaunchClass::Scheduled,
        _ => LaunchClass::Automated,
    };
    Scenario {
        accounts,
        live,
        limits,
        holds,
        launch_class,
        cap: 1 + rng.below(3) as u32,
    }
}

/// The claim owner's view: every member of the named accounts is in use.
#[derive(Debug)]
struct InUse(BTreeMap<String, HashSet<String>>);

impl PoolMemberUse for InUse {
    fn members_in_use(&self, account: &str) -> HashSet<String> {
        self.0.get(account).cloned().unwrap_or_default()
    }
}

/// Run every scenario through the proxy host's selection and write its
/// trace: per scenario the held set, the ranked accounts with their reasons
/// and admissions, the deferral and the gate states. `pool` builds the
/// claim owner's view for a scenario, or `None` for the pool disabled.
fn trace(pool: &dyn Fn(&Scenario) -> Option<InUse>) -> String {
    let mut rng = Rng(0x4D32_372E_3220_474C);
    let mut out = String::new();
    let overdue = OverdueBoostSettings::default();
    let rotation = RotationState::default();
    for index in 0..SCENARIOS {
        let scenario = scenario(&mut rng);
        let weights = SelectionSettings {
            max_concurrent_per_account: scenario.cap,
            ..SelectionSettings::default()
        }
        .weights();
        let view = pool(&scenario);
        let (limited, _) = held_after_pool(
            &scenario.accounts,
            &scenario.holds,
            view.as_ref().map(|view| view as &dyn PoolMemberUse),
        );
        // The pre-change rule: every held account, whatever its cause, is
        // held back. With the pool disabled the held set must be exactly
        // that, so the golden below is the pre-change dispatch (M27.2 adds
        // `held_after_pool` and changes no line of the ranking it feeds).
        if view.is_none() {
            let pre_change: HashSet<String> = scenario.holds.keys().cloned().collect();
            assert_eq!(
                limited, pre_change,
                "scenario #{index}: the pool-disabled held set"
            );
        }
        let inputs = OrderInputs {
            agent: AgentSoftware::Claude,
            accounts: &scenario.accounts,
            policy: None,
            default_account: None,
            session_affinity: None,
            session_affinity_live: false,
            native_session_affinity: None,
            forked_from_affinity: None,
            associated_account: None,
            exclude: &[],
            alternates_only: false,
            live: &scenario.live,
            limited: &limited,
            limits: &scenario.limits,
            weights: &weights,
            overdue: &overdue,
            rotation: &rotation,
            now: now(),
        };
        let admitted =
            candidate_order_admitted(&inputs, &AdmissionInputs::new(scenario.launch_class))
                .expect("no policy restricts the scenario");
        let mut held: Vec<&String> = limited.iter().collect();
        held.sort();
        let chosen = admitted.ranked.first().map(|ranked| ranked.name.as_str());
        writeln!(
            out,
            "#{index} class={:?} held={held:?} chosen={chosen:?}",
            scenario.launch_class
        )
        .unwrap();
        for ranked in &admitted.ranked {
            writeln!(out, "  {ranked:?}").unwrap();
        }
        writeln!(out, "  deferred={:?}", admitted.deferred).unwrap();
        writeln!(out, "  gate_states={:?}", admitted.gate_states).unwrap();
    }
    out
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pool_admission_dispatch.golden")
}

fn assert_golden(actual: &str) {
    let path = golden_path();
    if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).expect("write the golden");
    }
    let golden = std::fs::read_to_string(&path).expect("the recorded golden");
    assert_eq!(
        actual.lines().filter(|line| line.starts_with('#')).count() as u64,
        SCENARIOS,
        "every scenario is one selection"
    );
    if actual != golden {
        let first = actual.lines().zip(golden.lines()).position(|(a, g)| a != g).unwrap_or(0);
        panic!(
            "the selection trace differs from the golden at line {}:\n  actual: {:?}\n  golden: {:?}",
            first + 1,
            actual.lines().nth(first),
            golden.lines().nth(first)
        );
    }
}

/// M27.2 `dispatch_golden_unchanged_with_pool_disabled` (Q121).
#[test]
fn dispatch_golden_unchanged_with_pool_disabled() {
    assert_golden(&trace(&|_| None));
}

/// M27.2 `dispatch_golden_unchanged_with_pool_enabled_when_no_member_differs`
/// (Q120, Q121): the pool is enabled, and every member of every account held
/// for its tried member is in use, so no member differs; the trace is the
/// golden. An account held for its shared limit is never released (Q86), so
/// its members stay free here, which must not change anything either.
#[test]
fn dispatch_golden_unchanged_with_pool_enabled_when_no_member_differs() {
    let mut released = 0;
    let actual = trace(&|scenario| {
        let in_use: BTreeMap<String, HashSet<String>> = scenario
            .holds
            .iter()
            .filter(|(_, cause)| **cause == HoldCause::TriedMember)
            .map(|(name, _)| {
                let account =
                    scenario.accounts.iter().find(|account| &account.name == name).unwrap();
                (
                    name.clone(),
                    account.credentials.iter().map(|credential| credential.id.clone()).collect(),
                )
            })
            .collect();
        Some(InUse(in_use))
    });
    assert_golden(&actual);

    // The control: the same scenarios with every member free do change the
    // held set somewhere, so the equality above is not vacuous.
    let freed = trace(&|_| Some(InUse(BTreeMap::new())));
    for (a, b) in freed.lines().zip(actual.lines()) {
        if a != b {
            released += 1;
        }
    }
    assert!(
        released > 0,
        "with free members the pool releases some tried-member holds"
    );
}

/// The selection's public entry points: the functions of the two selection
/// modules that choose accounts. A second dispatcher would add one (Q121).
const KNOWN_ENTRY_POINTS: &[&str] = &[
    // crates/ah-credentials/src/selection.rs
    "select_assignments",
    "select_assignments_admitted",
    "select_assignments_admitted_with_repo_policy",
    "select_assignments_with_plan",
    "select_assignments_with_repo_policy",
    "select_assignments_with_tiers",
    "select_permitted_fallback",
    // crates/llm-api-proxy/src/remote/selection.rs
    "candidate_order",
    "candidate_order_admitted",
    "candidate_order_explained",
];

/// M27.2 `no_new_dispatcher_symbol` (Q121): a grep of the selection modules
/// for public functions named like a dispatch entry point (`select*`,
/// `candidate_order*`, `dispatch*`, `route*`, `choose*`, `pick*`) finds
/// exactly the known set.
#[test]
fn no_new_dispatcher_symbol() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let files = [
        "crates/ah-credentials/src/selection.rs",
        "crates/ah-credentials/src/selection_admission.rs",
        "crates/ah-credentials/src/pool_admission.rs",
        "crates/llm-api-proxy/src/remote/selection.rs",
    ];
    let prefixes = [
        "select",
        "candidate_order",
        "dispatch",
        "route",
        "choose",
        "pick",
    ];
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(root.join(file)).expect("read a selection module");
        for line in text.lines() {
            let Some(rest) = line.strip_prefix("pub fn ") else {
                continue;
            };
            let name: String =
                rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if prefixes.iter().any(|prefix| name.starts_with(prefix)) {
                found.push(name);
            }
        }
    }
    found.sort();
    let mut known: Vec<String> = KNOWN_ENTRY_POINTS.iter().map(|s| s.to_string()).collect();
    known.sort();
    assert_eq!(
        found, known,
        "a selection entry point was added or removed; the pool adds no dispatcher (Q121)"
    );
}
