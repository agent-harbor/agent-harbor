// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-host request limits of the two session-import routes
//! (`specs/Fleet-Session-Archive.md` §3, "Request limits of the import
//! routes"; decided by agent-upgrades on 2026-12-03 and 2026-12-04, the
//! operator may overrule):
//!
//! | Route                                | Per device or token | Unknown device | Backstop per tenant |
//! | ------------------------------------ | ------------------- | -------------- | ------------------- |
//! | `POST /api/v1/sessions/import/held`  | 12 a minute         | 60 a minute    | 60 a minute         |
//! | `POST /api/v1/sessions/import`       | 120 a minute        | 600 a minute   | 600 a minute        |
//!
//! The hub's chat-history ingestion route, `POST /api/v1/chat-history/import`
//! (HSS6), is limited the same way, per device or token, in buckets of its
//! own, at the registration route's numbers: 120 a minute per device or
//! token, 600 for the unknown device and the backstop
//! (`specs/Hub-Synced-Session-Search.md` § "The ingestion route", "The
//! request limit"). One request is one bundle of up to 80 MiB, as one
//! registration is one session.
//!
//! A request over a limit is answered `429` with `Retry-After` (whole seconds
//! until a slot frees) before its body is read or the database is touched.
//! The hub is CPU-bound, so a host that loops must not be able to cost it
//! more; the server-wide limiter ([`super::rate_limit`]) counts only requests
//! carrying `X-Forwarded-For`, so it does not see a fleet host that calls the
//! hub directly. The recording `append` and `finalize` routes are not
//! limited: the decision covers only these two routes, and an append's cost
//! is its frames and one small row (§3 "Limits on the server").
//!
//! # The buckets a request counts in ([`request_buckets`])
//!
//! Each route has buckets of its own, so a host's lookups never use up its
//! registrations.
//!
//! * A recording-upload token (`Authorization: AhRecordingToken`):
//!   `token:<org_id>:<executor_id>`, the executor the token was issued to, in
//!   its organization, at the per-device limit. A new token of the same
//!   executor is the same bucket. Tokens are not counted in the backstop: an
//!   executor is a host the server enrolled, which the caller cannot choose,
//!   and counting them there would make the backstop a fleet-wide limit again
//!   once the hosts import with their enrollments' tokens.
//! * Any other credential (an API key, a user's JWT, a WebUI session, an SDK
//!   token, or none on a server with no authentication), an owner credential,
//!   which only a single-user server accepts on these routes: the device its
//!   `X-AH-Device-Id` header names ([`SESSION_IMPORT_DEVICE_ID_HEADER`]),
//!   `device:<org_id>:<device_id>`, at the per-device limit, and the tenant's
//!   backstop, `backstop:<org_id>`. Without the header, the tenant's unknown
//!   device, `device:<org_id>:-`, at the backstop's size (600 registrations
//!   and 60 held lookups a minute), and the backstop: the hosts on an `ah`
//!   that sends no header and does not wait out a `429` share it while the
//!   fleet upgrades, so they must not be held to one device's limit. A header
//!   that is not a device id is refused with `400` before any bucket counts
//!   it ([`device_bucket`]). The fleet hosts import with one shared owner
//!   key, so a tenant bucket would have been one limit for the whole fleet.
//!   The header is trusted: it protects the hub from one host's buggy loop,
//!   not from a hostile host, which the backstop still bounds; a single-user
//!   server's hosts are the operator's own.
//!
//! A multi-tenant server refuses an owner credential with `403` first, before
//! the device header is read and before any bucket counts the request
//! ([`request_caller`]), so a caller without the right learns nothing about
//! the header's validation; the answer is the handlers' own
//! ([`crate::handlers::session_import::multi_tenant_owner_credential_refusal`]).
//!
//! A request is admitted only when all its buckets admit it, and is then
//! counted in all of them; a refused one is counted in none
//! ([`SlidingWindowLimiter::check_all_at`]). The counting is in process, so it
//! is the same on SQLite and PostgreSQL deployments, and bounded to
//! [`SESSION_IMPORT_RATE_LIMIT_MAX_KEYS`] keys, backstops included.

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::TenantContext;
use ah_rest_api_contract::SESSION_IMPORT_DEVICE_ID_HEADER;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::rate_limit::SlidingWindowLimiter;
use crate::config::{DeploymentMode, SessionImportRateLimitConfig};
use crate::error::ServerError;
use crate::handlers::session_import::multi_tenant_owner_credential_refusal;
use crate::recording_upload_auth::RecordingUploadAuthorization;

