// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote REST service autocomplete backend.
//!
//! Implements [`AutocompleteBackend`] by delegating all data operations to the
//! Agent Harbor REST API endpoint
//! `GET /api/v1/repositories/{id}/autocomplete`.
//!
//! Used when the TUI or WebUI operates in **remote mode**, connecting to a
//! REST service instead of accessing the local filesystem directly.
//!
//! ## Design
//!
//! - **Synchronous trait interface**: [`AutocompleteBackend`] is synchronous,
//!   so this backend uses a shared cache (`Arc<Mutex<RemoteCacheState>>`)
//!   that background tokio tasks populate. Calls like `search_files` return
//!   the most recently fetched results.
//!
//! - **Debouncing**: Avoids spawning redundant HTTP requests when the user
//!   types faster than the server can respond.
//!
//! - **Graceful degradation**: Returns empty results on network errors.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_core::LookupOutcome;
use ah_rest_api_contract::{AutocompleteQuery, AutocompleteResponse};
use ah_rest_client::RestClient;

use super::backend::AutocompleteBackend;
use super::{
    CommandEntry, CommandSource, Item, MenuContext, ScoredMatch, TokenizedCommand, Trigger,
};

// ========================================================================
// Constants
// ========================================================================

/// Maximum age of cached results before a background refresh is triggered.
const CACHE_STALENESS_THRESHOLD: Duration = Duration::from_millis(5_000);

/// How recently a cache update must have occurred to count as "pending".
const PENDING_UPDATE_WINDOW: Duration = Duration::from_millis(200);

/// Default per-type result limit sent to the server.
const DEFAULT_LIMIT: u32 = 25;

// ========================================================================
// Cache state
// ========================================================================

/// Cached results from the most recent REST autocomplete response.
#[derive(Debug, Clone)]
struct RemoteCacheState {
    last_response: Option<AutocompleteResponse>,
    last_query: Option<String>,
    last_types: Option<String>,
    /// Most recently requested query/types ("latest wins" debouncing).
    desired_query: Option<String>,
    desired_types: Option<String>,
    last_update: Option<Instant>,
    refresh_in_progress: bool,
    generation: u64,
    has_file_index: bool,
}

impl RemoteCacheState {
    fn empty() -> Self {
        Self {
            last_response: None,
            last_query: None,
            last_types: None,
            desired_query: None,
            desired_types: None,
            last_update: None,
            refresh_in_progress: false,
            generation: 0,
            has_file_index: false,
        }
    }
}

// ========================================================================
// RemoteAutocompleteBackend
// ========================================================================

/// Remote REST service backend for autocomplete.
///
/// Calls `GET /api/v1/repositories/{id}/autocomplete` for all completion
/// types. Fuzzy matching, filesystem scanning, and shell completion are
/// performed server-side; this backend is a thin caching HTTP client.
pub struct RemoteAutocompleteBackend {
    client: RestClient,
    repository_id: String,
    cache: Arc<std::sync::Mutex<RemoteCacheState>>,
}

impl RemoteAutocompleteBackend {
    /// Create a new remote backend targeting the given repository.
    pub fn new(client: RestClient, repository_id: String) -> Self {
        Self {
            client,
            repository_id,
            cache: Arc::new(std::sync::Mutex::new(RemoteCacheState::empty())),
        }
    }

