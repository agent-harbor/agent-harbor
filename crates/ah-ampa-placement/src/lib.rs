// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AMPA install-time placement service (Phase E.2 of AMPA v1.1).
//!
//! This crate ties the parsed adapter manifest (Phase E.1 of AMPA v1.1)
//! to the executor placement matcher (Phase B M8.f) so the scheduler
//! refuses placement when the executors enrolled in the fleet do not
//! advertise the features the adapter declared in
//! `capabilities.required_executor_features`.
//!
//! # Architecture
//!
//! Three pieces compose:
//!
//! * [`ManifestStore`] — keyed by `channel_type`.  Today the store
//!   ships empty because the in-tree adapters live as Rust modules
//!   inside `ah-bot-manager` and carry no AMPA JSON manifests.  When
//!   external-process adapters land (Phase E.4 + the SDK), the
//!   manifest discovery loader populates the store at startup.  The
//!   store also accepts manual registration for tests + for the
//!   built-in pseudo-manifests we may want to ship for in-tree
//!   adapters (no required_executor_features today; the placement
//!   service still has value as an explicit "no constraints"
//!   answer).
//!
//! * [`InstallPlacementService`] — given a `chat_org_install_id`
//!   plus the install's `channel_type`, looks up the registered
//!   manifest, extracts the `required_executor_features` capability
//!   field, and queries [`ExecutorPlacementMatcher`] for placement
//!   candidates.  Returns [`InstallPlacement`] carrying the
//!   resolved features + matcher candidates + (when placement is
//!   unsatisfiable) the typed unmet-constraint report.
//!
//! * [`InstallPlacement`] — the serializable shape consumed by the
//!   REST endpoint and the operator UI.
//!
//! # Manifest-store strategy (E.2 decision)
//!
//! The E.2 plan offered two options for the manifest store:
//!
//! 1. **In-memory hardcoded** — keyed by `channel_type`, populated
//!    from a compile-time list of in-tree adapter pseudo-manifests.
//! 2. **File-loaded** — scan a directory of JSON manifests at
//!    startup (env-overridable via `AH_AMPA_MANIFEST_DIR`).
//!
//! E.2 ships **(1) with file-load as an opt-in extension**.  The
//! in-memory store is the source of truth.  A separate
//! [`ManifestStore::load_directory`] helper scans
//! `$AH_AMPA_MANIFEST_DIR/*.json` (when the env var is set) and
//! registers each parsed manifest under its `channel_type`.  This
//! keeps the in-process API simple while letting operators drop
//! external-adapter manifests into a directory without rebuilding
//! the binary — the discovery loader that Phase E.4 ships will use
//! this same surface.
//!
//! # In-tree adapters
//!
//! In-tree adapters (Slack, Telegram, Matrix, GitHub, etc.) DO NOT
//! ship AMPA JSON manifests today.  An install for one of those
//! channels resolves to an empty `required_executor_features` set,
//! which means the placement service answers "every executor is a
//! viable candidate" (the identity-filter path through the matcher).
//! That's correct: those adapters run in-process and do not need
//! any executor capability.
//!
//! # Test surface
//!
//! See `tests/placement_service.rs` for the integration tests that
//! cover the resolver + the matcher round-trip + the no-matching
//! path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_ampa_manifest::{AdapterCapabilities, AdapterManifest, ManifestParseError};
use ah_domain_types::executor_features::RequiredFeature;
use ah_local_db::placement::{
    ExecutorPlacementMatcher, ExplainUnmetReport, PlacementCandidate, PlacementError,
    SessionPlacementRequest,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors surfaced by [`InstallPlacementService::evaluate`].
#[derive(Debug, Error)]
pub enum InstallPlacementError {
    /// No install row matches the given install id.
    #[error("install not found")]
    InstallNotFound,
    /// The install's `channel_type` has no registered adapter
    /// manifest in the [`ManifestStore`].
    ///
    /// This is informational rather than fatal for in-tree adapters:
    /// the higher-level service can decide to treat "no manifest" as
    /// "no required features" (the AMPA v1 default).  The
    /// [`InstallPlacementService::evaluate`] entry point treats it
    /// as informational AND returns an `InstallPlacement` with an
    /// empty constraint set, so it surfaces as a successful "every
    /// executor is viable" result rather than this error.  Callers
    /// can still query [`ManifestStore::get`] directly to detect the
    /// gap.
    #[error("no registered manifest for channel_type={channel_type:?}")]
    NoManifestForChannelType {
        /// The channel_type that did not match any registered manifest.
        channel_type: String,
    },
    /// The underlying placement matcher failed (store error, etc.).
    #[error(transparent)]
    Placement(#[from] PlacementError),
    /// Manifest discovery failed at load time.
    #[error("manifest load failed: {0}")]
    ManifestLoad(String),
}

// ---------------------------------------------------------------------
// ManifestStore
// ---------------------------------------------------------------------

/// In-process registry of parsed adapter manifests, keyed by
/// `channel_type`.
///
/// The store accepts:
///
/// * Programmatic registration via [`Self::register`] (used by tests
///   and by host code that compiles in pseudo-manifests for in-tree
///   adapters).
/// * Directory-based load via [`Self::load_directory`] (scans
///   `$AH_AMPA_MANIFEST_DIR/*.json` when the env var is set; the
///   load itself is a no-op when no env var, no directory, or no
///   matching files exist).  E.4's discovery loader is a thin
///   wrapper around the same primitive.
///
/// The store is `Send + Sync` so it can sit in an `Arc` inside the
/// REST server's `AppState`.
#[derive(Debug, Default, Clone)]
pub struct ManifestStore {
    inner: Arc<ManifestStoreInner>,
}

#[derive(Debug, Default)]
struct ManifestStoreInner {
    by_channel_type: std::sync::RwLock<HashMap<String, AdapterManifest>>,
}

impl ManifestStore {
    /// Construct an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a parsed manifest under its `channel_type`.
    ///
    /// Returns `Some(old)` when an existing entry was replaced; this
    /// lets the discovery loader detect duplicate manifests.
    pub fn register(&self, manifest: AdapterManifest) -> Option<AdapterManifest> {
        let key = manifest.channel_type.clone();
        let mut guard = self.inner.by_channel_type.write().expect("ManifestStore lock poisoned");
        guard.insert(key, manifest)
    }

    /// Look up a manifest by `channel_type`.  Returns a clone so the
    /// caller does not need to hold the store's lock.
    pub fn get(&self, channel_type: &str) -> Option<AdapterManifest> {
        let guard = self.inner.by_channel_type.read().expect("ManifestStore lock poisoned");
        guard.get(channel_type).cloned()
    }

    /// Returns the channel_types currently registered, sorted
    /// lexicographically for stable iteration.
    pub fn registered_channel_types(&self) -> Vec<String> {
        let guard = self.inner.by_channel_type.read().expect("ManifestStore lock poisoned");
        let mut names: Vec<String> = guard.keys().cloned().collect();
        names.sort();
        names
    }

    /// `true` when no manifests are registered.
    pub fn is_empty(&self) -> bool {
        self.inner
            .by_channel_type
            .read()
            .expect("ManifestStore lock poisoned")
            .is_empty()
    }

    /// Scan the directory `$AH_AMPA_MANIFEST_DIR` (or the explicit
    /// `dir` argument), parse every `*.json` file, and register the
    /// parsed manifest under its `channel_type`.
    ///
    /// Returns the count of registered manifests on success.
    /// Aborted reads + parse errors are logged at WARN and skipped —
    /// a single malformed manifest must not crash the loader.
    pub fn load_directory<P: AsRef<Path>>(&self, dir: P) -> Result<usize, InstallPlacementError> {
        let dir = dir.as_ref();
        if !dir.exists() {
            return Ok(0);
        }
        let entries = std::fs::read_dir(dir).map_err(|e| {
            InstallPlacementError::ManifestLoad(format!("read_dir {:?}: {}", dir, e))
        })?;
        let mut count = 0usize;
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(?dir, error = %e, "skip malformed dir entry");
                    continue;
                }
            };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            match AdapterManifest::from_path(&path) {
                Ok((manifest, warnings)) => {
                    for w in &warnings {
                        tracing::warn!(path = %path.display(), warning = ?w,
                            "manifest parse warning");
                    }
                    self.register(manifest);
                    count += 1;
                }
                Err(ManifestParseError::Io { path, source }) => {
                    tracing::warn!(path = %path, error = %source, "skip unreadable manifest");
                }
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e,
                        "skip malformed manifest");
                }
            }
        }
        Ok(count)
    }

    /// Convenience: load from `$AH_AMPA_MANIFEST_DIR` when the env
    /// var is set, otherwise do nothing.
    pub fn load_from_env(&self) -> Result<usize, InstallPlacementError> {
        match std::env::var("AH_AMPA_MANIFEST_DIR") {
            Ok(s) if !s.is_empty() => self.load_directory(PathBuf::from(s)),
            _ => Ok(0),
        }
    }
}

