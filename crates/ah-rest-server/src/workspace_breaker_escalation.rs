// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The escalation page of a tripped workspace circuit breaker
//! (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker",
//! item 10; milestone M7).
//!
//! # What is paged, and to whom
//!
//! When the breaker of a workspace configured by a Workspace Template trips
//! (`crate::workspace_breaker`, M6), the `spend.approve` escalation chain of
//! the workspace's organization context is paged: its roles in chain order
//! (`[org.escalation]` `spend.approve`, else `default`;
//! [`ah_org_context::OrgContext::circuit_breaker_escalation_chain`]), expanded
//! to the people who hold them
//! ([`ah_org_context::OrgContext::circuit_breaker_escalation_people`]). The
//! last role of the chain is the human of last resort the template names
//! (`CircuitBreakerPolicy::escalation_target_role`).
//!
//! The page is **one** notification per tripped window epoch: the escalation
//! item. It names the whole chain, its people in chain order
//! (`extras.recipients`), and is delivered, as an escalation chain is read
//! ("first reachable wins", `specs/Organizational-Context.md`
//! §"[escalation]"), to the first of those people bound to an account
//! (`ah-user-ids`). Its kind is the routing contract's `QuotaExceeded`, as for
//! the budget pause of M5, with `extras.type` [`TRIP_EXTRAS_TYPE`].
//!
//! It carries the approval of the breaker's window (the operator's decision
//! of 2026-11-24, M6 operator question 2, answer (a); spec item 11): its
//! `extras.approval` names the route and the command a `spend.approve`
//! holder raises the window's ceiling with
//! ([`crate::workspace_breaker_approval`]), and its text says how, with no
//! dollar amount. It still expects no response: the approval is that route,
//! not an answer to the page, and an acknowledgement only takes the page.
//!
//! # Exactly once per window epoch
//!
//! The page is tied to the **persisted** transition, not to any in-memory
//! flag: its idempotency key is derived from the recorded
//! `workspace_breaker_states` row of the tripped epoch (the workspace, the
//! window, the epoch's start and the ceiling in force the trip was recorded
//! at; [`trip_idempotency_key`]), and the notification store keeps one
//! notification per key and tenant (`notifications_idempotency`).
//!
//! Every measurement that finds a window tripped looks the recorded row up and
//! pages only if no notification of its key exists. So:
//!
//! - the measurement that recorded the trip (the single writer
//!   [`ah_local_db::WorkspaceBreakerStore::record`] reports) pages;
//! - a retry, a further dispatch, a further settled turn or a restart finds the
//!   page and pages nothing;
//! - two concurrent attempts (two dispatches, two servers) publish under the
//!   same key, and the store's unique index refuses the second's insert
//!   before any of its sinks runs ([`lost_the_race`]);
//! - a server that recorded the trip and stopped before the page was stored
//!   pages at the next measurement of the workspace in that epoch (the next
//!   dispatch into it), which is the recovery;
//! - a later epoch, or a re-trip of the same epoch at a ceiling an approval
//!   raised, is a new recorded transition with a new key, and pages again.
//!
//! The publish itself runs on a task of its own: a dispatch measures the
//! breaker under its organization's spend lock, and a route's sinks (a
//! webhook with retries) must not hold that lock.
//!
//! # Escalation down the chain
//!
//! The operator decided on 2026-11-29 (M7-3 (b)) that a page nobody
//! acknowledges within a timeout escalates to the next reachable person of
//! the chain, and so on down to the human of last resort.
//! [`escalate_unacknowledged_pages`] does it, run every
//! [`TRIP_ESCALATION_POLL_INTERVAL`] by the trip escalator
//! ([`start_trip_escalator`]):
//!
//! - **Which trips.** Every recorded `tripped` row of a current window epoch
//!   ([`ah_local_db::WorkspaceBreakerStore::list_tripped_since`]). A trip
//!   whose page was never stored is left to the next measurement (above), a
//!   past epoch is over (the breaker admits work again), and a row a later
//!   measurement re-armed is no longer listed.
//! - **Acknowledged.** A page is acknowledged when one of its deliveries is
//!   `acknowledged` or `responded` in the notification store
//!   (`POST /api/v1/notifications/{id}/acknowledge`, `ah notify ack`;
//!   `specs/Public/Notification-Routing.md` § "Inbox State Machine"). The
//!   page's own `completed` state is not an acknowledgement: a page that
//!   expects no response completes when its sinks deliver it. An
//!   acknowledgement of any page of the trip stops its escalation.
//! - **The timer** is the stored `created_at` of the trip's latest page plus
//!   `[spend] breaker_escalation_after_secs` (default 1800), resolved as the
//!   organization's `[spend]` keys are for the workspace's team. Nothing is
//!   held in memory, so a restart neither resets nor loses it.
//! - **Who next.** The next person after the latest page's
//!   (`extras.recipientIndex`, in `TripEscalation::people` order) who is
//!   bound to an account; past the last one, the escalation stops.
//! - **Once per person.** Each escalation page is keyed by the trip's key and
//!   the recipient's index ([`escalation_idempotency_key`]), so the store's
//!   unique index keeps one page per (trip, recipient index), whichever
//!   escalator or server publishes it first.

use std::collections::HashMap;

use ah_domain_types::spend::SpendWindowKind;
use ah_local_db::{WorkspaceBreakerReading, WorkspaceBreakerState, WorkspaceBreakerStore};
use ah_notification_routing::{
    ContentFormat, DeliveryState, NewNotification, Notification, NotificationKind,
    NotificationPayload, NotificationRecipient, NotificationSource, NotificationStore, Trust,
    Urgency,
};
use ah_org_context::OrgContext;
use serde_json::json;

