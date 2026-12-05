// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-item Manager claims (`specs/Manager-Agent.md` § The evaluation
//! scheduler, "No double decisions"; `specs/REST-Service/API.md` § Claim an
//! inbox item).
//!
//! A Manager about to decide a waiting item claims it, so that no other
//! Manager decides the same wait at the same time. The evaluation scheduler,
//! a `smart` loop's decision point and an agentic campaign manager all claim
//! through [`InboxClaims`]: the scheduler in-process, the others through
//! `POST /api/v1/inbox/items/{itemId}/claim`.
//!
//! - A claim names its **claimant**, the session id of the deciding Manager.
//!   Claiming an item the same claimant already holds renews it.
//! - A claim **lapses** on its own, `manager.claim-lifetime` after it was
//!   taken or last renewed ([`DEFAULT_CLAIM_LIFETIME`] by default; operator
//!   decisions, 2026-11-11 and 2026-11-12), so a Manager that died while
//!   deciding does not hold the item for good. The evaluation scheduler
//!   also waits for its Manager's reply for exactly that long.
//! - A claim is **released** by its claimant when its decision is delivered
//!   or it defers, and **ended** when the item leaves the inbox: the
//!   operator's answer ends the item and the claim with it. A claim never
//!   refuses the operator.
//!
//! - **The user's send wins** (B35, decided 2026-11-26 by operator, relayed
//!   by fm-mgr): the user's answer to a session, whatever route it takes,
//!   takes the session's items for the operator at send time
//!   ([`InboxClaims::operator_answers`]). It ends every Manager's claim on
//!   them, cancels the evaluations of them running here
//!   ([`InboxClaims::cancellations`]), and refuses a Manager's claim for one
//!   claim lifetime, naming [`OPERATOR_CLAIMANT`]. The **stop action**
//!   ([`InboxClaims::stop_manager`]) does the same for one item and keeps it
//!   for the operator until its wait ends ([`InboxClaims::end`]). The
//!   evaluation-time claim stays a cost guard between Managers; it never
//!   blocks the user.
//!
//! - A Manager may also **hold a session**: every item of that session is
//!   then claimed by the holder, including items that do not exist yet. An
//!   evaluation holds the Manager session it spawned (`manager_session`),
//!   so the reply that session ends its turn with is never evaluated in a
//!   new spawn, however soon the scheduler would plan it.
//!
//! Claims are kept in memory. They live minutes at most, and a restart ends
//! every evaluation in flight, so a claim that did not survive one guards
//! nothing that still runs.
//!
//! Nothing here reads a clock: every operation is given the time, in Unix
//! milliseconds, so the lapse is tested without waiting.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use ah_rest_api_contract::INBOX_OPERATOR_CLAIMANT as OPERATOR_CLAIMANT;

/// The default of `manager.claim-lifetime`: how long a claim lasts after it
/// was taken or last renewed (operator decision, 2026-11-11; a setting by
/// operator decision, 2026-11-12).
pub const DEFAULT_CLAIM_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// One item's claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxClaim {
    /// The session id of the Manager deciding the item.
    pub claimant: String,
    /// When the claimant took the claim, in Unix milliseconds; a renewal by
    /// the same claimant keeps it.
    pub taken_at_ms: u64,
    /// When the claim lapses, in Unix milliseconds.
    pub expires_at_ms: u64,
}

impl InboxClaim {
    fn live_at(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }
}

/// The server's claims, keyed by inbox item id, and beside them the Manager
/// decisions it delivered ([`DeliveredDecisions`]). Cloning shares them.
///
/// It is held by value in `ServerConfig`, and so in every copy of the
/// server's state a debug build keeps on the stack while the router is
/// layered: what it shares stays behind one pointer, so that a record added
/// here does not grow those copies (issues
/// `2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org`).
#[derive(Debug, Clone)]
pub struct InboxClaims {
    shared: Arc<Shared>,
    /// How long a claim lasts (`manager.claim-lifetime`).
    lifetime: Duration,
}