/// The most buckets (over both routes, backstops included) the limiter
/// keeps. A per-device bucket holds at most 120 request times and a
/// single-user server has one backstop per route, so the limiter stays
/// within about 8 MiB.
pub const SESSION_IMPORT_RATE_LIMIT_MAX_KEYS: usize = 4096;

/// The device part of the bucket of a request without the device header.
const UNKNOWN_DEVICE: &str = "-";

/// One of the limited routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionImportRoute {
    /// `POST /api/v1/sessions/import/held`.
    Held,
    /// `POST /api/v1/sessions/import`.
    Register,
    /// `POST /api/v1/chat-history/import` (HSS6), at the registration
    /// route's limits, in buckets of its own.
    ChatImport,
}

impl SessionImportRoute {
    /// The prefix of the route's buckets, and its name in the refusal.
    fn name(self) -> &'static str {
        match self {
            Self::Held => "held-lookup",
            Self::Register => "registration",
            Self::ChatImport => "chat-import",
        }
    }
}

/// Who a request is counted for (module documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportCaller {
    /// A recording-upload token's executor, in its organization: its own
    /// bucket only.
    Token { org_id: String, executor_id: String },
    /// Any other credential: the named device (or the unknown device, `None`)
    /// in the tenant, and the tenant's backstop.
    Device {
        org_id: String,
        device_id: Option<String>,
    },
}

/// The per-host counting of both routes, shared by their layers.
#[derive(Debug)]
pub struct SessionImportRateLimiter {
    config: SessionImportRateLimitConfig,
    windows: SlidingWindowLimiter,
}

impl SessionImportRateLimiter {
    /// A limiter with `config`'s limits, window and clock.
    pub fn new(config: SessionImportRateLimitConfig) -> Self {
        Self {
            windows: SlidingWindowLimiter::new(config.window, SESSION_IMPORT_RATE_LIMIT_MAX_KEYS),
            config,
        }
    }

    /// The requests per window one device or token may make on `route`.
    pub fn limit(&self, route: SessionImportRoute) -> u32 {
        match route {
            SessionImportRoute::Held => self.config.held_per_window,
            SessionImportRoute::Register | SessionImportRoute::ChatImport => {
                self.config.register_per_window
            }
        }
    }

    /// The requests per window all of a tenant's devices may make together
    /// on `route`.
    pub fn backstop(&self, route: SessionImportRoute) -> u32 {
        match route {
            SessionImportRoute::Held => self.config.held_backstop_per_window,
            SessionImportRoute::Register | SessionImportRoute::ChatImport => {
                self.config.register_backstop_per_window
            }
        }
    }

    /// The requests per window a tenant's unknown device (every owner
    /// credential request without the device header) may make on `route`:
    /// the backstop's size, so the hosts on an older `ah` together are held
    /// only to what all devices together are (module documentation).
    pub fn unknown_device_limit(&self, route: SessionImportRoute) -> u32 {
        self.backstop(route)
    }

    /// The limit of the bucket `caller` itself counts in on `route` (its
    /// token's, its device's or the unknown device's), backstop aside.
    pub fn caller_limit(&self, route: SessionImportRoute, caller: &ImportCaller) -> u32 {
        match caller {
            ImportCaller::Device {
                device_id: None, ..
            } => self.unknown_device_limit(route),
            ImportCaller::Token { .. } | ImportCaller::Device { .. } => self.limit(route),
        }
    }

    /// The buckets (key and limit) a request of `caller` on `route` counts
    /// in.
    pub fn request_buckets(
        &self,
        route: SessionImportRoute,
        caller: &ImportCaller,
    ) -> Vec<(String, u32)> {
        let prefix = route.name();
        match caller {
            ImportCaller::Token {
                org_id,
                executor_id,
            } => vec![(
                format!("{prefix}:token:{org_id}:{executor_id}"),
                self.limit(route),
            )],
            ImportCaller::Device { org_id, device_id } => {
                let device = device_id.as_deref().unwrap_or(UNKNOWN_DEVICE);
                vec![
                    (
                        format!("{prefix}:device:{org_id}:{device}"),
                        self.caller_limit(route, caller),
                    ),
                    (format!("{prefix}:backstop:{org_id}"), self.backstop(route)),
                ]
            }
        }
    }

