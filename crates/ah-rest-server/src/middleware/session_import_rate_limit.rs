// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-credential request limits of the two session-import routes
//! (`specs/Fleet-Session-Archive.md` §3, "Request limits of the import
//! routes"; decided by agent-upgrades on 2026-12-03, the operator may
//! overrule):
//!
//! | Route                                | Limit per credential   |
//! | ------------------------------------ | ---------------------- |
//! | `POST /api/v1/sessions/import/held`  | 12 requests a minute   |
//! | `POST /api/v1/sessions/import`       | 120 requests a minute  |
//!
//! A request over its limit is answered `429` with `Retry-After` (whole
//! seconds until a slot frees) before its body is read or the database is
//! touched. The hub is CPU-bound, so a host that loops must not be able to
//! cost it more; the server-wide limiter ([`super::rate_limit`]) counts only
//! requests carrying `X-Forwarded-For`, so it does not see a fleet host that
//! calls the hub directly. The recording `append` and `finalize` routes are
//! not limited: the decision covers only these two routes, and an append's
//! cost is its frames and one small row (§3 "Limits on the server").
//!
//! # The credential a request is counted under ([`credential_key`])
//!
//! * A recording-upload token (`Authorization: AhRecordingToken`, the
//!   `session_import` scope or any other): `token:<org_id>:<executor_id>`,
//!   the executor the token was issued to, in its organization. A host that
//!   asks its enrollment daemon for a new token stays in the same bucket.
//! * Any other credential (an API key, a user's JWT, a WebUI session, an SDK
//!   token, or none on a server with no authentication):
//!   `tenant:<org_id>`, one bucket per tenant. On a single-user server, the
//!   only kind that accepts these, every such credential acts for the one
//!   deployment owner; the user they name may be the cooperative `X-User-Id`
//!   header, and the `device_id` in the body is the caller's choice, so
//!   nothing narrower than the tenant is something a caller cannot change.
//!   Switching `device_id` or `X-User-Id` therefore never yields a new
//!   bucket. A multi-tenant server refuses these credentials on both routes
//!   (`403`, after this check).
//!
//! The counting is [`SlidingWindowLimiter`], in process, so it is the same on
//! SQLite and PostgreSQL deployments, and bounded to
//! [`SESSION_IMPORT_RATE_LIMIT_MAX_KEYS`] keys. Each route counts in its own
//! buckets, so a host's lookups never use up its registrations.

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::TenantContext;
use axum::{
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::rate_limit::SlidingWindowLimiter;
use crate::config::SessionImportRateLimitConfig;
use crate::error::ServerError;
use crate::recording_upload_auth::RecordingUploadAuthorization;

/// The most credentials (keys, over both routes) the limiter keeps. A key
/// holds at most its route's limit of request times (120 at the default), so
/// the limiter stays within about 8 MiB.
pub const SESSION_IMPORT_RATE_LIMIT_MAX_KEYS: usize = 4096;

/// One of the two limited routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionImportRoute {
    /// `POST /api/v1/sessions/import/held`.
    Held,
    /// `POST /api/v1/sessions/import`.
    Register,
}

impl SessionImportRoute {
    /// The prefix of the route's buckets, and its name in the refusal.
    fn name(self) -> &'static str {
        match self {
            Self::Held => "held-lookup",
            Self::Register => "registration",
        }
    }
}

/// The per-credential counting of both routes, shared by their layers.
#[derive(Debug)]
pub struct SessionImportRateLimiter {
    config: SessionImportRateLimitConfig,
    windows: SlidingWindowLimiter,
}

impl SessionImportRateLimiter {
    /// A limiter with `config`'s limits and window.
    pub fn new(config: SessionImportRateLimitConfig) -> Self {
        Self {
            windows: SlidingWindowLimiter::new(config.window, SESSION_IMPORT_RATE_LIMIT_MAX_KEYS),
            config,
        }
    }

    /// The requests per window one credential may make on `route`.
    pub fn limit(&self, route: SessionImportRoute) -> u32 {
        match route {
            SessionImportRoute::Held => self.config.held_per_window,
            SessionImportRoute::Register => self.config.register_per_window,
        }
    }

