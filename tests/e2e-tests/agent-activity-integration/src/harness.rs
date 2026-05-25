// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test harness for Agent Activity TUI integration tests with screenshot capture.
//!
//! This module provides a test harness that integrates:
//! - Multi-resolution screenshot capture
//! - Content normalization for deterministic tests
//! - Scenario-driven event injection
//! - Insta snapshot integration
//!
//! # Architecture
//!
//! The harness wraps an `AgentSessionViewModel` and provides methods for:
//! 1. Injecting session events to drive state changes
//! 2. Capturing screenshots at key points
//! 3. Running scenarios across multiple resolutions
//! 4. Comparing against golden snapshots
//!
//! # Usage
//!
//! ```rust,ignore
//! use agent_activity_integration::harness::ScreenshotTestHarness;
//!
//! let mut harness = ScreenshotTestHarness::new("my_test_scenario");
//!
//! // Inject events
//! harness.inject_event(SessionEvent::Thought { ... });
//!
//! // Capture screenshot at this point
//! harness.capture_screenshot("after_thought");
//!
//! // Run assertions across all resolutions
//! harness.assert_all_resolutions();
//! ```

use crate::screenshot::{
    RESOLUTION_PROFILES, ResolutionProfile, STANDARD_RESOLUTIONS, capture_screenshot,
    capture_screenshot_framed, normalize_content, snapshot_name, snapshot_name_with_theme,
};

use ah_core::SessionEvent;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use std::collections::HashMap;
use std::sync::Arc;

/// A captured screenshot with metadata.
#[derive(Debug, Clone)]
pub struct CapturedScreenshot {
    /// The label/name of the screenshot
    pub label: String,
    /// The raw screenshot content (before normalization)
    pub raw_content: String,
    /// The normalized content (for comparison)
    pub normalized_content: String,
    /// Whether this screenshot was framed
    pub framed: bool,
    /// Terminal resolution at capture time
    pub resolution: (u16, u16),
}

/// Multi-resolution screenshot collection for a single capture point.
#[derive(Debug, Clone)]
pub struct MultiResolutionScreenshot {
    /// The label/name for this screenshot point
    pub label: String,
    /// Screenshots captured at each resolution
    pub screenshots: HashMap<(u16, u16), CapturedScreenshot>,
}

impl MultiResolutionScreenshot {
    /// Creates a new multi-resolution screenshot collection.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            screenshots: HashMap::new(),
        }
    }

    /// Adds a screenshot for a specific resolution.
    pub fn add(&mut self, resolution: (u16, u16), screenshot: CapturedScreenshot) {
        self.screenshots.insert(resolution, screenshot);
    }

    /// Gets a screenshot for a specific resolution.
    pub fn get(&self, resolution: (u16, u16)) -> Option<&CapturedScreenshot> {
        self.screenshots.get(&resolution)
    }

    /// Returns an iterator over all screenshots.
    pub fn iter(&self) -> impl Iterator<Item = (&(u16, u16), &CapturedScreenshot)> {
        self.screenshots.iter()
    }
}

/// Test harness for screenshot-based integration tests.
///
/// This harness manages:
/// - View model state
/// - Event injection
/// - Screenshot capture at multiple resolutions
/// - Snapshot assertion integration
pub struct ScreenshotTestHarness {
    /// Scenario name for snapshot naming
    scenario_name: String,
    /// View model under test at default resolution
    vm: AgentSessionViewModel,
    /// Settings used for the view model
    settings: Settings,
    /// Current theme
    theme: Theme,
    /// Captured screenshots organized by label
    screenshots: HashMap<String, MultiResolutionScreenshot>,
    /// Whether to capture framed screenshots
    use_framing: bool,
    /// Default viewport rows for view model
    viewport_rows: usize,
}

impl ScreenshotTestHarness {
    /// Creates a new test harness with default settings.
    ///
    /// # Arguments
    ///
    /// * `scenario_name` - Name used for snapshot naming and organization
    ///
    /// # Returns
    ///
    /// A new ScreenshotTestHarness instance.
    pub fn new(scenario_name: impl Into<String>) -> Self {
        let settings = Self::test_settings();
        let theme = Theme::default();
        let scenario_name = scenario_name.into();

        // Use stub autocomplete dependencies that do NOT spawn background
        // indexing threads. Without this, every harness instance triggers a
        // fresh `DefaultWorkspaceTermsEnumerator` thread (via the live
        // workspace VcsRepo path), which nextest reports as a leak when tests
        // construct multiple harnesses and exit before indexing completes.
        let autocomplete = Some(Arc::new(AutocompleteDependencies::for_test()));

        let vm = AgentSessionViewModel::new(
            scenario_name.clone(),
            Vec::new(),
            10, // Default viewport rows
            settings.clone(),
            autocomplete,
            theme.clone(),
        );

        Self {
            scenario_name,
            vm,
            settings,
            theme,
            screenshots: HashMap::new(),
            use_framing: false,
            viewport_rows: 10,
        }
    }

