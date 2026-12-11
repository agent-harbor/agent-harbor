// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rings: the call requests and urgent calls that ring every surface of the
//! user until the first response ends them everywhere
//! (`specs/REST-Service/API.md` § Voice Input, TTS, and Calls;
//! `specs/WebUI-PRD.md` WCALL-AREQ2; `specs/Voice-Channel.md` § How the call
//! reaches the user).
//!
//! The hub is the single source of a ring's state. [`RingStore`] holds the
//! rings of each tenant, decides the race between surfaces (the first
//! response wins, every later one learns the outcome and who gave it), ends
//! an unanswered ring at the ring timeout, and announces every change on one
//! broadcast channel that `GET /api/v1/voice/rings/events` filters per tenant.
//!
//! Rings live in memory. A ring outlives no hub restart: a restarted hub
//! rings nothing, and the call request or urgent call that rang is decided by
//! the Voice Channel's end of the chain (VUC-C7), not by this store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// The ring timeout when nothing configures one: `ring_timeout_s` of
/// `[voice.call]` (`specs/Voice-Channel.md` § Configuration).
pub const DEFAULT_RING_TIMEOUT: Duration = Duration::from_secs(45);

/// Ended rings kept for answering a late response with the outcome, per
/// tenant. Older ones are forgotten; a response to a forgotten ring is told
/// the ring is unknown.
const ENDED_KEPT: usize = 256;

/// The most rings ringing at once for one tenant. A Manager that rings more
/// is refused: rings are rare by design (Voice-Channel § Rate limits).
pub const MAX_RINGING: usize = 32;

/// Capacity of the change channel. A subscriber that falls this far behind
/// is told to resynchronise (it reconnects and gets the snapshot again).
const CHANNEL_CAPACITY: usize = 256;

/// The surface that gave a response: a WebUI tab, the Agent Harbor app, a
/// phone (`specs/WebUI-PRD.md` WCALL-AREQ2, "This device's name").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Surface {
    /// Stable per device and browser, chosen by the client.
    pub id: String,
    /// What other surfaces show: "Answered on <label>".
    pub label: String,
}

/// The conversation or session that raises a call request or urgent call,
/// where the user's confirmed verdict comes back (`specs/Voice-Channel.md`
/// § The Prepared Call; API.md `origin`): `{ "conversation": "<id>" }` or
/// `{ "session": "<id>" }`, exactly one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOrigin {
    /// A Manager conversation: the confirmed verdict is posted there as a
    /// Manager turn.
    Conversation(String),
    /// A session: the confirmed verdict goes to its owning manager.
    Session(String),
}

/// What rings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingKind {
    CallRequest,
    UrgentCall,
}

/// A ringing call request or urgent call, as every surface shows it
/// (`GET /api/v1/voice/rings`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ring {
    /// The call request's or urgent call's id.
    pub ring_id: String,
    pub kind: RingKind,
    pub title: String,
    pub situation: String,
    /// Who asks, for a call request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub who_asks: Option<String>,
    /// The reason from the closed list, for an urgent call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// "high" or "critical", for an urgent call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgency: Option<String>,
    /// The one-sentence Why now, for an urgent call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why_now: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_question: Option<String>,
    pub ring_ends_at: DateTime<Utc>,
    /// Whether the call engine has prepared the call (VCP-M1b); `false`
    /// while no engine is configured.
    pub engine_ready: bool,
    /// Whether the call's opening is prepared: its words and audio are made
    /// and play the instant the call is answered (call-demo question 17).
    /// `false` while it is made, when it failed, and for a talker that opens
    /// live.
    pub opening_ready: bool,
}

/// What a new ring carries, before the store gives it its end time.
#[derive(Debug, Clone)]
pub struct RingDraft {
    pub kind: RingKind,
    pub title: String,
    pub situation: String,
    pub who_asks: Option<String>,
    pub reason: Option<String>,
    pub urgency: Option<String>,
    pub why_now: Option<String>,
    pub first_question: Option<String>,
    /// The call brief, kept for the call (Voice-Channel § The call brief).
    pub brief: Option<String>,
    /// Where the confirmed verdict goes back, when the caller named it.
    pub origin: Option<CallOrigin>,
}

/// How a ring ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingOutcome {
    Answered,
    Declined,
    Later,
    TextMe,
    Unanswered,
}

/// A surface's response to a ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingResponse {
    Answer,
    Decline,
    Later,
    TextMe,
}

impl RingResponse {
    fn outcome(self) -> RingOutcome {
        match self {
            Self::Answer => RingOutcome::Answered,
            Self::Decline => RingOutcome::Declined,
            Self::Later => RingOutcome::Later,
            Self::TextMe => RingOutcome::TextMe,
        }
    }
}

