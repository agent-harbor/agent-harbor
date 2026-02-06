// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local state mode autocomplete backend.
//!
//! This module implements [`AutocompleteBackend`] using direct filesystem access,
//! in-process fuzzy matching (via the `nucleo` crate), shell command discovery,
//! and the workspace-terms dictionary. It is the backend used when the TUI
//! operates against a local SQLite state database.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nucleo_matcher::pattern::Pattern;

use ah_core::{
    DefaultWorkspaceTermsEnumerator, LookupOutcome, WorkspaceFilesEnumerator,
    WorkspaceTermsEnumerator,
};
use ah_repo::VcsRepo;
use ah_workflows::WorkspaceWorkflowsEnumerator;
use anyhow::Result;

use crate::shell_completion::{
    ShellCompletion, ShellInfo, collect_shell_commands, collect_shell_contextual_completions,
    detect_shell,
};

use super::backend::AutocompleteBackend;
use super::{
    CommandEntry, CommandSource, Item, MenuContext, ScoredMatch, TokenizedCommand, Trigger,
};

// ========================================================================
// Constants
// ========================================================================

/// While the `@` menu is open, rebuild the workspace file index at most this often.
const FILE_LOOKUP_REFRESH_INTERVAL: Duration = Duration::from_millis(5_000);

const FILE_LOOKUP_SHORT_QUERY_LEN: usize = 2;
const FILE_LOOKUP_MAX_TRIGRAMS: usize = 6;
const FILE_LOOKUP_CANDIDATE_CAP: usize = 1_500;
const FILE_LOOKUP_RESULTS: usize = 25;
const FILE_LOOKUP_BASENAME_BONUS: u32 = 32;
const COMMAND_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const SHELL_COMMAND_TIMEOUT: Duration = Duration::from_millis(200);

pub(super) const MAX_RESULTS: usize = super::MAX_RESULTS;

// ========================================================================
// Dependencies
// ========================================================================

/// Dependencies needed for local autocomplete functionality.
///
/// Bundles all the enumerators (files, workflows, terms) needed by the local
/// backend along with user settings. Callers construct this from a [`VcsRepo`]
/// or by assembling the individual enumerators directly.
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

// ========================================================================
// Cache state
// ========================================================================

/// Shared mutable state for background-refreshed caches.
///
/// Protected by a `Mutex` and wrapped in `Arc` so that both the backend and
/// background tokio tasks can read/write it concurrently.
#[derive(Clone, Debug)]
pub struct CacheState {
    pub files_index: Option<Arc<WorkspaceIndex>>,
    pub path_commands: Option<Vec<CommandEntry>>,
    pub shell_commands: Option<Vec<CommandEntry>>,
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

impl CacheState {
    /// Create an empty cache state with no data loaded.
    pub fn empty() -> Self {
        Self {
            files_index: None,
            path_commands: None,
            shell_commands: None,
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
        }
    }
}

// ========================================================================
// Local autocomplete backend
// ========================================================================

/// Local state mode backend for autocomplete.
///
/// Uses direct filesystem access, `nucleo` fuzzy matching, and shell command
/// discovery to provide completion data. Owns the shared [`CacheState`] that
/// background refresh tasks write into.
pub struct LocalAutocompleteBackend {
    dependencies: Arc<AutocompleteDependencies>,
    /// Shared cache state, accessible by background tasks.
    pub cache_state: Arc<std::sync::Mutex<CacheState>>,
    /// Nucleo matcher instance reused across searches for performance.
    matcher: nucleo_matcher::Matcher,
    /// Cached compiled pattern to avoid recompilation when the query hasn't changed.
    last_pattern: Option<(String, nucleo_matcher::pattern::Pattern)>,
}

impl LocalAutocompleteBackend {
    /// Create a new local backend from the given dependencies.
    pub fn new(dependencies: Arc<AutocompleteDependencies>) -> Self {
        Self {
            dependencies,
            cache_state: Arc::new(std::sync::Mutex::new(CacheState::empty())),
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
        }
    }

