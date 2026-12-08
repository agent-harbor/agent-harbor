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

/// Spend Circuit-Breakers M5: an approved top-up raises the ceiling every
/// decision of the gate weighs, and the approval transaction refuses, writing
/// nothing, a top-up that leaves the window tripped, one over the approver's
/// envelope, and a second approval of the same pause.
#[tokio::test]
async fn an_approved_top_up_raises_the_ceiling_and_the_transaction_guards_it() {
    use ah_local_db::{
        BudgetApproval, BudgetApprovalOutcome, BudgetCeilingBase, SpendApprovalUnit,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let (database, gate) = gate_in(dir.path(), role_branch_cap(700_000)).await;
    // Two turns: $0.80 against a $0.70 cap, tripped.
    settle(&gate, "req-1").await;
    let tripped = settle(&gate, "req-2").await;
    assert_eq!(
        tripped.breakers.len(),
        1,
        "the second turn arms the breaker"
    );
    assert!(matches!(
        gate.admit(&request(None), NOW_MS).await.expect("admission"),
        TurnAdmission::Refused { .. }
    ));

    let store = SpendLedgerStore::new(database.pool());
    let key = gate
        .scopes()
        .rollup_key(
            SpendScopeKind::Role,
            ROLE,
            SpendWindowKind::PerBranch,
            NOW_MS,
        )
        .expect("the branch window");
    let approval = |delta: u64, envelope: Option<u64>, at: i64| BudgetApproval {
        org_id: "org-gate".to_string(),
        team_id: None,
        key: key.clone(),
        unit: SpendApprovalUnit::Usd,
        delta,
        ceiling: BudgetCeilingBase::Policy(700_000),
        hard_limit_percent: 100,
        tripped_at_ms: NOW_MS,
        ancestors: Vec::new(),
        ancestor_top_ups: Vec::new(),
        approved_by_user_id: Some("user-maria".to_string()),
        approved_by_person_id: Some("maria".to_string()),
        envelope_microdollars: envelope,
        month_start_ms: SpendWindowKind::Monthly.window_start_ms(NOW_MS),
        reason: None,
        created_at_ms: at,
    };

    // +$0.10 leaves $0.80 spent at a $0.80 ceiling: still tripped.
    assert_eq!(
        store
            .approve_budget(&approval(100_000, None, NOW_MS + 1))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::StillTripped {
            spent: 800_000,
            new_limit: 800_000
        }
    );
    // +$0.50 against a $0.40 envelope.
    assert!(matches!(
        store
            .approve_budget(&approval(500_000, Some(400_000), NOW_MS + 2))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::EnvelopeExceeded {
            used_before: 0,
            envelope: 400_000,
            charge: 500_000
        }
    ));
    assert_eq!(
        store.override_totals("org-gate", &key).await.expect("totals"),
        (0, 0)
    );
    assert!(matches!(
        gate.admit(&request(None), NOW_MS).await.expect("admission"),
        TurnAdmission::Refused { .. }
    ));

    // +$0.50 within a $1.00 envelope: the ceiling is $1.20 and the next
    // turn ($0.40 more) is admitted.
    let approved = store
        .approve_budget(&approval(500_000, Some(1_000_000), NOW_MS + 3))
        .await
        .expect("approval");
    assert!(
        matches!(
            approved,
            BudgetApprovalOutcome::Approved {
                new_limit: 1_200_000,
                spent: 800_000,
                ..
            }
        ),
        "{approved:?}"
    );
    assert_eq!(
        store.override_totals("org-gate", &key).await.expect("totals"),
        (500_000, 0)
    );
    assert_eq!(
        gate.effective_limits(NOW_MS).await.expect("limits")[0].usd_microdollars,
        Some(1_200_000)
    );
    assert!(matches!(
        gate.admit(&request(None), NOW_MS).await.expect("admission"),
        TurnAdmission::Admitted { .. }
    ));
    // A second approver of the same pause is refused.
    assert_eq!(
        store
            .approve_budget(&approval(500_000, None, NOW_MS + 4))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::AlreadyApproved
    );
    // The breaker was disarmed: the next turn reaches the raised ceiling
    // ($1.20 spent) and arms it, and signals, again.
    let third = settle(&gate, "req-3").await;
    assert_eq!(third.breakers.len(), 1, "the raised ceiling trips again");
    assert_eq!(third.breakers[0].utilization.limit, 1_200_000);
}

/// Spend Circuit-Breakers M5 round D: an approval raises an ancestor ceiling
/// only with an explicit top-up of its level, which the transaction checks
/// against the ceiling in force. The branch's role cap ($0.70) and the
/// organization's daily cap ($0.75) both stand below the $0.80 spent:
///
/// - the tripped cap alone is refused, naming the organization level and
///   its smallest top-up ($0.050001), and writes nothing;
/// - a top-up of a level with no ceiling (the campaign), or of one that
///   would not trip again (the organization's tokens), is refused;
/// - +$0.50 on the branch with +$0.10 on the organization writes two rows of
///   one approval, raises both ceilings the gate weighs, and charges the
///   approver's envelope the larger top-up, not the sum.
#[tokio::test]
async fn an_approval_raises_each_ancestor_ceiling_with_its_own_top_up() {
    use ah_local_db::{
        BudgetAncestorCeiling, BudgetAncestorGap, BudgetAncestorTopUp, BudgetApproval,
        BudgetApprovalOutcome, BudgetCeilingBase, SpendApprovalUnit,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let org_daily = SpendLimit {
        scope_kind: SpendScopeKind::Org,
        scope_id: "org-gate".to_string(),
        window: SpendWindowKind::Daily,
        usd_microdollars: Some(750_000),
        tokens: Some(10_000_000),
        soft_warn_percent: 80,
        hard_limit_percent: 100,
    };
    let (database, gate) = gate_in(dir.path(), role_branch_cap(700_000)).await;
    let gate = SpendGate::new(
        database.pool().clone(),
        Arc::new(PriceTable::builtin().expect("the built-in price table")),
        SpendEnforcerPolicy::default(),
        vec![role_branch_cap(700_000), org_daily.clone()],
        gate.scopes().clone(),
    );
    settle(&gate, "req-1").await;
    settle(&gate, "req-2").await;

    let store = SpendLedgerStore::new(database.pool());
    let scopes = gate.scopes().clone();
    let branch = scopes
        .rollup_key(
            SpendScopeKind::Role,
            ROLE,
            SpendWindowKind::PerBranch,
            NOW_MS,
        )
        .expect("the branch window");
    let org = scopes
        .rollup_key(
            SpendScopeKind::Org,
            "org-gate",
            SpendWindowKind::Daily,
            NOW_MS,
        )
        .expect("the org window");
    let ancestors = vec![
        BudgetAncestorCeiling {
            level: SpendScopeKind::Org,
            key: org.clone(),
            unit: SpendApprovalUnit::Usd,
            policy_cap: 750_000,
            hard_limit_percent: 100,
        },
        BudgetAncestorCeiling {
            level: SpendScopeKind::Org,
            key: org.clone(),
            unit: SpendApprovalUnit::Tokens,
            policy_cap: 10_000_000,
            hard_limit_percent: 100,
        },
    ];
    let approval =
        |top_ups: Vec<BudgetAncestorTopUp>, envelope: Option<u64>, at: i64| BudgetApproval {
            org_id: "org-gate".to_string(),
            team_id: None,
            key: branch.clone(),
            unit: SpendApprovalUnit::Usd,
            delta: 500_000,
            ceiling: BudgetCeilingBase::Policy(700_000),
            hard_limit_percent: 100,
            tripped_at_ms: NOW_MS,
            ancestors: ancestors.clone(),
            ancestor_top_ups: top_ups,
            approved_by_user_id: Some("user-maria".to_string()),
            approved_by_person_id: Some("maria".to_string()),
            envelope_microdollars: envelope,
            month_start_ms: SpendWindowKind::Monthly.window_start_ms(NOW_MS),
            reason: None,
            created_at_ms: at,
        };
    let top_up = |level, unit, delta| BudgetAncestorTopUp {
        level,
        unit,
        amount: ah_local_db::BudgetTopUpAmount::Add(delta),
    };
    // What every refusal must leave as it was: no top-up of either window.
    let untouched = || async {
        assert_eq!(
            store.override_totals("org-gate", &branch).await.expect("totals"),
            (0, 0)
        );
        assert_eq!(
            store.override_totals("org-gate", &org).await.expect("totals"),
            (0, 0)
        );
    };

    // The tripped cap alone: the organization would trip again.
    assert_eq!(
        store
            .approve_budget(&approval(Vec::new(), None, NOW_MS + 1))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::AncestorTopUpsRequired {
            gaps: vec![BudgetAncestorGap {
                level: SpendScopeKind::Org,
                unit: SpendApprovalUnit::Usd,
                minimum: Some(50_001),
            }],
            ceilings: vec![ah_local_db::BudgetCeilingGap {
                level: SpendScopeKind::Org,
                key: org.clone(),
                unit: SpendApprovalUnit::Usd,
                minimum: Some(50_001),
            }],
        }
    );
    // One microdollar short of the minimum is refused the same way.
    assert!(matches!(
        store
            .approve_budget(&approval(
                vec![top_up(SpendScopeKind::Org, SpendApprovalUnit::Usd, 50_000)],
                None,
                NOW_MS + 2
            ))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::AncestorTopUpsRequired { .. }
    ));
    // A level with no ceiling, and a unit that would not trip again.
    assert_eq!(
        store
            .approve_budget(&approval(
                vec![
                    top_up(SpendScopeKind::Org, SpendApprovalUnit::Usd, 100_000),
                    top_up(SpendScopeKind::Campaign, SpendApprovalUnit::Usd, 100_000),
                ],
                None,
                NOW_MS + 3
            ))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::TopUpNotRequired {
            level: SpendScopeKind::Campaign,
            unit: SpendApprovalUnit::Usd,
            bound: false,
        }
    );
    assert_eq!(
        store
            .approve_budget(&approval(
                vec![
                    top_up(SpendScopeKind::Org, SpendApprovalUnit::Usd, 100_000),
                    top_up(SpendScopeKind::Org, SpendApprovalUnit::Tokens, 1_000),
                ],
                None,
                NOW_MS + 4
            ))
            .await
            .expect("approval"),
        BudgetApprovalOutcome::TopUpNotRequired {
            level: SpendScopeKind::Org,
            unit: SpendApprovalUnit::Tokens,
            bound: true,
        }
    );
    untouched().await;

    // +$0.50 and +$0.10 under a $0.55 envelope: the sum ($0.60) would not
    // fit, the larger top-up does.
    let approved = store
        .approve_budget(&approval(
            vec![top_up(SpendScopeKind::Org, SpendApprovalUnit::Usd, 100_000)],
            Some(550_000),
            NOW_MS + 5,
        ))
        .await
        .expect("approval");
    let BudgetApprovalOutcome::Approved {
        override_id,
        new_limit,
        ancestors: raised,
        envelope_charge,
        ..
    } = approved
    else {
        panic!("approved: {approved:?}");
    };
    assert_eq!(new_limit, 1_200_000);
    assert_eq!(envelope_charge, 500_000);
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert_eq!(
        (
            raised[0].level,
            raised[0].delta,
            raised[0].new_limit,
            raised[0].spent
        ),
        (SpendScopeKind::Org, 100_000, 850_000, 800_000)
    );
    assert_ne!(
        raised[0].override_id, override_id,
        "each ceiling has its own row"
    );
    assert_eq!(
        store.override_totals("org-gate", &branch).await.expect("totals"),
        (500_000, 0)
    );
    assert_eq!(
        store.override_totals("org-gate", &org).await.expect("totals"),
        (100_000, 0)
    );
    assert_eq!(
        store
            .approved_usd_microdollars_since(
                "org-gate",
                "maria",
                SpendWindowKind::Monthly.window_start_ms(NOW_MS)
            )
            .await
            .expect("envelope"),
        500_000,
        "the envelope is charged the larger top-up"
    );
    let limits = gate.effective_limits(NOW_MS).await.expect("limits");
    assert_eq!(limits[0].usd_microdollars, Some(1_200_000));
    assert_eq!(limits[1].usd_microdollars, Some(850_000));
    assert_eq!(
        limits[1].tokens,
        Some(10_000_000),
        "the token cap is not raised"
    );
    assert!(matches!(
        gate.admit(&request(None), NOW_MS).await.expect("admission"),
        TurnAdmission::Admitted { .. }
    ));
}

/// Spend Circuit-Breakers M5 round C: `SpendLedgerStore::window_shares`
/// returns exactly the turns of a tripped calendar window, grouped by session
/// and model, the turns whose rollups make up that window's row. A role's
/// monthly window takes the role's turns of that month only: not the
/// previous month's last millisecond, not the next month's first, and not
/// another role's.
#[tokio::test]
async fn window_shares_are_the_turns_of_the_tripped_window() {
    use ah_domain_types::spend::SpendTurnUsage;
    use ah_local_db::SpendTurn;
    let dir = tempfile::tempdir().expect("tempdir");
    let database =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("the spend ledger database opens and migrates");
    let store = SpendLedgerStore::new(database.pool());
    let month = SpendWindowKind::Monthly.window_start_ms(NOW_MS);
    let next_month = SpendWindowKind::Monthly.window_start_ms(month + 32 * 86_400_000);
    let turn =
        |session: &str, role: &str, model: &str, at: i64, request: &str, cost: u64| SpendTurn {
            scopes: SpendTurnScopes {
                org_id: "org-gate".to_string(),
                team_id: None,
                campaign_id: None,
                session_id: session.to_string(),
                role: role.to_string(),
            },
            request_id: request.to_string(),
            provider: "anthropic".to_string(),
            model: model.to_string(),
            credential_account: None,
            usage: SpendTurnUsage {
                uncached_input: 100,
                cache_write_1h: 10,
                output: 5,
                ..SpendTurnUsage::default()
            },
            cost_microdollars: Some(cost),
            recorded_at_ms: at,
        };
    for spend in [
        turn("a", ROLE, "m1", month, "r1", 1),
        turn("a", ROLE, "m1", next_month - 1, "r2", 2),
        turn("a", ROLE, "m2", month + 5, "r3", 4),
        turn("b", ROLE, "m1", month + 6, "r4", 8),
        // Outside: the month before, the month after, another role.
        turn("a", ROLE, "m1", month - 1, "r5", 16),
        turn("a", ROLE, "m1", next_month, "r6", 32),
        turn("c", "reviewer", "m1", month + 7, "r7", 64),
    ] {
        store.record_turn(&spend).await.expect("the turn is recorded");
    }
    let key = SpendTurnScopes {
        org_id: "org-gate".to_string(),
        team_id: None,
        campaign_id: None,
        session_id: "a".to_string(),
        role: ROLE.to_string(),
    }
    .rollup_key(SpendScopeKind::Role, ROLE, SpendWindowKind::Monthly, NOW_MS)
    .expect("the role's monthly window");
    let shares = store.window_shares("org-gate", &key).await.expect("the shares read");
    let summary: Vec<(String, String, u64, u64)> = shares
        .iter()
        .map(|share| {
            (
                share.session_id.clone(),
                share.model.clone(),
                share.cost_microdollars,
                share.usage.uncached_input,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("a".to_string(), "m1".to_string(), 3, 200),
            ("a".to_string(), "m2".to_string(), 4, 100),
            ("b".to_string(), "m1".to_string(), 8, 100),
        ]
    );
    // The window's rollup row is the sum of exactly these turns.
    let rollup = store.rollup("org-gate", &key).await.expect("rollup").expect("row");
    assert_eq!(rollup.spent_microdollars, 15);
    assert_eq!(shares[0].usage.cache_write_1h, 20);
}

/// Two caps on one scope-window: the task's own ceiling (a token cap on the
/// task's `campaign` row, tripping at 100%) and the policy's `per_campaign`
/// USD cap (warning at 70%, tripping at 90%). A turn that spends the token
/// ceiling is refused by it, and the breaker of the refusal carries the token
/// ceiling's thresholds: the policy cap shares the scope and window but caps
/// another unit, and it has not tripped.
#[tokio::test]
async fn the_refused_breaker_carries_the_thresholds_of_the_cap_that_refused() {
    use ah_domain_types::spend::SpendUnit;
    const TASK: &str = "task-ceiling";
    let dir = tempfile::tempdir().expect("tempdir");
    let database =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("the spend ledger database opens and migrates");
    let campaign_cap =
        |usd_microdollars, tokens, soft_warn_percent, hard_limit_percent| SpendLimit {
            scope_kind: SpendScopeKind::Campaign,
            scope_id: TASK.to_string(),
            window: SpendWindowKind::PerCampaign,
            usd_microdollars,
            tokens,
            soft_warn_percent,
            hard_limit_percent,
        };
    let gate = SpendGate::new(
        database.pool().clone(),
        Arc::new(PriceTable::builtin().expect("the built-in price table")),
        SpendEnforcerPolicy::default(),
        vec![
            // The policy's cap comes first, so a lookup by scope and window
            // alone would find it.
            campaign_cap(Some(100_000_000), None, 70, 90),
            campaign_cap(None, Some(120_000), 80, 100),
        ],
        SpendTurnScopes {
            org_id: "org-gate".to_string(),
            team_id: None,
            campaign_id: Some(TASK.to_string()),
            session_id: SESSION.to_string(),
            role: ROLE.to_string(),
        },
    );
    // One turn of 120,000 tokens (400,000 microdollars, 0.4% of the USD cap).
    let settled = settle(&gate, "req-ceiling-1").await;
    assert!(settled.recorded, "the turn is recorded");

    let admission = gate.admit(&request(None), NOW_MS).await.expect("the gate reads the ledger");
    let refusal = admission.refusal().expect("the spent token ceiling refuses the next turn");
    let SpendRefusal::BudgetExhausted(utilization) = refusal else {
        panic!("a tripped cap is budget_exhausted: {refusal:?}");
    };
    assert_eq!(
        (utilization.unit, utilization.limit, utilization.spent),
        (SpendUnit::Tokens, 120_000, 120_000),
        "the token ceiling refused"
    );
    let breaker = gate.refused_breaker(refusal).expect("a tripped cap is a breaker");
    assert_eq!(
        (breaker.soft_warn_percent, breaker.hard_limit_percent),
        (80, 100),
        "the trip carries the thresholds of the cap that refused, not the policy cap's"
    );
}
