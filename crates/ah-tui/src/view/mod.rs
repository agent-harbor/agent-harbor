// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! View Layer - Pure Rendering and Presentation
//!
//! This module contains the Ratatui rendering code that transforms
//! ViewModel state into terminal widgets. The View layer is the final
//! step in the MVVM pipeline and should contain zero business logic.
//!
//! ## What Belongs Here:
//!
//! ✅ **Rendering Logic**: Ratatui widget creation and layout
//! ✅ **Visual Styling**: Colors, borders, spacing, typography
//! ✅ **Widget Composition**: Combining ViewModel data into UI layouts
//! ✅ **Terminal Drawing**: Converting widgets to terminal output
//! ✅ **Pure Functions**: ViewModel → Ratatui widgets transformations
//!
//! ## What Does NOT Belong Here:
//!
//! ❌ **Business Logic**: Any application behavior or state changes
//! ❌ **UI Events**: Key handling, mouse processing, input validation
//! ❌ **UI State**: Selection management, focus tracking, modal states
//! ❌ **Domain Logic**: Task operations, business rules, calculations
//!
//! ## Architecture Role:
//!
//! The View is the final, pure transformation layer:
//! 1. **Receives ViewModel** - Already prepared presentation data
//! 2. **Creates Ratatui widgets** - Terminal UI components
//! 3. **Handles layout** - Positioning, sizing, responsive design
//! 4. **Applies styling** - Colors, borders, visual hierarchy
//! 5. **Renders to terminal** - Final pixel output
//!
//! ## View Output:
//!
//! The only output of the View is a collection of hit test rectangles that are
//! determined after actual rendering and that are used by the input dispatcher
//! to determine what mouse click events should be delivered to the ViewModel.
//!
//! ## Design Principles:
//!
//! - **Pure Functions Only**: View functions should be deterministic and side-effect free
//! - **No State Mutations**: View never modifies ViewModel or Model state
//! - **Presentation Only**: Focus on visual appearance and user experience
//! - **Testable**: Rendering logic can be tested independently

use crate::settings::Settings;
pub use crate::theme::Theme;
use crate::view_model::dashboard_model::DashboardSessionLauncher;
use ah_core::{TaskManager, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator};
use ah_workflows::WorkspaceWorkflowsEnumerator;
use std::sync::Arc;

/// TUI dependencies that are injected
pub struct TuiDependencies {
    pub workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
    pub workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
    pub workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
    pub task_manager: Arc<dyn TaskManager>,
    /// Multiplexer-backed launcher for the TUI's launch flow (M13c Pass D).
    /// `None` in test/CI configurations without an attached multiplexer; the
    /// dashboard then surfaces a "session launcher not configured" failure
    /// when the user clicks Go.
    pub session_launcher: Option<Arc<DashboardSessionLauncher>>,
    pub repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator>,
    pub branches_enumerator: Arc<dyn ah_core::BranchesEnumerator>,
    pub agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,
    pub settings: Settings,
    pub tui_config: crate::tui_config::TuiConfig,
    /// Currently detected repository (if any) to be selected by default
    pub current_repository: Option<String>,
    /// Whether experimental features are enabled
    pub experimental_features: Vec<ah_domain_types::ExperimentalFeature>,
    /// Optional terminal configuration override.
    /// When `None`, uses `TerminalConfig::default()`.
    /// Set to `Some(TerminalConfig::minimal())` in PTY-based integration tests
    /// where advanced terminal features (keyboard enhancement, mouse, bracketed
    /// paste) are not supported by the test harness.
    pub terminal_config: Option<crate::terminal::TerminalConfig>,
    /// Where the dashboard's account limits page reads (milestone AL43): the
    /// hub-view reader `ah tui` builds. `None` shows no "Limits" button.
    pub account_limits: Option<crate::account_limits::page::AccountLimitsSource>,
    /// Where the dashboard reads the server's inbox and changes a session's
    /// priority (Inbox-Prioritization M7): the remote server's REST API, or
    /// the local daemon's. `None` keeps the dashboard's own order.
    pub inbox: Option<crate::view_model::dashboard_inbox::InboxSource>,
    /// Where the account picker reads its items (`GET /api/v1/account-picker`,
    /// ACCP-AREQ1): the remote server's REST API, or the local daemon's.
    /// `None` shows an error in the picker's place and keeps the Account rows
    /// at the default strategy.
    pub account_picker: Option<crate::view_model::account_picker::AccountPickerSource>,
    /// What the daemon asks this dashboard to show (M11, AUL-AREQ2): the
    /// targets of `agent-harbor://` links with `surface=tui`, from the
    /// dashboard's registration as the user's primary dashboard. `None` for a
    /// dashboard that is not registered.
    pub open_targets:
        Option<tokio::sync::mpsc::UnboundedReceiver<ah_core::dashboard_wire::OpenTarget>>,
}
pub mod account_popup; // The account popup (SVSB-AREQ7)
pub mod activity_card; // ActivityCard trait for card type abstraction
pub mod agent_session_view; // Agent Activity mock mode rendering
pub mod analytics_view; // Analytics screen rendering (Session-Analytics M5)
pub mod autocomplete; // Autocomplete rendering components
pub mod branch_creation; // Branch creation dialog for creating new branches
pub mod card_rendering; // Specialized card rendering (markdown, code blocks, diff)
pub mod colors; // Color manipulation utilities
pub mod context_breakdown; // The context breakdown popup and sidebar content (SVSB-AREQ3)
pub mod cost_popup; // The session cost popup (SVSB-AREQ6, SVSB-AREQ10)
pub mod credentials_view; // Credentials screen rendering (Credential-Automation M14, TUI parity)
pub mod dashboard_view; // Dashboard rendering components
pub mod dialogs;
pub mod domain_approval_view; // Egress-broker domain approval dialog rendering (EG1)
pub mod draft_card; // Draft card rendering components
pub mod filter_bar; // Filter bar rendering components
pub mod fleet_status_view; // Fleet status display for fence and host summaries
pub mod halts_popup; // The halts popup (SVSB-AREQ19)
pub mod header; // Header rendering components
pub mod hit_test;
pub mod inbox_popup;
pub mod launch_options_modal; // Launch options modal rendering components
pub mod link_confirmation; // The confirmation of a popup link from the OS (M9i)
pub mod modals; // Modal rendering components
pub mod picker; // The picker: one renderer for every single-choice selection dialog
pub mod plugin_feed; // Experimental Plugin Framework (X8b): live TUI panel/slot feed from the running host
pub mod plugin_panel; // Experimental Plugin Framework: composite plugin TUI frames into a Rect
pub mod session_contraction_view; // The session's contraction record (NSP5)
pub mod session_viewer; // Session viewer rendering components
pub mod share_view; // Share popup rendering (Session-Sharing M12)
pub mod status_bar; // Unified footer/status-bar renderer shared by both session views
pub mod status_popup; // The shared status-row popup every status-row popup is (SVSB-AREQ11)
pub mod sudo_approval_view; // Sudo-broker approval dialog rendering (M4)
pub mod text_utils; // Text sanitization utilities for safe display
pub mod title_box; // Shared floating title boxes
pub mod version_popup; // The Agent Harbor versions popup (SVSB-AREQ12)

