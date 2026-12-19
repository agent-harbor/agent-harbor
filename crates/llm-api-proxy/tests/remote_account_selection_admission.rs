// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS8 step 2: the five-hour (binding-window) admission stage at both
//! selection sites (`specs/Credentials-Management.md` § Five-hour admission,
//! § Integration into selection; `specs/Remote-LLM-Proxy-Account-Selection.md`
//! step 4; `specs/Account-Selection-Test-Strategy.md` SEL-P-S10, SEL-P-S13,
//! SEL-T-108, SEL-T-110, SEL-T-112, SEL-T-113, SEL-T-114, SEL-T-125, SEL-T-133,
//! SEL-T-135, SEL-T-601 and SEL-T-606, mutations MUT-20, MUT-106, MUT-113,
//! MUT-115, MUT-116 and MUT-117).
//!
//! # Test doubles
//!
//! None. The proxy site is the real proxy selection
//! (`llm_api_proxy::remote::selection::candidate_order_admitted`, and for the
//! `409` the real `RegistryCredentialSource::select` over a real temporary
//! `ah-credentials` registry of fake API keys); the local site is the entry
//! point the local launcher's `select_via_policy` calls
//! (`ah_credentials::select_assignments_admitted_with_repo_policy`). Both read
//! one real [`LimitBook`] that recorded the Anthropic unified limit headers of
//! responses (`observe_headers`), the proxy host's own telemetry. The headers
//! report a used percentage only, so each 5-hour window is gated in
//! percentage points (capacity 100, operator ruling 2026-11-15); no
//! calibration is passed, as at both sites in production.
//! Fixtures, keys and accounts are invented.

use std::collections::{HashMap, HashSet};

use ah_credentials::admission::{GatingWindow, UnavailableReason};
use ah_credentials::{
    Account, AdmissionInputs, AdmittedSelection, LaunchClass, LiveSessionCounts,
    OverdueBoostSettings, PolicyWeights, RotationState, SlotAdmission, candidates_with_live_counts,
    select_assignments_admitted_with_repo_policy,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::remote::capture::CaptureSessions;
use llm_api_proxy::remote::injection::{
    InjectionError, RegistryCredentialSource, SelectionRequest, UpstreamCredentialSource,
};
use llm_api_proxy::remote::selection::{
    AdmittedOrder, LimitBook, OrderInputs, RankedAccount, SelectionReason, SelectionSettings,
    candidate_order_admitted, candidate_order_explained, live_counts,
};

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;
/// The fleet's configured `max-concurrent-per-account`.
const FLEET_CAP: u32 = 25;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

/// One fixture account: its 5-hour window's used percentage and reset (from
/// now), its weekly reset (from now; 10 % used), and its live sessions.
struct Spec {
    name: &'static str,
    five_used: u32,
    five_reset_secs: i64,
    weekly_reset_hours: i64,
    live: u32,
}

/// The recorded fleet: registry accounts, the limit book that read their
/// windows at `observed_secs`, and the live load.
struct Fleet {
    accounts: Vec<Account>,
    book: LimitBook,
    live: LiveSessionCounts,
    /// The overdue-boost settings of both sites: the defaults (no per-account
    /// target), so the weights alone set the boost.
    overdue: OverdueBoostSettings,
}

/// Record the unified 5-hour and weekly headers of each account into a limit
/// book, as the proxy host does for every response it serves.
fn record_into(book: &LimitBook, specs: &[Spec], observed_secs: i64) {
    for spec in specs {
        let five_reset = (observed_secs + spec.five_reset_secs).to_string();
        let weekly_reset = (observed_secs + spec.weekly_reset_hours * HOUR).to_string();
        let five_used = format!("{:.2}", f64::from(spec.five_used) / 100.0);
        let recorded = book.observe_headers(
            AgentSoftware::Claude,
            spec.name,
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                (
                    "anthropic-ratelimit-unified-5h-utilization",
                    five_used.as_str(),
                ),
                ("anthropic-ratelimit-unified-5h-reset", five_reset.as_str()),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-utilization", "0.10"),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    weekly_reset.as_str(),
                ),
            ],
            observed_secs * 1000,
        );
        assert!(
            recorded.len() >= 2,
            "the headers of {} were not read",
            spec.name
        );
    }
}

impl Fleet {
    fn record(specs: &[Spec]) -> Self {
        Self::record_at(specs, NOW_SECS)
    }

    /// [`Fleet::record`] with the readings taken at `observed_secs`.
    fn record_at(specs: &[Spec], observed_secs: i64) -> Self {
        let book = LimitBook::default();
        record_into(&book, specs, observed_secs);
        Self {
            accounts: specs
                .iter()
                .map(|spec| Account::new(spec.name.to_string(), AgentSoftware::Claude))
                .collect(),
            book,
            live: specs.iter().map(|spec| (spec.name.to_string(), spec.live)).collect(),
            overdue: OverdueBoostSettings::default(),
        }
    }

    fn inputs<'a>(
        &'a self,
        weights: &'a PolicyWeights,
        rotation: &'a RotationState,
        limited: &'a HashSet<String>,
        snapshots: &'a ah_credentials::StoreLimitSnapshots,
        session_affinity: Option<&'a str>,
    ) -> OrderInputs<'a> {
        OrderInputs {
            agent: AgentSoftware::Claude,
            accounts: &self.accounts,
            policy: None,
            default_account: None,
            session_affinity,
            session_affinity_live: false,
            native_session_affinity: None,
            forked_from_affinity: None,
            associated_account: None,
            exclude: &[],
            alternates_only: false,
            live: &self.live,
            limited,
            limits: snapshots,
            weights,
            overdue: &self.overdue,
            rotation,
            now: now(),
        }
    }

    /// The proxy site: step 4 of the proxy selection with admission.
    fn proxy(
        &self,
        weights: &PolicyWeights,
        admission: &AdmissionInputs,
        affinity: Option<&str>,
    ) -> AdmittedOrder {
        let (rotation, limited, snapshots) = (
            RotationState::default(),
            HashSet::new(),
            self.book.snapshots(),
        );
        candidate_order_admitted(
            &self.inputs(weights, &rotation, &limited, &snapshots, affinity),
            admission,
        )
        .expect("order")
    }

    /// The proxy site without the stage (the shipped order).
    fn proxy_shipped(&self, weights: &PolicyWeights) -> Vec<RankedAccount> {
        let (rotation, limited, snapshots) = (
            RotationState::default(),
            HashSet::new(),
            self.book.snapshots(),
        );
        candidate_order_explained(&self.inputs(weights, &rotation, &limited, &snapshots, None))
            .expect("order")
    }

    /// The local launcher's site for `slots` slots.
    fn local(
        &self,
        weights: &PolicyWeights,
        admission: &AdmissionInputs,
        slots: usize,
    ) -> AdmittedSelection {
        let candidates =
            candidates_with_live_counts(&self.accounts, &self.live, &self.book.snapshots());
        select_assignments_admitted_with_repo_policy(
            &candidates,
            slots,
            weights,
            &RotationState::default(),
            &AgentSoftware::Claude,
            now(),
            None,
            admission,
        )
        .expect("no policy refuses nothing")
    }
}

