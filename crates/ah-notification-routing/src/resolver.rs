// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Route resolution algorithm for the Notification Routing subsystem.
//!
//! Implements the precedence chain documented in
//! `specs/Notification-Routing.md` § "Route resolution order":
//!
//! ```text
//!   1. DelegatedAgent (if notif.source = DelegatedAgent { id })
//!      — only rules owned by that delegated agent's approval_routing.
//!   2. User (recipient.user_id) — user's personal rules.
//!   3. Tenant (recipient.org_id) — tenant-wide defaults.
//!   4. BuiltInDefault — shipped fallback.
//! ```
//!
//! Higher-precedence scope **terminates collection**: a user who has at
//! least one matching `User`-scoped rule does NOT get tenant-wide
//! defaults added on top.  Rules within a scope are evaluated against the
//! notification's [`MatchFilter`] then sorted by `priority` desc with
//! `id` as a stable tie-breaker.
//!
//! The `BuiltInDefault` scope is supplied to the resolver via
//! [`RouteResolver::with_builtin_routes`] (or fetched from
//! [`crate::builtin::builtin_routes`] by callers); it is **not**
//! persisted to the database.  This avoids polluting per-tenant rows with
//! routes that every tenant gets for free, and keeps the shipped defaults
//! versionable in code.
//!
//! ## Time-of-day evaluation
//!
//! The spec's [`TimeWindow`] carries an optional IANA timezone.  This
//! crate does not (yet) depend on `chrono-tz`, so for A.3 we evaluate
//! `time_of_day` windows in UTC.  Routes that need precise per-timezone
//! evaluation can express the window in UTC explicitly; the resolver
//! documents this constraint in the module docs so spec readers aren't
//! surprised when a `timezone = "Europe/Berlin"` window matches as if it
//! were UTC.  The honest mapping to chrono-tz is a stand-alone follow-up
//! that lands when a downstream test demands it.
//!
//! ## Clock injection
//!
//! Tests need to drive the `time_of_day` evaluation against a fixed
//! clock; rather than thread an `Arc<dyn Clock>` through every public
//! method, we accept an optional `now: DateTime<Utc>` override on the
//! [`RouteResolver::resolve_at`] entry point.  The default
//! [`RouteResolver::resolve`] uses `Utc::now()`.

use crate::model::{
    MatchFilter, Notification, NotificationKindMatcher, NotificationRecipient, NotificationRoute,
    NotificationSource, OwnerScope, RecipientMatcher, SourcePatternMatcher, TimeWindow,
};
use crate::store::{ListRoutesFilter, NotificationStore, StoreError};
use chrono::{DateTime, NaiveTime, Utc};
use std::sync::Arc;

/// Errors surfaced by [`RouteResolver`].
#[derive(Debug, thiserror::Error)]
pub enum ResolverError {
    /// Bubbled up from the persistence layer when fetching candidate
    /// routes.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Resolves the ordered list of [`NotificationRoute`]s that apply to a
/// given [`Notification`].
///
/// Built once during dependency wiring; cheap to clone (every field is
/// `Arc`-shared).
#[derive(Clone)]
pub struct RouteResolver {
    store: Arc<NotificationStore>,
    /// Lowest-precedence in-memory fallback rules.  Not persisted.
    /// Defaults to [`crate::builtin::builtin_routes`] when constructed
    /// via [`RouteResolver::new`].
    builtin_routes: Arc<Vec<NotificationRoute>>,
    /// Live client attention state (A.10a), for the `presence_state` match
    /// filter. Without it a route that names a presence state never
    /// matches, the conservative A.3 behaviour.
    screens: Option<crate::presence::InMemoryScreens>,
}

impl RouteResolver {
    /// Build a resolver that ships the standard built-in defaults from
    /// [`crate::builtin::builtin_routes`].
    pub fn new(store: Arc<NotificationStore>) -> Self {
        Self::with_builtin_routes(store, crate::builtin::builtin_routes())
    }

    /// Build a resolver with caller-supplied built-in defaults.  Useful
    /// in tests so a specific fallback ruleset can be exercised in
    /// isolation.
    pub fn with_builtin_routes(
        store: Arc<NotificationStore>,
        builtin_routes: Vec<NotificationRoute>,
    ) -> Self {
        Self {
            store,
            builtin_routes: Arc::new(builtin_routes),
            screens: None,
        }
    }