    /// Spawn a background HTTP request to refresh the cache.
    ///
    /// No-ops if a request is already in flight or fresh results exist for
    /// the same query + types combination.
    fn spawn_refresh(&self, types: &str, query: &str) {
        let cache = Arc::clone(&self.cache);

        let client = self.client.clone();
        let repo_id = self.repository_id.clone();
        let query_owned = query.to_string();
        let types_owned = types.to_string();

        // Update "desired" first so in-flight requests will be followed by the
        // newest needle query once they complete.
        let should_spawn = {
            let mut state = cache.lock().unwrap();
            state.desired_query = Some(query_owned.clone());
            state.desired_types = Some(types_owned.clone());

            if state.refresh_in_progress {
                return;
            }

            if state.last_query.as_deref() == Some(query)
                && state.last_types.as_deref() == Some(types)
                && state.last_update.is_some_and(|t| t.elapsed() < CACHE_STALENESS_THRESHOLD)
            {
                return;
            }

            state.refresh_in_progress = true;
            true
        };

        if !should_spawn {
            return;
        }

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                // "Latest wins" debouncing: if the user types while a request is
                // in-flight, do one follow-up request for the most recent needle.
                let mut current_query = query_owned;
                let mut current_types = types_owned;

                loop {
                    let api_query = AutocompleteQuery {
                        q: Some(current_query.clone()),
                        types: Some(current_types.clone()),
                        limit: Some(DEFAULT_LIMIT),
                        include_hidden: None,
                        current_path: None,
                    };

                    let result = client.autocomplete(&repo_id, &api_query).await;

                    let (needs_follow_up, follow_up_query, follow_up_types) = {
                        let mut state = cache.lock().unwrap();
                        state.refresh_in_progress = false;

                        match result {
                            Ok(response) => {
                                if response.files.is_some() {
                                    state.has_file_index = true;
                                }
                                state.last_response = Some(response);
                                state.last_query = Some(current_query.clone());
                                state.last_types = Some(current_types.clone());
                                state.last_update = Some(Instant::now());
                                state.generation = state.generation.wrapping_add(1);
                            }
                            Err(e) => {
                                tracing::warn!("Remote autocomplete request failed: {e}");
                                return;
                            }
                        }

                        let desired_query = state.desired_query.clone().unwrap_or_default();
                        let desired_types =
                            state.desired_types.clone().unwrap_or_else(|| current_types.clone());

                        let needs_follow_up = state.last_query.as_deref() != Some(&desired_query)
                            || state.last_types.as_deref() != Some(&desired_types);

                        if needs_follow_up {
                            state.refresh_in_progress = true;
                        }

                        (needs_follow_up, desired_query, desired_types)
                    };

                    if needs_follow_up {
                        current_query = follow_up_query;
                        current_types = follow_up_types;
                        continue;
                    }

                    break;
                }
            });
        }
    }

    /// Return the cached response only if it matches the requested query+types.
    ///
    /// This prevents returning stale results for a previous needle.
    fn cached_response_for(&self, types: &str, query: &str) -> Option<AutocompleteResponse> {
        let state = self.cache.lock().unwrap();
        if state.last_types.as_deref() != Some(types) || state.last_query.as_deref() != Some(query)
        {
            return None;
        }
        state.last_response.clone()
    }

    fn types_for_trigger(trigger: Trigger) -> &'static str {
        match trigger {
            Trigger::At => "files",
            Trigger::Slash | Trigger::Tilde => "paths",
            Trigger::Backtick => "commands",
        }
    }
}

// ========================================================================
// AutocompleteBackend implementation
// ========================================================================

impl AutocompleteBackend for RemoteAutocompleteBackend {
    fn start_refresh(&mut self, trigger: Trigger) {
        match trigger {
            // Path completion is needle-driven per keystroke; don't warm it here.
            Trigger::Slash | Trigger::Tilde => {}
            // Warm caches used by `@` and command palette so the first keystroke has data.
            Trigger::At => self.spawn_refresh(Self::types_for_trigger(trigger), ""),
            Trigger::Backtick => self.spawn_refresh(Self::types_for_trigger(trigger), ""),
        }
    }