#[derive(Debug)]
struct Shared {
    claims: Mutex<HashMap<String, InboxClaim>>,
    decisions: DeliveredDecisions,
    /// The operator's holds: by item id, a stopped item, held until its
    /// wait ends (`None`); by a session's key ([`session_key`]), the
    /// session the user answered, held until the time given.
    operator: Mutex<HashMap<String, OperatorHold>>,
    /// The sessions whose evaluations here end now: the user answered one,
    /// or stopped the Manager on an item of one.
    cancelled: tokio::sync::broadcast::Sender<String>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            claims: Mutex::default(),
            decisions: DeliveredDecisions::default(),
            operator: Mutex::default(),
            cancelled: tokio::sync::broadcast::channel(CANCELLATIONS_KEPT).0,
        }
    }
}

/// The operator's hold on an item or a session: since when, and until when
/// (`None`: until the item's wait ends).
#[derive(Debug, Clone, Copy)]
struct OperatorHold {
    since_ms: u64,
    until_ms: Option<u64>,
}

impl OperatorHold {
    fn live_at(&self, now_ms: u64) -> bool {
        self.until_ms.is_none_or(|until| now_ms < until)
    }
}

/// How many cancellations an evaluator that is slow to read them may fall
/// behind by; one that falls further checks the claims instead.
const CANCELLATIONS_KEPT: usize = 256;

/// How many stopped items are kept for the operator at most; the oldest
/// goes first. An item's hold goes when its wait ends; this bounds a server
/// whose items are never seen leaving (no scheduler runs there).
const STOPPED_KEPT: usize = 4096;

impl Default for InboxClaims {
    fn default() -> Self {
        Self::with_lifetime(DEFAULT_CLAIM_LIFETIME)
    }
}

impl InboxClaims {
    /// No claims yet, each lasting `lifetime` once taken.
    pub fn with_lifetime(lifetime: Duration) -> Self {
        Self {
            shared: Arc::default(),
            lifetime,
        }
    }

