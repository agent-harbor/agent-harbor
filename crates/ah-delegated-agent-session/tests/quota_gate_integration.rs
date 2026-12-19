// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the F.13 QuotaGate against an on-disk
//! SQLite database.  Each test boots a fresh tempfile DB (NOT
//! `:memory:`, per the workspace convention), seeds an agent +
//! optional pre-existing counters, and exercises the gate through
//! the [`StoreBackedQuotaStore`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_delegated_agent_session::audit_log_reaper::{ReaperSweepStats, run_for_tenant};
use ah_delegated_agent_session::{
    BucketKind, EngagementDecision, EngagementGateway, EngagementRejectReason, InMemoryQuotaStore,
    InboundMetadata, OutboundDecision, OutboundDispatcher, OutboundReceipt, OutboundRejectReason,
    PendingOutbound, QuotaDecision, QuotaError, QuotaGate, QuotaRejectReason, QuotaStore,
    StoreBackedQuotaStore, TestAuditWriter, TestOutboundAuditWriter, TestOutboundTransport,
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgent, DelegatedAgentStatus, EngagementFilter,
    OutboundKind, OutboundPolicy, SelfReflectionScope, SessionScope, WorkspaceTemplateComponent,
};
use ah_local_db::{
    Database, DelegatedAgentsStore, NewDelegatedAgent, NewWorkspaceTemplate, PoolConfig,
};
use chrono::Utc;

// =====================================================================
// Per-test database setup
// =====================================================================

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

async fn fresh_db() -> (Database, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = dir.path().join(format!("quota_gate_{n}.sqlite"));
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default()).await.expect("open sqlite");
    (db, dir)
}

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

async fn seed_agent(
    pool: &sqlx::AnyPool,
    org_id: &str,
    rate_outbound_per_hour: u32,
    rate_outbound_per_day: u32,
    rate_outbound_per_target_per_day: u32,
    rate_inbound_per_hour: u32,
    cost_budget_per_month_usd: f64,
) -> DelegatedAgent {
    let store = DelegatedAgentsStore::new(pool);
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: org_id.into(),
            name: "tpl".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# agent\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user-1".into(),
        })
        .await
        .expect("template");
    let new_agent = NewDelegatedAgent {
        org_id: org_id.into(),
        workspace_id: "ws-1".into(),
        name: "agent-q".into(),
        purpose: "F.13 test".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp-1".into(),
        workspace_template_id: template.id,
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnActivity,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour,
        rate_outbound_per_day,
        rate_outbound_per_target_per_day,
        cost_budget_per_month_usd,
        display_name: "Q".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Detailed,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    };
    store.create_agent(&new_agent).await.expect("create agent")
}

fn sample_outbound(install: &str, body: &str) -> PendingOutbound {
    PendingOutbound {
        session_id: "sess-q".into(),
        kind: OutboundKind::Post,
        target_install_id: install.into(),
        target_reference: serde_json::json!({"account_id": "42"}),
        body: body.into(),
        body_format: ContentFormat::Markdown,
        rendering_hints: serde_json::json!({}),
        attachments: vec![],
        correlation_id: None,
    }
}