    /// Creates a new test harness with custom settings.
    ///
    /// # Arguments
    ///
    /// * `scenario_name` - Name used for snapshot naming
    /// * `settings` - Custom settings for the view model
    /// * `theme` - Theme to use for rendering
    /// * `viewport_rows` - Number of viewport rows
    pub fn with_settings(
        scenario_name: impl Into<String>,
        settings: Settings,
        theme: Theme,
        viewport_rows: usize,
    ) -> Self {
        let scenario_name = scenario_name.into();
        let autocomplete = Some(Arc::new(AutocompleteDependencies::for_test()));

        let vm = AgentSessionViewModel::new(
            scenario_name.clone(),
            Vec::new(),
            viewport_rows,
            settings.clone(),
            autocomplete,
            theme.clone(),
        );

        Self {
            scenario_name,
            vm,
            settings,
            theme,
            screenshots: HashMap::new(),
            use_framing: false,
            viewport_rows,
        }
    }

    /// Enables framed screenshot capture.
    ///
    /// When enabled, screenshots will include a decorative frame to show
    /// buffer boundaries.
    pub fn with_framing(mut self) -> Self {
        self.use_framing = true;
        self
    }

    /// Sets the viewport rows for the view model.
    pub fn with_viewport_rows(mut self, rows: usize) -> Self {
        self.viewport_rows = rows;
        // Recreate VM with new viewport rows. Use stub autocomplete
        // dependencies (see `new` for the rationale).
        let autocomplete = Some(Arc::new(AutocompleteDependencies::for_test()));
        self.vm = AgentSessionViewModel::new(
            self.scenario_name.clone(),
            Vec::new(),
            rows,
            self.settings.clone(),
            autocomplete,
            self.theme.clone(),
        );
        self
    }

