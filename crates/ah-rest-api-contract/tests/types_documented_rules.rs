// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rules of the REST contract types in `src/types.rs` that their doc comments
//! and the specs promise, and that no other test of this crate pins down:
//!
//! - either statistics feature needs the LLM API Proxy
//!   (`specs/REST-Service/API.md` § Create Task / Session, `statistics`);
//! - an agent's report of its own session becomes the `agent_session_report`
//!   wire event and converts back unchanged (`specs/LLM-Request-Capture.md`,
//!   LRC-AREQ2);
//! - a `SessionStarted` that names an account, or only a policy, is
//!   account-bearing, in the event, in a replay and through the durable codec
//!   (`specs/Credentials-Management.md`, RAR-AREQ6);
//! - only `handle`, `manager` and `parentSessionId` narrow a session list by
//!   who its sessions are (`specs/REST-Service/API.md` § List Sessions);
//! - a badge forge kind, an Extras-defaults scope and an analytics tier are
//!   spelled as their JSON and read back from that spelling
//!   (`specs/Public-Telemetry-Badges.md`, `specs/REST-Service/API.md`
//!   § Extensions, `specs/Session-Analytics.md` § Aggregation Tiers);
//! - an annotation mark's `kind` is the tag its wire form carries
//!   (`specs/Agent-Feedback.md` § Annotations).
//!
//! No test doubles: the real contract types, their serde forms, and the
//! `ah_domain_types` values they convert to and from.
//!
//! @tag ah-rest-api-contract

use ah_domain_types::{AgentSessionReport, SessionAccountEvent, SessionLlmPolicySummary};
use ah_rest_api_contract::{
    AGENT_SESSION_REPORT_SOURCE_STATUS_LINE, AnalyticsQuery, AnalyticsScopeTier, AnnotationMark,
    AnnotationPoint, BadgeForgeKind, DURABLE_ACCOUNT_EVENT_CODEC, ExtensionOptionsScope,
    FilterQuery, SessionAgentSessionReportEvent, SessionEvent, StatisticsConfig,
    replay_account_lineage,
};
use serde_json::json;

/// Either statistics feature needs the LLM API Proxy, and with neither the
/// statistics ask for none: "Both statistics features require the LLM API
/// Proxy to intercept traffic, so enabling either will automatically spawn
/// the proxy" (`specs/REST-Service/API.md` § Create Task / Session, `statistics`;
/// `StatisticsConfig::requires_proxy`).
///
/// Kills `StatisticsConfig::requires_proxy -> bool with false`.
///
/// @spec specs/REST-Service/API.md
#[test]
fn either_statistics_feature_requires_the_llm_proxy() {
    for (wire, required) in [
        (json!({}), false),
        (
            json!({ "gatherTokenStats": false, "logLlmRequests": false }),
            false,
        ),
        (
            json!({ "gatherTokenStats": true, "logLlmRequests": false }),
            true,
        ),
        (
            json!({ "gatherTokenStats": false, "logLlmRequests": true }),
            true,
        ),
        (
            json!({ "gatherTokenStats": true, "logLlmRequests": true }),
            true,
        ),
    ] {
        let statistics: StatisticsConfig =
            serde_json::from_value(wire.clone()).expect("a statistics block parses");
        assert_eq!(statistics.requires_proxy(), required, "statistics {wire}");
    }
}

/// An agent's report of its own session becomes the `agent_session_report`
/// event the recorder appends ("the wire form of an in-process agent session
/// report"): the agent, its native session id (which finds a resumed
/// conversation's earlier sessions, `specs/LLM-Request-Capture.md`
/// LRC-AREQ2), its running total in millionths of a US dollar, whether it was
/// resumed, when it reported (Unix milliseconds) and where the id came from.
/// The in-process report comes back from the event unchanged, and a report
/// without a total or a known source keeps both unknown.
///
/// Kills `<impl From<&ah_domain_types::AgentSessionReport> for
/// SessionAgentSessionReportEvent>::from -> Self with Default::default()`.
///
/// @spec specs/LLM-Request-Capture.md
#[test]
fn an_agent_session_report_becomes_its_wire_event_and_back() {
    let report = AgentSessionReport {
        agent: "claude".to_string(),
        native_session_id: "5d0c3a8e-native-session".to_string(),
        total_cost_usd: Some(1.25),
        resumed: true,
        reported_at_ms: 1_764_800_000_123,
        source: AGENT_SESSION_REPORT_SOURCE_STATUS_LINE.to_string(),
    };
    let event = SessionAgentSessionReportEvent::from(&report);
    assert_eq!(
        event,
        SessionAgentSessionReportEvent {
            agent: b"claude".to_vec(),
            native_session_id: b"5d0c3a8e-native-session".to_vec(),
            total_cost_micro_usd: Some(1_250_000),
            resumed: true,
            timestamp: 1_764_800_000_123,
            source: b"status-line".to_vec(),
        }
    );
    assert_eq!(AgentSessionReport::from(&event), report);

    let bare = AgentSessionReport {
        total_cost_usd: None,
        resumed: false,
        source: String::new(),
        ..report
    };
    let event = SessionAgentSessionReportEvent::from(&bare);
    assert_eq!(event.native_session_id, bare.native_session_id.as_bytes());
    assert_eq!(event.total_cost_micro_usd, None);
    assert!(event.source.is_empty(), "{event:?}");
    assert_eq!(AgentSessionReport::from(&event), bare);
}