    /// Admit a request of `caller` on `route` at the configured clock's
    /// time, or refuse it with the wait until all its buckets have a slot.
    pub fn check(&self, route: SessionImportRoute, caller: &ImportCaller) -> Result<(), Duration> {
        let buckets = self.request_buckets(route, caller);
        let buckets: Vec<(&str, u32)> =
            buckets.iter().map(|(key, limit)| (key.as_str(), *limit)).collect();
        self.windows.check_all_at(&buckets, self.config.clock.now())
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
    /// The server's deployment mode: a multi-tenant server refuses owner
    /// credentials before counting them ([`request_caller`]).
    pub deployment_mode: DeploymentMode,
}

/// The device a request names in [`SESSION_IMPORT_DEVICE_ID_HEADER`]:
/// `Ok(None)` without the header, `Ok(Some(id))` for a device id (64
/// lowercase hex digits, as the body's `device_id` must be;
/// [`ah_device_id::DeviceId::parse`]), and `Err` for a header that is present
/// and not a device id (empty, not text, another length or character), which
/// the layer refuses with `400`.
pub fn device_bucket(headers: &HeaderMap) -> Result<Option<String>, ServerError> {
    let Some(value) = headers.get(SESSION_IMPORT_DEVICE_ID_HEADER) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(|text| ah_device_id::DeviceId::parse(text).ok())
        .map(|device| Some(device.as_str().to_string()))
        .ok_or_else(|| {
            ServerError::BadRequest(
                "the X-AH-Device-Id header must name the calling machine's device id \
                 (64 lowercase hexadecimal digits), or be left out"
                    .to_string(),
            )
        })
}

/// Who `request` is counted for (module documentation). Read from the
/// extensions the tenant middleware set and the device header, so it runs
/// after authentication and never reads the body. On a multi-tenant server
/// (`deployment_mode`) an owner credential is refused with the handlers'
/// `403` before its device header is read, so it is counted nowhere.
pub fn request_caller(
    request: &Request,
    deployment_mode: DeploymentMode,
) -> Result<ImportCaller, ServerError> {
    if let Some(RecordingUploadAuthorization(claims)) =
        request.extensions().get::<RecordingUploadAuthorization>()
    {
        return Ok(ImportCaller::Token {
            org_id: claims.org_id.clone(),
            executor_id: claims.executor_id.clone(),
        });
    }
    if deployment_mode == DeploymentMode::MultiTenant {
        return Err(multi_tenant_owner_credential_refusal());
    }
    let org_id = match request.extensions().get::<TenantContext>() {
        Some(tenant) => tenant.org_id().as_str().to_string(),
        // The tenant middleware sets a context on every request it admits;
        // without one, every such request shares one tenant.
        None => "-".to_string(),
    };
    Ok(ImportCaller::Device {
        org_id,
        device_id: device_bucket(request.headers())?,
    })
}

/// `Retry-After` in whole seconds: rounded up, and at least one, so a client
/// that waits exactly that long finds the slot free.
fn retry_after_secs(wait: Duration) -> u64 {
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    secs.max(1)
}

/// The route layer: count the request in its buckets and answer `429` with
/// `Retry-After` when one is over its limit (or `403` for an owner credential
/// on a multi-tenant server, then `400` for a malformed device header, both
/// counted nowhere), before the handler reads the body or the database.
pub async fn session_import_rate_limit(
    State(limit): State<SessionImportRouteLimit>,
    request: Request,
    next: Next,
) -> Response {
    let caller = match request_caller(&request, limit.deployment_mode) {
        Ok(caller) => caller,
        Err(error) => return error.into_response(),
    };
    let Err(wait) = limit.limiter.check(limit.route, &caller) else {
        return next.run(request).await;
    };
    let limiter = &limit.limiter;
    let route = limit.route;
    let secs = retry_after_secs(wait);
    let per = limiter.config.window.as_secs();
    let allowed = limiter.caller_limit(route, &caller);
    let (whose, buckets) = match &caller {
        ImportCaller::Token { .. } => ("token".to_string(), String::new()),
        ImportCaller::Device { device_id, .. } => (
            match device_id {
                Some(_) => "device".to_string(),
                None => "device (none named: the unknown device)".to_string(),
            },
            format!(", and {} for all devices together", limiter.backstop(route)),
        ),
    };
    tracing::info!(
        event = "session_import_rate_limited",
        route = route.name(),
        buckets = ?limiter.request_buckets(route, &caller),
        window_secs = per,
        retry_after_secs = secs,
        "refused an import request over a limit"
    );
    let mut response = ServerError::TooManyRequests(format!(
        "the {} limit is {allowed} requests per {per} s per {whose}{buckets}; retry after {secs} s",
        route.name()
    ))
    .into_response();
    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::middleware::rate_limit::LimiterClock;

    fn device(id: Option<&str>) -> ImportCaller {
        ImportCaller::Device {
            org_id: "o".to_string(),
            device_id: id.map(str::to_string),
        }
    }

    #[test]
    fn the_defaults_are_the_decided_limits() {
        let config = SessionImportRateLimitConfig::default();
        assert_eq!(config.held_per_window, 12);
        assert_eq!(config.register_per_window, 120);
        assert_eq!(config.held_backstop_per_window, 60);
        assert_eq!(config.register_backstop_per_window, 600);
        assert_eq!(config.window, Duration::from_secs(60));
        assert_eq!(config.clock, LimiterClock::system());
        let limiter = SessionImportRateLimiter::new(config);
        assert_eq!(limiter.limit(SessionImportRoute::Held), 12);
        assert_eq!(limiter.limit(SessionImportRoute::Register), 120);
        assert_eq!(limiter.backstop(SessionImportRoute::Held), 60);
        assert_eq!(limiter.backstop(SessionImportRoute::Register), 600);
    }

    #[test]
    fn the_routes_count_in_separate_buckets() {
        let limiter = SessionImportRateLimiter::new(SessionImportRateLimitConfig {
            held_per_window: 1,
            register_per_window: 1,
            ..SessionImportRateLimitConfig::default()
        });
        let token = ImportCaller::Token {
            org_id: "o".to_string(),
            executor_id: "x".to_string(),
        };
        assert_eq!(limiter.check(SessionImportRoute::Held, &token), Ok(()));
        assert!(limiter.check(SessionImportRoute::Held, &token).is_err());
        assert_eq!(limiter.check(SessionImportRoute::Register, &token), Ok(()));
        assert_eq!(limiter.key_count(), 2, "a token has no backstop bucket");
        assert_eq!(
            limiter.check(SessionImportRoute::Register, &device(None)),
            Ok(())
        );
        assert_eq!(limiter.key_count(), 4, "a device and its backstop");
        // HSS6: the chat import's buckets are its own, at the registration
        // limits: the token's spent registration does not limit it.
        assert_eq!(
            limiter.check(SessionImportRoute::ChatImport, &token),
            Ok(())
        );
        assert!(limiter.check(SessionImportRoute::ChatImport, &token).is_err());
        assert_eq!(limiter.key_count(), 5);
    }

    #[test]
    fn the_unknown_device_is_as_large_as_the_backstop() {
        let limiter = SessionImportRateLimiter::new(SessionImportRateLimitConfig {
            held_backstop_per_window: 7,
            register_backstop_per_window: 9,
            ..SessionImportRateLimitConfig::default()
        });
        for (route, backstop, per_device) in [
            (SessionImportRoute::Held, 7, 12),
            (SessionImportRoute::Register, 9, 120),
        ] {
            assert_eq!(limiter.unknown_device_limit(route), backstop);
            assert_eq!(
                limiter.request_buckets(route, &device(None)),
                vec![
                    (format!("{}:device:o:-", route.name()), backstop),
                    (format!("{}:backstop:o", route.name()), backstop),
                ],
                "the unknown device also counts in the backstop"
            );
            let named = "a".repeat(64);
            assert_eq!(
                limiter.request_buckets(route, &device(Some(&named)))[0].1,
                per_device,
                "a named device keeps the per-device limit"
            );
        }
    }

    #[test]
    fn the_device_header_is_validated() {
        let mut headers = HeaderMap::new();
        assert_eq!(device_bucket(&headers).ok(), Some(None), "absent: unknown");
        let id = ah_device_id::DeviceId::random();
        headers.insert(
            SESSION_IMPORT_DEVICE_ID_HEADER,
            HeaderValue::from_str(&format!(" {} ", id.as_str())).expect("header"),
        );
        assert_eq!(
            device_bucket(&headers).ok(),
            Some(Some(id.as_str().to_string()))
        );
        for bad in [
            "",
            "not-a-device",
            &id.as_str().to_uppercase(),
            &id.as_str()[1..],
        ] {
            headers.insert(
                SESSION_IMPORT_DEVICE_ID_HEADER,
                HeaderValue::from_str(bad).expect("header"),
            );
            assert!(device_bucket(&headers).is_err(), "{bad:?} is refused");
        }
        headers.insert(
            SESSION_IMPORT_DEVICE_ID_HEADER,
            HeaderValue::from_bytes(&[0xff; 64]).expect("opaque header"),
        );
        assert!(
            device_bucket(&headers).is_err(),
            "a header that is not text"
        );
    }

    #[test]
    fn retry_after_rounds_up_to_whole_seconds() {
        assert_eq!(retry_after_secs(Duration::ZERO), 1);
        assert_eq!(retry_after_secs(Duration::from_millis(10)), 1);
        assert_eq!(retry_after_secs(Duration::from_secs(30)), 30);
        assert_eq!(retry_after_secs(Duration::from_millis(30_001)), 31);
    }
}