// ---------------------------------------------------------------------
// InstallChannelLookup
// ---------------------------------------------------------------------

/// Resolver that maps an install id to its `channel_type`.
///
/// E.2 deliberately keeps this as a small async trait so the
/// crate stays free of the heavy `ah-bot-manager` dep graph (Mailpit,
/// IMAP, OAuth, DKIM).  The REST server adapts its
/// [`ChatOrgInstallStore`](https://docs.rs/ah-bot-manager) into a
/// trait object that the placement service consumes.
///
/// Implementations return `Ok(Some(channel_type))` when the install
/// exists, `Ok(None)` when it does not, and `Err(...)` only for
/// store-level IO errors.
#[async_trait::async_trait]
pub trait InstallChannelLookup: Send + Sync {
    /// Look up the `channel_type` for an install id.
    async fn lookup_channel_type(
        &self,
        install_id: i64,
    ) -> Result<Option<String>, InstallPlacementError>;
}

// ---------------------------------------------------------------------
// InstallPlacement (the serializable result)
// ---------------------------------------------------------------------

/// Phase E.2: the typed answer to "can this install be placed?".
///
/// Serializable for the REST surface; consumed by the manager-agent
/// to render placement-info pages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstallPlacement {
    /// Install id the answer pertains to.
    pub install_id: i64,
    /// Channel type the install belongs to (e.g. `"slack"`,
    /// `"mastodon-ui"`).
    pub channel_type: String,
    /// `true` when an AMPA adapter manifest was found for
    /// `channel_type`; `false` when the install's adapter has no
    /// registered AMPA manifest (the v1.0 in-tree adapter case).
    /// In-tree adapters fall back to the AMPA v1 default of "no
    /// required executor features" — every executor is viable.
    pub manifest_registered: bool,
    /// The required features pulled from the manifest's
    /// `capabilities.required_executor_features` block.  Empty when
    /// no manifest is registered or the manifest declares no
    /// constraints.
    pub required_features: Vec<RequiredFeature>,
    /// Matcher candidates (ordered by score desc, then executor_id
    /// asc).  Empty when no executor satisfies the constraints.
    pub candidates: Vec<PlacementCandidateView>,
    /// Per-executor typed unmet-constraint breakdown.  Populated
    /// even when placement succeeds (executors that did NOT make
    /// the candidate list still appear with their typed failures
    /// so the operator can see which executors are close to
    /// being viable).
    pub unmet_report: ExplainUnmetReport,
}