/// The fleet's weights: the proxy host's settings with its configured cap,
/// the same [`PolicyWeights`] the local site is given.
fn fleet_weights(w_overdue: f64) -> PolicyWeights {
    PolicyWeights {
        w_overdue,
        ..SelectionSettings {
            max_concurrent_per_account: FLEET_CAP,
            ..SelectionSettings::default()
        }
        .weights()
    }
}

/// What both sites pass: no calibration (a percent-only window is gated in
/// points, capacity 100) and the shipped cap for an account without
/// admission.
fn site_inputs(class: LaunchClass) -> AdmissionInputs {
    AdmissionInputs::new(class)
}

fn names(order: &[RankedAccount]) -> Vec<&str> {
    order.iter().map(|ranked| ranked.name.as_str()).collect()
}

/// SEL-P-S10 / SEL-T-601 / SEL-P-S13 at both sites (MUT-20): `overdue` has
/// the largest overdue boost (its weekly window resets in an hour with 90 %
/// unspent) and the gate denies it (95 % of its 5-hour window spent, 4 hours
/// left, one live session); for every overdue weight up to the largest finite
/// one, neither site chooses it, the proxy never ranks it (not even as a load
/// fallback), and both sites give the same account, outcome and load. Without
/// the stage the proxy picks `overdue`, so the stage order decides.
fn check_denied_boost_is_never_selected() {
    let fleet = Fleet::record(&[
        Spec {
            name: "overdue",
            five_used: 95,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 1,
            live: 1,
        },
        Spec {
            name: "fresh",
            five_used: 0,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 6 * 24,
            live: 0,
        },
    ]);
    let admission = site_inputs(LaunchClass::Interactive);
    for w_overdue in [0.0, 2_500.0, 1.0e12, f64::MAX] {
        let weights = fleet_weights(w_overdue);
        let proxy = fleet.proxy(&weights, &admission, None);
        assert_eq!(names(&proxy.ranked), ["fresh"], "w_overdue = {w_overdue}");
        assert_eq!(proxy.ranked[0].reason, SelectionReason::Policy);
        let Some(SlotAdmission::Admitted {
            load: proxy_load,
            window: GatingWindow::FiveHour,
        }) = proxy.ranked[0].admission
        else {
            panic!("not admitted at the proxy: {:?}", proxy.ranked[0]);
        };
        let local = fleet.local(&weights, &admission, 1);
        assert_eq!(local.assignments[0].account_name, "fresh");
        assert_eq!(
            local.admissions,
            [SlotAdmission::Admitted {
                load: proxy_load,
                window: GatingWindow::FiveHour
            }],
            "site parity (SEL-P-S13)"
        );
        assert_eq!(local.denied.len(), 1);
        assert_eq!(local.denied[0].0, "overdue");
        if w_overdue >= 2_500.0 {
            assert_eq!(
                fleet.proxy_shipped(&weights)[0].name,
                "overdue",
                "without the stage the boost wins (w_overdue = {w_overdue})"
            );
        }
    }
}

/// OD-10 at both sites (the manager's decision of 2026-11-15): an account
/// whose gate is unavailable (here a reading older than `telemetry-max-age`)
/// is held to the shipped cap of 2 although 25 is configured, never widened;
/// a fresh percent-only window is available (operator ruling 2026-11-15:
/// capacity 100, in points), the configured 25 is then the fail-safe, and on
/// a fresh window the rung-4 default admits up to exactly 25.
fn check_cap_semantics() {
    let at = |observed_secs: i64, live: u32| {
        Fleet::record_at(
            &[Spec {
                name: "u",
                five_used: 0,
                five_reset_secs: 5 * HOUR,
                weekly_reset_hours: 6 * 24,
                live,
            }],
            observed_secs,
        )
    };
    let stale = |live| at(NOW_SECS - 20 * 60, live);
    let fresh = |live| at(NOW_SECS, live);
    let weights = fleet_weights(PolicyWeights::default().w_overdue);
    let admission = site_inputs(LaunchClass::Scheduled);
    // One live session on a stale reading: under the shipped cap, placed,
    // the gate unavailable, at both sites.
    let fleet = stale(1);
    let proxy = fleet.proxy(&weights, &admission, None);
    assert_eq!(names(&proxy.ranked), ["u"]);
    let Some(
        unavailable @ SlotAdmission::Unavailable {
            why: UnavailableReason::StaleReading { .. },
            window: GatingWindow::FiveHour,
        },
    ) = proxy.ranked[0].admission
    else {
        panic!("not unavailable: {:?}", proxy.ranked[0]);
    };
    assert_eq!(
        fleet.local(&weights, &admission, 1).admissions,
        [unavailable]
    );
    // Two live sessions: the shipped cap, although 25 is configured. Since
    // EWS9 the proxy's load fallback keeps that cap too (the fail-safe holds
    // at every binding path), so the scheduled opening waits on the cap; the
    // library's scored selection places nothing.
    for live in [2, 3, 24] {
        let fleet = stale(live);
        let proxy = fleet.proxy(&weights, &admission, None);
        assert!(proxy.ranked.is_empty(), "{live} live: {:?}", proxy.ranked);
        assert_eq!(
            proxy.deferred.map(|wait| wait.cause),
            Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE),
            "{live} live"
        );
        let local = fleet.local(&weights, &admission, 1);
        assert!(
            local.assignments.is_empty() && local.deferred.is_none(),
            "{live} live"
        );
    }

    // A fresh percent-only window, 5 hours left: 24 live, the 25th is
    // admitted at both sites; 25 live is the fail-safe cap, and the 26th
    // session does not fit the window either, so the gate denies the account
    // at its cap. That is a denial (the manager decision of 2026-11-16, which
    // replaced the reading that left such an account to the proxy's load
    // fallback): the scheduled opening waits at both sites, the same wait.
    let fleet = fresh(24);
    let proxy = fleet.proxy(&weights, &admission, None);
    assert_eq!(proxy.ranked[0].reason, SelectionReason::OnlyAccount);
    assert!(matches!(
        proxy.ranked[0].admission,
        Some(SlotAdmission::Admitted { .. })
    ));
    assert!(matches!(
        fleet.local(&weights, &admission, 1).admissions[..],
        [SlotAdmission::Admitted { .. }]
    ));
    let fleet = fresh(25);
    let proxy = fleet.proxy(&weights, &admission, None);
    assert!(proxy.ranked.is_empty(), "{:?}", names(&proxy.ranked));
    let local = fleet.local(&weights, &admission, 1);
    assert!(local.assignments.is_empty());
    assert_eq!(proxy.deferred, local.deferred);
    assert_eq!(
        proxy.deferred.as_ref().map(|wait| wait.account_name.as_str()),
        Some("u")
    );
}