    /// Borrow the underlying store — useful for callers that need to
    /// share the resolver's pool (the rest-server wires the resolver +
    /// the sink registry against the same store handle).
    /// Evaluate `presence_state` filters against this live attention state
    /// (Notification-Routing.md § Whereabouts: `Active` while some device is
    /// at the screen under the route's idle limit, `Idle` otherwise).
    pub fn with_screens(mut self, screens: crate::presence::InMemoryScreens) -> Self {
        self.screens = Some(screens);
        self
    }

    /// Whether `route`'s `presence_state` filter (if any) holds for `notif`.
    fn presence_matches(
        &self,
        route: &NotificationRoute,
        notif: &Notification,
        now: DateTime<Utc>,
    ) -> bool {
        use crate::model::{NotificationRecipient, PresenceStateMatcher};
        let Some(wanted) = &route.match_filter.presence_state else {
            return true;
        };
        if matches!(wanted, PresenceStateMatcher::Any) {
            return true;
        }
        let (Some(screens), NotificationRecipient::User(user)) = (&self.screens, &notif.recipient)
        else {
            return false;
        };
        let active = !screens
            .present_at(
                &notif.org_id,
                user,
                crate::reach::idle_limit(&route.sink_config),
                now,
            )
            .is_empty();
        match wanted {
            PresenceStateMatcher::Active => active,
            PresenceStateMatcher::Idle => !active,
            PresenceStateMatcher::Any => true,
        }
    }

    pub fn store(&self) -> &Arc<NotificationStore> {
        &self.store
    }

    /// Resolve the matching routes for `notif` using `Utc::now()` as the
    /// time-of-day evaluation clock.
    pub async fn resolve(
        &self,
        notif: &Notification,
    ) -> Result<Vec<NotificationRoute>, ResolverError> {
        self.resolve_at(notif, Utc::now()).await
    }

    /// Same as [`Self::resolve`] but with a caller-supplied clock — the
    /// integration tests for `route_time_of_day_filter` use this so the
    /// window math is deterministic regardless of when the test runs.
    pub async fn resolve_at(
        &self,
        notif: &Notification,
        now: DateTime<Utc>,
    ) -> Result<Vec<NotificationRoute>, ResolverError> {
        // Walk the precedence chain.  As soon as a scope produces at
        // least one matching route we stop — see the spec note about
        // higher-precedence scope termination.
        for scope_step in self.candidate_scopes(notif) {
            let candidates = self.fetch_scope_candidates(notif, scope_step).await?;
            let matched: Vec<NotificationRoute> = candidates
                .into_iter()
                .filter(|r| {
                    r.enabled
                        && match_filter(&r.match_filter, notif, now)
                        && self.presence_matches(r, notif, now)
                })
                .collect();
            if !matched.is_empty() {
                return Ok(sort_routes(matched));
            }
        }
        Ok(Vec::new())
    }

    /// Build the ordered list of scopes to probe for the given
    /// notification.  Always includes the `BuiltInDefault` scope as the
    /// final fallback; conditionally includes `DelegatedAgent` when the
    /// source is a delegated agent.
    fn candidate_scopes(&self, notif: &Notification) -> Vec<ScopeStep> {
        let mut out: Vec<ScopeStep> = Vec::with_capacity(4);
        if let NotificationSource::DelegatedAgent {
            delegated_agent_id, ..
        } = &notif.source
        {
            out.push(ScopeStep::DelegatedAgent(delegated_agent_id.clone()));
        }
        if let NotificationRecipient::User(user_id) = &notif.recipient {
            out.push(ScopeStep::User(user_id.clone()));
        }
        out.push(ScopeStep::Tenant(notif.org_id.clone()));
        out.push(ScopeStep::BuiltInDefault);
        out
    }