    fn search_files(&mut self, query: &str) -> Vec<ScoredMatch> {
        self.spawn_refresh("files", query);

        let files = self
            .cached_response_for("files", query)
            .and_then(|r| r.files)
            .unwrap_or_default();

        files
            .into_iter()
            .map(|f| {
                let replacement = format!("@{}", f.path);
                ScoredMatch {
                    item: Item {
                        id: f.path.clone(),
                        context: MenuContext::Trigger(Trigger::At),
                        label: f.path.clone(),
                        detail: None,
                        replacement,
                        command_source: None,
                    },
                    score: (f.relevance_score * 100.0) as u32,
                    indices: Vec::new(),
                }
            })
            .collect()
    }

    fn has_file_index(&self) -> bool {
        let state = self.cache.lock().unwrap();
        state.has_file_index || state.last_response.is_some()
    }

    fn complete_paths(&self, trigger: Trigger, _needle: &str) -> Vec<Item> {
        let needle = _needle;

        self.spawn_refresh("paths", needle);

        let paths = self
            .cached_response_for("paths", needle)
            .and_then(|r| r.paths)
            .unwrap_or_default();

        paths
            .into_iter()
            .map(|p| Item {
                id: p.path.clone(),
                context: MenuContext::Trigger(trigger),
                label: p.path.clone(),
                detail: None,
                replacement: p.path.clone(),
                command_source: None,
            })
            .collect()
    }

    fn collect_commands(&self) -> Vec<CommandEntry> {
        let commands = self
            .cached_response_for("commands", "")
            .and_then(|r| r.commands)
            .unwrap_or_default();

        let mut seen = HashSet::new();
        commands
            .into_iter()
            .filter(|c| seen.insert(c.command.clone()))
            .map(|c| CommandEntry::new(c.command, c.description, CommandSource::Shell))
            .collect()
    }

    fn collect_contextual_completions(
        &self,
        _line: &str,
        _tokenized: &TokenizedCommand,
        _timeout: Duration,
    ) -> Vec<CommandEntry> {
        let commands = self
            .cached_response_for("commands", "")
            .and_then(|r| r.commands)
            .unwrap_or_default();

        commands
            .into_iter()
            .flat_map(|c| {
                let mut entries = vec![CommandEntry::new(
                    c.command.clone(),
                    c.description.clone(),
                    CommandSource::Shell,
                )];
                for sub in &c.subcommands {
                    entries.push(CommandEntry::new(
                        sub.clone(),
                        None,
                        CommandSource::Contextual,
                    ));
                }
                entries
            })
            .collect()
    }

