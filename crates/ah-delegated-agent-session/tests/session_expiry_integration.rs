// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Phase F.14: session expiry + re-engagement
//! via the self-reflection tool.
//!
//! Covers spec verification point 34:
//!
//! > A session expires; new inbound on the same `scope_key` creates a
//! > fresh session; the agent calls `delegated_agent_thread_history`
//! > and observes its prior-session activity.
//!
//! Plus the supplementary F.14 entries:
//!
//! - `idle_session_reaped_to_expired` — the reaper transitions
//!   idle-past-TTL rows to Expired; non-idle rows are untouched.
//! - `idle_reaper_is_idempotent` — a second pass on the same set
//!   returns an empty Vec.
//! - `engagement_skips_expired_session_and_creates_fresh` — the
//!   `Expired → create fresh` branch, separate from the "no row at
//!   all" path.
//! - `audit_records_session_recreated_after_expiry` — the recreate
//!   transition writes a `session_recreated_after_expiry` audit event
//!   with the prior session_id in the payload.
//!
//! The harness mirrors `lifecycle_integration.rs` (real on-disk SQLite,
//! real [`Materializer`] with stub resolver traits, the
//! `StubSandboxProvisioner`) so the F.14 path exercises the same
//! production wiring that F.4 / F.5 / F.12 already verify.

use std::sync::Arc;

use ah_delegated_agent_session::{
    CONTINUITY_HINT_HEADER, InboundOutcome, ScopeKeyInputs, SelfReflectionTool, SessionLookupKey,
    SessionManager, StoreBackedAuditReader, StubSandboxProvisioner, TerminationReason,
    TestAuditWriter, compute_scope_key, reap_idle_sessions, test_support::sample_agent_with_scope,
};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope, SessionState, WorkspaceTemplateComponent,
};
use ah_local_db::{
    AuditLogFilter, Database, DelegatedAgentsStore, NewAuditLogEntry, NewDelegatedAgent,
    NewWorkspaceTemplate, PoolConfig,
};
use chrono::Utc;
use std::collections::BTreeMap;
use tempfile::TempDir;

const TENANT: &str = "00000000-0000-0000-0000-00000000000a";

struct Harness {
    manager: SessionManager,
    pool: sqlx::AnyPool,
    _db_dir: TempDir,
    _workspace_dir: TempDir,
}

async fn build_harness() -> Harness {
    let db_dir = tempfile::tempdir().expect("tempdir");
    let path = db_dir.path().join("sessions.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default()).await.expect("open db");
    let pool = db.pool().clone();

    let ws_dir = tempfile::tempdir().expect("ws tempdir");

    let materializer = Arc::new(Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        Arc::new(StubGitRunner::default()),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    ));
    let provisioner = Arc::new(StubSandboxProvisioner::new());

    let manager = SessionManager::new(
        Arc::new(pool.clone()),
        materializer,
        provisioner,
        ws_dir.path().to_path_buf(),
        "executor-test".into(),
    );

    Harness {
        manager,
        pool,
        _db_dir: db_dir,
        _workspace_dir: ws_dir,
    }
}

/// Seed a delegated agent with `self_reflection_tool_enabled = true`
/// and a chosen scope; we use a short `session_ttl_secs` so the
/// reaper can transition the row to Expired without waiting on real
/// wall-clock time (the reaper tests use [`reap_idle_sessions`] with
/// a future `now`).
async fn seed_agent(
    pool: &sqlx::AnyPool,
    session_ttl_secs: u32,
    scope: SessionScope,
    reflection_scope: SelfReflectionScope,
) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store
        .create_template(&NewWorkspaceTemplate {
            tenant_id: TENANT.into(),
            name: "tpl-f14".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# agent\nBe helpful.\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user-1".into(),
        })
        .await
        .expect("create template");

    let sample = sample_agent_with_scope(scope);
    let new_agent = NewDelegatedAgent {
        tenant_id: TENANT.into(),
        workspace_id: sample.workspace_id,
        name: "agent-f14".into(),
        purpose: sample.purpose,
        created_by_ah_user_id: sample.created_by_ah_user_id,
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: sample.sandbox_profile_id,
        workspace_template_id: template.id.clone(),
        session_scope: scope,
        session_ttl_secs,
        session_max_messages: sample.session_max_messages,
        session_max_concurrent: 5,
        ampa_adapter_installs: sample.ampa_adapter_installs,
        custom_tools_per_adapter: BTreeMap::new(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: true,
        self_reflection_scope: reflection_scope,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 50.0,
        display_name: sample.display_name,
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    };
    let agent = store.create_agent(&new_agent).await.expect("create agent");
    agent.id
}

