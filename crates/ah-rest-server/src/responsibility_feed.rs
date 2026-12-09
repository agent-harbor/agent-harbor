// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's half of a responsibility's standing entry
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ3 and § "Whose queue a
//! producer publishes to", the amendment for a line whose origin is the hub;
//! `specs/Notification-Routing.md` § Publish from outside the substrate, "How
//! it reaches the session").
//!
//! An `AlertsDigest` published from outside the substrate is stored on the
//! hub and stays `pending` (`ah_notification_routing::source_publish`). The
//! hub never writes into a daemon's database, so whenever the digests of a
//! responsibility, or its holder, may have changed it sends the daemons the
//! condition the standing entry mirrors
//! ([`ah_notification_routing::standing_digest_for`]) as a
//! [`DaemonChannelRequest::StandingDigest`](crate::daemon_channel::DaemonChannelRequest::StandingDigest),
//! down the reverse stream each daemon opened to the hub, and the daemon
//! writes the entry into the session's queue:
//!
//! * the responsibility's **current holder** (its reference resolved as a
//!   publish resolves it, a live session only) is sent the count of the open,
//!   unexpired digests, whichever session each was addressed to;
//! * every **other** session an open or recent digest of the responsibility
//!   was addressed to (a former holder) is sent a count of zero, so an entry
//!   standing in its queue is retracted. With no live holder (the label
//!   unbound, the handle released, the holder ended) every one of them is
//!   sent zero, and the digests stay pending.
//!
//! The condition is restated when:
//!
//! * a digest is published, acknowledged, answered (`/respond`), or expires
//!   (the TTL reaper) ([`DaemonHolderFeed`], the [`HolderFeed`] the
//!   notification routes and the reaper are given);
//! * the responsibility is bound or unbound ([`restate_soon`]), or a direct
//!   session claims a handle at registration, which may move a bound handle
//!   to it ([`restate_every_bound`]);
//! * a daemon opens a new reverse stream ([`tell_the_holders_on`]): it is sent
//!   the lines for its own sessions of every responsibility bound now or
//!   digested within the longest digest expiry, so an entry left standing
//!   while it was away (an unbind, a move) is retracted, and one owed to it is
//!   written.
//!
//! The condition is recomputed each time, under one lock per responsibility
//! held until the daemons answer, so two changes in quick succession (two
//! acknowledgements) reach the daemons in order and the last line each
//! writes is the latest condition. Changes that arrive while a restate is
//! already waiting for that lock are coalesced into it: the waiting restate
//! clears its mark once it holds the lock and before it reads the condition,
//! so it reads every change made before it. A daemon that is not connected,
//! or does not answer, leaves the digest pending: nothing falls through to a
//! person.
//!
//! Only a session that a daemon registered here (a direct session) is
//! reached: a session the hub holds no origin for has no daemon to write its
//! queue, and its digests stay pending until they expire.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use ah_notification_routing::{HolderFeed, NotificationStore, StandingDigest, standing_digest_for};
use tracing::{info, warn};

use crate::session_handles::{ResponsibilityContext, SessionResolution, resolve_reference_with};
use crate::state::AppState;

/// The prefix of a reference naming a responsibility.
const RESPONSIBILITY_PREFIX: &str = "responsibility:";

/// The [`HolderFeed`] of the hub's notification routes and TTL reaper: each
/// change is restated in a task of its own, unless one for the same
/// responsibility is already waiting to run, which then restates it too.
pub(crate) struct DaemonHolderFeed {
    pub(crate) state: AppState,
}

/// The key of one responsibility of the hub whose notification store is
/// `store` (one process may serve several, as tests do).
type ResponsibilityKey = (usize, String, String);

fn key_of(store: &NotificationStore, org_id: &str, reference: &str) -> ResponsibilityKey {
    (
        std::ptr::from_ref(store) as usize,
        org_id.to_string(),
        reference.to_string(),
    )
}

/// The responsibilities a restate is waiting to run for.
fn waiting() -> std::sync::MutexGuard<'static, HashSet<ResponsibilityKey>> {
    static WAITING: OnceLock<Mutex<HashSet<ResponsibilityKey>>> = OnceLock::new();
    WAITING
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl HolderFeed for DaemonHolderFeed {
    fn restate(&self, org_id: &str, reference: &str) {
        let Some(store) = self.state.notification_routes.clone() else {
            return;
        };
        let key = key_of(&store, org_id, reference);
        if !waiting().insert(key.clone()) {
            // A restate not yet past the lock reads this change too.
            return;
        }
        let state = self.state.clone();
        let (org_id, reference) = (org_id.to_string(), reference.to_string());
        tokio::spawn(async move {
            let lock = responsibility_lock(&store, &org_id, &reference);
            let _held = lock.lock().await;
            waiting().remove(&key);
            restate_held(&state, &store, &org_id, &reference, None).await;
        });
    }
}

