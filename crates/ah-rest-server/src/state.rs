// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server state management

use crate::{
    ahr_events::AhrEventWriterRegistry, config::ServerConfig, dependencies::TaskController,
    fleet_assignment::DynamicHostRegistry, models::SessionStore, tray_metrics::TokenRateAggregator,
};
use ah_domain_types::AgentCatalog;
use ah_local_db::Database;
use ah_starting_point::StartingPointProvider;
use std::sync::Arc;

/// Shared server state
#[derive(Clone)]
pub struct AppState {
    /// Database connection
    pub db: Arc<Database>,

    /// Server configuration
    pub config: ServerConfig,

    /// Session store for managing sessions
    pub session_store: Arc<dyn SessionStore>,

    /// Optional task controller for lifecycle operations
    pub task_controller: Option<Arc<dyn TaskController>>,

    /// Catalog of available agents/models (used for ACP model discovery)
    pub agent_catalog: Arc<AgentCatalog>,

    /// Mock control state for E2E testing (optional)
    pub mock_control_state: Option<crate::mock_control::MockControlState>,

    /// Starting point provider for workspace snapshot management.
    ///
    /// Provides CRUD operations for session starting points (clean-clone,
    /// clean-build, dirty snapshots). Exposed via the `/api/v1/starting-points`
    /// REST endpoints.
    ///
    /// When `None`, the starting-points endpoints return 501 Not Implemented.
    pub starting_point_provider: Option<Arc<dyn StartingPointProvider>>,

    /// Dynamic host registry for executor fleet management.
    ///
    /// This registry is shared across all REST handlers and can be updated at
    /// runtime (e.g., by QUIC executor enrollment or E2E test setup).
    /// Pre-populated with standard multi-OS hosts for backwards compatibility.
    pub host_registry: Arc<DynamicHostRegistry>,

    /// The port this REST server is listening on, for passing to the loop driver.
    ///
    /// Set after binding so that the `AgentHarborExecutor` can tell the loop
    /// driver where to connect back to the REST API.
    pub server_port: Option<u16>,

    /// AHR event writer registry for persisting session events to AHR files.
    ///
    /// When `Some`, session events are written to per-session `events.ahr` files
    /// according to the configured `EventStoragePolicy`. When `None`, AHR event
    /// writing is disabled (e.g., no recordings_dir configured).
    pub ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,

    /// Tray-icon token-rate aggregator (M8).
    ///
    /// When `Some`, the `GET /api/v1/metrics/tokens` SSE endpoint emits
    /// `TrayActivity` snapshots driven by this aggregator. When `None`,
    /// the endpoint returns 503; the daemon constructs and shares the
    /// aggregator with its recording aggregator.
    pub tray_metrics: Option<Arc<TokenRateAggregator>>,
}
