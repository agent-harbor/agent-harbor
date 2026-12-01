// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Built-in [`NotificationRoute`] defaults that ship with every binary.
//!
//! Per the spec § "Built-in defaults" these are evaluated **last** in the
//! resolver's precedence walk (DelegatedAgent → User → Tenant →
//! BuiltInDefault).  They are not persisted to the `notification_routes`
//! table; the resolver holds them in memory and consults them only when
//! no higher-precedence scope produced a matching rule.
//!
//! ## The defaults
//!
//! 1. `urgency >= Critical` → `SinkKind::PresenceAware`, priority 1000: the
//!    user's reach order one target at a time with the short Critical
//!    timeout (`critical_step_timeout_secs`, 20 s) — never every target at
//!    once (`specs/Notification-Routing.md` § Presence-Aware Resolution).
//! 2. Automation 2FA / login expired / CAPTCHA → `SinkKind::PresenceAware`.
//! 3. Default catch-all → `SinkKind::WebUiInbox` + `FirstAvailable`,
//!    priority 0.
//!
//! A.3 shipped these with `WebUiInbox` in place of `PresenceAware`, because
//! the presence-aware walk did not exist. A.10b built it (the escalation
//! engine, `crate::escalation`), so the routes now carry the sink kind the
//! spec names. Where no escalation engine is installed, a presence-aware
//! route still reaches the inbox through the router's last-resort fallback.
//!
//! ## Owner id sentinel
//!
//! Built-in routes carry a stable sentinel `owner_id = "builtin"` so any
//! downstream code that filters by owner id (e.g. an admin UI listing the
//! tenant's "effective rules" view) can identify them deterministically.
//!
//! ## Id stability
//!
//! Built-in route ids are constants — fresh UUIDv7 values minted once
//! here, hardcoded so tests can refer to them by id.  Picking
//! deterministic ids also means the resolver's stable tie-breaker (id
//! comparison) doesn't churn across server restarts.

use crate::model::{
    FanoutMode, MatchFilter, NotificationKind, NotificationKindMatcher, NotificationRoute,
    OwnerScope, SinkKind, Urgency,
};
use chrono::{TimeZone, Utc};
use uuid::Uuid;

/// Sentinel `owner_id` used by every built-in route.
pub const BUILTIN_OWNER_ID: &str = "builtin";

/// Sentinel `org_id` used by built-in routes — the resolver applies
/// them uniformly across every tenant by treating the `BuiltInDefault`
/// scope as in-memory rather than DB-backed, so the tenant id is purely
/// cosmetic.  We use a fixed string so UI surfaces that group rows by
/// tenant render it consistently.
pub const BUILTIN_TENANT_ID: &str = "builtin";

/// Stable UUIDs for the built-in routes.  Kept as `Uuid::from_u128`
/// constants so the same id is produced on every boot — important for
/// the resolver's id-based tie-breaker and for tests that reference
/// these by id.
const BUILTIN_CRITICAL_ID: Uuid = Uuid::from_u128(0xb1a1_b1a1_b1a1_b1a1_b1a1_b1a1_b1a1_b1a1);
const BUILTIN_AUTOMATION_ID: Uuid = Uuid::from_u128(0xb2a2_b2a2_b2a2_b2a2_b2a2_b2a2_b2a2_b2a2);
const BUILTIN_CATCHALL_ID: Uuid = Uuid::from_u128(0xb3a3_b3a3_b3a3_b3a3_b3a3_b3a3_b3a3_b3a3);
const BUILTIN_URGENT_CALL_ID: Uuid = Uuid::from_u128(0xb4a4_b4a4_b4a4_b4a4_b4a4_b4a4_b4a4_b4a4);

