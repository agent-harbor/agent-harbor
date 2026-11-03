// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side binding for the OAuth `state` parameter of the chat /
//! forge installation flows (GitHub App install, Slack workspace
//! install, GitLab OAuth install, Linear OAuth install).
//!
//! # Why the `state` parameter must be bound server-side
//!
//! The install callbacks (`/chat/<network>/install-callback`) are
//! reached by a browser redirect from the third-party provider, so
//! every value they receive is attacker-controllable.  The tenant the
//! resulting `chat_org_installs` row is attached to — and therefore the
//! tenant DEK that encrypts the stored credential — must NOT be derived
//! from the request.  It is decided at *issue* time, when the caller is
//! authenticated, and recovered at *callback* time from a server-side
//! record.
//!
//! Concretely this store gives the callback three properties that a
//! self-describing `state` string cannot:
//!
//! 1. **Proof of issuance.**  [`InstallStateStore::consume`] fails for
//!    any `state` value this process did not mint.  A state value is
//!    128 bits of CSPRNG output ([`fresh_jti`]) and is never derived
//!    from request input, so it cannot be guessed or synthesized.
//! 2. **Tenant binding.**  The authorized `org_id` is captured in the
//!    record at issue time and returned by `consume`.  Callers take the
//!    tenant from [`PendingInstall::org_id`] and never from the query
//!    string, so a callback cannot redirect a write into another
//!    tenant.
//! 3. **Single use + expiry.**  `consume` removes the record under the
//!    same lock that reads it, so exactly one caller can ever observe a
//!    given state, and a record older than the store's TTL is rejected
//!    rather than honoured.
//!
//! # Why not a signed (HMAC/JWT) `state`
//!
//! [`ah_bot_manager::StartTokenSigner`] could sign `{org_id, exp, jti}`
//! into the `state` parameter, with `start_token_uses` supplying the
//! single-use bit.  That was rejected here because:
//!
//! - Its headline advantage (any replica can verify a state another
//!   replica issued) does not exist in this deployment: the signer's
//!   key is generated per process in `DefaultServerDependencies`, so a
//!   signed state is exactly as process-local as this store.
//! - A signed state is readable by the third-party provider, which
//!   would disclose the tenant UUID to GitHub / Slack / GitLab /
//!   Linear.  An opaque handle discloses nothing.
//! - GitLab's flow has to retain an OAuth `client_secret` across the
//!   redirect, which must never be handed to the browser.  It needs a
//!   server-side record regardless, so one mechanism for all four
//!   networks is simpler to audit than two.
//!
//! # Deployment caveat
//!
//! Records live in this process's memory, so an install started on one
//! replica must land its callback on the same replica, and a restart
//! invalidates in-flight installs (the user re-runs the install).  This
//! matches the pre-existing GitLab / Linear behaviour and the
//! process-local start-token signing key.  Making in-flight install
//! state survive a restart or span replicas requires a shared store for
//! both this and the start-token key, and is deliberately out of scope
//! for a security fix.

use crate::error::ServerError;
use ah_bot_manager::fresh_jti;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Default lifetime of an in-flight install state.
///
/// The callback normally lands within seconds, but the user has to
/// complete the provider's consent screen in between (picking an
/// organization and repositories on GitHub can take a while), so the
/// window is generous.  Matches the TTL the GitLab and Linear install
/// stores used before they were consolidated here.
pub const DEFAULT_INSTALL_STATE_TTL: Duration = Duration::from_secs(60 * 60);

/// A pending install recovered by [`InstallStateStore::consume`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingInstall<P> {
    /// Tenant the install was authorized for at issue time.  This is
    /// the ONLY trustworthy source of the tenant in a callback handler.
    pub org_id: String,
    /// Identity of the principal that started the install, for audit.
    /// Today this is the authenticated tenant the caller acted as (the
    /// REST surface authenticates at org granularity); it is kept as a
    /// separate field so a finer-grained principal can be recorded
    /// without changing the tenant-binding semantics of `org_id`.
    pub requested_by: String,
    /// Network-specific data the callback needs and that must not be
    /// exposed to the browser or the provider (e.g. GitLab's OAuth
    /// client credentials).  `()` for networks that need nothing.
    pub payload: P,
}

/// Process-local store of pending OAuth install states.
///
/// Cloning shares the underlying map, so [`AppState`](crate::state::AppState)
/// can hold one by value.
#[derive(Debug, Clone)]
pub struct InstallStateStore<P> {
    inner: Arc<Mutex<HashMap<String, Entry<P>>>>,
    ttl: Duration,
}