    /// Create a minimal local backend for testing (with stub dependencies).
    ///
    /// The returned backend has empty stub implementations for all enumerators
    /// and will not attempt to access the real filesystem.
    pub fn new_for_test() -> Self {
        Self {
            dependencies: Arc::new(AutocompleteDependencies {
                settings: crate::settings::Settings::default(),
                workspace_files: Arc::new(EmptyWorkspaceFiles),
                workspace_workflows: Arc::new(EmptyWorkspaceWorkflows),
                workspace_terms: Arc::new(EmptyWorkspaceTerms),
            }),
            cache_state: Arc::new(std::sync::Mutex::new(CacheState::empty())),
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
        }
    }

    /// Populate path-based command palette cache for tests.
    pub fn set_path_commands_for_test(&self, commands: Vec<String>) {
        let entries: Vec<CommandEntry> = commands
            .into_iter()
            .map(|name| CommandEntry::new(name, None, CommandSource::Path))
            .collect();

        let mut state = self.cache_state.lock().unwrap();
        state.path_commands = Some(entries);
        state.commands_refresh_in_progress = false;
        state.commands_last_update = Some(Instant::now());
        state.commands_path_env = Some(std::env::var("PATH").unwrap_or_default());
        state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
    }

    /// Populate shell-derived command palette cache for tests.
    pub fn set_shell_commands_for_test(&self, commands: Vec<String>) {
        let entries: Vec<CommandEntry> = commands
            .into_iter()
            .map(|name| CommandEntry::new(name, None, CommandSource::Shell))
            .collect();

        let mut state = self.cache_state.lock().unwrap();
        state.shell_commands = Some(entries);
        state.shell_refresh_in_progress = false;
        state.shell_last_update = Some(Instant::now());
        state.commands_path_env = Some(std::env::var("PATH").unwrap_or_default());
        state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
    }

    /// Provide contextual shell completions for tests without invoking a real shell.
    pub fn set_shell_contextual_completions_for_test(&self, completions: Vec<String>) {
        let entries: Vec<CommandEntry> = completions
            .into_iter()
            .map(|name| CommandEntry::new(name, None, CommandSource::Contextual))
            .collect();
        let mut state = self.cache_state.lock().unwrap();
        state.contextual_shell_completions = Some(entries);
        state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
    }

    // ------------------------------------------------------------------
    // Internal helpers
    // ------------------------------------------------------------------

    fn start_files_refresh(&mut self) {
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

    fn start_commands_refresh(&mut self) {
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
                state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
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
                        let commands = collect_shell_commands(&shell, SHELL_COMMAND_TIMEOUT);
                        let entries: Vec<CommandEntry> = commands
                            .into_iter()
                            .map(|name| CommandEntry::new(name, None, CommandSource::Shell))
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
                        .map(|name| CommandEntry::new(name, None, CommandSource::Shell))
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
                state.command_palette_generation = state.command_palette_generation.wrapping_add(1);
            }
        }
    }
}

impl AutocompleteBackend for LocalAutocompleteBackend {
    fn start_refresh(&mut self, trigger: Trigger) {
        match trigger {
            Trigger::At => self.start_files_refresh(),
            Trigger::Backtick => self.start_commands_refresh(),
            Trigger::Slash | Trigger::Tilde => {}
        }
    }

    fn search_files(&mut self, query: &str) -> Vec<ScoredMatch> {
        let index = {
            let cache_state = self.cache_state.lock().unwrap();
            cache_state.files_index.clone()
        };

        let Some(index) = index else {
            return Vec::new();
        };

        index.search(query, &mut self.matcher, &mut self.last_pattern)
    }

    fn has_file_index(&self) -> bool {
        let state = self.cache_state.lock().unwrap();
        state.files_index.is_some()
    }

    fn complete_paths(&self, trigger: Trigger, needle: &str) -> Vec<Item> {
        complete_absolute_paths(trigger, needle)
    }

