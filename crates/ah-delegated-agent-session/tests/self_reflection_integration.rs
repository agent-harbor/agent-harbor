// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Phase F.12 self-reflection tool.
//!
//! These tests drive [`SelfReflectionTool`] end-to-end against a real
//! on-disk SQLite database with a populated `delegated_agent_audit_log`
//! table.  They cover spec verification points 31, 32, and 33 plus
//! several supporting scenarios listed in the F.12 milestone plan.

use std::sync::Arc;

use ah_delegated_agent_session::{
    SelfReflectionTool, StoreBackedAuditReader, test_support::sample_agent_with_scope,
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope, SessionState, WorkspaceTemplateComponent,
};
use ah_local_db::{
    Database, DelegatedAgentsStore, NewAuditLogEntry, NewDelegatedAgent, NewDelegatedAgentSession,
    NewWorkspaceTemplate, PoolConfig,
};
use chrono::{Duration as ChronoDuration, Utc};
use std::collections::BTreeMap;
use tempfile::TempDir;

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

/// Harness with an on-disk SQLite pool.  We deliberately do NOT use
/// `:memory:` because the workspace test-suite guard requires a real
/// file-backed pool for delegated-agent tests.
struct Harness {
    pool: sqlx::AnyPool,
    _db_dir: TempDir,
}