/// Restate `reference` of `org_id` soon, coalesced with any restate already
/// waiting for it (the binding of its label changed).
pub(crate) fn restate_soon(state: &AppState, org_id: &str, reference: &str) {
    DaemonHolderFeed {
        state: state.clone(),
    }
    .restate(org_id, reference);
}

/// Restate every responsibility bound in `org_id`, in a task of its own: a
/// session claimed a handle, which may be one a responsibility is bound to.
pub(crate) fn restate_every_bound(state: &AppState, org_id: &str) {
    if state.notification_routes.is_none() {
        return;
    }
    let state = state.clone();
    let org_id = org_id.to_string();
    tokio::spawn(async move {
        match bound_references(&state, &org_id).await {
            Ok(references) => {
                for reference in references {
                    restate_soon(&state, &org_id, &reference);
                }
            }
            Err(error) => warn!(
                component = "responsibility-feed",
                "cannot list the responsibilities a claimed handle may hold: {error:#}"
            ),
        }
    });
}

/// The lock that orders the lines of one responsibility.
fn responsibility_lock(
    store: &NotificationStore,
    org_id: &str,
    reference: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    type Locks = Mutex<HashMap<ResponsibilityKey, Arc<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<Locks> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Locks::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.entry(key_of(store, org_id, reference)).or_default().clone()
}

/// The references `responsibility:<label>` of every binding of `org_id`.
async fn bound_references(state: &AppState, org_id: &str) -> anyhow::Result<Vec<String>> {
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(org_id).map_err(|error| anyhow::anyhow!("{error}"))?,
    );
    let context = ResponsibilityContext::of(state, &tenant);
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let bindings = context.bindings_on(tx.as_mut(), org_id).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(bindings
        .into_iter()
        .map(|(binding, _)| format!("{RESPONSIBILITY_PREFIX}{}", binding.label.as_str()))
        .collect())
}

/// The live session `reference` names in `org_id` now, as a publish resolves
/// it: `None` when it names none (unbound, released, ended, ambiguous).
async fn live_holder(
    state: &AppState,
    org_id: &str,
    reference: &str,
) -> anyhow::Result<Option<String>> {
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(org_id).map_err(|error| anyhow::anyhow!("{error}"))?,
    );
    let context = ResponsibilityContext::of(state, &tenant);
    Ok(
        match resolve_reference_with(&state.db, &tenant, reference, &context).await? {
            SessionResolution::Found {
                session_id,
                superseded: false,
            } => Some(session_id),
            _ => None,
        },
    )
}

/// Send the daemons the standing entry of `reference` as it stands now: its
/// count to the live holder, zero to every other session an open or recent
/// digest of it was addressed to; with `only_origin`, only the lines for
/// sessions whose daemon is `only_origin`.
pub(crate) async fn restate(
    state: &AppState,
    org_id: &str,
    reference: &str,
    only_origin: Option<&str>,
) {
    let Some(store) = state.notification_routes.as_ref() else {
        return;
    };
    let lock = responsibility_lock(store, org_id, reference);
    let _held = lock.lock().await;
    restate_held(state, store, org_id, reference, only_origin).await;
}

/// [`restate`], with the responsibility's lock held.
async fn restate_held(
    state: &AppState,
    store: &NotificationStore,
    org_id: &str,
    reference: &str,
    only_origin: Option<&str>,
) {
    let condition = match standing_digest_for(store, org_id, reference).await {
        Ok(Some(condition)) => condition,
        Ok(None) => return,
        Err(error) => {
            warn!(
                component = "responsibility-feed",
                reference = %reference,
                "cannot read the digests of a responsibility; its holder is told on the next \
                 change: {error}"
            );
            return;
        }
    };
    let holder = match live_holder(state, org_id, reference).await {
        Ok(holder) => holder,
        Err(error) => {
            warn!(
                component = "responsibility-feed",
                reference = %reference,
                "cannot resolve the holder of a responsibility; it is told on the next change: \
                 {error:#}"
            );
            return;
        }
    };
    let retracted = StandingDigest {
        unacknowledged: 0,
        ..condition.digest.clone()
    };
    let mut lines: Vec<(&str, &StandingDigest)> = Vec::new();
    if let Some(holder) = holder.as_deref() {
        lines.push((holder, &condition.digest));
    }
    for session_id in &condition.addressed {
        if holder.as_deref() != Some(session_id.as_str()) {
            lines.push((session_id, &retracted));
        }
    }
    for (session_id, digest) in lines {
        send_line(state, org_id, reference, session_id, digest, only_origin).await;
    }
}

