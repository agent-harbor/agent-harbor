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
//! It carries no action yet: a trip pauses no session, so none of M5's
//! approval routes applies to it. The operator decided on 2026-11-24 (M6
//! operator question 2, answer (a)) that the item will carry an approval of
//! the breaker's window, raised by a `spend.approve` holder through M5's
//! override store and inbox card; that card is built in a later M7 round.
//! Until then its text says when the breaker admits work again.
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

use ah_local_db::{WorkspaceBreakerReading, WorkspaceBreakerState, WorkspaceBreakerStore};
use ah_notification_routing::{
    ContentFormat, NewNotification, NotificationKind, NotificationPayload, NotificationRecipient,
    NotificationSource, Trust, Urgency,
};
use ah_org_context::OrgContext;
use serde_json::json;

use crate::state::AppState;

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
                account: ctx
                    .people
                    .iter()
                    .find(|person| person.id == id)
                    .and_then(|person| person.ah_user_ids.as_ref())
                    .and_then(|ids| ids.first())
                    .cloned(),
            })
            .collect();
        TripEscalation {
            last_resort: chain.last().cloned(),
            chain,
            people,
        }
    }

    /// The person the page is delivered to and their account: the first
    /// person, in chain order, bound to an account ("first reachable wins").
    pub fn first_reachable(&self) -> Option<(&str, &str)> {
        self.people
            .iter()
            .find_map(|person| Some((person.id.as_str(), person.account.as_deref()?)))
    }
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

/// The correlation id of a workspace window's trip pages: the breaker window
/// they are about, whatever the epoch.
pub fn trip_correlation_id(row: &WorkspaceBreakerReading) -> String {
    format!(
        "workspace-breaker|{}|{}",
        row.workspace_uid,
        row.window_kind.as_str()
    )
}

/// The page of the trip recorded in `row`, delivered to `account` (person
/// `person`): it names the chain in order and says when the breaker admits
/// work again. It quotes no spent amount in dollars (`specs/WebUI-PRD.md`
/// § WUI-AREQ1); the figures are in `extras`, in microdollars.
pub fn trip_notification(
    row: &WorkspaceBreakerReading,
    template: Option<&str>,
    escalation: &TripEscalation,
    person: &str,
    account: &str,
) -> NewNotification {
    let window = row.window_kind.as_str();
    let template_text =
        template.map(|name| format!(" (Workspace Template {name})")).unwrap_or_default();
    let recipients: Vec<&str> = escalation.people.iter().map(|p| p.id.as_str()).collect();
    NewNotification {
        recipient: NotificationRecipient::User(account.to_string()),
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
                "Spend circuit breaker tripped: workspace {}",
                row.workspace_uid
            ),
            body: Some(format!(
                "The organization's {window} spend reached the {window} ceiling of workspace \
                 {}{template_text}, so its circuit breaker refuses every new dispatch into the \
                 workspace (new sessions, asks, graph nodes and Manager turns). Sessions already \
                 running finish their turns. The breaker admits work again when the {window} \
                 window rolls over, or when an approved top-up of the organization's {window} \
                 window raises the ceiling above the spend. This page is an alert: it carries \
                 no approval. You are paged as the first reachable person of the spend.approve \
                 escalation chain ({}).",
                row.workspace_uid,
                recipients.join(", "),
            )),
            body_format: ContentFormat::Text,
            attachments: Vec::new(),
            extras: json!({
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
                "person": person,
            }),
        },
        expect_response: false,
        response_schema: None,
        expires_at: None,
        correlation_id: Some(trip_correlation_id(row)),
        idempotency_key: Some(trip_idempotency_key(row)),
    }
}

/// Page the trip of the window `measured` found tripped, unless its page
/// exists (module docs). `transitioned` says whether this measurement recorded
/// the trip; it only decides how loudly a trip that pages nobody is logged
/// (once, by the measurement that recorded it).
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
    let Some((person, account)) = escalation.first_reachable() else {
        let log = |what: &str| {
            if transitioned {
                tracing::warn!(
                    org_id = %row.org_id,
                    workspace_uid = %row.workspace_uid,
                    window = row.window_kind.as_str(),
                    window_start_ms = row.window_start_ms,
                    chain = ?escalation.chain,
                    "a workspace breaker tripped and nobody is paged: {what}"
                );
            } else {
                tracing::debug!(
                    workspace_uid = %row.workspace_uid,
                    window = row.window_kind.as_str(),
                    "a tripped workspace breaker still pages nobody: {what}"
                );
            }
        };
        if escalation.chain.is_empty() {
            log("the workspace has no spend.approve or default escalation chain");
        } else {
            log("no person of the spend.approve escalation chain is bound to an account");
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
    let notification = trip_notification(&row, template, escalation, person, account);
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
    }

    /// Without a `spend.approve` chain the `default` chain is paged; without
    /// either, nobody is.
    #[test]
    fn the_default_chain_stands_in_and_no_chain_pages_nobody() {
        let escalation = TripEscalation::of(&org(json!({ "default": ["contributor"] })));
        assert_eq!(escalation.first_reachable(), Some(("sam", "acct-s")));
        assert_eq!(escalation.last_resort.as_deref(), Some("contributor"));
        let nobody = TripEscalation::of(&org(json!({})));
        assert!(nobody.chain.is_empty() && nobody.people.is_empty());
        assert_eq!(nobody.first_reachable(), None);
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
    /// person, carries no action and quotes no dollar amount.
    #[test]
    fn the_page_names_the_chain_and_carries_no_approval() {
        let ctx = org(json!({ "spend.approve": ["finance_legal_owner", "founder_owner"] }));
        let escalation = TripEscalation::of(&ctx);
        let (person, account) = escalation.first_reachable().expect("someone is reachable");
        let trip = tripped(1_000, 2_500_000_000);
        let page = trip_notification(
            &trip,
            Some("solo-full-company"),
            &escalation,
            person,
            account,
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
        assert_eq!(extras["ceilingMicrodollars"], 2_500_000_000u64);
        let body = page.payload.body.as_deref().unwrap_or_default();
        assert!(!body.contains('$'), "no dollar figure: {body}");
        assert!(
            !body.contains("--approve-budget"),
            "no approval action: {body}"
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
        let page = trip_notification(&tripped(1_000, 100), None, &escalation, person, account);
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
}