    async fn fetch_scope_candidates(
        &self,
        notif: &Notification,
        step: ScopeStep,
    ) -> Result<Vec<NotificationRoute>, ResolverError> {
        match step {
            ScopeStep::DelegatedAgent(agent_id) => Ok(self
                .store
                .list_routes(
                    &notif.org_id,
                    &ListRoutesFilter {
                        owner_scope: Some(OwnerScope::DelegatedAgent),
                        owner_id: Some(agent_id),
                        enabled: Some(true),
                    },
                )
                .await?),
            ScopeStep::User(user_id) => Ok(self
                .store
                .list_routes(
                    &notif.org_id,
                    &ListRoutesFilter {
                        owner_scope: Some(OwnerScope::User),
                        owner_id: Some(user_id),
                        enabled: Some(true),
                    },
                )
                .await?),
            ScopeStep::Tenant(org_id) => Ok(self
                .store
                .list_routes(
                    &org_id,
                    &ListRoutesFilter {
                        owner_scope: Some(OwnerScope::Tenant),
                        owner_id: None,
                        enabled: Some(true),
                    },
                )
                .await?),
            ScopeStep::BuiltInDefault => {
                // Built-in routes are stored in memory and apply to
                // every tenant uniformly.  We hand back a clone so the
                // caller can sort + mutate freely.
                Ok(self.builtin_routes.as_ref().clone())
            }
        }
    }
}

/// One step in the precedence walk performed by [`RouteResolver::resolve_at`].
#[derive(Debug, Clone)]
enum ScopeStep {
    DelegatedAgent(String),
    User(String),
    Tenant(String),
    BuiltInDefault,
}

/// Sort a set of matching routes by descending priority, with the route
/// id used as a tie-breaker so the order is stable across invocations.
fn sort_routes(mut routes: Vec<NotificationRoute>) -> Vec<NotificationRoute> {
    routes.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
    routes
}

/// Public so the resolver tests + the router can re-use the same predicate.
pub fn match_filter(filter: &MatchFilter, notif: &Notification, now: DateTime<Utc>) -> bool {
    // Empty filter matches all notifications (spec § "Match filter
    // semantics").  An empty filter has every field set to `None`, so
    // the default-pass loop below already produces the right answer; we
    // keep the early-return for readability.
    if is_empty_filter(filter) {
        return true;
    }

    if let Some(kind_matcher) = &filter.kind {
        if !match_kind(kind_matcher, notif) {
            return false;
        }
    }
    if let Some(urgency_min) = filter.urgency_min {
        if notif.urgency < urgency_min {
            return false;
        }
    }
    if let Some(source_matcher) = &filter.source {
        if !match_source(source_matcher, notif) {
            return false;
        }
    }
    if let Some(window) = &filter.time_of_day {
        if !match_time_of_day(window, now) {
            return false;
        }
    }
    if let Some(recipient_matcher) = &filter.recipient {
        if !match_recipient(recipient_matcher, notif) {
            return false;
        }
    }
    // `presence_state` needs live attention state, which this pure
    // function does not have; `RouteResolver::presence_matches` evaluates it
    // (A.10a) and refuses it when the resolver has no attention state.
    true
}

fn is_empty_filter(f: &MatchFilter) -> bool {
    f.kind.is_none()
        && f.urgency_min.is_none()
        && f.source.is_none()
        && f.time_of_day.is_none()
        && f.presence_state.is_none()
        && f.recipient.is_none()
}

fn match_kind(matcher: &NotificationKindMatcher, notif: &Notification) -> bool {
    match matcher {
        NotificationKindMatcher::AnyOf(kinds) => kinds.contains(&notif.kind),
        NotificationKindMatcher::NoneOf(kinds) => !kinds.contains(&notif.kind),
    }
}

fn match_source(matcher: &SourcePatternMatcher, notif: &Notification) -> bool {
    if matcher.source_kind != notif.source.kind_str() {
        return false;
    }
    if let Some(expected_ref) = &matcher.source_ref {
        match notif.source.ref_str() {
            Some(actual) => {
                if &actual != expected_ref {
                    return false;
                }
            }
            None => return false,
        }
    }
    true
}

fn match_recipient(matcher: &RecipientMatcher, notif: &Notification) -> bool {
    match (matcher, &notif.recipient) {
        (RecipientMatcher::UserId(expected), NotificationRecipient::User(actual)) => {
            expected == actual
        }
        (RecipientMatcher::Role(expected_role), NotificationRecipient::Role { role, .. }) => {
            expected_role == role
        }
        // Mismatched discriminator → no match.
        _ => false,
    }
}

/// Evaluate a [`TimeWindow`].  For A.3 we only honor UTC; a `timezone`
/// field different from `None` / `"UTC"` is treated as UTC and a single
/// `tracing::debug!` is emitted so future deployments can audit the gap
/// without breaking the build.
fn match_time_of_day(window: &TimeWindow, now: DateTime<Utc>) -> bool {
    let Some(start) = parse_hhmm(&window.start) else {
        tracing::warn!(start = %window.start, "invalid time_of_day.start; treating as no-match");
        return false;
    };
    let Some(end) = parse_hhmm(&window.end) else {
        tracing::warn!(end = %window.end, "invalid time_of_day.end; treating as no-match");
        return false;
    };

    if let Some(tz_name) = window.timezone.as_deref() {
        if !tz_is_utc(tz_name) {
            tracing::debug!(
                timezone = %tz_name,
                "time_of_day timezone is not UTC; A.3 evaluates against UTC. \
                 Express the window in UTC explicitly for now.",
            );
        }
    }

    // `now` is already in UTC; extract its NaiveTime directly.
    in_window(start, end, now.naive_utc().time())
}

fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    let (h, m) = s.split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    NaiveTime::from_hms_opt(h, m, 0)
}