async fn load_agent(
    pool: &sqlx::AnyPool,
    id: &str,
) -> ah_domain_types::delegated_agent::DelegatedAgent {
    let store = DelegatedAgentsStore::new(pool);
    store.get_agent(id, TENANT).await.unwrap().unwrap()
}

fn inputs(thread: &str) -> ScopeKeyInputs<'_> {
    ScopeKeyInputs {
        channel_type: "mastodon",
        install_id: "install-1",
        author: "@alice",
        thread_id: Some(thread),
        delivery_id: "del-1",
    }
}

fn inbound<'a>(body: &'a str, author: &'a str) -> ah_delegated_agent_session::InboundMetadata<'a> {
    ah_delegated_agent_session::InboundMetadata {
        body,
        author_id: author,
        author_reputation: None,
        author_age_days: None,
        author_followers: None,
        detected_language: None,
        spam_classifier_score: None,
    }
}

/// Poll until we see at least `expected_min` rows of `kind`.  SQLite's
/// pool-of-connections semantics can briefly hide a freshly committed
/// row.  This mirrors `poll_until_audit_log` in
/// `lifecycle_integration.rs`.
async fn poll_audit_kind(
    store: &DelegatedAgentsStore<'_>,
    agent_id: &str,
    kind: &str,
    expected_min: usize,
) -> Vec<ah_local_db::AuditLogEntry> {
    for _ in 0..20 {
        let page = store
            .list_audit_log(&AuditLogFilter {
                delegated_agent_id: agent_id.to_string(),
                session_id: None,
                since: None,
                until: None,
                kind: Some(kind.to_string()),
                limit: 50,
                page_cursor: None,
            })
            .await
            .expect("list audit log");
        if page.entries.len() >= expected_min {
            return page.entries;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("audit log {kind} did not reach {expected_min} rows");
}

// ====================================================================
// Reaper: idle sessions transition to Expired
// ====================================================================

#[tokio::test]
async fn idle_session_reaped_to_expired() {
    // session_ttl_secs=1; create one session, then call the reaper
    // with `now = +60s`.  The session's expires_at lies in the past
    // relative to `now`, so the reaper marks it Expired.
    let h = build_harness().await;
    let id = seed_agent(
        &h.pool,
        1,
        SessionScope::Thread,
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let agent = load_agent(&h.pool, &id).await;
    let scope_key = compute_scope_key(&agent, inputs("th-idle"));

    let handle = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-idle")),
            },
        )
        .await
        .expect("create session");
    assert!(handle.created);
    assert_eq!(handle.session.state, SessionState::Active);

    // A reaper pass at +60s reaps the one idle session.
    let now = Utc::now() + chrono::Duration::seconds(60);
    let reaped = reap_idle_sessions(&h.manager, now).await.expect("reap");
    assert_eq!(reaped.len(), 1, "exactly one idle session reaped");
    assert_eq!(reaped[0], handle.session.id);

    // The reaped session is now Expired.
    let store = DelegatedAgentsStore::new(&h.pool);
    let after = store.get_session(&handle.session.id).await.unwrap().unwrap();
    assert_eq!(after.state, SessionState::Expired);
}

#[tokio::test]
async fn idle_reaper_skips_active_sessions_within_ttl() {
    // session_ttl_secs=3600 (1 hour); a reaper pass at `now`
    // (within TTL) finds no idle rows.  Confirms the negative side
    // of the reaper -- it does not over-eagerly mark Active rows.
    let h = build_harness().await;
    let id = seed_agent(
        &h.pool,
        3600,
        SessionScope::Thread,
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let agent = load_agent(&h.pool, &id).await;
    let scope_key = compute_scope_key(&agent, inputs("th-active"));
    let _ = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-active")),
            },
        )
        .await
        .expect("create session");

    let reaped = reap_idle_sessions(&h.manager, Utc::now()).await.expect("reap");
    assert!(reaped.is_empty(), "no idle rows yet -> empty reap");
}

#[tokio::test]
async fn idle_reaper_is_idempotent() {
    // Calling the reaper twice on the same set of expired sessions
    // returns the second call as a no-op (empty Vec).  The
    // post-Expired state filter at the store layer ensures this.
    let h = build_harness().await;
    let id = seed_agent(
        &h.pool,
        1,
        SessionScope::Thread,
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let agent = load_agent(&h.pool, &id).await;
    let scope_key = compute_scope_key(&agent, inputs("th-idem"));
    let _ = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-idem")),
            },
        )
        .await
        .expect("create session");

    let now = Utc::now() + chrono::Duration::seconds(60);
    let first = reap_idle_sessions(&h.manager, now).await.expect("reap");
    assert_eq!(first.len(), 1);

    // Second pass on the same set -> empty.
    let second = reap_idle_sessions(&h.manager, now).await.expect("reap-2");
    assert!(
        second.is_empty(),
        "second reaper pass must be a no-op; got {second:?}"
    );
}