use crate::state::AppState;

/// How often the trip escalator looks for trip pages nobody acknowledged
/// within the escalation timeout ([`escalate_unacknowledged_pages`]).
pub const TRIP_ESCALATION_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// The notification kind of a trip page: the routing contract's kind for an
/// exhausted quota or budget, as for a budget pause (M5).
pub const TRIP_NOTIFICATION_KIND: NotificationKind = NotificationKind::QuotaExceeded;

/// The `extras.type` of a trip page.
pub const TRIP_EXTRAS_TYPE: &str = "workspace_breaker_tripped";

/// One person of the `spend.approve` escalation chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationPerson {
    /// The person's id in `[org.people]`.
    pub id: String,
    /// The first account the person is bound to (`ah-user-ids`), if any: where
    /// a page to them is delivered.
    pub account: Option<String>,
}

/// Who a trip of a workspace's breaker pages, resolved from the same
/// organization context as its policy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TripEscalation {
    /// The roles of the `spend.approve` chain (else `default`), in order.
    pub chain: Vec<String>,
    /// The people holding those roles, in chain order, each once.
    pub people: Vec<EscalationPerson>,
    /// The chain's last role: the human of last resort.
    pub last_resort: Option<String>,
}

impl TripEscalation {
    /// The escalation of `ctx`: its `spend.approve` chain and people. Empty
    /// for a context with no chain (a solo workspace, or an `[org]` with no
    /// `spend.approve` or `default` chain).
    pub fn of(ctx: &OrgContext) -> TripEscalation {
        let chain: Vec<String> =
            ctx.circuit_breaker_escalation_chain().into_iter().map(str::to_string).collect();
        let people = ctx
            .circuit_breaker_escalation_people()
            .into_iter()
            .map(|id| EscalationPerson {
                id: id.to_string(),
                account: ctx.paging_account(id).map(str::to_string),
            })
            .collect();
        TripEscalation {
            last_resort: chain.last().cloned(),
            chain,
            people,
        }
    }

    /// The person the page is delivered to and their account: the first
    /// person, in chain order, bound to an account ("first reachable wins"),
    /// as `OrgContext::circuit_breaker_first_reachable` reads the same
    /// context. A workspace whose configuration resolves with a ceiling
    /// always has one (`OrgContext::with_governance_from_config` refuses it
    /// otherwise).
    pub fn first_reachable(&self) -> Option<(&str, &str)> {
        self.next_reachable_from(0).map(|(_, person, account)| (person, account))
    }

    /// The first person at or after `index`, in chain order, bound to an
    /// account: their index in [`Self::people`], id and account.
    fn next_reachable_from(&self, index: usize) -> Option<(usize, &str, &str)> {
        self.people
            .iter()
            .enumerate()
            .skip(index)
            .find_map(|(at, person)| Some((at, person.id.as_str(), person.account.as_deref()?)))
    }

    /// The person a page nobody acknowledged escalates to: the first person
    /// after `index`, in chain order, bound to an account. `None` past the
    /// last reachable person (the end of the chain).
    pub fn next_reachable_after(&self, index: usize) -> Option<(usize, &str, &str)> {
        self.next_reachable_from(index.checked_add(1)?)
    }
}

/// The recipient of one trip page: their index in
/// [`TripEscalation::people`], their person id and the account the page is
/// delivered to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRecipient<'a> {
    /// The index in [`TripEscalation::people`] (chain order).
    pub index: usize,
    /// The person's id in `[org.people]`.
    pub person: &'a str,
    /// The account the page is delivered to.
    pub account: &'a str,
}

/// Why an escalation page was sent: the person whose page nobody
/// acknowledged, and the timeout it waited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Escalated<'a> {
    /// The person paged before, whose page nobody acknowledged.
    pub from_person: &'a str,
    /// `[spend] breaker_escalation_after_secs` in force.
    pub after_secs: u64,
}

/// The idempotency key of the page of the trip recorded in `row`: one per
/// workspace, window, window epoch and ceiling in force at the trip. A raised
/// ceiling that trips again in the same epoch is a new key, as is the next
/// epoch.
pub fn trip_idempotency_key(row: &WorkspaceBreakerReading) -> String {
    format!(
        "workspace-breaker-trip|{}|{}|{}|{}",
        row.workspace_uid,
        row.window_kind.as_str(),
        row.window_start_ms,
        row.ceiling_microdollars.unwrap_or(0)
    )
}

/// The idempotency key of the escalation page of the trip recorded in `row`
/// to the person at `recipient_index` of [`TripEscalation::people`]: one per
/// trip and recipient index. The trip's first page keeps
/// [`trip_idempotency_key`], so pages stored before the escalation existed
/// keep their key.
pub fn escalation_idempotency_key(row: &WorkspaceBreakerReading, recipient_index: usize) -> String {
    format!("{}|escalation|{recipient_index}", trip_idempotency_key(row))
}

/// The route an approval of a breaker window of workspace `workspace_uid` is
/// posted to (spec item 11); the window is named in its body.
pub fn approval_route(workspace_uid: &str) -> String {
    format!("/api/v1/workspaces/{workspace_uid}/breaker/approve")
}

/// The CLI command an approval of the breaker window `window` of workspace
/// `workspace_uid` is made with, its amount left as `<delta>` (the page
/// quotes no dollar amount).
pub fn approval_command(workspace_uid: &str, window: &str) -> String {
    format!(
        "ah workspace approve-breaker {workspace_uid} --window {window} --approve-budget <delta>"
    )
}