/// Return the standard set of built-in routes.  Order is not load-bearing
/// — the resolver sorts by priority + id — but we list them in the same
/// order the spec presents them.
pub fn builtin_routes() -> Vec<NotificationRoute> {
    // Pick a fixed timestamp so the `created_at` / `updated_at` columns
    // are deterministic across boots.  We use 2026-01-01T00:00:00Z so
    // any inadvertent inclusion of built-ins in `list_notification_routes`
    // output is obviously a static value.
    let ts = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();

    vec![
        // 1) Critical urgency → the reach order, one target at a time, with
        //    the short Critical timeout.
        NotificationRoute {
            id: BUILTIN_CRITICAL_ID,
            org_id: BUILTIN_TENANT_ID.to_string(),
            owner_scope: OwnerScope::BuiltInDefault,
            owner_id: BUILTIN_OWNER_ID.to_string(),
            name: Some("builtin: critical reach order".to_string()),
            match_filter: MatchFilter {
                urgency_min: Some(Urgency::Critical),
                ..Default::default()
            },
            sink_kind: SinkKind::PresenceAware,
            sink_config: serde_json::json!({ "critical_step_timeout_secs": 20 }),
            priority: 1000,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
            created_at: ts,
            updated_at: ts,
        },
        // 2) Automation 2FA / login-expired / CAPTCHA — presence-aware.
        NotificationRoute {
            id: BUILTIN_AUTOMATION_ID,
            org_id: BUILTIN_TENANT_ID.to_string(),
            owner_scope: OwnerScope::BuiltInDefault,
            owner_id: BUILTIN_OWNER_ID.to_string(),
            name: Some("builtin: automation attention".to_string()),
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    NotificationKind::AutomationTwoFactor,
                    NotificationKind::AutomationLoginExpired,
                    NotificationKind::AutomationCaptcha,
                ])),
                ..Default::default()
            },
            sink_kind: SinkKind::PresenceAware,
            sink_config: serde_json::Value::Null,
            priority: 500,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
            created_at: ts,
            updated_at: ts,
        },
        // 3) UrgentCall → the reach order one target at a time (the screen
        //    the user is at, their phone, their chat channel), 45 s per
        //    target, "at the screen" meaning input within 2 minutes
        //    (Voice-Channel.md → Urgent Calls). The user's own route replaces
        //    it. Priority above the Critical rule so a Critical call keeps the
        //    call settings and only shortens each target's turn.
        NotificationRoute {
            id: BUILTIN_URGENT_CALL_ID,
            org_id: BUILTIN_TENANT_ID.to_string(),
            owner_scope: OwnerScope::BuiltInDefault,
            owner_id: BUILTIN_OWNER_ID.to_string(),
            name: Some("builtin: urgent call reach order".to_string()),
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    NotificationKind::UrgentCall,
                ])),
                ..Default::default()
            },
            sink_kind: SinkKind::PresenceAware,
            sink_config: serde_json::json!({
                "step_timeout_secs": 45,
                "critical_step_timeout_secs": 20,
                "idle_limit_secs": 120
            }),
            priority: 1100,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
            created_at: ts,
            updated_at: ts,
        },
        // 4) Catch-all: WebUI inbox, FirstAvailable, priority 0.  Ensures
        //    no notification ever falls through with zero deliveries.
        NotificationRoute {
            id: BUILTIN_CATCHALL_ID,
            org_id: BUILTIN_TENANT_ID.to_string(),
            owner_scope: OwnerScope::BuiltInDefault,
            owner_id: BUILTIN_OWNER_ID.to_string(),
            name: Some("builtin: catch-all to webui inbox".to_string()),
            match_filter: MatchFilter::default(),
            sink_kind: SinkKind::WebUiInbox,
            sink_config: serde_json::Value::Null,
            priority: 0,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
            created_at: ts,
            updated_at: ts,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_routes_are_well_formed() {
        let rs = builtin_routes();
        assert_eq!(rs.len(), 4);
        let call = rs.iter().find(|r| r.priority == 1100).expect("urgent call");
        assert_eq!(call.sink_kind, SinkKind::PresenceAware);
        assert_eq!(call.sink_config["step_timeout_secs"], 45);
        assert_eq!(call.sink_config["idle_limit_secs"], 120);
        // Every built-in must be in BuiltInDefault scope + enabled.
        for r in &rs {
            assert_eq!(r.owner_scope, OwnerScope::BuiltInDefault);
            assert_eq!(r.owner_id, BUILTIN_OWNER_ID);
            assert!(r.enabled);
        }
        // Catch-all must have priority 0 and an empty filter.
        let catchall = rs.iter().find(|r| r.priority == 0).expect("catch-all");
        assert_eq!(catchall.match_filter, MatchFilter::default());
        // Critical rule: urgency_min = Critical, walked presence-aware with
        // the short timeout, never fanned out.
        let crit = rs.iter().find(|r| r.priority == 1000).expect("critical");
        assert_eq!(crit.match_filter.urgency_min, Some(Urgency::Critical));
        assert_eq!(crit.sink_kind, SinkKind::PresenceAware);
        assert_eq!(crit.fanout, FanoutMode::FirstAvailable);
        assert_eq!(crit.sink_config["critical_step_timeout_secs"], 20);
    }
}
