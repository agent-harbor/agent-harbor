// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::cmp::{Ordering, min};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nucleo_matcher::pattern::Pattern;
use tui_textarea::TextArea;

use ah_core::{
    DefaultWorkspaceTermsEnumerator, LookupOutcome, TermEntry, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator,
};
use ah_repo::VcsRepo;
use ah_workflows::WorkspaceWorkflowsEnumerator;
use anyhow::Result;

pub const MAX_RESULTS: usize = 50_000; // High ceiling to allow full navigation through large result sets
pub const MENU_WIDTH: u16 = 48;
pub const MAX_MENU_HEIGHT: u16 = 10;
#[allow(dead_code)] // Placeholder for future async debounce of indexing queries.
const DEFAULT_QUERY_DEBOUNCE: Duration = Duration::from_millis(80);
const FILE_LOOKUP_QUERY_DEBOUNCE: Duration = Duration::from_millis(30);
/// While the `@` menu is open, rebuild the workspace file index at most this often.
const FILE_LOOKUP_REFRESH_INTERVAL: Duration = Duration::from_millis(5_000);

const FILE_LOOKUP_SHORT_QUERY_LEN: usize = 2;
const FILE_LOOKUP_MAX_TRIGRAMS: usize = 6;
const FILE_LOOKUP_CANDIDATE_CAP: usize = 1_500;
const FILE_LOOKUP_RESULTS: usize = 25;
const FILE_LOOKUP_BASENAME_BONUS: u32 = 32;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Trigger {
    Slash,
    At,
}

impl Trigger {
    pub fn as_char(self) -> char {
        match self {
            Trigger::Slash => '/',
            Trigger::At => '@',
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Trigger::Slash => "Workflow",
            Trigger::At => "File",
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
            MenuContext::Trigger(trigger) => Some(trigger.as_char()),
            MenuContext::WorkspaceTerms => None,
        }
    }
}

/// Dependencies needed for autocomplete functionality
#[derive(Clone)]
pub struct AutocompleteDependencies {
    pub workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
    pub workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
    pub workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
    pub settings: crate::settings::Settings,
}

impl AutocompleteDependencies {
    /// Create autocomplete dependencies from a VscRepo instance
    pub fn from_vcs_repo(vcs_repo: VcsRepo, settings: crate::settings::Settings) -> Result<Self> {
        use ah_workflows::{WorkflowConfig, WorkflowProcessor};

        let repo = Arc::new(vcs_repo);

        // Create workspace workflows enumerator first
        let config = WorkflowConfig::default();
        let workflow_processor = WorkflowProcessor::for_repo(config, repo.root())
            .unwrap_or_else(|_| WorkflowProcessor::new(WorkflowConfig::default()));
        let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
            Arc::new(workflow_processor);

        // Create workspace files enumerator from the VcsRepo
        let workspace_files: Arc<dyn WorkspaceFilesEnumerator> = repo.clone();

        // Create workspace terms enumerator (background indexing)
        let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
            DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
        );