/// The correlation id of a workspace window's trip pages: the breaker window
/// they are about, whatever the epoch.
pub fn trip_correlation_id(row: &WorkspaceBreakerReading) -> String {
    format!(
        "workspace-breaker|{}|{}",
        row.workspace_uid,
        row.window_kind.as_str()
    )
}

/// The page of the trip recorded in `row`, delivered to `to`: the trip's
/// first page when `escalated` is `None`, else the escalation page to the
/// next person of the chain. It names the chain in order, says when the
/// breaker admits work again and offers the approval of the window
/// (`extras.approval`, spec item 11). It quotes no amount in dollars
/// (`specs/WebUI-PRD.md` § WUI-AREQ1); the figures are in `extras`, in
/// microdollars.
pub fn trip_notification(
    row: &WorkspaceBreakerReading,
    template: Option<&str>,
    escalation: &TripEscalation,
    to: PageRecipient<'_>,
    escalated: Option<Escalated<'_>>,
) -> NewNotification {
    let window = row.window_kind.as_str();
    let template_text =
        template.map(|name| format!(" (Workspace Template {name})")).unwrap_or_default();
    let recipients: Vec<&str> = escalation.people.iter().map(|p| p.id.as_str()).collect();
    let chain = recipients.join(", ");
    let why_you = match escalated {
        None => format!(
            "You are paged as the first reachable person of the spend.approve escalation \
             chain ({chain}). Acknowledge this page to take it: if nobody does, the next \
             reachable person of the chain is paged."
        ),
        Some(Escalated {
            from_person,
            after_secs,
        }) => format!(
            "You are paged because {from_person} did not acknowledge the page within {} \
             (person {} of the spend.approve escalation chain: {chain}). Acknowledge this page \
             to take it: if nobody does, the next reachable person of the chain is paged.",
            wait_text(after_secs),
            to.index.saturating_add(1),
        ),
    };
    let (title_suffix, key) = match escalated {
        None => ("", trip_idempotency_key(row)),
        Some(_) => (" (escalated)", escalation_idempotency_key(row, to.index)),
    };
    let mut extras = json!({
        "type": TRIP_EXTRAS_TYPE,
        "workspaceId": row.workspace_uid,
        "template": template,
        "window": window,
        "windowStartMs": row.window_start_ms,
        "ceilingMicrodollars": row.ceiling_microdollars,
        "spentMicrodollars": row.spent_microdollars,
        "trippedAtMs": row.measured_at_ms,
        "escalationChain": escalation.chain,
        "recipients": recipients,
        "humanOfLastResort": escalation.last_resort,
        "person": to.person,
        "recipientIndex": to.index,
        "approval": {
            "method": "POST",
            "route": approval_route(&row.workspace_uid),
            "window": window,
            "command": approval_command(&row.workspace_uid, window),
        },
    });
    if let (Some(fields), Some(escalated)) = (extras.as_object_mut(), escalated) {
        fields.insert("escalatedFrom".to_string(), json!(escalated.from_person));
        fields.insert(
            "escalationAfterSecs".to_string(),
            json!(escalated.after_secs),
        );
    }
    NewNotification {
        recipient: NotificationRecipient::User(to.account.to_string()),
        kind: TRIP_NOTIFICATION_KIND,
        urgency: Urgency::High,
        source: NotificationSource::Infrastructure {
            component: "spend-circuit-breaker".to_string(),
        },
        // Every word of it is the server's: the workspace, the template and
        // the window.
        trust: Trust::Substrate,
        payload: NotificationPayload {
            title: format!(
                "Spend circuit breaker tripped: workspace {}{title_suffix}",
                row.workspace_uid
            ),
            body: Some(format!(
                "The organization's {window} spend reached the {window} ceiling of workspace \
                 {}{template_text}, so its circuit breaker refuses every new dispatch into the \
                 workspace (new sessions, asks, graph nodes and Manager turns). Sessions already \
                 running finish their turns. The breaker admits work again when the {window} \
                 window rolls over, or when an approved top-up of the organization's {window} \
                 window raises the ceiling above the spend. A person of the chain who holds \
                 spend.approve raises it, within their [org.spend] envelope, with `{}` or POST \
                 {}. {why_you}",
                row.workspace_uid,
                approval_command(&row.workspace_uid, window),
                approval_route(&row.workspace_uid),
            )),
            body_format: ContentFormat::Text,
            attachments: Vec::new(),
            extras,
        },
        expect_response: false,
        response_schema: None,
        expires_at: None,
        correlation_id: Some(trip_correlation_id(row)),
        idempotency_key: Some(key),
    }
}

/// `secs` as the page's text says it: whole minutes when it is a whole
/// number of minutes, else seconds.
fn wait_text(secs: u64) -> String {
    match (secs / 60, secs % 60) {
        (1, 0) => "1 minute".to_string(),
        (minutes, 0) if minutes > 0 => format!("{minutes} minutes"),
        _ => format!("{secs} seconds"),
    }
}