#[derive(Debug, Clone)]
struct Entry<P> {
    pending: PendingInstall<P>,
    created_at: Instant,
}

impl<P> Default for InstallStateStore<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> InstallStateStore<P> {
    /// Construct an empty store with [`DEFAULT_INSTALL_STATE_TTL`].
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_INSTALL_STATE_TTL)
    }

    /// Construct an empty store with an explicit TTL.  Tests use a
    /// short TTL to exercise expiry without sleeping for an hour.
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    /// Lifetime after which a record is rejected by [`Self::consume`].
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Mint an opaque `state` value bound to `org_id` and return it.
    ///
    /// The returned value is safe to place in a redirect URL: it is
    /// unguessable and carries no information about the tenant.  The
    /// caller MUST have authorized the principal for `org_id` before
    /// calling this (see `handlers::chat_install_access::require_org_access`).
    pub fn issue(&self, org_id: &str, requested_by: &str, payload: P) -> String {
        let state = fresh_jti();
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Opportunistic GC so an abandoned install (user closed the
        // provider's consent screen) cannot accumulate without bound.
        map.retain(|_, entry| now.duration_since(entry.created_at) < self.ttl);
        map.insert(
            state.clone(),
            Entry {
                pending: PendingInstall {
                    org_id: org_id.to_string(),
                    requested_by: requested_by.to_string(),
                    payload,
                },
                created_at: now,
            },
        );
        state
    }

    /// Atomically look up and remove the record for `state`.
    ///
    /// Returns `Err(ServerError::BadRequest)` when this process never
    /// issued `state`, when it was already consumed, or when it is
    /// older than the TTL — the three cases a callback must refuse.
    /// They share one message so a caller cannot use the response to
    /// distinguish "never existed" from "expired".
    pub fn consume(&self, state: &str) -> Result<PendingInstall<P>, ServerError> {
        let mut map = self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Remove first: an expired record must not survive the lookup
        // that rejected it, otherwise a caller could retry until a
        // concurrent `issue` happened to GC it.
        let entry = map.remove(state).ok_or_else(unissued_state)?;
        if Instant::now().duration_since(entry.created_at) >= self.ttl {
            return Err(unissued_state());
        }
        Ok(entry.pending)
    }

    /// Number of records currently held.  Test-facing observability.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).len()
    }

    /// Whether the store holds no records.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The single rejection used for unknown, replayed, and expired states.
fn unissued_state() -> ServerError {
    ServerError::BadRequest(
        "OAuth install state was not issued by this server, or has expired or already been used"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn issued_state_round_trips_with_its_tenant() {
        let store: InstallStateStore<()> = InstallStateStore::new();
        let state = store.issue("org-a", "principal-a", ());
        let pending = store.consume(&state).expect("issued state consumes");
        assert_eq!(pending.org_id, "org-a");
        assert_eq!(pending.requested_by, "principal-a");
        assert!(store.is_empty(), "consume must remove the record");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unissued_state_is_rejected() {
        let store: InstallStateStore<()> = InstallStateStore::new();
        // A value shaped exactly like a real state, but minted by
        // someone other than this store.
        let forged = fresh_jti();
        assert!(matches!(
            store.consume(&forged),
            Err(ServerError::BadRequest(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn state_is_single_use() {
        let store: InstallStateStore<()> = InstallStateStore::new();
        let state = store.issue("org-a", "principal-a", ());
        assert!(store.consume(&state).is_ok());
        assert!(matches!(
            store.consume(&state),
            Err(ServerError::BadRequest(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn expired_state_is_rejected_and_dropped() {
        let store: InstallStateStore<()> = InstallStateStore::with_ttl(Duration::from_millis(0));
        let state = store.issue("org-a", "principal-a", ());
        assert!(matches!(
            store.consume(&state),
            Err(ServerError::BadRequest(_))
        ));
        assert!(store.is_empty(), "an expired record must not survive");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn states_for_different_tenants_do_not_alias() {
        let store: InstallStateStore<()> = InstallStateStore::new();
        let a = store.issue("org-a", "principal-a", ());
        let b = store.issue("org-b", "principal-b", ());
        assert_ne!(a, b, "each issue mints a distinct state");
        assert_eq!(store.consume(&b).unwrap().org_id, "org-b");
        assert_eq!(store.consume(&a).unwrap().org_id, "org-a");
    }
}