/// SEL-T-125 at both sites (`MAS-INV2`, `MAS-CON3`; the manager decision of
/// 2026-11-16; MUT-106): two accounts at a configured cap of 3, the
/// fail-safe while their gates decide. `full` (95 % of its 5-hour window
/// spent, 4 hours left, the earliest weekly reset, which the load fallback
/// would rank first) is also denied by the gate; `capped` (a fresh window
/// resetting in 30 minutes) is admitted by it and only at its cap. The gate's
/// denial of the at-cap account counts: no fallback ever chooses it, a
/// scheduled opening waits at both sites with the same wait, and an
/// interactive one reaches it only by the override. An account that is only
/// at its cap is not bound by a fallback either (EWS9, the fail-safe cap at
/// every binding path): a scheduled opening waits on the cap.
fn check_a_denied_account_at_its_cap_is_never_a_fallback() {
    let full = Spec {
        name: "full",
        five_used: 95,
        five_reset_secs: 4 * HOUR,
        weekly_reset_hours: 1,
        live: 3,
    };
    let capped = Spec {
        name: "capped",
        five_used: 0,
        five_reset_secs: 30 * 60,
        weekly_reset_hours: 5 * 24,
        live: 3,
    };
    let weights = PolicyWeights {
        max_concurrent_per_account: 3,
        ..fleet_weights(PolicyWeights::default().w_overdue)
    };
    let fleet = Fleet::record(&[capped, full]);
    let no_fallback_onto_full = |order: &AdmittedOrder| {
        assert!(
            !order.ranked.iter().any(|ranked| ranked.name == "full"
                && ranked.reason != SelectionReason::FiveHourOverride),
            "a fallback chose the denied account: {:?}",
            order.ranked
        );
    };

    let scheduled = site_inputs(LaunchClass::Scheduled);
    let proxy = fleet.proxy(&weights, &scheduled, None);
    no_fallback_onto_full(&proxy);
    assert!(proxy.ranked.is_empty(), "{:?}", names(&proxy.ranked));
    let local = fleet.local(&weights, &scheduled, 1);
    assert!(local.assignments.is_empty(), "{local:?}");
    assert_eq!(
        local.denied.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
        ["full"]
    );
    assert!(proxy.deferred.is_some());
    assert_eq!(proxy.deferred, local.deferred, "site parity (SEL-P-S13)");

    let interactive = site_inputs(LaunchClass::Interactive);
    let proxy = fleet.proxy(&weights, &interactive, None);
    no_fallback_onto_full(&proxy);
    // `capped` is at its bound: since EWS9 no fallback binds it.
    assert_eq!(names(&proxy.ranked), ["full"]);
    assert_eq!(proxy.ranked[0].reason, SelectionReason::FiveHourOverride);
    let local = fleet.local(&weights, &interactive, 1);
    assert_eq!(local.assignments[0].account_name, "full");
    assert_eq!(
        local.admissions,
        [proxy.ranked[0].admission.expect("overridden")]
    );

    // With an admitted account the proxy's order goes on past it: the
    // later passes find nothing admitted, and the step-5 load fallback over
    // the rest ranks the capped account but never the denied one (the
    // proxy's own filter of the first pass's denied list).
    let with_free = Fleet::record(&[
        Spec {
            name: "free",
            five_used: 0,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 6 * 24,
            live: 0,
        },
        Spec {
            name: "capped",
            five_used: 0,
            five_reset_secs: 30 * 60,
            weekly_reset_hours: 5 * 24,
            live: 3,
        },
        Spec {
            name: "full",
            five_used: 95,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 1,
            live: 3,
        },
    ]);
    for class in [LaunchClass::Interactive, LaunchClass::Scheduled] {
        let proxy = with_free.proxy(&weights, &site_inputs(class), None);
        no_fallback_onto_full(&proxy);
        assert_eq!(names(&proxy.ranked), ["free"], "{class:?}");
        let local = with_free.local(&weights, &site_inputs(class), 1);
        assert_eq!(local.assignments[0].account_name, "free");
        assert_eq!(
            local.denied.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            ["full"]
        );
    }

    let only_capped = Fleet::record(&[Spec {
        name: "capped",
        five_used: 0,
        five_reset_secs: 30 * 60,
        weekly_reset_hours: 5 * 24,
        live: 3,
    }]);
    // Only at its cap: since EWS9 the scheduled opening waits on the cap
    // rather than falling back above it.
    let proxy = only_capped.proxy(&weights, &scheduled, None);
    assert!(proxy.ranked.is_empty(), "{:?}", proxy.ranked);
    assert_eq!(
        proxy.deferred.map(|wait| wait.cause),
        Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE)
    );
    let local = only_capped.local(&weights, &scheduled, 1);
    assert!(local.assignments.is_empty() && local.deferred.is_none() && local.denied.is_empty());
}

/// The no-pass fixture of SEL-T-110: every account is denied.
fn all_denied() -> Fleet {
    Fleet::record(&[
        Spec {
            name: "x",
            five_used: 90,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 6 * 24,
            live: 3,
        },
        Spec {
            name: "y",
            five_used: 97,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 1,
            live: 1,
        },
    ])
}

/// SEL-T-110 and SEL-T-112 at the selection level: an interactive opening is
/// never refused (the lowest-load account, `five_hour_override`, with the
/// warning), a scheduled one is deferred, and both sites agree on the account,
/// the load and the wait.
fn check_no_pass() {
    let fleet = all_denied();
    let weights = fleet_weights(PolicyWeights::default().w_overdue);
    let interactive = site_inputs(LaunchClass::Interactive);
    let proxy = fleet.proxy(&weights, &interactive, None);
    assert_eq!(names(&proxy.ranked), ["x", "y"], "lowest load first");
    assert!(proxy.ranked.iter().all(|r| r.reason == SelectionReason::FiveHourOverride));
    let overridden = proxy.ranked[0].admission.expect("an outcome");
    assert!(overridden.warning().is_some(), "{overridden:?}");
    let local = fleet.local(&weights, &interactive, 1);
    assert_eq!(local.assignments[0].account_name, "x");
    assert_eq!(local.admissions, [overridden], "site parity");

    let scheduled = site_inputs(LaunchClass::Scheduled);
    let proxy = fleet.proxy(&weights, &scheduled, None);
    assert!(proxy.ranked.is_empty());
    let proxy_wait = proxy.deferred.expect("deferred at the proxy");
    let local = fleet.local(&weights, &scheduled, 1);
    assert!(local.assignments.is_empty());
    assert_eq!(
        local.deferred,
        Some(proxy_wait.clone()),
        "site parity of the wait"
    );
    assert!(proxy_wait.retry_after_ms > 0 && proxy_wait.retry_after_ms <= 4 * HOUR * 1000);
}

