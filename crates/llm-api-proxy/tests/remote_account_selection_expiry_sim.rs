// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS6: the site-parity part of `SEL-P-L22` ("local and proxy sites agree",
//! `MAS-CON1`, `MAS-INV7`) and the binding part of `SEL-P-S31` ("changes no
//! named, affinity or hint binding", `MAS-INV28`) over simulated traces
//! (`specs/Account-Selection-Test-Strategy.md` § Expiry-weighted ordering).
//!
//! # How it runs
//!
//! The closed-loop simulator of `ah_credentials::selection_sim` runs generated
//! traces (one seed per case, as in
//! `crates/ah-credentials/tests/expiry_simulation_properties.rs`; replay one
//! with `AH_EWS_SIM_SEED=<seed>`, change the count with `AH_EWS_SIM_CASES`).
//! At every decision the observer asks the proxy host's real ordering
//! (`candidate_order_explained`) on the same inputs: the registry accounts,
//! the windows the simulator shows its selector (an `InMemoryLimitSnapshots`
//! holding exactly those readings), the live load, the limit book's held
//! accounts and, half the time, a configured default account. The proxy's
//! first account must be the simulator's binding (`selection_sim::place`,
//! the library's step 4 then step 5), with the matching reason; for a scored
//! binding the local launcher's entry point (`select_assignments`) binds the
//! same account and its decision reason (`reset_ordering_decided`) is the
//! proxy's. With a session affinity or a device hint naming a free permitted
//! account, the proxy binds that account, with the boost and without it.
//!
//! # Test doubles
//!
//! None: the proxy's ordering and the library are production code; the
//! traces are generated metadata; `InMemoryLimitSnapshots` is the crate's
//! in-memory implementation of the production `LimitSnapshotSource` trait,
//! seeded with the simulated readings (the proxy host's limit book reads the
//! same values from response headers).
//!
//! # A difference the run removes on purpose
//!
//! The rotation hint (`w_rotation`) is an index into the caller's candidate
//! list. The proxy ranks the accounts its limit book does not hold, the local
//! launcher every account (it drops held ones itself), so the same hint can
//! land on different accounts when a held account precedes the others. Each
//! site keeps its own rotation state anyway, so the hint is not an input both
//! sites share; the parity runs set it to 0.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use ah_credentials::account_limits::WindowKind;
use ah_credentials::selection_sim::{
    DecisionPurpose, DecisionView, GeneratorConfig, Placement, PlacementKind, SimConfig,
    SimObserver, SplitMix64, Telemetry, generate_trace, place, simulate,
};
use ah_credentials::{
    Account, AccountStatus, InMemoryLimitSnapshots, LiveSessionCounts, PolicyWeights,
    reset_ordering_decided, select_assignments,
};
use ah_domain_types::AgentSoftware;
use llm_api_proxy::remote::selection::{
    OrderInputs, RankedAccount, SelectionReason, candidate_order_explained,
};

const DAY: f64 = 86_400.0;
const DEFAULT_CASES: u64 = 48;

fn log_path(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}-{nanos}.log", std::process::id()))
}

