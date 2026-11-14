// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser handoffs of agent sessions, as the daemon keeps them
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person", "From inside a sandbox").
//!
//! An agent session never raises a handoff itself. Inside a session `ah
//! browser` asks the daemon to run its script in a browser host the daemon
//! starts outside the session's sandbox; that host's broker (an unsandboxed
//! `ah browser`) raises the person-answered request into the store with the
//! real remote view's URL, which no session ever names or sees. The request
//! records the session it serves ([`RAISED_BY_SESSION_EXTRAS_KEY`]) in the
//! insert that creates it, so the session can list its handoffs' measurements
//! ([`list_session_handoffs`]) and nothing else.
//!
//! An earlier design let a session raise a handoff with a view URL of its
//! own choosing (`POST /api/v1/browser-handoffs`). The daemon could check
//! only the URL's shape, so an agent could put a page it served in front of
//! the person (`issues/2026-11-14-a-session-can-raise-a-handoff-whose-view-is-its-own-loopback-server.org`,
//! closed); that route and its broker-key protocol are gone.

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::model::{NotificationKind, NotificationKindMatcher, NotificationRecipient};
use crate::router::RouterError;
use crate::store::{ListNotificationsFilters, NotificationStore, StoreError};

/// The role a browser handoff is addressed to, as the inbox's other
/// operator-facing notifications are.
pub const HANDOFF_RECIPIENT_ROLE: &str = "operator";
/// `payload.extras` key holding a handoff's measurements
/// (`specs/Browser-Automation/Browser-Command.md` § "Measurements").
pub const HANDOFF_EXTRAS_KEY: &str = "handoff";
/// `payload.extras` key naming the agent session a handoff was raised for.
/// Written by the daemon-started browser host's broker, which the daemon
/// gives the session's id; never by the session.
pub const RAISED_BY_SESSION_EXTRAS_KEY: &str = "raised_by_session";

/// `payload.extras` key binding a handoff to the daemon-started browser
/// helper that raised it: `{ "id": <helper id>, "mac": <hex> }`, where `mac`
/// is [`host_attestation`] over the organization, the session and the view
/// URL with a key the daemon gave that helper alone (in its environment, for
/// the helper's lifetime). The daemon's proxy of the view forwards only for
/// a request whose attestation verifies against a helper it is running
/// (`ah_rest_server::handoff_hosts`): a request inserted any other way (the
/// loopback `POST /api/v1/notifications`, a row written into the store) names
/// no live helper's key, so its view is never served in the daemon's origin.
pub const RAISED_BY_HOST_EXTRAS_KEY: &str = "raised_by_host";

/// The HMAC of a handoff's helper attestation ([`RAISED_BY_HOST_EXTRAS_KEY`]).
type HostMac = hmac::Hmac<sha2::Sha256>;

fn host_attestation_mac(key: &[u8], org: &str, session: &str, view_url: &str) -> HostMac {
    use hmac::Mac as _;
    // Any key length is valid for HMAC (RFC 2104 §3), so this cannot fail.
    let mut mac = <HostMac as hmac::Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(b"ah-handoff-view-host-v1\0");
    // Length-prefixed, so no field's bytes can be moved into another.
    for field in [org, session, view_url] {
        mac.update(&(field.len() as u64).to_be_bytes());
        mac.update(field.as_bytes());
    }
    mac
}

/// The attestation (lowercase hex) a helper holding `key` writes for the
/// handoff of `session` in `org` whose view is `view_url`.
pub fn host_attestation(key: &[u8], org: &str, session: &str, view_url: &str) -> String {
    use hmac::Mac as _;
    hex::encode(host_attestation_mac(key, org, session, view_url).finalize().into_bytes())
}

/// Whether `mac_hex` is the attestation of `key` for `(org, session,
/// view_url)`, compared in constant time.
pub fn host_attestation_matches(
    key: &[u8],
    org: &str,
    session: &str,
    view_url: &str,
    mac_hex: &str,
) -> bool {
    use hmac::Mac as _;
    let Ok(expected) = hex::decode(mac_hex) else {
        return false;
    };
    host_attestation_mac(key, org, session, view_url)
        .verify_slice(&expected)
        .is_ok()
}

/// The kinds a browser handoff is published as.
pub const HANDOFF_KINDS: [NotificationKind; 4] = [
    NotificationKind::AutomationTwoFactor,
    NotificationKind::AutomationCaptcha,
    NotificationKind::AutomationLoginExpired,
    NotificationKind::AutomationAttention,
];

/// The recipient of every browser handoff of organization `org_id`.
pub fn handoff_recipient(org_id: &str) -> NotificationRecipient {
    NotificationRecipient::Role {
        org_id: org_id.to_string(),
        role: HANDOFF_RECIPIENT_ROLE.to_string(),
    }
}

/// Why listing a session's handoffs failed.
#[derive(Debug, thiserror::Error)]
pub enum SessionHandoffError {
    #[error(transparent)]
    Router(#[from] RouterError),
}

impl From<StoreError> for SessionHandoffError {
    fn from(error: StoreError) -> Self {
        Self::Router(RouterError::Store(error))
    }
}

/// A remote view's loopback endpoint: the port its server listens on and
/// its 256-bit token (64 hex characters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteViewEndpoint {
    pub port: u16,
    pub token: String,
}