// ====================================================================
// Engagement gateway: Expired -> create fresh
// ====================================================================

#[tokio::test]
async fn engagement_skips_expired_session_and_creates_fresh() {
    // Scenario: session A on scope_key X is provisioned, then
    // terminated as Expired (simulating a TTL-driven reaper pass).
    // A new inbound on the same scope_key arrives; the engagement
    // gateway / session manager creates session B (fresh, Active)
    // -- it does NOT resurrect session A.
    let h = build_harness().await;
    let id = seed_agent(
        &h.pool,
        3600,
        SessionScope::Thread,
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let agent = load_agent(&h.pool, &id).await;
    let scope_key = compute_scope_key(&agent, inputs("th-expired"));

    // Provision session A.
    let session_a = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-expired")),
            },
        )
        .await
        .expect("create A");
    assert!(session_a.created);
    assert_eq!(
        session_a.prior_sessions_on_scope, 0,
        "session A is the first on this scope_key"
    );

    // Drive A to Expired.
    h.manager
        .terminate(&session_a.session.id, TerminationReason::TtlExpired, None)
        .await
        .expect("terminate A");
    let store = DelegatedAgentsStore::new(&h.pool);
    let row_a = store.get_session(&session_a.session.id).await.unwrap().unwrap();
    assert_eq!(row_a.state, SessionState::Expired);

    // Second arrival on the same scope_key -> fresh session B.
    let writer = Arc::new(TestAuditWriter::new());
    let outcome = h
        .manager
        .handle_inbound(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-expired")),
            },
            &inbound("hello again", "@alice"),
            writer,
        )
        .await
        .expect("handle_inbound");
    let session_b = match outcome {
        InboundOutcome::Accepted(h) => h,
        InboundOutcome::Rejected(r) => panic!("expected Accepted, got Rejected({r:?})"),
    };

    // Distinct id, fresh state, fresh started_at.
    assert!(session_b.created, "B must be a fresh session, not a reuse");
    assert_ne!(session_b.session.id, session_a.session.id);
    assert_eq!(session_b.session.state, SessionState::Active);
    assert_eq!(session_b.session.scope_key, scope_key);
    assert!(
        session_b.session.started_at >= row_a.started_at,
        "B's started_at must not be earlier than A's"
    );
    assert_eq!(
        session_b.prior_sessions_on_scope, 1,
        "B sees exactly one prior session on this scope_key (A)"
    );

    // A's row is untouched (still Expired) -- the audit log can
    // still observe it via self-reflection.
    let row_a_after = store.get_session(&session_a.session.id).await.unwrap().unwrap();
    assert_eq!(row_a_after.state, SessionState::Expired);
}

#[tokio::test]
async fn audit_records_session_recreated_after_expiry() {
    // The recreate transition writes a session_recreated_after_expiry
    // audit event with the prior session_id in the payload.
    let h = build_harness().await;
    let id = seed_agent(
        &h.pool,
        3600,
        SessionScope::Thread,
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let agent = load_agent(&h.pool, &id).await;
    let scope_key = compute_scope_key(&agent, inputs("th-audit"));

    // Session A -> Expired.
    let a = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-audit")),
            },
        )
        .await
        .unwrap();
    h.manager
        .terminate(&a.session.id, TerminationReason::TtlExpired, None)
        .await
        .unwrap();

    // Provision session B on the same scope_key.
    let b = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-audit")),
            },
        )
        .await
        .unwrap();
    assert!(b.created);

    let store = DelegatedAgentsStore::new(&h.pool);
    let rows = poll_audit_kind(&store, &agent.id, "session_recreated_after_expiry", 1).await;
    assert_eq!(rows.len(), 1, "exactly one recreate audit row");
    let row = &rows[0];
    assert_eq!(row.session_id.as_deref(), Some(b.session.id.as_str()));
    assert_eq!(
        row.payload.get("prior_session_id").and_then(|v| v.as_str()),
        Some(a.session.id.as_str())
    );
    assert_eq!(
        row.payload.get("prior_session_state").and_then(|v| v.as_str()),
        Some("expired")
    );
    assert_eq!(
        row.payload.get("scope_key").and_then(|v| v.as_str()),
        Some(scope_key.as_str())
    );
}

// ====================================================================
// Spec verification point 34: fresh_session_recovers_via_thread_history
// ====================================================================