pub use dashboard_view::render;
pub use hit_test::{HitMatch, HitTestRegistry, HitZone};

/// Cache for view-related computations and state
pub struct ViewCache {
    // Image rendering state
    pub picker: Option<ratatui_image::picker::Picker>,
    pub logo_protocol: Option<ratatui_image::protocol::StatefulProtocol>,

    // Cached computed strings - only recompute if inputs changed
    last_separator_width: Option<u16>,
    cached_separator: Option<String>,

    // Cursor management state - track focused textarea and current cursor style
    focused_textarea_rect: Option<ratatui::layout::Rect>,
    current_cursor_style: Option<crossterm::cursor::SetCursorStyle>,
}

impl ViewCache {
    pub fn new() -> Self {
        ViewCache {
            picker: None,
            logo_protocol: None,
            last_separator_width: None,
            cached_separator: None,
            focused_textarea_rect: None,
            current_cursor_style: None,
        }
    }

    /// Get a cached separator string - only recompute if width changed
    pub fn get_separator(&mut self, width: u16) -> &str {
        if self.last_separator_width != Some(width) {
            self.cached_separator = Some("─".repeat(width as usize));
            self.last_separator_width = Some(width);
        }
        self.cached_separator.as_ref().unwrap()
    }

    /// Update the focused textarea rect for cursor positioning
    pub fn update_focused_textarea_rect(&mut self, rect: ratatui::layout::Rect) {
        self.focused_textarea_rect = Some(rect);
    }

    /// Clear the focused textarea rect when no textarea is focused
    pub fn clear_focused_textarea_rect(&mut self) {
        self.focused_textarea_rect = None;
    }

    /// Sync cursor style - apply it to terminal if it changed
    pub fn sync_cursor_style(
        &mut self,
        new_style: crossterm::cursor::SetCursorStyle,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Use discriminant for comparison since SetCursorStyle doesn't implement PartialEq
        let new_discriminant =
            unsafe { std::mem::transmute::<crossterm::cursor::SetCursorStyle, u8>(new_style) };
        let current_discriminant = self
            .current_cursor_style
            .map(|s| unsafe { std::mem::transmute::<crossterm::cursor::SetCursorStyle, u8>(s) });

        if current_discriminant != Some(new_discriminant) {
            use crossterm::execute;
            use std::io::stdout;
            execute!(stdout(), new_style)?;
            self.current_cursor_style = Some(new_style);
        }
        Ok(())
    }
}

impl Default for ViewCache {
    fn default() -> Self {
        Self::new()
    }
}