    /// Admit a request of `credential` (a [`credential_key`]) on `route`, or
    /// refuse it with the wait until a slot of its window frees.
    pub fn check(&self, route: SessionImportRoute, credential: &str) -> Result<(), Duration> {
        let key = format!("{}:{credential}", route.name());
        self.windows.check(&key, self.limit(route))
    }

    /// How many buckets the limiter holds (both routes).
    pub fn key_count(&self) -> usize {
        self.windows.key_count()
    }
}

/// The layer state of one limited route.
#[derive(Debug, Clone)]
pub struct SessionImportRouteLimit {
    pub limiter: Arc<SessionImportRateLimiter>,
    pub route: SessionImportRoute,
}

/// The bucket a request to an import route is counted in (module
/// documentation). Read from the extensions the tenant middleware set, so it
/// runs after authentication and never reads the body.
pub fn credential_key(request: &Request) -> String {
    if let Some(RecordingUploadAuthorization(claims)) =
        request.extensions().get::<RecordingUploadAuthorization>()
    {
        return format!("token:{}:{}", claims.org_id, claims.executor_id);
    }
    match request.extensions().get::<TenantContext>() {
        Some(tenant) => format!("tenant:{}", tenant.org_id()),
        // The tenant middleware sets a context on every request it admits;
        // without one, every such request shares one bucket.
        None => "tenant:-".to_string(),
    }
}

/// `Retry-After` in whole seconds: rounded up, and at least one, so a client
/// that waits exactly that long finds the slot free.
fn retry_after_secs(wait: Duration) -> u64 {
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    secs.max(1)
}

/// The route layer: count the request under its credential and answer `429`
/// with `Retry-After` when the credential is over the route's limit, before
/// the handler reads the body or the database.
pub async fn session_import_rate_limit(
    State(limit): State<SessionImportRouteLimit>,
    request: Request,
    next: Next,
) -> Response {
    let credential = credential_key(&request);
    match limit.limiter.check(limit.route, &credential) {
        Ok(()) => next.run(request).await,
        Err(wait) => {
            let secs = retry_after_secs(wait);
            let per = limit.limiter.config.window.as_secs();
            let allowed = limit.limiter.limit(limit.route);
            tracing::info!(
                event = "session_import_rate_limited",
                route = limit.route.name(),
                credential = %credential,
                limit = allowed,
                window_secs = per,
                retry_after_secs = secs,
                "refused an import request over its credential's limit"
            );
            let mut response = ServerError::TooManyRequests(format!(
                "the {} limit is {allowed} requests per {per} s per credential; retry after {secs} s",
                limit.route.name()
            ))
            .into_response();
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_decided_limits() {
        let config = SessionImportRateLimitConfig::default();
        assert_eq!(config.held_per_window, 12);
        assert_eq!(config.register_per_window, 120);
        assert_eq!(config.window, Duration::from_secs(60));
        let limiter = SessionImportRateLimiter::new(config);
        assert_eq!(limiter.limit(SessionImportRoute::Held), 12);
        assert_eq!(limiter.limit(SessionImportRoute::Register), 120);
    }

    #[test]
    fn the_routes_count_in_separate_buckets() {
        let limiter = SessionImportRateLimiter::new(SessionImportRateLimitConfig {
            held_per_window: 1,
            register_per_window: 1,
            window: Duration::from_secs(60),
        });
        assert_eq!(limiter.check(SessionImportRoute::Held, "token:o:x"), Ok(()));
        assert!(limiter.check(SessionImportRoute::Held, "token:o:x").is_err());
        assert_eq!(
            limiter.check(SessionImportRoute::Register, "token:o:x"),
            Ok(())
        );
        assert_eq!(limiter.key_count(), 2);
    }

    #[test]
    fn retry_after_rounds_up_to_whole_seconds() {
        assert_eq!(retry_after_secs(Duration::ZERO), 1);
        assert_eq!(retry_after_secs(Duration::from_millis(10)), 1);
        assert_eq!(retry_after_secs(Duration::from_secs(30)), 30);
        assert_eq!(retry_after_secs(Duration::from_millis(30_001)), 31);
    }
}