/// Send `session_id`'s daemon `digest`, when the hub holds its origin (and
/// it is `only_origin`, when given).
async fn send_line(
    state: &AppState,
    org_id: &str,
    reference: &str,
    session_id: &str,
    digest: &StandingDigest,
    only_origin: Option<&str>,
) {
    let loggable = crate::handlers::direct_sessions::loggable_id(session_id);
    let origin =
        match crate::handlers::direct_sessions::direct_session_in_org(state, org_id, session_id)
            .await
        {
            Ok(Some(direct)) => direct.origin_device_id,
            Ok(None) => {
                info!(
                    component = "responsibility-feed",
                    event = "standing_digest_no_daemon",
                    reference = %reference,
                    session_id = %loggable,
                    unacknowledged = digest.unacknowledged,
                    "a session of a responsibility is not one a daemon registered here; its \
                     line is not sent"
                );
                return;
            }
            Err(error) => {
                warn!(
                    component = "responsibility-feed",
                    reference = %reference,
                    session_id = %loggable,
                    "cannot read the session's origin; its line is not sent: {error}"
                );
                return;
            }
        };
    if only_origin.is_some_and(|only| only != origin) {
        return;
    }
    match state
        .daemon_channels
        .request_standing_digest(org_id, &origin, session_id, digest)
        .await
    {
        Ok(answer) if answer.status == 200 => info!(
            component = "responsibility-feed",
            event = "standing_digest_written",
            reference = %reference,
            session_id = %loggable,
            origin_device_id = %origin,
            unacknowledged = digest.unacknowledged,
            outcome = %answer.body["outcome"].as_str().unwrap_or("not reported"),
            "the session's daemon wrote the responsibility's standing entry"
        ),
        Ok(answer) => warn!(
            component = "responsibility-feed",
            event = "standing_digest_refused",
            reference = %reference,
            session_id = %loggable,
            origin_device_id = %origin,
            status = answer.status,
            code = %answer.body["code"].as_str().unwrap_or("not reported"),
            "the session's daemon refused the responsibility's standing entry; its digests stay \
             pending"
        ),
        Err(error) => info!(
            component = "responsibility-feed",
            event = "standing_digest_pending",
            reference = %reference,
            session_id = %loggable,
            origin_device_id = %origin,
            reason = %error,
            "the session's daemon was not reached; it is sent the line when it reconnects"
        ),
    }
}

/// Send `origin`, whose reverse stream just opened, the lines for its own
/// sessions of every responsibility of `org_id` that is bound now or had a
/// digest published within the longest digest expiry: what changed while it
/// was away, including an entry to retract because the label was unbound or
/// moved. Runs in a task of its own.
pub(crate) fn tell_the_holders_on(state: &AppState, org_id: &str, origin: &str) {
    let Some(store) = state.notification_routes.clone() else {
        return;
    };
    let state = state.clone();
    let (org_id, origin) = (org_id.to_string(), origin.to_string());
    tokio::spawn(async move {
        let mut references = BTreeSet::new();
        match bound_references(&state, &org_id).await {
            Ok(bound) => references.extend(bound),
            Err(error) => warn!(
                component = "responsibility-feed",
                origin_device_id = %origin,
                "cannot list the responsibilities whose holders a reconnecting daemon may hold: \
                 {error:#}"
            ),
        }
        let window = ah_notification_routing::NotificationKind::AlertsDigest
            .default_expiry()
            .unwrap_or_else(|| chrono::Duration::hours(72));
        match store.digest_references_since(&org_id, chrono::Utc::now() - window).await {
            Ok(digested) => references.extend(digested),
            Err(error) => warn!(
                component = "responsibility-feed",
                origin_device_id = %origin,
                "cannot list the responsibilities recently digested for a reconnecting daemon: \
                 {error}"
            ),
        }
        for reference in references {
            restate(&state, &org_id, &reference, Some(&origin)).await;
        }
    });
}
