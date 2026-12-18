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
//! - **A person's terminal command.** `ah browser real-sites sign-in` runs
//!   its browser itself, at the person's terminal, not through a helper. It
//!   registers its run here ([`HandoffHosts::register_terminal_host`]) with
//!   the person's UI credential, a connection-bound `AhUiToken` the daemon
//!   minted on its control socket for that attested, unsandboxed process
//!   (`POST /api/v1/browser-handoff-hosts`, `crate::handoff_view_proxy`).
//!   It gets an id and a key as a helper does and attests its request the
//!   same way, over the organization, no session (the empty string; a
//!   session id is never empty) and the view URL. Such a registration
//!   attests only a request that names no session, and only while the
//!   credential it was made with is live: the token is revoked when the
//!   command's control connection closes, however the command ends, and the
//!   command also removes it (`DELETE`). A registration needs the person's
//!   credential, which an agent in a sandbox cannot hold, so this lets no
//!   process the person did not start put a page in front of them.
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
/// What a terminal command's attestation is computed over in place of a
/// session (module docs).
pub const TERMINAL_HOST_SESSION: &str = "";
/// The most terminal registrations at once (ones whose credential is no
/// longer live are dropped first).
const MAX_TERMINAL_HOSTS: usize = 16;
/// How long a view ticket can be redeemed.
pub const VIEW_TICKET_TTL: Duration = Duration::from_secs(60);
/// The most outstanding view tickets (expired ones are dropped first).
const MAX_VIEW_TICKETS: usize = 1024;

#[derive(Debug)]
struct Helper {
    key: Zeroizing<[u8; 32]>,
    org: String,
    /// The session a daemon-started helper serves; `None` for a person's
    /// terminal command.
    session: Option<String>,
    /// The person's credential a terminal command registered with; it
    /// attests only while that credential is live.
    credential: Option<crate::data_auth::UiCredentialId>,
}

