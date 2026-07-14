// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario-driven test runner for TUI tests.
//!
//! This module provides a `ScenarioRunner` that executes test scenarios against
//! the `AgentSessionViewModel`, enabling declarative, reproducible TUI tests with:
//!
//! - SSE event injection
//! - Key input simulation
//! - Time advancement (via tokio fake time)
//! - ViewModel state assertions
//! - Golden file snapshot comparison
//!
//! ## Usage
//!
//! ```rust,ignore
//! use ah_test_scenarios::{Scenario, ScenarioBuilder, VmAssertion, Step};
//!
//! #[tokio::test(start_paused = true)]
//! async fn test_command_flow() {
//!     let scenario = ScenarioBuilder::new("command_flow")
//!         .terminal(80, 24)
//!         .advance_ms(100)
//!         .assert(vec![VmAssertion::ActivityRowCount(2)])
//!         .snapshot("after_tool_start")
//!         .build()
//!         .unwrap();
//!
//!     let mut runner = ScenarioRunner::new(scenario);
//!     runner.inject_core_event(SessionEvent::ToolUse { ... });
//!     runner.run().await.unwrap();
//! }
//! ```

use ah_core::SessionEvent;
use ah_recorder::TerminalState;
use ah_test_scenarios::{Scenario, ScenarioError, Step, VmAssertion};
use ah_tui::clock::ManualClock;
use ah_tui::golden::{DualView, GoldenManager};
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionViewModel, FocusArea};
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    GutterConfig, SessionViewerMode, SessionViewerViewModel,
};
use ah_tui::view_model::task_execution::AgentActivityRow;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// Configuration for the scenario runner.
#[derive(Debug, Clone)]
pub struct ScenarioRunnerConfig {
    /// Directory for storing golden files.
    pub goldens_dir: PathBuf,
    /// Whether to update golden files on mismatch (for updating snapshots).
    pub update_goldens: bool,
    /// Default theme to use for rendering.
    pub theme: Theme,
}

impl Default for ScenarioRunnerConfig {
    fn default() -> Self {
        Self {
            goldens_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests")
                .join("__goldens__"),
            update_goldens: std::env::var("UPDATE_GOLDENS").is_ok(),
            theme: Theme::default(),
        }
    }
}

/// Result of running a scenario.
#[derive(Debug)]
pub struct ScenarioResult {
    /// The scenario name.
    pub name: String,
    /// Number of steps executed.
    pub steps_executed: usize,
    /// Snapshots taken during execution.
    pub snapshots: HashMap<String, String>,
    /// Whether all assertions passed.
    pub all_assertions_passed: bool,
}

/// Executes test scenarios against AgentSessionViewModel.
///
/// The runner processes scenario steps sequentially, maintaining a view model
/// that is updated based on SSE events, key inputs, and time advancement.
pub struct ScenarioRunner {
    scenario: Scenario,
    config: ScenarioRunnerConfig,
    vm: AgentSessionViewModel,
    snapshots: HashMap<String, String>,
    /// Pre-loaded events to inject at specific steps.
    /// Maps step index to events to inject before that step.
    pending_events: HashMap<usize, Vec<SessionEvent>>,
    /// Current step index for event injection.
    current_step: usize,
    /// Deterministic clock shared with the view model. Advanced in lockstep
    /// with `tokio::time::advance(..)` on every `Step::AdvanceMs`, so
    /// `start_time`/`end_time` captures and `render_now` all see the same
    /// virtual time. Without this, the rendered ToolUse elapsed-time
    /// control segment ("00:00") would flicker to "00:01" whenever real
    /// wall-clock between event injection and snapshot exceeds one second.
    clock: Arc<ManualClock>,
}

impl ScenarioRunner {
    /// Create a new scenario runner with default configuration.
    pub fn new(scenario: Scenario) -> Self {
        Self::with_config(scenario, ScenarioRunnerConfig::default())
    }

    /// Create a new scenario runner with custom configuration.
    pub fn with_config(scenario: Scenario, config: ScenarioRunnerConfig) -> Self {
        let (_width, height) = scenario.terminal_size();
        let viewport_rows = height as usize;

        let settings = Settings {
            active_sessions_activity_rows: Some(1000),
            ..Settings::default()
        };

        let mut vm = AgentSessionViewModel::new(
            scenario.name.clone(),
            Vec::new(),
            viewport_rows,
            settings,
            None,
            config.theme.clone(),
        );

        // Install the deterministic clock BEFORE any event injection so
        // `start_time` captures share the same epoch with `render_now`.
        let clock = Arc::new(ManualClock::new());
        vm.set_clock(clock.clone());

        Self {
            scenario,
            config,
            vm,
            snapshots: HashMap::new(),
            pending_events: HashMap::new(),
            current_step: 0,
            clock,
        }
    }

