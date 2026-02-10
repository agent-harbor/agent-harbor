// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Autocomplete system for the TUI text area.
//!
//! This module implements inline autocompletion with multiple trigger modes:
//!
//! - **Free text** (workspace terms): prefix-based suggestions from an indexed dictionary.
//! - **`@`** filename lookup: fuzzy file path search across the workspace.
//! - **`/`** and **`~`**: absolute path completion from the local filesystem.
//! - **`` ` ``** command palette: shell command and subcommand discovery.
//!
//! The data-fetching layer is abstracted behind the [`AutocompleteBackend`] trait
//! so that the TUI can operate in both **Local state mode** (direct filesystem
//! access) and **Remote REST service mode** (REST API calls).
//!
//! ## Module structure
//!
//! - [`backend`]: The [`AutocompleteBackend`] trait definition.
//! - [`local_backend`]: Local mode implementation using filesystem + nucleo.
//! - [`remote_backend`]: Remote REST service mode using HTTP API calls.

pub mod backend;
pub mod local_backend;
pub mod remote_backend;

use std::cmp::{Ordering, min};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_textarea::TextArea;

use ah_core::{LookupOutcome, TermEntry};

pub use backend::AutocompleteBackend;
pub use local_backend::{
    AutocompleteDependencies, CacheState, LocalAutocompleteBackend, WorkspaceIndex,
};
pub use remote_backend::RemoteAutocompleteBackend;

use local_backend::build_path_commands;

// ========================================================================
// Public constants
// ========================================================================

pub const MAX_RESULTS: usize = 50_000; // High ceiling to allow full navigation through large result sets
pub const MENU_WIDTH: u16 = 48;
pub const MAX_MENU_HEIGHT: u16 = 10;

// ========================================================================
// Private constants
// ========================================================================

const DEFAULT_QUERY_DEBOUNCE: Duration = Duration::from_millis(80);
const FILE_LOOKUP_QUERY_DEBOUNCE: Duration = Duration::from_millis(30);
const COMMAND_RESULTS: usize = 10;
const COMMAND_QUERY_DEBOUNCE: Duration = Duration::from_millis(150);
const COMMAND_CACHE_MAX_ENTRIES: usize = 64;
const SHELL_COMMAND_TIMEOUT: Duration = Duration::from_millis(200);

// ========================================================================
// Shared types
// ========================================================================

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Trigger {
    Slash,
    Tilde,
    At,
    Backtick,
}