impl InstallPlacement {
    /// `true` when at least one candidate satisfies every constraint.
    pub fn is_satisfiable(&self) -> bool {
        !self.candidates.is_empty()
    }
}

/// Serializable mirror of [`PlacementCandidate`] (the
/// `ah-local-db` candidate type carries a non-`Serialize` shape
/// historically).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlacementCandidateView {
    /// Identifier of the matching executor.
    pub executor_id: String,
    /// Higher is better; ties broken by `executor_id` ascending.
    pub score: f64,
}

impl From<PlacementCandidate> for PlacementCandidateView {
    fn from(c: PlacementCandidate) -> Self {
        Self {
            executor_id: c.executor_id,
            score: c.score,
        }
    }
}

// ---------------------------------------------------------------------
// InstallPlacementService
// ---------------------------------------------------------------------

/// Phase E.2 install-time placement service.
///
/// Glues together the manifest store + install→channel resolver +
/// the executor placement matcher.  The REST server constructs
/// one service at startup, parameterized on its
/// [`ChatOrgInstallStore`](https://docs.rs/ah-bot-manager) adapter
/// and the shared [`Database`] pool.
pub struct InstallPlacementService<'pool> {
    manifest_store: ManifestStore,
    install_lookup: Arc<dyn InstallChannelLookup>,
    pool: &'pool sqlx::AnyPool,
}