    fn lookup_terms(&self, prefix: &str, limit: usize) -> LookupOutcome {
        self.spawn_refresh("workspace-terms", prefix);

        let terms = self
            .cached_response_for("workspace-terms", prefix)
            .and_then(|r| r.workspace_terms)
            .unwrap_or_default();

        if terms.is_empty() {
            return LookupOutcome::empty();
        }

        let prefix_lower = prefix.to_lowercase();
        let matching: Vec<ah_core::TermEntry> = terms
            .into_iter()
            .filter(|t| t.term.to_lowercase().starts_with(&prefix_lower))
            .take(limit)
            .map(|t| ah_core::TermEntry {
                term: t.term,
                weight: (t.relevance_score * 100.0) as u32,
            })
            .collect();

        if matching.is_empty() {
            return LookupOutcome::empty();
        }

        // Compute shared extension (longest common prefix past the typed part).
        let first = &matching[0].term;
        let mut shared_len = first.len();
        for entry in matching.iter().skip(1) {
            shared_len = first
                .chars()
                .zip(entry.term.chars())
                .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
                .count()
                .min(shared_len);
        }

        let typed_len = prefix.chars().count();
        let shared_extension = if shared_len > typed_len {
            first.chars().skip(typed_len).take(shared_len - typed_len).collect()
        } else {
            String::new()
        };

        let shortest_completion = matching
            .iter()
            .min_by_key(|e| e.term.len())
            .map(|e| {
                if e.term.len() > typed_len {
                    e.term.chars().skip(typed_len).collect()
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();

        LookupOutcome {
            shared_extension,
            shortest_completion,
            entries: matching,
        }
    }

    fn has_pending_updates(&self, _trigger: Trigger) -> bool {
        let state = self.cache.lock().unwrap();
        state.last_update.is_some_and(|t| t.elapsed() < PENDING_UPDATE_WINDOW)
            && !state.refresh_in_progress
    }

    fn command_generation(&self) -> u64 {
        self.cache.lock().unwrap().generation
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn clone_box(&self) -> Box<dyn AutocompleteBackend> {
        Box::new(RemoteAutocompleteBackend {
            client: self.client.clone(),
            repository_id: self.repository_id.clone(),
            cache: Arc::clone(&self.cache),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_client::AuthConfig;
    use url::Url;

    fn sample_paths_response(paths: Vec<&str>) -> AutocompleteResponse {
        AutocompleteResponse {
            repository_id: "1".to_string(),
            query: "/".to_string(),
            files: None,
            workflows: None,
            workspace_terms: None,
            paths: Some(
                paths
                    .into_iter()
                    .map(|p| ah_rest_api_contract::AutocompletePath {
                        path: p.to_string(),
                        entry_type: "directory".to_string(),
                        basename: p.rsplit('/').next().unwrap_or(p).to_string(),
                        relevance_score: 1.0,
                    })
                    .collect(),
            ),
            commands: None,
            workspace_terms_ghost: None,
        }
    }

    #[tokio::test]
    async fn complete_paths_does_not_return_stale_results_for_different_needle() {
        let client = RestClient::new(
            Url::parse("http://127.0.0.1:0").unwrap(),
            AuthConfig::default(),
        );
        let backend = RemoteAutocompleteBackend::new(client, "1".to_string());

        // Seed cache with a prior needle's result.
        {
            let mut state = backend.cache.lock().unwrap();
            state.last_types = Some("paths".to_string());
            state.last_query = Some("/etc/".to_string());
            state.last_response = Some(sample_paths_response(vec!["/etc/ssh/"]));
            state.last_update = Some(Instant::now());
            // Prevent network calls during this unit test.
            state.refresh_in_progress = true;
        }

        // A different needle must not return the cached `/etc/` entries.
        let results = backend.complete_paths(Trigger::Slash, "/home/");
        assert!(results.is_empty(), "expected no stale cached results");

        // The same needle returns cached entries.
        let results = backend.complete_paths(Trigger::Slash, "/etc/");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].label, "/etc/ssh/");
    }

    #[tokio::test]
    async fn complete_paths_updates_desired_query_even_if_refresh_in_progress() {
        let client = RestClient::new(
            Url::parse("http://127.0.0.1:0").unwrap(),
            AuthConfig::default(),
        );
        let backend = RemoteAutocompleteBackend::new(client, "1".to_string());

        {
            let mut state = backend.cache.lock().unwrap();
            state.refresh_in_progress = true;
        }

        let _ = backend.complete_paths(Trigger::Slash, "/tmp/");

        let state = backend.cache.lock().unwrap();
        assert_eq!(state.desired_types.as_deref(), Some("paths"));
        assert_eq!(state.desired_query.as_deref(), Some("/tmp/"));
    }

    #[tokio::test]
    async fn start_refresh_is_noop_for_slash_and_tilde() {
        let client = RestClient::new(
            Url::parse("http://127.0.0.1:0").unwrap(),
            AuthConfig::default(),
        );
        let mut backend = RemoteAutocompleteBackend::new(client, "1".to_string());

        {
            let mut state = backend.cache.lock().unwrap();
            state.desired_query = Some("should-not-change".to_string());
            state.desired_types = Some("files".to_string());
        }

        backend.start_refresh(Trigger::Slash);
        backend.start_refresh(Trigger::Tilde);

        let state = backend.cache.lock().unwrap();
        assert_eq!(state.desired_query.as_deref(), Some("should-not-change"));
        assert_eq!(state.desired_types.as_deref(), Some("files"));
    }
}
