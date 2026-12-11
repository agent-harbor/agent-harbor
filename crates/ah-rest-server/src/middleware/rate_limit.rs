// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rate limiting middleware for multi-tenant environments
//!
//! This module provides rate limiting that can be keyed by either:
//! - Client IP address (default for unauthenticated requests)
//! - Tenant ID (for authenticated multi-tenant requests)
//!
//! # Security Model
//!
//! Rate limiting is applied per-tenant to prevent:
//! - DoS attacks from a single tenant affecting other tenants
//! - Resource exhaustion by rogue or compromised tenant credentials
//! - Noisy neighbor problems in multi-tenant deployments
//!
//! Each tenant has an independent rate limit bucket. Tenant A exhausting their
//! rate limit does not affect Tenant B's ability to make requests.
//!
//! # Bucket Key Strategy
//!
//! The rate limit key is constructed as:
//! - `tenant:<org_id>` for authenticated requests with tenant context
//! - `ip:<client_ip>` for unauthenticated requests (fallback)
//!
//! This ensures:
//! 1. Complete isolation between tenants
//! 2. Defense against credential sharing attacks (rate limit applies to tenant, not user)
//! 3. Backward compatibility with IP-based limiting for unauthenticated endpoints
//!
//! # Inbound mail adapters
//!
//! `POST /api/v1/inbound-email/messages` is called by mail adapters, not
//! users. A Cloudflare Email Worker sends one request per recipient from
//! egress addresses it shares with every other Worker, so the per-IP default
//! (60 a minute) would refuse legitimate mail bursts. A request to that route
//! whose `X-AH-Signature` names a configured, unrevoked adapter key with a
//! timestamp inside the signature window
//! ([`crate::inbound_email::InboundEmailApi::rate_limit_key_id`], checked
//! before the body is read, exactly as the handler's own step 2) is counted in
//! a bucket of that key, `inbound-email-key:<keyid>`, against
//! `inbound-email.adapter-requests-per-minute` (default 3000). Every other
//! request to it — no signature, an unknown or revoked key, a stale timestamp
//! — and every relay webhook request is counted per client IP
//! (`ip:<X-Forwarded-For>`), not under the synthetic default tenant the
//! tenant middleware gives tenant-exempt routes.
//!
//! # The counting
//!
//! Every bucket is a sliding window of request times ([`SlidingWindowLimiter`]):
//! a request is admitted while fewer than the limit were admitted in the last
//! window. The limiter keeps at most a fixed number of keys, dropping idle ones
//! first, so a stream of distinct keys (forged `X-Forwarded-For` values, many
//! credentials) cannot grow it without bound. The session-import routes count
//! per credential in a limiter of their own
//! ([`crate::middleware::session_import_rate_limit`]).

use crate::config::RateLimitConfig;
use crate::inbound_email::{INBOUND_MESSAGES_PATH, InboundEmailApi};

/// The path prefix of the inbound-email routes (the inbound message API and
/// the relay webhooks), which are limited per adapter key or per client IP.
const INBOUND_EMAIL_PREFIX: &str = "/api/v1/inbound-email/";
use ah_local_db::TenantContext;
use axum::{extract::Request, http::StatusCode, middleware::Next, response::Response};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The window of the per-tenant and per-IP limit: requests per minute.
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);

/// The most buckets [`RateLimitState`] keeps. At the default 60 requests a
/// minute a bucket holds at most 60 times (about 1 KiB), so the limiter stays
/// within about 10 MiB however many keys it sees.
const RATE_LIMIT_MAX_KEYS: usize = 10_000;

/// The clock a limiter reads: the system's monotonic clock, or, for tests,
/// that clock moved forward by a manual offset ([`Self::manual`],
/// [`Self::advance`]), so a test crosses a window without waiting it out.
/// Clones share the offset.
#[derive(Debug, Clone, Default)]
pub struct LimiterClock {
    /// `None`: the system clock. `Some`: milliseconds added to it.
    offset_ms: Option<Arc<AtomicU64>>,
}

impl LimiterClock {
    /// The system's monotonic clock.
    pub fn system() -> Self {
        Self::default()
    }

    /// A clock a test moves with [`Self::advance`]; it starts at the system
    /// clock's time.
    pub fn manual() -> Self {
        Self {
            offset_ms: Some(Arc::new(AtomicU64::new(0))),
        }
    }