/// Everything logged at WARN or above while `run` runs on this thread, as
/// the proxy host's formatter writes it (no colours). `tracing`'s
/// thread-local default subscriber is enough: the selection is synchronous.
fn warnings_while<T>(run: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let value = tracing::subscriber::with_default(subscriber, run);
    let text = String::from_utf8_lossy(
        &captured.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
    .into_owned();
    (value, text)
}

/// SEL-T-133 at the proxy site (the manager's answer of 2026-11-17; MUT-113):
/// the interactive override is the documented way past the fail-safe cap,
/// and it is never silent; a scheduled opening never passes the cap. Two
/// accounts at the configured cap of 25 with fresh, unspent windows (5 hours
/// left): the 26th session does not fit either window, so the gate denies
/// both at their cap. An interactive opening is overridden onto one of them,
/// whose 25 live sessions become 26, above the cap, and the proxy logs the
/// override at WARN with the account and the warning; the local site places
/// the same slot with the same outcome. A scheduled opening is bound to
/// nothing, waits, and logs no warning. Scheduled openings taken one at a
/// time from 22 live sessions fill each account to exactly 25 and then wait.
fn check_the_override_above_the_cap_warns_and_scheduled_stays_within_it() {
    let at_cap = |live: u32| {
        Fleet::record(&[
            Spec {
                name: "p",
                five_used: 0,
                five_reset_secs: 5 * HOUR,
                weekly_reset_hours: 6 * 24,
                live,
            },
            Spec {
                name: "q",
                five_used: 0,
                five_reset_secs: 5 * HOUR,
                weekly_reset_hours: 5 * 24,
                live,
            },
        ])
    };
    let weights = fleet_weights(PolicyWeights::default().w_overdue);
    let fleet = at_cap(FLEET_CAP);

    let interactive = site_inputs(LaunchClass::Interactive);
    let (proxy, logged) = warnings_while(|| fleet.proxy(&weights, &interactive, None));
    let first = proxy.ranked.first().expect("an interactive opening is never refused");
    assert_eq!(first.reason, SelectionReason::FiveHourOverride, "{first:?}");
    let Some(overridden @ SlotAdmission::Overridden { live_sessions, .. }) = first.admission else {
        panic!("not overridden: {first:?}");
    };
    assert_eq!(
        live_sessions, FLEET_CAP,
        "the override binds a session above the cap"
    );
    let warning = overridden.warning().expect("an override carries its warning");
    let line = logged
        .lines()
        .find(|line| line.contains("overriding"))
        .unwrap_or_else(|| panic!("the override was not logged at WARN: {logged:?}"));
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains(&format!("account={}", first.name)), "{line}");
    assert!(
        line.contains("admission=\"five_hour_override\"")
            || line.contains("admission=five_hour_override"),
        "{line}"
    );
    assert!(line.contains(&warning), "{line}");
    let local = fleet.local(&weights, &interactive, 1);
    assert_eq!(local.assignments[0].account_name, first.name);
    assert_eq!(local.admissions, [overridden], "site parity (SEL-P-S13)");

    let scheduled = site_inputs(LaunchClass::Scheduled);
    let (proxy, logged) = warnings_while(|| fleet.proxy(&weights, &scheduled, None));
    assert!(
        proxy.ranked.is_empty(),
        "a scheduled opening passed the cap: {:?}",
        names(&proxy.ranked)
    );
    assert!(proxy.deferred.is_some(), "it waits");
    assert!(logged.is_empty(), "a wait is no override: {logged:?}");
    let local = fleet.local(&weights, &scheduled, 1);
    assert!(local.assignments.is_empty(), "{local:?}");
    assert_eq!(local.deferred, proxy.deferred, "site parity of the wait");

    let mut filling = at_cap(FLEET_CAP - 3);
    for _ in 0..10 {
        let proxy = filling.proxy(&weights, &scheduled, None);
        let Some(first) = proxy.ranked.first() else {
            assert!(proxy.deferred.is_some(), "an opening nothing admits waits");
            break;
        };
        assert_ne!(first.reason, SelectionReason::FiveHourOverride);
        *filling.live.entry(first.name.clone()).or_default() += 1;
    }
    assert!(
        filling.live.values().all(|live| *live == FLEET_CAP),
        "scheduled openings fill each account to the cap and no further: {:?}",
        filling.live
    );
}

/// SEL-T-113 (`MAS-INV5`) at both sites: an affinity binding is not gated (it
/// leads with its own reason even on a denied account), and every binding
/// made without admission counts as load: the proxy's live count, read from
/// its session table, turns the next opening into a denial exactly as the
/// local live count does.
fn check_ungated_bindings_join_the_live_set() {
    let weights = fleet_weights(PolicyWeights::default().w_overdue);
    // The affinity leads with its reason; the gated part admits only `fresh`.
    let fleet = Fleet::record(&[
        Spec {
            name: "overdue",
            five_used: 95,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 1,
            live: 1,
        },
        Spec {
            name: "fresh",
            five_used: 0,
            five_reset_secs: 4 * HOUR,
            weekly_reset_hours: 6 * 24,
            live: 0,
        },
    ]);
    // The affinity of a session still live on `overdue` continues it: it
    // leads with its reason, ungated. (An affinity of a session no longer
    // live is a new binding and is not honoured on a denied account since
    // EWS9: `test_failsafe_cap_holds_at_the_session_affinity`.)
    let admission = site_inputs(LaunchClass::Scheduled);
    let (rotation, limited, snapshots) = (
        RotationState::default(),
        HashSet::new(),
        fleet.book.snapshots(),
    );
    let proxy = candidate_order_admitted(
        &OrderInputs {
            session_affinity_live: true,
            ..fleet.inputs(&weights, &rotation, &limited, &snapshots, Some("overdue"))
        },
        &admission,
    )
    .expect("order");
    assert_eq!(names(&proxy.ranked), ["overdue", "fresh"]);
    assert_eq!(proxy.ranked[0].reason, SelectionReason::SessionAffinity);
    assert_eq!(proxy.ranked[0].admission, None, "not gated");

    // Half the window spent, 5 hours left: the budget holds 12 sessions at
    // the rung-4 burn of cap 25.
    let admission = site_inputs(LaunchClass::Scheduled);
    let mut fleet = Fleet::record(&[Spec {
        name: "half",
        five_used: 50,
        five_reset_secs: 5 * HOUR,
        weekly_reset_hours: 6 * 24,
        live: 0,
    }]);
    // The proxy's own session table: 11, then 12 sessions bound to `half`
    // (the twelfth by an ungated binding), each with an inference a minute
    // ago (MAS-AREQ10).
    for (bound, admitted) in [(11, true), (12, false)] {
        let minute_ago = now() - chrono::Duration::minutes(1);
        let table: Vec<_> = (0..bound).map(|_| ("half", Some(minute_ago), minute_ago)).collect();
        fleet.live = live_counts(table, now());
        let proxy = fleet.proxy(&weights, &admission, None);
        let local = fleet.local(&weights, &admission, 1);
        assert_eq!(
            proxy.ranked.is_empty(),
            !admitted,
            "{bound} live: {proxy:?}"
        );
        assert_eq!(proxy.deferred.is_some(), !admitted);
        assert_eq!(
            local.assignments.is_empty(),
            !admitted,
            "{bound} live: {local:?}"
        );
        assert_eq!(local.deferred, proxy.deferred, "site parity");
    }
}

/// SEL-T-108 at both sites: the local site places 40 slots of one launch one
/// at a time and the proxy host takes 40 openings one at a time (serialized,
/// each bound session counted at the next); both put 12 on each of three
/// half-spent accounts and then wait, so a burst never passes on one
/// snapshot.
fn check_sequential_slots() {
    let weights = fleet_weights(PolicyWeights::default().w_overdue);
    let specs = |name| Spec {
        name,
        five_used: 50,
        five_reset_secs: 5 * HOUR,
        weekly_reset_hours: 6 * 24,
        live: 0,
    };
    let mut fleet = Fleet::record(&[specs("a"), specs("b"), specs("c")]);
    let admission = site_inputs(LaunchClass::Automated);
    let local = fleet.local(&weights, &admission, 40);
    let mut local_per: HashMap<String, u32> = HashMap::new();
    for assignment in &local.assignments {
        *local_per.entry(assignment.account_name.clone()).or_default() += 1;
    }
    assert_eq!(local.assignments.len(), 36, "{local_per:?}");
    assert!(local_per.values().all(|n| *n == 12), "{local_per:?}");
    assert!(local.deferred.is_some());

    let mut opened = 0;
    for _ in 0..40 {
        let proxy = fleet.proxy(&weights, &admission, None);
        let Some(first) = proxy.ranked.first() else {
            assert!(proxy.deferred.is_some(), "an opening nothing admits waits");
            break;
        };
        *fleet.live.entry(first.name.clone()).or_default() += 1;
        opened += 1;
    }
    assert_eq!(opened, 36);
    assert_eq!(fleet.live, local_per, "site parity of the placement");
}

