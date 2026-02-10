// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Trait abstraction for autocomplete data sources.
//!
//! The [`AutocompleteBackend`] trait decouples [`super::InlineAutocomplete`] from the
//! concrete data source so that the TUI can operate in two modes:
//!
//! - **Local state mode** (`LocalAutocompleteBackend`): direct filesystem access,
//!   in-process indexing via `nucleo`, shell command discovery, and workspace term
//!   lookup backed by a SQLite-indexed dictionary.
//!
//! - **Remote REST service mode** (`RemoteAutocompleteBackend`): calls the Agent
//!   Harbor REST API endpoint `GET /api/v1/repositories/{id}/autocomplete` for
//!   all completion types (files, workflows, workspace terms, paths, commands),
//!   delegating scoring and ranking to the server.

use std::time::Duration;

use ah_core::LookupOutcome;

use super::{CommandEntry, Item, ScoredMatch, TokenizedCommand, Trigger};

/// Trait abstracting autocomplete data sources for different TUI backend modes.
///
/// Implementations are responsible for fetching, caching, and scoring completion
/// candidates. The [`super::InlineAutocomplete`] struct owns a boxed backend and
/// delegates all data operations to it while keeping UI concerns (key handling,
/// ghost text, selection management, debouncing) to itself.
///
/// # Thread Safety
///
/// Backends must be `Send + Sync` because the autocomplete instance can be moved
/// across async task boundaries and the cache state may be shared with background
/// refresh tasks.
pub trait AutocompleteBackend: Send + Sync {
    /// Trigger a background refresh of cached data for the given trigger type.
    ///
    /// - `Trigger::At`: rebuild the workspace file index.
    /// - `Trigger::Backtick`: rescan `$PATH` executables and shell-builtin commands.
    /// - `Trigger::Slash` / `Trigger::Tilde`: typically a no-op (filesystem is
    ///   queried directly per keystroke).
    fn start_refresh(&mut self, trigger: Trigger);

    /// Search for workspace files matching `query` (used by the `@` trigger).
    ///
    /// Returns pre-scored and pre-sorted results ready for display in the
    /// autocomplete dropdown. Implementations may use fuzzy matching (e.g. nucleo)
    /// or delegate scoring to a remote server.
    fn search_files(&mut self, query: &str) -> Vec<ScoredMatch>;

    /// Whether a file index is currently available for `@` search.
    ///
    /// When `false`, the index is still being built and callers should wait
    /// for a future [`has_pending_updates`](Self::has_pending_updates) signal
    /// before retrying.
    fn has_file_index(&self) -> bool;

    /// Complete absolute filesystem paths (used by `/` and `~` triggers).
    ///
    /// Returns matching directory and file items. In local mode this reads the
    /// filesystem directly. In remote mode this may query workspace files or
    /// return an empty set if absolute-path completion is not applicable.
    fn complete_paths(&self, trigger: Trigger, needle: &str) -> Vec<Item>;

    /// Collect all available top-level command entries for the command palette
    /// (`` ` `` trigger).
    ///
    /// The returned list merges shell builtins and `$PATH` executables,
    /// deduplicated by name with shell commands taking priority.
    fn collect_commands(&self) -> Vec<CommandEntry>;

    /// Collect contextual shell completions for a partial command line.
    ///
    /// This is used by the backtick command palette to suggest subcommands
    /// based on what the user has already typed (e.g. `git ` → `add`, `commit`).
    ///
    /// `line` is the full text between the backticks; `tokenized` is the parsed
    /// token structure of that text. `timeout` limits how long the backend may
    /// wait for a shell process to respond.
    fn collect_contextual_completions(
        &self,
        line: &str,
        tokenized: &TokenizedCommand,
        timeout: Duration,
    ) -> Vec<CommandEntry>;

    /// Look up workspace terms by prefix for free-text (non-triggered) completion.
    ///
    /// Returns the shared extension, shortest completion, and matching entries
    /// used to drive both the dropdown menu and inline ghost text.
    fn lookup_terms(&self, prefix: &str, limit: usize) -> LookupOutcome;

    /// Check if cached data was recently updated for the given trigger type.
    ///
    /// Returns `true` when background refresh tasks have completed since the
    /// last search, indicating that the UI should re-run its query with the
    /// updated data.
    fn has_pending_updates(&self, trigger: Trigger) -> bool;

    /// Current command palette generation counter.
    ///
    /// This value increments whenever command data (PATH or shell commands) is
    /// refreshed, allowing the UI-level command result cache to be invalidated.
    fn command_generation(&self) -> u64;

    /// Downcast support for test setup on concrete backend types.
    ///
    /// This allows tests to obtain a `&mut LocalAutocompleteBackend` (or other
    /// concrete type) to directly manipulate cache state for deterministic
    /// test setup.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;

    /// Create a cloned instance of this backend.
    ///
    /// The clone shares cached data (e.g. the `Arc<Mutex<CacheState>>` in
    /// local mode) but gets a fresh matcher / pattern cache. This is needed
    /// because [`super::InlineAutocomplete`] must implement `Clone` (it lives
    /// inside `TaskEntryViewModel` which derives `Clone`).
    fn clone_box(&self) -> Box<dyn AutocompleteBackend>;
}