    /// Sets the theme for rendering.
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme.clone();
        // Recreate VM with new theme. Use stub autocomplete dependencies
        // (see `new` for the rationale).
        let autocomplete = Some(Arc::new(AutocompleteDependencies::for_test()));
        self.vm = AgentSessionViewModel::new(
            self.scenario_name.clone(),
            Vec::new(),
            self.viewport_rows,
            self.settings.clone(),
            autocomplete,
            theme,
        );
        self
    }

    /// Returns default test settings with reasonable values.
    pub fn test_settings() -> Settings {
        Settings {
            active_sessions_activity_rows: Some(1000),
            ..Settings::default()
        }
    }

    /// Returns a mutable reference to the view model.
    pub fn vm(&mut self) -> &mut AgentSessionViewModel {
        &mut self.vm
    }

    /// Returns an immutable reference to the view model.
    pub fn vm_ref(&self) -> &AgentSessionViewModel {
        &self.vm
    }

    /// Injects a session event into the view model.
    ///
    /// # Arguments
    ///
    /// * `event` - The SessionEvent to inject
    pub fn inject_event(&mut self, event: &SessionEvent) {
        self.vm.handle_session_event(event);
    }

    /// Injects multiple session events in order.
    ///
    /// # Arguments
    ///
    /// * `events` - Iterator of SessionEvents to inject
    pub fn inject_events<'a>(&mut self, events: impl IntoIterator<Item = &'a SessionEvent>) {
        for event in events {
            self.inject_event(event);
        }
    }

    /// Renders the view model at a specific resolution.
    ///
    /// # Arguments
    ///
    /// * `width` - Terminal width
    /// * `height` - Terminal height
    ///
    /// # Returns
    ///
    /// The rendered Buffer.
    pub fn render_at_resolution(&self, width: u16, height: u16) -> Buffer {
        let mut terminal =
            Terminal::new(TestBackend::new(width, height)).expect("Failed to create test terminal");

        terminal
            .draw(|f| {
                ah_tui::view::agent_session_view::render_agent_session(
                    f,
                    &self.vm,
                    &self.theme,
                    None, // No hit test registry
                )
            })
            .expect("Failed to render");

        terminal.backend().buffer().clone()
    }

    /// Captures a screenshot at the current state.
    ///
    /// This captures the screenshot at all standard resolutions.
    ///
    /// # Arguments
    ///
    /// * `label` - Label/name for this screenshot point
    ///
    /// # Returns
    ///
    /// Reference to the captured MultiResolutionScreenshot.
    pub fn capture_screenshot(&mut self, label: impl Into<String>) -> &MultiResolutionScreenshot {
        let label = label.into();
        let mut multi_res = MultiResolutionScreenshot::new(label.clone());

        for &(width, height) in STANDARD_RESOLUTIONS {
            let buffer = self.render_at_resolution(width, height);

            let raw_content = if self.use_framing {
                capture_screenshot_framed(&buffer)
            } else {
                capture_screenshot(&buffer)
            };

            let normalized_content = normalize_content(&raw_content);

            let screenshot = CapturedScreenshot {
                label: label.clone(),
                raw_content,
                normalized_content,
                framed: self.use_framing,
                resolution: (width, height),
            };

            multi_res.add((width, height), screenshot);
        }

        self.screenshots.insert(label.clone(), multi_res);
        self.screenshots.get(&label).unwrap()
    }

    /// Captures a screenshot at a specific resolution only.
    ///
    /// # Arguments
    ///
    /// * `label` - Label/name for this screenshot
    /// * `width` - Terminal width
    /// * `height` - Terminal height
    ///
    /// # Returns
    ///
    /// The captured screenshot.
    pub fn capture_screenshot_at_resolution(
        &self,
        label: impl Into<String>,
        width: u16,
        height: u16,
    ) -> CapturedScreenshot {
        let label = label.into();
        let buffer = self.render_at_resolution(width, height);

        let raw_content = if self.use_framing {
            capture_screenshot_framed(&buffer)
        } else {
            capture_screenshot(&buffer)
        };

        let normalized_content = normalize_content(&raw_content);

        CapturedScreenshot {
            label,
            raw_content,
            normalized_content,
            framed: self.use_framing,
            resolution: (width, height),
        }
    }

    /// Gets all captured screenshots.
    pub fn screenshots(&self) -> &HashMap<String, MultiResolutionScreenshot> {
        &self.screenshots
    }

    /// Gets a specific captured screenshot by label.
    pub fn get_screenshot(&self, label: &str) -> Option<&MultiResolutionScreenshot> {
        self.screenshots.get(label)
    }

    /// Asserts a screenshot against insta snapshots at all resolutions.
    ///
    /// This method captures and asserts a new screenshot at the current state.
    ///
    /// # Arguments
    ///
    /// * `label` - Label for the snapshot
    pub fn assert_snapshot(&mut self, label: &str) {
        let multi_res = self.capture_screenshot(label);

        for (&resolution, screenshot) in multi_res.screenshots.iter() {
            let name = snapshot_name(label, resolution);
            insta::assert_snapshot!(name, screenshot.normalized_content.clone());
        }
    }

    /// Asserts a screenshot against insta snapshots at all resolutions with theme suffix.
    ///
    /// # Arguments
    ///
    /// * `label` - Label for the snapshot
    /// * `theme_name` - Theme identifier to include in snapshot name
    pub fn assert_snapshot_with_theme(&mut self, label: &str, theme_name: &str) {
        let multi_res = self.capture_screenshot(label);

        for (&resolution, screenshot) in multi_res.screenshots.iter() {
            let name = snapshot_name_with_theme(label, theme_name, resolution);
            insta::assert_snapshot!(name, screenshot.normalized_content.clone());
        }
    }

    /// Asserts a screenshot at a specific resolution only.
    ///
    /// # Arguments
    ///
    /// * `label` - Label for the snapshot
    /// * `resolution` - Resolution to capture at
    pub fn assert_snapshot_at_resolution(&self, label: &str, resolution: (u16, u16)) {
        let screenshot = self.capture_screenshot_at_resolution(label, resolution.0, resolution.1);
        let name = snapshot_name(label, resolution);
        insta::assert_snapshot!(name, screenshot.normalized_content);
    }

    /// Returns the scenario name.
    pub fn scenario_name(&self) -> &str {
        &self.scenario_name
    }

    /// Returns the current theme.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Returns the resolution profiles.
    pub fn resolution_profiles(&self) -> &[ResolutionProfile] {
        RESOLUTION_PROFILES
    }
}