    /// Inject a core SessionEvent to be processed before running the scenario.
    ///
    /// Events are injected in order and processed immediately.
    pub fn inject_event(&mut self, event: SessionEvent) {
        self.vm.handle_session_event(&event);
    }

    /// Schedule an event to be injected at a specific step index.
    pub fn schedule_event_at_step(&mut self, step_index: usize, event: SessionEvent) {
        self.pending_events.entry(step_index).or_default().push(event);
    }

    /// Run the scenario and return the result.
    ///
    /// This should be called within a `#[tokio::test(start_paused = true)]` test
    /// to enable fake time control.
    pub async fn run(mut self) -> Result<ScenarioResult, ScenarioError> {
        let mut steps_executed = 0;

        // Clone steps to avoid borrow issues
        let steps: Vec<Step> = self.scenario.steps.clone();

        for (index, step) in steps.iter().enumerate() {
            self.current_step = index;

            // Process any pending events for this step
            if let Some(events) = self.pending_events.remove(&index) {
                for event in events {
                    self.vm.handle_session_event(&event);
                }
            }

            self.execute_step(index, step).await?;
            steps_executed += 1;
        }

        Ok(ScenarioResult {
            name: self.scenario.name.clone(),
            steps_executed,
            snapshots: self.snapshots,
            all_assertions_passed: true,
        })
    }

    /// Execute a single step in the scenario.
    async fn execute_step(&mut self, index: usize, step: &Step) -> Result<(), ScenarioError> {
        match step {
            Step::AdvanceMs { ms } => {
                let dur = Duration::from_millis(*ms);
                // Keep the manual clock in lockstep with tokio's virtual time
                // so any rendering during this step sees consistent elapsed.
                self.clock.advance(dur);
                tokio::time::advance(dur).await;
            }

            Step::Key { key, modifiers } => {
                let key_event = parse_key_event(key, modifiers.as_ref())?;
                self.vm.handle_key_with_minor_modes(key_event);
            }

            Step::Sse { event: _event } => {
                // SSE events from JSON are not directly supported.
                // Use inject_event() or schedule_event_at_step() instead.
                // This is a no-op for now; the test should use the programmatic API.
                tracing::warn!(
                    "Step {}: SSE step from JSON not supported. Use inject_event() instead.",
                    index
                );
            }

            Step::AssertVm { focus, selected } => {
                // Legacy assertion format
                if let Some(expected_focus) = focus {
                    let actual_focus = format_focus_area(self.vm.focus());
                    if &actual_focus != expected_focus {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: focus mismatch. Expected '{}', got '{}'",
                            index, expected_focus, actual_focus
                        )));
                    }
                }