/// Page the trip of the window `measured` found tripped, unless its page
/// exists (module docs). `transitioned` says whether this measurement recorded
/// the trip; it only decides whether a trip that pages nobody (no notification
/// store or router is wired) is logged (once, by the measurement that recorded
/// it).
///
/// Never fails the measurement: the dispatch decision does not depend on the
/// page, and a page that could not be stored is retried by the next
/// measurement of the epoch.
pub(crate) async fn page_if_unpaged(
    state: &AppState,
    escalation: &TripEscalation,
    template: Option<&str>,
    measured: &WorkspaceBreakerReading,
    transitioned: bool,
) {
    if measured.state != WorkspaceBreakerState::Tripped {
        return;
    }
    if let Err(error) = Box::pin(page_recorded_trip(
        state,
        escalation,
        template,
        measured,
        transitioned,
    ))
    .await
    {
        tracing::warn!(
            org_id = %measured.org_id,
            workspace_uid = %measured.workspace_uid,
            window = measured.window_kind.as_str(),
            window_start_ms = measured.window_start_ms,
            "the escalation page of a tripped workspace breaker could not be checked or \
             started; the next measurement of the window retries it: {error:#}"
        );
    }
}

async fn page_recorded_trip(
    state: &AppState,
    escalation: &TripEscalation,
    template: Option<&str>,
    measured: &WorkspaceBreakerReading,
    transitioned: bool,
) -> anyhow::Result<()> {
    // The page is keyed by the persisted transition, which a concurrent
    // measurement may have moved since this one: read it back.
    let Some(record) = WorkspaceBreakerStore::new(state.db.pool())
        .get(
            &measured.org_id,
            &measured.workspace_uid,
            measured.window_kind,
            measured.window_start_ms,
        )
        .await?
    else {
        return Ok(());
    };
    let row = record.reading;
    if row.state != WorkspaceBreakerState::Tripped {
        return Ok(());
    }
    let key = trip_idempotency_key(&row);
    let Some(store) = state.notification_routes.as_ref() else {
        if transitioned {
            tracing::info!(
                org_id = %row.org_id,
                workspace_uid = %row.workspace_uid,
                window = row.window_kind.as_str(),
                window_start_ms = row.window_start_ms,
                "no notification store is wired, so nobody is paged for the workspace breaker \
                 trip"
            );
        }
        return Ok(());
    };
    if store.find_by_idempotency_key(&row.org_id, &key).await?.is_some() {
        return Ok(());
    }
    let Some((index, person, account)) = escalation.next_reachable_from(0) else {
        // Not reached for a workspace whose configuration resolves: a policy
        // with a ceiling (the only kind that trips) and nobody reachable on
        // its chain is refused by `OrgContext::with_governance_from_config`,
        // and `escalation` is resolved from the same context as that policy
        // (`workspace_breaker::workspace_policy`). Logged rather than assumed.
        if transitioned {
            tracing::warn!(
                org_id = %row.org_id,
                workspace_uid = %row.workspace_uid,
                window = row.window_kind.as_str(),
                window_start_ms = row.window_start_ms,
                chain = ?escalation.chain,
                "a workspace breaker tripped and its spend.approve chain has nobody bound to an \
                 account, so nobody is paged"
            );
        }
        return Ok(());
    };
    let Some(router) = crate::notification_routes::in_process_router(state, &row.org_id) else {
        if transitioned {
            tracing::info!(
                org_id = %row.org_id,
                workspace_uid = %row.workspace_uid,
                window = row.window_kind.as_str(),
                window_start_ms = row.window_start_ms,
                "no notification router is wired, so nobody is paged for the workspace breaker \
                 trip"
            );
        }
        return Ok(());
    };
    let notification = trip_notification(
        &row,
        template,
        escalation,
        PageRecipient {
            index,
            person,
            account,
        },
        None,
    );
    let store = std::sync::Arc::clone(store);
    // The sinks run off the dispatch's spend lock; a publish that loses the
    // race to a concurrent one is refused by the store's idempotency index.
    tokio::spawn(async move {
        let Err(error) = router.publish(notification).await else {
            return;
        };
        if lost_the_race(&error) {
            // A concurrent measurement stored this trip's page first: the
            // trip is paged, once.
            tracing::debug!(
                workspace_uid = %row.workspace_uid,
                window = row.window_kind.as_str(),
                window_start_ms = row.window_start_ms,
                "a concurrent measurement already paged the workspace breaker trip"
            );
            return;
        }
        // Any other failure is logged. Whether the next measurement retries
        // it depends on whether the page was stored before the router failed
        // (a sink that failed, or no sink selected, leaves the stored page in
        // `failed`, and a stored page is never published again).
        let stored = store.find_by_idempotency_key(&row.org_id, &key).await;
        let outcome = match &stored {
            Ok(Some(page)) => format!(
                "the page {} was stored but not delivered, and is not retried",
                page.id
            ),
            Ok(None) => {
                "the page was not stored; the next measurement of the window retries it".to_string()
            }
            Err(lookup) => format!(
                "whether the page was stored could not be read ({lookup}); a page that was not \
                 is retried by the next measurement of the window"
            ),
        };
        tracing::warn!(
            org_id = %row.org_id,
            workspace_uid = %row.workspace_uid,
            window = row.window_kind.as_str(),
            window_start_ms = row.window_start_ms,
            "the escalation page of a tripped workspace breaker failed: {error}; {outcome}"
        );
    });
    Ok(())
}

/// Whether a publish failed only because a concurrent publish already stored
/// a notification under the same idempotency key: the unique index
/// `notifications_idempotency` refused this one's insert, on SQLite or
/// PostgreSQL, before any sink ran.
fn lost_the_race(error: &ah_notification_routing::RouterError) -> bool {
    use ah_notification_routing::{RouterError, StoreError};
    matches!(
        error,
        RouterError::Store(StoreError::Db(sqlx::Error::Database(db))) if db.is_unique_violation()
    )
}