/// Builder for constructing test scenarios with events and screenshots.
///
/// This builder provides a fluent API for setting up test scenarios.
pub struct ScenarioBuilder {
    scenario_name: String,
    events: Vec<SessionEvent>,
    screenshot_points: Vec<(String, usize)>, // (label, after_event_index)
    theme: Theme,
    settings: Settings,
    viewport_rows: usize,
    use_framing: bool,
}

impl ScenarioBuilder {
    /// Creates a new scenario builder.
    pub fn new(scenario_name: impl Into<String>) -> Self {
        Self {
            scenario_name: scenario_name.into(),
            events: Vec::new(),
            screenshot_points: Vec::new(),
            theme: Theme::default(),
            settings: ScreenshotTestHarness::test_settings(),
            viewport_rows: 10,
            use_framing: false,
        }
    }

    /// Adds an event to the scenario.
    pub fn event(mut self, event: SessionEvent) -> Self {
        self.events.push(event);
        self
    }

    /// Adds multiple events to the scenario.
    pub fn events(mut self, events: impl IntoIterator<Item = SessionEvent>) -> Self {
        self.events.extend(events);
        self
    }

    /// Marks a screenshot point after the current events.
    pub fn screenshot(mut self, label: impl Into<String>) -> Self {
        self.screenshot_points.push((label.into(), self.events.len()));
        self
    }

    /// Sets the theme.
    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// Sets the settings.
    pub fn settings(mut self, settings: Settings) -> Self {
        self.settings = settings;
        self
    }

    /// Sets the viewport rows.
    pub fn viewport_rows(mut self, rows: usize) -> Self {
        self.viewport_rows = rows;
        self
    }

    /// Enables framed screenshots.
    pub fn framed(mut self) -> Self {
        self.use_framing = true;
        self
    }

    /// Builds and runs the scenario, returning the harness with captured screenshots.
    pub fn build_and_run(self) -> ScreenshotTestHarness {
        let mut harness = ScreenshotTestHarness::with_settings(
            self.scenario_name,
            self.settings,
            self.theme,
            self.viewport_rows,
        );

        if self.use_framing {
            harness = harness.with_framing();
        }

        // Sort screenshot points by event index
        let mut screenshot_points = self.screenshot_points;
        screenshot_points.sort_by_key(|(_, idx)| *idx);

        // Process events and capture screenshots at the right points
        let mut next_screenshot_idx = 0;
        for (event_idx, event) in self.events.iter().enumerate() {
            // Check if we need to capture screenshots before this event
            while next_screenshot_idx < screenshot_points.len()
                && screenshot_points[next_screenshot_idx].1 == event_idx
            {
                let (label, _) = &screenshot_points[next_screenshot_idx];
                harness.capture_screenshot(label);
                next_screenshot_idx += 1;
            }

            harness.inject_event(event);
        }

        // Capture any remaining screenshots after all events
        while next_screenshot_idx < screenshot_points.len() {
            let (label, _) = &screenshot_points[next_screenshot_idx];
            harness.capture_screenshot(label);
            next_screenshot_idx += 1;
        }

        harness
    }

    /// Builds and runs the scenario, then asserts all screenshots against insta snapshots.
    pub fn build_and_assert(self) {
        let harness = self.build_and_run();

        for (label, multi_res) in harness.screenshots() {
            for (&resolution, screenshot) in multi_res.iter() {
                let name = snapshot_name(label, resolution);
                insta::assert_snapshot!(name, screenshot.normalized_content.clone());
            }
        }
    }
}

/// Runs a test across all standard resolutions with the provided setup function.
///
/// # Arguments
///
/// * `scenario_name` - Name for the test scenario
/// * `setup_fn` - Function that sets up the view model state
/// * `screenshot_label` - Label for the screenshot
///
/// # Example
///
/// ```rust,ignore
/// run_multi_resolution_test("my_test", |harness| {
///     harness.inject_event(&my_event);
/// }, "final_state");
/// ```
pub fn run_multi_resolution_test<F>(scenario_name: &str, setup_fn: F, screenshot_label: &str)
where
    F: FnOnce(&mut ScreenshotTestHarness),
{
    let mut harness = ScreenshotTestHarness::new(scenario_name);
    setup_fn(&mut harness);
    harness.assert_snapshot(screenshot_label);
}

