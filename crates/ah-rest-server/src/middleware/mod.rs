// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP middleware for the REST API server.
//!
//! This module provides custom middleware for:
//! - Rate limiting: Prevents abuse by limiting requests per client
//! - Tenant isolation: Extracts and validates tenant context from requests

pub mod rate_limit;
pub mod tenant;

pub use rate_limit::{RateLimitState, rate_limit_middleware};
pub use tenant::{TenantLayer, TenantMiddlewareConfig, create_tenant_layer, tenant_middleware};