/// Why a terminal registration was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalHostError {
    /// [`MAX_TERMINAL_HOSTS`] live registrations already.
    TooMany,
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
                session: Some(session.to_string()),
                credential: None,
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

    /// Register a person's terminal command of `org` that presented the
    /// person's `credential` (module docs): its id and key (hex). Its
    /// registration lasts until [`Self::unregister_terminal_host`] or until
    /// `credential` is no longer live (`live`).
    pub fn register_terminal_host(
        &self,
        org: &str,
        credential: crate::data_auth::UiCredentialId,
        live: &dyn Fn(&crate::data_auth::UiCredentialId) -> bool,
    ) -> Result<(String, Zeroizing<String>), TerminalHostError> {
        let mut helpers = self.helpers.lock().unwrap_or_else(PoisonError::into_inner);
        helpers.retain(|_, helper| helper.credential.as_ref().is_none_or(live));
        if helpers.values().filter(|helper| helper.credential.is_some()).count()
            >= MAX_TERMINAL_HOSTS
        {
            return Err(TerminalHostError::TooMany);
        }
        let id = hex::encode(&random_bytes()[..16]);
        let key = Zeroizing::new(random_bytes());
        let key_hex = Zeroizing::new(hex::encode(*key));
        helpers.insert(
            id.clone(),
            Helper {
                key,
                org: org.to_string(),
                session: None,
                credential: Some(credential),
            },
        );
        Ok((id, key_hex))
    }

    /// Remove terminal registration `id`, when `credential` made it.
    /// Returns whether it was removed.
    pub fn unregister_terminal_host(
        &self,
        id: &str,
        credential: &crate::data_auth::UiCredentialId,
    ) -> bool {
        let mut helpers = self.helpers.lock().unwrap_or_else(PoisonError::into_inner);
        let made_it = helpers
            .get(id)
            .and_then(|helper| helper.credential.as_ref())
            .is_some_and(|made| made.ct_eq(credential));
        if made_it {
            helpers.remove(id);
        }
        made_it
    }

    /// Whether the request of `org` whose extras are `extras` and whose view
    /// is `view_url` was raised by a helper this daemon is running now, for
    /// the session the request names, or, naming none, by a person's
    /// terminal command registered with a credential that is still live
    /// (`live`; module docs).
    pub fn attests(
        &self,
        org: &str,
        extras: &Value,
        view_url: &str,
        live: &dyn Fn(&crate::data_auth::UiCredentialId) -> bool,
    ) -> bool {
        let attestation = &extras[RAISED_BY_HOST_EXTRAS_KEY];
        let (Some(id), Some(mac)) = (attestation["id"].as_str(), attestation["mac"].as_str())
        else {
            return false;
        };
        let session = match extras.get(RAISED_BY_SESSION_EXTRAS_KEY) {
            None => None,
            Some(value) => match value.as_str() {
                Some(session) if session != TERMINAL_HOST_SESSION => Some(session),
                _ => return false,
            },
        };
        let helpers = self.helpers.lock().unwrap_or_else(PoisonError::into_inner);
        helpers.get(id).is_some_and(|helper| {
            helper.org == org
                && helper.session.as_deref() == session
                && helper.credential.as_ref().is_none_or(live)
                && host_attestation_matches(
                    &*helper.key,
                    org,
                    session.unwrap_or(TERMINAL_HOST_SESSION),
                    view_url,
                    mac,
                )
        })
    }

    /// The organization and session of the daemon-started helper `id`
    /// (never a person's terminal registration) when `mac_hex` is its key's
    /// HMAC over `message` ([`host_attestation_matches`], with `message` in
    /// place of the view URL), compared in constant time. The captcha ledger's
    /// helper routes authenticate a helper this way
    /// (`crate::captcha_ledger`); their messages carry their own prefix, so
    /// one never verifies as the other's or as a handoff's.
    pub fn helper_attesting(
        &self,
        id: &str,
        message: &str,
        mac_hex: &str,
    ) -> Option<(String, String)> {
        let helpers = self.helpers.lock().unwrap_or_else(PoisonError::into_inner);
        let helper = helpers.get(id)?;
        let session = helper.session.as_deref()?;
        host_attestation_matches(&*helper.key, &helper.org, session, message, mac_hex)
            .then(|| (helper.org.clone(), session.to_string()))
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
        assert!(hosts.attests("org", &extras(&helper.id, &mac, "s"), VIEW, &|_| true));
        // Another view, session, organization, or a forged MAC: refused.
        assert!(!hosts.attests(
            "org",
            &extras(&helper.id, &mac, "s"),
            "http://127.0.0.1:4001/handoff/abc",
            &|_| true
        ));
        assert!(!hosts.attests("org", &extras(&helper.id, &mac, "t"), VIEW, &|_| true));
        assert!(!hosts.attests("other", &extras(&helper.id, &mac, "s"), VIEW, &|_| true));
        let forged = host_attestation(&[0u8; 32], "org", "s", VIEW);
        assert!(!hosts.attests("org", &extras(&helper.id, &forged, "s"), VIEW, &|_| true));
        // No attestation at all (an insert through the loopback REST port).
        assert!(!hosts.attests(
            "org",
            &json!({ RAISED_BY_SESSION_EXTRAS_KEY: "s" }),
            VIEW,
            &|_| true
        ));
        // A helper that has ended attests nothing.
        let id = helper.id.clone();
        drop(helper);
        assert!(!hosts.attests("org", &extras(&id, &mac, "s"), VIEW, &|_| true));
    }

    /// A person's terminal command attests only a request that names no
    /// session, its own view, while its credential is live and until it is
    /// removed; a session helper's key never attests a sessionless request,
    /// nor a terminal key a session's.
    #[test]
    fn a_terminal_host_attests_its_own_sessionless_view_while_its_credential_lives() {
        use crate::data_auth::UiCredentialId;
        let hosts = Arc::new(HandoffHosts::default());
        let person = UiCredentialId::from_digest([1; 32]);
        let other = UiCredentialId::from_digest([2; 32]);
        let live_person = |id: &UiCredentialId| id.ct_eq(&person);
        let (id, key_hex) = hosts.register_terminal_host("org", person, &live_person).unwrap();
        let key = hex::decode(key_hex.as_str()).unwrap();
        let mac = host_attestation(&key, "org", TERMINAL_HOST_SESSION, VIEW);
        let terminal = json!({ RAISED_BY_HOST_EXTRAS_KEY: { "id": id, "mac": mac } });
        assert!(hosts.attests("org", &terminal, VIEW, &live_person));
        // Another view or organization, or a session named: refused.
        assert!(!hosts.attests(
            "org",
            &terminal,
            "http://127.0.0.1:4001/handoff/abc",
            &live_person
        ));
        assert!(!hosts.attests("other", &terminal, VIEW, &live_person));
        assert!(!hosts.attests("org", &extras(&id, &mac, "s"), VIEW, &live_person));
        let mut empty = terminal.clone();
        empty[RAISED_BY_SESSION_EXTRAS_KEY] = json!("");
        assert!(!hosts.attests("org", &empty, VIEW, &live_person));
        // Its credential revoked (the command's control connection closed).
        assert!(!hosts.attests("org", &terminal, VIEW, &|_| false));
        // A session helper's attestation of a sessionless request: refused.
        let helper = hosts.register_helper("org", "s");
        let helper_key = hex::decode(helper.key_hex.as_str()).unwrap();
        let helper_mac = host_attestation(&helper_key, "org", TERMINAL_HOST_SESSION, VIEW);
        let sessionless =
            json!({ RAISED_BY_HOST_EXTRAS_KEY: { "id": helper.id, "mac": helper_mac } });
        assert!(!hosts.attests("org", &sessionless, VIEW, &|_| true));
        // Only the credential that registered it removes it.
        assert!(!hosts.unregister_terminal_host(&id, &other));
        assert!(hosts.attests("org", &terminal, VIEW, &live_person));
        assert!(hosts.unregister_terminal_host(&id, &person));
        assert!(!hosts.attests("org", &terminal, VIEW, &live_person));
        // Bounded: dead registrations are dropped to make room, live ones count.
        for _ in 0..MAX_TERMINAL_HOSTS {
            hosts.register_terminal_host("org", person, &live_person).unwrap();
        }
        assert!(matches!(
            hosts.register_terminal_host("org", person, &live_person),
            Err(TerminalHostError::TooMany)
        ));
        assert!(hosts.register_terminal_host("org", other, &|id| id.ct_eq(&other)).is_ok());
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
