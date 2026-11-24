// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked-branch maintenance for Layer-4 starting-point artifacts.
//!
//! The service in this module owns in-process coalescing, status reporting, and
//! retry backoff. Durable artifact metadata remains in the unified
//! starting-point artifact store; callers provide that persistence through the
//! [`Layer4ArtifactCatalog`] trait.

use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::discriminant;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::starting_point::{
    TrackedExecutionEnvironmentConfig, TrackedRefConfig, TrackedRefRetentionConfig,
};
use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// A specific `(project, execution environment, ref)` maintenance target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchMaintenanceKey {
    pub project: String,
    pub repo_url: String,
    pub ref_name: String,
    pub environment: StartingPointExecutionEnvironment,
    pub architecture: StartingPointArchitecture,
    pub artifact_kind: StartingPointArtifactKind,
}

impl Hash for BranchMaintenanceKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.project.hash(state);
        self.repo_url.hash(state);
        self.ref_name.hash(state);
        discriminant(&self.environment.kind).hash(state);
        self.environment.name.hash(state);
        self.architecture.os.hash(state);
        self.architecture.arch.hash(state);
        self.architecture.variant.hash(state);
        discriminant(&self.artifact_kind).hash(state);
    }
}

impl BranchMaintenanceKey {
    /// Build all concrete maintenance keys from one tracked-ref config entry.
    pub fn from_tracked_ref(
        config: &TrackedRefConfig,
    ) -> Result<Vec<Self>, BranchMaintenanceError> {
        let mut keys = Vec::with_capacity(config.execution_environments.len());
        for env in &config.execution_environments {
            keys.push(Self::from_config_parts(config, env)?);
        }
        Ok(keys)
    }

    fn from_config_parts(
        config: &TrackedRefConfig,
        env: &TrackedExecutionEnvironmentConfig,
    ) -> Result<Self, BranchMaintenanceError> {
        Ok(Self {
            project: config.project.clone(),
            repo_url: config.repo_url.clone(),
            ref_name: config.ref_name.clone(),
            environment: StartingPointExecutionEnvironment {
                kind: parse_environment_kind(&env.kind)?,
                name: env.name.clone(),
            },
            architecture: StartingPointArchitecture {
                os: env.os.clone(),
                arch: env.arch.clone(),
                variant: env.variant.clone(),
            },
            artifact_kind: parse_artifact_kind(&env.artifact_kind)?,
        })
    }
}

/// Why a refresh was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefreshTrigger {
    Scheduled,
    Webhook,
    Manual,
}

/// Caller policy for failed refreshes and existing artifacts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchMaintenancePolicy {
    pub refresh_cadence: Duration,
    pub stale_after: Duration,
    pub retention: Option<TrackedRefRetentionConfig>,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for BranchMaintenancePolicy {
    fn default() -> Self {
        Self {
            refresh_cadence: Duration::from_secs(15 * 60),
            stale_after: Duration::from_secs(2 * 60 * 60),
            retention: None,
            initial_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(30 * 60),
        }
    }
}

impl BranchMaintenancePolicy {
    pub fn from_tracked_ref(config: &TrackedRefConfig) -> Result<Self, BranchMaintenanceError> {
        let default = Self::default();
        Ok(Self {
            refresh_cadence: parse_duration_opt(config.refresh_cadence.as_deref())?
                .unwrap_or(default.refresh_cadence),
            stale_after: parse_duration_opt(config.stale_after.as_deref())?
                .unwrap_or(default.stale_after),
            retention: config.retention.clone(),
            initial_backoff: default.initial_backoff,
            max_backoff: default.max_backoff,
        })
    }
}

/// A valid Layer-4 artifact available for launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer4ArtifactSummary {
    pub artifact_identity: String,
    pub resolved_source_commit: String,
    pub source_ref: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Input passed to a Layer-4 builder after ref resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer4BuildRequest {
    pub key: BranchMaintenanceKey,
    pub resolved_source_commit: String,
    pub trigger: RefreshTrigger,
}

/// Result returned by a refresh trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchMaintenanceRefresh {
    pub key: BranchMaintenanceKey,
    pub resolved_source_commit: Option<String>,
    pub status: BranchMaintenanceStatus,
}

/// Status for a single maintenance key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchMaintenanceStatus {
    pub key: BranchMaintenanceKey,
    pub in_flight: Option<BranchMaintenanceInFlight>,
    pub last_result: Option<BranchMaintenanceResult>,
    pub previous_valid_artifact: Option<Layer4ArtifactSummary>,
    pub next_retry_at: Option<DateTime<Utc>>,
    pub consecutive_failures: u32,
}

impl BranchMaintenanceStatus {
    fn idle(key: BranchMaintenanceKey) -> Self {
        Self {
            key,
            in_flight: None,
            last_result: None,
            previous_valid_artifact: None,
            next_retry_at: None,
            consecutive_failures: 0,
        }
    }
}