// =====================================================================
// 1. rate_outbound_per_hour_caps_with_quota_exceeded
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn rate_outbound_per_hour_caps_with_quota_exceeded() {
    let (db, _dir) = fresh_db().await;
    let agent = seed_agent(db.pool(), TENANT_A, 2, 100, 100, 100, 100.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store);
    let writer = Arc::new(TestOutboundAuditWriter::new());
    let receipt = OutboundReceipt {
        platform_message_id: "msg-1".into(),
        sent_at: Utc::now(),
        adapter_extras: serde_json::json!({}),
    };
    let transport = Arc::new(TestOutboundTransport::with_receipt(receipt));
    let dispatcher = OutboundDispatcher::new(agent.clone(), writer.clone(), transport.clone())
        .with_quota_gate(Arc::new(gate));

    // Three sequential dispatches.  First two succeed, third rejects
    // with HourlyOutboundExceeded.
    let d1 = dispatcher.dispatch(sample_outbound("install-1", "hi 1")).await;
    assert!(
        matches!(d1, OutboundDecision::Sent(_)),
        "first must Send, got {d1:?}"
    );

    let d2 = dispatcher.dispatch(sample_outbound("install-1", "hi 2")).await;
    assert!(
        matches!(d2, OutboundDecision::Sent(_)),
        "second must Send, got {d2:?}"
    );

    let d3 = dispatcher.dispatch(sample_outbound("install-1", "hi 3")).await;
    match d3 {
        OutboundDecision::Rejected(OutboundRejectReason::QuotaExceeded {
            reason: QuotaRejectReason::HourlyOutboundExceeded { limit, .. },
        }) => assert_eq!(limit, 2),
        other => panic!("expected QuotaExceeded(HourlyOutboundExceeded), got {other:?}"),
    }

    // Audit-row stream: 2 sent + 1 rejected (the rejected one routes
    // through the test writer's rejected stream via the trait
    // default).
    assert_eq!(writer.sent_entries().len(), 2);
    let rejected = writer.rejected_entries();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].reason.reason_tag(), "quota_exceeded");
}

// =====================================================================
// 2. rate_outbound_per_day_caps_with_quota_exceeded
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn rate_outbound_per_day_caps_with_quota_exceeded() {
    let (db, _dir) = fresh_db().await;
    // Per-hour is high, per-day=2 -> after 2 dispatches the 3rd
    // rejects on the daily bucket.
    let agent = seed_agent(db.pool(), TENANT_A, 100, 2, 100, 100, 100.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store);
    let writer = Arc::new(TestOutboundAuditWriter::new());
    let receipt = OutboundReceipt {
        platform_message_id: "msg-1".into(),
        sent_at: Utc::now(),
        adapter_extras: serde_json::json!({}),
    };
    let transport = Arc::new(TestOutboundTransport::with_receipt(receipt));
    let dispatcher =
        OutboundDispatcher::new(agent, writer.clone(), transport).with_quota_gate(Arc::new(gate));

    for _ in 0..2 {
        let _ = dispatcher.dispatch(sample_outbound("install-1", "hi")).await;
    }
    let d3 = dispatcher.dispatch(sample_outbound("install-1", "hi")).await;
    match d3 {
        OutboundDecision::Rejected(OutboundRejectReason::QuotaExceeded {
            reason: QuotaRejectReason::DailyOutboundExceeded { limit, .. },
        }) => assert_eq!(limit, 2),
        other => panic!("expected DailyOutboundExceeded, got {other:?}"),
    }
}

// =====================================================================
// 3. rate_outbound_per_target_per_day_caps_with_quota_exceeded
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn rate_outbound_per_target_per_day_caps_with_quota_exceeded() {
    let (db, _dir) = fresh_db().await;
    // Per-target=2 with global hour/day=100, so the per-target cap
    // is the only one that fires.
    let agent = seed_agent(db.pool(), TENANT_A, 100, 100, 2, 100, 100.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store);
    let writer = Arc::new(TestOutboundAuditWriter::new());
    let receipt = OutboundReceipt {
        platform_message_id: "msg-1".into(),
        sent_at: Utc::now(),
        adapter_extras: serde_json::json!({}),
    };
    let transport = Arc::new(TestOutboundTransport::with_receipt(receipt));
    let dispatcher =
        OutboundDispatcher::new(agent, writer.clone(), transport).with_quota_gate(Arc::new(gate));

    // All three dispatches target the same account_id=42, so the
    // 3rd hits the per-target cap.
    for _ in 0..2 {
        let _ = dispatcher.dispatch(sample_outbound("install-1", "hi")).await;
    }
    let d3 = dispatcher.dispatch(sample_outbound("install-1", "hi")).await;
    match d3 {
        OutboundDecision::Rejected(OutboundRejectReason::QuotaExceeded {
            reason:
                QuotaRejectReason::PerTargetDailyExceeded {
                    target_key, limit, ..
                },
        }) => {
            assert!(target_key.contains("account-42"), "{target_key}");
            assert_eq!(limit, 2);
        }
        other => panic!("expected PerTargetDailyExceeded, got {other:?}"),
    }

    // A DIFFERENT target should still pass.
    let mut other = sample_outbound("install-1", "hello");
    other.target_reference = serde_json::json!({"account_id": "99"});
    let d4 = dispatcher.dispatch(other).await;
    assert!(
        matches!(d4, OutboundDecision::Sent(_)),
        "other target must pass, got {d4:?}"
    );
}