async fn build_harness() -> Harness {
    let db_dir = tempfile::tempdir().expect("tempdir");
    let path = db_dir.path().join("sessions.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default()).await.expect("open db");
    let pool = db.pool().clone();
    Harness {
        pool,
        _db_dir: db_dir,
    }
}

/// Insert an agent + its template; return the agent id.
async fn seed_agent_with_id(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    name: &str,
    scope: SelfReflectionScope,
) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store
        .create_template(&NewWorkspaceTemplate {
            tenant_id: tenant_id.to_string(),
            name: format!("tpl-{name}"),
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
        .expect("create template");

    let mut sample = sample_agent_with_scope(SessionScope::Thread);
    sample.tenant_id = tenant_id.to_string();
    sample.name = name.to_string();
    sample.workspace_template_id = template.id.clone();
    sample.self_reflection_scope = scope;

    let new_agent = NewDelegatedAgent {
        tenant_id: sample.tenant_id,
        workspace_id: sample.workspace_id,
        name: sample.name,
        purpose: sample.purpose,
        created_by_ah_user_id: sample.created_by_ah_user_id,
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: sample.sandbox_profile_id,
        workspace_template_id: sample.workspace_template_id,
        session_scope: sample.session_scope,
        session_ttl_secs: sample.session_ttl_secs,
        session_max_messages: sample.session_max_messages,
        session_max_concurrent: sample.session_max_concurrent,
        ampa_adapter_installs: sample.ampa_adapter_installs,
        custom_tools_per_adapter: BTreeMap::new(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: true,
        self_reflection_scope: scope,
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

/// Insert a session row with a given `scope_key`; returns its id.
async fn seed_session(pool: &sqlx::AnyPool, agent_id: &str, scope_key: &str) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let now = Utc::now();
    let session = store
        .create_session(&NewDelegatedAgentSession {
            delegated_agent_id: agent_id.to_string(),
            scope_key: scope_key.to_string(),
            sandbox_handle: b"handle-stub".to_vec(),
            workspace_path: "/tmp/ws".to_string(),
            executor_id: "exec-1".to_string(),
            started_at: now,
            last_activity_at: now,
            expires_at: now + ChronoDuration::hours(1),
            message_count: 0,
            state: SessionState::Active,
        })
        .await
        .expect("create session");
    session.id
}

/// Append an audit-log row.
async fn insert_audit(
    pool: &sqlx::AnyPool,
    agent_id: &str,
    session_id: Option<&str>,
    kind: &str,
    note: &str,
) {
    let store = DelegatedAgentsStore::new(pool);
    store
        .record_audit_log(&NewAuditLogEntry {
            delegated_agent_id: agent_id.to_string(),
            session_id: session_id.map(str::to_string),
            ts: Utc::now(),
            kind: kind.to_string(),
            payload: serde_json::json!({ "note": note }),
            redactions_applied: None,
        })
        .await
        .expect("insert audit row");
}

fn build_tool(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    agent_id: &str,
    scope: SelfReflectionScope,
    current_session_id: Option<String>,
    current_scope_key: Option<String>,
) -> SelfReflectionTool<StoreBackedAuditReader> {
    SelfReflectionTool::new(
        StoreBackedAuditReader::new(Arc::new(pool.clone())),
        tenant_id.to_string(),
        agent_id.to_string(),
        scope,
        current_session_id,
        current_scope_key,
    )
}

/// Poll [`SelfReflectionTool::recent_activity`] until it returns at
/// least `expected_min` rows or 10 attempts elapse.  Mirrors the
/// `poll_until_audit_log` helper in `lifecycle_integration.rs`:
/// SQLite's pool-of-connections semantics can briefly hide a row a
/// committed write produced on a sibling connection until WAL
/// frames propagate.
async fn poll_recent(
    tool: &SelfReflectionTool<StoreBackedAuditReader>,
    limit: u32,
    expected_min: usize,
) -> Vec<ah_local_db::AuditLogEntry> {
    let mut last = tool.recent_activity(limit).await.expect("recent");
    for _ in 0..10 {
        if last.len() >= expected_min {
            return last;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        last = tool.recent_activity(limit).await.expect("recent");
    }
    last
}

/// Poll [`SelfReflectionTool::thread_history`] until it returns at
/// least `expected_min` rows or 10 attempts elapse.
async fn poll_thread(
    tool: &SelfReflectionTool<StoreBackedAuditReader>,
    scope_key: &str,
    limit: u32,
    expected_min: usize,
) -> Vec<ah_local_db::AuditLogEntry> {
    let mut last = tool.thread_history(scope_key, limit).await.expect("thread");
    for _ in 0..10 {
        if last.len() >= expected_min {
            return last;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        last = tool.thread_history(scope_key, limit).await.expect("thread");
    }
    last
}

// ====================================================================
// Verification point 31: self_reflection_scope filters audit log
// ====================================================================

/// Two agents in the same tenant; each writes its own audit rows.
/// Agent A's `recent_activity` (OwnActivity) returns ONLY its own
/// entries, never agent B's.  This is the load-bearing assertion for
/// spec verification point 31.
#[tokio::test]
async fn self_reflection_scope_filters_audit_log() {
    let h = build_harness().await;
    let a_id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-a",
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let b_id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-b",
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let sess_a = seed_session(&h.pool, &a_id, "scope-a").await;
    let sess_b = seed_session(&h.pool, &b_id, "scope-b").await;

    insert_audit(&h.pool, &a_id, Some(&sess_a), "tool_call", "a-1").await;
    insert_audit(&h.pool, &a_id, Some(&sess_a), "outbound", "a-2").await;
    insert_audit(&h.pool, &b_id, Some(&sess_b), "tool_call", "b-1").await;
    insert_audit(&h.pool, &b_id, Some(&sess_b), "outbound", "b-2").await;

    let tool_a = build_tool(
        &h.pool,
        TENANT_A,
        &a_id,
        SelfReflectionScope::OwnActivity,
        Some(sess_a.clone()),
        Some("scope-a".to_string()),
    );
    let entries = poll_recent(&tool_a, 50, 2).await;
    assert_eq!(entries.len(), 2, "agent A sees its own 2 rows");
    for e in &entries {
        assert_eq!(e.delegated_agent_id, a_id);
        let note = e.payload.get("note").and_then(|v| v.as_str()).unwrap_or_default();
        assert!(note.starts_with("a-"), "row leaked from agent B: {note}");
    }
}

// ====================================================================
// Verification point 32: OwnThreadsOnly hides entries from other threads
// ====================================================================

/// Single agent, two sessions with different scope_keys.  With
/// SelfReflectionScope=OwnThreadsOnly, `thread_history(other_scope_key)`
/// returns empty (the audit rows exist but are outside the agent's
/// current thread visibility).
#[tokio::test]
async fn own_threads_only_hides_other_threads() {
    let h = build_harness().await;
    let id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-threads",
        SelfReflectionScope::OwnThreadsOnly,
    )
    .await;
    let sess_current = seed_session(&h.pool, &id, "scope-current").await;
    let sess_other = seed_session(&h.pool, &id, "scope-other").await;
    insert_audit(&h.pool, &id, Some(&sess_current), "tool_call", "current-1").await;
    insert_audit(&h.pool, &id, Some(&sess_other), "tool_call", "other-1").await;

    let tool = build_tool(
        &h.pool,
        TENANT_A,
        &id,
        SelfReflectionScope::OwnThreadsOnly,
        Some(sess_current.clone()),
        Some("scope-current".to_string()),
    );
    // The agent's CURRENT thread is visible — poll until the row is
    // visible to the reader's connection.
    let current = poll_thread(&tool, "scope-current", 50, 1).await;
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].delegated_agent_id, id);
    // Asking for the OTHER thread's history must return empty regardless
    // of how long we wait — verification point 32.  We do NOT poll here
    // because the contract is "always empty"; if a future regression
    // makes it return rows, polling would not hide the bug.
    let other = tool.thread_history("scope-other", 50).await.expect("thread history");
    assert!(
        other.is_empty(),
        "OwnThreadsOnly leaked rows from another thread: {other:?}"
    );
}

// ====================================================================
// Verification point 33: tool surface is read-only
// ====================================================================

/// The tool surface only exposes `recent_activity` and `thread_history`;
/// there is no `record_*`, `insert_*`, `delete_*`, or `mutate_*` method.
///
/// We assert this two ways:
///  - The struct's only public, fallible async methods are the two
///    listed above (plus the synchronous `new` constructor).  This
///    test invokes both methods successfully so any future contributor
///    who renames or splits them will break compilation.
///  - The reader trait the tool depends on (`AuditReader`) has only
///    read-shaped methods (verified via the unit test
///    `self_reflection_read_only` in the source module).  The
///    integration version below reaffirms that no mutation flows
///    through a live store.
#[tokio::test]
async fn self_reflection_read_only() {
    let h = build_harness().await;
    let id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-ro",
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let session_id = seed_session(&h.pool, &id, "scope-ro").await;
    insert_audit(&h.pool, &id, Some(&session_id), "tool_call", "x").await;

    let tool = build_tool(
        &h.pool,
        TENANT_A,
        &id,
        SelfReflectionScope::OwnActivity,
        Some(session_id.clone()),
        Some("scope-ro".to_string()),
    );

    // Both methods on the tool's public surface are read-only.
    let recent = poll_recent(&tool, 10, 1).await;
    let thread = poll_thread(&tool, "scope-ro", 10, 1).await;
    assert_eq!(recent.len(), 1);
    assert_eq!(thread.len(), 1);

    // Confirm by inspecting the audit log directly: after calling the
    // self-reflection surface, the only row present is the one we
    // inserted manually — the tool produced no side effects.
    let store = DelegatedAgentsStore::new(&h.pool);
    let mut page = store
        .list_audit_log(&ah_local_db::AuditLogFilter {
            delegated_agent_id: id.clone(),
            session_id: None,
            since: None,
            until: None,
            kind: None,
            limit: 50,
            page_cursor: None,
        })
        .await
        .expect("list audit log");
    // Poll the store (same WAL-propagation reason as `poll_recent`):
    // wait for the inserted row to be visible to the listing
    // connection before asserting on its count.
    for _ in 0..10 {
        if !page.entries.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        page = store
            .list_audit_log(&ah_local_db::AuditLogFilter {
                delegated_agent_id: id.clone(),
                session_id: None,
                since: None,
                until: None,
                kind: None,
                limit: 50,
                page_cursor: None,
            })
            .await
            .expect("list audit log");
    }
    assert_eq!(
        page.entries.len(),
        1,
        "self-reflection produced an unexpected audit row: {:?}",
        page.entries
    );
}

// ====================================================================
// Supplementary tests (deliverables expanded per F.12 milestone plan)
// ====================================================================

/// When an agent is in [`SelfReflectionScope::OwnThreadsOnly`] but the
/// tool is invoked OUTSIDE a live session (`current_session_id =
/// None`), `recent_activity` must return empty: the agent has no
/// thread context to anchor visibility to.  This is the "session-only"
/// behaviour the task prompt calls for.
#[tokio::test]
async fn session_only_scope_returns_empty_outside_session() {
    let h = build_harness().await;
    let id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-sess-out",
        SelfReflectionScope::OwnThreadsOnly,
    )
    .await;
    let sess = seed_session(&h.pool, &id, "scope-x").await;
    insert_audit(&h.pool, &id, Some(&sess), "tool_call", "x-1").await;

    let tool = build_tool(
        &h.pool,
        TENANT_A,
        &id,
        SelfReflectionScope::OwnThreadsOnly,
        None,
        None,
    );
    let entries = tool.recent_activity(50).await.expect("recent");
    assert!(
        entries.is_empty(),
        "out-of-session OwnThreadsOnly leaked rows"
    );
}

/// Inside a live session, OwnThreadsOnly returns rows belonging to the
/// current session.
#[tokio::test]
async fn session_only_scope_returns_session_rows() {
    let h = build_harness().await;
    let id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-sess-in",
        SelfReflectionScope::OwnThreadsOnly,
    )
    .await;
    let sess_current = seed_session(&h.pool, &id, "scope-here").await;
    let sess_other = seed_session(&h.pool, &id, "scope-there").await;
    insert_audit(&h.pool, &id, Some(&sess_current), "tool_call", "here-1").await;
    insert_audit(&h.pool, &id, Some(&sess_current), "outbound", "here-2").await;
    insert_audit(&h.pool, &id, Some(&sess_other), "tool_call", "there-1").await;

    let tool = build_tool(
        &h.pool,
        TENANT_A,
        &id,
        SelfReflectionScope::OwnThreadsOnly,
        Some(sess_current.clone()),
        Some("scope-here".to_string()),
    );
    let entries = poll_recent(&tool, 50, 2).await;
    assert_eq!(entries.len(), 2, "OwnThreadsOnly returned wrong count");
    for e in &entries {
        let note = e.payload.get("note").and_then(|v| v.as_str()).unwrap_or_default();
        assert!(note.starts_with("here-"), "row leaked: {note}");
    }
}

/// `recent_activity` clamps to the supplied `limit`.
#[tokio::test]
async fn recent_activity_respects_limit() {
    let h = build_harness().await;
    let id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-lim",
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let sess = seed_session(&h.pool, &id, "scope-lim").await;
    for i in 0..5 {
        insert_audit(&h.pool, &id, Some(&sess), "tool_call", &format!("e-{i}")).await;
    }

    let tool = build_tool(
        &h.pool,
        TENANT_A,
        &id,
        SelfReflectionScope::OwnActivity,
        Some(sess.clone()),
        Some("scope-lim".to_string()),
    );
    let entries = poll_recent(&tool, 2, 2).await;
    assert_eq!(entries.len(), 2, "limit=2 must return at most 2 rows");
}

/// `thread_history` returns entries for the target scope_key under
/// OwnActivity.
#[tokio::test]
async fn thread_history_returns_entries_for_target_scope() {
    let h = build_harness().await;
    let id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "agent-th",
        SelfReflectionScope::OwnActivity,
    )
    .await;
    let sess_a = seed_session(&h.pool, &id, "scope-a").await;
    let sess_b = seed_session(&h.pool, &id, "scope-b").await;
    insert_audit(&h.pool, &id, Some(&sess_a), "tool_call", "a-1").await;
    insert_audit(&h.pool, &id, Some(&sess_a), "outbound", "a-2").await;
    insert_audit(&h.pool, &id, Some(&sess_b), "tool_call", "b-1").await;

    let tool = build_tool(
        &h.pool,
        TENANT_A,
        &id,
        SelfReflectionScope::OwnActivity,
        Some(sess_a.clone()),
        Some("scope-a".to_string()),
    );
    let entries = poll_thread(&tool, "scope-a", 50, 2).await;
    assert_eq!(entries.len(), 2, "thread_history wrong count for scope-a");
    for e in &entries {
        let note = e.payload.get("note").and_then(|v| v.as_str()).unwrap_or_default();
        assert!(note.starts_with("a-"), "leaked row: {note}");
    }

    // The other thread is also visible under OwnActivity.
    let other = poll_thread(&tool, "scope-b", 50, 1).await;
    assert_eq!(other.len(), 1);
}

