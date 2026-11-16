// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The turn gate over a real on-disk SQLite spend ledger
//! (`ah_local_db::Database` migrated by the crate itself, its real
//! `SpendLedgerStore` and the built-in price table). No mock or fake stands in
//! for any of them: the tests read the exact microdollars the ledger records.
//!
//! Prices used, from `crates/ah-llm-cost/data/price-table.toml`
//! (`claude-sonnet-5-5`, no long-context tier): $2.00 per million uncached
//! input tokens and $10.00 per million output tokens. So one microdollar per
//! token of input times two, and ten per output token: a turn of 100,000
//! uncached input and 20,000 output tokens costs exactly 400,000 microdollars.

use std::sync::Arc;

use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
use ah_llm_cost::{
    PriceTable, SpendEnforcerPolicy, SpendLimit, SpendNotice, SpendRefusal,
    SubscriptionWindowReading, TurnAdmission, TurnRequest, UsageBreakdown,
};
use ah_local_db::{Database, PoolConfig, SpendLedgerStore, SpendTurnScopes};
use ah_spend_gate::{SettledTurn, SpendGate, refusal_body};

const MODEL: &str = "claude-sonnet-5-5";
const SESSION: &str = "ses-gate";
const ROLE: &str = "implementer";
const NOW_MS: i64 = 1_800_000_000_000;

/// One turn of 100,000 uncached input and 20,000 output tokens: 400,000
/// microdollars.
fn turn_usage() -> UsageBreakdown {
    UsageBreakdown {
        uncached_input: 100_000,
        output: 20_000,
        ..UsageBreakdown::default()
    }
}

/// A USD cap of `limit_microdollars` on the role's spend in this branch, which
/// warns at 80% and trips at 100%.
fn role_branch_cap(limit_microdollars: u64) -> SpendLimit {
    SpendLimit {
        scope_kind: SpendScopeKind::Role,
        scope_id: ROLE.to_string(),
        window: SpendWindowKind::PerBranch,
        usd_microdollars: Some(limit_microdollars),
        tokens: None,
        soft_warn_percent: 80,
        hard_limit_percent: 100,
    }
}

fn request(subscription: Option<&SubscriptionWindowReading>) -> TurnRequest<'_> {
    TurnRequest {
        model: MODEL,
        prompt_tokens: 100_000,
        on: None,
        subscription,
    }
}