// =====================================================================
// 4. cost_budget_exhausted_pauses_agent
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn cost_budget_exhausted_pauses_agent() {
    let (db, _dir) = fresh_db().await;
    // Budget=$1.00 -> 100 cents.  Add 99 cents, then the check.
    let agent = seed_agent(db.pool(), TENANT_A, 100, 100, 100, 100, 1.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store.clone());
    let now = Utc::now();
    let period = ah_delegated_agent_session::month_bucket_key(now);
    // Add 100 cents to reach the budget.
    store.add_cost_cents(&agent.org_id, &agent.id, &period, 100, now).await.unwrap();
    let d = gate.check_inbound(&agent, &agent.org_id, now).await.unwrap();
    match d {
        QuotaDecision::Reject {
            reason: QuotaRejectReason::MonthlyCostBudgetExhausted { .. },
        } => {}
        other => panic!("expected MonthlyCostBudgetExhausted, got {other:?}"),
    }

    // The persistent pause flag should have been flipped.
    let store_native = DelegatedAgentsStore::new(db.pool());
    let post = store_native.get_agent(&agent.id, &agent.org_id).await.unwrap().expect("row");
    assert!(
        post.paused_due_to_cost_budget,
        "cost-budget exhaustion must flip paused_due_to_cost_budget; got {}",
        post.paused_due_to_cost_budget
    );
}

// =====================================================================
// 4b. llm_turn_spend_shares_the_spend_ledger_and_trips_the_cost_budget
// =====================================================================

/// One turn of the agent, `cost` microdollars, settled now.
fn agent_turn(session: &str, request: &str, cost: u64) -> ah_local_db::DelegatedAgentTurn {
    ah_local_db::DelegatedAgentTurn {
        session_id: session.into(),
        request_id: request.into(),
        provider: "anthropic".into(),
        model: "claude-opus-5-5".into(),
        credential_account: None,
        usage: ah_domain_types::spend::SpendTurnUsage {
            uncached_input: 1_000,
            output: 500,
            ..Default::default()
        },
        cost_microdollars: Some(cost),
        recorded_at_ms: Utc::now().timestamp_millis(),
    }
}