/// Tenant isolation: an agent in tenant A cannot see an audit row that
/// belongs to a different agent in tenant B even when the requesting
/// agent ID happens to coincide by accident (we use distinct ids here
/// but the SQL must reject the cross-tenant join regardless).
#[tokio::test]
async fn tenant_isolation_prevents_cross_tenant_read() {
    let h = build_harness().await;
    let a_id = seed_agent_with_id(
        &h.pool,
        TENANT_A,
        "tenant-a-agent",
        SelfReflectionScope::OwnTenantHistory,
    )
    .await;
    let b_id = seed_agent_with_id(
        &h.pool,
        TENANT_B,
        "tenant-b-agent",
        SelfReflectionScope::OwnTenantHistory,
    )
    .await;
    let sess_a = seed_session(&h.pool, &a_id, "scope-a").await;
    let sess_b = seed_session(&h.pool, &b_id, "scope-b").await;
    insert_audit(&h.pool, &a_id, Some(&sess_a), "tool_call", "tenant-a-1").await;
    insert_audit(&h.pool, &b_id, Some(&sess_b), "tool_call", "tenant-b-1").await;

    // Agent A reads its tenant — must see ONLY tenant A's row.
    let tool_a = build_tool(
        &h.pool,
        TENANT_A,
        &a_id,
        SelfReflectionScope::OwnTenantHistory,
        Some(sess_a.clone()),
        Some("scope-a".to_string()),
    );
    let entries = poll_recent(&tool_a, 50, 1).await;
    assert_eq!(entries.len(), 1, "cross-tenant leak: {entries:?}");
    let note = entries[0].payload.get("note").and_then(|v| v.as_str()).unwrap_or_default();
    assert_eq!(note, "tenant-a-1");

    // Even when we try to ask for tenant B's agent_id from tenant A's
    // scope, the SQL must reject (the JOIN tenant_id won't match).
    let tool_cross = build_tool(
        &h.pool,
        TENANT_A,
        &b_id,
        SelfReflectionScope::OwnActivity,
        None,
        None,
    );
    let entries = tool_cross.recent_activity(50).await.expect("recent cross");
    assert!(
        entries.is_empty(),
        "cross-tenant query returned rows: {entries:?}"
    );
}