impl<'pool> InstallPlacementService<'pool> {
    /// Construct a service bound to the given manifest store, install
    /// lookup, and database pool.
    pub fn new(
        manifest_store: ManifestStore,
        install_lookup: Arc<dyn InstallChannelLookup>,
        pool: &'pool sqlx::AnyPool,
    ) -> Self {
        Self {
            manifest_store,
            install_lookup,
            pool,
        }
    }

    /// Borrow the underlying manifest store (used by tests + by
    /// REST handlers that want to surface "no manifest registered"
    /// state directly).
    pub fn manifest_store(&self) -> &ManifestStore {
        &self.manifest_store
    }

    /// Resolve the install's required features from the registered
    /// manifest.  Returns `Ok(None)` when no manifest is registered
    /// for the install's `channel_type` (the v1 default case);
    /// returns `Ok(Some(features))` when the manifest is present
    /// (which may itself be an empty list when the manifest
    /// declares no `required_executor_features`).
    pub async fn resolve_required_features(
        &self,
        install_id: i64,
    ) -> Result<ResolvedFeatures, InstallPlacementError> {
        let channel_type = self
            .install_lookup
            .lookup_channel_type(install_id)
            .await?
            .ok_or(InstallPlacementError::InstallNotFound)?;

        match self.manifest_store.get(&channel_type) {
            Some(manifest) => Ok(ResolvedFeatures {
                channel_type,
                manifest_registered: true,
                required_features: manifest.capabilities.required_executor_features.clone(),
                capabilities: Some(manifest.capabilities),
            }),
            None => Ok(ResolvedFeatures {
                channel_type,
                manifest_registered: false,
                required_features: Vec::new(),
                capabilities: None,
            }),
        }
    }

    /// Evaluate placement for the install.  Returns the typed
    /// [`InstallPlacement`] with the resolved features, the matcher
    /// candidates, and the typed unmet-constraint report.
    ///
    /// Never errors on "no executor matches" — the report itself is
    /// the answer (`candidates` empty + `unmet_report` populated).
    /// Errors only on:
    /// * [`InstallPlacementError::InstallNotFound`] when the lookup
    ///   yields no row.
    /// * Underlying [`PlacementError::StoreError`] propagated as
    ///   [`InstallPlacementError::Placement`] for the REST handler
    ///   to render as 5xx.
    ///
    /// The inventory is read on one pooled connection with no org
    /// context: correct for a single-user (SQLite) deployment, empty on
    /// the hosted request pool, where every executor inventory relation
    /// is under forced row-level security. A hosted caller resolves the
    /// features first and evaluates them in the requesting organization's
    /// signed transaction with [`Self::evaluate_resolved_on`].
    pub async fn evaluate(
        &self,
        install_id: i64,
    ) -> Result<InstallPlacement, InstallPlacementError> {
        let resolved = self.resolve_required_features(install_id).await?;
        let mut conn = self.pool.acquire().await.map_err(|error| {
            InstallPlacementError::Placement(PlacementError::StoreError(error.to_string()))
        })?;
        self.evaluate_resolved_on(&mut conn, install_id, resolved).await
    }

    /// Evaluate already-resolved install features against the executor
    /// inventory visible on `conn`, normally the requesting organization's
    /// signed transaction (`ah_local_db::Database::begin_tenant_tx`). Every
    /// matcher query runs on `conn`, so on the hosted backend the candidates
    /// and the unmet report cover that organization's executors only and
    /// never another organization's, even under the same executor id.
    ///
    /// The install lookup is not part of this call: it reads its own store,
    /// and the caller resolves it ([`Self::resolve_required_features`])
    /// before opening the transaction, so nothing reads on a side connection
    /// while the transaction is open.
    pub async fn evaluate_resolved_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        install_id: i64,
        resolved: ResolvedFeatures,
    ) -> Result<InstallPlacement, InstallPlacementError> {
        let matcher = ExecutorPlacementMatcher::new(self.pool);
        let request = SessionPlacementRequest::new(resolved.required_features.clone());

        let candidates_result = matcher.find_candidates_for_request_on(conn, &request).await;
        let candidates = match candidates_result {
            Ok(c) => c.into_iter().map(PlacementCandidateView::from).collect(),
            Err(PlacementError::NoMatchingExecutor { .. }) => Vec::new(),
            Err(e) => return Err(InstallPlacementError::Placement(e)),
        };

        let unmet_report = matcher.explain_unmet_constraints_on(conn, &request).await?;

        Ok(InstallPlacement {
            install_id,
            channel_type: resolved.channel_type,
            manifest_registered: resolved.manifest_registered,
            required_features: resolved.required_features,
            candidates,
            unmet_report,
        })
    }
}

