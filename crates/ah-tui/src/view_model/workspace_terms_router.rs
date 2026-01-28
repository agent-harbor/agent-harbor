// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::{LookupOutcome, workspace_terms_enumerator::WorkspaceTermsEnumerator};

/// Repository-aware workspace terms provider.
///
/// Holds a default enumerator (for the initially detected workspace) and lazily
/// builds per-repository term enumerators when the active repository changes.
/// Callers should update the active repository whenever the user switches
/// workspaces so autocomplete queries target the correct project.
pub struct RepositoryWorkspaceTerms {
    default: Arc<dyn WorkspaceTermsEnumerator>,
    factory: Arc<dyn Fn(&str) -> Option<Arc<dyn WorkspaceTermsEnumerator>> + Send + Sync>,
    active_repo: Mutex<Option<String>>,
    cache: Mutex<HashMap<String, Arc<dyn WorkspaceTermsEnumerator>>>,
}

impl RepositoryWorkspaceTerms {
    pub fn new<F>(default: Arc<dyn WorkspaceTermsEnumerator>, factory: F) -> Self
    where
        F: Fn(&str) -> Option<Arc<dyn WorkspaceTermsEnumerator>> + Send + Sync + 'static,
    {
        Self {
            default,
            factory: Arc::new(factory),
            active_repo: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Set the active repository whose terms should be queried.
    pub fn set_active_repository(&self, repo: Option<String>) {
        let mut guard = self.active_repo.lock().unwrap();
        *guard = repo;
    }

    fn get_active_enumerator(&self) -> Arc<dyn WorkspaceTermsEnumerator> {
        let repo = self.active_repo.lock().unwrap().clone();
        let Some(repo) = repo else {
            return self.default.clone();
        };

        if let Some(found) = self.cache.lock().unwrap().get(&repo) {
            return found.clone();
        }

        if let Some(built) = (self.factory)(&repo) {
            self.cache.lock().unwrap().insert(repo.clone(), built.clone());
            built
        } else {
            self.default.clone()
        }
    }
}

impl WorkspaceTermsEnumerator for RepositoryWorkspaceTerms {
    fn lookup(&self, prefix: &str, limit: usize) -> LookupOutcome {
        self.get_active_enumerator().lookup(prefix, limit)
    }

    fn request_refresh(&self) {
        self.get_active_enumerator().request_refresh();
    }

    fn is_ready(&self) -> bool {
        self.get_active_enumerator().is_ready()
    }

    fn last_updated(&self) -> Option<std::time::Instant> {
        self.get_active_enumerator().last_updated()
    }
}
