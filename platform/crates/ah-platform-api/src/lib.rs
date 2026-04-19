// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor Platform API
//!
//! Stub crate for platform-specific REST endpoints.
//! Real implementations will be added in subsequent milestones.

/// Returns an empty Axum router for platform API routes.
///
/// Subsequent milestones will add auth, billing, teams, and
/// managed executor endpoints here.
pub fn platform_router() -> axum::Router {
    axum::Router::new()
}
