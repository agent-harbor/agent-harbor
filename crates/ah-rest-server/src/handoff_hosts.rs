// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the daemon's proxy of a handoff's live page checks beyond the
//! notification itself (`crate::handoff_view_proxy`;
//! `specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person").
//!
//! - **Which helper raised it.** The daemon starts every browser helper of
//!   its agent sessions (`ah browser internal-run`) and registers it here
//!   first ([`HandoffHosts::register_helper`]): a random id and a random
//!   256-bit key, given to that helper alone in its environment, and the
//!   organization and session it serves. The helper's broker writes
//!   `payload.extras.raised_by_host = { id, mac }` into the request it
//!   raises, the HMAC of the key over the organization, the session and the
//!   view URL ([`ah_notification_routing::session_handoff::host_attestation`]).
//!   The proxy forwards a request only when that attestation verifies against
//!   a helper the daemon is running now ([`HandoffHosts::attests`]). A request
//!   put into the store any other way (the unauthenticated loopback
//!   `POST /api/v1/notifications`, a row written around the library) names no
//!   such helper's key, so the person is never shown its page through the
//!   daemon. The registration ends when the helper does.
//! - **The person's view tickets.** The page is served under CSP `sandbox`
//!   (an opaque origin), so its WebSocket presents `Origin: null` and the
//!   person's WebUI cookie is not sent with it. The page request, which does
//!   carry the person's credential, is given a one-time ticket
//!   ([`HandoffHosts::issue_ticket`]); the WebSocket presents it
//!   ([`HandoffHosts::redeem_ticket`]). A ticket names one notification of one
//!   organization, lives [`VIEW_TICKET_TTL`] and opens one socket.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rand::RngCore as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use ah_notification_routing::session_handoff::{
    RAISED_BY_HOST_EXTRAS_KEY, RAISED_BY_SESSION_EXTRAS_KEY, host_attestation_matches,
};

/// The variable naming a helper's id to it.
pub const HELPER_ID_ENV: &str = "AH_BROWSER_HANDOFF_HOST_ID";
/// The variable carrying a helper's key (64 hex characters) to it.
pub const HELPER_KEY_ENV: &str = "AH_BROWSER_HANDOFF_HOST_KEY";
/// How long a view ticket can be redeemed.
pub const VIEW_TICKET_TTL: Duration = Duration::from_secs(60);
/// The most outstanding view tickets (expired ones are dropped first).
const MAX_VIEW_TICKETS: usize = 1024;

#[derive(Debug)]
struct Helper {
    key: Zeroizing<[u8; 32]>,
    org: String,
    session: String,
}

#[derive(Debug)]
struct Ticket {
    org: String,
    notification_id: String,
    expires: Instant,
}

/// The daemon's running browser helpers and the person's view tickets
/// (module docs).
#[derive(Debug, Default)]
pub struct HandoffHosts {
    helpers: Mutex<HashMap<String, Helper>>,
    /// By the SHA-256 of the ticket, so the map holds no redeemable secret.
    tickets: Mutex<HashMap<[u8; 32], Ticket>>,
}

/// A registered helper: what to put in its environment, and the
/// registration, which ends when this is dropped.
pub struct HelperRegistration {
    pub id: String,
    /// The key, hex. Never logged.
    pub key_hex: Zeroizing<String>,
    _guard: HelperGuard,
}

impl std::fmt::Debug for HelperRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperRegistration")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl HelperRegistration {
    /// The environment entries that hand the helper its id and key.
    pub fn env(&self) -> [(&'static str, &str); 2] {
        [
            (HELPER_ID_ENV, self.id.as_str()),
            (HELPER_KEY_ENV, self.key_hex.as_str()),
        ]
    }
}

struct HelperGuard {
    hosts: Arc<HandoffHosts>,
    id: String,
}

impl Drop for HelperGuard {
    fn drop(&mut self) {
        self.hosts
            .helpers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

fn random_bytes() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes
}

impl HandoffHosts {
    /// Register a helper the daemon is about to start for `session` of
    /// `org`.
    pub fn register_helper(self: &Arc<Self>, org: &str, session: &str) -> HelperRegistration {
        let id = hex::encode(&random_bytes()[..16]);
        let key = Zeroizing::new(random_bytes());
        let key_hex = Zeroizing::new(hex::encode(*key));
        self.helpers.lock().unwrap_or_else(PoisonError::into_inner).insert(
            id.clone(),
            Helper {
                key,
                org: org.to_string(),
                session: session.to_string(),
            },
        );
        HelperRegistration {
            id: id.clone(),
            key_hex,
            _guard: HelperGuard {
                hosts: Arc::clone(self),
                id,
            },
        }
    }