/// Spend-Circuit-Breakers M2: a delegated agent's LLM turns are recorded in
/// the fleet-wide spend ledger (the same `spend_ledger_entries` and
/// `spend_window_rollups` coding sessions write), and the monthly cost budget
/// reads them from there: a replay is counted once, cents are rounded up, the
/// pre-ledger cents ledger still counts, and reaching the budget pauses the
/// agent.
#[tokio::test(flavor = "multi_thread")]
async fn llm_turn_spend_shares_the_spend_ledger_and_trips_the_cost_budget() {
    let (db, _dir) = fresh_db().await;
    // Budget $1.00 -> 100 cents.
    let agent = seed_agent(db.pool(), TENANT_A, 100, 100, 100, 100, 1.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store.clone());
    let now = Utc::now();
    let period = ah_delegated_agent_session::month_bucket_key(now);

    // 60.0001 cents: counted as 61, rounded up.
    let first = agent_turn("sess-q", "req-1", 600_001);
    let d = gate.record_llm_turn(&agent, &agent.org_id, &first, now).await.unwrap();
    assert!(d.is_allowed(), "61 of 100 cents is under budget: {d:?}");
    assert_eq!(
        store.read_cost_total_cents(&agent.org_id, &agent.id, &period).await.unwrap(),
        61
    );
    // The turn is in the shared ledger, under the agent's campaign.
    let ledger = ah_local_db::SpendLedgerStore::new(db.pool());
    let entries = ledger.session_entries(&agent.org_id, "sess-q").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].turn.scopes.campaign_id.as_deref(),
        Some(ah_local_db::delegated_agent_spend_campaign(&agent.id).as_str())
    );
    assert_eq!(
        entries[0].turn.scopes.role,
        ah_local_db::DELEGATED_AGENT_SPEND_ROLE
    );
    assert_eq!(entries[0].turn.cost_microdollars, Some(600_001));

    // A replay of the same request adds nothing.
    let d = gate.record_llm_turn(&agent, &agent.org_id, &first, now).await.unwrap();
    assert!(d.is_allowed(), "{d:?}");
    assert_eq!(
        store.read_cost_total_cents(&agent.org_id, &agent.id, &period).await.unwrap(),
        61
    );

    // The pre-ledger cents ledger adds to the same total.
    store.add_cost_cents(&agent.org_id, &agent.id, &period, 9, now).await.unwrap();
    assert_eq!(
        store.read_cost_total_cents(&agent.org_id, &agent.id, &period).await.unwrap(),
        70
    );

    // 30 more cents reach the budget exactly: the agent is paused.
    let second = agent_turn("sess-q", "req-2", 300_000);
    let d = gate.record_llm_turn(&agent, &agent.org_id, &second, now).await.unwrap();
    match d {
        QuotaDecision::Reject {
            reason:
                QuotaRejectReason::MonthlyCostBudgetExhausted {
                    limit_cents,
                    current_cents,
                },
        } => assert_eq!((limit_cents, current_cents), (100, 100)),
        other => panic!("expected MonthlyCostBudgetExhausted, got {other:?}"),
    }
    let post = DelegatedAgentsStore::new(db.pool())
        .get_agent(&agent.id, &agent.org_id)
        .await
        .unwrap()
        .expect("row");
    assert!(post.paused_due_to_cost_budget);
    // The next inbound is refused on the ledger total.
    let d = gate.check_inbound(&agent, &agent.org_id, now).await.unwrap();
    assert!(!d.is_allowed(), "{d:?}");
}

// =====================================================================
// 5. cost_budget_check_fails_closed_on_storage_error
// =====================================================================

#[tokio::test]
async fn cost_budget_check_fails_closed_on_storage_error() {
    // The in-memory store has a one-shot storage-error mode that
    // exercises the FAIL CLOSED contract.  Mirror of the unit test
    // in `quota_gate::tests::fails_closed_on_storage_error_inbound`,
    // also covered here for the public verification surface.
    let store = Arc::new(InMemoryQuotaStore::with_storage_error("backend down"));
    let gate = QuotaGate::new(store);
    let agent =
        ah_delegated_agent_session::test_support::sample_agent_with_scope(SessionScope::Thread);
    let err = gate
        .check_inbound(&agent, &agent.org_id, Utc::now())
        .await
        .expect_err("must error not allow");
    match err {
        QuotaError::Storage(m) => assert!(m.contains("backend down"), "{m}"),
    }
}