impl Trigger {
    pub fn as_char(self) -> char {
        match self {
            Trigger::Slash => '/',
            Trigger::Tilde => '~',
            Trigger::At => '@',
            Trigger::Backtick => '`',
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Trigger::Slash | Trigger::Tilde => "Path",
            Trigger::At => "File",
            Trigger::Backtick => "Command",
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum MenuContext {
    Trigger(Trigger),
    WorkspaceTerms,
}

impl MenuContext {
    pub fn title(self) -> &'static str {
        match self {
            MenuContext::Trigger(trigger) => trigger.display_label(),
            MenuContext::WorkspaceTerms => "Workspace Terms",
        }
    }

    pub fn leading_symbol(self) -> Option<char> {
        match self {
            // For absolute-path completion, the completion label already includes `/...` or `~...`.
            // Showing the trigger as a separate prefix would render as "/ /usr" or "~ ~/foo".
            MenuContext::Trigger(Trigger::At) => Some('@'),
            MenuContext::Trigger(Trigger::Slash | Trigger::Tilde | Trigger::Backtick) => None,
            MenuContext::WorkspaceTerms => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub context: MenuContext,
    pub label: String,
    pub detail: Option<String>,
    pub replacement: String,
    pub command_source: Option<CommandSource>,
}

#[derive(Clone, Debug)]
pub struct ScoredMatch {
    pub item: Item,
    pub score: u32,
    pub indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandSource {
    Shell,
    Path,
    Contextual,
}

#[derive(Clone, Debug)]
pub struct CommandEntry {
    name: String,
    #[allow(dead_code)]
    detail: Option<String>,
    source: CommandSource,
}

impl CommandEntry {
    /// Construct a new command entry.
    pub fn new(name: String, detail: Option<String>, source: CommandSource) -> Self {
        Self {
            name,
            detail,
            source,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source(&self) -> CommandSource {
        self.source
    }
}

/// Tokenized representation of the text between backticks in command palette mode.
///
/// This is public so that [`AutocompleteBackend::collect_contextual_completions`]
/// can accept it as a parameter.
#[derive(Clone, Debug)]
pub struct TokenizedCommand {
    pub tokens: Vec<String>,
    pub active_index: usize,
    pub trailing_space: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TokenPosition {
    row: usize,
    start_col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhostSource {
    Menu,
    Terms,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhostState {
    token: TokenPosition,
    typed_len: usize,
    shared_extension: String,
    completion_extension: String,
    pub source: GhostSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutocompleteAcceptance {
    SharedExtension,
    FullCompletion,
}

impl GhostState {
    pub fn row(&self) -> usize {
        self.token.row
    }

    pub fn start_col(&self) -> usize {
        self.token.start_col
    }

    pub fn typed_len(&self) -> usize {
        self.typed_len
    }

    pub fn shared_extension(&self) -> &str {
        &self.shared_extension
    }

    pub fn completion_extension(&self) -> &str {
        &self.completion_extension
    }

    pub fn extra_completion(&self) -> &str {
        if self.completion_extension.len() <= self.shared_extension.len() {
            ""
        } else {
            &self.completion_extension[self.shared_extension.len()..]
        }
    }

    pub fn is_empty(&self) -> bool {
        self.shared_extension.is_empty() && self.completion_extension.is_empty()
    }

    pub fn clear_shared_extension(&mut self) {
        self.shared_extension.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteKeyResult {
    Consumed { text_changed: bool },
    Ignored,
}

#[derive(Debug, Clone, Copy)]
pub struct AutocompleteMenuState<'a> {
    pub context: MenuContext,
    pub results: &'a [ScoredMatch],
    pub selected_index: usize,
    pub show_border: bool,
}

// ========================================================================
// Internal types
// ========================================================================

#[derive(Debug, Clone, Default)]
struct InlineMenuViewModel {
    open: bool,
    context: Option<MenuContext>,
    query: String,
    selected: usize,
    results: Vec<ScoredMatch>,
    token: Option<TokenPosition>,
    command_tokens: Option<TokenizedCommand>,
    last_applied_id: u64,
    last_query_time: Option<Instant>,
    pending_search: bool,
    reset_selection_on_update: bool,
    command_cache: HashMap<String, CommandCacheEntry>,
    command_cache_order: VecDeque<String>,
    command_cache_generation: u64,
}

#[derive(Debug, Clone)]
struct CommandCacheEntry {
    generation: u64,
    tokenized: TokenizedCommand,
    results: Vec<ScoredMatch>,
}

// ========================================================================
// InlineAutocomplete
// ========================================================================

/// Main autocomplete controller for the TUI text area.
///
/// Owns a [`AutocompleteBackend`] for data operations and manages all UI
/// concerns: key handling, ghost text, selection, debouncing, and menu state.
pub struct InlineAutocomplete {
    vm: InlineMenuViewModel,
    /// Pluggable data source (local filesystem or remote REST).
    backend: Box<dyn AutocompleteBackend>,
    show_border: bool,
    terms_menu_enabled: bool,
    suspended: bool,
    ghost: Option<GhostState>,
    /// When set, the inline ghost completion must remain hidden until the user types
    /// (calls `notify_text_input`) or the dropdown selection changes.
    ghost_suppressed: bool,
    /// When a file (not a directory) is accepted in absolute-path mode (`/` or `~`),
    /// do not re-open suggestions while the cursor is still on that exact accepted token.
    ///
    /// This prevents the sequence: accept file → type space → backspace → suggestions re-open.
    ///
    /// This behavior is also applied to `@` filename lookup mode.
    last_accepted_trigger_token: Option<(Trigger, String)>,
}

impl Clone for InlineAutocomplete {
    fn clone(&self) -> Self {
        Self {
            vm: self.vm.clone(),
            backend: self.backend.clone_box(),
            show_border: self.show_border,
            terms_menu_enabled: self.terms_menu_enabled,
            suspended: self.suspended,
            ghost: self.ghost.clone(),
            ghost_suppressed: self.ghost_suppressed,
            last_accepted_trigger_token: self.last_accepted_trigger_token.clone(),
        }
    }
}

impl InlineAutocomplete {
    /// Create an autocomplete instance backed by a [`LocalAutocompleteBackend`].
    ///
    /// This is the backward-compatible constructor used by all existing callers
    /// that supply [`AutocompleteDependencies`].
    pub fn with_dependencies(dependencies: std::sync::Arc<AutocompleteDependencies>) -> Self {
        let show_border = dependencies.settings.autocomplete_show_border();
        let terms_menu_enabled = dependencies.settings.workspace_terms_menu();
        let backend = Box::new(LocalAutocompleteBackend::new(dependencies));
        Self {
            vm: InlineMenuViewModel::default(),
            backend,
            show_border,
            terms_menu_enabled,
            suspended: false,
            ghost: None,
            ghost_suppressed: false,
            last_accepted_trigger_token: None,
        }
    }

    /// Create an autocomplete instance with an explicit backend.
    ///
    /// Use this when you have a custom [`AutocompleteBackend`] implementation
    /// (e.g. a future remote REST backend).
    pub fn with_backend(
        backend: Box<dyn AutocompleteBackend>,
        show_border: bool,
        terms_menu_enabled: bool,
    ) -> Self {
        Self {
            vm: InlineMenuViewModel::default(),
            backend,
            show_border,
            terms_menu_enabled,
            suspended: false,
            ghost: None,
            ghost_suppressed: false,
            last_accepted_trigger_token: None,
        }
    }

    /// Create a minimal InlineAutocomplete for testing (without real dependencies).
    /// This creates an instance suitable for rendering tests where autocomplete is not actively used.
    ///
    /// **Note:** This is a test helper method and should only be used in tests.
    pub fn new_for_test() -> Self {
        let backend = Box::new(LocalAutocompleteBackend::new_for_test());
        Self {
            vm: InlineMenuViewModel::default(),
            backend,
            show_border: false,
            terms_menu_enabled: false,
            suspended: true, // Suspended so it won't try to use backend
            ghost: None,
            ghost_suppressed: false,
            last_accepted_trigger_token: None,
        }
    }

    /// Get a mutable reference to the underlying backend.
    ///
    /// Primarily used for test setup — production code should interact with
    /// the backend through `InlineAutocomplete`'s public API.
    pub fn backend_mut(&mut self) -> &mut dyn AutocompleteBackend {
        &mut *self.backend
    }

    pub fn set_show_border(&mut self, value: bool) {
        self.show_border = value;
    }

    /// Update whether workspace-terms suggestions may open the dropdown menu.
    ///
    /// This preference is cached on the autocomplete instance for performance,
    /// so the TUI must call this when settings change at runtime (e.g. via the
    /// Settings dialog).
    pub fn set_workspace_terms_menu_enabled(&mut self, value: bool, needs_redraw: &mut bool) {
        if self.terms_menu_enabled == value {
            return;
        }

        self.terms_menu_enabled = value;

        // If the menu is currently showing workspace terms and the user just
        // disabled the dropdown, hide it immediately while keeping the inline
        // ghost completion intact.
        if !value && self.vm.open && matches!(self.vm.context, Some(MenuContext::WorkspaceTerms)) {
            self.vm.open = false;
            self.vm.context = None;
            self.vm.results.clear();
            self.vm.selected = 0;
            self.vm.token = None;
            self.vm.query.clear();
            *needs_redraw = true;
        }
    }

    /// Dismiss the autocomplete dropdown without changing textarea content.
    ///
    /// This is used for `Esc` behavior: close the dropdown and keep typed text intact,
    /// while also suspending autocomplete to avoid immediate re-opening until the user
    /// edits the text again.
    pub fn dismiss(&mut self, needs_redraw: &mut bool) {
        self.close(needs_redraw);
        self.suspended = true;
    }

    pub fn notify_text_input(&mut self) {
        self.suspended = false;
        self.ghost_suppressed = false;
    }

    /// Hide ghost inline text and keep it hidden until the user types or changes
    /// the dropdown selection.
    pub fn suppress_ghost_until_input(&mut self, needs_redraw: &mut bool) {
        self.ghost_suppressed = true;
        if self.set_ghost_state(None) {
            *needs_redraw = true;
        }
    }

    pub fn handle_key_event(
        &mut self,
        key: &KeyEvent,
        textarea: &mut TextArea<'_>,
        needs_redraw: &mut bool,
    ) -> AutocompleteKeyResult {
        if !self.vm.open {
            if key.code == KeyCode::Tab && key.modifiers.is_empty() {
                let changed = self.accept_ghost(textarea, needs_redraw, false);
                if changed {
                    return AutocompleteKeyResult::Consumed { text_changed: true };
                }
            }
            return AutocompleteKeyResult::Ignored;
        }

        let result = match key.code {
            KeyCode::Up => {
                if !self.vm.results.is_empty() && self.vm.selected > 0 {
                    self.vm.selected -= 1;
                }
                AutocompleteKeyResult::Consumed {
                    text_changed: false,
                }
            }
            KeyCode::Down => {
                if !self.vm.results.is_empty() && self.vm.selected + 1 < self.vm.results.len() {
                    self.vm.selected += 1;
                }
                AutocompleteKeyResult::Consumed {
                    text_changed: false,
                }
            }
            KeyCode::PageUp => {
                if !self.vm.results.is_empty() {
                    let step = min(4, self.vm.results.len().saturating_sub(1));
                    self.vm.selected = self.vm.selected.saturating_sub(step);
                }
                AutocompleteKeyResult::Consumed {
                    text_changed: false,
                }
            }
            KeyCode::PageDown => {
                if !self.vm.results.is_empty() {
                    let step = min(4, self.vm.results.len().saturating_sub(1));
                    self.vm.selected = min(self.vm.selected + step, self.vm.results.len() - 1);
                }
                AutocompleteKeyResult::Consumed {
                    text_changed: false,
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let changed = self.commit_selection(textarea, needs_redraw);
                AutocompleteKeyResult::Consumed {
                    text_changed: changed,
                }
            }
            KeyCode::Enter if !key.modifiers.contains(KeyModifiers::SHIFT) => {
                let changed = self.commit_selection(textarea, needs_redraw);
                AutocompleteKeyResult::Consumed {
                    text_changed: changed,
                }
            }
            KeyCode::Esc => {
                self.close(needs_redraw);
                self.suspended = true;
                AutocompleteKeyResult::Consumed {
                    text_changed: false,
                }
            }
            KeyCode::Backspace => {
                // Hide the dropdown on backspace, but do NOT suspend autocomplete.
                // We want subsequent edits (including this backspace-triggered edit) to keep
                // refreshing suggestions for speed.
                self.close(needs_redraw);
                AutocompleteKeyResult::Ignored
            }
            _ => AutocompleteKeyResult::Ignored,
        };

        if matches!(result, AutocompleteKeyResult::Consumed { .. }) {
            self.constrain_selected();
        }

        result
    }

    /// Returns true when the menu has open state and at least one result to show
    pub fn is_open(&self) -> bool {
        self.vm.open
    }

    pub fn get_query(&self) -> &str {
        &self.vm.query
    }

    pub fn ghost_state(&self) -> Option<&GhostState> {
        self.ghost.as_ref()
    }

    pub fn has_actionable_suggestion(&self) -> bool {
        self.is_open() || self.ghost.is_some()
    }

    /// Process any pending debounced operations. Returns true if UI needs redraw.
    pub fn tick(&mut self) -> bool {
        let debounced_search_triggered = self.tick_debounced_search();
        let cache_updated = self.check_cache_updates();
        debounced_search_triggered || cache_updated
    }

    fn schedule_command_palette_search(&mut self, query: String) {
        let now = Instant::now();
        let should_run_now = self
            .vm
            .last_query_time
            .map(|prev| now.saturating_duration_since(prev) >= COMMAND_QUERY_DEBOUNCE)
            .unwrap_or(true);

        self.vm.last_query_time = Some(now);
        self.vm.pending_search = !should_run_now;

        if should_run_now {
            // Execute immediately for first keystroke or after pause, keeping caching in place to
            // avoid redundant shell queries.
            self.perform_search_immediate(Trigger::Backtick, query);
        }
    }

    fn cancel_pending_search(&mut self) {
        self.vm.pending_search = false;
        self.vm.last_query_time = None;
    }

    fn ensure_command_cache_generation(&mut self, generation: u64) {
        if self.vm.command_cache_generation == generation {
            return;
        }
        self.vm.command_cache.clear();
        self.vm.command_cache_order.clear();
        self.vm.command_cache_generation = generation;
    }

    fn get_cached_command_results(
        &mut self,
        query: &str,
        generation: u64,
    ) -> Option<CommandCacheEntry> {
        self.ensure_command_cache_generation(generation);
        let entry = self.vm.command_cache.get(query).cloned()?;
        if entry.generation != generation {
            self.vm.command_cache.remove(query);
            self.vm.command_cache_order.retain(|q| q != query);
            return None;
        }
        // Refresh recency ordering for simple LRU eviction.
        self.vm.command_cache_order.retain(|q| q != query);
        self.vm.command_cache_order.push_back(query.to_string());
        Some(entry)
    }

    fn cache_command_results(
        &mut self,
        query: String,
        generation: u64,
        tokenized: TokenizedCommand,
        results: &[ScoredMatch],
    ) {
        self.ensure_command_cache_generation(generation);
        if self.vm.command_cache.len() >= COMMAND_CACHE_MAX_ENTRIES {
            if let Some(oldest) = self.vm.command_cache_order.pop_front() {
                self.vm.command_cache.remove(&oldest);
            }
        }

        self.vm.command_cache_order.retain(|q| q != &query);
        self.vm.command_cache_order.push_back(query.clone());
        self.vm.command_cache.insert(
            query,
            CommandCacheEntry {
                generation,
                tokenized,
                results: results.to_vec(),
            },
        );
    }

    fn apply_command_results(
        &mut self,
        tokenized: TokenizedCommand,
        results: Vec<ScoredMatch>,
        previous_selected_id: Option<String>,
    ) {
        self.vm.command_tokens = Some(tokenized);
        self.vm.results = results;
        self.vm.last_applied_id += 1;
        if self.vm.reset_selection_on_update {
            self.vm.selected = 0;
            self.vm.reset_selection_on_update = false;
            self.finalize_search_results(None);
        } else {
            self.finalize_search_results(previous_selected_id);
        }
        self.show_or_hide_menu();
    }

    fn finalize_search_results(&mut self, previous_selected_id: Option<String>) {
        // Update selection bounds
        if let Some(prev_id) = previous_selected_id {
            if let Some(pos) = self.vm.results.iter().position(|res| res.item.id == prev_id) {
                self.vm.selected = pos;
            } else if self.vm.selected >= self.vm.results.len() {
                self.vm.selected = self.vm.results.len().saturating_sub(1);
            }
        } else if self.vm.selected >= self.vm.results.len() {
            self.vm.selected = self.vm.results.len().saturating_sub(1);
        }
        if self.vm.results.is_empty() {
            self.vm.selected = 0;
        }

        self.update_menu_ghost();
    }

    fn show_or_hide_menu(&mut self) {
        // Show menu if we have results, but don't hide if empty
        // The menu should stay open during cursor navigation even with no results
        if !self.vm.results.is_empty() {
            self.vm.open = true;
        }
    }

    /// Check if cache has been updated and refresh search results if needed
    fn check_cache_updates(&mut self) -> bool {
        // For `@` completion, we may be waiting on an async index build; don't require the menu
        // to already be open in order to refresh and show results.
        if self.vm.query.is_empty() {
            return false;
        }

        let Some(MenuContext::Trigger(trigger)) = self.vm.context else {
            return false;
        };

        // Absolute-path completion does not depend on cached indices.
        if matches!(trigger, Trigger::Slash | Trigger::Tilde) {
            return false;
        }

        // Keep `@` mode live-updating while the dropdown is open.
        if trigger == Trigger::At {
            self.backend.start_refresh(Trigger::At);
        }
        if trigger == Trigger::Backtick {
            self.backend.start_refresh(Trigger::Backtick);
        }

        let cache_changed = self.backend.has_pending_updates(trigger);

        if cache_changed {
            let current_query = self.vm.query.clone();
            self.cancel_pending_search();
            self.perform_search_immediate(trigger, current_query);
            return true;
        }

        false
    }

    pub fn accept_completion(
        &mut self,
        textarea: &mut TextArea<'_>,
        needs_redraw: &mut bool,
        acceptance: AutocompleteAcceptance,
    ) -> bool {
        if self.is_open() {
            return self.commit_current_selection(textarea, needs_redraw);
        }

        let full_completion = matches!(acceptance, AutocompleteAcceptance::FullCompletion);
        self.accept_ghost(textarea, needs_redraw, full_completion)
    }

    /// Set autocomplete state for testing purposes
    pub fn set_test_state(&mut self, open: bool, query: &str, results: Vec<ScoredMatch>) {
        self.vm.open = open;
        self.vm.query = query.to_string();
        self.vm.results = results;
        // For testing, we need to set the trigger based on the query
        // Assume '/' trigger for testing purposes since our tests use '/'
        self.vm.context = Some(MenuContext::Trigger(Trigger::Slash));
        self.ghost_suppressed = false;
        self.last_accepted_trigger_token = None;
        self.vm.command_tokens = None;
    }

    /// Populate command palette cache for tests.
    pub fn set_path_commands_for_test(&mut self, commands: Vec<String>) {
        if let Some(local) = self.backend.as_any_mut().downcast_mut::<LocalAutocompleteBackend>() {
            local.set_path_commands_for_test(commands);
        }
    }

    /// Populate shell-derived command palette cache for tests.
    pub fn set_shell_commands_for_test(&mut self, commands: Vec<String>) {
        if let Some(local) = self.backend.as_any_mut().downcast_mut::<LocalAutocompleteBackend>() {
            local.set_shell_commands_for_test(commands);
        }
    }

    /// Provide contextual shell completions for tests without invoking a real shell.
    pub fn set_shell_contextual_completions_for_test(&mut self, completions: Vec<String>) {
        if let Some(local) = self.backend.as_any_mut().downcast_mut::<LocalAutocompleteBackend>() {
            local.set_shell_contextual_completions_for_test(completions);
        }
    }

    fn set_ghost_state(&mut self, ghost: Option<GhostState>) -> bool {
        if self.ghost != ghost {
            self.ghost = ghost;
            true
        } else {
            false
        }
    }

    /// Move the highlighted selection forward, wrapping to the first item.
    /// Returns true when a selection change was attempted (even if only one item exists).
    pub fn select_next(&mut self) -> bool {
        if !self.is_open() || self.vm.results.is_empty() {
            return false;
        }

        let previous = self.vm.selected;
        if self.vm.selected + 1 < self.vm.results.len() {
            self.vm.selected += 1;
        }
        self.constrain_selected();
        if previous != self.vm.selected {
            self.ghost_suppressed = false;
            self.update_menu_ghost();
        }
        true
    }

    /// Move the highlighted selection backward, wrapping to the last item.
    /// Returns true when a selection change was attempted (even if only one item exists).
    pub fn select_previous(&mut self) -> bool {
        if !self.is_open() || self.vm.results.is_empty() {
            return false;
        }

        let previous = self.vm.selected;
        if self.vm.selected > 0 {
            self.vm.selected -= 1;
        }
        self.constrain_selected();
        if previous != self.vm.selected {
            self.ghost_suppressed = false;
            self.update_menu_ghost();
        }
        true
    }

    pub fn set_selected_index(&mut self, index: usize) -> bool {
        if !self.is_open() || self.vm.results.is_empty() {
            return false;
        }

        let target = index.min(self.vm.results.len().saturating_sub(1));
        if self.vm.selected != target {
            self.vm.selected = target;
            self.ghost_suppressed = false;
            self.update_menu_ghost();
            true
        } else {
            false
        }
    }

    pub fn commit_current_selection(
        &mut self,
        textarea: &mut TextArea<'_>,
        needs_redraw: &mut bool,
    ) -> bool {
        if !self.is_open() || self.vm.results.is_empty() {
            return false;
        }

        let changed = self.commit_selection(textarea, needs_redraw);
        if changed {
            self.set_ghost_state(None);
        }
        changed
    }

    pub fn accept_ghost(
        &mut self,
        textarea: &mut TextArea<'_>,
        needs_redraw: &mut bool,
        full_completion: bool,
    ) -> bool {
        if self.ghost_suppressed {
            return false;
        }
        let ghost = match self.ghost.clone() {
            Some(ghost) => ghost,
            None => return false,
        };

        match ghost.source {
            GhostSource::Menu => self.commit_current_selection(textarea, needs_redraw),
            GhostSource::Terms => {
                // Workspace-term completion is a two-step completion when the dropdown is
                // disabled:
                // - Tab inserts the shared extension first, then the shortest completion.
                // - Right arrow inserts the full shortest completion in one go.
                //
                // This matches PRD tests in `prd_input_tests.rs`.
                let extension = if full_completion {
                    ghost.completion_extension().to_string()
                } else if !ghost.shared_extension().is_empty() {
                    ghost.shared_extension().to_string()
                } else {
                    ghost.completion_extension().to_string()
                };

                if extension.is_empty() {
                    return false;
                }

                for ch in extension.chars() {
                    textarea.insert_char(ch);
                }
                *needs_redraw = true;
                self.after_textarea_change(textarea, needs_redraw);
                true
            }
        }
    }

    fn update_menu_ghost(&mut self) -> bool {
        if self.ghost_suppressed {
            return self.set_ghost_state(None);
        }
        if !self.is_open() || self.vm.results.is_empty() {
            return self.set_ghost_state(None);
        }

        let context = match self.vm.context {
            Some(context) => context,
            None => return self.set_ghost_state(None),
        };
        let token = match self.vm.token.clone() {
            Some(token) => token,
            None => return self.set_ghost_state(None),
        };

        let selected = self.vm.selected.min(self.vm.results.len().saturating_sub(1));
        let item = match self.vm.results.get(selected) {
            Some(item) => item,
            None => return self.set_ghost_state(None),
        };

        let typed_prefix = match context {
            MenuContext::Trigger(trigger) => {
                let mut prefix = String::new();
                prefix.push(trigger.as_char());
                prefix.push_str(&self.vm.query);
                prefix
            }
            MenuContext::WorkspaceTerms => self.vm.query.clone(),
        };
        let case_sensitive = false;
        if let Some(remainder) =
            compute_remainder(&item.item.replacement, &typed_prefix, case_sensitive)
        {
            if remainder.is_empty() {
                return self.set_ghost_state(None);
            }
            let ghost = GhostState {
                token,
                typed_len: typed_prefix.chars().count(),
                shared_extension: remainder.clone(),
                completion_extension: remainder,
                source: GhostSource::Menu,
            };
            self.set_ghost_state(Some(ghost))
        } else {
            self.set_ghost_state(None)
        }
    }

    fn clear_terms_menu(&mut self) {
        if matches!(self.vm.context, Some(MenuContext::WorkspaceTerms)) {
            self.vm.open = false;
            self.vm.context = None;
            self.vm.results.clear();
            self.vm.selected = 0;
            self.vm.token = None;
            self.vm.query.clear();
        }
    }

    fn open_terms_menu(
        &mut self,
        token: TokenPosition,
        prefix: String,
        entries: &[TermEntry],
    ) -> bool {
        if !self.terms_menu_enabled || entries.is_empty() {
            self.clear_terms_menu();
            return false;
        }

        let previous_selected_id =
            self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

        let mut results: Vec<ScoredMatch> = entries
            .iter()
            .map(|entry| ScoredMatch {
                item: Item {
                    id: entry.term.clone(),
                    context: MenuContext::WorkspaceTerms,
                    label: entry.term.clone(),
                    detail: None,
                    replacement: entry.term.clone(),
                    command_source: None,
                },
                score: entry.weight,
                indices: Vec::new(),
            })
            .collect();

        results.sort_by(|a, b| {
            let a_exact = a.item.replacement.starts_with(&prefix);
            let b_exact = b.item.replacement.starts_with(&prefix);
            match b_exact.cmp(&a_exact) {
                Ordering::Equal => {
                    let len_cmp = a.item.replacement.len().cmp(&b.item.replacement.len());
                    if len_cmp == Ordering::Equal {
                        a.item.replacement.cmp(&b.item.replacement)
                    } else {
                        len_cmp
                    }
                }
                other => other,
            }
        });

        if results.is_empty() {
            self.clear_terms_menu();
            return false;
        }

        self.vm.context = Some(MenuContext::WorkspaceTerms);
        self.vm.token = Some(token);
        self.vm.query = prefix;
        self.vm.results = results;
        self.vm.last_applied_id += 1;

        if self.vm.reset_selection_on_update {
            self.vm.selected = 0;
            self.vm.reset_selection_on_update = false;
        } else if let Some(prev_id) = previous_selected_id {
            if let Some(pos) = self.vm.results.iter().position(|res| res.item.id == prev_id) {
                self.vm.selected = pos;
            } else if self.vm.selected >= self.vm.results.len() {
                self.vm.selected = self.vm.results.len().saturating_sub(1);
            }
        } else if self.vm.selected >= self.vm.results.len() {
            self.vm.selected = self.vm.results.len().saturating_sub(1);
        }

        if self.vm.results.is_empty() {
            self.clear_terms_menu();
            return false;
        }

        self.vm.open = true;
        self.update_menu_ghost()
    }

    fn update_plaintext_ghost(&mut self, textarea: &TextArea<'_>) -> bool {
        if self.ghost_suppressed {
            self.clear_terms_menu();
            return self.set_ghost_state(None);
        }
        if self.vm.open && !matches!(self.vm.context, Some(MenuContext::WorkspaceTerms)) {
            return self.set_ghost_state(None);
        }

        let Some((token, prefix)) = extract_plain_prefix(textarea) else {
            self.clear_terms_menu();
            return self.set_ghost_state(None);
        };

        if matches!(self.vm.context, Some(MenuContext::WorkspaceTerms)) && self.vm.query != prefix {
            self.vm.reset_selection_on_update = true;
        }

        if prefix.chars().count() < 1 {
            self.clear_terms_menu();
            return self.set_ghost_state(None);
        }

        let outcome = self.backend.lookup_terms(&prefix, MAX_RESULTS.min(64));

        let LookupOutcome {
            shared_extension,
            shortest_completion,
            entries,
        } = outcome;

        if self.terms_menu_enabled && !entries.is_empty() {
            if self.open_terms_menu(token.clone(), prefix.clone(), &entries) {
                return true;
            }
        } else {
            self.clear_terms_menu();
        }

        if shared_extension.is_empty() && shortest_completion.is_empty() {
            return self.set_ghost_state(None);
        }

        let ghost = GhostState {
            token: token.clone(),
            typed_len: prefix.chars().count(),
            shared_extension,
            completion_extension: shortest_completion,
            source: GhostSource::Terms,
        };
        self.set_ghost_state(Some(ghost))
    }

    pub fn after_textarea_change(&mut self, textarea: &TextArea<'_>, needs_redraw: &mut bool) {
        if self.suspended {
            return;
        }
        if let Some((trigger, token, query)) = extract_token(textarea) {
            let current_context = self.vm.context;
            let same_trigger = current_context == Some(MenuContext::Trigger(trigger));

            if same_trigger {
                // Same trigger – check if query changed and schedule search if needed
                let was_open = self.vm.open;
                self.vm.token = Some(token);
                let query_changed = self.vm.query != query;
                self.vm.query = query.clone(); // Update query as cursor moves

                if query_changed {
                    self.vm.reset_selection_on_update = true;
                    if trigger == Trigger::Backtick {
                        self.vm.command_tokens = None;
                        let ghost_changed = self.set_ghost_state(None);
                        self.schedule_command_palette_search(query);
                        if ghost_changed {
                            *needs_redraw = true;
                        }
                    } else {
                        // Query changed – refresh suggestions immediately.
                        //
                        // For `@` filename lookup and absolute path completion, we want
                        // responsiveness: both are cheap enough to refresh on every keystroke.
                        self.cancel_pending_search();
                        self.perform_search_immediate(trigger, query);
                    }
                } else {
                    // Same query - just keep menu visible
                    self.vm.open = self.vm.open || !self.vm.results.is_empty();
                }

                let ghost_changed = self.update_menu_ghost();
                if was_open != self.vm.open || query_changed || ghost_changed {
                    *needs_redraw = true;
                }
            } else {
                // New trigger context - reset selection and perform immediate search
                self.vm.selected = 0;
                self.vm.context = Some(MenuContext::Trigger(trigger));
                self.vm.token = Some(token);
                self.vm.query = query.clone();
                self.vm.open = false;
                self.vm.reset_selection_on_update = false;

                self.vm.results.clear();
                self.vm.command_tokens = None;
                self.cancel_pending_search();

                if trigger == Trigger::Backtick {
                    self.schedule_command_palette_search(query);
                } else {
                    // Perform search immediately for new triggers
                    self.perform_search_immediate(trigger, query);
                    let ghost_changed = self.update_menu_ghost();
                    if ghost_changed {
                        *needs_redraw = true;
                    }
                }
                *needs_redraw = true;
            }
        } else {
            let was_open = self.vm.open;
            let prev_context = self.vm.context;
            self.cancel_pending_search();
            if matches!(self.vm.context, Some(MenuContext::Trigger(_))) {
                self.vm.open = false;
                self.vm.context = None;
                self.vm.results.clear();
                self.vm.selected = 0;
                self.vm.token = None;
                self.vm.query.clear();
            }
            if self.update_plaintext_ghost(textarea) || was_open {
                *needs_redraw = true;
            }
            if was_open != self.vm.open || prev_context != self.vm.context {
                *needs_redraw = true;
            }
        }
    }

    /// Check if pending debounced search should be executed
    pub fn tick_debounced_search(&mut self) -> bool {
        if !self.vm.pending_search {
            return false;
        }

        if let Some(last_time) = self.vm.last_query_time {
            let debounce = match self.vm.context {
                Some(MenuContext::Trigger(Trigger::At)) => FILE_LOOKUP_QUERY_DEBOUNCE,
                Some(MenuContext::Trigger(Trigger::Backtick)) => COMMAND_QUERY_DEBOUNCE,
                Some(MenuContext::Trigger(_)) => DEFAULT_QUERY_DEBOUNCE,
                _ => DEFAULT_QUERY_DEBOUNCE,
            };
            if last_time.elapsed() >= debounce {
                self.vm.pending_search = false;
                self.vm.last_query_time = None;
                if let Some(MenuContext::Trigger(trigger)) = self.vm.context {
                    self.perform_search_immediate(trigger, self.vm.query.clone());
                    let _ = self.update_menu_ghost();
                    return true;
                }
            }
        }
        false
    }

    fn perform_search_immediate(&mut self, trigger: Trigger, needle: String) {
        if trigger != Trigger::Backtick {
            self.vm.command_tokens = None;
        }

        // Hide menu when query is empty for `@`/command palette (spec: dropdown appears only
        // after at least 1 character is typed after the trigger).
        //
        // For `/` and `~` absolute-path completion, we *do* show suggestions immediately.
        if needle.is_empty() && matches!(trigger, Trigger::At | Trigger::Backtick) {
            self.close(&mut false);
            if trigger == Trigger::Backtick {
                self.vm.command_tokens = None;
            }
            return;
        }

        // Start cache loading if needed (non-blocking). `@` uses an index.
        self.backend.start_refresh(trigger);

        // Absolute-path completion: filesystem-backed, segment-prefix matching.
        //
        // If the last accepted token in trigger mode matches the current token exactly,
        // do not re-open suggestions while the cursor is still positioned on that token.
        // (prevents accept → space → backspace from re-opening).
        if matches!(
            trigger,
            Trigger::Slash | Trigger::Tilde | Trigger::At | Trigger::Backtick
        ) {
            let typed_prefix = format!("{}{}", trigger.as_char(), needle);
            if self
                .last_accepted_trigger_token
                .as_ref()
                .is_some_and(|(t, s)| *t == trigger && s == &typed_prefix)
            {
                self.vm.open = false;
                self.vm.results.clear();
                let _ = self.set_ghost_state(None);
                return;
            }

            // Absolute-path completion continues below.
            if matches!(trigger, Trigger::Slash | Trigger::Tilde) {
                let previous_selected_id =
                    self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

                self.vm.results = self
                    .backend
                    .complete_paths(trigger, needle.as_str())
                    .into_iter()
                    .map(|item| ScoredMatch {
                        item,
                        score: 0,
                        indices: Vec::new(),
                    })
                    .collect();
                self.vm.last_applied_id += 1;

                if self.vm.reset_selection_on_update {
                    self.vm.selected = 0;
                    self.vm.reset_selection_on_update = false;
                    self.finalize_search_results(None);
                } else {
                    self.finalize_search_results(previous_selected_id);
                }
                self.show_or_hide_menu();
                return;
            }
        }

        if trigger == Trigger::Backtick {
            self.backend.start_refresh(Trigger::Backtick);

            let mut generation = self.backend.command_generation();
            if let Some(entry) = self.get_cached_command_results(&needle, generation) {
                let previous_selected_id =
                    self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());
                self.apply_command_results(entry.tokenized, entry.results, previous_selected_id);
                return;
            }

            let mut commands = self.backend.collect_commands();
            if commands.is_empty() {
                let path_env = std::env::var("PATH").unwrap_or_default();
                commands = build_path_commands(&path_env);
                // Update the backend's cache if possible
                if let Some(local) =
                    self.backend.as_any_mut().downcast_mut::<LocalAutocompleteBackend>()
                {
                    let mut state = local.cache_state.lock().unwrap();
                    state.path_commands = Some(commands.clone());
                    state.commands_last_update = Some(Instant::now());
                    state.commands_path_env = Some(path_env);
                    state.command_palette_generation =
                        state.command_palette_generation.wrapping_add(1);
                    generation = state.command_palette_generation;
                }
            }

            let tokenized = tokenize_command_text(&needle);
            let contextual_shell = self.backend.collect_contextual_completions(
                &needle,
                &tokenized,
                SHELL_COMMAND_TIMEOUT,
            );

            let previous_selected_id =
                self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

            let mut results =
                build_command_palette_results(&tokenized, &commands, &contextual_shell);
            results.truncate(COMMAND_RESULTS);

            self.cache_command_results(needle, generation, tokenized.clone(), &results);
            self.apply_command_results(tokenized, results, previous_selected_id);
            return;
        }

        // `@` filename lookup uses a dedicated index to avoid scoring the whole workspace
        // per keystroke.
        if trigger == Trigger::At {
            if !self.backend.has_file_index() {
                // Index build in progress (or failed). Keep the current `@query` context so a
                // later tick can refresh results and open the dropdown without requiring
                // another keystroke.
                self.vm.open = false;
                self.vm.results.clear();
                let _ = self.set_ghost_state(None);
                return;
            }

            let results = self.backend.search_files(needle.as_str());

            let previous_selected_id =
                self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

            self.vm.results = results;
            self.vm.last_applied_id += 1;
            if self.vm.reset_selection_on_update {
                self.vm.selected = 0;
                self.vm.reset_selection_on_update = false;
                self.finalize_search_results(None);
            } else {
                self.finalize_search_results(previous_selected_id);
            }
            self.show_or_hide_menu();
        }
    }

    pub fn menu_state(&self) -> Option<AutocompleteMenuState<'_>> {
        if !self.vm.open {
            return None;
        }

        let context = self.vm.context?;
        if self.vm.results.is_empty() {
            return None;
        }

        let len = self.vm.results.len();
        let selected = self.vm.selected.min(len.saturating_sub(1));

        Some(AutocompleteMenuState {
            context,
            results: &self.vm.results,
            selected_index: selected,
            show_border: self.show_border,
        })
    }

    fn commit_selection(&mut self, textarea: &mut TextArea<'_>, needs_redraw: &mut bool) -> bool {
        if self.vm.results.is_empty() {
            self.close(needs_redraw);
            return false;
        }

        let mut changed = false;
        let mut keep_open = false;

        if let Some(ref token) = self.vm.token {
            if let Some(result) = self.vm.results.get(self.vm.selected) {
                let context = result.item.context;
                if textarea.cursor().0 == token.row {
                    let current_col = textarea.cursor().1;
                    if current_col >= token.start_col {
                        match context {
                            MenuContext::WorkspaceTerms => {
                                self.last_accepted_trigger_token = None;
                                // Workspace term completion: replace the whole current token.
                                let steps_back = current_col - token.start_col;
                                for _ in 0..steps_back {
                                    textarea.move_cursor(tui_textarea::CursorMove::Back);
                                }
                                textarea.start_selection();
                                for _ in 0..steps_back {
                                    textarea.move_cursor(tui_textarea::CursorMove::Forward);
                                }
                                if textarea.cut() {
                                    changed = true;
                                }
                                for ch in result.item.replacement.chars() {
                                    textarea.insert_char(ch);
                                    changed = true;
                                }
                            }
                            MenuContext::Trigger(_) => {
                                // Trigger completions: replace the whole token (including the
                                // leading trigger).
                                let steps_back = current_col - token.start_col;
                                for _ in 0..steps_back {
                                    textarea.move_cursor(tui_textarea::CursorMove::Back);
                                }
                                textarea.start_selection();
                                for _ in 0..steps_back {
                                    textarea.move_cursor(tui_textarea::CursorMove::Forward);
                                }
                                if textarea.cut() {
                                    changed = true;
                                }

                                let mut insertion = result.item.replacement.clone();

                                // Absolute-path completion:
                                // - accepting a directory keeps the menu open and refreshes
                                // - accepting a file closes the menu and keeps suggestions hidden
                                //   while the cursor remains on the accepted file token
                                if matches!(
                                    result.item.context,
                                    MenuContext::Trigger(Trigger::Slash | Trigger::Tilde)
                                ) {
                                    if insertion.ends_with('/') {
                                        keep_open = true;
                                        self.last_accepted_trigger_token = None;
                                    } else {
                                        keep_open = false;
                                        let t = match result.item.context {
                                            MenuContext::Trigger(t) => t,
                                            _ => Trigger::Slash,
                                        };
                                        self.last_accepted_trigger_token =
                                            Some((t, insertion.clone()));
                                    }
                                } else if matches!(
                                    result.item.context,
                                    MenuContext::Trigger(Trigger::At)
                                ) {
                                    // Filename lookup mode: after accepting any suggestion,
                                    // do not re-open suggestions while the cursor remains on
                                    // the exact accepted `@token`.
                                    self.last_accepted_trigger_token =
                                        Some((Trigger::At, insertion.clone()));
                                } else if matches!(
                                    result.item.context,
                                    MenuContext::Trigger(Trigger::Backtick)
                                ) {
                                    // Command palette: keep the palette open to propose
                                    // subcommands when available. We query both static and
                                    // shell-derived completions for the next token.
                                    let tokenized =
                                        self.vm.command_tokens.clone().unwrap_or_else(|| {
                                            tokenize_command_text(&self.vm.query)
                                        });
                                    let applied_path = apply_command_candidate(
                                        &tokenized,
                                        result.item.label.as_str(),
                                    );
                                    let path_refs: Vec<&str> =
                                        applied_path.iter().map(String::as_str).collect();
                                    let more_subcommands =
                                        subcommands_for_path(path_refs.as_slice())
                                            .is_some_and(|subs| !subs.is_empty())
                                            || !self
                                                .backend
                                                .collect_contextual_completions(
                                                    &format!("{} ", applied_path.join(" ")),
                                                    &TokenizedCommand {
                                                        tokens: applied_path.clone(),
                                                        active_index: applied_path
                                                            .len()
                                                            .saturating_sub(1),
                                                        trailing_space: true,
                                                    },
                                                    SHELL_COMMAND_TIMEOUT,
                                                )
                                                .is_empty();
                                    keep_open = more_subcommands;
                                    self.last_accepted_trigger_token = None;
                                    if keep_open {
                                        // Leave the command "open": drop trailing backtick (even if
                                        // whitespace follows it) and ensure a trailing space so the
                                        // next token can be suggested without inserting a duplicate
                                        // backtick.
                                        while insertion.ends_with(char::is_whitespace) {
                                            insertion.pop();
                                        }
                                        if insertion.ends_with('`') {
                                            insertion.pop();
                                        }
                                        if !insertion.ends_with(' ') {
                                            insertion.push(' ');
                                        }
                                    }
                                } else {
                                    self.last_accepted_trigger_token = None;
                                }

                                for ch in insertion.chars() {
                                    textarea.insert_char(ch);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        if keep_open {
            self.suspended = false;
            self.after_textarea_change(textarea, needs_redraw);
            *needs_redraw = true;
            changed
        } else {
            self.close(needs_redraw);
            // Suspend autocomplete to prevent immediate re-opening after selection
            // (similar to ESC key behavior), except for command palette which
            // keeps `keep_open` true.
            self.suspended = true;
            changed
        }
    }

    /// Close the autocomplete menu and clear any pending state.
    pub fn close(&mut self, needs_redraw: &mut bool) {
        let was_open = self.vm.open;
        self.vm.open = false;
        self.vm.context = None;
        self.vm.results.clear();
        self.vm.selected = 0;
        self.vm.token = None;
        self.vm.query.clear();
        self.vm.command_tokens = None;
        self.cancel_pending_search();
        let ghost_changed = self.set_ghost_state(None);
        if was_open || ghost_changed {
            *needs_redraw = true;
        }
    }

    fn constrain_selected(&mut self) {
        if self.vm.results.is_empty() {
            self.vm.selected = 0;
            return;
        }
        if self.vm.selected >= self.vm.results.len() {
            self.vm.selected = self.vm.results.len().saturating_sub(1);
        }
    }
}

// ========================================================================
// Free functions — token extraction
// ========================================================================

fn extract_token(textarea: &TextArea<'_>) -> Option<(Trigger, TokenPosition, String)> {
    let (row, col) = textarea.cursor();
    let line = textarea.lines().get(row)?;

    let mut current_char = 0usize;
    let mut cursor_byte = line.len();
    for (byte_idx, _ch) in line.char_indices() {
        if current_char == col {
            cursor_byte = byte_idx;
            break;
        }
        current_char += 1;
    }
    if current_char == col {
        cursor_byte = cursor_byte.min(line.len());
    }

    let prefix = &line[..cursor_byte];
    let positions: Vec<(usize, usize, char)> = prefix
        .char_indices()
        .enumerate()
        .map(|(char_idx, (byte_idx, ch))| (char_idx, byte_idx, ch))
        .collect();

    // Command palette: if there's an unmatched backtick before the cursor, stay in backtick mode
    // regardless of internal whitespace.
    let before_cursor = &line[..cursor_byte];
    if before_cursor.matches('`').count() % 2 == 1 {
        if let Some(trigger_byte_idx) = before_cursor.rfind('`') {
            let trigger_char_idx = positions
                .iter()
                .find_map(|(char_idx, byte_idx, _)| {
                    (*byte_idx == trigger_byte_idx).then_some(*char_idx)
                })
                .unwrap_or(0);
            let query = before_cursor[trigger_byte_idx + '`'.len_utf8()..].to_string();
            return Some((
                Trigger::Backtick,
                TokenPosition {
                    row,
                    start_col: trigger_char_idx,
                },
                query,
            ));
        }
    }

    // Identify the start of the current token (bounded by whitespace).
    // Triggers are only recognized at the token start; characters like '/' inside an `@` query
    // must remain literal query text (no provider switching mid-token).
    let mut token_start_char_idx = 0usize;
    for &(char_idx, _byte_idx, ch) in positions.iter().rev() {
        if is_token_boundary(ch) {
            token_start_char_idx = char_idx + 1;
            break;
        }
        token_start_char_idx = char_idx;
    }

    let (trigger, trigger_byte_idx) = match positions.get(token_start_char_idx) {
        Some((_idx, byte_idx, '@')) => (Trigger::At, *byte_idx),
        Some((_idx, byte_idx, '/')) => (Trigger::Slash, *byte_idx),
        Some((_idx, byte_idx, '~')) => (Trigger::Tilde, *byte_idx),
        Some((_idx, byte_idx, '`')) => (Trigger::Backtick, *byte_idx),
        _ => return None,
    };

    // Ensure this is truly at a token boundary (start of line or preceded by whitespace).
    if token_start_char_idx > 0 {
        let (_, _, prev) = positions[token_start_char_idx - 1];
        if !is_token_boundary(prev) {
            return None;
        }
    }

    let query = prefix[trigger_byte_idx + trigger.as_char().len_utf8()..].to_string();

    Some((
        trigger,
        TokenPosition {
            row,
            start_col: token_start_char_idx,
        },
        query,
    ))
}

fn is_token_boundary(ch: char) -> bool {
    // Treat opening quotes as boundaries so triggers work inside quotes, e.g. `"/usr"` or `'~/x'`.
    ch.is_whitespace() || matches!(ch, '"' | '\'')
}

fn extract_plain_prefix(textarea: &TextArea<'_>) -> Option<(TokenPosition, String)> {
    let (row, col) = textarea.cursor();
    let line = textarea.lines().get(row)?;

    if line.is_empty() || col == 0 {
        return None;
    }

    let positions: Vec<(usize, usize, char)> = line
        .char_indices()
        .enumerate()
        .map(|(char_idx, (byte_idx, ch))| (char_idx, byte_idx, ch))
        .collect();

    let char_count = positions.len();
    let mut cursor_byte = line.len();
    if col < char_count {
        cursor_byte = positions[col].1;
    }

    // Only offer workspace-term completion when the cursor is at the end of the current token.
    // If the cursor is in the middle of a token (next character is not whitespace), do not
    // activate.
    if col < char_count {
        let (_, _, next_ch) = positions[col];
        if !is_token_boundary(next_ch) {
            return None;
        }
    }

    let mut start_char = col.min(char_count);
    let mut start_byte = cursor_byte;

    while start_char > 0 {
        let (_, byte_idx, ch) = positions[start_char - 1];
        if is_token_boundary(ch) {
            break;
        }
        start_char -= 1;
        start_byte = byte_idx;
    }

    if start_char == col {
        return None;
    }

    let prefix = line[start_byte..cursor_byte].to_string();
    if prefix.is_empty() {
        return None;
    }

    // "Plain arguments" only: do not offer workspace-term completion when the token begins with
    // a trigger character (`@`, `/`, `~`, or '`').
    if matches!(prefix.chars().next(), Some('@' | '/' | '~' | '`')) {
        return None;
    }

    Some((
        TokenPosition {
            row,
            start_col: start_char,
        },
        prefix,
    ))
}

fn compute_remainder(candidate: &str, typed_prefix: &str, case_sensitive: bool) -> Option<String> {
    if candidate.starts_with(typed_prefix) {
        let skip = typed_prefix.chars().count();
        return Some(candidate.chars().skip(skip).collect());
    }

    if case_sensitive {
        return None;
    }

    let candidate_lower = candidate.to_lowercase();
    let typed_lower = typed_prefix.to_lowercase();
    if candidate_lower.starts_with(&typed_lower) {
        let skip = typed_prefix.chars().count();
        Some(candidate.chars().skip(skip).collect())
    } else {
        None
    }
}

// ========================================================================
// Free functions — command palette helpers
// ========================================================================

fn tokenize_command_text(input: &str) -> TokenizedCommand {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in input.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }

        match ch {
            '\\' if !in_single => {
                escape = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
            }
            '\'' if !in_double => {
                in_single = !in_single;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }

    let trailing_space = input.chars().last().is_some_and(|c| c.is_whitespace());
    if trailing_space {
        if !current.is_empty() {
            tokens.push(current);
        }
        tokens.push(String::new());
    } else if !current.is_empty() {
        tokens.push(current);
    }

    if tokens.is_empty() {
        tokens.push(String::new());
    }

    let active_index = tokens.len().saturating_sub(1);

    TokenizedCommand {
        tokens,
        active_index,
        trailing_space,
    }
}

fn apply_command_candidate(tokenized: &TokenizedCommand, candidate: &str) -> Vec<String> {
    let mut tokens = tokenized.tokens.clone();
    if tokens.is_empty() || tokenized.active_index >= tokens.len() {
        tokens.push(candidate.to_string());
    } else {
        tokens[tokenized.active_index] = candidate.to_string();
    }
    tokens.retain(|tok| !tok.is_empty());
    tokens
}

fn active_parent_path(tokenized: &TokenizedCommand) -> Vec<&str> {
    tokenized
        .tokens
        .iter()
        .take(tokenized.active_index)
        .filter(|tok| !tok.is_empty())
        .map(String::as_str)
        .collect()
}

fn build_command_palette_results(
    tokenized: &TokenizedCommand,
    commands: &[CommandEntry],
    contextual: &[CommandEntry],
) -> Vec<ScoredMatch> {
    let active = tokenized.tokens.get(tokenized.active_index).cloned().unwrap_or_default();
    let parent_path = active_parent_path(tokenized);

    let mut results: Vec<ScoredMatch> = if tokenized.active_index == 0 {
        let mut seen: HashSet<&str> = HashSet::new();
        commands
            .iter()
            .chain(contextual.iter())
            .filter(|entry| seen.insert(entry.name()))
            .filter(|entry| active.is_empty() || entry.name().starts_with(&active))
            .map(|entry| {
                let replacement = build_command_replacement(tokenized, entry.name());
                let prefix_len = active.len().min(entry.name().len());
                ScoredMatch {
                    item: Item {
                        id: format!("cmd::{}", entry.name()),
                        context: MenuContext::Trigger(Trigger::Backtick),
                        label: entry.name().to_string(),
                        detail: None,
                        replacement,
                        command_source: Some(entry.source()),
                    },
                    score: entry.name().len() as u32,
                    indices: (0..prefix_len).collect(),
                }
            })
            .collect()
    } else {
        let subcommands = subcommands_for_path(parent_path.as_slice()).unwrap_or(&[]);
        let id_prefix = if parent_path.is_empty() {
            tokenized.tokens.first().cloned().unwrap_or_default()
        } else {
            parent_path.join("::")
        };
        let mut merged: Vec<CommandEntry> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();

        for name in subcommands {
            if seen.insert(name) {
                merged.push(CommandEntry::new(
                    (*name).to_string(),
                    None,
                    CommandSource::Path,
                ));
            }
        }
        for entry in contextual {
            if seen.insert(entry.name()) {
                merged.push(entry.clone());
            }
        }

        merged
            .into_iter()
            .filter(|entry| active.is_empty() || entry.name().starts_with(&active))
            .map(|entry| {
                let replacement = build_subcommand_replacement(tokenized, entry.name());
                let label = entry.name().to_string();
                let label_len = label.len();
                let prefix_len = active.len().min(label_len);
                ScoredMatch {
                    item: Item {
                        id: if id_prefix.is_empty() {
                            format!("subcommand::{label}")
                        } else {
                            format!("{id_prefix}::{label}")
                        },
                        context: MenuContext::Trigger(Trigger::Backtick),
                        label,
                        detail: None,
                        replacement,
                        command_source: Some(entry.source()),
                    },
                    score: label_len as u32,
                    indices: (0..prefix_len).collect(),
                }
            })
            .collect()
    };

    fn command_source_rank(item: &Item) -> u8 {
        match item.command_source {
            Some(CommandSource::Shell) => 2,
            Some(CommandSource::Contextual) => 1,
            _ => 0,
        }
    }

    results.sort_by(|a, b| {
        let rank_a = command_source_rank(&a.item);
        let rank_b = command_source_rank(&b.item);
        rank_b.cmp(&rank_a).then_with(|| {
            let prefix_a = a.indices.len();
            let prefix_b = b.indices.len();
            prefix_b
                .cmp(&prefix_a)
                .then_with(|| a.item.label.len().cmp(&b.item.label.len()))
                .then_with(|| a.item.label.cmp(&b.item.label))
        })
    });
    results
}

fn build_command_replacement(tokenized: &TokenizedCommand, candidate: &str) -> String {
    build_command_string(tokenized, candidate, tokenized.active_index)
}

fn build_subcommand_replacement(tokenized: &TokenizedCommand, candidate: &str) -> String {
    build_command_string(tokenized, candidate, tokenized.active_index)
}

fn build_command_string(
    tokenized: &TokenizedCommand,
    candidate: &str,
    replace_index: usize,
) -> String {
    let mut out = String::from("`");
    for (idx, tok) in tokenized.tokens.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if idx == replace_index {
            out.push_str(candidate);
        } else {
            out.push_str(tok);
        }
    }

    if tokenized.tokens.is_empty() {
        out.push_str(candidate);
    } else if replace_index >= tokenized.tokens.len() {
        if !tokenized.tokens.is_empty() {
            out.push(' ');
        }
        out.push_str(candidate);
    }

    out.push('`');
    if tokenized.trailing_space {
        out.push(' ');
    }
    out
}

struct CommandSubcommands {
    path: &'static [&'static str],
    subcommands: &'static [&'static str],
}

const COMMAND_SUBCOMMANDS: &[CommandSubcommands] = &[
    CommandSubcommands {
        path: &["git"],
        subcommands: &[
            "add", "commit", "checkout", "status", "push", "pull", "fetch", "remote",
        ],
    },
    CommandSubcommands {
        path: &["git", "remote"],
        subcommands: &["add", "rename", "remove", "set-url", "show", "prune"],
    },
    CommandSubcommands {
        path: &["cargo"],
        subcommands: &["build", "check", "test", "run", "fmt", "clippy"],
    },
    CommandSubcommands {
        path: &["npm"],
        subcommands: &["install", "run", "test", "start"],
    },
    CommandSubcommands {
        path: &["yarn"],
        subcommands: &["install", "run", "test", "start"],
    },
    CommandSubcommands {
        path: &["pnpm"],
        subcommands: &["install", "run", "test", "start"],
    },
    CommandSubcommands {
        path: &["docker"],
        subcommands: &["build", "run", "pull", "push", "compose"],
    },
    CommandSubcommands {
        path: &["docker", "compose"],
        subcommands: &["build", "up", "down", "logs", "ps"],
    },
];

fn subcommands_for_path(path: &[&str]) -> Option<&'static [&'static str]> {
    COMMAND_SUBCOMMANDS
        .iter()
        .find(|entry| entry.path == path)
        .map(|entry| entry.subcommands)
}