    /// How long a claim lasts after it was taken or last renewed.
    pub fn lifetime(&self) -> Duration {
        self.lifetime
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, InboxClaim>> {
        // A claim map is valid after any panic that poisoned it: every
        // operation leaves it whole.
        self.shared.claims.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// The Manager decisions this server delivered, beside its claims.
    pub fn decisions(&self) -> &DeliveredDecisions {
        &self.shared.decisions
    }

    /// Claim `item_id` for `claimant` at `now_ms`. Returns the claim when
    /// the item was unclaimed, its claim had lapsed, or `claimant` already
    /// held it (which renews it); otherwise the live claim another Manager
    /// holds, as the error: a claim on the item, or a hold on its session.
    ///
    /// While the operator holds the item (the user answered its session, or
    /// stopped the Manager on it), every claimant is refused, with the
    /// operator's hold as [`OPERATOR_CLAIMANT`]'s claim. A Manager session's
    /// hold of its own session ([`Self::hold_session`]) is not refused: it
    /// composes no answer for an item.
    pub fn claim(
        &self,
        item_id: &str,
        claimant: &str,
        now_ms: u64,
    ) -> Result<InboxClaim, InboxClaim> {
        let session_hold_key = item_id.ends_with('@');
        if let Some(operator) = self.operator_hold(item_id, now_ms).filter(|_| !session_hold_key) {
            return Err(operator);
        }
        let mut claims = self.lock();
        let session_hold = item_session(item_id).map(session_key);
        if let Some(current) = [Some(item_id.to_string()), session_hold]
            .iter()
            .flatten()
            .filter_map(|key| claims.get(key))
            .find(|current| current.live_at(now_ms) && current.claimant != claimant)
        {
            return Err(current.clone());
        }
        let taken_at_ms = claims
            .get(item_id)
            .filter(|current| current.live_at(now_ms) && current.claimant == claimant)
            .map_or(now_ms, |current| current.taken_at_ms);
        let claim = InboxClaim {
            claimant: claimant.to_string(),
            taken_at_ms,
            expires_at_ms: now_ms.saturating_add(self.lifetime_ms()),
        };
        claims.insert(item_id.to_string(), claim.clone());
        Ok(claim)
    }

    fn operator_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, OperatorHold>> {
        self.shared.operator.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The operator's live hold on `item_id` at `now_ms`, as a claim of
    /// [`OPERATOR_CLAIMANT`]: a stop of the item, or the user's answer to its
    /// session. A hold until the wait ends reads as lapsing one claim
    /// lifetime from now, as a claim renewed for as long as it stands.
    fn operator_hold(&self, item_id: &str, now_ms: u64) -> Option<InboxClaim> {
        let holds = self.operator_lock();
        let session_hold = item_session(item_id).map(session_key);
        [Some(item_id.to_string()), session_hold]
            .iter()
            .flatten()
            .filter_map(|key| holds.get(key))
            .find(|hold| hold.live_at(now_ms))
            .map(|hold| InboxClaim {
                claimant: OPERATOR_CLAIMANT.to_string(),
                taken_at_ms: hold.since_ms,
                expires_at_ms: hold
                    .until_ms
                    .unwrap_or_else(|| now_ms.saturating_add(self.lifetime_ms())),
            })
    }

    /// The user answered `session_id` at `now_ms` (`specs/Manager-Agent.md`
    /// § The evaluation scheduler, "The user's send wins"): every Manager's
    /// claim on the session's items ends, the evaluations of the session
    /// running here are cancelled, and the operator holds the session's
    /// items for one claim lifetime, so no Manager claims them while the
    /// answer takes effect. A Manager's hold on its own session (claimant
    /// the session) is not a claim on an item for an answer, and stands.
    /// Returns the claims it ended.
    pub fn operator_answers(&self, session_id: &str, now_ms: u64) -> Vec<InboxClaim> {
        let ended = self.end_session_claims(session_id);
        self.operator_lock().insert(
            session_key(session_id),
            OperatorHold {
                since_ms: now_ms,
                until_ms: Some(now_ms.saturating_add(self.lifetime_ms())),
            },
        );
        self.cancel_evaluations(session_id);
        ended
    }

    /// The user's send to `session_id` failed: the operator's hold it took
    /// ([`Self::operator_answers`]) goes, so a Manager may claim the
    /// session's items again. The evaluations it cancelled stay cancelled
    /// (they are retried as evaluations that did not decide). A stop of an
    /// item stands.
    pub fn operator_withdraws(&self, session_id: &str) {
        self.operator_lock().remove(&session_key(session_id));
    }

    /// The user stopped the Manager on `item_id` at `now_ms`
    /// (`specs/REST-Service/API.md` § Stop the Manager's activity on an
    /// item): the Manager's claim on it ends, the evaluations of its session
    /// running here are cancelled, and the operator holds the item until its
    /// wait ends ([`Self::end`]). Returns the claim it ended, if a Manager
    /// held one.
    pub fn stop_manager(&self, item_id: &str, now_ms: u64) -> Option<InboxClaim> {
        let session_id = item_session(item_id).unwrap_or(item_id).to_string();
        let ended = {
            let mut claims = self.lock();
            claims.remove(item_id).filter(|claim| claim.live_at(now_ms))
        };
        {
            let mut holds = self.operator_lock();
            // A second stop keeps the first one's time: the item has been
            // the operator's since then.
            let since_ms = holds
                .get(item_id)
                .filter(|hold| hold.until_ms.is_none())
                .map_or(now_ms, |hold| hold.since_ms);
            holds.insert(
                item_id.to_string(),
                OperatorHold {
                    since_ms,
                    until_ms: None,
                },
            );
            let stopped = holds.values().filter(|hold| hold.until_ms.is_none()).count();
            if stopped > STOPPED_KEPT {
                if let Some(oldest) = holds
                    .iter()
                    .filter(|(_, hold)| hold.until_ms.is_none())
                    .min_by_key(|(_, hold)| hold.since_ms)
                    .map(|(key, _)| key.clone())
                {
                    holds.remove(&oldest);
                }
            }
        }
        self.cancel_evaluations(&session_id);
        ended
    }

    /// Cancel the evaluations of `session_id` running on this server, and
    /// claim nothing: what a server does when it relays the user's send or
    /// stop to the server that holds the claim (a hub to a direct session's
    /// origin, a daemon to a fleet session's server), where its own
    /// scheduler may be evaluating the item.
    pub fn cancel_evaluations(&self, session_id: &str) {
        // No receiver is no evaluation to cancel.
        let _ = self.shared.cancelled.send(session_id.to_string());
    }

    /// The sessions whose evaluations here end now, as they are cancelled
    /// ([`Self::operator_answers`], [`Self::stop_manager`],
    /// [`Self::cancel_evaluations`]).
    pub fn cancellations(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.shared.cancelled.subscribe()
    }

    /// End the claims on `session_id`'s items (a hold of the whole session
    /// stands); returns them.
    fn end_session_claims(&self, session_id: &str) -> Vec<InboxClaim> {
        let mut claims = self.lock();
        let hold = session_key(session_id);
        let ended: Vec<String> = claims
            .keys()
            .filter(|key| **key != hold && item_session(key) == Some(session_id))
            .cloned()
            .collect();
        ended.iter().filter_map(|key| claims.remove(key)).collect()
    }

    /// Release `claimant`'s claim on `item_id`. Releasing a claim another
    /// Manager holds does nothing, so a Manager whose claim lapsed and was
    /// taken over cannot release its successor's. Returns whether a claim of
    /// `claimant` was released.
    pub fn release(&self, item_id: &str, claimant: &str) -> bool {
        let mut claims = self.lock();
        if claims.get(item_id).is_some_and(|current| current.claimant == claimant) {
            claims.remove(item_id);
            return true;
        }
        false
    }

    /// The live claim on `item_id` at `now_ms`, if any: the operator's hold
    /// ([`OPERATOR_CLAIMANT`]), else the item's own claim, else a hold on
    /// its session.
    pub fn holder(&self, item_id: &str, now_ms: u64) -> Option<InboxClaim> {
        if let Some(operator) = self.operator_hold(item_id, now_ms) {
            return Some(operator);
        }
        let claims = self.lock();
        let session_hold = item_session(item_id).map(session_key);
        [Some(item_id.to_string()), session_hold]
            .iter()
            .flatten()
            .filter_map(|key| claims.get(key))
            .find(|claim| claim.live_at(now_ms))
            .cloned()
    }

    /// The Manager composing an answer for `item_id` at `now_ms`: the live
    /// claim on the item itself, while the operator does not hold it (a hold
    /// of a whole session is not composing an answer for one of its items).
    /// An inbox item's `managerComposing` (`specs/Inbox-Prioritization.md`
    /// § "Manager composing").
    pub fn composing(&self, item_id: &str, now_ms: u64) -> Option<InboxClaim> {
        if self.operator_hold(item_id, now_ms).is_some() {
            return None;
        }
        self.lock().get(item_id).filter(|claim| claim.live_at(now_ms)).cloned()
    }

    /// Hold every item of `session_id`, present and future, for `claimant`
    /// at `now_ms`, as a claim on each would; it lapses like a claim.
    /// Returns the hold, or the live hold another Manager has, as the
    /// error. Claims already taken on the session's items stand.
    pub fn hold_session(
        &self,
        session_id: &str,
        claimant: &str,
        now_ms: u64,
    ) -> Result<InboxClaim, InboxClaim> {
        self.claim(&session_key(session_id), claimant, now_ms)
    }

    /// Release `claimant`'s hold on `session_id`; another Manager's hold is
    /// left alone. Returns whether a hold of `claimant` was released.
    pub fn release_session(&self, session_id: &str, claimant: &str) -> bool {
        self.release(&session_key(session_id), claimant)
    }

    /// End the claim on `item_id`, whoever holds it: the item left the
    /// inbox (it was answered or ended), which ends its claim, the
    /// operator's stop of it, and the record that it was answered
    /// ([`DeliveredDecisions::forget_item`]).
    pub fn end(&self, item_id: &str) {
        self.lock().remove(item_id);
        self.operator_lock().remove(item_id);
        self.shared.decisions.forget_item(item_id);
    }

    fn lifetime_ms(&self) -> u64 {
        u64::try_from(self.lifetime.as_millis()).unwrap_or(u64::MAX)
    }

    /// Drop every claim that lapsed by `now_ms`: it guards nothing.
    pub fn prune_lapsed(&self, now_ms: u64) {
        self.lock().retain(|_, claim| claim.live_at(now_ms));
        self.operator_lock().retain(|_, hold| hold.live_at(now_ms));
    }
}

/// The session an item id names: an item id is the session's id and the
/// start of its wait, `<session>@<millis>` (`crate::inbox::Waiting::item_id`).
pub(crate) fn item_session(item_id: &str) -> Option<&str> {
    item_id.rsplit_once('@').map(|(session, _)| session)
}

/// The key a hold on `session_id` is kept under, beside the items' claims.
/// No item id has it: an item id has its wait's start after the `@`.
fn session_key(session_id: &str) -> String {
    format!("{session_id}@")
}

/// How many delivered Manager decisions, and how many answered items,
/// [`DeliveredDecisions`] remembers.
const DELIVERED_DECISIONS_KEPT: usize = 4096;

/// The Manager decisions this server delivered (`specs/REST-Service/API.md`
/// § Deliver a Manager decision, "At most once" and "An item already
/// answered"), kept beside the claims ([`InboxClaims::decisions`]):
///
/// - by operation id, so a retried delivery is carried out at most once
///   and answered as it was;
/// - by item (its id and `requestId`), so an item this server delivered a
///   decision for, from the route or from its own scheduler, is not
///   answered a second time while it is still listed. A native agent's
///   question is listed until its recorder reports the session resumed;
///   in that window the claim is released and another scheduler may take
///   it, and only this record keeps its decision from answering the
///   question again. The record goes when the item leaves the inbox
///   ([`Self::forget_item`]).
///
/// Kept in memory, as the claims are: a decision is delivered only under a
/// claim this server holds, and a restart ends every claim, so a retry that
/// reaches a restarted server is refused `claim_not_held` rather than
/// delivered again. The newest [`DELIVERED_DECISIONS_KEPT`] of each are
/// kept.
#[derive(Debug, Default)]
pub struct DeliveredDecisions {
    inner: Mutex<DeliveredInner>,
}

/// An item a decision answers: its id and the request it is parked on.
type ItemKey = (String, Option<String>);

#[derive(Debug, Default)]
struct DeliveredInner {
    /// `(session, operation)` → what it is.
    entries: HashMap<(String, String), DecisionEntry>,
    /// Delivered entries, oldest first, for eviction.
    order: std::collections::VecDeque<(String, String)>,
    /// The items a decision is being delivered to or was delivered to.
    items: HashMap<ItemKey, ItemEntry>,
    /// Answered items, oldest first, for eviction.
    item_order: std::collections::VecDeque<ItemKey>,
}

#[derive(Debug)]
enum DecisionEntry {
    /// Being carried out, for this item.
    InFlight(String),
    /// Delivered for this claimant, answered so.
    Delivered {
        claimant: String,
        answer: ah_rest_api_contract::ManagerDecisionDeliveryResponse,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum ItemEntry {
    /// A decision is being delivered to it under this operation id.
    Delivering(String),
    /// A decision was delivered to it.
    Answered,
}

/// The decision a delivery carries out, as [`DeliveredDecisions`] keys it.
#[derive(Debug, Clone, Copy)]
pub struct DecisionFor<'a> {
    pub session_id: &'a str,
    pub operation_id: &'a str,
    pub item_id: &'a str,
    pub request_id: Option<&'a str>,
    pub claimant: &'a str,
}

impl DecisionFor<'_> {
    fn key(&self) -> (String, String) {
        (self.session_id.to_string(), self.operation_id.to_string())
    }

    fn item(&self) -> ItemKey {
        item_key(self.item_id, self.request_id)
    }
}

fn item_key(item_id: &str, request_id: Option<&str>) -> ItemKey {
    (item_id.to_string(), request_id.map(str::to_string))
}

/// What [`DeliveredDecisions::begin`] found for a delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionBegun {
    /// Not seen: the caller carries it out and reports how it ended
    /// ([`DeliveredDecisions::delivered`] or [`DeliveredDecisions::abandon`]).
    Fresh,
    /// Already delivered for the same claimant: its answer, to answer again.
    Delivered(ah_rest_api_contract::ManagerDecisionDeliveryResponse),
    /// Being carried out by another request now.
    InFlight,
    /// The id names a delivery for another item.
    Reused,
    /// The item was answered already, by this delivery for another claimant
    /// or by another delivery: nothing more is delivered to it.
    Answered,
    /// Another delivery to the item is being carried out now.
    ItemInFlight,
}

impl DeliveredDecisions {
    fn lock(&self) -> std::sync::MutexGuard<'_, DeliveredInner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Start the delivery `decision`, unless it was delivered or is being
    /// delivered, or its item was answered or is being answered.
    pub fn begin(&self, decision: &DecisionFor<'_>) -> DecisionBegun {
        let key = decision.key();
        let item = decision.item();
        let mut inner = self.lock();
        match inner.entries.get(&key) {
            Some(DecisionEntry::Delivered { claimant, answer })
                if answer.item_id == decision.item_id =>
            {
                return if claimant == decision.claimant {
                    DecisionBegun::Delivered(answer.clone())
                } else {
                    DecisionBegun::Answered
                };
            }
            Some(DecisionEntry::InFlight(item)) if item == decision.item_id => {
                return DecisionBegun::InFlight;
            }
            Some(_) => return DecisionBegun::Reused,
            None => {}
        }
        match inner.items.get(&item) {
            Some(ItemEntry::Answered) => return DecisionBegun::Answered,
            Some(ItemEntry::Delivering(_)) => return DecisionBegun::ItemInFlight,
            None => {}
        }
        inner.entries.insert(key, DecisionEntry::InFlight(decision.item_id.to_string()));
        inner.items.insert(
            item,
            ItemEntry::Delivering(decision.operation_id.to_string()),
        );
        DecisionBegun::Fresh
    }

    /// The delivery `decision` was delivered and answered `answer`: its item
    /// is answered.
    pub fn delivered(
        &self,
        decision: &DecisionFor<'_>,
        answer: ah_rest_api_contract::ManagerDecisionDeliveryResponse,
    ) {
        let key = decision.key();
        let item = decision.item();
        let mut inner = self.lock();
        inner.entries.insert(
            key.clone(),
            DecisionEntry::Delivered {
                claimant: decision.claimant.to_string(),
                answer,
            },
        );
        inner.order.push_back(key);
        while inner.order.len() > DELIVERED_DECISIONS_KEPT {
            if let Some(oldest) = inner.order.pop_front() {
                inner.entries.remove(&oldest);
            }
        }
        inner.items.insert(item.clone(), ItemEntry::Answered);
        inner.item_order.push_back(item);
        while inner.item_order.len() > DELIVERED_DECISIONS_KEPT {
            if let Some(oldest) = inner.item_order.pop_front() {
                if inner.items.get(&oldest) == Some(&ItemEntry::Answered) {
                    inner.items.remove(&oldest);
                }
            }
        }
    }

    /// The delivery `decision` ended without delivering anything (it was
    /// refused, deferred or failed): a later request under the id is a new
    /// attempt, and its item may be answered by another.
    pub fn abandon(&self, decision: &DecisionFor<'_>) {
        let key = decision.key();
        let item = decision.item();
        let mut inner = self.lock();
        if matches!(inner.entries.get(&key), Some(DecisionEntry::InFlight(_))) {
            inner.entries.remove(&key);
        }
        if inner.items.get(&item) == Some(&ItemEntry::Delivering(decision.operation_id.to_string()))
        {
            inner.items.remove(&item);
        }
    }

    /// Whether a decision was delivered to the item `item_id` parked on
    /// `request_id`, or is being delivered to it now.
    pub fn answered(&self, item_id: &str, request_id: Option<&str>) -> bool {
        self.lock().items.contains_key(&item_key(item_id, request_id))
    }

    /// The item `item_id` left the inbox: the record that it was answered
    /// goes (a later wait has another id or another request). A delivery to
    /// it in progress is left to end.
    pub fn forget_item(&self, item_id: &str) {
        self.lock().items.retain(|(item, _), entry| {
            item != item_id || matches!(entry, ItemEntry::Delivering(_))
        });
    }
}

#[cfg(test)]
#[path = "inbox_claims_tests.rs"]
mod tests;