    /// Whether the request of `org` whose extras are `extras` and whose view
    /// is `view_url` was raised by a helper this daemon is running now, for
    /// the session the request names (module docs).
    pub fn attests(&self, org: &str, extras: &Value, view_url: &str) -> bool {
        let attestation = &extras[RAISED_BY_HOST_EXTRAS_KEY];
        let (Some(id), Some(mac), Some(session)) = (
            attestation["id"].as_str(),
            attestation["mac"].as_str(),
            extras[RAISED_BY_SESSION_EXTRAS_KEY].as_str(),
        ) else {
            return false;
        };
        let helpers = self.helpers.lock().unwrap_or_else(PoisonError::into_inner);
        helpers.get(id).is_some_and(|helper| {
            helper.org == org
                && helper.session == session
                && host_attestation_matches(&*helper.key, org, session, view_url, mac)
        })
    }

    /// A one-time ticket for the WebSocket of notification `notification_id`
    /// of `org` (module docs).
    pub fn issue_ticket(&self, org: &str, notification_id: &str) -> String {
        let ticket = hex::encode(random_bytes());
        let now = Instant::now();
        let mut tickets = self.tickets.lock().unwrap_or_else(PoisonError::into_inner);
        tickets.retain(|_, ticket| ticket.expires > now);
        if tickets.len() >= MAX_VIEW_TICKETS {
            // The oldest goes first; a person opening pages that fast loses
            // only the sockets of pages they no longer look at.
            if let Some(oldest) =
                tickets.iter().min_by_key(|(_, ticket)| ticket.expires).map(|(key, _)| *key)
            {
                tickets.remove(&oldest);
            }
        }
        tickets.insert(
            Sha256::digest(ticket.as_bytes()).into(),
            Ticket {
                org: org.to_string(),
                notification_id: notification_id.to_string(),
                expires: now + VIEW_TICKET_TTL,
            },
        );
        ticket
    }

    /// Redeem `ticket` for notification `notification_id` of `org`: `true`
    /// once, while it lives, for the notification it was issued for.
    pub fn redeem_ticket(&self, ticket: &str, org: &str, notification_id: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(ticket.as_bytes()).into();
        let mut tickets = self.tickets.lock().unwrap_or_else(PoisonError::into_inner);
        match tickets.remove(&digest) {
            Some(found) => {
                found.expires > Instant::now()
                    && found.org == org
                    && found.notification_id == notification_id
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_notification_routing::session_handoff::host_attestation;
    use serde_json::json;

    const VIEW: &str = "http://127.0.0.1:4000/handoff/abc";

    fn extras(id: &str, mac: &str, session: &str) -> Value {
        json!({
            RAISED_BY_HOST_EXTRAS_KEY: { "id": id, "mac": mac },
            RAISED_BY_SESSION_EXTRAS_KEY: session,
        })
    }

    #[test]
    fn only_a_running_helpers_attestation_of_this_view_is_accepted() {
        let hosts = Arc::new(HandoffHosts::default());
        let helper = hosts.register_helper("org", "s");
        let key = hex::decode(helper.key_hex.as_str()).unwrap();
        let mac = host_attestation(&key, "org", "s", VIEW);
        assert!(hosts.attests("org", &extras(&helper.id, &mac, "s"), VIEW));
        // Another view, session, organization, or a forged MAC: refused.
        assert!(!hosts.attests(
            "org",
            &extras(&helper.id, &mac, "s"),
            "http://127.0.0.1:4001/handoff/abc"
        ));
        assert!(!hosts.attests("org", &extras(&helper.id, &mac, "t"), VIEW));
        assert!(!hosts.attests("other", &extras(&helper.id, &mac, "s"), VIEW));
        let forged = host_attestation(&[0u8; 32], "org", "s", VIEW);
        assert!(!hosts.attests("org", &extras(&helper.id, &forged, "s"), VIEW));
        // No attestation at all (an insert through the loopback REST port).
        assert!(!hosts.attests("org", &json!({ RAISED_BY_SESSION_EXTRAS_KEY: "s" }), VIEW));
        // A helper that has ended attests nothing.
        let id = helper.id.clone();
        drop(helper);
        assert!(!hosts.attests("org", &extras(&id, &mac, "s"), VIEW));
    }

    #[test]
    fn a_view_ticket_opens_one_socket_of_its_own_notification() {
        let hosts = HandoffHosts::default();
        let ticket = hosts.issue_ticket("org", "n1");
        assert!(!hosts.redeem_ticket("not-a-ticket", "org", "n1"));
        assert!(hosts.redeem_ticket(&ticket, "org", "n1"));
        assert!(
            !hosts.redeem_ticket(&ticket, "org", "n1"),
            "a ticket is single-use"
        );
        let other = hosts.issue_ticket("org", "n1");
        assert!(
            !hosts.redeem_ticket(&other, "org", "n2"),
            "another notification"
        );
        let foreign = hosts.issue_ticket("org", "n1");
        assert!(
            !hosts.redeem_ticket(&foreign, "other", "n1"),
            "another organization"
        );
    }
}
