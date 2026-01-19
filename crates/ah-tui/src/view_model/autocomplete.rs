// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::cmp::{Ordering, min};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::StreamExt;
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
const QUERY_DEBOUNCE: Duration = Duration::from_millis(80);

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
    pub files: Option<Vec<String>>,
    pub workflows: Option<Vec<String>>,
    pub refresh_in_progress: bool,
    pub last_update: Option<Instant>,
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
                files: None,
                workflows: None,
                refresh_in_progress: false,
                last_update: None,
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
                files: None,
                workflows: None,
                refresh_in_progress: false,
                last_update: None,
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

    /// Dismiss the autocomplete dropdown without changing textarea content.
    ///
    /// This is used for `Esc` behavior: close the dropdown and keep typed text intact,
    /// while also suspending autocomplete to avoid immediate re-opening until the user
    /// edits the text again.
    pub fn dismiss(&mut self, needs_redraw: &mut bool) {
        self.close(needs_redraw);
        self.suspended = true;
    }

    /// Start asynchronous cache refresh
    fn start_cache_refresh(&mut self) {
        if self.cache_state.lock().unwrap().refresh_in_progress {
            return; // Already refreshing
        }

        // Mark refresh as in progress
        self.cache_state.lock().unwrap().refresh_in_progress = true;

        let dependencies = Arc::clone(&self.dependencies);
        let cache_state = Arc::clone(&self.cache_state);

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                // Refresh files cache
                let files_result =
                    match dependencies.workspace_files.stream_repository_files().await {
                        Ok(mut stream) => {
                            let mut files = Vec::new();
                            while let Some(result) = stream.next().await {
                                if let Ok(file) = result {
                                    files.push(file.path);
                                }
                            }
                            Some(files)
                        }
                        Err(_) => {
                            // If we can't load files, use empty cache
                            Some(Vec::new())
                        }
                    };

                // Refresh workflows cache
                let workflows_result =
                    match dependencies.workspace_workflows.enumerate_workflow_commands().await {
                        Ok(commands) => Some(commands.into_iter().map(|c| c.name).collect()),
                        Err(_) => {
                            // If we can't load workflows, use empty cache
                            Some(Vec::new())
                        }
                    };

                // Update cache state using Mutex
                let mut cache_state_mut = cache_state.lock().unwrap();
                cache_state_mut.files = files_result;
                cache_state_mut.workflows = workflows_result;
                cache_state_mut.refresh_in_progress = false;
                cache_state_mut.last_update = Some(Instant::now());
            });
        } else {
            // No async runtime available (e.g., synchronous unit tests). Mark refresh as finished.
            let mut cache_state_mut = self.cache_state.lock().unwrap();
            cache_state_mut.refresh_in_progress = false;
            cache_state_mut.last_update = Some(Instant::now());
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
        if !self.vm.open || self.vm.query.is_empty() {
            return false;
        }

        let cache_changed = {
            let cache_state = self.cache_state.lock().unwrap();
            let last_update = cache_state.last_update;
            let has_pending_refresh = cache_state.refresh_in_progress;

            // Only refresh if we have a recent update and no refresh is in progress
            last_update.is_some_and(|update_time| {
                self.vm.last_applied_id == 0 || update_time.elapsed().as_millis() < 100
            }) && !has_pending_refresh
        };

        if cache_changed {
            if let Some(MenuContext::Trigger(trigger)) = self.vm.context {
                // Re-run search with updated cache
                let current_query = self.vm.query.clone();
                self.perform_search_immediate(trigger, current_query);
                return true;
            }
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
                // Workspace-term completion replaces the entire current token (single-step).
                // This allows case-only fixes (e.g. `agentf` -> `AgentFS`) and avoids partial
                // suffix insertion.
                let _ = full_completion;
                let replacement = ghost.completion_extension().to_string();
                if replacement.is_empty() {
                    return false;
                }

                let steps_back = ghost.typed_len();
                for _ in 0..steps_back {
                    textarea.move_cursor(tui_textarea::CursorMove::Back);
                }
                textarea.start_selection();
                for _ in 0..steps_back {
                    textarea.move_cursor(tui_textarea::CursorMove::Forward);
                }
                let _ = textarea.cut();
                for ch in replacement.chars() {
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

        // Workspace-term completion replaces the entire current token (single-step).
        // When the dropdown is disabled, we still offer a single best candidate for TAB to accept.
        let Some(best) = entries.first().map(|entry| entry.term.clone()) else {
            return self.set_ghost_state(None);
        };

        let ghost = GhostState {
            token: token.clone(),
            typed_len: prefix.chars().count(),
            shared_extension: String::new(),
            completion_extension: best,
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
                    // Query changed - schedule debounced search
                    self.vm.last_query_time = Some(Instant::now());
                    self.vm.pending_search = true;
                    // For short queries, perform search immediately for responsiveness
                    if query.len() <= 2 {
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
                self.vm.pending_search = false;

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
            if last_time.elapsed() >= QUERY_DEBOUNCE {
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
        self.start_cache_refresh();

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

        // Fall back to full search
        let candidates = {
            let cache_state = self.cache_state.lock().unwrap();
            match trigger {
                Trigger::At => cache_state.files.as_ref().cloned().unwrap_or_default(),
                Trigger::Slash => cache_state.workflows.as_ref().cloned().unwrap_or_default(),
            }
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
                let score = pattern.score(haystack.slice(..), &mut self.matcher);
                if score.is_some() {
                    Some(ScoredMatch {
                        item: Item {
                            id: candidate.clone(),
                            context: MenuContext::Trigger(trigger),
                            label: candidate.clone(),
                            detail: None, // Could add more details later
                            replacement: format!("{}{}", trigger.as_char(), candidate),
                        },
                        score: score.unwrap_or(0),
                        indices: Vec::new(), // Indices not supported in this version
                    })
                } else {
                    None
                }
            })
            .collect();

        // Sort by score (higher is better)
        results.sort_by(|a, b| b.score.cmp(&a.score));

        // Dynamic result limiting based on query characteristics
        let dynamic_limit = self.calculate_dynamic_limit(&needle);
        results.truncate(dynamic_limit);

        let previous_selected_id =
            self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

        // Update results
        self.vm.results = results;
        self.vm.last_applied_id += 1;

        self.finalize_search_results(previous_selected_id);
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

    let mut trigger_idx = None;
    for &(char_idx, byte_idx, ch) in positions.iter().rev() {
        if ch == '@' {
            trigger_idx = Some((char_idx, byte_idx, Trigger::At));
            break;
        }
        if ch == '/' {
            trigger_idx = Some((char_idx, byte_idx, Trigger::Slash));
            break;
        }
        if is_token_boundary(ch) {
            return None;
        }
    }

    let (char_idx, byte_idx, trigger) = trigger_idx?;
    if char_idx > 0 {
        let (_, _, prev) = positions[char_idx - 1];
        if !is_token_boundary(prev) {
            return None;
        }
    }

    let query = prefix[byte_idx + trigger.as_char().len_utf8()..].to_string();
    Some((
        trigger,
        TokenPosition {
            row,
            start_col: char_idx,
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
