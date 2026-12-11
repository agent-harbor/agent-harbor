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
    SimObserver, SplitMix64, Telemetry, generate_trace, place, place_admitted, simulate,
};
use ah_credentials::{
    Account, AccountStatus, InMemoryLimitSnapshots, LaunchClass, LiveSessionCounts, PolicyWeights,
    SlotAdmission, reset_ordering_decided, select_assignments,
};
use ah_domain_types::AgentSoftware;
use llm_api_proxy::remote::selection::{
    OrderInputs, RankedAccount, SelectionReason, candidate_order_admitted,
    candidate_order_explained,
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

/// The proxy host's ordering inputs for the simulator's view, with no
/// per-account overdue target (the simulator sets none).
fn order_inputs<'a>(
    view: &DecisionView<'a>,
    inputs: &'a ProxyInputs,
    weights: &'a PolicyWeights,
    overdue: &'a ah_credentials::OverdueBoostSettings,
    default_account: Option<&'a str>,
    affinity: Option<&'a str>,
    hint: Option<&'a str>,
) -> OrderInputs<'a> {
    OrderInputs {
        agent: AgentSoftware::Claude,
        accounts: &inputs.accounts,
        policy: None,
        default_account,
        session_affinity: affinity,
        session_affinity_live: false,
        native_session_affinity: None,
        forked_from_affinity: None,
        associated_account: hint,
        exclude: &inputs.exclude,
        alternates_only: view.alternates_only(),
        live: &inputs.live,
        limited: &inputs.limited,
        limits: &inputs.snapshots,
        weights,
        overdue,
        rotation: view.rotation,
        now: view.now,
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
    let overdue = ah_credentials::OverdueBoostSettings::default();
    candidate_order_explained(&order_inputs(
        view,
        inputs,
        weights,
        &overdue,
        default_account,
        affinity,
        hint,
    ))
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
                    (PlacementKind::FiveHourOverride, DecisionPurpose::Arrival) => {
                        first.reason == SelectionReason::FiveHourOverride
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
                    // This run has no admission stage, so nothing overrides it.
                    PlacementKind::FiveHourOverride => self.fail(
                        "an override without the admission stage",
                        view,
                        format!("library {name} {:?}", p.kind),
                    ),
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

/// The admission stage of a case of [`test_sel_p_s13_the_simulator_binds_as_the_proxy_admitted_order`]:
/// the boost of [`case_config`], a configured cap of 2 to 25 (the fail-safe
/// while the gate decides), the launch class and the reading cadence.
fn admission_case_config(seed: u64) -> SimConfig {
    let mut draw = SplitMix64::stream(seed, "admission");
    let base = case_config(seed);
    SimConfig {
        weights: PolicyWeights {
            max_concurrent_per_account: [2, 3, 6, 25][draw.below(4) as usize],
            ..base.weights
        },
        admission: Some(if draw.chance(0.5) {
            LaunchClass::Interactive
        } else {
            LaunchClass::Scheduled
        }),
        ..base
    }
}

/// What the admission parity run counted.
#[derive(Default)]
struct AdmittedParity {
    violations: Vec<String>,
    decisions: u64,
    admitted: u64,
    unavailable: u64,
    overridden: u64,
    deferred: u64,
    fallback: u64,
    with_denied: u64,
    gate_rows: u64,
}

impl AdmittedParity {
    fn fail(&mut self, rule: &str, view: &DecisionView<'_>, detail: String) {
        if self.violations.len() < 3 {
            let mut text = format!("{rule} at {} ({:?}): {detail}\n", view.now, view.purpose);
            for (i, c) in view.candidates.iter().enumerate() {
                let _ = writeln!(
                    text,
                    "  [{i}] {} {:?} limited {} live {} 5h {:?} weekly {:?}",
                    c.account.name,
                    c.account.status,
                    view.limited[i],
                    c.concurrent_sessions,
                    c.limits.rolling_5h.as_ref().map(|w| (
                        w.usage_percent,
                        w.reset_at,
                        w.observed_at
                    )),
                    c.limits.weekly.as_ref().map(|w| (w.usage_percent, w.reset_at)),
                );
            }
            self.violations.push(text);
        }
    }
}

impl SimObserver for AdmittedParity {
    fn on_decision(&mut self, view: &DecisionView<'_>, placement: Option<&Placement>) {
        self.decisions += 1;
        let admission = view.admission.expect("the admission stage is on");
        let library = place_admitted(view);
        if library.placement.as_ref() != placement {
            self.fail(
                "the simulator's decision is not place_admitted's",
                view,
                format!("{placement:?} against {:?}", library.placement),
            );
        }
        let inputs = proxy_inputs(view);
        let overdue = ah_credentials::OverdueBoostSettings::default();
        let proxy = candidate_order_admitted(
            &order_inputs(view, &inputs, view.weights, &overdue, None, None, None),
            admission,
        )
        .expect("no policy restricts the accounts");
        if !library.denied.is_empty() {
            self.with_denied += 1;
        }
        // The closed-state rows the proxy stores in its limit book are the
        // ones the simulator keeps.
        self.gate_rows += library.gate_states.len() as u64;
        if proxy.gate_states != library.gate_states {
            self.fail(
                "the closed-state rows differ",
                view,
                format!(
                    "library {:?}, proxy {:?}",
                    library.gate_states, proxy.gate_states
                ),
            );
        }
        if library.deferred.is_some() || proxy.deferred.is_some() {
            self.deferred += 1;
            if proxy.deferred != library.deferred || !proxy.ranked.is_empty() {
                self.fail(
                    "the sites do not defer alike",
                    view,
                    format!(
                        "library {:?}, proxy {:?} and {:?}",
                        library.deferred,
                        proxy.deferred,
                        names(&proxy.ranked)
                    ),
                );
            }
            return;
        }
        match (library.placement, proxy.ranked.first()) {
            (None, None) => {}
            (Some(p), Some(first)) => {
                let name = &view.candidates[p.account].account.name;
                let scored_reason = matches!(
                    first.reason,
                    SelectionReason::Policy | SelectionReason::OnlyAccount
                );
                let reason_matches = match (p.kind, view.purpose) {
                    (PlacementKind::Scored, _) => scored_reason,
                    // The override's reason names what it overrode: the gate
                    // of one window, or the concurrency bound (EWS9).
                    (PlacementKind::FiveHourOverride, _) => {
                        first.reason
                            == match library.admission {
                                Some(SlotAdmission::CapOverridden { .. }) => {
                                    SelectionReason::CapOverride
                                }
                                Some(overridden)
                                    if overridden.window()
                                        == ah_credentials::admission::GatingWindow::Weekly =>
                                {
                                    SelectionReason::WeeklyOverride
                                }
                                _ => SelectionReason::FiveHourOverride,
                            }
                    }
                    (PlacementKind::LoadFallback(_), DecisionPurpose::Rebind) => scored_reason,
                    (PlacementKind::LoadFallback(decider), DecisionPurpose::Arrival) => {
                        first.reason == SelectionReason::LoadFallback
                            && first.decided_by == Some(decider)
                    }
                };
                if &first.name != name || !reason_matches || first.admission != library.admission {
                    self.fail(
                        "the proxy host binds another account, reason or admission outcome",
                        view,
                        format!(
                            "library {name} {:?} {:?}, proxy {:?}",
                            p.kind,
                            library.admission,
                            proxy.ranked.first()
                        ),
                    );
                }
                match (p.kind, library.admission) {
                    (PlacementKind::LoadFallback(_), _) => self.fallback += 1,
                    (PlacementKind::FiveHourOverride, _) => self.overridden += 1,
                    (_, Some(SlotAdmission::Admitted { .. })) => self.admitted += 1,
                    (_, Some(SlotAdmission::Unavailable { .. })) => self.unavailable += 1,
                    _ => {}
                }
            }
            (expected, first) => self.fail(
                "one site binds and the other does not",
                view,
                format!("library {expected:?}, proxy {first:?}"),
            ),
        }
    }
}

/// `SEL-P-S13` (one admission library at both sites) for the simulator:
/// with the admission stage on, at every decision of generated traces the
/// simulator's binding (`selection_sim::place_admitted`, which the EWS6
/// backtest binds through) is the first account of the proxy host's
/// `candidate_order_admitted` on the same inputs and closed-state rows, with
/// the same reason and admission outcome, the same deferral and the same
/// closed-state rows after it. So the backtest's admission runs bind as the
/// proxy host would.
#[test]
fn test_sel_p_s13_the_simulator_binds_as_the_proxy_admitted_order() {
    let log = log_path("ews6-admission-parity");
    let mut text = String::new();
    let generator = GeneratorConfig::default();
    let mut totals = AdmittedParity::default();
    for seed in seeds() {
        let trace = generate_trace(seed, &generator);
        let config = admission_case_config(seed);
        let mut parity = AdmittedParity::default();
        simulate(&trace, &config, &mut parity);
        let _ = writeln!(
            text,
            "seed {seed} (cap {}, {:?}, {:?}): decisions {}, admitted {}, unavailable {}, overridden {}, \
             deferred {}, fallback {}, with a denial {}, closed-state rows {}",
            config.weights.max_concurrent_per_account,
            config.admission,
            config.telemetry,
            parity.decisions,
            parity.admitted,
            parity.unavailable,
            parity.overridden,
            parity.deferred,
            parity.fallback,
            parity.with_denied,
            parity.gate_rows,
        );
        if !parity.violations.is_empty() {
            let _ = writeln!(text, "VIOLATIONS:\n{}", parity.violations.join("\n"));
            std::fs::write(&log, &text).expect("write the log");
            panic!(
                "seed {seed}: the simulator and the proxy host disagree (replay with AH_EWS_SIM_SEED={seed}):\n{}\nlog {}",
                parity.violations[0],
                log.display()
            );
        }
        totals.decisions += parity.decisions;
        totals.admitted += parity.admitted;
        totals.unavailable += parity.unavailable;
        totals.overridden += parity.overridden;
        totals.deferred += parity.deferred;
        totals.fallback += parity.fallback;
        totals.with_denied += parity.with_denied;
        totals.gate_rows += parity.gate_rows;
    }
    let summary = format!(
        "decisions {}, admitted {}, unavailable {}, overridden {}, deferred {}, fallback {}, with a denial {}, \
         closed-state rows {}",
        totals.decisions,
        totals.admitted,
        totals.unavailable,
        totals.overridden,
        totals.deferred,
        totals.fallback,
        totals.with_denied,
        totals.gate_rows,
    );
    let _ = writeln!(text, "totals: {summary}");
    std::fs::write(&log, &text).expect("write the log");
    if seeds().len() > 1 {
        // Each outcome of the stage occurs, so the comparison is not vacuous.
        for (count, floor, what) in [
            (totals.decisions, 1_000, "decisions"),
            (totals.admitted, 300, "admitted bindings"),
            (
                totals.unavailable,
                100,
                "bindings under the cap with the gate unavailable",
            ),
            (totals.with_denied, 20, "decisions with a denied account"),
            (totals.overridden, 5, "overrides"),
            (totals.deferred, 5, "deferrals"),
            (totals.fallback, 50, "load-fallback bindings"),
        ] {
            assert!(
                count >= floor,
                "too few {what} ({count} < {floor}): {summary}; log {}",
                log.display()
            );
        }
    }
}