/// Runs a test across all standard resolutions and all standard themes.
///
/// # Arguments
///
/// * `scenario_name` - Name for the test scenario
/// * `setup_fn` - Function that sets up the view model state
/// * `screenshot_label` - Label for the screenshot
pub fn run_multi_resolution_multi_theme_test<F>(
    scenario_name: &str,
    setup_fn: F,
    screenshot_label: &str,
) where
    F: Fn(&mut ScreenshotTestHarness),
{
    // Test with default theme
    let mut harness = ScreenshotTestHarness::new(scenario_name).with_theme(Theme::default());
    setup_fn(&mut harness);
    harness.assert_snapshot_with_theme(screenshot_label, "default");

    // Test with high contrast theme
    let mut harness = ScreenshotTestHarness::new(scenario_name).with_theme(Theme::high_contrast());
    setup_fn(&mut harness);
    harness.assert_snapshot_with_theme(screenshot_label, "high_contrast");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::task::ToolStatus;
    use chrono::Utc;
    use serde_json::json;

    #[test]
    fn test_harness_creation() {
        let harness = ScreenshotTestHarness::new("test_scenario");
        assert_eq!(harness.scenario_name(), "test_scenario");
    }

    #[test]
    fn test_harness_with_framing() {
        let harness = ScreenshotTestHarness::new("test_scenario").with_framing();
        assert!(harness.use_framing);
    }

    #[test]
    fn test_event_injection() {
        let mut harness = ScreenshotTestHarness::new("test_scenario");

        let event = SessionEvent::Thought {
            thought: "Test thought".into(),
            reasoning: None,
            ts: Utc::now(),
        };

        harness.inject_event(&event);
        // The event should be processed by the view model
        // We can verify by checking that the view model has content
    }

    #[test]
    fn test_render_at_resolution() {
        let harness = ScreenshotTestHarness::new("test_scenario");
        let buffer = harness.render_at_resolution(80, 24);

        assert_eq!(buffer.area().width, 80);
        assert_eq!(buffer.area().height, 24);
    }

    #[test]
    fn test_capture_screenshot() {
        let mut harness = ScreenshotTestHarness::new("test_scenario");
        let multi_res = harness.capture_screenshot("initial");

        // Should have captured at all standard resolutions
        assert_eq!(multi_res.screenshots.len(), STANDARD_RESOLUTIONS.len());

        for &resolution in STANDARD_RESOLUTIONS {
            assert!(multi_res.get(resolution).is_some());
        }
    }

    #[test]
    fn test_scenario_builder_basic() {
        let harness = ScenarioBuilder::new("builder_test")
            .event(SessionEvent::Thought {
                thought: "First thought".into(),
                reasoning: None,
                ts: Utc::now(),
            })
            .screenshot("after_thought")
            .event(SessionEvent::ToolUse {
                tool_name: "test_tool".into(),
                tool_execution_id: "exec1".into(),
                tool_args: json!({}),
                status: ToolStatus::Started,
                ts: Utc::now(),
            })
            .screenshot("after_tool")
            .build_and_run();

        // Should have captured two screenshots
        assert_eq!(harness.screenshots().len(), 2);
        assert!(harness.get_screenshot("after_thought").is_some());
        assert!(harness.get_screenshot("after_tool").is_some());
    }

    #[test]
    fn test_scenario_builder_with_theme() {
        let harness = ScenarioBuilder::new("themed_test")
            .theme(Theme::high_contrast())
            .screenshot("initial")
            .build_and_run();

        assert!(harness.get_screenshot("initial").is_some());
    }

    #[test]
    fn test_captured_screenshot_normalization() {
        let mut harness = ScreenshotTestHarness::new("normalization_test");

        // Inject an event that might produce timestamps
        harness.inject_event(&SessionEvent::Thought {
            thought: "Processing...".into(),
            reasoning: None,
            ts: Utc::now(),
        });

        let screenshot = harness.capture_screenshot_at_resolution("test", 80, 24);

        // Normalized content should exist
        assert!(!screenshot.normalized_content.is_empty());
    }

    #[test]
    fn test_multi_resolution_screenshot_iteration() {
        let mut multi_res = MultiResolutionScreenshot::new("test");

        for &(width, height) in STANDARD_RESOLUTIONS {
            multi_res.add(
                (width, height),
                CapturedScreenshot {
                    label: "test".into(),
                    raw_content: "content".into(),
                    normalized_content: "content".into(),
                    framed: false,
                    resolution: (width, height),
                },
            );
        }

        let mut count = 0;
        for (_, _) in multi_res.iter() {
            count += 1;
        }

        assert_eq!(count, STANDARD_RESOLUTIONS.len());
    }
}
