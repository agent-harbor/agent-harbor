// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::cmp::{Ordering, min};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nucleo_matcher::pattern::Pattern;
use tui_textarea::TextArea;

use crate::shell_completion::{
    ShellCompletion, ShellInfo, collect_shell_commands, collect_shell_contextual_completions,
    detect_shell,
};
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
const DEFAULT_QUERY_DEBOUNCE: Duration = Duration::from_millis(80);
const FILE_LOOKUP_QUERY_DEBOUNCE: Duration = Duration::from_millis(30);
/// While the `@` menu is open, rebuild the workspace file index at most this often.
const FILE_LOOKUP_REFRESH_INTERVAL: Duration = Duration::from_millis(5_000);

const FILE_LOOKUP_SHORT_QUERY_LEN: usize = 2;
const FILE_LOOKUP_MAX_TRIGRAMS: usize = 6;
const FILE_LOOKUP_CANDIDATE_CAP: usize = 1_500;
const FILE_LOOKUP_RESULTS: usize = 25;
const FILE_LOOKUP_BASENAME_BONUS: u32 = 32;
const COMMAND_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const COMMAND_RESULTS: usize = 10;
const COMMAND_QUERY_DEBOUNCE: Duration = Duration::from_millis(150);
const COMMAND_CACHE_MAX_ENTRIES: usize = 64;
const PATH_COMPLETION_CACHE_MAX_ENTRIES: usize = 64;
const SHELL_COMMAND_TIMEOUT: Duration = Duration::from_millis(200);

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
    pub command_source: Option<CommandSource>,
}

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
    // Cached fuzzy matching objects for performance
    matcher: nucleo_matcher::Matcher,
    last_pattern: Option<(String, nucleo_matcher::pattern::Pattern)>,
}

#[derive(Clone, Debug)]
pub struct CacheState {
    pub files_index: Option<Arc<WorkspaceIndex>>,
    pub path_commands: Option<Vec<CommandEntry>>,
    pub shell_commands: Option<Vec<CommandEntry>>,
    pub path_completion_cache: HashMap<(Trigger, String), Vec<Item>>,
    pub path_completion_cache_order: VecDeque<(Trigger, String)>,
    pub path_completion_in_progress: HashSet<(Trigger, String)>,
    pub path_completion_ready: HashSet<(Trigger, String)>,
    pub contextual_shell_completions: Option<Vec<CommandEntry>>,
    pub detected_shell: Option<ShellInfo>,
    pub files_refresh_in_progress: bool,
    pub commands_refresh_in_progress: bool,
    pub shell_refresh_in_progress: bool,
    pub files_last_update: Option<Instant>,
    pub commands_last_update: Option<Instant>,
    pub shell_last_update: Option<Instant>,
    pub commands_path_env: Option<String>,
    pub command_palette_generation: u64,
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
            ghost_suppressed: self.ghost_suppressed,
            last_accepted_trigger_token: self.last_accepted_trigger_token.clone(),
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None, // Don't clone pattern cache
        }
    }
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
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source(&self) -> CommandSource {
        self.source
    }
}

