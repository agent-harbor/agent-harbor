// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test fixtures shared between unit tests and the integration
//! tests in `tests/lifecycle_integration.rs`.

use ah_domain_types::delegated_agent::{
    AuditLogLevel, DelegatedAgent, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope,
};
use chrono::Utc;
use std::collections::BTreeMap;

/// Build a `DelegatedAgent` with the supplied `session_scope`.  Other
/// fields use plausible defaults from the F.1 sample agent.
pub fn sample_agent_with_scope(scope: SessionScope) -> DelegatedAgent {
    let now = Utc::now();
    DelegatedAgent {
        id: "agent-1".into(),
        tenant_id: "tenant-1".into(),
        workspace_id: "ws-1".into(),
        name: "test-agent".into(),
        purpose: "Test fixture".into(),
        created_by_ah_user_id: "user-1".into(),
        created_at: now,
        updated_at: now,
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "profile-stub".into(),
        workspace_template_id: "tpl-1".into(),
        session_scope: scope,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: BTreeMap::new(),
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
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 50.0,
        display_name: "Test Agent".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
        paused_due_to_cost_budget: false,
    }
}
