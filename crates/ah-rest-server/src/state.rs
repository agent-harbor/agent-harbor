// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server state management

use crate::{config::ServerConfig, dependencies::TaskController, models::SessionStore};
use ah_domain_types::AgentCatalog;
use ah_local_db::Database;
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
}