                if let Some(expected_selected) = selected {
                    if self.vm.selected() != Some(*expected_selected) {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: selected mismatch. Expected {:?}, got {:?}",
                            index,
                            Some(*expected_selected),
                            self.vm.selected()
                        )));
                    }
                }
            }

            Step::Assert { assertions } => {
                for assertion in assertions {
                    self.evaluate_assertion(index, assertion)?;
                }
            }

            Step::Snapshot { name } => {
                let (width, height) = self.scenario.terminal_size();
                let ascii = self.render_to_ascii(width, height);
                self.snapshots.insert(name.clone(), ascii.clone());
                self.compare_golden(name, &ascii)?;
            }

            Step::WaitFor {
                condition,
                timeout_ms,
            } => {
                self.wait_for_condition(condition, *timeout_ms).await?;
            }

            Step::Comment { text: _ } => {
                // Comments are no-ops, just for documentation
            }
        }

        Ok(())
    }

    /// Evaluate a single ViewModel assertion.
    fn evaluate_assertion(
        &self,
        step_index: usize,
        assertion: &VmAssertion,
    ) -> Result<(), ScenarioError> {
        match assertion {
            VmAssertion::ActivityRowCount(expected) => {
                let actual = self.vm.activity().len();
                if actual != *expected {
                    return Err(ScenarioError::AssertionFailed(format!(
                        "Step {}: ActivityRowCount mismatch. Expected {}, got {}",
                        step_index, expected, actual
                    )));
                }
            }

            VmAssertion::Focus(expected) => {
                let actual = format_focus_area(self.vm.focus());
                if &actual != expected {
                    return Err(ScenarioError::AssertionFailed(format!(
                        "Step {}: Focus mismatch. Expected '{}', got '{}'",
                        step_index, expected, actual
                    )));
                }
            }

            VmAssertion::Selected(expected) => {
                if self.vm.selected() != *expected {
                    return Err(ScenarioError::AssertionFailed(format!(
                        "Step {}: Selected mismatch. Expected {:?}, got {:?}",
                        step_index,
                        expected,
                        self.vm.selected()
                    )));
                }
            }

            VmAssertion::ActivityRow {
                index,
                row_type,
                contains_text,
                status,
            } => {
                let activity = self.vm.activity();
                if *index >= activity.len() {
                    return Err(ScenarioError::AssertionFailed(format!(
                        "Step {}: ActivityRow index {} out of bounds (len={})",
                        step_index,
                        index,
                        activity.len()
                    )));
                }

                let row = &activity[*index];

                if let Some(expected_type) = row_type {
                    let actual_type = activity_row_type_name(row);
                    if &actual_type != expected_type {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: ActivityRow[{}] type mismatch. Expected '{}', got '{}'",
                            step_index, index, expected_type, actual_type
                        )));
                    }
                }

                if let Some(text) = contains_text {
                    let row_text = activity_row_text(row);
                    if !row_text.contains(text) {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: ActivityRow[{}] doesn't contain '{}'. Actual: '{}'",
                            step_index, index, text, row_text
                        )));
                    }
                }

                if let Some(expected_status) = status {
                    let actual_status = activity_row_status(row);
                    if let Some(actual) = actual_status {
                        if &actual != expected_status {
                            return Err(ScenarioError::AssertionFailed(format!(
                                "Step {}: ActivityRow[{}] status mismatch. Expected '{}', got '{}'",
                                step_index, index, expected_status, actual
                            )));
                        }
                    } else {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: ActivityRow[{}] has no status, expected '{}'",
                            step_index, index, expected_status
                        )));
                    }
                }
            }

            VmAssertion::HeroCard {
                visible,
                title_contains,
            } => {
                // The hero card is the last activity row
                let has_hero = !self.vm.activity().is_empty();

                if let Some(expected_visible) = visible {
                    if has_hero != *expected_visible {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: HeroCard visibility mismatch. Expected {}, got {}",
                            step_index, expected_visible, has_hero
                        )));
                    }
                }

                if let Some(title) = title_contains {
                    if !has_hero {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: HeroCard title assertion requires visible hero card",
                            step_index
                        )));
                    }
                    let hero_row = self.vm.activity().last().unwrap();
                    let hero_text = activity_row_text(hero_row);
                    if !hero_text.contains(title) {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: HeroCard title doesn't contain '{}'. Actual: '{}'",
                            step_index, title, hero_text
                        )));
                    }
                }
            }

            VmAssertion::TokenUsage {
                input_min,
                output_min,
            } => {
                // Token usage is not directly exposed in AgentSessionViewModel
                // This would require extending the ViewModel or using a different assertion
                if input_min.is_some() || output_min.is_some() {
                    // Skip for now - token usage assertions require ViewModel extension
                    tracing::warn!(
                        "Step {}: TokenUsage assertions not yet implemented",
                        step_index
                    );
                }
            }

            VmAssertion::BufferContains { text, at_line } => {
                let (width, height) = self.scenario.terminal_size();
                let buffer = self.render_buffer(width, height);

                if let Some(line) = at_line {
                    let line_text = buffer_line_text(&buffer, *line);
                    if !line_text.contains(text) {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: Buffer line {} doesn't contain '{}'. Actual: '{}'",
                            step_index, line, text, line_text
                        )));
                    }
                } else {
                    let found = find_text_in_buffer(&buffer, text);
                    if !found {
                        return Err(ScenarioError::AssertionFailed(format!(
                            "Step {}: Buffer doesn't contain '{}'",
                            step_index, text
                        )));
                    }
                }
            }

            VmAssertion::BufferNotContains(text) => {
                let (width, height) = self.scenario.terminal_size();
                let buffer = self.render_buffer(width, height);
                let found = find_text_in_buffer(&buffer, text);
                if found {
                    return Err(ScenarioError::AssertionFailed(format!(
                        "Step {}: Buffer unexpectedly contains '{}'",
                        step_index, text
                    )));
                }
            }

            VmAssertion::Custom(data) => {
                // Custom assertions are extensible - log for now
                tracing::debug!(
                    "Step {}: Custom assertion with data: {:?}",
                    step_index,
                    data
                );
            }
        }

        Ok(())
    }

    /// Wait for a condition to become true, with timeout.
    async fn wait_for_condition(
        &mut self,
        condition: &str,
        timeout_ms: u64,
    ) -> Result<(), ScenarioError> {
        // For now, just advance time and check condition
        // In a real implementation, this would poll until condition is met
        let dur = Duration::from_millis(timeout_ms);
        self.clock.advance(dur);
        tokio::time::advance(dur).await;

        // Evaluate condition
        match condition {
            "hero_visible" => {
                if self.vm.activity().is_empty() {
                    return Err(ScenarioError::AssertionFailed(format!(
                        "WaitFor condition '{}' timed out after {}ms",
                        condition, timeout_ms
                    )));
                }
            }
            _ => {
                // Try to parse "activity_count >= N" or "focus == X"
                if condition.starts_with("activity_count >= ") {
                    if let Some(n_str) = condition.strip_prefix("activity_count >= ") {
                        if let Ok(n) = n_str.parse::<usize>() {
                            if self.vm.activity().len() < n {
                                return Err(ScenarioError::AssertionFailed(format!(
                                    "WaitFor condition '{}' timed out after {}ms (actual: {})",
                                    condition,
                                    timeout_ms,
                                    self.vm.activity().len()
                                )));
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Render the current ViewModel state to a buffer.
    fn render_buffer(&self, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                ah_tui::view::agent_session_view::render_agent_session(
                    f,
                    &self.vm,
                    &self.config.theme,
                    None,
                )
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// Render to ASCII with frame (for snapshot comparison).
    fn render_to_ascii(&self, width: u16, height: u16) -> String {
        let buffer = self.render_buffer(width, height);
        buffer_to_framed_ascii(&buffer)
    }

    /// Compare rendered output with golden file, optionally updating it.
    fn compare_golden(&self, name: &str, actual: &str) -> Result<(), ScenarioError> {
        let scenario_name = sanitize_filename(&self.scenario.name);
        let golden_path =
            self.config.goldens_dir.join(&scenario_name).join(format!("{}.txt", name));

        // Ensure parent directory exists
        if let Some(parent) = golden_path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        if golden_path.exists() {
            let expected_raw = fs::read_to_string(&golden_path).map_err(|e| {
                ScenarioError::Io(std::io::Error::other(format!(
                    "Failed to read golden file: {}",
                    e
                )))
            })?;

            // Normalize line endings for cross-platform comparison.
            // Golden files may have \r\n (due to git autocrlf on Windows) while
            // buffer_to_framed_ascii always produces \n.
            let expected = expected_raw.replace("\r\n", "\n");
            let actual_normalized = actual.replace("\r\n", "\n");

            if actual_normalized != expected {
                if self.config.update_goldens {
                    fs::write(&golden_path, actual).map_err(ScenarioError::Io)?;
                    tracing::info!("Updated golden file: {:?}", golden_path);
                } else {
                    // Write actual output to a .new file for comparison
                    let new_path = golden_path.with_extension("txt.new");
                    let _ = fs::write(&new_path, actual);

                    return Err(ScenarioError::GoldenMismatch {
                        name: name.to_string(),
                        expected_lines: expected.lines().count(),
                        actual_lines: actual.lines().count(),
                    });
                }
            }
        } else {
            // No golden file exists - create it
            fs::write(&golden_path, actual).map_err(ScenarioError::Io)?;
            tracing::info!("Created golden file: {:?}", golden_path);
        }

        Ok(())
    }

    /// Get a reference to the current ViewModel state (for advanced assertions).
    pub fn vm(&self) -> &AgentSessionViewModel {
        &self.vm
    }

    /// Get a mutable reference to the ViewModel (for direct manipulation in tests).
    pub fn vm_mut(&mut self) -> &mut AgentSessionViewModel {
        &mut self.vm
    }
}

// --- Helper functions ---

/// Parse a key string and modifiers into a KeyEvent.
fn parse_key_event(key: &str, modifiers: Option<&Vec<String>>) -> Result<KeyEvent, ScenarioError> {
    let key_code = match key.to_lowercase().as_str() {
        "enter" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "insert" => KeyCode::Insert,
        "f1" => KeyCode::F(1),
        "f2" => KeyCode::F(2),
        "f3" => KeyCode::F(3),
        "f4" => KeyCode::F(4),
        "f5" => KeyCode::F(5),
        "f6" => KeyCode::F(6),
        "f7" => KeyCode::F(7),
        "f8" => KeyCode::F(8),
        "f9" => KeyCode::F(9),
        "f10" => KeyCode::F(10),
        "f11" => KeyCode::F(11),
        "f12" => KeyCode::F(12),
        "space" => KeyCode::Char(' '),
        s if s.len() == 1 => KeyCode::Char(s.chars().next().unwrap()),
        _ => return Err(ScenarioError::Validation(format!("Unknown key: '{}'", key))),
    };

    let mut key_modifiers = KeyModifiers::NONE;
    if let Some(mods) = modifiers {
        for m in mods {
            match m.to_lowercase().as_str() {
                "ctrl" | "control" => key_modifiers |= KeyModifiers::CONTROL,
                "alt" => key_modifiers |= KeyModifiers::ALT,
                "shift" => key_modifiers |= KeyModifiers::SHIFT,
                "meta" | "super" | "cmd" => key_modifiers |= KeyModifiers::META,
                _ => {
                    return Err(ScenarioError::Validation(format!(
                        "Unknown modifier: '{}'",
                        m
                    )));
                }
            }
        }
    }

    Ok(KeyEvent::new(key_code, key_modifiers))
}

/// Format a FocusArea as a string for comparison.
fn format_focus_area(focus: FocusArea) -> String {
    match focus {
        FocusArea::Timeline => "timeline".to_string(),
        FocusArea::Control(ctrl) => format!("control:{:?}", ctrl).to_lowercase(),
        FocusArea::Instructions => "instructions".to_string(),
    }
}

/// Get the type name of an activity row.
fn activity_row_type_name(row: &AgentActivityRow) -> String {
    match row {
        AgentActivityRow::AgentThought { .. } => "thought".to_string(),
        AgentActivityRow::AgentEdit { .. } => "edit".to_string(),
        AgentActivityRow::AgentRead { .. } => "read".to_string(),
        AgentActivityRow::AgentDeleted { .. } => "deleted".to_string(),
        AgentActivityRow::UserInput { .. } => "user_input".to_string(),
        AgentActivityRow::ToolUse { .. } => "tool_use".to_string(),
        AgentActivityRow::Plan { .. } => "plan".to_string(),
        AgentActivityRow::AgentQuestion(_) => "agent_question".to_string(),
    }
}

/// Extract text content from an activity row for text matching.
fn activity_row_text(row: &AgentActivityRow) -> String {
    match row {
        AgentActivityRow::AgentThought { thought } => thought.clone(),
        AgentActivityRow::AgentEdit {
            file_path,
            description,
            ..
        } => format!("{} {}", file_path, description.as_deref().unwrap_or("")),
        AgentActivityRow::AgentRead { file_path, range } => {
            format!("{} {}", file_path, range.as_deref().unwrap_or(""))
        }
        AgentActivityRow::AgentDeleted { file_path, .. } => file_path.clone(),
        AgentActivityRow::UserInput { content, .. } => content.clone(),
        AgentActivityRow::ToolUse {
            tool_name,
            last_line,
            ..
        } => format!("{} {}", tool_name, last_line.as_deref().unwrap_or("")),
        AgentActivityRow::Plan { entries, .. } => {
            entries.iter().map(|e| e.content.as_str()).collect::<Vec<_>>().join(", ")
        }
        AgentActivityRow::AgentQuestion(q) => {
            let opts = q.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>().join(", ");
            format!("{} {}", q.prompt, opts)
        }
    }
}

/// Extract status from an activity row if applicable.
fn activity_row_status(row: &AgentActivityRow) -> Option<String> {
    match row {
        AgentActivityRow::ToolUse { status, .. } => Some(format!("{:?}", status).to_lowercase()),
        _ => None,
    }
}

/// Convert a buffer to ASCII with a frame around it.
fn buffer_to_framed_ascii(buffer: &Buffer) -> String {
    let w = buffer.area().width as usize;
    let h = buffer.area().height as usize;
    let mut ascii = String::new();

    // Top border
    ascii.push('\u{2554}'); // ╔
    ascii.push_str(&"\u{2550}".repeat(w)); // ═
    ascii.push('\u{2557}'); // ╗
    ascii.push('\n');

    // Content lines
    for y in 0..h {
        ascii.push('\u{2551}'); // ║
        for x in 0..w {
            let cell = buffer.cell((x as u16, y as u16)).unwrap();
            ascii.push(cell.symbol().chars().next().unwrap_or(' '));
        }
        ascii.push('\u{2551}'); // ║
        ascii.push('\n');
    }

    // Bottom border
    ascii.push('\u{255A}'); // ╚
    ascii.push_str(&"\u{2550}".repeat(w)); // ═
    ascii.push('\u{255D}'); // ╝
    ascii.push('\n');

    ascii
}

/// Extract text from a specific line of the buffer.
fn buffer_line_text(buffer: &Buffer, line: u16) -> String {
    if line >= buffer.area().height {
        return String::new();
    }

    let mut text = String::new();
    for x in 0..buffer.area().width {
        let cell = buffer.cell((x, line)).unwrap();
        text.push(cell.symbol().chars().next().unwrap_or(' '));
    }
    text
}

/// Find text anywhere in the buffer.
fn find_text_in_buffer(buffer: &Buffer, needle: &str) -> bool {
    for y in 0..buffer.area().height {
        let line = buffer_line_text(buffer, y);
        if line.contains(needle) {
            return true;
        }
    }
    false
}

/// Sanitize a string to be used as a filename.
fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

// --- Event creation helpers ---

/// Create a Thought event for testing.
pub fn thought_event(thought: &str) -> SessionEvent {
    SessionEvent::Thought {
        thought: thought.to_string(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }
}

/// Create a ToolUse event for testing.
pub fn tool_use_event(tool_name: &str, execution_id: &str) -> SessionEvent {
    SessionEvent::ToolUse {
        tool_name: tool_name.to_string(),
        tool_args: serde_json::Value::Object(serde_json::Map::new()),
        tool_execution_id: execution_id.to_string(),
        status: ah_domain_types::ToolStatus::Started,
        ts: chrono::Utc::now(),
    }
}

/// Create a ToolResult event for testing.
#[allow(dead_code)]
pub fn tool_result_event(execution_id: &str, output: &str, success: bool) -> SessionEvent {
    SessionEvent::ToolResult {
        tool_name: "tool".to_string(),
        tool_output: output.to_string(),
        tool_execution_id: execution_id.to_string(),
        status: if success {
            ah_domain_types::ToolStatus::Completed
        } else {
            ah_domain_types::ToolStatus::Failed
        },
        ts: chrono::Utc::now(),
    }
}

/// Create a UserInput event for testing.
pub fn user_input_event(author: &str, content: &str) -> SessionEvent {
    SessionEvent::UserInput {
        author: author.to_string(),
        content: content.to_string(),
        ts: chrono::Utc::now(),
    }
}

/// Create a FileEdit event for testing.
pub fn file_edit_event(
    file_path: &str,
    lines_added: usize,
    lines_removed: usize,
    description: Option<&str>,
) -> SessionEvent {
    SessionEvent::FileEdit {
        file_path: file_path.to_string(),
        lines_added,
        lines_removed,
        description: description.map(|s| s.to_string()),
        ts: chrono::Utc::now(),
    }
}

/// Create a CommandStart event for testing.
pub fn command_start_event(
    execution_id: &str,
    executable: &str,
    args: &[&str],
    pid: u32,
) -> SessionEvent {
    SessionEvent::CommandStart {
        execution_id: execution_id.to_string(),
        executable: executable.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        pid,
        parent_pid: None,
        cwd: Some("/workspace".to_string()),
        ts: chrono::Utc::now(),
    }
}

/// Create a CommandChunk event for testing.
pub fn command_chunk_event(execution_id: &str, data: &[u8], is_stderr: bool) -> SessionEvent {
    SessionEvent::CommandChunk {
        execution_id: execution_id.to_string(),
        data: data.to_vec(),
        is_stderr,
        ts: chrono::Utc::now(),
    }
}

/// Create a CommandEnd event for testing.
pub fn command_end_event(
    execution_id: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
) -> SessionEvent {
    SessionEvent::CommandEnd {
        execution_id: execution_id.to_string(),
        exit_code,
        signal,
        ts: chrono::Utc::now(),
    }
}

// ===========================================================================
// M7: Dual-UI golden snapshot parity capture
// ===========================================================================
//
// `DualScenarioRunner` extends the scenario-driven session model so a single
// session renders BOTH UIs from the *same shared state* at each labeled
// snapshot moment and captures two goldens per moment:
//
//   __goldens__/<scenario>/<step>.native.golden     ← native vt100 SessionViewer
//   __goldens__/<scenario>/<step>.activity.golden    ← Agent Activity timeline
//
// The shared state is the M2 [`SwitchableSession`], which co-owns both view
// models (the native `SessionViewerViewModel` over a vt100 `TerminalState`, and
// the structured `AgentSessionViewModel`). One event stream feeds both: every
// `SessionEvent` folds into the Activity model, and its terminal-transcript
// bytes are appended to the native `TerminalState` — exactly the two artifacts a
// real recorder produces (RecData + RecAgentEvent). At a snapshot moment neither
// model is advanced between the two renders, so both goldens are guaranteed to
// reflect the identical event/terminal prefix — the same moment in time — which
// is what makes them reviewable for parity (does the Activity UI omit anything
// the native terminal shows?).

/// Native-only startup banner seeded onto the vt100 screen's first (off-screen)
/// grid line so recorded output renders on visible lines under auto-follow.
const NATIVE_STARTUP_BANNER: &str = "● agent session ready\r\n";

/// A no-op [`TerminalModeSwitch`] used to flip the rendered view between the two
/// primary UIs during a dual capture without touching a real terminal. The
/// capture only reads the two view models' renders; no alternate-screen/mouse
/// reconfiguration is meaningful against a `TestBackend`.
struct NoopModeSwitch;

impl TerminalModeSwitch for NoopModeSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

/// The two goldens captured for one snapshot moment.
#[derive(Debug, Clone)]
pub struct DualSnapshot {
    /// The native vt100 SessionViewer render (framed ASCII).
    pub native: String,
    /// The Agent Activity timeline render (framed ASCII).
    pub activity: String,
}

/// Drives a single scenario-driven session and captures paired native/activity
/// goldens from the same shared [`SwitchableSession`] state at each moment.
pub struct DualScenarioRunner {
    scenario_name: String,
    session: SwitchableSession,
    width: u16,
    height: u16,
    goldens: GoldenManager,
}

impl DualScenarioRunner {
    /// Build a dual-capture runner for a scenario. The native view uses
    /// `LiveRecording` mode (task-entry hidden) so the golden focuses on the raw
    /// terminal transcript that the Activity UI is compared against. A
    /// [`ManualClock`] pins the Activity model's elapsed-time rendering so both
    /// goldens are deterministic.
    pub fn new(scenario_name: impl Into<String>, width: u16, height: u16) -> Self {
        let scenario_name = scenario_name.into();

        let native = build_native_view_model(&scenario_name, width, height);

        let mut activity = AgentSessionViewModel::new(
            scenario_name.clone(),
            Vec::new(),
            height.saturating_sub(1) as usize,
            Settings {
                active_sessions_activity_rows: Some(1000),
                ..Settings::default()
            },
            None,
            Theme::default(),
        );
        // Deterministic clock BEFORE any event injection, mirroring ScenarioRunner.
        activity.set_clock(Arc::new(ManualClock::new()));

        let mut session = SwitchableSession::new(
            ActiveUi::Native,
            native,
            activity,
            dual_native_config(),
            dual_activity_config(),
            Settings::default(),
            Theme::default(),
        );

        // Seed the native vt100 screen with a startup banner. The auto-follow
        // native viewer renders the last (screen-height − 1) grid rows, so the
        // very first grid line is off the top of the visible viewport; the banner
        // occupies that always-off-screen line 0 so subsequent recorded output
        // renders on visible lines. (Activity is unaffected — this is a
        // native-only PTY line, exactly like a real agent's startup banner.)
        session.feed_pty_bytes(NATIVE_STARTUP_BANNER.as_bytes());

        Self {
            scenario_name,
            session,
            width,
            height,
            goldens: GoldenManager::new(std::env::var("UPDATE_GOLDENS").is_ok()),
        }
    }

    /// Feed one `SessionEvent` into the shared session: it folds into the Agent
    /// Activity model AND, when the event has a terminal representation, its
    /// transcript bytes are appended to the native `TerminalState`. This is the
    /// single event stream that drives both views.
    pub fn feed_event(&mut self, event: &SessionEvent) {
        self.session.feed_session_event(event);
        if let Some(bytes) = terminal_bytes_for_event(event) {
            self.session.feed_pty_bytes(&bytes);
        }
    }

    /// Capture BOTH views from the current shared state at this labeled moment,
    /// writing/comparing `<step>.native.golden` and `<step>.activity.golden`.
    ///
    /// Both renders read the SAME `SwitchableSession` with no feed in between, so
    /// they are guaranteed to be of the identical moment. Returns the two
    /// rendered strings for further in-test parity assertions.
    pub fn snapshot(&mut self, step: &str) -> DualSnapshot {
        let mut sw = NoopModeSwitch;
        let prev = self.session.active();

        // Render the native vt100 SessionViewer view.
        self.session.set_active(ActiveUi::Native, &mut sw).expect("set native active");
        let mut nterm = Terminal::new(TestBackend::new(self.width, self.height)).unwrap();
        self.session.render(&mut nterm).expect("render native");
        let native = buffer_to_framed_ascii(nterm.backend().buffer());

        // Render the Agent Activity view from the SAME session state.
        self.session
            .set_active(ActiveUi::Activity, &mut sw)
            .expect("set activity active");
        let mut aterm = Terminal::new(TestBackend::new(self.width, self.height)).unwrap();
        self.session.render(&mut aterm).expect("render activity");
        let activity = buffer_to_framed_ascii(aterm.backend().buffer());

        // Restore the originally-active view so capture is side-effect free.
        self.session.set_active(prev, &mut sw).expect("restore active");

        self.goldens
            .compare_dual_golden(&self.scenario_name, step, DualView::Native, &native)
            .unwrap_or_else(|e| panic!("native golden mismatch: {e}"));
        self.goldens
            .compare_dual_golden(&self.scenario_name, step, DualView::Activity, &activity)
            .unwrap_or_else(|e| panic!("activity golden mismatch: {e}"));

        DualSnapshot { native, activity }
    }

    /// The absolute path of a captured golden (for existence assertions).
    pub fn golden_path(&self, step: &str, view: DualView) -> PathBuf {
        self.goldens.base_dir_for_tests().join(&self.scenario_name).join(format!(
            "{}.{}.golden",
            step,
            view.suffix()
        ))
    }
}

/// Terminal-mode config for the native half of the dual capture (mirrors the
/// production native viewer: alternate screen + mouse + bracketed paste).
fn dual_native_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: true,
        mouse_capture: true,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

/// Terminal-mode config for the Activity half (no alternate screen, matching the
/// activity playback that keeps native scrollback).
fn dual_activity_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

/// Build a native `SessionViewerViewModel` backed by a fresh vt100
/// `TerminalState` for the dual capture. Uses `LiveRecording` mode so the
/// task-entry draft card is hidden and the golden is the raw terminal transcript.
fn build_native_view_model(name: &str, width: u16, height: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: Settings::default(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        name,
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        GutterConfig::default(),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

/// The terminal-transcript byte representation of a `SessionEvent` — what a CLI
/// agent prints to its PTY as it works. This is the native-view side of the
/// single shared event stream; every returned line is CRLF-terminated so the
/// vt100 parser advances cleanly. Events without a natural terminal line (e.g.
/// tool-use bookkeeping already covered by CommandStart/Chunk) return `None`.
fn terminal_bytes_for_event(event: &SessionEvent) -> Option<Vec<u8>> {
    let line = match event {
        SessionEvent::UserInput {
            author, content, ..
        } => format!("{author}> {content}"),
        SessionEvent::Thought { thought, .. } => format!("· {thought}"),
        SessionEvent::CommandStart {
            executable, args, ..
        } => {
            if args.is_empty() {
                format!("$ {executable}")
            } else {
                format!("$ {} {}", executable, args.join(" "))
            }
        }
        SessionEvent::CommandChunk { data, .. } => {
            // Raw command output — already terminal bytes. Normalize lone \n to
            // \r\n so the vt100 grid does not staircase.
            return Some(normalize_crlf(data));
        }
        SessionEvent::CommandEnd {
            exit_code, signal, ..
        } => match (exit_code, signal) {
            (Some(c), _) => format!("[exit {c}]"),
            (_, Some(s)) => format!("[signal {s}]"),
            _ => "[done]".to_string(),
        },
        SessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            ..
        } => format!("~ {file_path} (+{lines_added} -{lines_removed})"),
        _ => return None,
    };
    let mut bytes = line.into_bytes();
    bytes.extend_from_slice(b"\r\n");
    Some(bytes)
}

/// Ensure every `\n` in a byte slice is preceded by `\r` (idempotent).
fn normalize_crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut prev = 0u8;
    for &b in data {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_test_scenarios::ScenarioBuilder;

    #[test]
    fn test_parse_key_event() {
        let key = parse_key_event("Enter", None).unwrap();
        assert_eq!(key.code, KeyCode::Enter);

        let key = parse_key_event("a", None).unwrap();
        assert_eq!(key.code, KeyCode::Char('a'));

        let key = parse_key_event("s", Some(&vec!["Ctrl".to_string()])).unwrap();
        assert_eq!(key.code, KeyCode::Char('s'));
        assert!(key.modifiers.contains(KeyModifiers::CONTROL));
    }

    #[test]
    fn test_format_focus_area() {
        assert_eq!(format_focus_area(FocusArea::Timeline), "timeline");
        assert_eq!(format_focus_area(FocusArea::Instructions), "instructions");
    }

    #[test]
    fn test_activity_row_type_name() {
        let thought = AgentActivityRow::AgentThought {
            thought: "test".to_string(),
        };
        assert_eq!(activity_row_type_name(&thought), "thought");
    }

    #[tokio::test(start_paused = true)]
    async fn test_scenario_runner_basic() {
        let scenario = ScenarioBuilder::new("basic_test")
            .terminal(80, 24)
            .advance_ms(100)
            .comment("This is a basic test")
            .build()
            .unwrap();

        let runner = ScenarioRunner::new(scenario);
        let result = runner.run().await.unwrap();

        assert_eq!(result.name, "basic_test");
        assert_eq!(result.steps_executed, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn test_scenario_runner_with_events() {
        let scenario = ScenarioBuilder::new("events_test")
            .terminal(80, 24)
            .assert_activity_count(2)
            .build()
            .unwrap();

        let mut runner = ScenarioRunner::new(scenario);

        // Inject events
        runner.inject_event(thought_event("First thought"));
        runner.inject_event(thought_event("Second thought"));

        let result = runner.run().await.unwrap();

        assert!(result.all_assertions_passed);
    }
}