/// A change every subscriber of the tenant sees.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RingEvent {
    RingStarted {
        ring: Ring,
    },
    RingUpdated {
        ring: Ring,
    },
    #[serde(rename_all = "camelCase")]
    RingEnded {
        ring_id: String,
        outcome: RingOutcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        by: Option<Surface>,
    },
    /// A call to show on `surface` as its companion display (Show on…,
    /// WebUI-PRD.md WCALL-AREQ9): the page subscribed as that surface opens it.
    #[serde(rename_all = "camelCase")]
    Display {
        call_id: String,
        title: String,
        surface: String,
    },
}

/// A change, with the tenant it belongs to.
#[derive(Debug, Clone)]
pub struct TenantRingEvent {
    pub tenant: String,
    pub event: RingEvent,
}

/// The winning response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingWon {
    pub outcome: RingOutcome,
    /// The call's id, for an answer.
    pub call_id: Option<String>,
}

/// Why a response did not win.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingRefusal {
    /// No such ring of this kind for this tenant.
    NotFound,
    /// The ring already ended: how, and by which surface.
    Ended {
        outcome: RingOutcome,
        by: Option<Surface>,
    },
    /// `text_me` on a call request: only an urgent call offers it.
    NotOffered,
}

/// Why a ring could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingStartRefusal {
    /// [`MAX_RINGING`] rings already ring for the tenant.
    TooMany,
}

#[derive(Debug, Clone)]
struct Ended {
    outcome: RingOutcome,
    by: Option<Surface>,
    /// The call an answer opened.
    call_id: Option<String>,
}

/// The call an answer opened: its ring, its tenant and its surface, and what
/// its verdict needs: the ring's title and origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnsweredCall {
    pub tenant: String,
    pub ring_id: String,
    pub call_id: String,
    pub surface: Surface,
    pub title: String,
    pub origin: Option<CallOrigin>,
}

#[derive(Debug)]
struct Record {
    ring: Ring,
    // The brief is held for the call engine (VCP-M1b) and the call's record.
    brief: Option<String>,
    origin: Option<CallOrigin>,
    ended: Option<Ended>,
}

#[derive(Debug, Default)]
struct TenantRings {
    records: HashMap<String, Record>,
    /// Ended ring ids, oldest first, for forgetting beyond [`ENDED_KEPT`].
    ended_order: Vec<String>,
}

/// The rings of every tenant (module docs).
#[derive(Debug)]
pub struct RingStore {
    tenants: Mutex<HashMap<String, TenantRings>>,
    events: broadcast::Sender<TenantRingEvent>,
    ring_timeout: Duration,
}