/// SEL-T-112 end to end through the proxy host's own selection
/// (`RegistryCredentialSource::select`): a scheduled opening that nothing
/// admits is `409 remote_proxy_admission_deferred` with `retry_after_ms` and
/// `cause` in its body and a `Retry-After`; an interactive one binds with
/// `five_hour_override`; the request's `launch_class` parses, and an unknown
/// class is refused as invalid.
async fn check_proxy_answers_409() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(dir.path().join("credentials")),
        ..Default::default()
    };
    let registry = ah_credentials::AccountRegistry::new(config.clone());
    registry.load().await.expect("load");
    for name in ["x", "y"] {
        let account = Account::new(name.to_string(), AgentSoftware::Claude);
        registry.add_account(account.clone()).await.expect("add");
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &serde_json::json!({ "ANTHROPIC_API_KEY": format!("sk-ant-api03-fake-{name}-key") }),
            None,
            None,
        )
        .await
        .expect("write credentials");
    }
    registry.save().await.expect("save");
    let settings = dir.path().join("config.toml");
    std::fs::write(
        &settings,
        format!("[credentials.selection]\nmax-concurrent-per-account = {FLEET_CAP}\n"),
    )
    .expect("settings");
    let source =
        RegistryCredentialSource::new(Some(settings), Some(dir.path().join("credentials")));
    // The selection reads the wall clock, so the readings are taken now.
    let book = LimitBook::default();
    let fixture = all_denied();
    record_into(
        &book,
        &[
            Spec {
                name: "x",
                five_used: 90,
                five_reset_secs: 4 * HOUR,
                weekly_reset_hours: 6 * 24,
                live: 0,
            },
            Spec {
                name: "y",
                five_used: 97,
                five_reset_secs: 4 * HOUR,
                weekly_reset_hours: 1,
                live: 0,
            },
        ],
        Utc::now().timestamp(),
    );
    let live: llm_api_proxy::remote::selection::LiveBindings = fixture
        .live
        .iter()
        .map(|(name, count)| ((AgentSoftware::Claude, name.clone()), *count))
        .collect();
    let request = |launch_class| SelectionRequest {
        live: live.clone(),
        launch_class,
        ..SelectionRequest::unnamed(AgentSoftware::Claude)
    };
    let error = source
        .select(&request(LaunchClass::Scheduled), &book)
        .await
        .expect_err("a scheduled opening nothing admits is deferred");
    assert!(
        matches!(error, InjectionError::AdmissionDeferred { .. }),
        "{error:?}"
    );
    assert_eq!(error.http_status(), 409);
    assert_eq!(error.code(), "remote_proxy_admission_deferred");
    let body: serde_json::Value = serde_json::from_str(&error.json_body()).expect("json");
    let retry_after_ms = body["retry_after_ms"].as_u64().expect("retry_after_ms");
    assert!(
        retry_after_ms > 0 && retry_after_ms <= 4 * 3_600_000,
        "{body}"
    );
    assert_eq!(body["cause"], "five_hour_admission");
    assert_eq!(
        error.retry_after_secs(),
        Some(retry_after_ms.div_ceil(1_000))
    );

    let selected = source
        .select(&request(LaunchClass::Interactive), &book)
        .await
        .expect("an interactive opening is never refused");
    assert_eq!(selected.reason, SelectionReason::FiveHourOverride);
    assert_eq!(selected.credential.account_name(), "x");
    assert_eq!(
        SelectionReason::parse("five_hour_override"),
        Some(SelectionReason::FiveHourOverride)
    );

    let parse = |extra: &str| {
        CaptureSessions::parse_request(
            format!(r#"{{"ah_session_id": "01J-test", "agent": "claude"{extra}}}"#).as_bytes(),
        )
    };
    assert_eq!(parse("").expect("absent").launch_class, None);
    let scheduled =
        parse(r#", "launch_class": "scheduled", "deferral_age_ms": 60000"#).expect("scheduled");
    assert_eq!(scheduled.launch_class, Some(LaunchClass::Scheduled));
    assert_eq!(scheduled.deferral_age_ms, Some(60_000));
    assert!(parse(r#", "launch_class": "urgent""#).is_err());
}

/// Record only the unified weekly headers of `name`, read at `observed_secs`
/// and resetting `weekly_reset_hours` later: an account that reports no
/// 5-hour window and no other window of 24 hours or less (the verified-style
/// accounts of the EWS8 Notes of 2026-11-17).
fn record_weekly_only(book: &LimitBook, name: &str, weekly_reset_hours: i64, observed_secs: i64) {
    let weekly_reset = (observed_secs + weekly_reset_hours * HOUR).to_string();
    let recorded = book.observe_headers(
        AgentSoftware::Claude,
        name,
        [
            ("anthropic-ratelimit-unified-7d-status", "allowed"),
            ("anthropic-ratelimit-unified-7d-utilization", "0.40"),
            (
                "anthropic-ratelimit-unified-7d-reset",
                weekly_reset.as_str(),
            ),
        ],
        observed_secs * 1000,
    );
    assert!(
        !recorded.is_empty(),
        "the weekly headers of {name} were not read"
    );
}

/// SEL-T-135 at both sites (`OD-40`, decided 2026-11-17;
/// `#mas-admission` § Availability and the concurrency cap; MUT-115,
/// MUT-116; `MAS-AREQ9`): `verified` reports only its weekly window (5-hour
/// state `unknown`), so the weekly gate decides it under the configured cap
/// of 25 at both sites, ranked by the proxy's step 4 with `Admitted` on the
/// weekly window recorded, and the local site places the same slot with the
/// same outcome. `stale`, whose
/// 5-hour reading is 20 minutes old, keeps the shipped cap of 2 with
/// `Unavailable { StaleReading }` recorded, and `unread`, with no reading of
/// any window, keeps 2 with `Unavailable { NoReading }`. The recorded reasons are the
/// vacuity guard: neither count can be met by a fixture that did not reach
/// its reason.
fn check_no_binding_window_takes_the_configured_cap() {
    let make_fleet = |verified_live: u32, stale_live: u32| {
        let book = LimitBook::default();
        record_into(
            &book,
            &[Spec {
                name: "stale",
                five_used: 0,
                five_reset_secs: 5 * HOUR,
                weekly_reset_hours: 6 * 24,
                live: stale_live,
            }],
            NOW_SECS - 20 * 60,
        );
        record_weekly_only(&book, "verified", 3 * 24, NOW_SECS);
        Fleet {
            accounts: ["verified", "stale"]
                .iter()
                .map(|name| Account::new(name.to_string(), AgentSoftware::Claude))
                .collect(),
            book,
            live: LiveSessionCounts::from([
                ("verified".to_string(), verified_live),
                ("stale".to_string(), stale_live),
            ]),
            overdue: OverdueBoostSettings::default(),
        }
    };
    let weights = fleet_weights(PolicyWeights::default().w_overdue);
    let scheduled = site_inputs(LaunchClass::Scheduled);
    let gated = |ranked: &RankedAccount| {
        !matches!(
            ranked.reason,
            SelectionReason::LoadFallback | SelectionReason::FiveHourOverride
        )
    };

    // `stale` at the shipped cap; `verified` from 2 to 24 live sessions:
    // still a candidate of step 4 at both sites, with its reason.
    for live in [2, 3, 24] {
        let fleet = make_fleet(live, 2);
        let proxy = fleet.proxy(&weights, &scheduled, None);
        let ranked: Vec<&RankedAccount> = proxy.ranked.iter().filter(|r| gated(r)).collect();
        assert_eq!(ranked.len(), 1, "{live} live: {:?}", proxy.ranked);
        assert_eq!(ranked[0].name, "verified");
        let weekly = ranked[0].admission.expect("an admission outcome");
        assert!(
            matches!(
                weekly,
                SlotAdmission::Admitted {
                    window: GatingWindow::Weekly,
                    ..
                }
            ),
            "{live} live: {weekly:?}"
        );
        let local = fleet.local(&weights, &scheduled, 1);
        assert_eq!(local.assignments[0].account_name, "verified");
        assert_eq!(local.admissions, [weekly], "site parity (SEL-P-S13)");
        assert!(proxy.deferred.is_none() && local.deferred.is_none());
    }

    // At the configured cap: no candidate of step 4 at either site, and no
    // denial. Since EWS9 the proxy's load fallback keeps the cap too, so the
    // scheduled opening waits on it; the library places nothing.
    let fleet = make_fleet(FLEET_CAP, 2);
    let proxy = fleet.proxy(&weights, &scheduled, None);
    assert!(proxy.ranked.is_empty(), "{:?}", proxy.ranked);
    assert_eq!(
        proxy.deferred.map(|wait| wait.cause),
        Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE)
    );
    let local = fleet.local(&weights, &scheduled, 1);
    assert!(local.assignments.is_empty() && local.deferred.is_none() && local.denied.is_empty());

    // `stale` with one live session is placed under the shipped cap, with
    // its reason, at both sites; with two it is not.
    let fleet_one = make_fleet(FLEET_CAP, 1);
    let proxy = fleet_one.proxy(&weights, &scheduled, None);
    let first = proxy.ranked.first().expect("ranked");
    assert_eq!(first.name, "stale");
    assert!(gated(first), "{first:?}");
    let Some(
        stale @ SlotAdmission::Unavailable {
            why: UnavailableReason::StaleReading { .. },
            window: GatingWindow::FiveHour,
        },
    ) = first.admission
    else {
        panic!("not a stale reading: {first:?}");
    };
    assert_eq!(fleet_one.local(&weights, &scheduled, 1).admissions, [stale]);

    // `unread`, whose limit book holds no reading of any window, is not a
    // verified-style account: `NoReading`, the shipped cap of 2 (MUT-117).
    let unread = |live: u32| Fleet {
        accounts: vec![Account::new("unread".to_string(), AgentSoftware::Claude)],
        book: LimitBook::default(),
        live: LiveSessionCounts::from([("unread".to_string(), live)]),
        overdue: OverdueBoostSettings::default(),
    };
    let fleet = unread(1);
    let proxy = fleet.proxy(&weights, &scheduled, None);
    let first = proxy.ranked.first().expect("ranked");
    assert!(gated(first), "{first:?}");
    let no_reading = SlotAdmission::Unavailable {
        why: UnavailableReason::NoReading,
        window: GatingWindow::FiveHour,
    };
    assert_eq!(first.admission, Some(no_reading), "{first:?}");
    assert_eq!(
        fleet.local(&weights, &scheduled, 1).admissions,
        [no_reading]
    );
    let fleet = unread(2);
    let proxy = fleet.proxy(&weights, &scheduled, None);
    assert!(proxy.ranked.is_empty(), "{:?}", proxy.ranked);
    assert!(proxy.deferred.is_some());
    assert!(fleet.local(&weights, &scheduled, 1).assignments.is_empty());
}

/// The verification test of EWS8 (milestone file, `Verification`): the
/// five-hour admission stage filters before the scores and the overdue boost
/// at both selection sites, with the cap semantics of OD-10, the no-pass rule
/// by launch class (override, `Wait`, `409`), ungated bindings counted as
/// load, and slots placed one at a time.
#[tokio::test]
async fn test_admission_filters_before_the_boost_at_both_sites() {
    check_denied_boost_is_never_selected();
    check_a_denied_account_at_its_cap_is_never_a_fallback();
    check_cap_semantics();
    check_no_pass();
    check_the_override_above_the_cap_warns_and_scheduled_stays_within_it();
    check_ungated_bindings_join_the_live_set();
    check_sequential_slots();
    check_proxy_answers_409().await;
}

/// SEL-T-135 (`OD-40`, decided 2026-11-17): an account with no
/// binding window takes the configured cap at both sites, and a stale
/// reading keeps the shipped cap.
#[test]
fn test_no_binding_window_takes_the_configured_cap_at_both_sites() {
    check_no_binding_window_takes_the_configured_cap();
}

// ---------------------------------------------------------------------------
// The fail-safe cap at every binding path of the proxy host (EWS9 Notes
// 2026-11-17, the manager's direction;
// `issues/2026-11-17-the-fail-safe-cap-of-25-is-not-enforced-on-the-proxys-own-binding-paths.org`;
// `specs/Credentials-Management.md` § Five-hour admission, "Every binding
// path"; `specs/Remote-LLM-Proxy-Account-Selection.md` steps 2, 3 and 5;
// SEL-T-136, MUT-120). No account takes a new binding above its concurrency
// bound except by the reasoned interactive override (`cap_override`), and no
// hint binds an account the gate refused; the session's own continuing
// affinity is no new binding. One test per path, so the mutation that removes
// the check at one path turns exactly that test red.
// ---------------------------------------------------------------------------

/// The cap of these tests: 3, so a fixture reaches it with a few sessions.
const SMALL_CAP: u32 = 3;

fn small_cap_weights() -> PolicyWeights {
    PolicyWeights {
        max_concurrent_per_account: SMALL_CAP,
        ..fleet_weights(PolicyWeights::default().w_overdue)
    }
}

/// `capped`: an unspent 5-hour window that resets in 30 minutes, so the gate
/// admits it, and [`SMALL_CAP`] live sessions: at its bound and not refused.
fn capped() -> Spec {
    Spec {
        name: "capped",
        five_used: 0,
        five_reset_secs: 30 * 60,
        weekly_reset_hours: 5 * 24,
        live: SMALL_CAP,
    }
}

/// `free`: unspent, no load.
fn free() -> Spec {
    Spec {
        name: "free",
        five_used: 0,
        five_reset_secs: 4 * HOUR,
        weekly_reset_hours: 6 * 24,
        live: 0,
    }
}

/// `refused`: 95 % of its 5-hour window spent with 4 hours left and one live
/// session: the gate refuses it.
fn refused() -> Spec {
    Spec {
        name: "refused",
        five_used: 95,
        five_reset_secs: 4 * HOUR,
        weekly_reset_hours: 1,
        live: 1,
    }
}

/// The hints and the held set of one opening.
#[derive(Clone, Copy, Default)]
struct Opening<'a> {
    session_affinity: Option<&'a str>,
    session_affinity_live: bool,
    native_session_affinity: Option<&'a str>,
    forked_from_affinity: Option<&'a str>,
    associated_account: Option<&'a str>,
    limited: &'a [&'a str],
}