/// One escalation page an [`escalate_unacknowledged_pages`] pass published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationPage {
    /// The organization.
    pub org_id: String,
    /// The workspace whose breaker tripped.
    pub workspace_uid: String,
    /// The tripped window.
    pub window_kind: SpendWindowKind,
    /// The tripped window epoch's start, Unix milliseconds.
    pub window_start_ms: i64,
    /// The person paged now.
    pub person: String,
    /// Their index in [`TripEscalation::people`].
    pub recipient_index: usize,
}

/// Start the trip escalator (`specs/Spend-Circuit-Breakers.md`
/// § "Workspace-Template Circuit Breaker", item 10, "Escalation"): every
/// [`TRIP_ESCALATION_POLL_INTERVAL`] it runs
/// [`escalate_unacknowledged_pages`] at the wall clock. It keeps no timer of
/// its own; it runs for the server's lifetime.
pub fn start_trip_escalator(state: &AppState) -> tokio::task::JoinHandle<()> {
    let state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TRIP_ESCALATION_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now_ms = chrono::Utc::now().timestamp_millis();
            if let Err(error) = Box::pin(escalate_unacknowledged_pages(&state, now_ms)).await {
                tracing::warn!(
                    "the trip escalation could not list the tripped workspace breakers: {error:#}"
                );
            }
        }
    })
}

/// Escalate, at `now_ms`, every trip page nobody acknowledged within the
/// escalation timeout to the next reachable person of its chain (module
/// docs, "Escalation down the chain"). Returns the escalation pages it
/// published. A trip that fails (its configuration does not resolve, the
/// store cannot be read, the publish fails) is logged and tried again at the
/// next pass. A server with no notification store pages nobody.
pub async fn escalate_unacknowledged_pages(
    state: &AppState,
    now_ms: i64,
) -> anyhow::Result<Vec<EscalationPage>> {
    let Some(store) = state.notification_routes.as_ref() else {
        return Ok(Vec::new());
    };
    // No current daily or monthly epoch starts before the current month.
    let trips = WorkspaceBreakerStore::new(state.db.pool())
        .list_tripped_since(SpendWindowKind::Monthly.window_start_ms(now_ms))
        .await?;
    let mut workspaces: HashMap<(String, String), Option<WorkspaceEscalation>> = HashMap::new();
    let mut paged = Vec::new();
    for record in trips {
        let row = record.reading;
        // A past epoch's trip is over: its window rolled over, and the
        // breaker admits work again (item 8).
        if row.window_start_ms != row.window_kind.window_start_ms(now_ms) {
            continue;
        }
        let key = (row.org_id.clone(), row.workspace_uid.clone());
        if !workspaces.contains_key(&key) {
            let resolved = match Box::pin(workspace_escalation(state, &row)).await {
                Ok(resolved) => Some(resolved),
                Err(error) => {
                    tracing::warn!(
                        org_id = %row.org_id,
                        workspace_uid = %row.workspace_uid,
                        "the trip escalation of a tripped workspace breaker cannot resolve the \
                         workspace's escalation chain or timeout; the next pass retries it: \
                         {error:#}"
                    );
                    None
                }
            };
            workspaces.insert(key.clone(), resolved);
        }
        let Some(Some(workspace)) = workspaces.get(&key) else {
            continue;
        };
        match Box::pin(escalate_trip(state, store, workspace, &row, now_ms)).await {
            Ok(Some(page)) => paged.push(page),
            Ok(None) => {}
            Err(error) => tracing::warn!(
                org_id = %row.org_id,
                workspace_uid = %row.workspace_uid,
                window = row.window_kind.as_str(),
                window_start_ms = row.window_start_ms,
                "the trip page of a tripped workspace breaker could not be escalated; the next \
                 pass retries it: {error:#}"
            ),
        }
    }
    Ok(paged)
}

/// What the escalation of one workspace's trips needs from its
/// configuration, resolved once per pass.
struct WorkspaceEscalation {
    escalation: TripEscalation,
    template: Option<String>,
    after_secs: u64,
}

/// The workspace's chain (from the configuration its policy resolves from)
/// and its escalation timeout (`[spend] breaker_escalation_after_secs`,
/// resolved from the organization's `[spend]` layers for the workspace's
/// team, as the numeric caps are).
async fn workspace_escalation(
    state: &AppState,
    row: &WorkspaceBreakerReading,
) -> anyhow::Result<WorkspaceEscalation> {
    let governance = Box::pin(crate::workspace_breaker::workspace_policy(
        state,
        &row.org_id,
        &row.workspace_uid,
    ))
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    let target = crate::spend_dispatch::DispatchTarget {
        org_id: row.org_id.clone(),
        team_id: governance.team_id.clone(),
        department: None,
        campaign: None,
        workspace_uid: Some(row.workspace_uid.clone()),
        manager_own_user: None,
    };
    let caps = Box::pin(crate::spend_dispatch::scope_caps(state, &target, &[]))
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(WorkspaceEscalation {
        escalation: governance.escalation,
        template: governance.template,
        after_secs: caps.breaker_escalation_after_secs,
    })
}

/// Whether one of `page`'s deliveries was acknowledged or answered
/// (module docs: the page's own `completed` state is not an
/// acknowledgement).
async fn acknowledged(store: &NotificationStore, page: &Notification) -> anyhow::Result<bool> {
    Ok(
        store.list_deliveries(page.id).await?.iter().any(|delivery| {
            matches!(
                delivery.state,
                DeliveryState::Acknowledged | DeliveryState::Responded
            )
        }),
    )
}

