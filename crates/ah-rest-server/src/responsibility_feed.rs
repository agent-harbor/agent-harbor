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
//! responsibility may have changed it sends the holder's daemon the
//! condition its standing entry mirrors
//! ([`ah_notification_routing::standing_digest_for`]) as a
//! [`DaemonChannelRequest::StandingDigest`](crate::daemon_channel::DaemonChannelRequest::StandingDigest),
//! down the reverse stream that daemon opened to the hub, and the daemon
//! writes the entry into the session's queue:
//!
//! * a digest is published, or one is acknowledged ([`DaemonHolderFeed`],
//!   the [`HolderFeed`] the notification routes are given);
//! * the holder's daemon opens a new reverse stream ([`tell_the_holders_on`]):
//!   a daemon that was not connected receives the line when it reconnects,
//!   until the digests expire.
//!
//! The condition is recomputed each time, under one lock per responsibility
//! held until the daemon answers, so two changes in quick succession (two
//! acknowledgements) reach the daemon in order and the last line it writes
//! is the latest condition. A daemon that is not connected, or does not
//! answer, leaves the digest pending: nothing falls through to a person.
//!
//! Only a holder that a daemon registered here (a direct session) is reached:
//! a session the hub holds no origin for has no daemon to write its queue,
//! and its digests stay pending until they expire.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ah_notification_routing::{HolderFeed, standing_digest_for};
use tracing::{info, warn};

use crate::state::AppState;

/// The [`HolderFeed`] of the hub's notification routes: each change is
/// restated to the holder's daemon in a task of its own.
pub(crate) struct DaemonHolderFeed {
    pub(crate) state: AppState,
}

impl HolderFeed for DaemonHolderFeed {
    fn restate(&self, org_id: &str, reference: &str) {
        let state = self.state.clone();
        let (org_id, reference) = (org_id.to_string(), reference.to_string());
        tokio::spawn(async move {
            restate(&state, &org_id, &reference, None).await;
        });
    }
}

/// The lock that orders the lines of one responsibility of the hub whose
/// notification store is `store` (one process may serve several, as tests
/// do).
fn responsibility_lock(
    store: &ah_notification_routing::NotificationStore,
    org_id: &str,
    reference: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    type Locks = Mutex<HashMap<(usize, String, String), Arc<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<Locks> = OnceLock::new();
    let hub = std::ptr::from_ref(store) as usize;
    let mut locks = LOCKS
        .get_or_init(Locks::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    locks
        .entry((hub, org_id.to_string(), reference.to_string()))
        .or_default()
        .clone()
}

/// Send the holder's daemon the standing entry of `reference` as it stands
/// now; with `only_origin`, only when that daemon is `only_origin`.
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
    let (session_id, digest) = match standing_digest_for(store, org_id, reference).await {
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
    let loggable = crate::handlers::direct_sessions::loggable_id(&session_id);
    let origin =
        match crate::handlers::direct_sessions::direct_session_in_org(state, org_id, &session_id)
            .await
        {
            Ok(Some(direct)) => direct.origin_device_id,
            Ok(None) => {
                info!(
                    component = "responsibility-feed",
                    event = "standing_digest_no_daemon",
                    reference = %reference,
                    session_id = %loggable,
                    "the holder of a responsibility is not a session a daemon registered here; \
                     its digests stay pending"
                );
                return;
            }
            Err(error) => {
                warn!(
                    component = "responsibility-feed",
                    reference = %reference,
                    session_id = %loggable,
                    "cannot read the holder's origin; its digests stay pending: {error}"
                );
                return;
            }
        };
    if only_origin.is_some_and(|only| only != origin) {
        return;
    }
    match state
        .daemon_channels
        .request_standing_digest(org_id, &origin, &session_id, &digest)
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
            "the holder's daemon wrote the responsibility's standing entry"
        ),
        Ok(answer) => warn!(
            component = "responsibility-feed",
            event = "standing_digest_refused",
            reference = %reference,
            session_id = %loggable,
            origin_device_id = %origin,
            status = answer.status,
            code = %answer.body["code"].as_str().unwrap_or("not reported"),
            "the holder's daemon refused the responsibility's standing entry; its digests stay \
             pending"
        ),
        Err(error) => info!(
            component = "responsibility-feed",
            event = "standing_digest_pending",
            reference = %reference,
            session_id = %loggable,
            origin_device_id = %origin,
            reason = %error,
            "the holder's daemon was not reached; its digests stay pending until it reconnects"
        ),
    }
}

/// Send `origin`, whose reverse stream just opened, the standing entry of
/// every responsibility of `org_id` whose holder it registered here: what
/// changed while it was away. Runs in a task of its own.
pub(crate) fn tell_the_holders_on(state: &AppState, org_id: &str, origin: &str) {
    if state.notification_routes.is_none() {
        return;
    }
    let state = state.clone();
    let (org_id, origin) = (org_id.to_string(), origin.to_string());
    tokio::spawn(async move {
        let bindings: anyhow::Result<Vec<String>> = async {
            let tenant = ah_local_db::TenantContext::new(
                ah_local_db::TenantId::new(&org_id).map_err(|error| anyhow::anyhow!("{error}"))?,
            );
            let context = crate::session_handles::ResponsibilityContext::of(&state, &tenant);
            let mut tx = state.db.begin_tenant_tx(&org_id).await?;
            let bindings = context.bindings_on(tx.as_mut(), &org_id).await?;
            tx.commit().await.map_err(ah_local_db::Error::from)?;
            Ok(bindings
                .into_iter()
                .map(|(binding, _)| format!("responsibility:{}", binding.label.as_str()))
                .collect())
        }
        .await;
        match bindings {
            Ok(references) => {
                for reference in references {
                    restate(&state, &org_id, &reference, Some(&origin)).await;
                }
            }
            Err(error) => warn!(
                component = "responsibility-feed",
                origin_device_id = %origin,
                "cannot list the responsibilities whose holders a reconnecting daemon may hold: \
                 {error:#}"
            ),
        }
    });
}