/// The proxy host's admitted order for `opening`.
fn open(fleet: &Fleet, class: LaunchClass, opening: Opening<'_>) -> AdmittedOrder {
    let weights = small_cap_weights();
    let (rotation, snapshots) = (RotationState::default(), fleet.book.snapshots());
    let limited: HashSet<String> = opening.limited.iter().map(|name| name.to_string()).collect();
    let inputs = OrderInputs {
        session_affinity: opening.session_affinity,
        session_affinity_live: opening.session_affinity_live,
        native_session_affinity: opening.native_session_affinity,
        forked_from_affinity: opening.forked_from_affinity,
        associated_account: opening.associated_account,
        ..fleet.inputs(&weights, &rotation, &limited, &snapshots, None)
    };
    candidate_order_admitted(&inputs, &site_inputs(class)).expect("order")
}

/// No entry of `order` puts a new session on `name` except the reasoned
/// override.
fn never_bound_except_by_the_override(order: &AdmittedOrder, name: &str, path: &str) {
    assert!(
        order.ranked.iter().all(|ranked| ranked.name != name
            || matches!(
                ranked.reason,
                SelectionReason::CapOverride
                    | SelectionReason::FiveHourOverride
                    | SelectionReason::WeeklyOverride
            )),
        "the {path} bound a new session on {name} above its bound or past its refusal: {:?}",
        order.ranked
    );
}

