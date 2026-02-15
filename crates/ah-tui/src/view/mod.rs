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
use ah_core::{TaskManager, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator};
use ah_workflows::WorkspaceWorkflowsEnumerator;
use std::sync::Arc;

/// TUI dependencies that are injected
pub struct TuiDependencies {
    pub workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
    pub workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
    pub workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
    pub task_manager: Arc<dyn TaskManager>,
    pub repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator>,
    pub branches_enumerator: Arc<dyn ah_core::BranchesEnumerator>,
    pub agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,
    pub settings: Settings,
    pub tui_config: crate::tui_config::TuiConfig,
    /// Currently detected repository (if any) to be selected by default
    pub current_repository: Option<String>,
    /// Whether experimental features are enabled
    pub experimental_features: Vec<ah_domain_types::ExperimentalFeature>,
}
pub mod activity_card; // ActivityCard trait for card type abstraction
pub mod agent_session_view; // Agent Activity mock mode rendering
pub mod autocomplete; // Autocomplete rendering components
pub mod branch_creation; // Branch creation dialog for creating new branches
pub mod branch_selector; // Branch selector widget for branch management
pub mod card_rendering; // Specialized card rendering (markdown, code blocks, diff)
pub mod colors; // Color manipulation utilities
pub mod dashboard_view; // Dashboard rendering components
pub mod dialogs;
pub mod draft_card; // Draft card rendering components
// NOTE: Filter bar rendering lives in dashboard_view.rs (render_filter_bar).
pub mod header; // Header rendering components
pub mod hit_test;
pub mod launch_options_modal; // Launch options modal rendering components
pub mod modals; // Modal rendering components
pub mod repository_selector; // Repository selector widget for multi-repo support
pub mod session_viewer; // Session viewer rendering components
pub mod text_utils; // Text sanitization utilities for safe display
pub mod title_box; // Shared floating title boxes

pub use dashboard_view::render;
pub use hit_test::{HitMatch, HitTestRegistry, HitZone};

/// Cache for view-related computations and state.
///
/// Includes pre-computed repeated strings (`"─" * width`, `" " * width`) that
/// are used extensively during rendering. The first frame populates the cache;
/// subsequent frames are zero-cost HashMap lookups.
pub struct ViewCache {
    // Image rendering state
    pub picker: Option<ratatui_image::picker::Picker>,
    pub logo_protocol: Option<ratatui_image::protocol::StatefulProtocol>,

    // Cached computed strings - only recompute if inputs changed
    last_separator_width: Option<u16>,
    cached_separator: Option<String>,

    // Pre-computed repeated-character strings keyed by width.
    // Eliminates per-frame allocations from `"─".repeat(n)` / `" ".repeat(n)`.
    border_strings: std::collections::HashMap<usize, String>,
    space_strings: std::collections::HashMap<usize, String>,

    // Cursor management state - track focused textarea and current cursor style
    focused_textarea_rect: Option<ratatui::layout::Rect>,
    current_cursor_style: Option<crossterm::cursor::SetCursorStyle>,

    // Scratch buffers used during rendering to avoid per-frame heap allocations.
    scratch_line: String,
    draft_card_scratch: draft_card::DraftCardRenderScratch,
}

impl ViewCache {
    pub fn new() -> Self {
        ViewCache {
            picker: None,
            logo_protocol: None,
            last_separator_width: None,
            cached_separator: None,
            border_strings: std::collections::HashMap::new(),
            space_strings: std::collections::HashMap::new(),
            focused_textarea_rect: None,
            current_cursor_style: None,
            scratch_line: String::new(),
            draft_card_scratch: draft_card::DraftCardRenderScratch::default(),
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

    /// Get a cached horizontal border string (`"─" * width`).
    ///
    /// The first call for a given width allocates and caches the string;
    /// subsequent calls are a HashMap lookup — zero allocation.
    pub fn horizontal_border(&mut self, width: usize) -> &str {
        self.border_strings.entry(width).or_insert_with(|| "─".repeat(width))
    }

    /// Get a cached space string (`" " * width`).
    ///
    /// The first call for a given width allocates and caches the string;
    /// subsequent calls are a HashMap lookup — zero allocation.
    pub fn spaces(&mut self, width: usize) -> &str {
        self.space_strings.entry(width).or_insert_with(|| " ".repeat(width))
    }

    /// Pre-populate border and space caches for a set of widths.
    ///
    /// Call this once at the start of a render pass with all widths that
    /// will be needed. After this, `get_border()` / `get_spaces()` return
    /// `&str` without requiring `&mut self`, enabling multiple references
    /// in a single expression (e.g. inside `format!()`).
    pub fn ensure_strings(&mut self, border_widths: &[usize], space_widths: &[usize]) {
        for &w in border_widths {
            self.border_strings.entry(w).or_insert_with(|| "─".repeat(w));
        }
        for &w in space_widths {
            self.space_strings.entry(w).or_insert_with(|| " ".repeat(w));
        }
    }

    /// Get a previously-cached border string (immutable borrow).
    ///
    /// Returns the cached string or falls back to a fresh allocation.
    /// Prefer calling `ensure_strings()` first to guarantee cache hits.
    pub fn get_border(&self, width: usize) -> std::borrow::Cow<'_, str> {
        match self.border_strings.get(&width) {
            Some(s) => std::borrow::Cow::Borrowed(s.as_str()),
            None => std::borrow::Cow::Owned("─".repeat(width)),
        }
    }

    /// Get a previously-cached space string (immutable borrow).
    ///
    /// Returns the cached string or falls back to a fresh allocation.
    /// Prefer calling `ensure_strings()` first to guarantee cache hits.
    pub fn get_spaces(&self, width: usize) -> std::borrow::Cow<'_, str> {
        match self.space_strings.get(&width) {
            Some(s) => std::borrow::Cow::Borrowed(s.as_str()),
            None => std::borrow::Cow::Owned(" ".repeat(width)),
        }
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

    /// Get a reusable scratch buffer for one-line string assembly during rendering.
    ///
    /// The buffer is shared across the view layer and persists across frames, so callers
    /// should `clear()` it before use.
    pub fn scratch_line_mut(&mut self) -> &mut String {
        &mut self.scratch_line
    }

    /// Get reusable draft-card render scratch buffers.
    pub fn draft_card_scratch_mut(&mut self) -> &mut draft_card::DraftCardRenderScratch {
        &mut self.draft_card_scratch
    }
}

impl Default for ViewCache {
    fn default() -> Self {
        Self::new()
    }
}