    fn collect_commands(&self) -> Vec<CommandEntry> {
        let state = self.cache_state.lock().unwrap();
        let mut merged: Vec<CommandEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        if let Some(shell) = &state.shell_commands {
            for entry in shell {
                if seen.insert(entry.name().to_string()) {
                    merged.push(entry.clone());
                }
            }
        }

        if let Some(path) = &state.path_commands {
            for entry in path {
                if seen.insert(entry.name().to_string()) {
                    merged.push(entry.clone());
                }
            }
        }

        merged
    }

    fn collect_contextual_completions(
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
                    Some(CommandEntry::new(value, None, CommandSource::Contextual))
                },
            )
            .collect()
    }

    fn lookup_terms(&self, prefix: &str, limit: usize) -> LookupOutcome {
        self.dependencies.workspace_terms.lookup(prefix, limit)
    }

    fn has_pending_updates(&self, trigger: Trigger) -> bool {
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
    }

    fn command_generation(&self) -> u64 {
        let state = self.cache_state.lock().unwrap();
        state.command_palette_generation
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn clone_box(&self) -> Box<dyn AutocompleteBackend> {
        Box::new(LocalAutocompleteBackend {
            dependencies: Arc::clone(&self.dependencies),
            cache_state: Arc::clone(&self.cache_state),
            // Fresh matcher and pattern cache (nucleo Matcher is not Clone).
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            last_pattern: None,
        })
    }
}

// ========================================================================
// WorkspaceIndex — trigram-prefiltered fuzzy file search
// ========================================================================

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

/// Trigram-prefiltered index of workspace files for fast fuzzy `@` completion.
///
/// Built from a recursive filesystem scan of the workspace root (skipping
/// common mega-directories like `.git`, `node_modules`, etc.). Queries use
/// a trigram prefilter followed by `nucleo` fuzzy scoring with a basename
/// bonus for filename-focused ranking.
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

    /// Fuzzy-search the index and return scored matches.
    ///
    /// The `matcher` and `pattern_cache` are passed in from the backend to
    /// allow reuse across consecutive searches.
    pub(crate) fn search(
        &self,
        query: &str,
        matcher: &mut nucleo_matcher::Matcher,
        pattern_cache: &mut Option<(String, Pattern)>,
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
                        context: MenuContext::Trigger(Trigger::At),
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

// ========================================================================
// Trigram and sorted-list helpers
// ========================================================================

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
// PATH command scanning
// ========================================================================

pub(super) fn build_path_commands(path_env: &str) -> Vec<CommandEntry> {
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
                entries.push(CommandEntry::new(fname, None, CommandSource::Path));
            }
        }
    }

    entries.sort_by(|a, b| a.name().cmp(b.name()));
    entries
}

fn is_executable(path: &Path) -> bool {
    if cfg!(unix) {
        use std::os::unix::fs::PermissionsExt;
        match path.metadata() {
            Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
            Err(_) => false,
        }
    } else if cfg!(windows) {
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
    } else {
        path.is_file()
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

// ========================================================================
// Test helper stubs
// ========================================================================
// Note: These are not marked with #[cfg(test)] because integration tests
// in the tests/ directory need access to them

/// Empty stub implementation for WorkspaceFilesEnumerator in tests
pub(super) struct EmptyWorkspaceFiles;

#[async_trait::async_trait]
impl ah_core::WorkspaceFilesEnumerator for EmptyWorkspaceFiles {
    async fn stream_repository_files(
        &self,
    ) -> std::result::Result<ah_core::FileStream, ah_core::RepositoryError> {
        // Return an empty stream that terminates immediately
        use futures::stream;
        Ok(Box::pin(stream::empty()))
    }
}

/// Empty stub implementation for WorkspaceWorkflowsEnumerator in tests
pub(super) struct EmptyWorkspaceWorkflows;

#[async_trait::async_trait]
impl ah_workflows::WorkspaceWorkflowsEnumerator for EmptyWorkspaceWorkflows {
    async fn enumerate_workflow_commands(
        &self,
    ) -> std::result::Result<Vec<ah_workflows::WorkflowCommand>, ah_workflows::WorkflowError> {
        // Return an empty list of workflows
        Ok(Vec::new())
    }
}

/// Empty stub implementation for WorkspaceTermsEnumerator in tests
pub(super) struct EmptyWorkspaceTerms;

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