// =====================================================================
// 6. engagement_filter_rate_limit_fails_closed (closes F.7 pending)
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn engagement_filter_rate_limit_fails_closed() {
    // Agent rate_inbound_per_hour=1: the second inbound exceeds the
    // cap and the EngagementGateway::accept path rejects with
    // QuotaExceeded.  This closes the F.7 pending verification entry
    // `engagement_filter_rate_limit_fails_closed` (the F.7 filter
    // checks all pass; the F.13 layer 8 gate is what fires).
    let (db, _dir) = fresh_db().await;
    let agent = seed_agent(db.pool(), TENANT_A, 100, 100, 100, 1, 100.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store);
    let writer = Arc::new(TestAuditWriter::new());
    let gw = EngagementGateway::new(EngagementFilter::default(), writer.clone())
        .with_quota_gate(Arc::new(gate));

    let inbound = InboundMetadata {
        body: "hello",
        author_id: "@alice",
        author_reputation: None,
        author_age_days: None,
        author_followers: None,
        detected_language: None,
        spam_classifier_score: None,
    };
    // First inbound accepted.
    let d1 = gw.accept(&agent, &inbound).await;
    assert!(d1.is_accepted(), "first inbound must accept, got {d1:?}");

    // Second inbound MUST be rejected with QuotaExceeded.
    let d2 = gw.accept(&agent, &inbound).await;
    match d2 {
        EngagementDecision::Reject(EngagementRejectReason::QuotaExceeded { reason }) => {
            match reason {
                QuotaRejectReason::InboundHourlyExceeded { limit, current } => {
                    assert_eq!(limit, 1);
                    assert_eq!(current, 1);
                }
                other => panic!("expected InboundHourlyExceeded, got {other:?}"),
            }
        }
        other => panic!("expected Reject(QuotaExceeded), got {other:?}"),
    }
    // engagement_reject audit row was recorded.
    let entries = writer.engagement_entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].reason_tag, "quota_exceeded");
}

// =====================================================================
// 7. tenant_isolation_quota_counters
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn tenant_isolation_quota_counters() {
    let (db, _dir) = fresh_db().await;
    let a1 = seed_agent(db.pool(), TENANT_A, 2, 100, 100, 100, 100.0).await;
    let a2 = seed_agent(db.pool(), TENANT_B, 2, 100, 100, 100, 100.0).await;
    let store = Arc::new(StoreBackedQuotaStore::new(Arc::new(db.pool().clone())));
    let gate = QuotaGate::new(store.clone());

    // Burn tenant A's hourly counter.
    let now = Utc::now();
    let hk = ah_delegated_agent_session::hour_bucket_key(now);
    store
        .increment_outbound_counter(TENANT_A, &a1.id, BucketKind::Hour, &hk, now)
        .await
        .unwrap();
    store
        .increment_outbound_counter(TENANT_A, &a1.id, BucketKind::Hour, &hk, now)
        .await
        .unwrap();

    // tenant A's next check rejects.
    let d1 = gate.check_outbound(&a1, &a1.org_id, "x", now).await.unwrap();
    assert!(!d1.is_allowed(), "tenant A should be capped");

    // tenant B's counter is independent.
    let d2 = gate.check_outbound(&a2, &a2.org_id, "x", now).await.unwrap();
    assert!(
        d2.is_allowed(),
        "tenant B must not observe tenant A's counters"
    );
}

// =====================================================================
// 8. audit_log_retention_reaped (FullTrace + Summary cases)
// =====================================================================