#[derive(Clone, Debug)]
struct TokenizedCommand {
    tokens: Vec<String>,
    active_index: usize,
    trailing_space: bool,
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
        let workspace_suggestions_enabled = dependencies.settings.workspace_suggestions();
        let show_border = dependencies.settings.autocomplete_show_border();
        let terms_menu_enabled =
            workspace_suggestions_enabled && dependencies.settings.workspace_terms_menu();
        Self {
            vm: InlineMenuViewModel::default(),
            dependencies,
            show_border,
            terms_menu_enabled,
            suspended: !workspace_suggestions_enabled,
            cache_state: Arc::new(std::sync::Mutex::new(CacheState {
                files_index: None,
                path_commands: None,
                shell_commands: None,
                path_completion_cache: HashMap::new(),
                path_completion_cache_order: VecDeque::new(),
                path_completion_in_progress: HashSet::new(),
                path_completion_ready: HashSet::new(),
                contextual_shell_completions: None,
                detected_shell: None,
                files_refresh_in_progress: false,
                commands_refresh_in_progress: false,
                shell_refresh_in_progress: false,
                files_last_update: None,
                commands_last_update: None,
                shell_last_update: None,
                commands_path_env: None,
                command_palette_generation: 0,
            })),
            ghost: None,
            ghost_suppressed: false,
            last_accepted_trigger_token: None,
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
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
                path_commands: None,
                shell_commands: None,
                path_completion_cache: HashMap::new(),
                path_completion_cache_order: VecDeque::new(),
                path_completion_in_progress: HashSet::new(),
                path_completion_ready: HashSet::new(),
                contextual_shell_completions: None,
                detected_shell: None,
                files_refresh_in_progress: false,
                commands_refresh_in_progress: false,
                shell_refresh_in_progress: false,
                files_last_update: None,
                commands_last_update: None,
                shell_last_update: None,
                commands_path_env: None,
                command_palette_generation: 0,
            })),
            ghost: None,
            ghost_suppressed: false,
            last_accepted_trigger_token: None,
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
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
        match trigger {
            Trigger::At => {
                let should_refresh = {
                    let state = self.cache_state.lock().unwrap();
                    if state.files_refresh_in_progress {
                        return;
                    }
                    match (state.files_index.as_ref(), state.files_last_update) {
                        (None, _) => true,
                        (Some(_), None) => true,
                        (Some(_), Some(last)) => last.elapsed() >= FILE_LOOKUP_REFRESH_INTERVAL,
                    }
                };

                if !should_refresh {
                    return;
                }

                let cache_state = Arc::clone(&self.cache_state);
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
            Trigger::Backtick => {
                let path_env = std::env::var("PATH").unwrap_or_default();
                let (refresh_path, refresh_shell, cached_shell) = {
                    let state = self.cache_state.lock().unwrap();
                    let refresh_path = if state.commands_refresh_in_progress {
                        false
                    } else {
                        let stale = state
                            .commands_last_update
                            .map(|last| last.elapsed() >= COMMAND_REFRESH_INTERVAL)
                            .unwrap_or(true);
                        state
                            .path_commands
                            .as_ref()
                            .map(|_| {
                                stale
                                    || state
                                        .commands_path_env
                                        .as_deref()
                                        .map(|cached| cached != path_env)
                                        .unwrap_or(true)
                            })
                            .unwrap_or(true)
                    };

                    let refresh_shell = if state.shell_refresh_in_progress {
                        false
                    } else {
                        let stale = state
                            .shell_last_update
                            .map(|last| last.elapsed() >= COMMAND_REFRESH_INTERVAL)
                            .unwrap_or(true);
                        state.shell_commands.as_ref().map(|_| stale).unwrap_or(true)
                            || state
                                .commands_path_env
                                .as_deref()
                                .map(|cached| cached != path_env)
                                .unwrap_or(true)
                    };

                    (refresh_path, refresh_shell, state.detected_shell.clone())
                };

                let cache_state = Arc::clone(&self.cache_state);
                if refresh_path {
                    let mut skip_path_refresh = false;
                    {
                        let mut state = cache_state.lock().unwrap();
                        if state.commands_refresh_in_progress {
                            skip_path_refresh = true;
                        } else {
                            state.commands_refresh_in_progress = true;
                        }
                    }

                    if !skip_path_refresh {
                        let commands = build_path_commands(&path_env);

                        let mut state = cache_state.lock().unwrap();
                        state.path_commands = Some(commands);
                        state.commands_refresh_in_progress = false;
                        state.commands_last_update = Some(Instant::now());
                        state.commands_path_env = Some(path_env.clone());
                        state.command_palette_generation =
                            state.command_palette_generation.wrapping_add(1);
                    }
                }

                if refresh_shell {
                    let detected = cached_shell.or_else(detect_shell);
                    {
                        let mut state = cache_state.lock().unwrap();
                        if state.shell_refresh_in_progress {
                            return;
                        }
                        state.shell_refresh_in_progress = true;
                        if state.detected_shell.is_none() {
                            state.detected_shell = detected.clone();
                        }
                        if state.commands_path_env.is_none() {
                            state.commands_path_env = Some(path_env.clone());
                        }
                    }

                    let cache_state = Arc::clone(&self.cache_state);
                    if let Some(shell) = detected {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            handle.spawn(async move {
                                let commands =
                                    collect_shell_commands(&shell, SHELL_COMMAND_TIMEOUT);
                                let entries: Vec<CommandEntry> = commands
                                    .into_iter()
                                    .map(|name| CommandEntry {
                                        name,
                                        detail: None,
                                        source: CommandSource::Shell,
                                    })
                                    .collect();

                                let mut state = cache_state.lock().unwrap();
                                state.shell_commands = Some(entries);
                                state.shell_refresh_in_progress = false;
                                state.shell_last_update = Some(Instant::now());
                                state.command_palette_generation =
                                    state.command_palette_generation.wrapping_add(1);
                            });
                        } else {
                            let commands = collect_shell_commands(&shell, SHELL_COMMAND_TIMEOUT);
                            let entries: Vec<CommandEntry> = commands
                                .into_iter()
                                .map(|name| CommandEntry {
                                    name,
                                    detail: None,
                                    source: CommandSource::Shell,
                                })
                                .collect();

                            let mut state = cache_state.lock().unwrap();
                            state.shell_commands = Some(entries);
                            state.shell_refresh_in_progress = false;
                            state.shell_last_update = Some(Instant::now());
                            state.command_palette_generation =
                                state.command_palette_generation.wrapping_add(1);
                        }
                    } else {
                        let mut state = cache_state.lock().unwrap();
                        state.shell_commands = Some(Vec::new());
                        state.shell_refresh_in_progress = false;
                        state.shell_last_update = Some(Instant::now());
                        state.command_palette_generation =
                            state.command_palette_generation.wrapping_add(1);
                    }
                }
            }
            Trigger::Slash | Trigger::Tilde => {}
        }
    }

    fn get_cached_path_completions(&mut self, trigger: Trigger, needle: &str) -> Option<Vec<Item>> {
        let key = (trigger, needle.to_string());
        let mut state = self.cache_state.lock().unwrap();
        let results = state.path_completion_cache.get(&key).cloned()?;

        // Refresh LRU order for cache hits.
        state.path_completion_cache_order.retain(|existing| existing != &key);
        state.path_completion_cache_order.push_back(key);

        Some(results)
    }

    fn start_path_completion_refresh(&mut self, trigger: Trigger, needle: &str) {
        if !matches!(trigger, Trigger::Slash | Trigger::Tilde) {
            return;
        }

        let key = (trigger, needle.to_string());
        let cache_state = Arc::clone(&self.cache_state);
        {
            let mut state = cache_state.lock().unwrap();
            if state.path_completion_cache.contains_key(&key)
                || state.path_completion_in_progress.contains(&key)
            {
                return;
            }
            state.path_completion_in_progress.insert(key.clone());
        }

        let key_for_worker = key.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let worker_key = key_for_worker.clone();
                let items = tokio::task::spawn_blocking(move || {
                    complete_absolute_paths(worker_key.0, worker_key.1.as_str())
                })
                .await
                .unwrap_or_default();

                let mut state = cache_state.lock().unwrap();
                state.path_completion_in_progress.remove(&key_for_worker);
                state.path_completion_ready.insert(key_for_worker.clone());
                cache_path_completion_result(&mut state, key_for_worker, items);
            });
        } else {
            let items = complete_absolute_paths(key.0, key.1.as_str());
            let mut state = cache_state.lock().unwrap();
            state.path_completion_in_progress.remove(&key);
            state.path_completion_ready.insert(key.clone());
            cache_path_completion_result(&mut state, key, items);
        }
    }

    pub fn notify_text_input(&mut self) {
        if !self.dependencies.settings.workspace_suggestions() {
            return;
        }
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

    fn current_command_generation(&self) -> u64 {
        let state = self.cache_state.lock().unwrap();
        state.command_palette_generation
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
        let Some(MenuContext::Trigger(trigger)) = self.vm.context else {
            return false;
        };

        // `@` and backtick require at least one typed character after the trigger.
        // `/` and `~` should still refresh when query is empty (e.g. bare `/`).
        if self.vm.query.is_empty() && !matches!(trigger, Trigger::Slash | Trigger::Tilde) {
            return false;
        }

        if matches!(trigger, Trigger::Slash | Trigger::Tilde) {
            let key = (trigger, self.vm.query.clone());
            let has_ready = {
                let mut state = self.cache_state.lock().unwrap();
                state.path_completion_ready.remove(&key)
            };

            if has_ready {
                self.perform_search_immediate(trigger, self.vm.query.clone());
                return true;
            }

            return false;
        }

        // Keep `@` mode live-updating while the dropdown is open.
        if trigger == Trigger::At {
            self.start_cache_refresh_for(Trigger::At);
        }
        if trigger == Trigger::Backtick {
            self.start_cache_refresh_for(Trigger::Backtick);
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
                Trigger::Backtick => {
                    let path_ready = state
                        .commands_last_update
                        .is_some_and(|update_time| update_time.elapsed().as_millis() < 100)
                        && !state.commands_refresh_in_progress;
                    let shell_ready = state
                        .shell_last_update
                        .is_some_and(|update_time| update_time.elapsed().as_millis() < 100)
                        && !state.shell_refresh_in_progress;

                    path_ready || shell_ready
                }
                Trigger::Slash | Trigger::Tilde => false,
            }
        };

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
        let entries: Vec<CommandEntry> = commands
            .into_iter()
            .map(|name| CommandEntry {
                name,
                detail: None,
                source: CommandSource::Path,
            })
            .collect();

        let mut state = self.cache_state.lock().unwrap();
        state.path_commands = Some(entries);
        state.commands_refresh_in_progress = false;
        state.commands_last_update = Some(Instant::now());
        state.commands_path_env = Some(std::env::var("PATH").unwrap_or_default());
        state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
    }

    /// Populate shell-derived command palette cache for tests.
    pub fn set_shell_commands_for_test(&mut self, commands: Vec<String>) {
        let entries: Vec<CommandEntry> = commands
            .into_iter()
            .map(|name| CommandEntry {
                name,
                detail: None,
                source: CommandSource::Shell,
            })
            .collect();

        let mut state = self.cache_state.lock().unwrap();
        state.shell_commands = Some(entries);
        state.shell_refresh_in_progress = false;
        state.shell_last_update = Some(Instant::now());
        state.commands_path_env = Some(std::env::var("PATH").unwrap_or_default());
        state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
    }

    /// Provide contextual shell completions for tests without invoking a real shell.
    pub fn set_shell_contextual_completions_for_test(&mut self, completions: Vec<String>) {
        let entries: Vec<CommandEntry> = completions
            .into_iter()
            .map(|name| CommandEntry {
                name,
                detail: None,
                source: CommandSource::Contextual,
            })
            .collect();
        let mut state = self.cache_state.lock().unwrap();
        state.contextual_shell_completions = Some(entries);
        state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
    }

    fn collect_command_candidates(&self) -> Vec<CommandEntry> {
        let state = self.cache_state.lock().unwrap();
        let mut merged: Vec<CommandEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        if let Some(shell) = &state.shell_commands {
            for entry in shell {
                if seen.insert(entry.name.clone()) {
                    merged.push(entry.clone());
                }
            }
        }

        if let Some(path) = &state.path_commands {
            for entry in path {
                if seen.insert(entry.name.clone()) {
                    merged.push(entry.clone());
                }
            }
        }

        merged
    }

    fn collect_shell_contextual_candidates(
        &self,
        line: &str,
        tokenized: &TokenizedCommand,
        timeout: Duration,
    ) -> Vec<CommandEntry> {
        if line.trim().is_empty() {
            return Vec::new();
        }

        // Allow tests to supply contextual completions without spawning a shell.
        {
            let state = self.cache_state.lock().unwrap();
            if let Some(stub) = state.contextual_shell_completions.clone() {
                return stub;
            }
        }

        let shell_info = {
            let mut state = self.cache_state.lock().unwrap();
            if state.detected_shell.is_none() {
                state.detected_shell = detect_shell();
            }
            state.detected_shell.clone()
        };

        let Some(shell) = shell_info else {
            return Vec::new();
        };

        // Preserve intent of trailing-space activation: if the user is starting a new token,
        // append a space so shell completion engines see the correct cursor position.
        let mut completed_line = line.to_string();
        if tokenized.trailing_space && !completed_line.ends_with(char::is_whitespace) {
            completed_line.push(' ');
        }

        let mut seen: HashSet<String> = HashSet::new();
        collect_shell_contextual_completions(&shell, completed_line.as_str(), timeout)
            .into_iter()
            .filter_map(
                |ShellCompletion {
                     value,
                     description: _,
                 }| {
                    if value.is_empty() {
                        return None;
                    }
                    if !seen.insert(value.clone()) {
                        return None;
                    }
                    Some(CommandEntry {
                        name: value,
                        detail: None,
                        source: CommandSource::Contextual,
                    })
                },
            )
            .collect()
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
        self.start_cache_refresh_for(trigger);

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

            if matches!(trigger, Trigger::Slash | Trigger::Tilde) {
                if let Some(items) = self.get_cached_path_completions(trigger, needle.as_str()) {
                    let previous_selected_id =
                        self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());

                    self.vm.results = items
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
                } else {
                    // Kick async path completion work and wait for tick-driven refresh.
                    self.start_path_completion_refresh(trigger, needle.as_str());
                    // Preserve open/closed state while fresh async results are pending to
                    // avoid UI flicker and keep navigation semantics stable.
                    self.vm.results.clear();
                    let _ = self.set_ghost_state(None);
                }
                return;
            }
        }

        if trigger == Trigger::Backtick {
            self.start_cache_refresh_for(Trigger::Backtick);

            let mut generation = self.current_command_generation();
            if let Some(entry) = self.get_cached_command_results(&needle, generation) {
                let previous_selected_id =
                    self.vm.results.get(self.vm.selected).map(|item| item.item.id.clone());
                self.apply_command_results(entry.tokenized, entry.results, previous_selected_id);
                return;
            }

            let mut commands = self.collect_command_candidates();
            if commands.is_empty() {
                let path_env = std::env::var("PATH").unwrap_or_default();
                commands = build_path_commands(&path_env);
                let mut state = self.cache_state.lock().unwrap();
                state.path_commands = Some(commands.clone());
                state.commands_last_update = Some(Instant::now());
                state.commands_path_env = Some(path_env);
                state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
                generation = state.command_palette_generation;
            }

            let tokenized = tokenize_command_text(&needle);
            let contextual_shell = self.collect_shell_contextual_candidates(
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
                                                .collect_shell_contextual_candidates(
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
            .filter(|entry| seen.insert(entry.name.as_str()))
            .filter(|entry| active.is_empty() || entry.name.starts_with(&active))
            .map(|entry| {
                let replacement = build_command_replacement(tokenized, &entry.name);
                let prefix_len = active.len().min(entry.name.len());
                ScoredMatch {
                    item: Item {
                        id: format!("cmd::{}", entry.name),
                        context: MenuContext::Trigger(Trigger::Backtick),
                        label: entry.name.clone(),
                        detail: None,
                        replacement,
                        command_source: Some(entry.source),
                    },
                    score: entry.name.len() as u32,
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
                merged.push(CommandEntry {
                    name: (*name).to_string(),
                    detail: None,
                    source: CommandSource::Path,
                });
            }
        }
        for entry in contextual {
            if seen.insert(entry.name.as_str()) {
                merged.push(entry.clone());
            }
        }

        merged
            .into_iter()
            .filter(|entry| active.is_empty() || entry.name.starts_with(&active))
            .map(|entry| {
                let replacement = build_subcommand_replacement(tokenized, &entry.name);
                let label = entry.name;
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
                        command_source: Some(entry.source),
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

fn build_path_commands(path_env: &str) -> Vec<CommandEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<CommandEntry> = Vec::new();

    for dir in std::env::split_paths(path_env) {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };

        for entry in read_dir.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()).map(|s| s.to_string())
            else {
                continue;
            };

            if seen.contains(&fname) {
                continue;
            }

            if is_executable(&path) {
                seen.insert(fname.clone());
                entries.push(CommandEntry {
                    name: fname,
                    detail: None,
                    source: CommandSource::Path,
                });
            }
        }
    }

    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    match path.metadata() {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .map(|s| s.trim_start_matches('.').to_lowercase())
        .collect();
    let is_allowed_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|ext| exts.contains(&ext.to_lowercase()))
        .unwrap_or(false);
    is_allowed_ext && path.is_file()
}

#[cfg(not(any(unix, windows)))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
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
                        command_source: None,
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

// ========================================================================
// Absolute path completion (`/` and `~`)
// ========================================================================

#[derive(Debug, Clone)]
struct PathCandidate {
    replacement: String,
    is_dir: bool,
    name_lower: String,
}

fn complete_absolute_paths(trigger: Trigger, needle: &str) -> Vec<Item> {
    // OS absolute paths are only meaningful on Unix-like systems here. On non-unix targets,
    // return no suggestions.
    if !cfg!(unix) {
        return Vec::new();
    }

    match trigger {
        Trigger::Slash => complete_slash_paths(needle),
        Trigger::Tilde => complete_tilde_paths(needle),
        Trigger::At | Trigger::Backtick => Vec::new(),
    }
}

fn complete_slash_paths(needle: &str) -> Vec<Item> {
    // `//` is treated as an invalid token in our UX spec.
    if needle.starts_with('/') {
        return Vec::new();
    }
    let prefix = if needle.is_empty() {
        "/".to_string()
    } else {
        format!("/{needle}")
    };
    complete_from_absolute_prefix(Trigger::Slash, &prefix, None)
}

fn complete_tilde_paths(needle: &str) -> Vec<Item> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };

    // We only support `~` and `~/...` (no `~user` expansion).
    if !needle.is_empty() && !needle.starts_with('/') {
        return Vec::new();
    }

    let expanded = if needle.is_empty() {
        home.clone()
    } else {
        home.join(needle.trim_start_matches('/'))
    };

    let expanded_str = expanded.to_string_lossy().to_string();
    complete_from_absolute_prefix(Trigger::Tilde, &expanded_str, Some(&home))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn complete_from_absolute_prefix(
    trigger: Trigger,
    absolute_prefix: &str,
    home: Option<&Path>,
) -> Vec<Item> {
    let absolute_prefix = absolute_prefix.trim();
    if absolute_prefix.is_empty() {
        return Vec::new();
    }

    let (dir, segment_prefix) = split_dir_and_segment(absolute_prefix);
    if dir.as_os_str().is_empty() {
        return Vec::new();
    }

    let segment_prefix_lower = segment_prefix.to_lowercase();
    let show_hidden = segment_prefix.starts_with('.');

    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    let mut candidates: Vec<PathCandidate> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.is_empty() {
            continue;
        }
        if !show_hidden && name_str.starts_with('.') {
            continue;
        }

        let name_lower = name_str.to_lowercase();
        if !segment_prefix_lower.is_empty() && !name_lower.starts_with(&segment_prefix_lower) {
            continue;
        }

        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let is_dir = file_type.is_dir(); // symlinks are not followed (is_dir=false for symlink)

        let abs_candidate = dir.join(name_str.as_ref());
        let mut replacement = abs_candidate.to_string_lossy().to_string();
        if is_dir && !replacement.ends_with('/') {
            replacement.push('/');
        }

        let replacement = match trigger {
            Trigger::Slash => replacement,
            Trigger::Tilde => {
                let Some(home) = home else {
                    continue;
                };
                let rel = match abs_candidate.strip_prefix(home) {
                    Ok(rel) => rel,
                    Err(_) => continue,
                };
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                let mut tilde = if rel_str.is_empty() {
                    "~".to_string()
                } else {
                    format!("~/{rel_str}")
                };
                if is_dir && !tilde.ends_with('/') {
                    tilde.push('/');
                }
                tilde
            }
            Trigger::At | Trigger::Backtick => replacement,
        };

        candidates.push(PathCandidate {
            replacement,
            is_dir,
            name_lower,
        });
    }

    candidates.sort_by(|a, b| {
        // Directories first, then case-insensitive by name, then by full replacement.
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name_lower.cmp(&b.name_lower))
            .then_with(|| a.replacement.cmp(&b.replacement))
    });

    candidates
        .into_iter()
        .take(MAX_RESULTS)
        .map(|cand| Item {
            id: cand.replacement.clone(),
            context: MenuContext::Trigger(trigger),
            label: cand.replacement.clone(),
            detail: None,
            replacement: cand.replacement,
            command_source: None,
        })
        .collect()
}

fn cache_path_completion_result(state: &mut CacheState, key: (Trigger, String), items: Vec<Item>) {
    let is_new = !state.path_completion_cache.contains_key(&key);
    state.path_completion_cache_order.retain(|existing| existing != &key);

    if is_new && state.path_completion_cache.len() >= PATH_COMPLETION_CACHE_MAX_ENTRIES {
        if let Some(oldest) = state.path_completion_cache_order.pop_front() {
            state.path_completion_cache.remove(&oldest);
            state.path_completion_ready.remove(&oldest);
            state.path_completion_in_progress.remove(&oldest);
        }
    }

    state.path_completion_cache_order.push_back(key.clone());
    state.path_completion_cache.insert(key, items);
}

fn split_dir_and_segment(absolute_prefix: &str) -> (PathBuf, String) {
    // Preserve a trailing "/" as "complete within this directory".
    if absolute_prefix.ends_with('/') {
        return (PathBuf::from(absolute_prefix), String::new());
    }

    let path = Path::new(absolute_prefix);
    let dir = path.parent().unwrap_or_else(|| Path::new("/")).to_path_buf();
    let seg = path.file_name().and_then(|s| s.to_str()).unwrap_or_default().to_string();
    (dir, seg)
}