/// The endpoint of `url` when it is a remote view's URL as the Electron host
/// serves one: `http://127.0.0.1:<port>/handoff/<64 hex>[/]`
/// (`electron-app/src/main/browser-automation/remote-view.ts`), with no
/// credentials, query or fragment. The daemon's authenticated proxy of the
/// view (`/api/v1/notifications/{id}/remote-view`) forwards only to such an
/// endpoint, so a row whose URL names another host or path is never fetched.
pub fn remote_view_endpoint(url: &str) -> Option<RemoteViewEndpoint> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "http"
        || parsed.host_str() != Some("127.0.0.1")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let port = parsed.port()?;
    let rest = parsed.path().strip_prefix("/handoff/")?;
    let token = rest.strip_suffix('/').unwrap_or(rest);
    (token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())).then(|| {
        RemoteViewEndpoint {
            port,
            token: token.to_ascii_lowercase(),
        }
    })
}

/// Whether `url` is a remote view's URL ([`remote_view_endpoint`]).
pub fn is_remote_view_url(url: &str) -> bool {
    remote_view_endpoint(url).is_some()
}

/// How many of the `operator` role's newest notifications a listing of one
/// session's handoffs reads at most. The store applies its row limit before
/// the kind filter, and the raising session is a `payload.extras` key it
/// cannot filter on, so the listing reads this many rows and filters them
/// here; a session's own handoffs are found as long as fewer than this many
/// newer notifications of the role precede them.
pub const MAX_LIST_SCAN_ROWS: u32 = 2_000;

/// The measurements of the handoffs `session_id` raised through the daemon,
/// newest first, at most `limit` of them: what `ah browser handoffs list`
/// prints inside a session. Other sessions' handoffs (and the role's other
/// notifications) never use up the `limit`.
pub async fn list_session_handoffs(
    store: &NotificationStore,
    org_id: &str,
    session_id: &str,
    since: Option<DateTime<Utc>>,
    limit: u32,
) -> Result<Vec<Value>, SessionHandoffError> {
    let filters = ListNotificationsFilters {
        since,
        until: None,
        state: None,
        kind: Some(NotificationKindMatcher::AnyOf(HANDOFF_KINDS.to_vec())),
        limit: Some(MAX_LIST_SCAN_ROWS.max(limit)),
    };
    let rows = store.list_notifications(org_id, &handoff_recipient(org_id), &filters).await?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            row.payload.extras.get(RAISED_BY_SESSION_EXTRAS_KEY).and_then(Value::as_str)
                == Some(session_id)
        })
        .filter_map(|row| row.payload.extras.get(HANDOFF_EXTRAS_KEY).cloned())
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .collect())
}

/// The open handoffs raised for `session_id` (newest first): a browser run
/// the daemon stopped when the session's connection closed leaves its open
/// request behind, and the daemon withdraws it.
pub async fn open_session_handoffs(
    store: &NotificationStore,
    org_id: &str,
    session_id: &str,
) -> Result<Vec<crate::model::Notification>, SessionHandoffError> {
    let filters = ListNotificationsFilters {
        since: None,
        until: None,
        state: None,
        kind: Some(NotificationKindMatcher::AnyOf(HANDOFF_KINDS.to_vec())),
        limit: Some(MAX_LIST_SCAN_ROWS),
    };
    let rows = store.list_notifications(org_id, &handoff_recipient(org_id), &filters).await?;
    Ok(rows
        .into_iter()
        .filter(|row| !row.state.is_terminal())
        .filter(|row| {
            row.payload.extras.get(RAISED_BY_SESSION_EXTRAS_KEY).and_then(Value::as_str)
                == Some(session_id)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_attestation_binds_its_key_organization_session_and_view() {
        let key = [7u8; 32];
        let view = "http://127.0.0.1:4000/handoff/abc";
        let mac = host_attestation(&key, "org", "s", view);
        assert!(host_attestation_matches(&key, "org", "s", view, &mac));
        assert!(!host_attestation_matches(
            &[8u8; 32], "org", "s", view, &mac
        ));
        assert!(!host_attestation_matches(&key, "other", "s", view, &mac));
        assert!(!host_attestation_matches(&key, "org", "t", view, &mac));
        assert!(!host_attestation_matches(
            &key,
            "org",
            "s",
            "http://127.0.0.1:4001/handoff/abc",
            &mac
        ));
        assert!(!host_attestation_matches(&key, "org", "s", view, "not hex"));
        // Bytes cannot be moved across the field boundaries.
        assert_ne!(
            host_attestation(&key, "or", "gs", view),
            host_attestation(&key, "org", "s", view)
        );
    }

    const VIEW: &str = "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";

    #[test]
    fn only_a_remote_views_url_is_accepted() {
        assert_eq!(
            remote_view_endpoint(VIEW),
            Some(RemoteViewEndpoint {
                port: 45678,
                token: "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899"
                    .to_string(),
            })
        );
        assert!(is_remote_view_url(&format!("{VIEW}/")));
        for refused in [
            "https://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://localhost:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://127.0.0.1/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://127.0.0.1:45678/handoff/short",
            "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899/ws",
            "http://127.0.0.1:45678/other/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://u:p@127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899?x=1",
            "http://evil.example/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "not a url",
        ] {
            assert!(!is_remote_view_url(refused), "{refused}");
        }
    }
}