/// A gate over a fresh database file in `dir`, for one session of the role.
async fn gate_in(dir: &std::path::Path, limit: SpendLimit) -> (Database, SpendGate) {
    let database = Database::open_sqlite_path(&dir.join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("the spend ledger database opens and migrates");
    let scopes = SpendTurnScopes {
        org_id: "org-gate".to_string(),
        team_id: None,
        campaign_id: None,
        session_id: SESSION.to_string(),
        role: ROLE.to_string(),
    };
    let gate = SpendGate::new(
        database.pool().clone(),
        Arc::new(PriceTable::builtin().expect("the built-in price table")),
        SpendEnforcerPolicy::default(),
        vec![limit],
        scopes,
    );
    (database, gate)
}

async fn settle(gate: &SpendGate, request_id: &str) -> ah_spend_gate::Settlement {
    gate.settle(
        &request(None),
        &SettledTurn {
            request_id,
            provider: "anthropic",
            credential_account: None,
            usage: turn_usage(),
            recorded_at_ms: NOW_MS,
        },
    )
    .await
    .expect("the turn settles")
}

/// The gate warns once per crossing and arms the breaker once, and a turn
/// admitted under 100% settles into the trip that refuses the next turn.
#[tokio::test]
async fn settle_warns_once_arms_once_and_refuses_the_next_turn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (database, gate) = gate_in(dir.path(), role_branch_cap(1_000_000)).await;

    let first = settle(&gate, "req-1").await;
    assert!(first.recorded);
    assert_eq!(first.cost_microdollars, Some(400_000));
    assert!(
        first.warnings.is_empty() && first.breakers.is_empty(),
        "40% warns nothing"
    );

    let second = settle(&gate, "req-2").await;
    assert_eq!(second.cost_microdollars, Some(400_000));
    assert_eq!(second.warnings.len(), 1, "80% is the first soft crossing");
    assert_eq!(second.warnings[0].utilization.spent, 800_000);
    assert!(second.breakers.is_empty(), "80% does not arm the breaker");

    // A replayed request is recorded once: no second entry, no event.
    let replay = settle(&gate, "req-2").await;
    assert!(!replay.recorded);
    assert!(replay.warnings.is_empty() && replay.breakers.is_empty());

    // The third turn is admitted at 80% (a soft notice), and settles to 120%:
    // the warning was already emitted for this window, the breaker trips now.
    let admitted = gate
        .admit(&request(None), NOW_MS)
        .await
        .expect("the admission reads the ledger");
    match admitted {
        TurnAdmission::Admitted { notices } => assert!(
            notices.iter().any(|notice| matches!(notice, SpendNotice::SoftWarning(_))),
            "80% is admitted with a soft warning: {notices:?}"
        ),
        other => panic!("80% must be admitted, got {other:?}"),
    }
    let third = settle(&gate, "req-3").await;
    assert!(
        third.warnings.is_empty(),
        "the 80% warning is not emitted twice"
    );
    assert_eq!(third.breakers.len(), 1, "120% arms the breaker once");
    assert_eq!(third.breakers[0].utilization.spent, 1_200_000);

    // The next turn is refused before it goes upstream, naming the scope,
    // window, unit, limit and spent amount.
    let refused = gate
        .admit(&request(None), NOW_MS)
        .await
        .expect("the admission reads the ledger");
    let refusal = refused.refusal().expect("120% refuses the next turn").clone();
    let body = refusal_body(&refusal, SESSION, None);
    let error = &body["error"];
    assert_eq!(error["type"], "budget_circuit_breaker_tripped");
    assert_eq!(error["code"], "budget_exhausted");
    assert_eq!(error["scope"], "role:implementer");
    assert_eq!(error["window"], "per_branch");
    assert_eq!(error["unit"], "usd");
    assert_eq!(error["limit"], 1.0);
    assert_eq!(error["spent"], 1.2);
    assert_eq!(error["sessionId"], SESSION);

    // The breaker row is armed and the ledger counts exactly three turns.
    let store = SpendLedgerStore::new(database.pool());
    let key = gate
        .scopes()
        .rollup_key(
            SpendScopeKind::Role,
            ROLE,
            SpendWindowKind::PerBranch,
            NOW_MS,
        )
        .expect("the per-branch key");
    let row = store
        .rollup("org-gate", &key)
        .await
        .expect("the rollup reads")
        .expect("the role's per-branch row exists");
    assert_eq!(row.spent_microdollars, 1_200_000);
    assert_eq!(row.spent_tokens, 3 * 120_000);
    assert_eq!(row.last_warned_percent, 80);
    assert_eq!(row.breaker_tripped_at_ms, Some(NOW_MS));
}

/// Under a cap the turns never reach, every turn is admitted and no event is
/// emitted: the negative control of the trip above.
#[tokio::test]
async fn a_cap_the_turns_do_not_reach_admits_every_turn_silently() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_database, gate) = gate_in(dir.path(), role_branch_cap(10_000_000)).await;
    for index in 0..3 {
        let settled = settle(&gate, &format!("req-wide-{index}")).await;
        assert!(settled.warnings.is_empty() && settled.breakers.is_empty());
        let admitted = gate
            .admit(&request(None), NOW_MS)
            .await
            .expect("the admission reads the ledger");
        assert!(
            admitted.is_admitted(),
            "turn {index} is admitted under the cap"
        );
    }
}