/// Details for the refresh currently owning a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchMaintenanceInFlight {
    pub trigger: RefreshTrigger,
    pub started_at: DateTime<Utc>,
}

/// Last completed refresh result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchMaintenanceResult {
    pub outcome: BranchMaintenanceOutcome,
    pub trigger: RefreshTrigger,
    pub resolved_source_commit: Option<String>,
    pub artifact: Option<Layer4ArtifactSummary>,
    pub previous_valid_artifact: Option<Layer4ArtifactSummary>,
    pub message: String,
    pub completed_at: DateTime<Utc>,
}

/// Refresh outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BranchMaintenanceOutcome {
    Built,
    AlreadyCurrent,
    Failed,
    BackingOff,
}

#[derive(Debug, thiserror::Error)]
pub enum BranchMaintenanceError {
    #[error("invalid branch maintenance config: {0}")]
    InvalidConfig(String),
    #[error("ref resolver failed for {repo_url} {ref_name}: {message}")]
    Resolve {
        repo_url: String,
        ref_name: String,
        message: String,
    },
    #[error("artifact catalog failed for {repo_url} {ref_name}: {message}")]
    Catalog {
        repo_url: String,
        ref_name: String,
        message: String,
    },
    #[error("Layer-4 build failed for {repo_url} {ref_name} at {commit}: {message}")]
    Build {
        repo_url: String,
        ref_name: String,
        commit: String,
        message: String,
    },
}

/// Fetches refs and resolves them to immutable commits.
#[async_trait]
pub trait BranchRefResolver: Send + Sync {
    async fn fetch_and_resolve(
        &self,
        repo_url: &str,
        ref_name: &str,
    ) -> Result<String, BranchMaintenanceError>;
}