#[tokio::test(flavor = "multi_thread")]
async fn audit_log_retention_reaped_full_trace_drops_old_rows() {
    let (db, _dir) = fresh_db().await;
    let store = DelegatedAgentsStore::new(db.pool());
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: TENANT_A.into(),
            name: "tpl".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "x".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "u".into(),
        })
        .await
        .unwrap();
    let mut new_agent = sample_new_agent(TENANT_A, &template.id);
    new_agent.audit_retention_days = 7;
    new_agent.audit_log_level = AuditLogLevel::FullTrace;
    let agent = store.create_agent(&new_agent).await.unwrap();

    let now = Utc::now();
    let recent = ah_local_db::NewAuditLogEntry {
        delegated_agent_id: agent.id.clone(),
        session_id: None,
        ts: now,
        kind: "outbound".into(),
        payload: serde_json::json!({"recent": true}),
        redactions_applied: None,
    };
    let old = ah_local_db::NewAuditLogEntry {
        delegated_agent_id: agent.id.clone(),
        session_id: None,
        ts: now - chrono::Duration::days(60),
        kind: "outbound".into(),
        payload: serde_json::json!({"old": true}),
        redactions_applied: None,
    };
    store.record_audit_log(&recent).await.unwrap();
    store.record_audit_log(&old).await.unwrap();

    let (deleted, redacted) =
        store.prune_audit_log_for_retention(&agent.id, TENANT_A, now).await.unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(redacted, 0);
    // Recent row remains.
    let filter = ah_local_db::AuditLogFilter {
        delegated_agent_id: agent.id.clone(),
        session_id: None,
        since: None,
        until: None,
        kind: None,
        limit: 100,
        page_cursor: None,
    };
    let page = store.list_audit_log(&filter).await.unwrap();
    assert_eq!(page.entries.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_log_retention_reaped_summary_redacts_old_payload() {
    let (db, _dir) = fresh_db().await;
    let store = DelegatedAgentsStore::new(db.pool());
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: TENANT_A.into(),
            name: "tpl".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "x".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "u".into(),
        })
        .await
        .unwrap();
    let mut new_agent = sample_new_agent(TENANT_A, &template.id);
    new_agent.audit_retention_days = 7;
    new_agent.audit_log_level = AuditLogLevel::Summary;
    let agent = store.create_agent(&new_agent).await.unwrap();

    let now = Utc::now();
    let old = ah_local_db::NewAuditLogEntry {
        delegated_agent_id: agent.id.clone(),
        session_id: None,
        ts: now - chrono::Duration::days(60),
        kind: "outbound".into(),
        payload: serde_json::json!({"body": "secret"}),
        redactions_applied: None,
    };
    let recent = ah_local_db::NewAuditLogEntry {
        delegated_agent_id: agent.id.clone(),
        session_id: None,
        ts: now,
        kind: "outbound".into(),
        payload: serde_json::json!({"body": "fresh"}),
        redactions_applied: None,
    };
    store.record_audit_log(&old).await.unwrap();
    store.record_audit_log(&recent).await.unwrap();

    let (deleted, redacted) =
        store.prune_audit_log_for_retention(&agent.id, TENANT_A, now).await.unwrap();
    assert_eq!(deleted, 0);
    assert_eq!(redacted, 1);

    // Old row should now carry the {"redacted": true} payload; recent
    // row should still carry "fresh".
    let filter = ah_local_db::AuditLogFilter {
        delegated_agent_id: agent.id.clone(),
        session_id: None,
        since: None,
        until: None,
        kind: None,
        limit: 100,
        page_cursor: None,
    };
    let page = store.list_audit_log(&filter).await.unwrap();
    assert_eq!(page.entries.len(), 2);
    let old_entry = page
        .entries
        .iter()
        .find(|e| e.ts < now - chrono::Duration::days(30))
        .expect("old row");
    assert_eq!(
        old_entry.payload,
        serde_json::json!({"redacted": true}),
        "Summary profile must redact old payloads"
    );
    let fresh_entry = page
        .entries
        .iter()
        .find(|e| e.ts >= now - chrono::Duration::days(1))
        .expect("fresh row");
    assert_eq!(
        fresh_entry.payload.get("body").and_then(|v| v.as_str()),
        Some("fresh"),
        "recent payload must remain untouched"
    );
}

fn sample_new_agent(org_id: &str, template_id: &str) -> NewDelegatedAgent {
    NewDelegatedAgent {
        org_id: org_id.into(),
        workspace_id: "ws-1".into(),
        name: "agent-q".into(),
        purpose: "F.13 test".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp-1".into(),
        workspace_template_id: template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnActivity,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 100,
        rate_outbound_per_day: 100,
        rate_outbound_per_target_per_day: 100,
        cost_budget_per_month_usd: 100.0,
        display_name: "Q".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Detailed,
        audit_retention_days: 7,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    }
}

// =====================================================================
// 9. audit_log_reaper::run_for_tenant sweeps a whole tenant
// =====================================================================