fn tz_is_utc(tz: &str) -> bool {
    // Be permissive about case + the common synonyms — anything else
    // triggers the warning above but is still evaluated as UTC.
    matches!(
        tz.to_ascii_uppercase().as_str(),
        "UTC" | "GMT" | "Z" | "+00:00" | "+0000"
    )
}

/// Returns true when `now` is inside the `[start, end]` window (inclusive
/// on both ends).  Handles the wrap-around case (e.g. `22:00 → 06:00`)
/// by checking `now >= start OR now <= end`.
fn in_window(start: NaiveTime, end: NaiveTime, now: NaiveTime) -> bool {
    use std::cmp::Ordering;
    match start.cmp(&end) {
        Ordering::Less | Ordering::Equal => now >= start && now <= end,
        Ordering::Greater => now >= start || now <= end,
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, FanoutMode, MatchFilter, NewNotification, NewNotificationRoute,
        NotificationKind, NotificationKindMatcher, NotificationPayload, NotificationRecipient,
        NotificationSource, OwnerScope, SinkKind, Urgency,
    };
    use chrono::TimeZone;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tempfile::TempDir;
    use uuid::Uuid;

    async fn fresh_store() -> (Arc<NotificationStore>, TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("nr.sqlite");
        let url = format!("sqlite:{}", path.display());
        let options = SqliteConnectOptions::from_str(&url).expect("parse").create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("pool");
        let store = Arc::new(NotificationStore::new(pool));
        store.run_migrations().await.expect("migrate");
        (store, tmp)
    }

    fn sample_notification(tenant: &str) -> Notification {
        let body = sample_new_notification();
        Notification {
            id: Uuid::now_v7(),
            org_id: tenant.to_string(),
            recipient: body.recipient,
            kind: body.kind,
            urgency: body.urgency,
            source: body.source,
            trust: crate::model::Trust::Substrate,
            payload: body.payload,
            expect_response: body.expect_response,
            response_schema: body.response_schema,
            state: crate::model::NotificationState::Pending,
            created_at: Utc::now(),
            expires_at: body.expires_at,
            completed_at: None,
            correlation_id: body.correlation_id,
            idempotency_key: body.idempotency_key,
        }
    }

    fn sample_new_notification() -> NewNotification {
        NewNotification {
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind: NotificationKind::DraftApproval,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "hi".to_string(),
                body: None,
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            expires_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    fn route_for_kind(
        scope: OwnerScope,
        owner_id: &str,
        kind: NotificationKind,
        priority: i32,
    ) -> NewNotificationRoute {
        NewNotificationRoute {
            owner_scope: scope,
            owner_id: owner_id.to_string(),
            name: None,
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![kind])),
                ..Default::default()
            },
            sink_kind: SinkKind::WebUiInbox,
            sink_config: serde_json::Value::Null,
            priority,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
        }
    }

    #[tokio::test]
    async fn user_scope_terminates_collection_above_tenant() {
        let (store, _tmp) = fresh_store().await;
        // User rule + tenant rule on the same kind; user must win and
        // tenant must NOT be added on top.
        let user_route = store
            .create_route(
                "t",
                route_for_kind(
                    OwnerScope::User,
                    "user-1",
                    NotificationKind::DraftApproval,
                    50,
                ),
            )
            .await
            .expect("user");
        let _tenant_route = store
            .create_route(
                "t",
                route_for_kind(
                    OwnerScope::Tenant,
                    "t",
                    NotificationKind::DraftApproval,
                    100,
                ),
            )
            .await
            .expect("tenant");
        let resolver = RouteResolver::with_builtin_routes(store, vec![]);
        let notif = sample_notification("t");
        let resolved = resolver.resolve(&notif).await.expect("resolve");
        assert_eq!(resolved.len(), 1, "tenant rule must NOT be added on top");
        assert_eq!(resolved[0].id, user_route.id);
    }

    #[tokio::test]
    async fn delegated_agent_scope_overrides_user() {
        let (store, _tmp) = fresh_store().await;
        let da_route = store
            .create_route(
                "t",
                route_for_kind(
                    OwnerScope::DelegatedAgent,
                    "agent-1",
                    NotificationKind::DraftApproval,
                    10,
                ),
            )
            .await
            .expect("da");
        let _user_route = store
            .create_route(
                "t",
                route_for_kind(
                    OwnerScope::User,
                    "user-1",
                    NotificationKind::DraftApproval,
                    1000,
                ),
            )
            .await
            .expect("user");
        let resolver = RouteResolver::with_builtin_routes(store, vec![]);
        let mut notif = sample_notification("t");
        notif.source = NotificationSource::DelegatedAgent {
            delegated_agent_id: "agent-1".to_string(),
            session_id: None,
        };
        let resolved = resolver.resolve(&notif).await.expect("resolve");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, da_route.id);
    }

    #[tokio::test]
    async fn falls_back_to_builtin_when_no_db_routes() {
        let (store, _tmp) = fresh_store().await;
        // Catch-all builtin: empty filter, lowest priority.
        let builtin = NotificationRoute {
            id: Uuid::nil(),
            org_id: "t".to_string(),
            owner_scope: OwnerScope::BuiltInDefault,
            owner_id: "builtin".to_string(),
            name: Some("catch-all".to_string()),
            match_filter: MatchFilter::default(),
            sink_kind: SinkKind::WebUiInbox,
            sink_config: serde_json::Value::Null,
            priority: 0,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let resolver = RouteResolver::with_builtin_routes(store, vec![builtin]);
        let notif = sample_notification("t");
        let resolved = resolver.resolve(&notif).await.expect("resolve");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].owner_scope, OwnerScope::BuiltInDefault);
    }

    #[test]
    fn match_filter_urgency_min_passes_and_blocks() {
        let now = Utc.timestamp_opt(0, 0).unwrap();
        let mut notif = make_notif(NotificationKind::DraftApproval, Urgency::Low);
        let filter = MatchFilter {
            urgency_min: Some(Urgency::High),
            ..Default::default()
        };
        assert!(!match_filter(&filter, &notif, now));
        notif.urgency = Urgency::High;
        assert!(match_filter(&filter, &notif, now));
        notif.urgency = Urgency::Critical;
        assert!(match_filter(&filter, &notif, now));
    }

    #[test]
    fn match_filter_kind_any_and_none_of() {
        let now = Utc.timestamp_opt(0, 0).unwrap();
        let notif = make_notif(NotificationKind::DraftApproval, Urgency::Medium);
        let any_filter = MatchFilter {
            kind: Some(NotificationKindMatcher::AnyOf(vec![
                NotificationKind::DraftApproval,
            ])),
            ..Default::default()
        };
        assert!(match_filter(&any_filter, &notif, now));
        let none_filter = MatchFilter {
            kind: Some(NotificationKindMatcher::NoneOf(vec![
                NotificationKind::DraftApproval,
            ])),
            ..Default::default()
        };
        assert!(!match_filter(&none_filter, &notif, now));
    }

    #[test]
    fn match_filter_source_kind_and_ref() {
        let now = Utc.timestamp_opt(0, 0).unwrap();
        let mut notif = make_notif(NotificationKind::DraftApproval, Urgency::Medium);
        // Default notif source is Infrastructure { component: "test" }.
        let filter_kind_only = MatchFilter {
            source: Some(SourcePatternMatcher {
                source_kind: "infrastructure".to_string(),
                source_ref: None,
            }),
            ..Default::default()
        };
        assert!(match_filter(&filter_kind_only, &notif, now));

        // Source kind that doesn't match the notification's source.
        let filter_wrong_kind = MatchFilter {
            source: Some(SourcePatternMatcher {
                source_kind: "delegated_agent".to_string(),
                source_ref: None,
            }),
            ..Default::default()
        };
        assert!(!match_filter(&filter_wrong_kind, &notif, now));

        // Source ref discriminates among same-kind sources.
        notif.source = NotificationSource::DelegatedAgent {
            delegated_agent_id: "agent-A".to_string(),
            session_id: None,
        };
        let filter_ref_match = MatchFilter {
            source: Some(SourcePatternMatcher {
                source_kind: "delegated_agent".to_string(),
                source_ref: Some("agent-A".to_string()),
            }),
            ..Default::default()
        };
        assert!(match_filter(&filter_ref_match, &notif, now));
        let filter_ref_miss = MatchFilter {
            source: Some(SourcePatternMatcher {
                source_kind: "delegated_agent".to_string(),
                source_ref: Some("agent-B".to_string()),
            }),
            ..Default::default()
        };
        assert!(!match_filter(&filter_ref_miss, &notif, now));
    }

    #[test]
    fn match_filter_recipient_user_id_and_role() {
        let now = Utc.timestamp_opt(0, 0).unwrap();
        let mut notif = make_notif(NotificationKind::DraftApproval, Urgency::Medium);
        // notif.recipient = User("user-1") by default.
        let filter_user_match = MatchFilter {
            recipient: Some(RecipientMatcher::UserId("user-1".to_string())),
            ..Default::default()
        };
        assert!(match_filter(&filter_user_match, &notif, now));

        let filter_user_miss = MatchFilter {
            recipient: Some(RecipientMatcher::UserId("user-2".to_string())),
            ..Default::default()
        };
        assert!(!match_filter(&filter_user_miss, &notif, now));

        // Role matcher against a User recipient never matches.
        let filter_role_vs_user = MatchFilter {
            recipient: Some(RecipientMatcher::Role("admin".to_string())),
            ..Default::default()
        };
        assert!(!match_filter(&filter_role_vs_user, &notif, now));

        // Switch the notification to a Role recipient and re-check.
        notif.recipient = NotificationRecipient::Role {
            role: "admin".to_string(),
            org_id: "t".to_string(),
        };
        let filter_role_match = MatchFilter {
            recipient: Some(RecipientMatcher::Role("admin".to_string())),
            ..Default::default()
        };
        assert!(match_filter(&filter_role_match, &notif, now));
        let filter_role_miss = MatchFilter {
            recipient: Some(RecipientMatcher::Role("operator".to_string())),
            ..Default::default()
        };
        assert!(!match_filter(&filter_role_miss, &notif, now));
    }

    #[test]
    fn time_of_day_window_simple_and_wraparound() {
        // 08:00 UTC, window 06:00-12:00 → in window.
        let now = Utc.with_ymd_and_hms(2026, 6, 8, 8, 0, 0).unwrap();
        let win = TimeWindow {
            start: "06:00".to_string(),
            end: "12:00".to_string(),
            timezone: Some("UTC".to_string()),
        };
        assert!(match_time_of_day(&win, now));

        // 08:00 UTC, window 22:00-06:00 → outside window.
        let win = TimeWindow {
            start: "22:00".to_string(),
            end: "06:00".to_string(),
            timezone: Some("UTC".to_string()),
        };
        assert!(!match_time_of_day(&win, now));

        // 23:00 UTC, window 22:00-06:00 → inside wraparound window.
        let now = Utc.with_ymd_and_hms(2026, 6, 8, 23, 0, 0).unwrap();
        assert!(match_time_of_day(&win, now));

        // 02:00 UTC, window 22:00-06:00 → inside wraparound window.
        let now = Utc.with_ymd_and_hms(2026, 6, 8, 2, 0, 0).unwrap();
        assert!(match_time_of_day(&win, now));
    }

    fn make_notif(kind: NotificationKind, urgency: Urgency) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: "t".to_string(),
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind,
            urgency,
            source: NotificationSource::Infrastructure {
                component: "test".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "x".to_string(),
                body: None,
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            state: crate::model::NotificationState::Pending,
            created_at: Utc::now(),
            expires_at: None,
            completed_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }
}