/// A `SessionStarted` that names an account, or only the repository policy
/// the session started under, is account-bearing ("`SessionStarted` /
/// `SessionResumed` that name an account (or a policy)",
/// `SessionEvent::account_event`). Replaying a recording that starts on an
/// account binds the session to it (`replay_account_lineage`;
/// `specs/Credentials-Management.md` RAR-AREQ6), and the durable codec the
/// `session_events` log is written with gives each event back with its time.
/// A start that names neither carries no account event.
///
/// Kills `replace && with || in SessionEvent::account_event`.
///
/// @spec specs/Credentials-Management.md
#[test]
fn a_session_start_naming_an_account_or_a_policy_is_account_bearing() {
    let on_account = SessionAccountEvent::SessionStarted {
        account: Some("corp-a".to_string()),
        provider: Some("anthropic".to_string()),
        policy: None,
    };
    let policy = SessionLlmPolicySummary {
        allowed_providers: Some(vec!["anthropic".to_string()]),
        allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
        history_exposed_repositories: vec!["api".to_string()],
    };
    let under_policy = SessionAccountEvent::SessionStarted {
        account: None,
        provider: None,
        policy: Some(policy.clone()),
    };

    let account_start =
        SessionEvent::session_started_bound(Some("corp-a"), Some("anthropic"), None, 10);
    assert_eq!(account_start.account_event(), Some(on_account.clone()));
    let replay = replay_account_lineage([&account_start]);
    assert_eq!(
        replay.associated_account(),
        Some("corp-a"),
        "a recording that starts on an account binds the session to it"
    );
    let policy_start = SessionEvent::session_started_bound(None, None, Some(&policy), 11);
    assert_eq!(policy_start.account_event(), Some(under_policy.clone()));
    assert_eq!(SessionEvent::session_started(12).account_event(), None);

    for (event, at_ms) in [(on_account, 10_u64), (under_policy, 11_u64)] {
        let (kind, payload) =
            (DURABLE_ACCOUNT_EVENT_CODEC.encode)(&event, at_ms).expect("the event encodes");
        assert_eq!(kind, "session_started");
        let decoded = (DURABLE_ACCOUNT_EVENT_CODEC.decode)(payload.as_str()).expect("decodes");
        assert_eq!(decoded, Some((event, at_ms)), "durable payload {payload}");
    }
}

/// A session list is narrowed by who its sessions are exactly when it names a
/// `handle`, a `manager` or a `parentSessionId` ("Filters by who a session
/// is", `specs/REST-Service/API.md` § List Sessions;
/// `FilterQuery::has_identity_filter`: a source that cannot tell lists
/// nothing under such a filter). Status, agent, project, organization, task
/// and paging narrow it by other things.
///
/// Kills `FilterQuery::has_identity_filter -> bool with true`.
///
/// @spec specs/REST-Service/API.md
#[test]
fn only_handle_manager_and_parent_filter_a_session_list_by_identity() {
    assert!(!FilterQuery::default().has_identity_filter());
    let other_filters: FilterQuery = serde_json::from_value(json!({
        "status": "running,queued",
        "agent": "claude",
        "project_id": "proj-1",
        "org_id": "org-1",
        "task_id": "task-1",
        "page": 2,
        "perPage": 20,
        "offset": 5,
        "after": "cursor-1"
    }))
    .expect("a filter query parses");
    assert!(!other_filters.has_identity_filter(), "{other_filters:?}");

    for (parameter, value) in [
        ("handle", "@reviewer"),
        ("manager", "fleet-manager"),
        ("parentSessionId", "ses-parent"),
    ] {
        let mut wire = json!({ "status": "running" });
        wire[parameter] = json!(value);
        let query: FilterQuery = serde_json::from_value(wire).expect("a filter query parses");
        assert!(query.has_identity_filter(), "{parameter}={value}");
    }
}