/// The scored selection (step 4) never places an account at its bound: a
/// scheduled opening with only `capped` waits on the cap, and an interactive
/// one goes above it only with `cap_override` and its warning, logged at
/// WARN; both sites decide alike through the library.
#[test]
fn test_failsafe_cap_holds_at_the_scored_selection() {
    let fleet = Fleet::record(&[capped()]);
    let (scheduled, logged) =
        warnings_while(|| open(&fleet, LaunchClass::Scheduled, Opening::default()));
    never_bound_except_by_the_override(&scheduled, "capped", "scored selection");
    assert!(scheduled.ranked.is_empty(), "{:?}", scheduled.ranked);
    let wait = scheduled.deferred.clone().expect("a scheduled opening waits on the cap");
    assert_eq!(wait.cause, ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE);
    assert_eq!(wait.account_name, "capped");
    assert_eq!(
        wait.retry_after_ms,
        ah_credentials::CONCURRENCY_CAP_RETRY_MS
    );
    assert!(logged.is_empty(), "a wait is no override: {logged}");

    let (interactive, logged) =
        warnings_while(|| open(&fleet, LaunchClass::Interactive, Opening::default()));
    let first = interactive.ranked.first().expect("an interactive opening is never refused");
    assert_eq!(first.name, "capped");
    assert_eq!(first.reason, SelectionReason::CapOverride, "{first:?}");
    assert_eq!(first.reason.as_str(), "cap_override");
    let overridden = first.admission.expect("the override's outcome");
    assert_eq!(
        overridden,
        SlotAdmission::CapOverridden {
            live_sessions: SMALL_CAP,
            bound: SMALL_CAP,
            window: GatingWindow::FiveHour,
        }
    );
    let line = logged
        .lines()
        .find(|line| line.contains("overriding"))
        .unwrap_or_else(|| panic!("the cap override was not logged at WARN: {logged:?}"));
    assert!(
        line.contains("WARN") && line.contains("cap_override"),
        "{line}"
    );
    assert!(
        line.contains(&overridden.warning().expect("a warning")),
        "{line}"
    );
    assert_eq!(interactive.ranked.len(), 1, "{:?}", interactive.ranked);

    // The local site: the library places nothing at the bound, and its
    // no-bound-left outcome is the proxy's.
    let weights = small_cap_weights();
    let candidates =
        candidates_with_live_counts(&fleet.accounts, &fleet.live, &fleet.book.snapshots());
    for (class, proxy) in [
        (LaunchClass::Scheduled, &scheduled),
        (LaunchClass::Interactive, &interactive),
    ] {
        let local = fleet.local(&weights, &site_inputs(class), 1);
        assert!(
            local.assignments.is_empty() && local.deferred.is_none(),
            "{local:?}"
        );
        match ah_credentials::bound_exhausted_outcome(
            &candidates,
            &[false],
            &[1],
            &weights,
            &site_inputs(class),
            now(),
        ) {
            Some(ah_credentials::BoundExhausted::Wait(local_wait)) => {
                assert_eq!(Some(local_wait), proxy.deferred, "site parity of the wait");
            }
            Some(ah_credentials::BoundExhausted::Override { index, admission }) => {
                assert_eq!(candidates[index].account.name, proxy.ranked[0].name);
                assert_eq!(Some(admission), proxy.ranked[0].admission, "site parity");
            }
            None => panic!("no outcome for {class:?}"),
        }
    }
}

/// The step-5 load fallback never binds an account at its bound: with
/// `capped` at its bound and `resting` backed off (no candidate of the scored
/// selection) but below its bound, the fallback binds `resting` and never
/// `capped`. A held (limited) account is no way around the cap: with `capped`
/// at its bound and `spare` held, a scheduled opening waits on the cap rather
/// than starting on `spare`; with `spare` alone it is the last resort. An
/// account at the shipped cap of 2 because its reading is stale is not a
/// fallback either: a scheduled opening waits.
#[test]
fn test_failsafe_cap_holds_at_the_load_fallback() {
    let mut fleet = Fleet::record(&[
        capped(),
        Spec {
            name: "resting",
            ..free()
        },
    ]);
    fleet.accounts[1].telemetry.next_verify_after = Some(now() + chrono::Duration::hours(1));
    for class in [LaunchClass::Scheduled, LaunchClass::Interactive] {
        let order = open(&fleet, class, Opening::default());
        never_bound_except_by_the_override(&order, "capped", "load fallback");
        assert_eq!(names(&order.ranked), ["resting"], "{class:?}");
        assert_eq!(order.ranked[0].reason, SelectionReason::LoadFallback);
    }

    let held = Fleet::record(&[
        capped(),
        Spec {
            name: "spare",
            ..free()
        },
    ]);
    let order = open(
        &held,
        LaunchClass::Scheduled,
        Opening {
            limited: &["spare"],
            ..Opening::default()
        },
    );
    never_bound_except_by_the_override(&order, "capped", "load fallback");
    assert!(order.ranked.is_empty(), "{:?}", order.ranked);
    assert_eq!(
        order.deferred.map(|wait| wait.cause),
        Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE)
    );
    let alone = Fleet::record(&[Spec {
        name: "spare",
        ..free()
    }]);
    let order = open(
        &alone,
        LaunchClass::Scheduled,
        Opening {
            limited: &["spare"],
            ..Opening::default()
        },
    );
    assert_eq!(names(&order.ranked), ["spare"]);
    assert_eq!(order.ranked[0].reason, SelectionReason::LoadFallback);

    let stale = Fleet::record_at(
        &[Spec {
            name: "stale",
            live: 2,
            ..free()
        }],
        NOW_SECS - 20 * 60,
    );
    let order = open(&stale, LaunchClass::Scheduled, Opening::default());
    never_bound_except_by_the_override(&order, "stale", "load fallback");
    assert_eq!(
        order.deferred.map(|wait| wait.cause),
        Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE)
    );
}