/// Creates an agent of `org_id` with a 7-day audit retention window at
/// `level`, holding `old` audit rows 60 days old plus one recent row.
async fn seed_reaper_agent(
    store: &DelegatedAgentsStore<'_>,
    org_id: &str,
    name: &str,
    level: AuditLogLevel,
    old: usize,
) -> DelegatedAgent {
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: org_id.into(),
            name: format!("tpl-{name}"),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "x".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "u".into(),
        })
        .await
        .unwrap();
    let mut new_agent = sample_new_agent(org_id, &template.id);
    new_agent.name = name.into();
    new_agent.audit_retention_days = 7;
    new_agent.audit_log_level = level;
    let agent = store.create_agent(&new_agent).await.unwrap();

    let now = Utc::now();
    let mut stamps = vec![now - chrono::Duration::days(60); old];
    stamps.push(now);
    for (row, ts) in stamps.into_iter().enumerate() {
        store
            .record_audit_log(&ah_local_db::NewAuditLogEntry {
                delegated_agent_id: agent.id.clone(),
                session_id: None,
                ts,
                kind: "outbound".into(),
                payload: serde_json::json!({ "row": row }),
                redactions_applied: None,
            })
            .await
            .unwrap();
    }
    agent
}

/// Number of audit rows `agent_id` still has.
async fn audit_rows(store: &DelegatedAgentsStore<'_>, agent_id: &str) -> usize {
    let filter = ah_local_db::AuditLogFilter {
        delegated_agent_id: agent_id.into(),
        session_id: None,
        since: None,
        until: None,
        kind: None,
        limit: 100,
        page_cursor: None,
    };
    store.list_audit_log(&filter).await.unwrap().entries.len()
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_log_reaper_sweeps_every_agent_of_the_tenant() {
    let (db, _dir) = fresh_db().await;
    let store = DelegatedAgentsStore::new(db.pool());
    let full = seed_reaper_agent(&store, TENANT_A, "full", AuditLogLevel::FullTrace, 2).await;
    let detailed =
        seed_reaper_agent(&store, TENANT_A, "detailed", AuditLogLevel::Detailed, 1).await;
    // Summary agents are left out: whether their expired rows are
    // redacted in place or reaped is an open spec question (issue
    // 2026-12-10-delegated-agent-audit-log-level-is-never-applied-...).
    // Another tenant's agent is outside the sweep.
    let other = seed_reaper_agent(&store, TENANT_B, "other", AuditLogLevel::FullTrace, 4).await;

    let stats = run_for_tenant(db.pool(), TENANT_A, 7, Utc::now()).await.expect("sweep");

    // The totals add up over every agent of the tenant: FullTrace and
    // Detailed rows past retention are deleted.
    assert_eq!(
        stats,
        ReaperSweepStats {
            agents_visited: 2,
            rows_deleted: 3,
            rows_redacted: 0,
            errors: 0,
        }
    );
    assert_eq!(audit_rows(&store, &full.id).await, 1);
    assert_eq!(audit_rows(&store, &detailed.id).await, 1);
    assert_eq!(audit_rows(&store, &other.id).await, 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_log_reaper_counts_a_failed_agent_and_sweeps_the_rest() {
    let (db, _dir) = fresh_db().await;
    let store = DelegatedAgentsStore::new(db.pool());
    let broken = seed_reaper_agent(&store, TENANT_A, "broken", AuditLogLevel::FullTrace, 1).await;
    let healthy = seed_reaper_agent(&store, TENANT_A, "healthy", AuditLogLevel::FullTrace, 2).await;
    // Every delete of the broken agent's rows fails, as on a corrupted row.
    sqlx::query(&format!(
        "CREATE TRIGGER reaper_test_failure BEFORE DELETE ON delegated_agent_audit_log \
         WHEN OLD.delegated_agent_id = '{}' \
         BEGIN SELECT RAISE(ABORT, 'injected prune failure'); END",
        broken.id
    ))
    .execute(db.pool())
    .await
    .expect("install the failure trigger");

    let stats = run_for_tenant(db.pool(), TENANT_A, 7, Utc::now())
        .await
        .expect("a per-agent failure must not abort the sweep");

    assert_eq!(
        stats,
        ReaperSweepStats {
            agents_visited: 2,
            rows_deleted: 2,
            rows_redacted: 0,
            errors: 1,
        }
    );
    assert_eq!(audit_rows(&store, &broken.id).await, 2);
    assert_eq!(audit_rows(&store, &healthy.id).await, 1);
}
