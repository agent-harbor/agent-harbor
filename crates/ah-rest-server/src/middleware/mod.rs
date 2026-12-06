// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP middleware for the REST API server.
//!
//! This module provides custom middleware for:
//! - Rate limiting: Prevents abuse by limiting requests per client
//! - Tenant isolation: Extracts and validates tenant context from requests
//! - Tenant validation: Helpers for executor-task tenant binding validation

pub mod rate_limit;
pub mod session_import_rate_limit;
pub mod tenant;
pub mod tenant_validation;

pub use rate_limit::{RateLimitState, rate_limit_middleware};
pub use tenant::{TenantLayer, TenantMiddlewareConfig, create_tenant_layer, tenant_middleware};
pub use tenant_validation::{
    TenantValidationError, require_executor_tenant, require_task_tenant,
    validate_fleet_homogeneity, validate_task_executor_tenant,
};