/// Looks up existing valid Layer-4 artifacts.
#[async_trait]
pub trait Layer4ArtifactCatalog: Send + Sync {
    async fn find_valid_artifact(
        &self,
        key: &BranchMaintenanceKey,
        resolved_source_commit: &str,
        stale_after: Duration,
        now: DateTime<Utc>,
    ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError>;

    async fn latest_valid_artifact(
        &self,
        key: &BranchMaintenanceKey,
    ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError>;
}

/// Builds a missing or stale Layer-4 artifact.
#[async_trait]
pub trait Layer4ArtifactBuilder: Send + Sync {
    async fn build_layer4_artifact(
        &self,
        request: Layer4BuildRequest,
    ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError>;
}

/// Git-backed resolver for tracked branch refs.
///
/// Remote repositories are resolved with `git ls-remote <repo> <ref>`. Local
/// filesystem repositories fall back to `git -C <repo> rev-parse <ref>` so
/// developer and test configurations can use local paths without a network
/// remote.
#[derive(Debug, Default, Clone)]
pub struct GitBranchRefResolver;

#[async_trait]
impl BranchRefResolver for GitBranchRefResolver {
    async fn fetch_and_resolve(
        &self,
        repo_url: &str,
        ref_name: &str,
    ) -> Result<String, BranchMaintenanceError> {
        if Path::new(repo_url).exists() {
            return resolve_local_git_ref(repo_url, ref_name).await;
        }
        resolve_remote_git_ref(repo_url, ref_name).await
    }
}

/// Catalog implementation used when no durable artifact catalog has been wired.
///
/// It deliberately reports no existing artifacts rather than inventing cache
/// state. Paired with [`UnsupportedLayer4ArtifactBuilder`], refresh attempts
/// resolve the current ref and then return an actionable unconfigured-builder
/// failure.
#[derive(Debug, Default, Clone)]
pub struct EmptyLayer4ArtifactCatalog;

#[async_trait]
impl Layer4ArtifactCatalog for EmptyLayer4ArtifactCatalog {
    async fn find_valid_artifact(
        &self,
        _key: &BranchMaintenanceKey,
        _resolved_source_commit: &str,
        _stale_after: Duration,
        _now: DateTime<Utc>,
    ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
        Ok(None)
    }

    async fn latest_valid_artifact(
        &self,
        _key: &BranchMaintenanceKey,
    ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
        Ok(None)
    }
}

/// Builder used until a substrate-specific Layer-4 builder is configured.
#[derive(Debug, Default, Clone)]
pub struct UnsupportedLayer4ArtifactBuilder;

#[async_trait]
impl Layer4ArtifactBuilder for UnsupportedLayer4ArtifactBuilder {
    async fn build_layer4_artifact(
        &self,
        request: Layer4BuildRequest,
    ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
        Err(BranchMaintenanceError::Build {
            repo_url: request.key.repo_url,
            ref_name: request.key.ref_name,
            commit: request.resolved_source_commit,
            message: format!(
                "no Layer-4 artifact builder is configured for {} {} {}",
                request.key.environment.name,
                request.key.architecture.os,
                request.key.architecture.arch
            ),
        })
    }
}

/// Testable scheduled/webhook branch maintenance worker.
#[derive(Clone)]
pub struct BranchMaintenanceWorker {
    service: BranchMaintenanceService,
    tracked_refs: Arc<Vec<TrackedRefConfig>>,
}

impl BranchMaintenanceWorker {
    pub fn new(service: BranchMaintenanceService, tracked_refs: Vec<TrackedRefConfig>) -> Self {
        Self {
            service,
            tracked_refs: Arc::new(tracked_refs),
        }
    }

    pub fn service(&self) -> &BranchMaintenanceService {
        &self.service
    }

    pub fn tracked_refs(&self) -> &[TrackedRefConfig] {
        &self.tracked_refs
    }

    /// Run one scheduled pass across all configured tracked refs.
    pub async fn run_scheduled_pass(&self) -> Vec<BranchMaintenanceRefresh> {
        self.service
            .refresh_tracked_refs(&self.tracked_refs, RefreshTrigger::Scheduled)
            .await
    }

    /// Run one webhook-triggered pass across the supplied refs.
    pub async fn run_webhook_pass(
        &self,
        tracked_refs: &[TrackedRefConfig],
    ) -> Vec<BranchMaintenanceRefresh> {
        self.service.refresh_tracked_refs(tracked_refs, RefreshTrigger::Webhook).await
    }

    /// Run scheduled passes until the shutdown watch channel is set to true.
    pub async fn run_until_shutdown(self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let cadence = minimum_refresh_cadence(&self.tracked_refs)
            .unwrap_or_else(|| BranchMaintenancePolicy::default().refresh_cadence);
        let mut interval = tokio::time::interval(cadence);
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let results = self.run_scheduled_pass().await;
                    for result in results {
                        if result.status.last_result.as_ref().is_some_and(|last| {
                            last.outcome == BranchMaintenanceOutcome::Failed
                                || last.outcome == BranchMaintenanceOutcome::BackingOff
                        }) {
                            tracing::warn!(
                                key = %result.key,
                                status = ?result.status.last_result,
                                "branch maintenance refresh did not produce a current artifact"
                            );
                        }
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    }
}

/// Testable tracked-branch maintenance service.
#[derive(Clone)]
pub struct BranchMaintenanceService {
    resolver: Arc<dyn BranchRefResolver>,
    catalog: Arc<dyn Layer4ArtifactCatalog>,
    builder: Arc<dyn Layer4ArtifactBuilder>,
    statuses: Arc<Mutex<HashMap<BranchMaintenanceKey, BranchMaintenanceStatus>>>,
    key_locks: Arc<Mutex<HashMap<BranchMaintenanceKey, Arc<Mutex<()>>>>>,
}

impl BranchMaintenanceService {
    pub fn new(
        resolver: Arc<dyn BranchRefResolver>,
        catalog: Arc<dyn Layer4ArtifactCatalog>,
        builder: Arc<dyn Layer4ArtifactBuilder>,
    ) -> Self {
        Self {
            resolver,
            catalog,
            builder,
            statuses: Arc::new(Mutex::new(HashMap::new())),
            key_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Trigger one refresh. Concurrent calls for the same key are serialized;
    /// waiters re-check artifact availability after the owner completes, so a
    /// double trigger for a new tip results in one build.
    pub async fn refresh(
        &self,
        key: BranchMaintenanceKey,
        policy: BranchMaintenancePolicy,
        trigger: RefreshTrigger,
    ) -> BranchMaintenanceRefresh {
        let lock = self.lock_for_key(&key).await;
        let _guard = lock.lock().await;

        let now = Utc::now();
        if let Some(backing_off) = self.backoff_status(&key, trigger, now).await {
            return BranchMaintenanceRefresh {
                key,
                resolved_source_commit: backing_off
                    .last_result
                    .as_ref()
                    .and_then(|result| result.resolved_source_commit.clone()),
                status: backing_off,
            };
        }

        self.mark_in_flight(&key, trigger, now).await;
        let previous_valid_artifact = match self.catalog.latest_valid_artifact(&key).await {
            Ok(artifact) => artifact,
            Err(error) => {
                let status = self
                    .record_failure(
                        &key,
                        trigger,
                        None,
                        None,
                        format_actionable_error(&error),
                        &policy,
                    )
                    .await;
                return BranchMaintenanceRefresh {
                    key,
                    resolved_source_commit: None,
                    status,
                };
            }
        };

        let resolved_source_commit =
            match self.resolver.fetch_and_resolve(&key.repo_url, &key.ref_name).await {
                Ok(commit) => commit,
                Err(error) => {
                    let status = self
                        .record_failure(
                            &key,
                            trigger,
                            None,
                            previous_valid_artifact,
                            format_actionable_error(&error),
                            &policy,
                        )
                        .await;
                    return BranchMaintenanceRefresh {
                        key,
                        resolved_source_commit: None,
                        status,
                    };
                }
            };

        match self
            .catalog
            .find_valid_artifact(
                &key,
                &resolved_source_commit,
                policy.stale_after,
                Utc::now(),
            )
            .await
        {
            Ok(Some(artifact)) => {
                let status = self
                    .record_success(
                        &key,
                        trigger,
                        BranchMaintenanceOutcome::AlreadyCurrent,
                        Some(resolved_source_commit.clone()),
                        Some(artifact),
                        previous_valid_artifact,
                        "Layer-4 artifact is already current".to_string(),
                    )
                    .await;
                return BranchMaintenanceRefresh {
                    key,
                    resolved_source_commit: Some(resolved_source_commit),
                    status,
                };
            }
            Ok(None) => {}
            Err(error) => {
                let status = self
                    .record_failure(
                        &key,
                        trigger,
                        Some(resolved_source_commit.clone()),
                        previous_valid_artifact,
                        format_actionable_error(&error),
                        &policy,
                    )
                    .await;
                return BranchMaintenanceRefresh {
                    key,
                    resolved_source_commit: Some(resolved_source_commit),
                    status,
                };
            }
        }

        let request = Layer4BuildRequest {
            key: key.clone(),
            resolved_source_commit: resolved_source_commit.clone(),
            trigger,
        };
        match self.builder.build_layer4_artifact(request).await {
            Ok(artifact) => {
                let status = self
                    .record_success(
                        &key,
                        trigger,
                        BranchMaintenanceOutcome::Built,
                        Some(resolved_source_commit.clone()),
                        Some(artifact),
                        previous_valid_artifact,
                        "Layer-4 artifact built".to_string(),
                    )
                    .await;
                BranchMaintenanceRefresh {
                    key,
                    resolved_source_commit: Some(resolved_source_commit),
                    status,
                }
            }
            Err(error) => {
                let status = self
                    .record_failure(
                        &key,
                        trigger,
                        Some(resolved_source_commit.clone()),
                        previous_valid_artifact,
                        format_actionable_error(&error),
                        &policy,
                    )
                    .await;
                BranchMaintenanceRefresh {
                    key,
                    resolved_source_commit: Some(resolved_source_commit),
                    status,
                }
            }
        }
    }

    pub async fn status(&self, key: &BranchMaintenanceKey) -> BranchMaintenanceStatus {
        self.statuses
            .lock()
            .await
            .get(key)
            .cloned()
            .unwrap_or_else(|| BranchMaintenanceStatus::idle(key.clone()))
    }

    pub async fn all_statuses(&self) -> Vec<BranchMaintenanceStatus> {
        let mut statuses: Vec<_> = self.statuses.lock().await.values().cloned().collect();
        statuses.sort_by(|left, right| compare_key(&left.key, &right.key));
        statuses
    }

    /// Run one scheduled maintenance pass over configured refs.
    pub async fn refresh_tracked_refs(
        &self,
        tracked_refs: &[TrackedRefConfig],
        trigger: RefreshTrigger,
    ) -> Vec<BranchMaintenanceRefresh> {
        let mut results = Vec::new();
        for tracked_ref in tracked_refs {
            let policy = match BranchMaintenancePolicy::from_tracked_ref(tracked_ref) {
                Ok(policy) => policy,
                Err(error) => {
                    tracing::warn!(error = %error, "invalid tracked-ref maintenance policy");
                    continue;
                }
            };
            let keys = match BranchMaintenanceKey::from_tracked_ref(tracked_ref) {
                Ok(keys) => keys,
                Err(error) => {
                    tracing::warn!(error = %error, "invalid tracked-ref maintenance key");
                    continue;
                }
            };
            for key in keys {
                results.push(self.refresh(key, policy.clone(), trigger).await);
            }
        }
        results
    }

    async fn lock_for_key(&self, key: &BranchMaintenanceKey) -> Arc<Mutex<()>> {
        let mut locks = self.key_locks.lock().await;
        locks.entry(key.clone()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    async fn backoff_status(
        &self,
        key: &BranchMaintenanceKey,
        trigger: RefreshTrigger,
        now: DateTime<Utc>,
    ) -> Option<BranchMaintenanceStatus> {
        let mut statuses = self.statuses.lock().await;
        let status = statuses
            .entry(key.clone())
            .or_insert_with(|| BranchMaintenanceStatus::idle(key.clone()));
        if trigger == RefreshTrigger::Manual {
            return None;
        }
        let retry_at = status.next_retry_at?;
        if retry_at > now {
            status.last_result = Some(BranchMaintenanceResult {
                outcome: BranchMaintenanceOutcome::BackingOff,
                trigger,
                resolved_source_commit: status
                    .last_result
                    .as_ref()
                    .and_then(|result| result.resolved_source_commit.clone()),
                artifact: None,
                previous_valid_artifact: status.previous_valid_artifact.clone(),
                message: format!(
                    "Refresh is backing off after {} consecutive failure(s); next retry at {}",
                    status.consecutive_failures,
                    retry_at.to_rfc3339()
                ),
                completed_at: now,
            });
            return Some(status.clone());
        }
        None
    }

    async fn mark_in_flight(
        &self,
        key: &BranchMaintenanceKey,
        trigger: RefreshTrigger,
        now: DateTime<Utc>,
    ) {
        let mut statuses = self.statuses.lock().await;
        let status = statuses
            .entry(key.clone())
            .or_insert_with(|| BranchMaintenanceStatus::idle(key.clone()));
        status.in_flight = Some(BranchMaintenanceInFlight {
            trigger,
            started_at: now,
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_success(
        &self,
        key: &BranchMaintenanceKey,
        trigger: RefreshTrigger,
        outcome: BranchMaintenanceOutcome,
        resolved_source_commit: Option<String>,
        artifact: Option<Layer4ArtifactSummary>,
        previous_valid_artifact: Option<Layer4ArtifactSummary>,
        message: String,
    ) -> BranchMaintenanceStatus {
        let now = Utc::now();
        let mut statuses = self.statuses.lock().await;
        let status = statuses
            .entry(key.clone())
            .or_insert_with(|| BranchMaintenanceStatus::idle(key.clone()));
        status.in_flight = None;
        status.next_retry_at = None;
        status.consecutive_failures = 0;
        status.previous_valid_artifact = artifact.clone().or(previous_valid_artifact.clone());
        status.last_result = Some(BranchMaintenanceResult {
            outcome,
            trigger,
            resolved_source_commit,
            artifact,
            previous_valid_artifact,
            message,
            completed_at: now,
        });
        status.clone()
    }

    async fn record_failure(
        &self,
        key: &BranchMaintenanceKey,
        trigger: RefreshTrigger,
        resolved_source_commit: Option<String>,
        previous_valid_artifact: Option<Layer4ArtifactSummary>,
        message: String,
        policy: &BranchMaintenancePolicy,
    ) -> BranchMaintenanceStatus {
        let now = Utc::now();
        let mut statuses = self.statuses.lock().await;
        let status = statuses
            .entry(key.clone())
            .or_insert_with(|| BranchMaintenanceStatus::idle(key.clone()));
        status.in_flight = None;
        status.consecutive_failures = status.consecutive_failures.saturating_add(1);
        let backoff = backoff_for_failure(
            status.consecutive_failures,
            policy.initial_backoff,
            policy.max_backoff,
        );
        status.next_retry_at = Some(now + chrono::Duration::from_std(backoff).unwrap_or_default());
        status.previous_valid_artifact = previous_valid_artifact.clone();
        status.last_result = Some(BranchMaintenanceResult {
            outcome: BranchMaintenanceOutcome::Failed,
            trigger,
            resolved_source_commit,
            artifact: None,
            previous_valid_artifact,
            message,
            completed_at: now,
        });
        status.clone()
    }
}

/// The wait before the next attempt after `failures` consecutive failures:
/// `initial`, doubled per further failure, never more than `max` (zero when
/// nothing failed). Shared with the named starting-point maintenance worker
/// of the REST server, which backs off the same way.
pub fn backoff_for_failure(failures: u32, initial: Duration, max: Duration) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let shift = failures.saturating_sub(1).min(31);
    let multiplier = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
    initial.saturating_mul(multiplier).min(max)
}

fn format_actionable_error(error: &BranchMaintenanceError) -> String {
    match error {
        BranchMaintenanceError::Resolve {
            repo_url, ref_name, ..
        } => format!(
            "{error}. Check that the remote is reachable and that {ref_name} exists in {repo_url}."
        ),
        BranchMaintenanceError::Build { commit, .. } => {
            format!("{error}. Inspect the Layer-4 build logs for commit {commit} and retry.")
        }
        BranchMaintenanceError::Catalog { .. } | BranchMaintenanceError::InvalidConfig(_) => {
            error.to_string()
        }
    }
}

fn parse_environment_kind(
    value: &str,
) -> Result<StartingPointExecutionEnvironmentKind, BranchMaintenanceError> {
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "local-host" => Ok(StartingPointExecutionEnvironmentKind::LocalHost),
        "devcontainer" => Ok(StartingPointExecutionEnvironmentKind::Devcontainer),
        "local-vm" => Ok(StartingPointExecutionEnvironmentKind::LocalVm),
        "cloud-vm" => Ok(StartingPointExecutionEnvironmentKind::CloudVm),
        "remote-host" => Ok(StartingPointExecutionEnvironmentKind::RemoteHost),
        "custom" => Ok(StartingPointExecutionEnvironmentKind::Custom),
        other => Err(BranchMaintenanceError::InvalidConfig(format!(
            "unsupported execution environment kind {other:?}"
        ))),
    }
}

fn parse_artifact_kind(value: &str) -> Result<StartingPointArtifactKind, BranchMaintenanceError> {
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "filesystem-snapshot" => Ok(StartingPointArtifactKind::FilesystemSnapshot),
        "oci-image" => Ok(StartingPointArtifactKind::OciImage),
        "local-vm-image" => Ok(StartingPointArtifactKind::LocalVmImage),
        "cloud-vm-image" => Ok(StartingPointArtifactKind::CloudVmImage),
        other => Err(BranchMaintenanceError::InvalidConfig(format!(
            "unsupported artifact kind {other:?}"
        ))),
    }
}

fn parse_duration_opt(value: Option<&str>) -> Result<Option<Duration>, BranchMaintenanceError> {
    value.map(parse_duration).transpose()
}

fn parse_duration(value: &str) -> Result<Duration, BranchMaintenanceError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(BranchMaintenanceError::InvalidConfig(
            "duration must not be empty".to_string(),
        ));
    }
    let split_at = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(split_at);
    let amount: u64 = number.parse().map_err(|_| {
        BranchMaintenanceError::InvalidConfig(format!("invalid duration {value:?}"))
    })?;
    let secs = match unit {
        "" | "s" => amount,
        "m" => amount.saturating_mul(60),
        "h" => amount.saturating_mul(60 * 60),
        "d" => amount.saturating_mul(24 * 60 * 60),
        _ => {
            return Err(BranchMaintenanceError::InvalidConfig(format!(
                "invalid duration unit in {value:?}; expected s, m, h, or d"
            )));
        }
    };
    Ok(Duration::from_secs(secs))
}

fn minimum_refresh_cadence(tracked_refs: &[TrackedRefConfig]) -> Option<Duration> {
    tracked_refs
        .iter()
        .filter_map(|tracked_ref| {
            BranchMaintenancePolicy::from_tracked_ref(tracked_ref)
                .ok()
                .map(|policy| policy.refresh_cadence)
        })
        .min()
}

async fn resolve_remote_git_ref(
    repo_url: &str,
    ref_name: &str,
) -> Result<String, BranchMaintenanceError> {
    let output = tokio::process::Command::new("git")
        .arg("ls-remote")
        .arg(repo_url)
        .arg(ref_name)
        .output()
        .await
        .map_err(|error| BranchMaintenanceError::Resolve {
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            message: format!("failed to execute git ls-remote: {error}"),
        })?;

    if !output.status.success() {
        return Err(BranchMaintenanceError::Resolve {
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    parse_ls_remote_commit(repo_url, ref_name, &String::from_utf8_lossy(&output.stdout))
}

async fn resolve_local_git_ref(
    repo_url: &str,
    ref_name: &str,
) -> Result<String, BranchMaintenanceError> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo_url)
        .arg("rev-parse")
        .arg("--verify")
        .arg(ref_name)
        .output()
        .await
        .map_err(|error| BranchMaintenanceError::Resolve {
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            message: format!("failed to execute git rev-parse: {error}"),
        })?;

    if !output.status.success() {
        return Err(BranchMaintenanceError::Resolve {
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if commit.is_empty() {
        return Err(BranchMaintenanceError::Resolve {
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            message: "git rev-parse returned an empty commit".to_string(),
        });
    }
    Ok(commit)
}

fn parse_ls_remote_commit(
    repo_url: &str,
    ref_name: &str,
    stdout: &str,
) -> Result<String, BranchMaintenanceError> {
    stdout
        .lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find_map(|(commit, found_ref)| {
            if found_ref.trim() == ref_name {
                Some(commit.trim().to_string())
            } else {
                None
            }
        })
        .filter(|commit| !commit.is_empty())
        .ok_or_else(|| BranchMaintenanceError::Resolve {
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            message: "git ls-remote did not return the requested ref".to_string(),
        })
}

fn compare_key(left: &BranchMaintenanceKey, right: &BranchMaintenanceKey) -> std::cmp::Ordering {
    key_tuple(left).cmp(&key_tuple(right))
}

fn key_tuple(key: &BranchMaintenanceKey) -> (&str, &str, &str, &str, &str, &str) {
    (
        &key.project,
        &key.repo_url,
        &key.ref_name,
        &key.environment.name,
        &key.architecture.os,
        &key.architecture.arch,
    )
}

impl fmt::Display for BranchMaintenanceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}/{}@{}:{}",
            self.project,
            self.environment.name,
            self.ref_name,
            self.architecture.os,
            self.architecture.arch
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct MockResolver {
        commit: Mutex<String>,
    }

    #[async_trait]
    impl BranchRefResolver for MockResolver {
        async fn fetch_and_resolve(
            &self,
            _repo_url: &str,
            _ref_name: &str,
        ) -> Result<String, BranchMaintenanceError> {
            Ok(self.commit.lock().await.clone())
        }
    }

    #[derive(Default)]
    struct MockCatalog {
        artifacts: Mutex<HashMap<String, Layer4ArtifactSummary>>,
    }

    #[async_trait]
    impl Layer4ArtifactCatalog for MockCatalog {
        async fn find_valid_artifact(
            &self,
            key: &BranchMaintenanceKey,
            resolved_source_commit: &str,
            stale_after: Duration,
            now: DateTime<Utc>,
        ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
            let artifact = self
                .artifacts
                .lock()
                .await
                .get(&artifact_map_key(key, resolved_source_commit))
                .cloned();
            Ok(artifact.filter(|artifact| {
                now.signed_duration_since(artifact.created_at)
                    <= chrono::Duration::from_std(stale_after).unwrap_or_default()
            }))
        }

        async fn latest_valid_artifact(
            &self,
            key: &BranchMaintenanceKey,
        ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
            Ok(self
                .artifacts
                .lock()
                .await
                .values()
                .filter(|artifact| artifact.source_ref.as_deref() == Some(key.ref_name.as_str()))
                .max_by_key(|artifact| artifact.created_at)
                .cloned())
        }
    }

    struct MockBuilder {
        catalog: Arc<MockCatalog>,
        calls: AtomicUsize,
        fail: Mutex<Option<String>>,
    }

    #[async_trait]
    impl Layer4ArtifactBuilder for MockBuilder {
        async fn build_layer4_artifact(
            &self,
            request: Layer4BuildRequest,
        ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(message) = self.fail.lock().await.clone() {
                return Err(BranchMaintenanceError::Build {
                    repo_url: request.key.repo_url,
                    ref_name: request.key.ref_name,
                    commit: request.resolved_source_commit,
                    message,
                });
            }
            let artifact = Layer4ArtifactSummary {
                artifact_identity: format!("artifact-{}", request.resolved_source_commit),
                resolved_source_commit: request.resolved_source_commit.clone(),
                source_ref: Some(request.key.ref_name.clone()),
                created_at: Utc::now(),
            };
            self.catalog.artifacts.lock().await.insert(
                artifact_map_key(&request.key, &request.resolved_source_commit),
                artifact.clone(),
            );
            Ok(artifact)
        }
    }

    fn test_key() -> BranchMaintenanceKey {
        BranchMaintenanceKey {
            project: "project".to_string(),
            repo_url: "https://example.test/repo.git".to_string(),
            ref_name: "refs/heads/main".to_string(),
            environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalVm,
                name: "qemu-linux".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
        }
    }

    fn artifact_map_key(key: &BranchMaintenanceKey, commit: &str) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            key.repo_url,
            key.ref_name,
            key.environment.name,
            key.architecture.os,
            key.architecture.arch,
            commit
        )
    }

    #[tokio::test]
    async fn test_branch_maintenance_builds_new_tip_once() {
        let resolver = Arc::new(MockResolver {
            commit: Mutex::new("commit-b".to_string()),
        });
        let catalog = Arc::new(MockCatalog::default());
        let builder = Arc::new(MockBuilder {
            catalog: Arc::clone(&catalog),
            calls: AtomicUsize::new(0),
            fail: Mutex::new(None),
        });
        let service = BranchMaintenanceService::new(
            resolver,
            catalog,
            builder.clone() as Arc<dyn Layer4ArtifactBuilder>,
        );
        let key = test_key();
        let policy = BranchMaintenancePolicy::default();

        let (left, right) = tokio::join!(
            service.refresh(key.clone(), policy.clone(), RefreshTrigger::Webhook),
            service.refresh(key.clone(), policy, RefreshTrigger::Webhook)
        );

        assert_eq!(builder.calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            left.status.last_result.unwrap().outcome,
            BranchMaintenanceOutcome::Built | BranchMaintenanceOutcome::AlreadyCurrent
        ));
        assert!(matches!(
            right.status.last_result.unwrap().outcome,
            BranchMaintenanceOutcome::Built | BranchMaintenanceOutcome::AlreadyCurrent
        ));
        let status = service.status(&key).await;
        assert!(status.in_flight.is_none());
        assert_eq!(
            status.previous_valid_artifact.unwrap().artifact_identity,
            "artifact-commit-b"
        );
    }

    #[tokio::test]
    async fn e2e_image_backed_starting_points_tracked_branch_refresh_after_new_commit() {
        let resolver = Arc::new(MockResolver {
            commit: Mutex::new("commit-a".to_string()),
        });
        let catalog = Arc::new(MockCatalog::default());
        let builder = Arc::new(MockBuilder {
            catalog: Arc::clone(&catalog),
            calls: AtomicUsize::new(0),
            fail: Mutex::new(None),
        });
        let service = BranchMaintenanceService::new(
            resolver.clone(),
            catalog,
            builder.clone() as Arc<dyn Layer4ArtifactBuilder>,
        );
        let key = test_key();
        let policy = BranchMaintenancePolicy::default();

        let first = service.refresh(key.clone(), policy.clone(), RefreshTrigger::Scheduled).await;
        assert_eq!(
            first.resolved_source_commit.as_deref(),
            Some("commit-a"),
            "initial refresh must resolve and build the original tracked tip"
        );
        assert_eq!(
            first.status.last_result.as_ref().expect("first result").outcome,
            BranchMaintenanceOutcome::Built
        );

        *resolver.commit.lock().await = "commit-b".to_string();
        let second = service.refresh(key.clone(), policy.clone(), RefreshTrigger::Webhook).await;
        let second_result = second.status.last_result.as_ref().expect("second result");
        assert_eq!(second.resolved_source_commit.as_deref(), Some("commit-b"));
        assert_eq!(second_result.outcome, BranchMaintenanceOutcome::Built);
        assert_eq!(
            second_result
                .previous_valid_artifact
                .as_ref()
                .expect("previous artifact")
                .resolved_source_commit,
            "commit-a",
            "refreshing a new branch tip must retain the previously valid artifact for fallback"
        );
        assert_eq!(
            second_result.artifact.as_ref().expect("new artifact").resolved_source_commit,
            "commit-b"
        );
        assert_eq!(builder.calls.load(Ordering::SeqCst), 2);

        let repeated = service.refresh(key, policy, RefreshTrigger::Manual).await;
        assert_eq!(
            repeated.status.last_result.as_ref().expect("repeat result").outcome,
            BranchMaintenanceOutcome::AlreadyCurrent,
            "a repeated refresh at the same tip must use the cached Layer-4 artifact"
        );
        assert_eq!(
            builder.calls.load(Ordering::SeqCst),
            2,
            "already-current refresh must not invoke the Layer-4 builder again"
        );
    }

    #[tokio::test]
    async fn test_branch_maintenance_uses_previous_valid_artifact_on_failure() {
        let key = test_key();
        let resolver = Arc::new(MockResolver {
            commit: Mutex::new("commit-b".to_string()),
        });
        let catalog = Arc::new(MockCatalog::default());
        let previous = Layer4ArtifactSummary {
            artifact_identity: "artifact-commit-a".to_string(),
            resolved_source_commit: "commit-a".to_string(),
            source_ref: Some(key.ref_name.clone()),
            created_at: Utc::now() - chrono::Duration::minutes(5),
        };
        catalog
            .artifacts
            .lock()
            .await
            .insert(artifact_map_key(&key, "commit-a"), previous.clone());
        let builder = Arc::new(MockBuilder {
            catalog: Arc::clone(&catalog),
            calls: AtomicUsize::new(0),
            fail: Mutex::new(Some("compile failed".to_string())),
        });
        let service = BranchMaintenanceService::new(
            resolver,
            catalog,
            builder.clone() as Arc<dyn Layer4ArtifactBuilder>,
        );

        let refresh = service
            .refresh(
                key.clone(),
                BranchMaintenancePolicy::default(),
                RefreshTrigger::Scheduled,
            )
            .await;

        let result = refresh.status.last_result.as_ref().unwrap();
        assert_eq!(result.outcome, BranchMaintenanceOutcome::Failed);
        assert_eq!(
            result.previous_valid_artifact.as_ref().unwrap().artifact_identity,
            previous.artifact_identity
        );
        assert!(result.message.contains("compile failed"));
        assert!(refresh.status.next_retry_at.is_some());
        assert_eq!(builder.calls.load(Ordering::SeqCst), 1);

        let still_available = service.catalog.latest_valid_artifact(&key).await.unwrap().unwrap();
        assert_eq!(still_available.artifact_identity, "artifact-commit-a");
    }

    #[test]
    fn tracked_ref_config_builds_maintenance_key_and_policy() {
        let config = TrackedRefConfig {
            project: "project".to_string(),
            repo_url: "https://example.test/repo.git".to_string(),
            ref_name: "refs/heads/main".to_string(),
            execution_environments: vec![TrackedExecutionEnvironmentConfig {
                kind: "local-vm".to_string(),
                name: "qemu-linux".to_string(),
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
                artifact_kind: "local-vm-image".to_string(),
            }],
            refresh_cadence: Some("5m".to_string()),
            stale_after: Some("1h".to_string()),
            retention: None,
        };

        let keys = BranchMaintenanceKey::from_tracked_ref(&config).unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(
            keys[0].environment.kind,
            StartingPointExecutionEnvironmentKind::LocalVm
        );
        assert_eq!(
            keys[0].artifact_kind,
            StartingPointArtifactKind::LocalVmImage
        );
        let policy = BranchMaintenancePolicy::from_tracked_ref(&config).unwrap();
        assert_eq!(policy.refresh_cadence, Duration::from_secs(300));
        assert_eq!(policy.stale_after, Duration::from_secs(3600));
    }
}