fn seeds() -> Vec<u64> {
    if let Some(seed) = std::env::var("AH_EWS_SIM_SEED").ok().and_then(|v| v.parse().ok()) {
        return vec![seed];
    }
    let cases = std::env::var("AH_EWS_SIM_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CASES);
    (0..cases).collect()
}

fn case_config(seed: u64) -> SimConfig {
    let mut draw = SplitMix64::stream(seed, "policy");
    let weights = PolicyWeights {
        overdue_target_seconds: draw.uniform(1.0, 3.0) * DAY,
        overdue_tau_seconds: draw.uniform(0.5, 2.0) * DAY,
        max_concurrent_per_account: 1 + draw.below(3) as u32,
        w_rotation: 0.0,
        ..PolicyWeights::default()
    };
    SimConfig {
        telemetry: if draw.chance(0.5) {
            Telemetry::UntilUsed
        } else {
            Telemetry::Fresh
        },
        ..SimConfig::new(weights)
    }
}

fn names(order: &[RankedAccount]) -> Vec<&str> {
    order.iter().map(|ranked| ranked.name.as_str()).collect()
}

#[derive(Default)]
struct Parity {
    violations: Vec<String>,
    decisions: u64,
    scored: u64,
    fallback: u64,
    with_default: u64,
    local_compared: u64,
    reset_decided: u64,
    affinity_checked: u64,
    draw: Option<SplitMix64>,
}

impl Parity {
    fn fail(&mut self, rule: &str, view: &DecisionView<'_>, detail: String) {
        if self.violations.len() < 3 {
            let mut text = format!("{rule} at {} ({:?}): {detail}\n", view.now, view.purpose);
            for (i, c) in view.candidates.iter().enumerate() {
                let _ = writeln!(
                    text,
                    "  [{i}] {} {:?} limited {} live {} weekly {:?}",
                    c.account.name,
                    c.account.status,
                    view.limited[i],
                    c.concurrent_sessions,
                    c.limits.weekly.as_ref().map(|w| (w.usage_percent, w.reset_at)),
                );
            }
            self.violations.push(text);
        }
    }
}

/// The proxy host's inputs for the simulator's view.
struct ProxyInputs {
    accounts: Vec<Account>,
    snapshots: InMemoryLimitSnapshots,
    live: LiveSessionCounts,
    limited: HashSet<String>,
    exclude: Vec<String>,
}

fn proxy_inputs(view: &DecisionView<'_>) -> ProxyInputs {
    let mut snapshots = InMemoryLimitSnapshots::new();
    let mut live = LiveSessionCounts::new();
    let mut limited = HashSet::new();
    for (i, c) in view.candidates.iter().enumerate() {
        let name = c.account.name.as_str();
        if let Some(weekly) = &c.limits.weekly {
            snapshots.insert(
                AgentSoftware::Claude,
                name,
                WindowKind::Weekly,
                "",
                weekly.clone(),
            );
        }
        if let Some(five) = &c.limits.rolling_5h {
            snapshots.insert(
                AgentSoftware::Claude,
                name,
                WindowKind::Rolling5h,
                "",
                five.clone(),
            );
        }
        live.insert(name.to_string(), c.concurrent_sessions);
        if view.limited[i] {
            limited.insert(name.to_string());
        }
    }
    ProxyInputs {
        accounts: view.candidates.iter().map(|c| c.account.clone()).collect(),
        snapshots,
        live,
        limited,
        exclude: view
            .exclude
            .map(|i| vec![view.candidates[i].account.name.clone()])
            .unwrap_or_default(),
    }
}

fn proxy_order(
    view: &DecisionView<'_>,
    inputs: &ProxyInputs,
    weights: &PolicyWeights,
    default_account: Option<&str>,
    affinity: Option<&str>,
    hint: Option<&str>,
) -> Vec<RankedAccount> {
    candidate_order_explained(&OrderInputs {
        agent: AgentSoftware::Claude,
        accounts: &inputs.accounts,
        policy: None,
        default_account,
        session_affinity: affinity,
        native_session_affinity: None,
        associated_account: hint,
        exclude: &inputs.exclude,
        alternates_only: view.alternates_only(),
        live: &inputs.live,
        limited: &inputs.limited,
        limits: &inputs.snapshots,
        weights,
        overdue: &ah_credentials::OverdueBoostSettings::default(),
        rotation: view.rotation,
        now: view.now,
    })
    .expect("no policy restricts the accounts")
}

impl SimObserver for Parity {
    fn on_decision(&mut self, view: &DecisionView<'_>, placement: Option<&Placement>) {
        self.decisions += 1;
        let mut draw = self.draw.take().expect("a stream");
        let inputs = proxy_inputs(view);
        let eligible = view.eligible();

        // Half the decisions configure a default account: the proxy's tier
        // is 0 for it and 1 for the others.
        let default_account = (draw.chance(0.5) && !eligible.is_empty())
            .then(|| eligible[draw.below(eligible.len() as u64) as usize]);
        let tiers: Vec<usize> = (0..view.candidates.len())
            .map(|i| usize::from(Some(i) != default_account))
            .collect();
        let site_view = DecisionView {
            tiers: &tiers,
            ..*view
        };
        let expected = if default_account.is_some() {
            self.with_default += 1;
            place(&site_view)
        } else {
            placement.copied()
        };
        let default_name = default_account.map(|i| view.candidates[i].account.name.clone());
        let order = proxy_order(
            view,
            &inputs,
            view.weights,
            default_name.as_deref(),
            None,
            None,
        );

        match (expected, order.first()) {
            (None, None) => {}
            (Some(p), Some(first)) => {
                let name = &view.candidates[p.account].account.name;
                let reason_matches = match (p.kind, view.purpose) {
                    (_, DecisionPurpose::Rebind) => {
                        matches!(
                            first.reason,
                            SelectionReason::Policy | SelectionReason::OnlyAccount
                        )
                    }
                    (PlacementKind::Scored, DecisionPurpose::Arrival) => {
                        matches!(
                            first.reason,
                            SelectionReason::Policy | SelectionReason::OnlyAccount
                        )
                    }
                    (PlacementKind::LoadFallback(decider), DecisionPurpose::Arrival) => {
                        first.reason == SelectionReason::LoadFallback
                            && first.decided_by == Some(decider)
                    }
                };
                if &first.name != name || !reason_matches {
                    self.fail(
                        "the proxy host binds another account or reason than the library",
                        view,
                        format!("library {name} {:?}, proxy {:?}", p.kind, order.first()),
                    );
                }
                match p.kind {
                    PlacementKind::Scored => self.scored += 1,
                    PlacementKind::LoadFallback(_) => self.fallback += 1,
                }
                // The local launcher's entry point, on every account it knows
                // (held ones included: it drops them itself), and its reason.
                if p.kind == PlacementKind::Scored && default_account.is_none() {
                    let local_candidates: Vec<_> =
                        eligible.iter().map(|i| view.candidates[*i].clone()).collect();
                    let local = select_assignments(
                        &local_candidates,
                        1,
                        view.weights,
                        view.rotation,
                        view.agent,
                        view.now,
                    );
                    self.local_compared += 1;
                    match local.first() {
                        Some(pick) if &pick.account_name == name => {
                            let local_reason = reset_ordering_decided(
                                &local_candidates,
                                view.weights,
                                view.rotation,
                                view.agent,
                                view.now,
                                None,
                                name,
                            );
                            if local_reason {
                                self.reset_decided += 1;
                            }
                            if view.purpose == DecisionPurpose::Arrival
                                && local_reason != first.reset_ordering_decided
                            {
                                self.fail(
                                    "the decision reason differs between the sites",
                                    view,
                                    format!(
                                        "local {local_reason}, proxy {}",
                                        first.reset_ordering_decided
                                    ),
                                );
                            }
                        }
                        other => self.fail(
                            "the local launcher binds another account than the proxy host",
                            view,
                            format!("local {other:?}, proxy {name}"),
                        ),
                    }
                }
            }
            (expected, first) => self.fail(
                "one site binds and the other does not",
                view,
                format!("library {expected:?}, proxy {first:?}"),
            ),
        }

        // An affinity or a hint naming a free permitted account binds it,
        // with the boost and without it (`MAS-INV28`).
        if view.purpose == DecisionPurpose::Arrival {
            let free: Vec<usize> = eligible.iter().copied().filter(|i| !view.limited[*i]).collect();
            if !free.is_empty() {
                let pick = free[draw.below(free.len() as u64) as usize];
                let name = view.candidates[pick].account.name.as_str();
                let neutral = PolicyWeights {
                    overdue_target_seconds: f64::INFINITY,
                    ..*view.weights
                };
                for weights in [view.weights, &neutral] {
                    for (affinity, hint, reason) in [
                        (Some(name), None, SelectionReason::SessionAffinity),
                        (None, Some(name), SelectionReason::AssociatedAccount),
                    ] {
                        self.affinity_checked += 1;
                        let order = proxy_order(view, &inputs, weights, None, affinity, hint);
                        if order.first().map(|r| (r.name.as_str(), r.reason))
                            != Some((name, reason))
                        {
                            self.fail(
                                "the boost changed an affinity or hint binding",
                                view,
                                format!("expected {name} {reason:?}, got {:?}", names(&order)),
                            );
                        }
                    }
                }
            }
        }
        self.draw = Some(draw);
    }
}

/// `SEL-P-L22` (sites agree) and `SEL-P-S31` (bindings by affinity or hint
/// are unchanged) over simulated traces: the proxy host and the library the
/// local launcher calls bind the same account with the same reason at every
/// decision, and an affinity or device hint always wins over the boost.
#[test]
fn test_sel_p_l22_local_and_proxy_sites_agree_over_simulated_traces() {
    let log = log_path("ews6-site-parity");
    let mut text = String::new();
    let generator = GeneratorConfig::default();
    let mut totals = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    for seed in seeds() {
        let trace = generate_trace(seed, &generator);
        let config = case_config(seed);
        let mut parity = Parity {
            draw: Some(SplitMix64::stream(seed, "parity")),
            ..Parity::default()
        };
        simulate(&trace, &config, &mut parity);
        let _ = writeln!(
            text,
            "seed {seed}: decisions {}, scored {}, fallback {}, with a default account {}, local compared {}, \
             reset decided {}, affinity checks {}; inactive accounts {}",
            parity.decisions,
            parity.scored,
            parity.fallback,
            parity.with_default,
            parity.local_compared,
            parity.reset_decided,
            parity.affinity_checked,
            trace.accounts.iter().filter(|a| a.status != AccountStatus::Active).count(),
        );
        if !parity.violations.is_empty() {
            let _ = writeln!(text, "VIOLATIONS:\n{}", parity.violations.join("\n"));
            std::fs::write(&log, &text).expect("write the log");
            panic!(
                "seed {seed}: the sites disagree (replay with AH_EWS_SIM_SEED={seed}):\n{}\nlog {}",
                parity.violations[0],
                log.display()
            );
        }
        totals.0 += parity.decisions;
        totals.1 += parity.scored;
        totals.2 += parity.fallback;
        totals.3 += parity.with_default;
        totals.4 += parity.local_compared;
        totals.5 += parity.reset_decided;
        totals.6 += parity.affinity_checked;
    }
    let _ = writeln!(
        text,
        "totals (decisions, scored, fallback, default, local, reset decided, affinity): {totals:?}"
    );
    std::fs::write(&log, &text).expect("write the log");
    if seeds().len() > 1 {
        let (decisions, scored, fallback, with_default, local, reset_decided, affinity) = totals;
        assert!(
            decisions > 1_000,
            "too few decisions {totals:?}; log {}",
            log.display()
        );
        assert!(
            scored > 500 && fallback > 100,
            "too few of each kind {totals:?}; log {}",
            log.display()
        );
        assert!(
            with_default > 300,
            "too few default-account decisions {totals:?}; log {}",
            log.display()
        );
        assert!(
            local > 300,
            "too few local comparisons {totals:?}; log {}",
            log.display()
        );
        assert!(
            reset_decided > 20,
            "the reset ordering never decided {totals:?}; log {}",
            log.display()
        );
        assert!(
            affinity > 1_000,
            "too few affinity checks {totals:?}; log {}",
            log.display()
        );
    }
}
