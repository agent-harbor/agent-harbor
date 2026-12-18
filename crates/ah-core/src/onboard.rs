// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared onboarding orchestration logic for Agent Harbor.
//!
//! This module provides the core onboarding functionality used by both the CLI
//! (via ratatui wizard) and the Electron GUI (via REST API). It centralizes
//! tool detection, configuration persistence, and system status checks to ensure
//! consistent behavior across all interfaces.
//!
//! # Architecture
//!
//! The onboarding logic is split into several submodules:
//! - `detection`: Detects installed multiplexers and agents
//! - `config`: Persists user selections to config.toml
//! - `types`: Shared data types used across the onboarding flow
//!
//! # Usage
//!
//! ```no_run
//! use ah_core::onboard::{OnboardingState, UserSelections};
//!
//! # async fn example() -> anyhow::Result<()> {
//! // Detect current system state
//! let state = OnboardingState::detect().await?;
//!
//! // User makes selections (via TUI or GUI)
//! let selections = UserSelections {
//!     multiplexer: "tmux".to_string(),
//!     agents: vec!["codex".to_string(), "claude-code".to_string()],
//! };
//!
//! // Persist selections to config
//! state.persist_selections(&selections)?;
//! # Ok(())
//! # }
//! ```

pub mod config;
pub mod connection;
pub mod detection;
pub mod types;

pub use config::{
    ONBOARDING_VERSION, PersistedSelections, SELECTION_KEYS, enforced_selection_keys,
    is_onboarding_completed, mark_onboarding_completed,
    mark_onboarding_completed_with_session_import, persist_selections, persist_selections_at,
    read_existing_selections, read_session_import_preference, user_config_path, user_scope_pins,
};
pub use detection::{
    detect_agents, detect_agents_in, detect_browser_profiles, detect_multiplexers,
    migrate_browser_cookies, onboarding_credentials_config,
};
pub use types::{
    BrowserMigrationResult, CredentialSource, DetectedAgent, DetectedBrowserProfile,
    DetectedMultiplexer, OnboardingSessionImportConfig, OnboardingState, ServiceCookieStatus,
    SessionImportTriggerSummary, THIRD_PARTY_SESSION_IMPORT_AGENTS, ThirdPartySessionImportAgent,
    UserSelections, default_session_import_agents, is_supported_session_import_agent,
};