        Ok(Self {
            workspace_files,
            workspace_workflows,
            workspace_terms,
            settings,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub context: MenuContext,
    pub label: String,
    pub detail: Option<String>,
    pub replacement: String,
}

#[derive(Debug, Clone, Default)]
struct InlineMenuViewModel {
    open: bool,
    context: Option<MenuContext>,
    query: String,
    selected: usize,
    results: Vec<ScoredMatch>,
    token: Option<TokenPosition>,
    last_applied_id: u64,
    last_query_time: Option<Instant>,
    pending_search: bool,
    reset_selection_on_update: bool,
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

pub struct InlineAutocomplete {
    vm: InlineMenuViewModel,
    dependencies: Arc<AutocompleteDependencies>,
    show_border: bool,
    terms_menu_enabled: bool,
    suspended: bool,
    // Caching for fast autocomplete - shared for async access
    // Single Mutex protects entire cache state for thread-safe updates
    pub cache_state: Arc<std::sync::Mutex<CacheState>>,
    ghost: Option<GhostState>,
    // Cached fuzzy matching objects for performance
    matcher: nucleo_matcher::Matcher,
    last_pattern: Option<(String, nucleo_matcher::pattern::Pattern)>,
    // Incremental search cache
    last_search_results: Option<(Trigger, Vec<ScoredMatch>)>,
}

#[derive(Clone, Debug)]
pub struct CacheState {
    pub files_index: Option<Arc<WorkspaceIndex>>,
    pub workflows: Option<Vec<String>>,
    pub files_refresh_in_progress: bool,
    pub workflows_refresh_in_progress: bool,
    pub files_last_update: Option<Instant>,
    pub workflows_last_update: Option<Instant>,
}

impl Clone for InlineAutocomplete {
    fn clone(&self) -> Self {
        Self {
            vm: self.vm.clone(),
            dependencies: Arc::clone(&self.dependencies),
            show_border: self.show_border,
            terms_menu_enabled: self.terms_menu_enabled,
            suspended: self.suspended,
            cache_state: Arc::clone(&self.cache_state),
            ghost: self.ghost.clone(),
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,        // Don't clone pattern cache
            last_search_results: None, // Don't clone search cache
        }
    }
}

#[derive(Clone, Debug)]
pub struct ScoredMatch {
    pub item: Item,
    pub score: u32,
    pub indices: Vec<usize>,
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

impl InlineAutocomplete {
    pub fn with_dependencies(dependencies: Arc<AutocompleteDependencies>) -> Self {
        let show_border = dependencies.settings.autocomplete_show_border();
        let terms_menu_enabled = dependencies.settings.workspace_terms_menu();
        Self {
            vm: InlineMenuViewModel::default(),
            dependencies,
            show_border,
            terms_menu_enabled,
            suspended: false,
            cache_state: Arc::new(std::sync::Mutex::new(CacheState {
                files_index: None,
                workflows: None,
                files_refresh_in_progress: false,
                workflows_refresh_in_progress: false,
                files_last_update: None,
                workflows_last_update: None,
            })),
            ghost: None,
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
            last_search_results: None,
        }
    }

    /// Create a minimal InlineAutocomplete for testing (without real dependencies)
    /// This creates an instance suitable for rendering tests where autocomplete is not actively used
    ///
    /// **Note:** This is a test helper method and should only be used in tests
    pub fn new_for_test() -> Self {
        use std::sync::Arc;

        Self {
            vm: InlineMenuViewModel::default(),
            // Use a stub dependencies that won't be called during rendering
            dependencies: Arc::new(AutocompleteDependencies {
                settings: crate::settings::Settings::default(),
                workspace_files: Arc::new(EmptyWorkspaceFiles),
                workspace_workflows: Arc::new(EmptyWorkspaceWorkflows),
                workspace_terms: Arc::new(EmptyWorkspaceTerms),
            }),
            show_border: false,
            terms_menu_enabled: false,
            suspended: true, // Suspended so it won't try to use dependencies
            cache_state: Arc::new(std::sync::Mutex::new(CacheState {
                files_index: None,
                workflows: None,
                files_refresh_in_progress: false,
                workflows_refresh_in_progress: false,
                files_last_update: None,
                workflows_last_update: None,
            })),
            ghost: None,
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
            last_search_results: None,
        }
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

    fn start_cache_refresh_for(&mut self, trigger: Trigger) {
        let should_refresh = {
            let state = self.cache_state.lock().unwrap();
            match trigger {
                Trigger::At => {
                    if state.files_refresh_in_progress {
                        return;
                    }
                    match (state.files_index.as_ref(), state.files_last_update) {
                        (None, _) => true,
                        (Some(_), None) => true,
                        (Some(_), Some(last)) => last.elapsed() >= FILE_LOOKUP_REFRESH_INTERVAL,
                    }
                }
                Trigger::Slash => {
                    if state.workflows_refresh_in_progress {
                        return;
                    }
                    state.workflows.is_none()
                }
            }
        };

        if !should_refresh {
            return;
        }

        let dependencies = Arc::clone(&self.dependencies);
        let cache_state = Arc::clone(&self.cache_state);

        match trigger {
            Trigger::At => {
                {
                    let mut state = cache_state.lock().unwrap();
                    if state.files_refresh_in_progress {
                        return;
                    }
                    state.files_refresh_in_progress = true;
                }

                let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let files_result = tokio::task::spawn_blocking(move || {
                            Some(Arc::new(WorkspaceIndex::build(&root)))
                        })
                        .await
                        .unwrap_or_else(|_| Some(Arc::new(WorkspaceIndex::empty())));

                        let mut state = cache_state.lock().unwrap();
                        state.files_index = files_result;
                        state.files_refresh_in_progress = false;
                        state.files_last_update = Some(Instant::now());
                    });
                } else {
                    let files = Arc::new(WorkspaceIndex::build(&root));
                    let mut state = cache_state.lock().unwrap();
                    state.files_index = Some(files);
                    state.files_refresh_in_progress = false;
                    state.files_last_update = Some(Instant::now());
                }
            }
            Trigger::Slash => {
                {
                    let mut state = cache_state.lock().unwrap();
                    if state.workflows_refresh_in_progress {
                        return;
                    }
                    state.workflows_refresh_in_progress = true;
                }

                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let workflows_result = match dependencies
                            .workspace_workflows
                            .enumerate_workflow_commands()
                            .await
                        {
                            Ok(commands) => Some(commands.into_iter().map(|c| c.name).collect()),
                            Err(_) => Some(Vec::new()),
                        };

                        let mut state = cache_state.lock().unwrap();
                        state.workflows = workflows_result;
                        state.workflows_refresh_in_progress = false;
                        state.workflows_last_update = Some(Instant::now());
                    });
                } else {
                    let mut state = cache_state.lock().unwrap();
                    state.workflows = Some(Vec::new());
                    state.workflows_refresh_in_progress = false;
                    state.workflows_last_update = Some(Instant::now());
                }
            }
        }
    }

    pub fn notify_text_input(&mut self) {
        self.suspended = false;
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

    /// Try to perform incremental search using cached results
    fn try_incremental_search(
        &mut self,
        trigger: Trigger,
        needle: &str,
    ) -> Option<Vec<ScoredMatch>> {
        let (last_trigger, last_results) = self.last_search_results.as_ref()?;

        // Only incremental search if same trigger and needle is longer
        if *last_trigger != trigger || needle.len() <= last_results.len().min(3) {
            return None;
        }

        // Check if needle starts with any of our cached results' labels
        let base_candidate = last_results.iter().find(|result| {
            result.item.label.starts_with(needle) || needle.starts_with(&result.item.label)
        })?;

        // If needle is an extension of the base candidate, we can refine
        if needle.starts_with(&base_candidate.item.label) {
            // Filter results to only include those that start with the needle
            let filtered_results: Vec<ScoredMatch> = last_results
                .iter()
                .filter(|result| result.item.label.starts_with(needle))
                .cloned()
                .collect();

            if !filtered_results.is_empty() {
                return Some(filtered_results);
            }
        }

        None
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
        // Show menu if we have results, hide if empty
        if self.vm.results.is_empty() {
            self.close(&mut false);
        } else {
            self.vm.open = true;
        }
    }

    /// Calculate dynamic result limit based on query characteristics
    fn calculate_dynamic_limit(&self, needle: &str) -> usize {
        let base_limit = match needle.len() {
            0..=2 => 10,      // Very few results for short queries
            3..=5 => 25,      // Moderate results for medium queries
            _ => MAX_RESULTS, // Full results for longer queries
        };

        // Further reduce limit if user is typing quickly (has pending debounced search)
        if self.vm.pending_search {
            base_limit.min(15)
        } else {
            base_limit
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

        // Keep `@` mode live-updating while the dropdown is open.
        if trigger == Trigger::At {
            self.start_cache_refresh_for(Trigger::At);
        }

        let cache_changed = {
            let state = self.cache_state.lock().unwrap();
            match trigger {
                Trigger::At => {
                    state
                        .files_last_update
                        .is_some_and(|update_time| update_time.elapsed().as_millis() < 100)
                        && !state.files_refresh_in_progress
                }
                Trigger::Slash => {
                    state
                        .workflows_last_update
                        .is_some_and(|update_time| update_time.elapsed().as_millis() < 100)
                        && !state.workflows_refresh_in_progress
                }
            }
        };

        if cache_changed {
            let current_query = self.vm.query.clone();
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

        let outcome = self.dependencies.workspace_terms.lookup(&prefix, MAX_RESULTS.min(64));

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
                    // Query changed – refresh suggestions immediately.
                    //
                    // For `@` filename lookup we strongly prefer responsiveness: the index makes
                    // searches cheap enough to run on every keystroke.
                    //
                    // For other triggers we keep the debounce behaviour.
                    if trigger == Trigger::At {
                        self.vm.pending_search = false;
                        self.perform_search_immediate(trigger, query);
                    } else {
                        self.vm.last_query_time = Some(Instant::now());
                        self.vm.pending_search = true;
                        // For short queries, perform search immediately for responsiveness
                        if query.len() <= 2 {
                            self.perform_search_immediate(trigger, query);
                        }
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
                self.vm.pending_search = false;
                self.vm.reset_selection_on_update = false;

                // Perform search immediately for new triggers
                self.perform_search_immediate(trigger, query);
                let ghost_changed = self.update_menu_ghost();
                if ghost_changed {
                    *needs_redraw = true;
                }
                *needs_redraw = true;
            }
        } else {
            let was_open = self.vm.open;
            let prev_context = self.vm.context;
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
                Some(MenuContext::Trigger(_)) => DEFAULT_QUERY_DEBOUNCE,
                _ => DEFAULT_QUERY_DEBOUNCE,
            };
            if last_time.elapsed() >= debounce {
                self.vm.pending_search = false;
                if let Some(MenuContext::Trigger(trigger)) = self.vm.context {
                    self.perform_search_immediate(trigger, self.vm.query.clone());
                    return true;
                }
            }
        }
        false
    }

    fn perform_search_immediate(&mut self, trigger: Trigger, needle: String) {
        // Hide menu if query is empty
        if needle.is_empty() {
            self.close(&mut false);
            return;
        }

        // Start cache loading if needed (non-blocking)
        self.start_cache_refresh_for(trigger);

        // Try incremental search first
        if let Some(results) = self.try_incremental_search(trigger, &needle) {
            self.vm.results = results;
            self.vm.last_applied_id += 1;
            self.vm.selected = 0;
            self.update_menu_ghost();
            self.show_or_hide_menu();
            self.last_search_results = Some((trigger, self.vm.results.clone()));
            return;
        }

        // `@` filename lookup uses a dedicated index to avoid scoring the whole workspace
        // per keystroke.
        if trigger == Trigger::At {
            let index = {
                let cache_state = self.cache_state.lock().unwrap();
                cache_state.files_index.clone()
            };

            let Some(index) = index else {
                // Index build in progress (or failed). Keep the current `@query` context so a
                // later tick can refresh results and open the dropdown without requiring
                // another keystroke.
                self.vm.open = false;
                self.vm.results.clear();
                let _ = self.set_ghost_state(None);
                return;
            };

            let results = index.search(
                needle.as_str(),
                &mut self.matcher,
                &mut self.last_pattern,
                &self.vm,
            );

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
            self.last_search_results = Some((trigger, self.vm.results.clone()));
            return;
        }

        // Fall back to full search for other triggers.
        let candidates = {
            let cache_state = self.cache_state.lock().unwrap();
            cache_state.workflows.as_ref().cloned().unwrap_or_default()
        };

        // Reuse or create fuzzy matching objects
        let pattern = if let Some((ref cached_needle, ref cached_pattern)) = self.last_pattern {
            if cached_needle == &needle {
                // Reuse existing pattern for same needle
                cached_pattern.clone()
            } else {
                // Create new pattern and cache it
                let new_pattern = Pattern::new(
                    needle.as_str(),
                    nucleo_matcher::pattern::CaseMatching::Ignore,
                    nucleo_matcher::pattern::Normalization::Smart,
                    nucleo_matcher::pattern::AtomKind::Fuzzy,
                );
                self.last_pattern = Some((needle.clone(), new_pattern.clone()));
                new_pattern
            }
        } else {
            // Create new pattern and cache it
            let new_pattern = Pattern::new(
                needle.as_str(),
                nucleo_matcher::pattern::CaseMatching::Ignore,
                nucleo_matcher::pattern::Normalization::Smart,
                nucleo_matcher::pattern::AtomKind::Fuzzy,
            );
            self.last_pattern = Some((needle.clone(), new_pattern.clone()));
            new_pattern
        };

        let mut results: Vec<ScoredMatch> = candidates
            .iter()
            .filter_map(|candidate| {
                let haystack = nucleo_matcher::Utf32String::from(candidate.as_str());
                let full_score = pattern.score(haystack.slice(..), &mut self.matcher)?;

                let score = if trigger == Trigger::At {
                    // Basename-focused ranking while still matching full relative path.
                    let base = candidate.trim_end_matches('/');
                    let basename = base.rsplit('/').next().unwrap_or(base);
                    let basename_haystack = nucleo_matcher::Utf32String::from(basename);
                    let basename_score =
                        pattern.score(basename_haystack.slice(..), &mut self.matcher).unwrap_or(0);
                    full_score.saturating_add(basename_score.saturating_mul(2))
                } else {
                    full_score
                };

                Some(ScoredMatch {
                    item: Item {
                        id: candidate.clone(),
                        context: MenuContext::Trigger(trigger),
                        label: candidate.clone(),
                        detail: None, // Could add more details later
                        replacement: format!("{}{}", trigger.as_char(), candidate),
                    },
                    score,
                    indices: Vec::new(), // Indices not supported in this version
                })
            })
            .collect();

        // Sort by score (higher is better)
        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.item.label.cmp(&b.item.label)));

        // Dynamic result limiting based on query characteristics
        let dynamic_limit = self.calculate_dynamic_limit(&needle);
        results.truncate(dynamic_limit);

        let previous_selected_id =
            self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

        // Update results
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
        self.last_search_results = Some((trigger, self.vm.results.clone()));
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

        if let Some(ref token) = self.vm.token {
            if let Some(result) = self.vm.results.get(self.vm.selected) {
                let context = result.item.context;
                if textarea.cursor().0 == token.row {
                    let current_col = textarea.cursor().1;
                    if current_col >= token.start_col {
                        match context {
                            MenuContext::WorkspaceTerms => {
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
                                for ch in result.item.replacement.chars() {
                                    textarea.insert_char(ch);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        self.close(needs_redraw);
        // Suspend autocomplete to prevent immediate re-opening after selection
        // (similar to ESC key behavior)
        self.suspended = true;
        changed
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
    ch.is_whitespace()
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
    // a trigger character (`@`, `/`, or '`').
    if matches!(prefix.chars().next(), Some('@' | '/' | '`')) {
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

#[derive(Clone, Debug)]
struct FileEntry {
    id: u32,
    /// Relative path as displayed/inserted (directories end with `/`).
    path: String,
    /// Normalized for searching (lowercased, `/` separators, directories end with `/`).
    norm: String,
    /// Byte offset in `norm` where basename starts.
    base_off: usize,
}

#[derive(Clone, Debug)]
pub struct WorkspaceIndex {
    entries: Vec<FileEntry>,
    path_sorted: Vec<(String, u32)>,
    tri_index: HashMap<u32, Vec<u32>>,
}

impl WorkspaceIndex {
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
            path_sorted: Vec::new(),
            tri_index: HashMap::new(),
        }
    }

    pub fn build(root: &Path) -> Self {
        let mut raw_paths = scan_filesystem_entries_fast(root);
        Self::build_from_paths(&mut raw_paths)
    }

    /// Test helper: build an index from a pre-populated list of relative paths.
    ///
    /// Paths should be normalized to use `/` separators and include a trailing `/` for
    /// directories (matching insertion semantics).
    pub fn build_for_test(paths: Vec<String>) -> Self {
        let mut raw_paths = paths;
        Self::build_from_paths(&mut raw_paths)
    }

    fn build_from_paths(raw_paths: &mut Vec<String>) -> Self {
        raw_paths.sort();
        raw_paths.dedup();

        let mut entries = Vec::with_capacity(raw_paths.len());
        for (id, path) in raw_paths.drain(..).enumerate() {
            let norm = normalize_path_for_search(&path);
            let base_off = norm.rfind('/').map(|i| i + 1).unwrap_or(0);
            entries.push(FileEntry {
                id: id as u32,
                path,
                norm,
                base_off,
            });
        }

        let mut path_sorted = Vec::with_capacity(entries.len());
        let mut tri_index: HashMap<u32, Vec<u32>> = HashMap::new();

        for entry in &entries {
            // Prefix fallback should match the full relative path (spec behavior).
            path_sorted.push((entry.norm.clone(), entry.id));

            // Trigram prefilter is built from full path to preserve recall for queries like
            // "sr/ma" -> "src/main.rs".
            for tri in trigrams_unique(entry.norm.as_bytes()) {
                tri_index.entry(tri).or_default().push(entry.id);
            }
        }

        path_sorted.sort_by(|(a_name, a_id), (b_name, b_id)| {
            a_name.cmp(b_name).then_with(|| a_id.cmp(b_id))
        });

        // Sort and dedup posting lists for fast intersection.
        for list in tri_index.values_mut() {
            list.sort_unstable();
            list.dedup();
        }

        Self {
            entries,
            path_sorted,
            tri_index,
        }
    }

    fn search(
        &self,
        query: &str,
        matcher: &mut nucleo_matcher::Matcher,
        pattern_cache: &mut Option<(String, Pattern)>,
        vm: &InlineMenuViewModel,
    ) -> Vec<ScoredMatch> {
        let query_norm = normalize_path_for_search(query);
        if query_norm.is_empty() {
            return Vec::new();
        }

        let candidate_ids = if query_norm.len() <= FILE_LOOKUP_SHORT_QUERY_LEN {
            self.prefix_candidates(&query_norm, FILE_LOOKUP_RESULTS.min(128))
        } else {
            self.trigram_candidates(&query_norm)
        };

        if candidate_ids.is_empty() {
            return Vec::new();
        }

        let pattern = if let Some((ref cached, ref pat)) = pattern_cache {
            if cached == &query_norm {
                pat.clone()
            } else {
                let pat = Pattern::new(
                    query_norm.as_str(),
                    nucleo_matcher::pattern::CaseMatching::Ignore,
                    nucleo_matcher::pattern::Normalization::Smart,
                    nucleo_matcher::pattern::AtomKind::Fuzzy,
                );
                *pattern_cache = Some((query_norm.clone(), pat.clone()));
                pat
            }
        } else {
            let pat = Pattern::new(
                query_norm.as_str(),
                nucleo_matcher::pattern::CaseMatching::Ignore,
                nucleo_matcher::pattern::Normalization::Smart,
                nucleo_matcher::pattern::AtomKind::Fuzzy,
            );
            *pattern_cache = Some((query_norm.clone(), pat.clone()));
            pat
        };

        // Score only prefiltered candidates.
        let mut results: Vec<ScoredMatch> = candidate_ids
            .into_iter()
            .filter_map(|id| {
                let entry = self.entries.get(id as usize)?;
                let full_hay = nucleo_matcher::Utf32String::from(entry.norm.as_str());
                let full_score = pattern.score(full_hay.slice(..), matcher)?;

                let basename = &entry.norm[entry.base_off..];
                let base_hay = nucleo_matcher::Utf32String::from(basename);
                let base_score = pattern.score(base_hay.slice(..), matcher).unwrap_or(0);

                let score = (base_score.saturating_add(FILE_LOOKUP_BASENAME_BONUS)).max(full_score);

                Some(ScoredMatch {
                    item: Item {
                        id: entry.path.clone(),
                        context: vm.context.unwrap_or(MenuContext::Trigger(Trigger::At)),
                        label: entry.path.clone(),
                        detail: None,
                        replacement: format!("@{}", entry.path),
                    },
                    score,
                    indices: Vec::new(),
                })
            })
            .collect();

        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.item.label.len().cmp(&b.item.label.len()))
                .then_with(|| a.item.label.cmp(&b.item.label))
        });
        results.truncate(FILE_LOOKUP_RESULTS);
        results
    }

    fn prefix_candidates(&self, prefix: &str, limit: usize) -> Vec<u32> {
        if prefix.is_empty() {
            return Vec::new();
        }
        let hi_key = format!("{prefix}\u{10FFFF}");

        let lo = lower_bound_by(&self.path_sorted, |(name, _)| name.as_str(), prefix);
        let hi = lower_bound_by(
            &self.path_sorted,
            |(name, _)| name.as_str(),
            hi_key.as_str(),
        );

        self.path_sorted[lo..hi].iter().take(limit).map(|(_, id)| *id).collect()
    }

    fn trigram_candidates(&self, query_norm: &str) -> Vec<u32> {
        let tris = trigrams_unique(query_norm.as_bytes());
        if tris.is_empty() {
            return Vec::new();
        }

        let mut scored: Vec<(usize, u32)> = tris
            .into_iter()
            .filter_map(|tri| self.tri_index.get(&tri).map(|list| (list.len(), tri)))
            .collect();

        if scored.is_empty() {
            return Vec::new();
        }

        scored.sort_by_key(|(len, _)| *len);
        scored.truncate(FILE_LOOKUP_MAX_TRIGRAMS);

        // Start with the rarest trigram.
        let mut candidates = self.tri_index.get(&scored[0].1).cloned().unwrap_or_default();

        for &(_, tri) in scored.iter().skip(1) {
            if candidates.is_empty() {
                break;
            }
            let list = match self.tri_index.get(&tri) {
                Some(list) => list,
                None => continue,
            };
            candidates = intersect_sorted(&candidates, list);
            if candidates.len() <= FILE_LOOKUP_CANDIDATE_CAP {
                break;
            }
        }

        if candidates.is_empty() {
            // Fallback: union of the two rarest posting lists.
            if scored.len() >= 2 {
                let a = self.tri_index.get(&scored[0].1).unwrap();
                let b = self.tri_index.get(&scored[1].1).unwrap();
                candidates = union_sorted(a, b);
            }
        }

        if candidates.len() > FILE_LOOKUP_CANDIDATE_CAP {
            candidates.truncate(FILE_LOOKUP_CANDIDATE_CAP);
        }
        candidates
    }
}

fn normalize_path_for_search(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

fn scan_filesystem_entries_fast(root: &Path) -> Vec<String> {
    // Fast, allocation-light DFS that skips common mega-directories.
    // We still include dotfiles by default.
    const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", "dist", "build", ".next"];

    let mut results = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            if file_type.is_dir() && SKIP_DIRS.contains(&file_name) {
                continue;
            }

            let rel = match path.strip_prefix(root) {
                Ok(rel) => rel,
                Err(_) => continue,
            };
            if rel.as_os_str().is_empty() {
                continue;
            }

            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.is_empty() {
                continue;
            }

            if file_type.is_dir() {
                results.push(format!("{rel_str}/"));
                stack.push(path);
            } else {
                results.push(rel_str);
            }
        }
    }

    results
}

fn lower_bound_by<T, F>(slice: &[T], key: F, target: &str) -> usize
where
    F: Fn(&T) -> &str,
{
    let mut lo = 0usize;
    let mut hi = slice.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if key(&slice[mid]) < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

fn trigrams_unique(bytes: &[u8]) -> Vec<u32> {
    if bytes.len() < 3 {
        return Vec::new();
    }
    let mut tris = Vec::with_capacity(bytes.len().saturating_sub(2));
    for w in bytes.windows(3) {
        let tri = (w[0] as u32) | ((w[1] as u32) << 8) | ((w[2] as u32) << 16);
        tris.push(tri);
    }
    tris.sort_unstable();
    tris.dedup();
    tris
}

fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

fn union_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut i = 0usize;
    let mut j = 0usize;
    while i < a.len() || j < b.len() {
        if j >= b.len() || (i < a.len() && a[i] < b[j]) {
            out.push(a[i]);
            i += 1;
        } else if i >= a.len() || b[j] < a[i] {
            out.push(b[j]);
            j += 1;
        } else {
            out.push(a[i]);
            i += 1;
            j += 1;
        }
    }
    out.dedup();
    out
}

// ========================================================================
// Test helper stubs
// ========================================================================
// Note: These are not marked with #[cfg(test)] because integration tests
// in the tests/ directory need access to them

/// Empty stub implementation for WorkspaceFilesEnumerator in tests
struct EmptyWorkspaceFiles;

#[async_trait::async_trait]
impl ah_core::WorkspaceFilesEnumerator for EmptyWorkspaceFiles {
    async fn stream_repository_files(
        &self,
    ) -> Result<ah_core::FileStream, ah_core::RepositoryError> {
        // Return an empty stream that terminates immediately
        use futures::stream;
        Ok(Box::pin(stream::empty()))
    }
}

/// Empty stub implementation for WorkspaceWorkflowsEnumerator in tests
struct EmptyWorkspaceWorkflows;

#[async_trait::async_trait]
impl ah_workflows::WorkspaceWorkflowsEnumerator for EmptyWorkspaceWorkflows {
    async fn enumerate_workflow_commands(
        &self,
    ) -> Result<Vec<ah_workflows::WorkflowCommand>, ah_workflows::WorkflowError> {
        // Return an empty list of workflows
        Ok(Vec::new())
    }
}

/// Empty stub implementation for WorkspaceTermsEnumerator in tests
struct EmptyWorkspaceTerms;

impl ah_core::WorkspaceTermsEnumerator for EmptyWorkspaceTerms {
    fn lookup(&self, _prefix: &str, _limit: usize) -> ah_core::LookupOutcome {
        // Return an empty lookup result using the empty() factory
        ah_core::LookupOutcome::empty()
    }

    fn request_refresh(&self) {
        // Do nothing - no indexing needed for tests
    }

    fn is_ready(&self) -> bool {
        // Always report as ready since we have no real data
        true
    }

    fn last_updated(&self) -> Option<std::time::Instant> {
        // No refresh timestamp for test stub
        None
    }
}