/// The proxy's affinity record (step 2) puts no NEW session on an account at
/// its bound or one the gate refused: the opening spills to the scored
/// selection. A reopening of the AH session whose capture session is still
/// live there continues that session and keeps its account.
#[test]
fn test_failsafe_cap_holds_at_the_session_affinity() {
    let fleet = Fleet::record(&[capped(), refused(), free()]);
    for target in ["capped", "refused"] {
        let order = open(
            &fleet,
            LaunchClass::Scheduled,
            Opening {
                session_affinity: Some(target),
                ..Opening::default()
            },
        );
        never_bound_except_by_the_override(&order, target, "session affinity");
        assert_eq!(order.ranked[0].name, "free", "{:?}", order.ranked);
        assert_eq!(order.ranked[0].reason, SelectionReason::Policy);

        let continuing = open(
            &fleet,
            LaunchClass::Scheduled,
            Opening {
                session_affinity: Some(target),
                session_affinity_live: true,
                ..Opening::default()
            },
        );
        assert_eq!(continuing.ranked[0].name, target);
        assert_eq!(
            continuing.ranked[0].reason,
            SelectionReason::SessionAffinity
        );
    }
}

/// The conversation record (step 2, `continues_native_session`) is a new
/// session on its account: never above its bound, never on a refused account.
#[test]
fn test_failsafe_cap_holds_at_the_native_session_affinity() {
    let fleet = Fleet::record(&[capped(), refused(), free()]);
    for target in ["capped", "refused"] {
        let order = open(
            &fleet,
            LaunchClass::Scheduled,
            Opening {
                native_session_affinity: Some(target),
                // Only the AH session's own affinity is ever continuing.
                session_affinity_live: true,
                ..Opening::default()
            },
        );
        never_bound_except_by_the_override(&order, target, "native session affinity");
        assert_eq!(order.ranked[0].name, "free", "{:?}", order.ranked);
    }
}

/// The parent's affinity record a fork child's `forked_from` names (step 2,
/// ABG-M1) is a new session on its account: never above its bound, never on
/// a refused account, though its reason is `session_affinity` and the
/// child's own AH session is live. Only the AH session's own record is ever
/// continuing.
#[test]
fn test_failsafe_cap_holds_at_the_fork_parents_affinity() {
    let fleet = Fleet::record(&[capped(), refused(), free()]);
    for target in ["capped", "refused"] {
        let order = open(
            &fleet,
            LaunchClass::Scheduled,
            Opening {
                forked_from_affinity: Some(target),
                session_affinity_live: true,
                ..Opening::default()
            },
        );
        never_bound_except_by_the_override(&order, target, "fork parent's affinity");
        assert_eq!(order.ranked[0].name, "free", "{:?}", order.ranked);
    }
    // Below its bound the parent's account binds the child, by step 2.
    let order = open(
        &fleet,
        LaunchClass::Scheduled,
        Opening {
            forked_from_affinity: Some("free"),
            ..Opening::default()
        },
    );
    assert_eq!(order.ranked[0].name, "free");
    assert_eq!(order.ranked[0].reason, SelectionReason::SessionAffinity);
}

/// The device's `associated_account` hint (step 3) is a new session on its
/// account: never above its bound, never on a refused account.
#[test]
fn test_failsafe_cap_holds_at_the_associated_account() {
    let fleet = Fleet::record(&[capped(), refused(), free()]);
    for target in ["capped", "refused"] {
        let order = open(
            &fleet,
            LaunchClass::Scheduled,
            Opening {
                associated_account: Some(target),
                session_affinity_live: true,
                ..Opening::default()
            },
        );
        never_bound_except_by_the_override(&order, target, "associated account");
        assert_eq!(order.ranked[0].name, "free", "{:?}", order.ranked);
    }
}

/// End to end through the proxy host's own selection
/// (`RegistryCredentialSource::select`): with every account at the
/// configured cap of the host's file and none refused, a scheduled opening
/// is `409 remote_proxy_admission_deferred` with cause `concurrency_cap`, and
/// an interactive one binds with `cap_override`.
#[tokio::test]
async fn test_every_account_at_its_bound_answers_409_or_overrides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(dir.path().join("credentials")),
        ..Default::default()
    };
    let registry = ah_credentials::AccountRegistry::new(config.clone());
    registry.load().await.expect("load");
    for name in ["x", "y"] {
        let account = Account::new(name.to_string(), AgentSoftware::Claude);
        registry.add_account(account.clone()).await.expect("add");
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &serde_json::json!({ "ANTHROPIC_API_KEY": format!("sk-ant-api03-fake-{name}-key") }),
            None,
            None,
        )
        .await
        .expect("write credentials");
    }
    registry.save().await.expect("save");
    let settings = dir.path().join("config.toml");
    std::fs::write(
        &settings,
        format!("[credentials.selection]\nmax-concurrent-per-account = {SMALL_CAP}\n"),
    )
    .expect("settings");
    let source =
        RegistryCredentialSource::new(Some(settings), Some(dir.path().join("credentials")));
    // Unspent windows resetting in 30 minutes: the gate admits both, so only
    // the cap binds. The selection reads the wall clock.
    let book = LimitBook::default();
    record_into(
        &book,
        &[
            Spec {
                name: "x",
                ..capped()
            },
            Spec {
                name: "y",
                ..capped()
            },
        ],
        Utc::now().timestamp(),
    );
    let live: llm_api_proxy::remote::selection::LiveBindings = ["x", "y"]
        .iter()
        .map(|name| ((AgentSoftware::Claude, name.to_string()), SMALL_CAP))
        .collect();
    let request = |launch_class| SelectionRequest {
        live: live.clone(),
        launch_class,
        ..SelectionRequest::unnamed(AgentSoftware::Claude)
    };
    let error = source
        .select(&request(LaunchClass::Scheduled), &book)
        .await
        .expect_err("a scheduled opening with every account at its cap waits");
    assert_eq!(error.http_status(), 409, "{error:?}");
    assert_eq!(error.code(), "remote_proxy_admission_deferred");
    let body: serde_json::Value = serde_json::from_str(&error.json_body()).expect("json");
    assert_eq!(body["cause"], "concurrency_cap", "{body}");
    assert_eq!(body["retry_after_ms"], 60_000, "{body}");

    let selected = source
        .select(&request(LaunchClass::Interactive), &book)
        .await
        .expect("an interactive opening is never refused");
    assert_eq!(selected.reason, SelectionReason::CapOverride);
}