/// The index in [`TripEscalation::people`] of the person `page` went to:
/// its `extras.recipientIndex`, else (a page stored before the escalation
/// existed) the position of its `extras.person`.
fn recipient_index_of(page: &Notification, escalation: &TripEscalation) -> Option<usize> {
    let extras = &page.payload.extras;
    if let Some(index) = extras["recipientIndex"].as_u64() {
        return usize::try_from(index).ok();
    }
    let person = extras["person"].as_str()?;
    escalation.people.iter().position(|candidate| candidate.id == person)
}

/// Escalate the trip recorded in `row` if its latest page is due and nobody
/// acknowledged any of its pages: the escalation page it published, if any.
async fn escalate_trip(
    state: &AppState,
    store: &std::sync::Arc<NotificationStore>,
    workspace: &WorkspaceEscalation,
    row: &WorkspaceBreakerReading,
    now_ms: i64,
) -> anyhow::Result<Option<EscalationPage>> {
    let escalation = &workspace.escalation;
    // A trip whose first page was never stored is paged by the next
    // measurement of its epoch, not here.
    let Some(first) =
        store.find_by_idempotency_key(&row.org_id, &trip_idempotency_key(row)).await?
    else {
        return Ok(None);
    };
    let Some(first_index) = recipient_index_of(&first, escalation) else {
        tracing::debug!(
            workspace_uid = %row.workspace_uid,
            window = row.window_kind.as_str(),
            "the trip page's recipient is no longer in the chain, so it is not escalated"
        );
        return Ok(None);
    };
    // Every page of the trip: the first, and each escalation page stored.
    let mut pages = vec![(first_index, first)];
    for index in 0..escalation.people.len() {
        if let Some(page) = store
            .find_by_idempotency_key(&row.org_id, &escalation_idempotency_key(row, index))
            .await?
        {
            pages.push((index, page));
        }
    }
    // An acknowledgement of any of them stops the escalation.
    for (_, page) in &pages {
        if acknowledged(store, page).await? {
            return Ok(None);
        }
    }
    // The timer runs from the latest page: the one furthest down the chain.
    let Some(latest) = pages.iter().max_by_key(|(index, _)| *index) else {
        return Ok(None);
    };
    let after_ms = i64::try_from(workspace.after_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
    let due_ms = latest.1.created_at.timestamp_millis().saturating_add(after_ms);
    if now_ms < due_ms {
        return Ok(None);
    }
    let Some((index, person, account)) = escalation.next_reachable_after(latest.0) else {
        tracing::debug!(
            workspace_uid = %row.workspace_uid,
            window = row.window_kind.as_str(),
            window_start_ms = row.window_start_ms,
            "nobody acknowledged the trip page and the chain has nobody reachable after its \
             recipient, so the escalation stops"
        );
        return Ok(None);
    };
    let Some(router) = crate::notification_routes::in_process_router(state, &row.org_id) else {
        return Ok(None);
    };
    let from_person = latest.1.payload.extras["person"].as_str().unwrap_or("the paged person");
    let notification = trip_notification(
        row,
        workspace.template.as_deref(),
        escalation,
        PageRecipient {
            index,
            person,
            account,
        },
        Some(Escalated {
            from_person,
            after_secs: workspace.after_secs,
        }),
    );
    let page = EscalationPage {
        org_id: row.org_id.clone(),
        workspace_uid: row.workspace_uid.clone(),
        window_kind: row.window_kind,
        window_start_ms: row.window_start_ms,
        person: person.to_string(),
        recipient_index: index,
    };
    match router.publish(notification).await {
        Ok(_) => {
            tracing::info!(
                org_id = %row.org_id,
                workspace_uid = %row.workspace_uid,
                window = row.window_kind.as_str(),
                window_start_ms = row.window_start_ms,
                person,
                recipient_index = index,
                "nobody acknowledged the trip page in time; paged the next person of the \
                 spend.approve chain"
            );
            Ok(Some(page))
        }
        // A concurrent escalator stored this page first: it is paged, once.
        Err(error) if lost_the_race(&error) => Ok(None),
        Err(error) => {
            let key = escalation_idempotency_key(row, index);
            if store.find_by_idempotency_key(&row.org_id, &key).await?.is_some() {
                // Stored, but no sink delivered it: its key exists, so it is
                // not published again, and the next person is paged after the
                // timeout from it.
                tracing::warn!(
                    org_id = %row.org_id,
                    workspace_uid = %row.workspace_uid,
                    person,
                    "the escalation page of a tripped workspace breaker was stored but not \
                     delivered, and is not retried: {error}"
                );
                Ok(Some(page))
            } else {
                Err(anyhow::anyhow!(
                    "the escalation page was not stored: {error}"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The pure halves: who is paged, and the key that makes the page once per
    //! window epoch. No mocks; the organization context is parsed from the
    //! configuration shape the server resolves.
    use super::*;
    use ah_domain_types::spend::SpendWindowKind;

    fn org(escalation: serde_json::Value) -> OrgContext {
        let config = json!({ "org": {
            "roles": [
                { "id": "founder_owner", "grants": ["*"] },
                { "id": "finance_legal_owner", "grants": ["spend.approve"] },
                { "id": "contributor", "grants": ["task.create"] }
            ],
            "people": [
                { "id": "zahary", "roles": ["founder_owner"], "ah-user-ids": ["acct-z"] },
                { "id": "nora", "roles": ["finance_legal_owner"] },
                { "id": "fiona", "roles": ["finance_legal_owner"], "ah-user-ids": ["acct-f"] },
                { "id": "sam", "roles": ["contributor"], "ah-user-ids": ["acct-s"] }
            ],
            "escalation": escalation,
        } });
        OrgContext::from_workspace_config(&config).expect("the organization parses")
    }

    fn tripped(start: i64, ceiling: u64) -> WorkspaceBreakerReading {
        WorkspaceBreakerReading {
            org_id: "org-1".to_string(),
            workspace_uid: "ws_1".to_string(),
            window_kind: SpendWindowKind::Monthly,
            window_start_ms: start,
            state: WorkspaceBreakerState::Tripped,
            ceiling_microdollars: Some(ceiling),
            spent_microdollars: ceiling,
            measured_at_ms: start + 5,
        }
    }

    /// The chain's people come in chain order (not roster order), each once,
    /// and the page goes to the first of them bound to an account.
    #[test]
    fn the_spend_approve_chain_is_paged_in_chain_order() {
        let ctx = org(json!({
            "spend.approve": ["finance_legal_owner", "founder_owner"],
            "default": ["contributor"]
        }));
        let escalation = TripEscalation::of(&ctx);
        assert_eq!(escalation.chain, ["finance_legal_owner", "founder_owner"]);
        let ids: Vec<&str> = escalation.people.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ctx.circuit_breaker_escalation_people());
        assert_eq!(ids, ["nora", "fiona", "zahary"]);
        assert_eq!(escalation.last_resort.as_deref(), Some("founder_owner"));
        assert_eq!(
            escalation.first_reachable(),
            Some(("fiona", "acct-f")),
            "nora has no account, so fiona is the first reachable"
        );
        assert_eq!(
            escalation.first_reachable(),
            ctx.circuit_breaker_first_reachable(),
            "the page and the configuration rule read reachability alike"
        );
    }

    /// Without a `spend.approve` chain the `default` chain is paged; without
    /// either, nobody is.
    #[test]
    fn the_default_chain_stands_in_and_no_chain_pages_nobody() {
        let default_ctx = org(json!({ "default": ["contributor"] }));
        let escalation = TripEscalation::of(&default_ctx);
        assert_eq!(escalation.first_reachable(), Some(("sam", "acct-s")));
        assert_eq!(escalation.last_resort.as_deref(), Some("contributor"));
        assert_eq!(
            escalation.first_reachable(),
            default_ctx.circuit_breaker_first_reachable(),
            "the configuration rule reads the default chain as the page does"
        );
        let nobody_ctx = org(json!({}));
        let nobody = TripEscalation::of(&nobody_ctx);
        assert!(nobody.chain.is_empty() && nobody.people.is_empty());
        assert_eq!(nobody.first_reachable(), None);
        assert_eq!(
            nobody_ctx.circuit_breaker_first_reachable(),
            None,
            "the configuration rule finds nobody where the page does"
        );
    }

    /// One key per window epoch and ceiling in force: a measurement in the
    /// same epoch reproduces it, the next epoch and a raised ceiling do not.
    #[test]
    fn the_page_key_is_one_per_window_epoch_and_ceiling() {
        let trip = tripped(1_000, 100);
        let mut later_measurement = trip.clone();
        later_measurement.measured_at_ms += 60_000;
        later_measurement.spent_microdollars += 7;
        assert_eq!(
            trip_idempotency_key(&trip),
            trip_idempotency_key(&later_measurement)
        );
        assert_ne!(
            trip_idempotency_key(&trip),
            trip_idempotency_key(&tripped(2_000, 100)),
            "the next epoch pages again"
        );
        assert_ne!(
            trip_idempotency_key(&trip),
            trip_idempotency_key(&tripped(1_000, 150)),
            "a re-trip at a raised ceiling pages again"
        );
        assert_eq!(
            trip_correlation_id(&trip),
            trip_correlation_id(&tripped(2_000, 150))
        );
    }

    /// The page names the chain in order, is delivered to the first reachable
    /// person, offers the approval of its window (spec item 11) and quotes no
    /// dollar amount.
    #[test]
    fn the_page_names_the_chain_and_offers_the_approval() {
        let ctx = org(json!({ "spend.approve": ["finance_legal_owner", "founder_owner"] }));
        let escalation = TripEscalation::of(&ctx);
        let (person, account) = escalation.first_reachable().expect("someone is reachable");
        let trip = tripped(1_000, 2_500_000_000);
        let page = trip_notification(
            &trip,
            Some("solo-full-company"),
            &escalation,
            PageRecipient {
                index: 1,
                person,
                account,
            },
            None,
        );
        assert_eq!(page.recipient, NotificationRecipient::User("acct-f".into()));
        assert_eq!(page.kind, TRIP_NOTIFICATION_KIND);
        assert!(!page.expect_response);
        assert_eq!(page.idempotency_key, Some(trip_idempotency_key(&trip)));
        let extras = &page.payload.extras;
        assert_eq!(extras["type"], TRIP_EXTRAS_TYPE);
        assert_eq!(extras["recipients"], json!(["nora", "fiona", "zahary"]));
        assert_eq!(
            extras["escalationChain"],
            json!(["finance_legal_owner", "founder_owner"])
        );
        assert_eq!(extras["humanOfLastResort"], "founder_owner");
        assert_eq!(extras["person"], "fiona");
        assert_eq!(extras["recipientIndex"], 1);
        assert!(extras.get("escalatedFrom").is_none(), "{extras}");
        assert_eq!(extras["ceilingMicrodollars"], 2_500_000_000u64);
        assert_eq!(
            extras["approval"],
            json!({
                "method": "POST",
                "route": format!("/api/v1/workspaces/{}/breaker/approve", trip.workspace_uid),
                "window": "monthly",
                "command": format!(
                    "ah workspace approve-breaker {} --window monthly --approve-budget <delta>",
                    trip.workspace_uid
                ),
            }),
            "the page offers the approval of its window"
        );
        let body = page.payload.body.as_deref().unwrap_or_default();
        assert!(!body.contains('$'), "no dollar figure: {body}");
        assert!(
            body.contains(&approval_command(&trip.workspace_uid, "monthly")),
            "the text says how to approve: {body}"
        );
        assert!(body.contains("solo-full-company"), "{body}");
    }

    /// A second page of the same trip is refused by the notification store's
    /// unique index, and that refusal, and only that one, reads as a lost
    /// race (so it is not logged as a failed page). Over a real SQLite
    /// notification store in a temporary directory, not a mock: the refusal
    /// is the database's.
    #[tokio::test]
    async fn a_duplicate_page_is_a_lost_race_and_other_failures_are_not() {
        use ah_notification_routing::{NotificationStore, RouterError, StoreError};
        let dir = tempfile::tempdir().expect("a temporary directory");
        let store = NotificationStore::open_at_url(&dir.path().join("n.sqlite").to_string_lossy())
            .await
            .expect("the notification store opens");
        let escalation =
            TripEscalation::of(&org(json!({ "spend.approve": ["finance_legal_owner"] })));
        let (person, account) = escalation.first_reachable().expect("someone is reachable");
        let page = trip_notification(
            &tripped(1_000, 100),
            None,
            &escalation,
            PageRecipient {
                index: 1,
                person,
                account,
            },
            None,
        );
        store
            .create_notification("org-1", &page)
            .await
            .expect("the first page is stored");
        let duplicate = store
            .create_notification("org-1", &page)
            .await
            .expect_err("the unique index refuses a second page of the trip");
        assert!(lost_the_race(&RouterError::Store(duplicate)));
        assert!(!lost_the_race(&RouterError::NoSinkSelected(
            uuid::Uuid::nil()
        )));
        assert!(!lost_the_race(&RouterError::Store(StoreError::Blob(
            "x".into()
        ))));
    }

    /// Escalation walks the chain's people in order, skipping a person with
    /// no account, and stops past the last reachable one.
    #[test]
    fn escalation_goes_to_the_next_reachable_person_and_stops_at_the_end() {
        let ctx = org(json!({
            "spend.approve": ["finance_legal_owner", "founder_owner"],
            "default": ["contributor"]
        }));
        let escalation = TripEscalation::of(&ctx);
        // [nora (no account), fiona, zahary]
        assert_eq!(
            escalation.next_reachable_from(0),
            Some((1, "fiona", "acct-f"))
        );
        assert_eq!(
            escalation.next_reachable_after(1),
            Some((2, "zahary", "acct-z"))
        );
        assert_eq!(
            escalation.next_reachable_after(0),
            Some((1, "fiona", "acct-f")),
            "nora has no account, so fiona follows index 0"
        );
        assert_eq!(
            escalation.next_reachable_after(2),
            None,
            "the end of the chain"
        );
        assert_eq!(escalation.next_reachable_after(usize::MAX), None);
    }

    /// An escalation page has its own key per trip and recipient index, says
    /// whose page went unacknowledged and for how long, and still quotes no
    /// dollar amount.
    #[test]
    fn an_escalation_page_is_keyed_per_trip_and_recipient() {
        let ctx = org(json!({ "spend.approve": ["finance_legal_owner", "founder_owner"] }));
        let escalation = TripEscalation::of(&ctx);
        let trip = tripped(1_000, 2_500_000_000);
        let page = trip_notification(
            &trip,
            None,
            &escalation,
            PageRecipient {
                index: 2,
                person: "zahary",
                account: "acct-z",
            },
            Some(Escalated {
                from_person: "fiona",
                after_secs: 1_800,
            }),
        );
        assert_eq!(page.recipient, NotificationRecipient::User("acct-z".into()));
        assert_eq!(
            page.idempotency_key.as_deref(),
            Some(escalation_idempotency_key(&trip, 2).as_str())
        );
        assert_ne!(
            escalation_idempotency_key(&trip, 2),
            escalation_idempotency_key(&trip, 1)
        );
        assert_ne!(
            escalation_idempotency_key(&trip, 2),
            escalation_idempotency_key(&tripped(2_000, 2_500_000_000), 2),
            "another epoch's escalation is another key"
        );
        assert_ne!(
            escalation_idempotency_key(&trip, 0),
            trip_idempotency_key(&trip)
        );
        assert_eq!(page.correlation_id, Some(trip_correlation_id(&trip)));
        let extras = &page.payload.extras;
        assert_eq!(extras["type"], TRIP_EXTRAS_TYPE);
        assert_eq!(extras["person"], "zahary");
        assert_eq!(extras["recipientIndex"], 2);
        assert_eq!(extras["escalatedFrom"], "fiona");
        assert_eq!(extras["escalationAfterSecs"], 1_800);
        let body = page.payload.body.as_deref().unwrap_or_default();
        assert!(
            body.contains("fiona did not acknowledge the page within 30 minutes"),
            "{body}"
        );
        assert!(!body.contains('$'), "no dollar figure: {body}");
        assert!(
            page.payload.title.ends_with("(escalated)"),
            "{}",
            page.payload.title
        );
        assert_eq!(wait_text(60), "1 minute");
        assert_eq!(wait_text(90), "90 seconds");
        assert_eq!(wait_text(0), "0 seconds");
    }
}