/// An unpriced model under a USD cap is refused before it is sent, and the
/// refusal names the model.
#[tokio::test]
async fn an_unpriced_model_is_refused_under_a_usd_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_database, gate) = gate_in(dir.path(), role_branch_cap(1_000_000)).await;
    let unpriced = TurnRequest {
        model: "no-such-model-9",
        prompt_tokens: 10,
        on: None,
        subscription: None,
    };
    let admission = gate.admit(&unpriced, NOW_MS).await.expect("the admission reads the ledger");
    match admission.refusal() {
        Some(SpendRefusal::UnpricedModelUnderUsdBudget { model, .. }) => {
            assert_eq!(model, "no-such-model-9");
        }
        other => panic!("an unpriced model under a USD cap is refused, got {other:?}"),
    }
}

/// `active_warning` reports a scope only inside its soft band, from
/// `soft_warn_percent` up to (not including) `hard_limit_percent`, and of
/// several in the band the most used one, with what is left of each of its
/// caps (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 2). Pure over
/// the rows it is handed: no ledger is read.
#[test]
fn active_warning_reports_the_most_used_scope_in_its_soft_band_only() {
    use ah_llm_cost::ScopeSpend;
    use ah_spend_gate::active_warning;

    let limit =
        |kind: SpendScopeKind, id: &str, usd: Option<u64>, tokens: Option<u64>| SpendLimit {
            scope_kind: kind,
            scope_id: id.to_string(),
            window: SpendWindowKind::Daily,
            usd_microdollars: usd,
            tokens,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
        };
    let spent = |kind: SpendScopeKind, id: &str, usd: u64, tokens: u64| ScopeSpend {
        scope_kind: kind,
        scope_id: id.to_string(),
        window: SpendWindowKind::Daily,
        spent_microdollars: usd,
        spent_tokens: tokens,
    };
    let role = limit(
        SpendScopeKind::Role,
        ROLE,
        Some(10_000_000),
        Some(1_000_000),
    );
    let org = limit(SpendScopeKind::Org, "org", None, Some(10_000_000));
    let limits = [role.clone(), org.clone()];

    // 79.99% of the role's tokens: below the band, no warning.
    assert_eq!(
        active_warning(&limits, &[spent(SpendScopeKind::Role, ROLE, 0, 799_999)]),
        None
    );

    // Exactly 80%: the warning names the scope, the window and both caps'
    // remainders.
    let warning = active_warning(
        &limits,
        &[spent(SpendScopeKind::Role, ROLE, 2_500_000, 800_000)],
    )
    .expect("80% is in the band");
    assert_eq!(warning.scope, format!("role:{ROLE}"));
    assert_eq!(warning.window, "daily");
    assert_eq!(warning.used_percent, 80.0);
    assert_eq!(warning.remaining_tokens, Some(200_000));
    assert_eq!(warning.remaining_usd, Some(7.5));

    // At the hard threshold the scope is refused, not warned about; the org,
    // at 85%, is then the warning.
    let warning = active_warning(
        &limits,
        &[
            spent(SpendScopeKind::Role, ROLE, 0, 1_000_000),
            spent(SpendScopeKind::Org, "org", 0, 8_500_000),
        ],
    )
    .expect("the org is in its band");
    assert_eq!(warning.scope, "org");
    assert_eq!(warning.remaining_usd, None, "the org has no usd cap");

    // Both in the band: the more used one is reported.
    let warning = active_warning(
        &limits,
        &[
            spent(SpendScopeKind::Role, ROLE, 0, 950_000),
            spent(SpendScopeKind::Org, "org", 0, 8_500_000),
        ],
    )
    .expect("both are in their bands");
    assert_eq!(warning.scope, format!("role:{ROLE}"));
    assert_eq!(warning.used_percent, 95.0);

    // A row of another window does not count against the daily caps.
    let weekly = ScopeSpend {
        window: SpendWindowKind::Weekly,
        ..spent(SpendScopeKind::Role, ROLE, 0, 900_000)
    };
    assert_eq!(active_warning(&limits, &[weekly]), None);
}
