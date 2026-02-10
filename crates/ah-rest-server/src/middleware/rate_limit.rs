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
//! - `tenant:<tenant_id>` for authenticated requests with tenant context
//! - `ip:<client_ip>` for unauthenticated requests (fallback)
//!
//! This ensures:
//! 1. Complete isolation between tenants
//! 2. Defense against credential sharing attacks (rate limit applies to tenant, not user)
//! 3. Backward compatibility with IP-based limiting for unauthenticated endpoints

use crate::config::RateLimitConfig;
use ah_local_db::TenantContext;
use axum::{extract::Request, http::StatusCode, middleware::Next, response::Response};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Rate limiting state with per-key buckets.
///
/// Each unique key (tenant or IP) gets its own sliding window counter.
/// The state is shared across all requests via Arc.
#[derive(Clone)]
pub struct RateLimitState {
    /// Map of rate limit key to request timestamps within the window.
    /// Keys are formatted as "tenant:<id>" or "ip:<address>".
    requests: Arc<Mutex<HashMap<String, Vec<std::time::Instant>>>>,
    config: RateLimitConfig,
}

impl RateLimitState {
    /// Create a new rate limit state with the given configuration.
    pub fn new(config: RateLimitConfig) -> Self {
        Self {
            requests: Arc::new(Mutex::new(HashMap::new())),
            config,
        }
    }

    /// Check if a request should be rate limited.
    ///
    /// Returns `true` if the request is allowed, `false` if rate limited.
    ///
    /// Uses a sliding window algorithm: counts requests within the last 60 seconds
    /// and compares against the configured limit.
    pub async fn check_rate_limit(&self, key: &str) -> bool {
        let mut requests = self.requests.lock().await;
        let now = std::time::Instant::now();

        let client_requests = requests.entry(key.to_string()).or_default();

        // Remove old requests outside the time window (60 seconds)
        let window_start = now - std::time::Duration::from_secs(60);
        client_requests.retain(|&time| time > window_start);

        // Check if under limit
        if client_requests.len() < self.config.requests_per_minute as usize {
            client_requests.push(now);
            true
        } else {
            false
        }
    }

    /// Build the rate limit key for a request.
    ///
    /// # Key Format
    ///
    /// - For authenticated requests with tenant context: `tenant:<tenant_id>`
    /// - For unauthenticated requests: `ip:<client_ip>`
    ///
    /// This ensures tenant isolation: each tenant's rate limit is independent
    /// of other tenants, preventing one tenant from affecting another.
    pub fn build_rate_limit_key(tenant_ctx: Option<&TenantContext>, client_ip: &str) -> String {
        if let Some(ctx) = tenant_ctx {
            // Use tenant_id as the bucket key for tenant isolation
            format!("tenant:{}", ctx.tenant_id())
        } else {
            // Fall back to IP-based limiting for unauthenticated requests
            format!("ip:{}", client_ip)
        }
    }

    /// Get the current request count for a key (for testing/monitoring).
    #[cfg(test)]
    pub async fn get_request_count(&self, key: &str) -> usize {
        let requests = self.requests.lock().await;
        let now = std::time::Instant::now();
        let window_start = now - std::time::Duration::from_secs(60);

        requests
            .get(key)
            .map(|times| times.iter().filter(|&&t| t > window_start).count())
            .unwrap_or(0)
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
///    - Key: `tenant:<tenant_id>`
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

    // Build the rate limit key (tenant-based or IP-based)
    let rate_limit_key = RateLimitState::build_rate_limit_key(tenant_ctx, client_ip);

    if state.check_rate_limit(&rate_limit_key).await {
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
    // Verifies that rate limit buckets are correctly keyed by tenant_id
    // =========================================================================

    #[tokio::test]
    async fn test_rate_limit_bucket_isolation() {
        // Create a rate limiter with a low limit for testing
        let config = RateLimitConfig {
            requests_per_minute: 5,
            burst_size: 2,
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
    async fn test_rate_limit_key_format_without_tenant() {
        let key = RateLimitState::build_rate_limit_key(None, "10.0.0.1");
        assert_eq!(key, "ip:10.0.0.1");
    }

    #[tokio::test]
    async fn test_rate_limit_sliding_window() {
        let config = RateLimitConfig {
            requests_per_minute: 3,
            burst_size: 1,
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
    async fn test_rate_limit_independent_keys() {
        let config = RateLimitConfig {
            requests_per_minute: 2,
            burst_size: 1,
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

    #[tokio::test]
    async fn test_default_tenant_isolation() {
        // Test that default tenant (tenant zero) has its own bucket
        let config = RateLimitConfig {
            requests_per_minute: 3,
            burst_size: 1,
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
}