/// The intermediate result of [`InstallPlacementService::resolve_required_features`].
#[derive(Debug, Clone)]
pub struct ResolvedFeatures {
    /// Channel type of the install.
    pub channel_type: String,
    /// `true` when an AMPA manifest was registered for the channel.
    pub manifest_registered: bool,
    /// The required-feature set extracted from the manifest's
    /// `capabilities.required_executor_features` block; empty when
    /// no manifest is registered or the manifest declares none.
    pub required_features: Vec<RequiredFeature>,
    /// The full parsed capability block (when a manifest is
    /// registered); `None` for the v1-default path.
    pub capabilities: Option<AdapterCapabilities>,
}

// ---------------------------------------------------------------------
// Tests (in-crate)
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_store_register_get_round_trip() {
        let store = ManifestStore::new();
        assert!(store.is_empty());

        let manifest_json = serde_json::json!({
            "schema_version": "ampa-manifest/v1.1",
            "name": "test-ui",
            "channel_type": "test-ui",
            "version": "1.0.0",
            "protocol_versions": [1, 1.1],
            "binary": "/usr/bin/test-ui",
            "args": ["serve", "--stdio"],
            "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
            "capabilities": {
                "conversation_unit": "sliding_window",
                "body_format": "plain_text",
                "mention_resolution": { "kind": "addressed" },
                "auth_model": { "kind": "credentials" },
                "webhook_signature_scheme": { "kind": "none" },
                "recommended_inbound_transport": "gateway_ws",
                "attention_capability": { "kind": "full_read_act_on_mention" },
                "supports_threading": "flat_replies",
                "supports_attachments": false,
                "adapter_class": "ui_automation",
                "required_executor_features": [],
                "requires_browser_profile": true,
                "requires_desktop_session": false,
                "requires_human_bootstrap": true,
                "may_request_human_attention": true,
                "session_persistence": "cookies_in_profile",
                "expected_volume": "low_marketing",
                "terms_of_service_url": "https://example.org/tos"
            },
            "install_form_schema": { "fields": [] },
            "custom_tools": [],
            "common_tools_opt_in": [],
            "security": {
                "sandbox": "vm_required",
                "filesystem_access": "configured_paths",
                "network_access": "outbound_only"
            },
            "process_lifecycle": {
                "per_install_session": true,
                "max_concurrent_sessions": 1,
                "respawn_policy": "on_crash"
            },
            "minimum_host_version": "0.1.0"
        })
        .to_string();
        let (manifest, _warnings) = AdapterManifest::parse_json_str(&manifest_json).expect("parse");

        assert!(store.register(manifest.clone()).is_none());
        let got = store.get("test-ui").expect("registered");
        assert_eq!(got.channel_type, "test-ui");
        assert_eq!(store.registered_channel_types(), vec!["test-ui"]);
        assert!(!store.is_empty());

        // Re-register returns Some(old) — covers the duplicate path.
        assert!(store.register(manifest).is_some());
    }

    #[test]
    fn install_placement_is_satisfiable_helper() {
        let placement = InstallPlacement {
            install_id: 1,
            channel_type: "x".to_string(),
            manifest_registered: false,
            required_features: vec![],
            candidates: vec![PlacementCandidateView {
                executor_id: "e1".to_string(),
                score: 1.0,
            }],
            unmet_report: ExplainUnmetReport { executors: vec![] },
        };
        assert!(placement.is_satisfiable());

        let unsat = InstallPlacement {
            install_id: 1,
            channel_type: "x".to_string(),
            manifest_registered: true,
            required_features: vec![],
            candidates: vec![],
            unmet_report: ExplainUnmetReport { executors: vec![] },
        };
        assert!(!unsat.is_satisfiable());
    }
}