/// A forge kind's label is its JSON spelling (`github` | `gitlab` | `gitea` |
/// `other`, `specs/Public-Telemetry-Badges.md` § "Recorded `.ahr` Event
/// Payloads"), and `BadgeForgeKind::parse` gives the kind back from it; any
/// other label names no forge.
///
/// Kills `BadgeForgeKind::parse -> Option<Self> with None`.
///
/// @spec specs/Public-Telemetry-Badges.md
#[test]
fn a_badge_forge_kind_parses_back_from_its_label() {
    for (kind, label) in [
        (BadgeForgeKind::Github, "github"),
        (BadgeForgeKind::Gitlab, "gitlab"),
        (BadgeForgeKind::Gitea, "gitea"),
        (BadgeForgeKind::Other, "other"),
    ] {
        assert_eq!(kind.as_str(), label);
        assert_eq!(serde_json::to_value(kind).expect("json"), json!(label));
        assert_eq!(BadgeForgeKind::parse(label), Some(kind));
    }
    assert_eq!(BadgeForgeKind::parse("bitbucket"), None);
    assert_eq!(BadgeForgeKind::parse(""), None);
}

/// An Extras-defaults scope is spelled `org` | `team` | `workspace` | `repo` on
/// the wire (`ExtensionOptionsScope::as_str`, mirrored by the TypeScript
/// client's `ExtensionOptionsScope`), and `ExtensionOptionsScope::parse`
/// reads each token back, so a `?scope=` query names the scope its JSON
/// names; an unknown token is `None`.
///
/// Kills `ExtensionOptionsScope::parse -> Option<Self> with None`.
///
/// @spec specs/REST-Service/API.md
#[test]
fn an_extension_options_scope_parses_back_from_its_wire_token() {
    for (scope, token) in [
        (ExtensionOptionsScope::Org, "org"),
        (ExtensionOptionsScope::Team, "team"),
        (ExtensionOptionsScope::Workspace, "workspace"),
        (ExtensionOptionsScope::Repo, "repo"),
    ] {
        assert_eq!(scope.as_str(), token);
        assert_eq!(serde_json::to_value(scope).expect("json"), json!(token));
        assert_eq!(ExtensionOptionsScope::parse(token), Some(scope));
    }
    assert_eq!(ExtensionOptionsScope::parse("project"), None);
    assert_eq!(ExtensionOptionsScope::parse(""), None);
}

/// An analytics tier's discriminator is `session` / `project` / `global`
/// (`AnalyticsScopeTier::as_str`), the spelling an `AnalyticsQuery` carries
/// the tier in (`specs/Session-Analytics.md` § Aggregation Tiers).
///
/// Kills `AnalyticsScopeTier::as_str -> &'static str with ""`.
///
/// @spec specs/Session-Analytics.md
#[test]
fn an_analytics_tier_discriminator_is_its_wire_spelling() {
    for (tier, spelled) in [
        (AnalyticsScopeTier::Session, "session"),
        (AnalyticsScopeTier::Project, "project"),
        (AnalyticsScopeTier::Global, "global"),
    ] {
        assert_eq!(tier.as_str(), spelled);
        assert_eq!(serde_json::to_value(tier).expect("json"), json!(spelled));
        let query: AnalyticsQuery =
            serde_json::from_value(json!({ "scope": tier.as_str() })).expect("parses");
        assert_eq!(query.scope, tier);
        assert_eq!(query.id, None);
    }
}

/// `AnnotationMark::kind` is "the wire `kind` of this mark": the tag its
/// JSON carries (`pin`, `freehand`, `rectangle`, `ellipse`, `arrow`,
/// `strikethrough`; `specs/Agent-Feedback.md` § Annotations), from which the
/// mark reads back.
///
/// Kills `AnnotationMark::kind -> &'static str with "xyzzy"`.
///
/// @spec specs/Agent-Feedback.md
#[test]
fn an_annotation_mark_kind_is_its_wire_tag() {
    let from = AnnotationPoint::normalized(0.25, 0.5);
    let to = AnnotationPoint::normalized(0.75, 0.5);
    for (mark, kind) in [
        (AnnotationMark::Pin { at: from }, "pin"),
        (
            AnnotationMark::Freehand {
                points: vec![from, to],
            },
            "freehand",
        ),
        (AnnotationMark::Rectangle { from, to }, "rectangle"),
        (AnnotationMark::Ellipse { from, to }, "ellipse"),
        (AnnotationMark::Arrow { from, to }, "arrow"),
        (AnnotationMark::Strikethrough { from, to }, "strikethrough"),
    ] {
        assert_eq!(mark.kind(), kind);
        let wire = serde_json::to_value(&mark).expect("serialize");
        assert_eq!(wire["kind"], json!(mark.kind()), "{wire}");
        assert_eq!(
            serde_json::from_value::<AnnotationMark>(wire).expect("deserialize"),
            mark
        );
    }
}