#[tokio::test]
async fn fresh_session_recovers_via_thread_history() {
    // The load-bearing F.14 test (spec verification 34):
    //
    // 1. Provision session A on scope_key X; record audit entries
    //    against A.
    // 2. Mark A as Expired (simulate a reaper pass).
    // 3. New inbound on the same scope_key X arrives.
    //    The engagement gateway / session manager creates session
    //    B (fresh, Active).
    // 4. The system prompt for B contains the continuity-hint
    //    paragraph referencing the prior scope_key.
    // 5. Calling SelfReflectionTool::thread_history(X) on session B
    //    returns the audit entries from session A.
    let h = build_harness().await;
    let id = seed_agent(
        &h.pool,
        3600,
        SessionScope::Thread,
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let agent = load_agent(&h.pool, &id).await;
    let scope_key = compute_scope_key(&agent, inputs("th-recover"));

    // (1) Provision session A and write a couple of audit entries
    //     scoped to A.  We use record_audit_log directly so the test
    //     does not depend on the full inbound -> dispatch pipeline.
    let session_a = h
        .manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-recover")),
            },
        )
        .await
        .expect("create A");
    let store = DelegatedAgentsStore::new(&h.pool);
    for note in ["a-inbound-1", "a-outbound-1"] {
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: agent.id.clone(),
                session_id: Some(session_a.session.id.clone()),
                ts: Utc::now(),
                kind: "tool_call".to_string(),
                payload: serde_json::json!({
                    "note": note,
                    "scope_key": scope_key,
                }),
                redactions_applied: None,
            })
            .await
            .expect("insert audit row");
    }

    // (2) Mark A as Expired (a manual terminate with TtlExpired stands
    //     in for the reaper).
    h.manager
        .terminate(&session_a.session.id, TerminationReason::TtlExpired, None)
        .await
        .expect("terminate A");

    // (3) New inbound on the same scope_key -> fresh session B.
    let writer = Arc::new(TestAuditWriter::new());
    let outcome = h
        .manager
        .handle_inbound(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                tenant_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs("th-recover")),
            },
            &inbound("hi, are you still here?", "@alice"),
            writer,
        )
        .await
        .expect("handle_inbound");
    let session_b = match outcome {
        InboundOutcome::Accepted(h) => h,
        InboundOutcome::Rejected(r) => panic!("expected Accepted, got Rejected({r:?})"),
    };
    assert!(session_b.created, "B must be fresh");
    assert_ne!(session_b.session.id, session_a.session.id);
    assert_eq!(session_b.prior_sessions_on_scope, 1);

    // (4) Bootstrap B's runtime; the assembled system prompt contains
    //     the continuity-hint paragraph referencing the prior
    //     scope_key, instructing the agent to call
    //     delegated_agent_thread_history(scope_key=X).
    let bootstrap = h
        .manager
        .bootstrap_runtime_with_agent(&session_b.session, &agent)
        .await
        .expect("bootstrap B");
    assert!(
        bootstrap.system_prompt.system.contains(CONTINUITY_HINT_HEADER),
        "system prompt for B must contain the F.14 continuity-hint paragraph; \
         system prompt = {:?}",
        bootstrap.system_prompt.system,
    );
    assert!(
        bootstrap.system_prompt.system.contains(&format!("scope_key=\"{scope_key}\"")),
        "continuity paragraph must name the prior scope_key"
    );
    assert!(
        bootstrap.system_prompt.system.contains("delegated_agent_thread_history"),
        "continuity paragraph must name the recovery tool"
    );

    // (5) SelfReflectionTool::thread_history on session B returns the
    //     prior-session A audit entries.
    let tool = SelfReflectionTool::new(
        StoreBackedAuditReader::new(Arc::new(h.pool.clone())),
        TENANT.to_string(),
        agent.id.clone(),
        SelfReflectionScope::OwnActivity,
        Some(session_b.session.id.clone()),
        Some(scope_key.clone()),
    );
    // The two inserts above + the session_recreated_after_expiry +
    // the agent_runtime_bootstrap (from bootstrap_runtime_with_agent).
    let entries = poll_thread_history(&tool, &scope_key, 2).await;
    let notes: Vec<&str> = entries
        .iter()
        .filter_map(|e| e.payload.get("note").and_then(|v| v.as_str()))
        .collect();
    assert!(
        notes.contains(&"a-inbound-1"),
        "thread_history must surface session A's inbound entry; notes={notes:?}"
    );
    assert!(
        notes.contains(&"a-outbound-1"),
        "thread_history must surface session A's outbound entry; notes={notes:?}"
    );
}

async fn poll_thread_history(
    tool: &SelfReflectionTool<StoreBackedAuditReader>,
    scope_key: &str,
    expected_min: usize,
) -> Vec<ah_local_db::AuditLogEntry> {
    for _ in 0..20 {
        let entries = tool.thread_history(scope_key, 100).await.expect("thread_history");
        if entries.len() >= expected_min {
            return entries;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("thread_history did not return at least {expected_min} entries");
}