impl RingStore {
    /// A store whose rings end, unanswered, after `ring_timeout`.
    pub fn new(ring_timeout: Duration) -> Arc<Self> {
        let (events, _) = broadcast::channel(CHANNEL_CAPACITY);
        Arc::new(Self {
            tenants: Mutex::new(HashMap::new()),
            events,
            ring_timeout,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, TenantRings>> {
        // A poisoned lock means a panic while the map was consistent at
        // every await-free step; the map is still usable.
        self.tenants.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts a ring for `tenant` and ends it, unanswered, at the ring
    /// timeout unless a response ends it first. Must run inside a Tokio
    /// runtime (the timeout is a spawned task).
    pub fn start(
        self: &Arc<Self>,
        tenant: &str,
        draft: RingDraft,
    ) -> Result<Ring, RingStartRefusal> {
        let ring_id = uuid::Uuid::new_v4().to_string();
        let timeout = chrono::Duration::from_std(self.ring_timeout)
            .unwrap_or_else(|_| chrono::Duration::seconds(45));
        let ring = Ring {
            ring_id: ring_id.clone(),
            kind: draft.kind,
            title: draft.title,
            situation: draft.situation,
            who_asks: draft.who_asks,
            reason: draft.reason,
            urgency: draft.urgency,
            why_now: draft.why_now,
            first_question: draft.first_question,
            ring_ends_at: Utc::now() + timeout,
            engine_ready: false,
            opening_ready: false,
        };
        {
            let mut tenants = self.lock();
            let rings = tenants.entry(tenant.to_string()).or_default();
            let ringing = rings.records.values().filter(|record| record.ended.is_none()).count();
            if ringing >= MAX_RINGING {
                return Err(RingStartRefusal::TooMany);
            }
            rings.records.insert(
                ring_id.clone(),
                Record {
                    ring: ring.clone(),
                    brief: draft.brief,
                    origin: draft.origin,
                    ended: None,
                },
            );
            // Sent under the lock, so a subscriber's snapshot and its events
            // never overlap or leave a gap (see `subscribe`).
            let _ = self.events.send(TenantRingEvent {
                tenant: tenant.to_string(),
                event: RingEvent::RingStarted { ring: ring.clone() },
            });
        }
        let store: Weak<Self> = Arc::downgrade(self);
        let tenant = tenant.to_string();
        let timeout = self.ring_timeout;
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            if let Some(store) = store.upgrade() {
                let _ = store.end(&tenant, &ring_id, None, RingOutcome::Unanswered, None, None);
            }
        });
        Ok(ring)
    }

    /// A surface's response to a ring of `kind`. The first response to a
    /// ringing ring wins and ends it everywhere; every later one is refused
    /// with the outcome and the surface that gave it.
    pub fn respond(
        &self,
        tenant: &str,
        ring_id: &str,
        kind: RingKind,
        response: RingResponse,
        surface: Surface,
    ) -> Result<RingWon, RingRefusal> {
        if kind == RingKind::CallRequest && response == RingResponse::TextMe {
            return Err(RingRefusal::NotOffered);
        }
        {
            let tenants = self.lock();
            let record = tenants
                .get(tenant)
                .and_then(|rings| rings.records.get(ring_id))
                .filter(|record| record.ring.kind == kind)
                .ok_or(RingRefusal::NotFound)?;
            if let Some(ended) = &record.ended {
                return Err(RingRefusal::Ended {
                    outcome: ended.outcome,
                    by: ended.by.clone(),
                });
            }
        }
        let call_id = (response == RingResponse::Answer).then(|| uuid::Uuid::new_v4().to_string());
        self.end(
            tenant,
            ring_id,
            Some(kind),
            response.outcome(),
            Some(surface),
            call_id.clone(),
        )
        .map(|()| RingWon {
            outcome: response.outcome(),
            call_id,
        })
    }

    /// The call the answer to `ring_id` opened, if it was answered.
    /// The call brief `ring_id` was placed with, if any.
    pub fn brief(&self, tenant: &str, ring_id: &str) -> Option<String> {
        let tenants = self.lock();
        tenants.get(tenant)?.records.get(ring_id)?.brief.clone()
    }

    /// Where the confirmed verdict of `ring_id` goes back, if it named that.
    pub fn origin(&self, tenant: &str, ring_id: &str) -> Option<CallOrigin> {
        let tenants = self.lock();
        tenants.get(tenant)?.records.get(ring_id)?.origin.clone()
    }

    pub fn answered(&self, tenant: &str, ring_id: &str) -> Option<AnsweredCall> {
        let tenants = self.lock();
        let record = tenants.get(tenant)?.records.get(ring_id)?;
        let ended = record.ended.as_ref()?;
        Some(AnsweredCall {
            tenant: tenant.to_string(),
            ring_id: ring_id.to_string(),
            call_id: ended.call_id.clone()?,
            surface: ended.by.clone()?,
            title: record.ring.title.clone(),
            origin: record.origin.clone(),
        })
    }

    /// Whether the call engine has prepared the ringing `ring_id`, and its
    /// opening; a change is announced as `ring_updated`. A ring that ended is
    /// left as it was. An opening is never ready without the engine.
    pub fn set_readiness(
        &self,
        tenant: &str,
        ring_id: &str,
        engine_ready: bool,
        opening_ready: bool,
    ) {
        let opening_ready = engine_ready && opening_ready;
        let mut tenants = self.lock();
        let Some(record) = tenants.get_mut(tenant).and_then(|rings| rings.records.get_mut(ring_id))
        else {
            return;
        };
        if record.ended.is_some()
            || (record.ring.engine_ready == engine_ready
                && record.ring.opening_ready == opening_ready)
        {
            return;
        }
        record.ring.engine_ready = engine_ready;
        record.ring.opening_ready = opening_ready;
        let _ = self.events.send(TenantRingEvent {
            tenant: tenant.to_string(),
            event: RingEvent::RingUpdated {
                ring: record.ring.clone(),
            },
        });
    }

    /// A receiver of every change of every tenant's rings (the engine
    /// bridge follows the ends of the rings it prepared).
    /// Tells the tenant's ring stream to show `call_id` on `surface` (Show on…).
    /// A surface that is not subscribed now does not get it later.
    pub fn announce_display(&self, tenant: &str, call_id: &str, title: &str, surface: &str) {
        let _ = self.events.send(TenantRingEvent {
            tenant: tenant.to_string(),
            event: RingEvent::Display {
                call_id: call_id.to_string(),
                title: title.to_string(),
                surface: surface.to_string(),
            },
        });
    }

    pub fn changes(&self) -> broadcast::Receiver<TenantRingEvent> {
        self.events.subscribe()
    }

    /// Ends a ringing ring, once. Returns the refusal a later response gets
    /// when it already ended.
    fn end(
        &self,
        tenant: &str,
        ring_id: &str,
        kind: Option<RingKind>,
        outcome: RingOutcome,
        by: Option<Surface>,
        call_id: Option<String>,
    ) -> Result<(), RingRefusal> {
        let mut tenants = self.lock();
        let rings = tenants.get_mut(tenant).ok_or(RingRefusal::NotFound)?;
        let record = rings
            .records
            .get_mut(ring_id)
            .filter(|record| kind.is_none_or(|kind| record.ring.kind == kind))
            .ok_or(RingRefusal::NotFound)?;
        if let Some(ended) = &record.ended {
            return Err(RingRefusal::Ended {
                outcome: ended.outcome,
                by: ended.by.clone(),
            });
        }
        record.ended = Some(Ended {
            outcome,
            by: by.clone(),
            call_id,
        });
        let _ = self.events.send(TenantRingEvent {
            tenant: tenant.to_string(),
            event: RingEvent::RingEnded {
                ring_id: ring_id.to_string(),
                outcome,
                by,
            },
        });
        rings.ended_order.push(ring_id.to_string());
        while rings.ended_order.len() > ENDED_KEPT {
            let forgotten = rings.ended_order.remove(0);
            rings.records.remove(&forgotten);
        }
        Ok(())
    }

    /// The tenant's rings that ring now, oldest end first.
    pub fn ringing(&self, tenant: &str) -> Vec<Ring> {
        let tenants = self.lock();
        let mut rings: Vec<Ring> = tenants
            .get(tenant)
            .map(|rings| {
                rings
                    .records
                    .values()
                    .filter(|record| record.ended.is_none())
                    .map(|record| record.ring.clone())
                    .collect()
            })
            .unwrap_or_default();
        rings.sort_by(|a, b| a.ring_ends_at.cmp(&b.ring_ends_at).then(a.ring_id.cmp(&b.ring_id)));
        rings
    }

    /// The tenant's ringing rings and a receiver of every later change,
    /// taken together: no change is both in the snapshot and received, and
    /// none falls between them.
    pub fn subscribe(&self, tenant: &str) -> (Vec<Ring>, broadcast::Receiver<TenantRingEvent>) {
        let tenants = self.lock();
        let receiver = self.events.subscribe();
        let mut rings: Vec<Ring> = tenants
            .get(tenant)
            .map(|rings| {
                rings
                    .records
                    .values()
                    .filter(|record| record.ended.is_none())
                    .map(|record| record.ring.clone())
                    .collect()
            })
            .unwrap_or_default();
        drop(tenants);
        rings.sort_by(|a, b| a.ring_ends_at.cmp(&b.ring_ends_at).then(a.ring_id.cmp(&b.ring_id)));
        (rings, receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(kind: RingKind) -> RingDraft {
        RingDraft {
            kind,
            title: "t".into(),
            situation: "s".into(),
            who_asks: None,
            reason: None,
            urgency: None,
            why_now: None,
            first_question: None,
            brief: None,
            origin: None,
        }
    }

    fn surface(id: &str) -> Surface {
        Surface {
            id: id.into(),
            label: id.into(),
        }
    }

    #[tokio::test]
    async fn only_the_first_of_many_concurrent_responses_wins() {
        let store = RingStore::new(Duration::from_secs(60));
        let ring = store.start("org", draft(RingKind::UrgentCall)).expect("starts");
        let mut handles = Vec::new();
        for index in 0..32 {
            let store = Arc::clone(&store);
            let ring_id = ring.ring_id.clone();
            handles.push(tokio::spawn(async move {
                let response = if index % 2 == 0 {
                    RingResponse::Answer
                } else {
                    RingResponse::Decline
                };
                store.respond(
                    "org",
                    &ring_id,
                    RingKind::UrgentCall,
                    response,
                    surface(&index.to_string()),
                )
            }));
        }
        let mut won = 0;
        for handle in handles {
            match handle.await.expect("joins") {
                Ok(_) => won += 1,
                Err(RingRefusal::Ended { by, .. }) => assert!(by.is_some()),
                Err(other) => panic!("unexpected refusal {other:?}"),
            }
        }
        assert_eq!(won, 1);
        assert!(store.ringing("org").is_empty());
    }

    #[tokio::test]
    async fn tenants_do_not_see_or_answer_each_others_rings() {
        let store = RingStore::new(Duration::from_secs(60));
        let ring = store.start("org-a", draft(RingKind::CallRequest)).expect("starts");
        assert!(store.ringing("org-b").is_empty());
        assert_eq!(
            store.respond(
                "org-b",
                &ring.ring_id,
                RingKind::CallRequest,
                RingResponse::Answer,
                surface("x")
            ),
            Err(RingRefusal::NotFound)
        );
        assert_eq!(store.ringing("org-a").len(), 1);
    }

    #[tokio::test]
    async fn text_me_is_offered_only_by_an_urgent_call() {
        let store = RingStore::new(Duration::from_secs(60));
        let ring = store.start("org", draft(RingKind::CallRequest)).expect("starts");
        assert_eq!(
            store.respond(
                "org",
                &ring.ring_id,
                RingKind::CallRequest,
                RingResponse::TextMe,
                surface("x")
            ),
            Err(RingRefusal::NotOffered)
        );
        assert_eq!(store.ringing("org").len(), 1, "the refusal changes nothing");
    }

    #[tokio::test]
    async fn a_tenant_rings_at_most_max_ringing_at_once() {
        let store = RingStore::new(Duration::from_secs(60));
        for _ in 0..MAX_RINGING {
            store.start("org", draft(RingKind::CallRequest)).expect("starts");
        }
        assert_eq!(
            store.start("org", draft(RingKind::CallRequest)),
            Err(RingStartRefusal::TooMany)
        );
        assert!(store.start("other", draft(RingKind::CallRequest)).is_ok());
    }

    #[tokio::test]
    async fn ended_rings_are_forgotten_beyond_the_kept_number() {
        let store = RingStore::new(Duration::from_secs(60));
        let first = store.start("org", draft(RingKind::CallRequest)).expect("starts");
        store
            .respond(
                "org",
                &first.ring_id,
                RingKind::CallRequest,
                RingResponse::Decline,
                surface("x"),
            )
            .expect("declines");
        for _ in 0..ENDED_KEPT {
            let ring = store.start("org", draft(RingKind::CallRequest)).expect("starts");
            store
                .respond(
                    "org",
                    &ring.ring_id,
                    RingKind::CallRequest,
                    RingResponse::Decline,
                    surface("x"),
                )
                .expect("declines");
        }
        assert_eq!(
            store.respond(
                "org",
                &first.ring_id,
                RingKind::CallRequest,
                RingResponse::Answer,
                surface("x")
            ),
            Err(RingRefusal::NotFound),
            "the oldest ended ring is forgotten"
        );
    }

    #[tokio::test]
    async fn a_subscription_never_misses_or_repeats_a_change() {
        let store = RingStore::new(Duration::from_secs(60));
        let before = store.start("org", draft(RingKind::CallRequest)).expect("starts");
        let (snapshot, mut receiver) = store.subscribe("org");
        assert_eq!(snapshot, vec![before.clone()]);
        let after = store.start("org", draft(RingKind::UrgentCall)).expect("starts");
        match receiver.recv().await.expect("an event").event {
            RingEvent::RingStarted { ring } => assert_eq!(ring.ring_id, after.ring_id),
            other => panic!("unexpected {other:?}"),
        }
        assert!(
            receiver.try_recv().is_err(),
            "the snapshot's ring is not sent again"
        );
    }

    #[test]
    fn an_origin_names_exactly_one_conversation_or_session() {
        assert_eq!(
            serde_json::from_value::<CallOrigin>(serde_json::json!({ "conversation": "c" })).ok(),
            Some(CallOrigin::Conversation("c".into()))
        );
        assert_eq!(
            serde_json::from_value::<CallOrigin>(serde_json::json!({ "session": "s" })).ok(),
            Some(CallOrigin::Session("s".into()))
        );
        for refused in [
            serde_json::json!({}),
            serde_json::json!({ "conversation": "c", "session": "s" }),
            serde_json::json!({ "task": "t" }),
        ] {
            assert!(
                serde_json::from_value::<CallOrigin>(refused.clone()).is_err(),
                "{refused} is refused"
            );
        }
    }

    #[test]
    fn events_serialise_as_the_api_names_them() {
        let event = RingEvent::RingEnded {
            ring_id: "r".into(),
            outcome: RingOutcome::TextMe,
            by: Some(surface("s")),
        };
        assert_eq!(
            serde_json::to_value(event).expect("json"),
            serde_json::json!({ "event": "ring_ended", "ringId": "r", "outcome": "text_me", "by": { "id": "s", "label": "s" } })
        );
    }
}