    /// Move a [`Self::manual`] clock forward by `by`; a system clock is
    /// not moved.
    pub fn advance(&self, by: Duration) {
        if let Some(offset) = &self.offset_ms {
            let millis = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
            offset.fetch_add(millis, Ordering::SeqCst);
        }
    }

    /// The current time.
    pub fn now(&self) -> Instant {
        let now = Instant::now();
        match &self.offset_ms {
            None => now,
            Some(offset) => now + Duration::from_millis(offset.load(Ordering::SeqCst)),
        }
    }
}

/// Two clocks are equal when both are the system clock or both share one
/// manual offset.
impl PartialEq for LimiterClock {
    fn eq(&self, other: &Self) -> bool {
        match (&self.offset_ms, &other.offset_ms) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for LimiterClock {}

/// Sliding-window request counting per key, bounded in memory.
///
/// Each key holds the times of the requests it was admitted in the last
/// `window`; a request is admitted while fewer than the limit were, and a
/// refused one is told how long until the oldest of them leaves the window
/// (its `Retry-After`). Refused requests are not recorded, so a caller that
/// keeps knocking does not push its own recovery further out.
///
/// At most `max_keys` keys are kept. A new key that would exceed that first
/// drops every key with no request left in the window (forgetting such a key
/// changes nothing: it is admitted as a new key would be), and when every key
/// is still active, the key whose latest request is the oldest. A key holds at
/// most `limit` times, so the memory is bounded by `max_keys × limit` times.
///
/// The clock is an argument ([`Self::check_at`], [`Self::check_all_at`]),
/// so a test moves time without sleeping. A request may count in several
/// buckets at once ([`Self::check_all_at`]): it is admitted only when all of
/// them admit it.
#[derive(Debug)]
pub struct SlidingWindowLimiter {
    window: Duration,
    max_keys: usize,
    keys: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl SlidingWindowLimiter {
    /// A limiter counting over `window` that keeps at most `max_keys` keys
    /// (at least one).
    pub fn new(window: Duration, max_keys: usize) -> Self {
        Self {
            window,
            max_keys: max_keys.max(1),
            keys: Mutex::new(HashMap::new()),
        }
    }

    /// The window the limits count over.
    pub fn window(&self) -> Duration {
        self.window
    }

    /// [`Self::check_at`] now.
    pub fn check(&self, key: &str, limit: u32) -> Result<(), Duration> {
        self.check_at(key, limit, Instant::now())
    }

    /// Admit a request of `key` at `now` under `limit` requests per window,
    /// and record it; or refuse it with the time until the key's oldest
    /// request in the window leaves it (the whole window for a limit of 0).
    pub fn check_at(&self, key: &str, limit: u32, now: Instant) -> Result<(), Duration> {
        self.check_all_at(&[(key, limit)], now)
    }

    /// Admit a request that counts in every bucket of `buckets` (a key and
    /// its limit per window) at `now`, and record it in all of them; or
    /// refuse it, recording it in none, with the longest of the refusing
    /// buckets' waits. A bucket the request counts in is never evicted to
    /// make room for another of its buckets, so the key bound is exceeded by
    /// at most the buckets of one request.
    pub fn check_all_at(&self, buckets: &[(&str, u32)], now: Instant) -> Result<(), Duration> {
        // Early in a monotonic clock's life `now - window` may not exist;
        // then nothing has left the window yet.
        let window_start = now.checked_sub(self.window);
        let expired = |time: &Instant| window_start.is_some_and(|start| *time <= start);
        let mut keys = self.lock();
        let mut refusal: Option<Duration> = None;
        for &(key, limit) in buckets {
            let limit = limit as usize;
            let wait = match keys.get_mut(key) {
                Some(log) => {
                    while log.front().is_some_and(&expired) {
                        log.pop_front();
                    }
                    (log.len() >= limit).then(|| {
                        log.front()
                            .map(|oldest| (*oldest + self.window).saturating_duration_since(now))
                            .unwrap_or(self.window)
                    })
                }
                None => (limit == 0).then_some(self.window),
            };
            if let Some(wait) = wait {
                refusal = Some(refusal.map_or(wait, |longest| longest.max(wait)));
            }
        }
        if let Some(wait) = refusal {
            return Err(wait);
        }
        for &(key, _) in buckets {
            if let Some(log) = keys.get_mut(key) {
                log.push_back(now);
                continue;
            }
            let protected = |candidate: &str| buckets.iter().any(|&(own, _)| own == candidate);
            if keys.len() >= self.max_keys {
                keys.retain(|candidate, log| {
                    protected(candidate) || log.back().is_some_and(|latest| !expired(latest))
                });
            }
            if keys.len() >= self.max_keys {
                let stalest = keys
                    .iter()
                    .filter(|(candidate, _)| !protected(candidate))
                    .min_by_key(|(_, log)| log.back().copied())
                    .map(|(candidate, _)| candidate.clone());
                if let Some(stalest) = stalest {
                    keys.remove(&stalest);
                }
            }
            keys.insert(key.to_string(), VecDeque::from([now]));
        }
        Ok(())
    }

    /// The requests `key` was admitted in the window before `now`.
    pub fn count_at(&self, key: &str, now: Instant) -> usize {
        let window_start = now.checked_sub(self.window);
        self.lock()
            .get(key)
            .map(|log| {
                log.iter()
                    .filter(|time| window_start.is_none_or(|start| **time > start))
                    .count()
            })
            .unwrap_or(0)
    }

    /// How many keys the limiter holds.
    pub fn key_count(&self) -> usize {
        self.lock().len()
    }

    /// The key map. A panic while it was held (none of the code above can
    /// panic) leaves it consistent, so a poisoned lock is still used.
    fn lock(&self) -> MutexGuard<'_, HashMap<String, VecDeque<Instant>>> {
        self.keys.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Rate limiting state with per-key buckets.
///
/// Each unique key (tenant or IP) gets its own sliding window counter.
/// The state is shared across all requests via Arc.
#[derive(Clone)]
pub struct RateLimitState {
    /// The request times within the window, per key. Keys are formatted as
    /// "tenant:<id>" or "ip:<address>".
    requests: Arc<SlidingWindowLimiter>,
    config: RateLimitConfig,
    /// The inbound message API, whose adapter keys get buckets of their own.
    inbound_email: Option<Arc<InboundEmailApi>>,
}

impl RateLimitState {
    /// Create a new rate limit state with the given configuration.
    pub fn new(config: RateLimitConfig) -> Self {
        Self {
            requests: Arc::new(SlidingWindowLimiter::new(
                RATE_LIMIT_WINDOW,
                RATE_LIMIT_MAX_KEYS,
            )),
            config,
            inbound_email: None,
        }
    }

    /// Rate-limit signed requests to the inbound message API per adapter key,
    /// with the limit of `api`'s settings (module documentation).
    pub fn with_inbound_email(mut self, api: Arc<InboundEmailApi>) -> Self {
        self.inbound_email = Some(api);
        self
    }

    /// The bucket and per-minute limit of a request to `path`.
    ///
    /// * A request to the inbound message API naming a usable adapter key:
    ///   that key's bucket, at `inbound-email.adapter-requests-per-minute`.
    /// * Any other request under `/api/v1/inbound-email/` (unsigned, unknown
    ///   or revoked key, stale timestamp, the relay webhooks): the client
    ///   IP's bucket. These routes are tenant-exempt, so the tenant
    ///   middleware gives them the synthetic default tenant context; keying
    ///   them by it would put every mail source and every unauthenticated
    ///   caller of every tenant-exempt route into one shared bucket.
    /// * Everything else: [`Self::build_rate_limit_key`].
    pub fn bucket_for(
        &self,
        path: &str,
        headers: &axum::http::HeaderMap,
        tenant_ctx: Option<&TenantContext>,
        client_ip: &str,
    ) -> (String, u64) {
        let limit = self.config.requests_per_minute;
        if path.starts_with(INBOUND_EMAIL_PREFIX) {
            if path == INBOUND_MESSAGES_PATH {
                if let Some(api) = &self.inbound_email {
                    if let Some(key_id) = api.rate_limit_key_id(headers) {
                        return (
                            format!("inbound-email-key:{key_id}"),
                            u64::from(api.settings().adapter_requests_per_minute),
                        );
                    }
                }
            }
            return (Self::build_rate_limit_key(None, client_ip), limit);
        }
        (Self::build_rate_limit_key(tenant_ctx, client_ip), limit)
    }

    /// Check if a request should be rate limited.
    ///
    /// Returns `true` if the request is allowed, `false` if rate limited.
    ///
    /// Uses a sliding window algorithm: counts requests within the last 60 seconds
    /// and compares against the configured limit.
    pub async fn check_rate_limit(&self, key: &str) -> bool {
        self.check_rate_limit_with(key, self.config.requests_per_minute).await
    }

    /// [`Self::check_rate_limit`] against `requests_per_minute` instead of the
    /// configured limit.
    pub async fn check_rate_limit_with(&self, key: &str, requests_per_minute: u64) -> bool {
        let limit = u32::try_from(requests_per_minute).unwrap_or(u32::MAX);
        self.requests.check(key, limit).is_ok()
    }

    /// Build the rate limit key for a request.
    ///
    /// # Key Format
    ///
    /// - For authenticated requests with tenant context: `tenant:<org_id>`
    /// - For unauthenticated requests: `ip:<client_ip>`
    ///
    /// This ensures tenant isolation: each tenant's rate limit is independent
    /// of other tenants, preventing one tenant from affecting another.
    pub fn build_rate_limit_key(tenant_ctx: Option<&TenantContext>, client_ip: &str) -> String {
        if let Some(ctx) = tenant_ctx {
            // Use org_id as the bucket key for tenant isolation
            format!("tenant:{}", ctx.org_id())
        } else {
            // Fall back to IP-based limiting for unauthenticated requests
            format!("ip:{}", client_ip)
        }
    }

    /// Get the current request count for a key (for testing/monitoring).
    #[cfg(test)]
    pub async fn get_request_count(&self, key: &str) -> usize {
        self.requests.count_at(key, Instant::now())
    }
}

/// Rate limiting middleware for Axum.
///
/// This middleware should be applied AFTER the tenant middleware so that
/// TenantContext is available in request extensions.
///
/// # Rate Limit Key Strategy
///
/// 1. If TenantContext is present (authenticated multi-tenant request):
///    - Key: `tenant:<org_id>`
///    - Each tenant has isolated rate limits
///
/// 2. If no TenantContext (unauthenticated or single-user mode):
///    - Key: `ip:<client_ip>`
///    - Falls back to IP-based limiting
pub async fn rate_limit_middleware(
    state: Arc<RateLimitState>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Skip rate limiting for mock control endpoints (used by E2E tests)
    let path = req.uri().path();
    if path.starts_with("/__mock__") {
        return Ok(next.run(req).await);
    }

    // Skip rate limiting for health check endpoints
    if path == "/healthz" || path == "/readyz" || path == "/version" {
        return Ok(next.run(req).await);
    }

    // Get client IP (for fallback and logging)
    let client_ip = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("unknown");

    // Skip rate limiting for localhost requests (E2E tests and local development)
    // The SSR server makes requests from 127.0.0.1 when fetching from the mock API
    if client_ip == "unknown" || client_ip.starts_with("127.") || client_ip == "::1" {
        return Ok(next.run(req).await);
    }

    // Try to get tenant context from request extensions
    // This is set by the tenant middleware for authenticated requests
    let tenant_ctx = req.extensions().get::<TenantContext>();

    // Build the rate limit key (tenant-based or IP-based); inbound mail
    // routes are keyed by adapter key or client IP instead.
    let (rate_limit_key, limit) = state.bucket_for(path, req.headers(), tenant_ctx, client_ip);

    if state.check_rate_limit_with(&rate_limit_key, limit).await {
        Ok(next.run(req).await)
    } else {
        tracing::warn!(
            key = %rate_limit_key,
            "Rate limit exceeded"
        );
        Err(StatusCode::TOO_MANY_REQUESTS)
    }
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::TenantId;

    // =========================================================================
    // Test: test_rate_limit_bucket_isolation
    // Verifies that rate limit buckets are correctly keyed by org_id
    // =========================================================================

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_rate_limit_bucket_isolation() {
        // Create a rate limiter with a low limit for testing
        let config = RateLimitConfig {
            requests_per_minute: 5,
            burst_size: 2,
            ..RateLimitConfig::default()
        };
        let state = RateLimitState::new(config);

        // Create two different tenant contexts
        let tenant_a =
            TenantContext::new(TenantId::new("11111111-1111-1111-1111-111111111111").unwrap());
        let tenant_b =
            TenantContext::new(TenantId::new("22222222-2222-2222-2222-222222222222").unwrap());

        // Build keys for both tenants
        let key_a = RateLimitState::build_rate_limit_key(Some(&tenant_a), "192.168.1.1");
        let key_b = RateLimitState::build_rate_limit_key(Some(&tenant_b), "192.168.1.2");

        // Verify keys are correctly formatted and different
        assert_eq!(key_a, "tenant:11111111-1111-1111-1111-111111111111");
        assert_eq!(key_b, "tenant:22222222-2222-2222-2222-222222222222");
        assert_ne!(key_a, key_b);

        // Exhaust tenant A's rate limit
        for _ in 0..5 {
            assert!(
                state.check_rate_limit(&key_a).await,
                "Tenant A should be allowed"
            );
        }

        // Verify tenant A is now rate limited
        assert!(
            !state.check_rate_limit(&key_a).await,
            "Tenant A should be rate limited after 5 requests"
        );

        // Verify tenant B is NOT affected by tenant A's limit
        for _ in 0..5 {
            assert!(
                state.check_rate_limit(&key_b).await,
                "Tenant B should NOT be affected by tenant A's rate limit"
            );
        }

        // Now tenant B should also be rate limited (independently)
        assert!(
            !state.check_rate_limit(&key_b).await,
            "Tenant B should be rate limited after their own 5 requests"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_rate_limit_key_format_with_tenant() {
        let tenant =
            TenantContext::new(TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap());
        let key = RateLimitState::build_rate_limit_key(Some(&tenant), "10.0.0.1");

        assert_eq!(key, "tenant:123e4567-e89b-12d3-a456-426614174000");
        assert!(
            !key.contains("10.0.0.1"),
            "Tenant key should not contain IP"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_rate_limit_key_format_without_tenant() {
        let key = RateLimitState::build_rate_limit_key(None, "10.0.0.1");
        assert_eq!(key, "ip:10.0.0.1");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_rate_limit_sliding_window() {
        let config = RateLimitConfig {
            requests_per_minute: 3,
            burst_size: 1,
            ..RateLimitConfig::default()
        };
        let state = RateLimitState::new(config);

        let key = "test-key";

        // Should allow 3 requests
        assert!(state.check_rate_limit(key).await);
        assert!(state.check_rate_limit(key).await);
        assert!(state.check_rate_limit(key).await);

        // 4th request should be rate limited
        assert!(!state.check_rate_limit(key).await);

        // Verify count
        assert_eq!(state.get_request_count(key).await, 3);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_rate_limit_independent_keys() {
        let config = RateLimitConfig {
            requests_per_minute: 2,
            burst_size: 1,
            ..RateLimitConfig::default()
        };
        let state = RateLimitState::new(config);

        // Different keys should have independent limits
        let key1 = "ip:192.168.1.1";
        let key2 = "ip:192.168.1.2";

        assert!(state.check_rate_limit(key1).await);
        assert!(state.check_rate_limit(key1).await);
        assert!(!state.check_rate_limit(key1).await); // key1 exhausted

        // key2 should still be allowed
        assert!(state.check_rate_limit(key2).await);
        assert!(state.check_rate_limit(key2).await);
        assert!(!state.check_rate_limit(key2).await); // key2 exhausted
    }

    /// Unsigned requests to the tenant-exempt inbound-email routes are keyed
    /// by client IP even though the tenant middleware gave them the default
    /// tenant context; other routes keep the tenant key.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_inbound_email_routes_fall_back_to_client_ip() {
        let state = RateLimitState::new(RateLimitConfig::default());
        let headers = axum::http::HeaderMap::new();
        let tenant = TenantContext::default();
        let (key, limit) = state.bucket_for(
            INBOUND_MESSAGES_PATH,
            &headers,
            Some(&tenant),
            "203.0.113.9",
        );
        assert_eq!(key, "ip:203.0.113.9");
        assert_eq!(limit, 60);
        let (key, _) = state.bucket_for(
            "/api/v1/inbound-email/relay/sendgrid",
            &headers,
            Some(&tenant),
            "203.0.113.9",
        );
        assert_eq!(key, "ip:203.0.113.9");
        let (key, _) = state.bucket_for("/api/v1/sessions", &headers, Some(&tenant), "203.0.113.9");
        assert!(key.starts_with("tenant:"), "{key}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_default_tenant_isolation() {
        // Test that default tenant (tenant zero) has its own bucket
        let config = RateLimitConfig {
            requests_per_minute: 3,
            burst_size: 1,
            ..RateLimitConfig::default()
        };
        let state = RateLimitState::new(config);

        let default_tenant = TenantContext::default();
        let custom_tenant =
            TenantContext::new(TenantId::new("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap());

        let default_key = RateLimitState::build_rate_limit_key(Some(&default_tenant), "127.0.0.1");
        let custom_key = RateLimitState::build_rate_limit_key(Some(&custom_tenant), "127.0.0.1");

        // Keys should be different
        assert_ne!(default_key, custom_key);
        assert!(default_key.starts_with("tenant:"));
        assert!(custom_key.starts_with("tenant:"));

        // Exhaust default tenant
        for _ in 0..3 {
            state.check_rate_limit(&default_key).await;
        }

        // Custom tenant should still be allowed
        assert!(state.check_rate_limit(&custom_key).await);
    }

    // =========================================================================
    // SlidingWindowLimiter: the counting both limiters share, on a test clock
    // =========================================================================

    const MINUTE: Duration = Duration::from_secs(60);

    /// The limit admits exactly `limit` requests per window, refuses the next
    /// with the time until the oldest leaves the window, does not count the
    /// refusals, and recovers as the window slides.
    #[test]
    fn sliding_window_refuses_past_the_limit_and_recovers() {
        let limiter = SlidingWindowLimiter::new(MINUTE, 16);
        let start = Instant::now();
        for second in 0..12 {
            assert_eq!(
                limiter.check_at("a", 12, start + Duration::from_secs(second)),
                Ok(())
            );
        }
        // The 13th, at 30 s: the first (at 0 s) leaves the window at 60 s.
        let at = start + Duration::from_secs(30);
        assert_eq!(limiter.check_at("a", 12, at), Err(Duration::from_secs(30)));
        // Knocking again does not move the recovery.
        assert_eq!(limiter.check_at("a", 12, at), Err(Duration::from_secs(30)));
        assert_eq!(limiter.count_at("a", at), 12);
        // Another key has its own window.
        assert_eq!(limiter.check_at("b", 12, at), Ok(()));
        // At 60 s exactly the first request has left; one slot is free.
        let later = start + MINUTE;
        assert_eq!(limiter.check_at("a", 12, later), Ok(()));
        assert_eq!(
            limiter.check_at("a", 12, later),
            Err(Duration::from_secs(1))
        );
    }

    /// A limit of zero refuses every request for a whole window and keeps no
    /// key for it.
    #[test]
    fn sliding_window_limit_zero_refuses_everything() {
        let limiter = SlidingWindowLimiter::new(MINUTE, 16);
        assert_eq!(limiter.check_at("a", 0, Instant::now()), Err(MINUTE));
        assert_eq!(limiter.key_count(), 0);
    }

    /// However many distinct keys arrive, the limiter keeps at most its bound:
    /// idle keys go first, then the key whose latest request is the oldest.
    #[test]
    fn sliding_window_memory_is_bounded_by_its_key_bound() {
        let limiter = SlidingWindowLimiter::new(MINUTE, 100);
        let start = Instant::now();
        // 10,000 distinct keys within one window: the map never exceeds 100.
        for n in 0..10_000u64 {
            let at = start + Duration::from_millis(n);
            assert_eq!(limiter.check_at(&format!("k{n}"), 3, at), Ok(()));
            assert!(limiter.key_count() <= 100, "{} keys", limiter.key_count());
        }
        assert_eq!(limiter.key_count(), 100);
        // Once the window has passed, every old key is idle: the first new
        // key drops them all.
        let later = start + MINUTE + Duration::from_secs(20);
        assert_eq!(limiter.check_at("after", 3, later), Ok(()));
        assert_eq!(limiter.key_count(), 1);
        // The stalest active key is evicted when every key is active, never a
        // key just admitted.
        let limiter = SlidingWindowLimiter::new(MINUTE, 2);
        assert_eq!(limiter.check_at("old", 1, start), Ok(()));
        assert_eq!(
            limiter.check_at("recent", 1, start + Duration::from_secs(1)),
            Ok(())
        );
        assert_eq!(
            limiter.check_at("newest", 1, start + Duration::from_secs(2)),
            Ok(())
        );
        let at = start + Duration::from_secs(3);
        assert_eq!(limiter.count_at("old", at), 0);
        assert_eq!(
            limiter.check_at("recent", 1, at),
            Err(Duration::from_secs(58))
        );
        assert_eq!(
            limiter.check_at("newest", 1, at),
            Err(Duration::from_secs(59))
        );
    }

    /// A request counting in a device bucket and a backstop is admitted only
    /// when both admit it, is recorded in both, and a refusal by either is
    /// recorded in neither, with the longer wait.
    #[test]
    fn a_request_in_two_buckets_needs_both() {
        let limiter = SlidingWindowLimiter::new(MINUTE, 16);
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        // Two devices, two each; the backstop admits three in all.
        assert_eq!(limiter.check_all_at(&[("a", 2), ("all", 3)], at(0)), Ok(()));
        assert_eq!(limiter.check_all_at(&[("a", 2), ("all", 3)], at(1)), Ok(()));
        // Device a is full: refused with a's wait, the backstop not counted.
        assert_eq!(
            limiter.check_all_at(&[("a", 2), ("all", 3)], at(2)),
            Err(Duration::from_secs(58))
        );
        assert_eq!(limiter.count_at("all", at(2)), 2);
        assert_eq!(limiter.check_all_at(&[("b", 2), ("all", 3)], at(3)), Ok(()));
        // The backstop is full: device b, with room, is refused and not
        // counted; the wait is until the backstop's oldest leaves.
        assert_eq!(
            limiter.check_all_at(&[("b", 2), ("all", 3)], at(4)),
            Err(Duration::from_secs(56))
        );
        assert_eq!(limiter.count_at("b", at(4)), 1);
        // Both full: the longer of the two waits.
        assert_eq!(
            limiter.check_all_at(&[("b", 1), ("all", 3)], at(5)),
            Err(Duration::from_secs(58))
        );
        // A minute on, both admit again.
        assert_eq!(
            limiter.check_all_at(&[("a", 2), ("all", 3)], at(61)),
            Ok(())
        );
    }

    /// Making room for a request's new bucket never evicts another bucket of
    /// the same request, even when it is the stalest.
    #[test]
    fn a_requests_own_buckets_are_never_evicted() {
        let limiter = SlidingWindowLimiter::new(MINUTE, 2);
        let start = Instant::now();
        assert_eq!(limiter.check_at("backstop", 10, start), Ok(()));
        assert_eq!(
            limiter.check_at("other", 10, start + Duration::from_secs(1)),
            Ok(())
        );
        let at = start + Duration::from_secs(2);
        assert_eq!(
            limiter.check_all_at(&[("device", 10), ("backstop", 10)], at),
            Ok(())
        );
        assert_eq!(
            limiter.count_at("backstop", at),
            2,
            "the backstop kept its count"
        );
        assert_eq!(limiter.count_at("device", at), 1);
        assert_eq!(
            limiter.count_at("other", at),
            0,
            "the other bucket made room"
        );
    }

    /// A manual clock moves forward on demand and its clones share it; the
    /// system clock does not move.
    #[test]
    fn a_manual_clock_advances_and_is_shared() {
        let clock = LimiterClock::manual();
        let shared = clock.clone();
        let before = clock.now();
        shared.advance(Duration::from_secs(61));
        assert!(clock.now() >= before + Duration::from_secs(61));
        assert_eq!(clock, shared);
        assert_ne!(clock, LimiterClock::manual());
        assert_eq!(LimiterClock::system(), LimiterClock::default());
        let system = LimiterClock::system();
        let before = system.now();
        system.advance(Duration::from_secs(3600));
        assert!(system.now() < before + Duration::from_secs(3600));
    }
}
