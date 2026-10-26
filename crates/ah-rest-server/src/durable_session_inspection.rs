// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable terminal-state inspection for executor-resident sessions.
//!
//! A VM or devcontainer owns its live workspace, so the host REST server must
//! query that executor for session diffs and files. Terminal cleanup destroys
//! the executor. This module captures a bounded, all-or-nothing inspection
//! bundle before teardown and stores it under the existing recordings root.
//! Small tenant/session indexes point at one canonical child-session bundle so
//! parent recording aliases do not duplicate file bodies.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ah_executor_control_proto::{SessionDiffPayload, SessionFilePayload};
use ah_rest_api_contract::{SnapshotDiffFileStat, SnapshotReference};
use axum::http::HeaderValue;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use fs2::FileExt;
use serde::de::{DeserializeSeed, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use thiserror::Error;

use crate::executor_routing::{ExecutorPullClient, PullClientError, TypedPullClient};

const STORE_VERSION: u32 = 1;
const STORE_DIRECTORY: &str = ".durable-session-inspection-v1";
const MAX_IDENTIFIER_BYTES: usize = 1_024;
const MAX_PATH_BYTES: usize = 4_096;
const MAX_CONTENT_TYPE_BYTES: usize = 1_024;
const MAX_FILE_STAT_BYTES: usize = 12 * 1_024;
const ABSOLUTE_MAX_FILES: usize = 4_096;
pub(crate) const MAX_ROUTE_ALIASES: usize = 16;

/// Default limits applied before any executor response reaches durable storage.
#[derive(Debug, Clone, Copy)]
pub struct InspectionCaptureLimits {
    pub max_files: usize,
    pub max_file_bytes: usize,
    pub max_aggregate_file_bytes: usize,
    pub max_session_diff_bytes: usize,
    pub max_file_diff_bytes: usize,
    pub max_aggregate_file_diff_bytes: usize,
    pub max_stat_bytes: usize,
    pub max_bundle_bytes: usize,
}

impl Default for InspectionCaptureLimits {
    fn default() -> Self {
        Self {
            max_files: ABSOLUTE_MAX_FILES,
            max_file_bytes: 8 * 1024 * 1024,
            max_aggregate_file_bytes: 32 * 1024 * 1024,
            max_session_diff_bytes: 16 * 1024 * 1024,
            max_file_diff_bytes: 2 * 1024 * 1024,
            max_aggregate_file_diff_bytes: 32 * 1024 * 1024,
            max_stat_bytes: 2 * 1024 * 1024,
            max_bundle_bytes: 96 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Error)]
pub enum InspectionCaptureError {
    #[error("invalid terminal inspection payload: {0}")]
    Invalid(String),
    #[error("terminal inspection payload exceeds configured limits: {0}")]
    TooLarge(String),
    #[error("executor inspection RPC failed: {0}")]
    Executor(#[from] PullClientError),
    #[error("durable terminal inspection I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("durable terminal inspection serialization failed: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("durable terminal inspection blocking task failed: {0}")]
    BlockingTask(String),
}

/// One validated terminal inspection bundle loaded under a tenant/session key.
#[derive(Debug, Clone)]
pub struct LoadedSessionInspection {
    bundle: PersistedInspectionBundle,
    max_file_bytes: usize,
}

impl LoadedSessionInspection {
    pub fn canonical_session_id(&self) -> &str {
        &self.bundle.canonical_session_id
    }

    pub fn aliases(&self) -> &[String] {
        &self.bundle.route_session_ids
    }

    pub fn from_snapshot(&self) -> SnapshotReference {
        snapshot_reference(&self.bundle.diff.from_snapshot_id)
    }

    pub fn to_snapshot(&self) -> SnapshotReference {
        snapshot_reference(&self.bundle.diff.to_snapshot_id)
    }

    pub fn matches_head_snapshot(&self, requested: Option<&str>) -> bool {
        requested.is_none_or(|requested| requested == self.bundle.diff.to_snapshot_id)
    }

    pub fn diff(&self) -> &SessionDiffPayload {
        &self.bundle.diff
    }

    pub fn files(&self) -> impl ExactSizeIterator<Item = &SnapshotDiffFileStat> {
        self.bundle.files.iter().map(|file| &file.stat)
    }

    pub fn file(&self, requested_path: &str) -> Option<LoadedInspectionFile<'_>> {
        self.bundle
            .files
            .iter()
            .find(|file| {
                file.stat.path == requested_path
                    || file.stat.old_path.as_deref() == Some(requested_path)
            })
            .map(|file| LoadedInspectionFile {
                file,
                max_file_bytes: self.max_file_bytes,
            })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LoadedInspectionFile<'a> {
    file: &'a PersistedInspectionFile,
    max_file_bytes: usize,
}

impl<'a> LoadedInspectionFile<'a> {
    pub fn stat(self) -> &'a SnapshotDiffFileStat {
        &self.file.stat
    }

    pub fn diff(self) -> &'a str {
        &self.file.diff
    }

    pub fn size_bytes(self) -> Option<u64> {
        self.file.content.as_ref().map(|content| content.size_bytes)
    }

    pub fn content_type(self) -> Option<&'a str> {
        self.file.content.as_ref().map(|content| content.content_type.as_str())
    }

    pub fn content(self) -> Result<Option<LoadedInspectionContent>, InspectionCaptureError> {
        self.file
            .content
            .as_ref()
            .map(|content| decode_content(content, self.max_file_bytes))
            .transpose()
    }

    /// Decode a captured body outside the async runtime worker. Metadata-only
    /// callers should use [`Self::size_bytes`] and [`Self::content_type`] and
    /// avoid decoding the body entirely.
    pub async fn content_async(
        self,
    ) -> Result<Option<LoadedInspectionContent>, InspectionCaptureError> {
        let Some(content) = self.file.content.clone() else {
            return Ok(None);
        };
        let max_file_bytes = self.max_file_bytes;
        let decoded = tokio::task::spawn_blocking(move || decode_content(&content, max_file_bytes))
            .await
            .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))??;
        Ok(Some(decoded))
    }
}

#[derive(Debug, Clone)]
pub struct LoadedInspectionContent {
    pub path: String,
    pub snapshot_id: String,
    pub content_type: String,
    pub size_bytes: u64,
    pub bytes: Vec<u8>,
}

/// A fully fetched and validated executor response that has not been published.
///
/// Keeping remote capture separate from durable publication lets lifecycle
/// callers apply a deadline only to executor RPC work. Once publication starts,
/// it is awaited to completion instead of leaving an unabortable blocking task
/// capable of publishing after teardown or alias rebinding.
#[derive(Debug)]
pub struct CapturedSessionInspection {
    bundle: PersistedInspectionBundle,
    reservation_id: Option<String>,
    binding_hash: Option<String>,
}

/// Exclusive publication authority returned by an alias reservation.
///
/// A later reservation replaces this generation under the store lock. The
/// older capture may finish its remote reads, but cannot publish through an
/// alias now owned by the newer generation.
#[derive(Debug)]
pub struct InspectionCaptureReservation {
    tenant_id: String,
    canonical_session_id: String,
    route_session_ids: Vec<String>,
    reservation_id: String,
    binding_hash: Option<String>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum AliasReservationMode {
    Rebind,
    PreserveDifferentCanonical,
    PreserveDifferentBinding,
}

/// Filesystem-backed store rooted below the server's recordings directory.
#[derive(Debug, Clone)]
pub struct DurableSessionInspectionStore {
    root: PathBuf,
    limits: InspectionCaptureLimits,
}

impl DurableSessionInspectionStore {
    pub fn new(recordings_dir: impl AsRef<Path>) -> Self {
        Self::with_limits(recordings_dir, InspectionCaptureLimits::default())
    }

    pub fn with_limits(recordings_dir: impl AsRef<Path>, limits: InspectionCaptureLimits) -> Self {
        Self {
            root: recordings_dir.as_ref().join(STORE_DIRECTORY),
            limits,
        }
    }

    /// Fetch and validate every changed file and per-file diff without
    /// publishing an alias. CPU-heavy base64 validation runs on the blocking
    /// pool so a hostile but bounded executor response cannot monopolize an
    /// asynchronous runtime worker.
    pub async fn capture(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
        client: Arc<dyn ExecutorPullClient>,
    ) -> Result<CapturedSessionInspection, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("canonical session id", canonical_session_id)?;
        let route_session_ids = normalized_route_ids(canonical_session_id, route_session_ids)?;

        let typed_client = TypedPullClient::new(client.as_ref());
        let diff = typed_client.session_diff(canonical_session_id.to_string()).await?;
        let canonical_session_id_for_validation = canonical_session_id.to_string();
        let limits = self.limits;
        let (diff, stats) = tokio::task::spawn_blocking(move || {
            validate_diff_identity_and_limits(&diff, &canonical_session_id_for_validation, limits)?;
            let mut seen_paths = HashSet::with_capacity(diff.files.len().saturating_mul(2));
            let mut stats = Vec::with_capacity(diff.files.len());
            for raw_stat in &diff.files {
                let stat = deserialize_file_stat(raw_stat, "file stat")?;
                validate_file_stat(&stat)?;
                reserve_file_path_identities(&mut seen_paths, &stat)?;
                stats.push(stat);
            }
            validate_file_stat_totals(&diff, stats.len(), stats.iter())?;
            Ok::<_, InspectionCaptureError>((diff, stats))
        })
        .await
        .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))??;

        let mut files = Vec::with_capacity(stats.len());
        let mut aggregate_file_bytes = 0usize;
        let mut aggregate_file_diff_bytes = 0usize;
        for stat in stats {
            let path_diff = typed_client
                .session_diff_path(canonical_session_id.to_string(), stat.path.clone())
                .await?;
            if path_diff.session_id != canonical_session_id || path_diff.path != stat.path {
                return Err(InspectionCaptureError::Invalid(format!(
                    "per-file diff identity mismatch for '{}'",
                    stat.path
                )));
            }
            enforce_limit(
                "per-file diff",
                path_diff.diff.len(),
                self.limits.max_file_diff_bytes,
            )?;
            aggregate_file_diff_bytes =
                aggregate_file_diff_bytes.checked_add(path_diff.diff.len()).ok_or_else(|| {
                    InspectionCaptureError::TooLarge("file diff byte count overflow".into())
                })?;
            enforce_limit(
                "aggregate per-file diffs",
                aggregate_file_diff_bytes,
                self.limits.max_aggregate_file_diff_bytes,
            )?;

            let content = if stat.status == "deleted" {
                None
            } else {
                let payload = typed_client
                    .read_session_file(canonical_session_id.to_string(), stat.path.clone())
                    .await?;
                let canonical_session_id = canonical_session_id.to_string();
                let expected_path = stat.path.clone();
                let expected_snapshot_id = diff.to_snapshot_id.clone();
                let max_file_bytes = self.limits.max_file_bytes;
                let validated = tokio::task::spawn_blocking(move || {
                    validate_file_content(
                        payload,
                        &canonical_session_id,
                        &expected_path,
                        &expected_snapshot_id,
                        max_file_bytes,
                    )
                })
                .await
                .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))??;
                aggregate_file_bytes = aggregate_file_bytes
                    .checked_add(usize::try_from(validated.size_bytes).map_err(|_| {
                        InspectionCaptureError::TooLarge(
                            "validated file size does not fit this platform".into(),
                        )
                    })?)
                    .ok_or_else(|| {
                        InspectionCaptureError::TooLarge(
                            "aggregate file byte count overflow".into(),
                        )
                    })?;
                enforce_limit(
                    "aggregate file content",
                    aggregate_file_bytes,
                    self.limits.max_aggregate_file_bytes,
                )?;
                Some(Arc::new(validated))
            };

            files.push(PersistedInspectionFile {
                stat,
                diff: path_diff.diff,
                content,
            });
        }

        Ok(CapturedSessionInspection {
            bundle: PersistedInspectionBundle {
                version: STORE_VERSION,
                tenant_id: tenant_id.to_string(),
                canonical_session_id: canonical_session_id.to_string(),
                route_session_ids,
                diff: BoundedSessionDiffPayload(diff),
                files,
            },
            reservation_id: None,
            binding_hash: None,
        })
    }

    /// Capture using a previously acquired publication reservation.
    pub async fn capture_reserved(
        &self,
        reservation: InspectionCaptureReservation,
        client: Arc<dyn ExecutorPullClient>,
    ) -> Result<CapturedSessionInspection, InspectionCaptureError> {
        let mut captured = self
            .capture(
                &reservation.tenant_id,
                &reservation.canonical_session_id,
                &reservation.route_session_ids,
                client,
            )
            .await?;
        captured.reservation_id = Some(reservation.reservation_id);
        captured.binding_hash = reservation.binding_hash;
        Ok(captured)
    }

    /// Publish a previously validated capture with durable atomic file
    /// replacement. Callers must await this operation once it starts.
    pub async fn persist_captured(
        &self,
        captured: CapturedSessionInspection,
    ) -> Result<LoadedSessionInspection, InspectionCaptureError> {
        let store = self.clone();
        let bundle = tokio::task::spawn_blocking(move || {
            let CapturedSessionInspection {
                mut bundle,
                reservation_id,
                binding_hash,
            } = captured;
            store.persist_bundle(
                &mut bundle,
                reservation_id.as_deref(),
                binding_hash.as_deref(),
            )?;
            Ok::<_, InspectionCaptureError>(bundle)
        })
        .await
        .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))??;
        Ok(LoadedSessionInspection {
            bundle,
            max_file_bytes: self.limits.max_file_bytes,
        })
    }

    /// Reserve, capture, and publish a terminal inspection in one convenience
    /// call. Reservation first invalidates stale reusable aliases and fences an
    /// older concurrent capture. Validation still completes before bundle
    /// publication, so malformed or oversized remote data leaves only an
    /// unreadable fail-closed reservation, never a partial snapshot.
    pub async fn capture_and_persist(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
        client: Arc<dyn ExecutorPullClient>,
    ) -> Result<LoadedSessionInspection, InspectionCaptureError> {
        let reservation = self
            .reserve_capture_aliases(tenant_id, canonical_session_id, route_session_ids)
            .await?;
        let captured = self.capture_reserved(reservation, client).await?;
        self.persist_captured(captured).await
    }

    /// Load without occupying an async runtime worker with bounded filesystem
    /// reads, hashing, JSON decoding, or lock contention.
    pub async fn load_async(
        &self,
        tenant_id: &str,
        route_session_id: &str,
    ) -> Result<Option<LoadedSessionInspection>, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("route session id", route_session_id)?;
        let store = self.clone();
        let tenant_id = tenant_id.to_string();
        let route_session_id = route_session_id.to_string();
        tokio::task::spawn_blocking(move || store.load(&tenant_id, &route_session_id))
            .await
            .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))?
    }

    /// Publish fail-closed capture reservations for aliases before remote RPCs
    /// begin. A later capture for the same parent replaces the reservation;
    /// an older in-flight capture may then publish its canonical child but
    /// cannot overwrite that parent with stale data.
    pub async fn reserve_capture_aliases(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
    ) -> Result<InspectionCaptureReservation, InspectionCaptureError> {
        self.reserve_capture_aliases_with_mode(
            tenant_id,
            canonical_session_id,
            route_session_ids,
            None,
            AliasReservationMode::Rebind,
        )
        .await
    }

    /// Reserve aliases for a terminal child without overwriting a route that a
    /// different canonical child has already reserved or published. This is
    /// the durable side of binding-checked route cleanup: a stale teardown may
    /// still retain its own canonical snapshot, but cannot reclaim a parent or
    /// canonical key after a newer child has taken ownership.
    pub async fn reserve_capture_aliases_if_canonical_matches(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
    ) -> Result<InspectionCaptureReservation, InspectionCaptureError> {
        self.reserve_capture_aliases_with_mode(
            tenant_id,
            canonical_session_id,
            route_session_ids,
            None,
            AliasReservationMode::PreserveDifferentCanonical,
        )
        .await
    }

    /// Reserve aliases for a newly live executor binding. Rebinding is
    /// deliberate here: registration establishes the new owner before the
    /// route becomes observable and fences every earlier capture generation.
    pub async fn reserve_capture_aliases_for_binding(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
        executor_id: &str,
    ) -> Result<InspectionCaptureReservation, InspectionCaptureError> {
        self.reserve_capture_aliases_with_mode(
            tenant_id,
            canonical_session_id,
            route_session_ids,
            Some(executor_id),
            AliasReservationMode::Rebind,
        )
        .await
    }

    /// Reserve aliases for terminal capture only while both the canonical
    /// child and executor identity still match the live binding.
    pub async fn reserve_capture_aliases_if_binding_matches(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
        executor_id: &str,
    ) -> Result<InspectionCaptureReservation, InspectionCaptureError> {
        self.reserve_capture_aliases_with_mode(
            tenant_id,
            canonical_session_id,
            route_session_ids,
            Some(executor_id),
            AliasReservationMode::PreserveDifferentBinding,
        )
        .await
    }

    async fn reserve_capture_aliases_with_mode(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
        executor_id: Option<&str>,
        mode: AliasReservationMode,
    ) -> Result<InspectionCaptureReservation, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("canonical session id", canonical_session_id)?;
        if let Some(executor_id) = executor_id {
            validate_identifier("executor id", executor_id)?;
        }
        let route_session_ids = normalized_route_ids(canonical_session_id, route_session_ids)?;
        let store = self.clone();
        let tenant_id = tenant_id.to_string();
        let canonical_session_id = canonical_session_id.to_string();
        let binding_hash = executor_id.map(|executor_id| key_hash("executor", executor_id));
        let reservation_id = uuid::Uuid::new_v4().simple().to_string();
        tokio::task::spawn_blocking(move || {
            let route_session_ids = store.reserve_capture_aliases_blocking(
                &tenant_id,
                &canonical_session_id,
                &route_session_ids,
                &reservation_id,
                binding_hash.as_deref(),
                mode,
            )?;
            Ok(InspectionCaptureReservation {
                tenant_id,
                canonical_session_id,
                route_session_ids,
                reservation_id,
                binding_hash,
            })
        })
        .await
        .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))?
    }

    /// Load a bundle only through an exact tenant/session alias. Corrupt
    /// indexes and bundles fail closed instead of falling back to host files.
    pub fn load(
        &self,
        tenant_id: &str,
        route_session_id: &str,
    ) -> Result<Option<LoadedSessionInspection>, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("route session id", route_session_id)?;
        if !path_exists_no_follow(&self.root)? {
            return Ok(None);
        }
        let _lock = self.lock_shared()?;
        if !self.validate_tenant_store_directories(tenant_id)? {
            return Ok(None);
        }
        self.load_locked(tenant_id, route_session_id)
    }

    /// Remove one session alias. The canonical bundle is reclaimed once no
    /// alias from that bundle remains, matching the owning session's explicit
    /// deletion lifecycle instead of retaining an independent cache forever.
    pub fn remove_session(
        &self,
        tenant_id: &str,
        route_session_id: &str,
    ) -> Result<bool, InspectionCaptureError> {
        self.remove_session_if_canonical(tenant_id, route_session_id, None, None)
    }

    fn remove_session_if_canonical(
        &self,
        tenant_id: &str,
        route_session_id: &str,
        expected_canonical_session_id: Option<&str>,
        expected_binding_hash: Option<&str>,
    ) -> Result<bool, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("route session id", route_session_id)?;
        if !path_exists_no_follow(&self.root)? {
            return Ok(false);
        }
        let _lock = self.lock_exclusive()?;
        if !self.validate_tenant_store_directories(tenant_id)? {
            return Ok(false);
        }
        self.sweep_crash_orphans_locked(tenant_id)?;
        let Some(alias) = self.read_alias_locked(tenant_id, route_session_id)? else {
            return Ok(false);
        };
        if expected_canonical_session_id
            .is_some_and(|expected| alias.canonical_session_id != expected)
            || expected_binding_hash
                .is_some_and(|expected| alias.binding_hash.as_deref() != Some(expected))
        {
            return Ok(false);
        }
        if alias.pending_capture {
            let alias_path = self.alias_path(tenant_id, route_session_id);
            remove_regular_file_if_present(&alias_path)?;
            fsync_dir(alias_path.parent().unwrap_or(&self.root))?;
            return Ok(true);
        }
        let alias_path = self.alias_path(tenant_id, route_session_id);
        remove_regular_file_if_present(&alias_path)?;
        fsync_dir(alias_path.parent().unwrap_or(&self.root))?;
        if !self.bundle_is_referenced_locked(tenant_id, &alias.bundle_hash)? {
            let bundle_path = self.bundle_path(tenant_id, &alias.bundle_hash);
            remove_regular_file_if_present(&bundle_path)?;
            fsync_dir(bundle_path.parent().unwrap_or(&self.root))?;
        }
        Ok(true)
    }

    /// Remove a session alias without blocking an async runtime worker on the
    /// store lock or durable filesystem operations.
    pub async fn remove_session_async(
        &self,
        tenant_id: &str,
        route_session_id: &str,
    ) -> Result<bool, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("route session id", route_session_id)?;
        let store = self.clone();
        let tenant_id = tenant_id.to_string();
        let route_session_id = route_session_id.to_string();
        tokio::task::spawn_blocking(move || store.remove_session(&tenant_id, &route_session_id))
            .await
            .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))?
    }

    /// Remove an alias only while it still names the expected canonical child.
    /// This is the durable equivalent of binding-checked route removal and
    /// prevents an older teardown from deleting a newer session's bundle.
    pub async fn remove_session_if_canonical_async(
        &self,
        tenant_id: &str,
        route_session_id: &str,
        canonical_session_id: &str,
    ) -> Result<bool, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("route session id", route_session_id)?;
        validate_identifier("canonical session id", canonical_session_id)?;
        let store = self.clone();
        let tenant_id = tenant_id.to_string();
        let route_session_id = route_session_id.to_string();
        let canonical_session_id = canonical_session_id.to_string();
        tokio::task::spawn_blocking(move || {
            store.remove_session_if_canonical(
                &tenant_id,
                &route_session_id,
                Some(&canonical_session_id),
                None,
            )
        })
        .await
        .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))?
    }

    /// Remove an alias only while it still names the expected canonical child
    /// on the expected executor binding.
    pub async fn remove_session_if_binding_matches_async(
        &self,
        tenant_id: &str,
        route_session_id: &str,
        canonical_session_id: &str,
        executor_id: &str,
    ) -> Result<bool, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("route session id", route_session_id)?;
        validate_identifier("canonical session id", canonical_session_id)?;
        validate_identifier("executor id", executor_id)?;
        let store = self.clone();
        let tenant_id = tenant_id.to_string();
        let route_session_id = route_session_id.to_string();
        let canonical_session_id = canonical_session_id.to_string();
        let binding_hash = key_hash("executor", executor_id);
        tokio::task::spawn_blocking(move || {
            store.remove_session_if_canonical(
                &tenant_id,
                &route_session_id,
                Some(&canonical_session_id),
                Some(&binding_hash),
            )
        })
        .await
        .map_err(|error| InspectionCaptureError::BlockingTask(error.to_string()))?
    }

    fn persist_bundle(
        &self,
        bundle: &mut PersistedInspectionBundle,
        reservation_id: Option<&str>,
        binding_hash: Option<&str>,
    ) -> Result<(), InspectionCaptureError> {
        self.prepare_store_directories(&bundle.tenant_id)?;
        let _lock = self.lock_exclusive()?;
        if !self.validate_tenant_store_directories(&bundle.tenant_id)? {
            return Err(InspectionCaptureError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "durable inspection directories disappeared before publication",
            )));
        }
        self.sweep_crash_orphans_locked(&bundle.tenant_id)?;

        let mut publishable_routes = Vec::with_capacity(bundle.route_session_ids.len());
        for route_session_id in &bundle.route_session_ids {
            let alias = self.read_alias_locked(&bundle.tenant_id, route_session_id)?;
            let owned = match reservation_id {
                Some(expected_reservation_id) => alias.is_some_and(|alias| {
                    alias.canonical_session_id == bundle.canonical_session_id
                        && alias.reservation_id.as_deref() == Some(expected_reservation_id)
                }),
                None => alias.is_none_or(|alias| {
                    alias.canonical_session_id == bundle.canonical_session_id
                        && alias.reservation_id.is_none()
                        && alias.binding_hash.is_none()
                }),
            };
            if owned {
                publishable_routes.push(route_session_id.clone());
            }
        }
        bundle.route_session_ids = publishable_routes;
        if bundle.route_session_ids.first().map(String::as_str)
            != Some(bundle.canonical_session_id.as_str())
        {
            return Err(InspectionCaptureError::Invalid(format!(
                "canonical alias '{}' was superseded before publication",
                bundle.canonical_session_id
            )));
        }

        let bytes = serialize_bundle_bounded(bundle, self.limits.max_bundle_bytes)?;
        let bundle_hash = blake3::hash(&bytes).to_hex().to_string();

        let bundle_path = self.bundle_path(&bundle.tenant_id, &bundle_hash);
        write_new_durable_or_verify(&bundle_path, &bytes, self.limits.max_bundle_bytes)?;

        let mut replaced_hashes = HashSet::new();
        for route_session_id in &bundle.route_session_ids {
            if let Some(previous) = self.read_alias_locked(&bundle.tenant_id, route_session_id)? {
                if !previous.pending_capture && previous.bundle_hash != bundle_hash {
                    replaced_hashes.insert(previous.bundle_hash);
                }
            }
            let alias = PersistedInspectionAlias {
                version: STORE_VERSION,
                tenant_id: bundle.tenant_id.clone(),
                route_session_id: route_session_id.clone(),
                canonical_session_id: bundle.canonical_session_id.clone(),
                bundle_hash: bundle_hash.clone(),
                pending_capture: false,
                reservation_id: None,
                binding_hash: binding_hash.map(ToOwned::to_owned),
            };
            let alias_bytes = serde_json::to_vec(&alias)?;
            write_replace_durable(
                &self.alias_path(&bundle.tenant_id, route_session_id),
                &alias_bytes,
            )?;
        }

        for replaced_hash in replaced_hashes {
            self.remove_unreferenced_bundle_locked(&bundle.tenant_id, &replaced_hash)?;
        }
        Ok(())
    }

    fn reserve_capture_aliases_blocking(
        &self,
        tenant_id: &str,
        canonical_session_id: &str,
        route_session_ids: &[String],
        reservation_id: &str,
        binding_hash: Option<&str>,
        mode: AliasReservationMode,
    ) -> Result<Vec<String>, InspectionCaptureError> {
        validate_identifier("tenant id", tenant_id)?;
        validate_identifier("canonical session id", canonical_session_id)?;
        let route_session_ids = normalized_route_ids(canonical_session_id, route_session_ids)?;
        self.prepare_store_directories(tenant_id)?;
        let _lock = self.lock_exclusive()?;
        if !self.validate_tenant_store_directories(tenant_id)? {
            return Err(InspectionCaptureError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "durable inspection directories disappeared before reservation",
            )));
        }
        self.sweep_crash_orphans_locked(tenant_id)?;
        validate_reservation_id(reservation_id)?;
        if let Some(binding_hash) = binding_hash {
            validate_bundle_hash(binding_hash)?;
        }
        let mut reservations = Vec::with_capacity(route_session_ids.len());
        let mut reserved_route_session_ids = Vec::with_capacity(route_session_ids.len());
        let mut replaced_hashes = HashSet::new();
        for route_session_id in route_session_ids {
            let previous = self.read_alias_locked(tenant_id, &route_session_id)?;
            let previous_matches = previous.as_ref().is_none_or(|alias| match mode {
                AliasReservationMode::Rebind => true,
                AliasReservationMode::PreserveDifferentCanonical => {
                    alias.canonical_session_id == canonical_session_id
                }
                AliasReservationMode::PreserveDifferentBinding => {
                    alias.canonical_session_id == canonical_session_id
                        && alias.binding_hash.as_deref().is_none_or(|previous_binding_hash| {
                            Some(previous_binding_hash) == binding_hash
                        })
                }
            });
            if mode != AliasReservationMode::Rebind && !previous_matches {
                if route_session_id == canonical_session_id {
                    return Err(InspectionCaptureError::Invalid(format!(
                        "canonical alias '{canonical_session_id}' was rebound before capture"
                    )));
                }
                continue;
            }
            let preserve_complete = previous.as_ref().is_some_and(|alias| {
                !alias.pending_capture
                    && alias.canonical_session_id == canonical_session_id
                    && alias.binding_hash.as_deref() == binding_hash
            });
            if let Some(previous) = previous.as_ref().filter(|alias| !alias.pending_capture) {
                replaced_hashes.insert(previous.bundle_hash.clone());
            }
            let alias = PersistedInspectionAlias {
                version: STORE_VERSION,
                tenant_id: tenant_id.to_string(),
                route_session_id: route_session_id.clone(),
                canonical_session_id: canonical_session_id.to_string(),
                bundle_hash: previous
                    .filter(|_| preserve_complete)
                    .map(|alias| alias.bundle_hash)
                    .unwrap_or_default(),
                pending_capture: !preserve_complete,
                reservation_id: Some(reservation_id.to_string()),
                binding_hash: binding_hash.map(ToOwned::to_owned),
            };
            reservations.push((
                route_session_id.clone(),
                self.alias_path(tenant_id, &route_session_id),
                route_session_id == canonical_session_id,
                serde_json::to_vec(&alias)?,
            ));
            reserved_route_session_ids.push(route_session_id.clone());
        }
        // Parent aliases are the reusable keys and therefore carry stale-data
        // risk. Replace them before the launch-unique canonical child alias.
        reservations.sort_by_key(|(_, _, canonical, _)| *canonical);
        for (_, alias_path, _, bytes) in reservations {
            write_replace_durable(&alias_path, &bytes)?;
        }
        for replaced_hash in replaced_hashes {
            self.remove_unreferenced_bundle_locked(tenant_id, &replaced_hash)?;
        }
        Ok(reserved_route_session_ids)
    }

    fn prepare_store_directories(&self, tenant_id: &str) -> Result<(), InspectionCaptureError> {
        // Validate each ancestor before creating the next one. Creating the
        // deepest path first would follow a pre-seeded symlink before the
        // later permission/type checks had a chance to reject it.
        ensure_private_directory(&self.root)?;
        ensure_private_directory(&self.tenant_dir(tenant_id))?;
        ensure_private_directory(&self.tenant_alias_dir(tenant_id))?;
        ensure_private_directory(&self.tenant_bundle_dir(tenant_id))?;
        Ok(())
    }

    fn validate_tenant_store_directories(&self, tenant_id: &str) -> std::io::Result<bool> {
        let tenant_dir = self.tenant_dir(tenant_id);
        if !validate_existing_private_directory(&tenant_dir)? {
            return Ok(false);
        }
        for path in [
            self.tenant_alias_dir(tenant_id),
            self.tenant_bundle_dir(tenant_id),
        ] {
            if !validate_existing_private_directory(&path)? {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "durable inspection tenant directory '{}' is incomplete: '{}' is missing",
                        tenant_dir.display(),
                        path.display()
                    ),
                ));
            }
        }
        Ok(true)
    }

    fn load_locked(
        &self,
        tenant_id: &str,
        route_session_id: &str,
    ) -> Result<Option<LoadedSessionInspection>, InspectionCaptureError> {
        let Some(alias) = self.read_alias_locked(tenant_id, route_session_id)? else {
            return Ok(None);
        };
        if alias.pending_capture {
            return Err(InspectionCaptureError::Invalid(format!(
                "terminal inspection capture for session '{}' did not publish a complete bundle",
                route_session_id
            )));
        }
        validate_bundle_hash(&alias.bundle_hash)?;
        let path = self.bundle_path(tenant_id, &alias.bundle_hash);
        let bytes = read_regular_file_bounded(&path, self.limits.max_bundle_bytes)?;
        if blake3::hash(&bytes).to_hex().as_str() != alias.bundle_hash {
            return Err(InspectionCaptureError::Invalid(format!(
                "bundle digest mismatch for session '{}'",
                route_session_id
            )));
        }
        let bundle = deserialize_bundle_bounded(&bytes, self.limits)?;
        validate_loaded_bundle(&bundle, tenant_id, self.limits)?;
        if bundle.canonical_session_id != alias.canonical_session_id
            || !bundle.route_session_ids.iter().any(|id| id == route_session_id)
        {
            return Err(InspectionCaptureError::Invalid(format!(
                "alias does not match bundle for session '{}'",
                route_session_id
            )));
        }
        Ok(Some(LoadedSessionInspection {
            bundle,
            max_file_bytes: self.limits.max_file_bytes,
        }))
    }

    fn read_alias_locked(
        &self,
        tenant_id: &str,
        route_session_id: &str,
    ) -> Result<Option<PersistedInspectionAlias>, InspectionCaptureError> {
        let path = self.alias_path(tenant_id, route_session_id);
        let alias = match self.read_alias_file_locked(tenant_id, &path) {
            Ok(alias) => alias,
            Err(InspectionCaptureError::Io(error))
                if error.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if alias.route_session_id != route_session_id {
            return Err(InspectionCaptureError::Invalid(format!(
                "alias identity mismatch for session '{}'",
                route_session_id
            )));
        }
        Ok(Some(alias))
    }

    fn read_alias_file_locked(
        &self,
        tenant_id: &str,
        path: &Path,
    ) -> Result<PersistedInspectionAlias, InspectionCaptureError> {
        let bytes = read_regular_file_bounded(path, 16 * 1024)?;
        let alias: PersistedInspectionAlias = serde_json::from_slice(&bytes)?;
        if alias.version != STORE_VERSION
            || alias.tenant_id != tenant_id
            || self.alias_path(tenant_id, &alias.route_session_id) != path
        {
            return Err(InspectionCaptureError::Invalid(format!(
                "alias identity mismatch for durable file '{}'",
                path.display()
            )));
        }
        validate_identifier("route session id", &alias.route_session_id)?;
        validate_identifier("canonical session id", &alias.canonical_session_id)?;
        if let Some(reservation_id) = alias.reservation_id.as_deref() {
            validate_reservation_id(reservation_id)?;
        }
        if let Some(binding_hash) = alias.binding_hash.as_deref() {
            validate_bundle_hash(binding_hash)?;
        }
        if alias.pending_capture {
            if !alias.bundle_hash.is_empty() {
                return Err(InspectionCaptureError::Invalid(format!(
                    "pending alias has a bundle digest for session '{}'",
                    alias.route_session_id
                )));
            }
        } else {
            validate_bundle_hash(&alias.bundle_hash)?;
        }
        Ok(alias)
    }

    fn remove_unreferenced_bundle_locked(
        &self,
        tenant_id: &str,
        bundle_hash: &str,
    ) -> Result<(), InspectionCaptureError> {
        validate_bundle_hash(bundle_hash)?;
        if !self.bundle_is_referenced_locked(tenant_id, bundle_hash)? {
            let path = self.bundle_path(tenant_id, bundle_hash);
            remove_regular_file_if_present(&path)?;
            fsync_dir(path.parent().unwrap_or(&self.root))?;
        }
        Ok(())
    }

    fn bundle_is_referenced_locked(
        &self,
        tenant_id: &str,
        bundle_hash: &str,
    ) -> Result<bool, InspectionCaptureError> {
        for entry in fs::read_dir(self.tenant_alias_dir(tenant_id))? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(".tmp") {
                continue;
            }
            let alias = self.read_alias_file_locked(tenant_id, &entry.path())?;
            if !alias.pending_capture && alias.bundle_hash == bundle_hash {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Reconcile files left by a process crash before starting another
    /// publication or deletion. A failed process can leave at most one
    /// unpublished bundle/temporary file per in-flight capture; the next
    /// mutation removes it before creating more durable state.
    fn sweep_crash_orphans_locked(&self, tenant_id: &str) -> Result<(), InspectionCaptureError> {
        if !self.validate_tenant_store_directories(tenant_id)? {
            return Ok(());
        }
        let alias_dir = self.tenant_alias_dir(tenant_id);
        let bundle_dir = self.tenant_bundle_dir(tenant_id);

        let mut referenced_hashes = HashSet::new();
        let mut removed_alias_temp = false;
        for entry in fs::read_dir(&alias_dir)? {
            let entry = entry?;
            let path = entry.path();
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if file_name.starts_with(".tmp") {
                remove_regular_file_if_present(&path)?;
                removed_alias_temp = true;
                continue;
            }
            let alias = self.read_alias_file_locked(tenant_id, &path)?;
            if !alias.pending_capture {
                referenced_hashes.insert(alias.bundle_hash);
            }
        }
        if removed_alias_temp {
            fsync_dir(&alias_dir)?;
        }

        let mut removed_bundle = false;
        for entry in fs::read_dir(&bundle_dir)? {
            let entry = entry?;
            let path = entry.path();
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if file_name.starts_with(".tmp") {
                remove_regular_file_if_present(&path)?;
                removed_bundle = true;
                continue;
            }
            let Some(bundle_hash) = file_name.strip_suffix(".json") else {
                return Err(InspectionCaptureError::Invalid(format!(
                    "unexpected durable bundle file '{}'",
                    path.display()
                )));
            };
            validate_bundle_hash(bundle_hash)?;
            if !referenced_hashes.contains(bundle_hash) {
                remove_regular_file_if_present(&path)?;
                removed_bundle = true;
            }
        }
        if removed_bundle {
            fsync_dir(&bundle_dir)?;
        }
        Ok(())
    }

    fn tenant_dir(&self, tenant_id: &str) -> PathBuf {
        self.root.join(key_hash("tenant", tenant_id))
    }

    fn tenant_alias_dir(&self, tenant_id: &str) -> PathBuf {
        self.tenant_dir(tenant_id).join("aliases")
    }

    fn tenant_bundle_dir(&self, tenant_id: &str) -> PathBuf {
        self.tenant_dir(tenant_id).join("bundles")
    }

    fn alias_path(&self, tenant_id: &str, route_session_id: &str) -> PathBuf {
        self.tenant_alias_dir(tenant_id)
            .join(format!("{}.json", key_hash("session", route_session_id)))
    }

    fn bundle_path(&self, tenant_id: &str, bundle_hash: &str) -> PathBuf {
        self.tenant_bundle_dir(tenant_id).join(format!("{bundle_hash}.json"))
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join("store.lock")
    }

    fn lock_shared(&self) -> Result<File, InspectionCaptureError> {
        let file = self.open_lock_file()?;
        FileExt::lock_shared(&file)?;
        Ok(file)
    }

    fn lock_exclusive(&self) -> Result<File, InspectionCaptureError> {
        let file = self.open_lock_file()?;
        FileExt::lock_exclusive(&file)?;
        Ok(file)
    }

    fn open_lock_file(&self) -> Result<File, InspectionCaptureError> {
        ensure_private_directory(&self.root)?;
        let file = open_lock_file_no_follow(&self.lock_path())?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || file_has_multiple_links(&file) {
            return Err(InspectionCaptureError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "durable inspection lock is not a private regular file",
            )));
        }
        restrict_file(&file)?;
        Ok(file)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedInspectionBundle {
    version: u32,
    tenant_id: String,
    canonical_session_id: String,
    route_session_ids: Vec<String>,
    diff: BoundedSessionDiffPayload,
    files: Vec<PersistedInspectionFile>,
}

#[derive(Debug, Clone)]
struct BoundedSessionDiffPayload(SessionDiffPayload);

impl std::ops::Deref for BoundedSessionDiffPayload {
    type Target = SessionDiffPayload;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Serialize for BoundedSessionDiffPayload {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BoundedSessionDiffPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct TypedSessionDiffPayload {
            session_id: String,
            from_snapshot_id: String,
            to_snapshot_id: String,
            diff: String,
            stat: String,
            files_changed: u32,
            lines_added: u32,
            lines_removed: u32,
            #[serde(default)]
            files: Vec<SnapshotDiffFileStat>,
        }

        let typed = TypedSessionDiffPayload::deserialize(deserializer)?;
        let mut files = Vec::with_capacity(typed.files.len());
        for stat in typed.files {
            validate_file_stat(&stat).map_err(serde::de::Error::custom)?;
            files.push(serde_json::to_value(stat).map_err(serde::de::Error::custom)?);
        }
        Ok(Self(SessionDiffPayload {
            session_id: typed.session_id,
            from_snapshot_id: typed.from_snapshot_id,
            to_snapshot_id: typed.to_snapshot_id,
            diff: typed.diff,
            stat: typed.stat,
            files_changed: typed.files_changed,
            lines_added: typed.lines_added,
            lines_removed: typed.lines_removed,
            files,
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedInspectionFile {
    stat: SnapshotDiffFileStat,
    diff: String,
    content: Option<Arc<PersistedInspectionContent>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedInspectionContent {
    session_id: String,
    path: String,
    snapshot_id: String,
    content_type: String,
    size_bytes: u64,
    bytes_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedInspectionAlias {
    version: u32,
    tenant_id: String,
    route_session_id: String,
    canonical_session_id: String,
    bundle_hash: String,
    #[serde(default)]
    pending_capture: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reservation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding_hash: Option<String>,
}

#[derive(Deserialize)]
struct PersistedInspectionBundlePreflight<'a> {
    #[serde(borrow)]
    route_session_ids: &'a RawValue,
    #[serde(borrow)]
    diff: &'a RawValue,
    #[serde(borrow)]
    files: &'a RawValue,
}

#[derive(Deserialize)]
struct SessionDiffPreflight<'a> {
    #[serde(borrow)]
    files: &'a RawValue,
}

struct BoundedArraySeed {
    description: &'static str,
    maximum: usize,
}

impl<'de> DeserializeSeed<'de> for BoundedArraySeed {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_seq(BoundedArrayVisitor {
            description: self.description,
            maximum: self.maximum,
        })
    }
}

struct BoundedArrayVisitor {
    description: &'static str,
    maximum: usize,
}

impl<'de> Visitor<'de> for BoundedArrayVisitor {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "an array containing at most {} items",
            self.maximum
        )
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut count = 0usize;
        while sequence.next_element::<IgnoredAny>()?.is_some() {
            count = count
                .checked_add(1)
                .ok_or_else(|| serde::de::Error::custom("stored array length overflow"))?;
            if count > self.maximum {
                return Err(serde::de::Error::custom(format_args!(
                    "{} exceeds {} items",
                    self.description, self.maximum
                )));
            }
        }
        Ok(())
    }
}

fn deserialize_bundle_bounded(
    bytes: &[u8],
    limits: InspectionCaptureLimits,
) -> Result<PersistedInspectionBundle, InspectionCaptureError> {
    // Borrow the three arrays as raw JSON and count them with `IgnoredAny`
    // before serde constructs any attacker-sized Vec. The bundle digest proves
    // accidental integrity, but a same-account process can rewrite both bundle
    // and alias, so load-time resource bounds remain mandatory.
    let preflight: PersistedInspectionBundlePreflight<'_> = serde_json::from_slice(bytes)?;
    preflight_json_array(
        preflight.route_session_ids,
        "stored route alias count",
        MAX_ROUTE_ALIASES,
    )?;
    let maximum_files = limits.max_files.min(ABSOLUTE_MAX_FILES);
    preflight_json_array(preflight.files, "stored file record count", maximum_files)?;
    let diff: SessionDiffPreflight<'_> = serde_json::from_str(preflight.diff.get())?;
    preflight_json_array(diff.files, "stored changed-file count", maximum_files)?;
    Ok(serde_json::from_slice(bytes)?)
}

fn preflight_json_array(
    raw: &RawValue,
    description: &'static str,
    maximum: usize,
) -> Result<(), InspectionCaptureError> {
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    BoundedArraySeed {
        description,
        maximum,
    }
    .deserialize(&mut deserializer)
    .map_err(|error| {
        InspectionCaptureError::Invalid(format!("malformed or oversized {description}: {error}"))
    })?;
    deserializer.end().map_err(|error| {
        InspectionCaptureError::Invalid(format!("malformed {description}: {error}"))
    })
}

fn normalized_route_ids(
    canonical_session_id: &str,
    route_session_ids: &[String],
) -> Result<Vec<String>, InspectionCaptureError> {
    enforce_limit(
        "route alias input count",
        route_session_ids.len(),
        MAX_ROUTE_ALIASES,
    )?;
    let mut normalized = Vec::with_capacity(route_session_ids.len().saturating_add(1));
    let mut seen = HashSet::with_capacity(route_session_ids.len().saturating_add(1));
    normalized.push(canonical_session_id.to_string());
    seen.insert(canonical_session_id);
    for route_session_id in route_session_ids {
        validate_identifier("route session id", route_session_id)?;
        if seen.insert(route_session_id) {
            normalized.push(route_session_id.clone());
        }
    }
    enforce_limit("route alias count", normalized.len(), MAX_ROUTE_ALIASES)?;
    Ok(normalized)
}

fn validate_diff_identity_and_limits(
    diff: &SessionDiffPayload,
    canonical_session_id: &str,
    limits: InspectionCaptureLimits,
) -> Result<(), InspectionCaptureError> {
    validate_identifier("session diff session id", &diff.session_id)?;
    validate_identifier("from snapshot id", &diff.from_snapshot_id)?;
    validate_identifier("to snapshot id", &diff.to_snapshot_id)?;
    if diff.session_id != canonical_session_id {
        return Err(InspectionCaptureError::Invalid(format!(
            "session diff belongs to '{}' instead of '{}'",
            diff.session_id.escape_default(),
            canonical_session_id.escape_default()
        )));
    }
    enforce_limit(
        "changed file count",
        diff.files.len(),
        limits.max_files.min(ABSOLUTE_MAX_FILES),
    )?;
    let files_changed = usize::try_from(diff.files_changed).map_err(|_| {
        InspectionCaptureError::TooLarge("changed-file count does not fit this platform".into())
    })?;
    if files_changed != diff.files.len() {
        return Err(InspectionCaptureError::Invalid(format!(
            "session changed-file count {} disagrees with {} file records",
            diff.files_changed,
            diff.files.len()
        )));
    }
    enforce_limit(
        "session diff",
        diff.diff.len(),
        limits.max_session_diff_bytes,
    )?;
    enforce_limit("session diff stat", diff.stat.len(), limits.max_stat_bytes)?;
    Ok(())
}

fn deserialize_file_stat(
    value: &serde_json::Value,
    description: &str,
) -> Result<SnapshotDiffFileStat, InspectionCaptureError> {
    struct CountingWriter {
        length: usize,
    }

    impl Write for CountingWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.length = self
                .length
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("file-stat size overflow"))?;
            if self.length > MAX_FILE_STAT_BYTES {
                return Err(std::io::Error::other("file stat exceeds configured limit"));
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut counter = CountingWriter { length: 0 };
    if serde_json::to_writer(&mut counter, value).is_err() {
        return Err(InspectionCaptureError::TooLarge(format!(
            "{description} exceeds {MAX_FILE_STAT_BYTES} bytes"
        )));
    }
    SnapshotDiffFileStat::deserialize(value).map_err(|error| {
        InspectionCaptureError::Invalid(format!("malformed {description}: {error}"))
    })
}

fn validate_file_stat(stat: &SnapshotDiffFileStat) -> Result<(), InspectionCaptureError> {
    validate_relative_path("changed path", &stat.path)?;
    if let Some(old_path) = stat.old_path.as_deref() {
        validate_relative_path("old changed path", old_path)?;
    }
    if stat.status.len() > 32
        || !matches!(
            stat.status.as_str(),
            "added" | "modified" | "deleted" | "renamed" | "typeChanged"
        )
    {
        return Err(InspectionCaptureError::Invalid(format!(
            "unsupported file status '{}' for '{}'",
            stat.status.escape_default(),
            stat.path.escape_default()
        )));
    }
    if (stat.status == "renamed") != stat.old_path.is_some() {
        return Err(InspectionCaptureError::Invalid(format!(
            "file '{}' has an old path inconsistent with status '{}'",
            stat.path.escape_default(),
            stat.status.escape_default()
        )));
    }
    if stat.binary && (stat.lines_added != 0 || stat.lines_removed != 0) {
        return Err(InspectionCaptureError::Invalid(format!(
            "binary file '{}' reported text line counts",
            stat.path
        )));
    }
    Ok(())
}

fn validate_file_content(
    payload: SessionFilePayload,
    canonical_session_id: &str,
    expected_path: &str,
    expected_snapshot_id: &str,
    max_file_bytes: usize,
) -> Result<PersistedInspectionContent, InspectionCaptureError> {
    if payload.session_id != canonical_session_id
        || payload.path != expected_path
        || payload.snapshot_id != expected_snapshot_id
    {
        return Err(InspectionCaptureError::Invalid(format!(
            "file content identity mismatch for '{}'",
            expected_path
        )));
    }
    enforce_limit(
        "content type",
        payload.content_type.len(),
        MAX_CONTENT_TYPE_BYTES,
    )?;
    HeaderValue::from_str(&payload.content_type).map_err(|e| {
        InspectionCaptureError::Invalid(format!(
            "invalid content type for '{}': {e}",
            expected_path
        ))
    })?;
    let declared_size = usize::try_from(payload.size_bytes).map_err(|_| {
        InspectionCaptureError::TooLarge(format!(
            "declared content size for '{}' does not fit this platform",
            expected_path.escape_default()
        ))
    })?;
    enforce_limit(
        "declared individual file content",
        declared_size,
        max_file_bytes,
    )?;
    enforce_limit(
        "base64-encoded individual file content",
        payload.bytes_b64.len(),
        max_base64_len(declared_size)?,
    )?;
    let bytes = B64.decode(&payload.bytes_b64).map_err(|e| {
        InspectionCaptureError::Invalid(format!(
            "invalid base64 content for '{}': {e}",
            expected_path
        ))
    })?;
    enforce_limit("individual file content", bytes.len(), max_file_bytes)?;
    if declared_size != bytes.len() {
        return Err(InspectionCaptureError::Invalid(format!(
            "file '{}' declared {} bytes but supplied {}",
            expected_path,
            payload.size_bytes,
            bytes.len()
        )));
    }
    Ok(PersistedInspectionContent {
        session_id: payload.session_id,
        path: payload.path,
        snapshot_id: payload.snapshot_id,
        content_type: payload.content_type,
        size_bytes: payload.size_bytes,
        bytes_b64: B64.encode(bytes),
    })
}

fn decode_content(
    content: &PersistedInspectionContent,
    max_file_bytes: usize,
) -> Result<LoadedInspectionContent, InspectionCaptureError> {
    let declared_size = usize::try_from(content.size_bytes).map_err(|_| {
        InspectionCaptureError::TooLarge(format!(
            "stored content size for '{}' does not fit this platform",
            content.path
        ))
    })?;
    enforce_limit(
        "stored individual file content",
        declared_size,
        max_file_bytes,
    )?;
    enforce_limit(
        "stored base64-encoded individual file content",
        content.bytes_b64.len(),
        max_base64_len(declared_size)?,
    )?;
    let bytes = B64.decode(&content.bytes_b64).map_err(|e| {
        InspectionCaptureError::Invalid(format!(
            "stored content for '{}' is not base64: {e}",
            content.path
        ))
    })?;
    if bytes.len() != declared_size {
        return Err(InspectionCaptureError::Invalid(format!(
            "stored content size mismatch for '{}'",
            content.path
        )));
    }
    Ok(LoadedInspectionContent {
        path: content.path.clone(),
        snapshot_id: content.snapshot_id.clone(),
        content_type: content.content_type.clone(),
        size_bytes: content.size_bytes,
        bytes,
    })
}

fn validate_loaded_bundle(
    bundle: &PersistedInspectionBundle,
    tenant_id: &str,
    limits: InspectionCaptureLimits,
) -> Result<(), InspectionCaptureError> {
    if bundle.version != STORE_VERSION || bundle.tenant_id != tenant_id {
        return Err(InspectionCaptureError::Invalid(
            "stored bundle version or tenant mismatch".into(),
        ));
    }
    validate_identifier("canonical session id", &bundle.canonical_session_id)?;
    let expected_routes =
        normalized_route_ids(&bundle.canonical_session_id, &bundle.route_session_ids)?;
    if expected_routes != bundle.route_session_ids {
        return Err(InspectionCaptureError::Invalid(
            "stored route aliases are not canonical and unique".into(),
        ));
    }
    validate_diff_identity_and_limits(&bundle.diff, &bundle.canonical_session_id, limits)?;
    let files_changed = usize::try_from(bundle.diff.files_changed).map_err(|_| {
        InspectionCaptureError::TooLarge(
            "stored changed-file count does not fit this platform".into(),
        )
    })?;
    if bundle.diff.files.len() != bundle.files.len() || files_changed != bundle.files.len() {
        return Err(InspectionCaptureError::Invalid(
            "stored diff and file records disagree".into(),
        ));
    }
    validate_file_stat_totals(
        &bundle.diff,
        bundle.files.len(),
        bundle.files.iter().map(|file| &file.stat),
    )?;

    let mut aggregate_file_bytes = 0usize;
    let mut aggregate_diff_bytes = 0usize;
    let mut seen_paths = HashSet::with_capacity(bundle.files.len().saturating_mul(2));
    for (raw_stat, file) in bundle.diff.files.iter().zip(&bundle.files) {
        let expected = deserialize_file_stat(raw_stat, "stored file stat")?;
        if expected != file.stat {
            return Err(InspectionCaptureError::Invalid(format!(
                "stored file stat mismatch for '{}'",
                file.stat.path
            )));
        }
        validate_file_stat(&file.stat)?;
        reserve_file_path_identities(&mut seen_paths, &file.stat)?;
        enforce_limit(
            "stored per-file diff",
            file.diff.len(),
            limits.max_file_diff_bytes,
        )?;
        aggregate_diff_bytes =
            aggregate_diff_bytes.checked_add(file.diff.len()).ok_or_else(|| {
                InspectionCaptureError::TooLarge("stored file diff byte count overflow".into())
            })?;
        enforce_limit(
            "stored aggregate per-file diffs",
            aggregate_diff_bytes,
            limits.max_aggregate_file_diff_bytes,
        )?;
        match (&file.stat.status[..], file.content.as_ref()) {
            ("deleted", None) => {}
            ("deleted", Some(_)) => {
                return Err(InspectionCaptureError::Invalid(format!(
                    "deleted file '{}' retained content",
                    file.stat.path
                )));
            }
            (_, Some(content)) => {
                if content.session_id != bundle.canonical_session_id
                    || content.path != file.stat.path
                    || content.snapshot_id != bundle.diff.to_snapshot_id
                {
                    return Err(InspectionCaptureError::Invalid(format!(
                        "stored content identity mismatch for '{}'",
                        file.stat.path
                    )));
                }
                enforce_limit(
                    "stored content type",
                    content.content_type.len(),
                    MAX_CONTENT_TYPE_BYTES,
                )?;
                HeaderValue::from_str(&content.content_type).map_err(|e| {
                    InspectionCaptureError::Invalid(format!(
                        "invalid stored content type for '{}': {e}",
                        file.stat.path
                    ))
                })?;
                let decoded = decode_content(content, limits.max_file_bytes)?;
                aggregate_file_bytes =
                    aggregate_file_bytes.checked_add(decoded.bytes.len()).ok_or_else(|| {
                        InspectionCaptureError::TooLarge(
                            "stored file content byte count overflow".into(),
                        )
                    })?;
                enforce_limit(
                    "stored aggregate file content",
                    aggregate_file_bytes,
                    limits.max_aggregate_file_bytes,
                )?;
            }
            (_, None) => {
                return Err(InspectionCaptureError::Invalid(format!(
                    "non-deleted file '{}' has no stored content",
                    file.stat.path
                )));
            }
        }
    }
    Ok(())
}

fn validate_file_stat_totals<'a>(
    diff: &SessionDiffPayload,
    file_count: usize,
    stats: impl IntoIterator<Item = &'a SnapshotDiffFileStat>,
) -> Result<(), InspectionCaptureError> {
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;
    for stat in stats {
        lines_added = lines_added.checked_add(stat.lines_added).ok_or_else(|| {
            InspectionCaptureError::Invalid("file lines-added total overflow".into())
        })?;
        lines_removed = lines_removed.checked_add(stat.lines_removed).ok_or_else(|| {
            InspectionCaptureError::Invalid("file lines-removed total overflow".into())
        })?;
    }
    let files_changed = usize::try_from(diff.files_changed).map_err(|_| {
        InspectionCaptureError::TooLarge("changed-file count does not fit this platform".into())
    })?;
    let expected_lines_added = usize::try_from(diff.lines_added).map_err(|_| {
        InspectionCaptureError::TooLarge("lines-added count does not fit this platform".into())
    })?;
    let expected_lines_removed = usize::try_from(diff.lines_removed).map_err(|_| {
        InspectionCaptureError::TooLarge("lines-removed count does not fit this platform".into())
    })?;
    if files_changed != file_count
        || expected_lines_added != lines_added
        || expected_lines_removed != lines_removed
    {
        return Err(InspectionCaptureError::Invalid(format!(
            "session totals files/added/removed={}/{}/{} disagree with file stats {}/{}/{}",
            diff.files_changed,
            diff.lines_added,
            diff.lines_removed,
            file_count,
            lines_added,
            lines_removed
        )));
    }
    Ok(())
}

fn reserve_file_path_identities(
    seen_paths: &mut HashSet<String>,
    stat: &SnapshotDiffFileStat,
) -> Result<(), InspectionCaptureError> {
    for path in std::iter::once(stat.path.as_str()).chain(stat.old_path.as_deref()) {
        if !seen_paths.insert(path.to_string()) {
            return Err(InspectionCaptureError::Invalid(format!(
                "duplicate or ambiguous changed path '{}'",
                path
            )));
        }
    }
    Ok(())
}

fn max_base64_len(decoded_bytes: usize) -> Result<usize, InspectionCaptureError> {
    decoded_bytes
        .checked_add(2)
        .and_then(|value| value.checked_div(3))
        .and_then(|value| value.checked_mul(4))
        .ok_or_else(|| InspectionCaptureError::TooLarge("base64 size limit overflow".into()))
}

pub(crate) fn validate_identifier(kind: &str, value: &str) -> Result<(), InspectionCaptureError> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(InspectionCaptureError::Invalid(format!(
            "{kind} is empty or malformed"
        )));
    }
    Ok(())
}

fn validate_relative_path(kind: &str, value: &str) -> Result<(), InspectionCaptureError> {
    if value.is_empty()
        || value.len() > MAX_PATH_BYTES
        || value.contains('\\')
        || value.starts_with('/')
        || value.chars().any(char::is_control)
        || value
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
        || Path::new(value)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(InspectionCaptureError::Invalid(format!(
            "{kind} '{}' is not a safe relative path",
            value.escape_default()
        )));
    }
    Ok(())
}

fn validate_bundle_hash(value: &str) -> Result<(), InspectionCaptureError> {
    if value.len() != 64
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(InspectionCaptureError::Invalid(
            "stored bundle digest is malformed".into(),
        ));
    }
    Ok(())
}

fn validate_reservation_id(value: &str) -> Result<(), InspectionCaptureError> {
    if value.len() != 32
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(InspectionCaptureError::Invalid(
            "stored capture reservation id is malformed".into(),
        ));
    }
    Ok(())
}

fn enforce_limit(kind: &str, actual: usize, maximum: usize) -> Result<(), InspectionCaptureError> {
    if actual > maximum {
        return Err(InspectionCaptureError::TooLarge(format!(
            "{kind} is {actual} bytes/items; maximum is {maximum}"
        )));
    }
    Ok(())
}

fn serialize_bundle_bounded(
    bundle: &PersistedInspectionBundle,
    maximum: usize,
) -> Result<Vec<u8>, InspectionCaptureError> {
    struct BoundedWriter {
        bytes: Vec<u8>,
        maximum: usize,
        overflowed: bool,
    }

    impl Write for BoundedWriter {
        fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
            let next_len = self.bytes.len().checked_add(input.len()).ok_or_else(|| {
                self.overflowed = true;
                std::io::Error::other("serialized bundle size overflow")
            })?;
            if next_len > self.maximum {
                self.overflowed = true;
                return Err(std::io::Error::other(
                    "serialized bundle exceeds configured limit",
                ));
            }
            self.bytes.try_reserve_exact(input.len()).map_err(|error| {
                std::io::Error::other(format!("reserve serialized bundle buffer: {error}"))
            })?;
            self.bytes.extend_from_slice(input);
            Ok(input.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut writer = BoundedWriter {
        bytes: Vec::new(),
        maximum,
        overflowed: false,
    };
    if let Err(error) = serde_json::to_writer(&mut writer, bundle) {
        if writer.overflowed {
            return Err(InspectionCaptureError::TooLarge(format!(
                "serialized bundle exceeds {maximum} bytes"
            )));
        }
        return Err(error.into());
    }
    Ok(writer.bytes)
}

fn snapshot_reference(id: &str) -> SnapshotReference {
    SnapshotReference {
        kind: "snapshot".to_string(),
        id: id.to_string(),
        content_id: id.to_string(),
    }
}

fn key_hash(kind: &str, value: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(kind.as_bytes());
    hasher.update(&[0]);
    hasher.update(value.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn path_exists_no_follow(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn read_regular_file_bounded(path: &Path, maximum: usize) -> std::io::Result<Vec<u8>> {
    let file = open_readonly_no_follow(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || file_has_multiple_links(&file)
        || !metadata_has_private_mode(&metadata)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} is not a private single-link regular file",
                path.display()
            ),
        ));
    }
    let maximum_u64 = u64::try_from(maximum).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "configured file-size limit does not fit u64",
        )
    })?;
    if metadata.len() > maximum_u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} exceeds {maximum} bytes", path.display()),
        ));
    }
    let capacity = usize::try_from(metadata.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is too large for this platform", path.display()),
        )
    })?;
    let mut bytes = Vec::with_capacity(capacity);
    file.take(maximum_u64.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} grew beyond {maximum} bytes while reading",
                path.display()
            ),
        ));
    }
    Ok(bytes)
}

fn open_readonly_no_follow(path: &Path) -> std::io::Result<File> {
    reject_existing_symlink(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn open_lock_file_no_follow(path: &Path) -> std::io::Result<File> {
    reject_existing_symlink(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn reject_existing_symlink(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to follow symbolic link {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn file_has_multiple_links(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match file.metadata() {
        Ok(metadata) => metadata.nlink() != 1,
        // A file we cannot stat cannot be shown to have exactly one link.
        Err(_) => true,
    }
}

/// Windows link count, read from the open handle.
///
/// `std::os::windows::fs::MetadataExt::number_of_links` is the obvious call and
/// is NOT usable: it sits behind the unstable `windows_by_handle` feature
/// (rust-lang/rust#63010), so it does not compile on a stable toolchain and made
/// the whole workspace fail to build on Windows. `GetFileInformationByHandle` is
/// the stable equivalent and is in fact the better primitive here -- it answers
/// for the handle we already hold and just validated, rather than re-resolving
/// the path, so it cannot be raced between the check and the use.
///
/// Note the count is exact on NTFS/ReFS but may read 1 regardless on some SMB
/// and FAT volumes; on those this check is best-effort, which is why it is one
/// of several conditions rather than the only one.
#[cfg(windows)]
fn file_has_multiple_links(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is owned by `file` and stays open for this call, and
    // `information` is a correctly sized, writable, properly aligned output
    // buffer that the API only writes on success.
    let queried = unsafe { GetFileInformationByHandle(handle, &mut information) };
    if queried == 0 {
        // Fail closed: an unanswerable link count is not evidence of one link.
        return true;
    }
    information.nNumberOfLinks != 1
}

#[cfg(not(any(unix, windows)))]
fn file_has_multiple_links(_file: &File) -> bool {
    // Platforms without a link-count API cannot establish the single-link
    // invariant, so fail closed instead of trusting an aliased file.
    true
}

#[cfg(unix)]
fn metadata_has_private_mode(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn metadata_has_private_mode(_metadata: &fs::Metadata) -> bool {
    true
}

fn write_new_durable_or_verify(path: &Path, bytes: &[u8], maximum: usize) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    restrict_file(temp.as_file())?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => fsync_dir(parent),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_regular_file_bounded(path, maximum)?;
            if existing == bytes {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("content-addressed bundle collision at {}", path.display()),
                ))
            }
        }
        Err(error) => Err(error.error),
    }
}

fn write_replace_durable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    restrict_file(temp.as_file())?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    fsync_dir(parent)
}

fn remove_regular_file_if_present(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => fs::remove_file(path),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("refusing to remove non-regular file {}", path.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn restrict_file(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_file(_file: &File) -> std::io::Result<()> {
    Ok(())
}

fn validate_existing_private_directory(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not a directory", path.display()),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }

    #[cfg(unix)]
    {
        let directory = open_directory_no_follow(path)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || !metadata_has_private_mode(&metadata) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not a private directory", path.display()),
            ));
        }
    }
    Ok(true)
}

fn ensure_private_directory(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => return restrict_directory(path),
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not a directory", path.display()),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    // `create_dir_all` would follow a symlink in a missing path's ancestors and
    // gives us no way to fsync every newly created directory entry. Discover
    // the nearest existing real directory, then create and sync each component.
    let mut missing = vec![path.to_path_buf()];
    let mut ancestor = path.parent();
    while let Some(candidate) = ancestor {
        match fs::symlink_metadata(candidate) {
            Ok(metadata) if metadata.file_type().is_dir() => break,
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{} is not a directory", candidate.display()),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(candidate.to_path_buf());
                ancestor = candidate.parent();
            }
            Err(error) => return Err(error),
        }
    }

    for directory in missing.iter().rev() {
        // `mut` is needed only by the unix arm below, which sets the mode. On
        // other targets nothing mutates it, so the binding would warn -- and
        // `prek` runs clippy with `-D warnings`.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(directory)?.file_type().is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("{} is not a directory", directory.display()),
                    ));
                }
            }
            Err(error) => return Err(error),
        }
        restrict_directory(directory)?;
        fsync_dir(directory)?;
        if let Some(parent) = directory.parent() {
            fsync_dir(parent)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_directory(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = open_directory_no_follow(path)?;
    if !directory.metadata()?.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a directory", path.display()),
        ));
    }
    directory.set_permissions(fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_directory(path: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_dir() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a directory", path.display()),
        ))
    }
}

#[cfg(unix)]
fn open_directory_no_follow(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)
}

fn fsync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        open_directory_no_follow(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{File, metadata};
    use std::io::Write as _;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use ah_executor_control_proto::{
        PullRpcError, PullRpcRequest, PullRpcResponse, SessionDiffPathPayload,
    };
    use async_trait::async_trait;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-durable-session-inspection-{name}-{}.log",
                Uuid::new_v4()
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(&path).expect("create unique private inspection test log");
            writeln!(file, "test={name}").expect("initialize inspection test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write inspection test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = metadata(&self.path).map(|value| value.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
            }
        }
    }

    #[derive(Clone)]
    struct FixtureClient {
        diff: SessionDiffPayload,
        content: SessionFilePayload,
    }

    #[async_trait]
    impl ExecutorPullClient for FixtureClient {
        async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
            match request {
                PullRpcRequest::GetSessionDiff { .. } => {
                    Ok(PullRpcResponse::SessionDiff(self.diff.clone()))
                }
                PullRpcRequest::GetSessionDiffPath { session_id, path } => {
                    Ok(PullRpcResponse::SessionDiffPath(SessionDiffPathPayload {
                        session_id,
                        path,
                        diff: fixture_file_diff(),
                    }))
                }
                PullRpcRequest::ReadSessionFile { .. } => {
                    Ok(PullRpcResponse::SessionFile(self.content.clone()))
                }
                _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                    "fixture supports session inspection only",
                ))),
            }
        }
    }

    struct DiffOnlyClient {
        diff: SessionDiffPayload,
    }

    #[async_trait]
    impl ExecutorPullClient for DiffOnlyClient {
        async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
            match request {
                PullRpcRequest::GetSessionDiff { .. } => {
                    Ok(PullRpcResponse::SessionDiff(self.diff.clone()))
                }
                request => panic!(
                    "terminal diff metadata must be validated before follow-up RPC '{}': {request:?}",
                    request.method_name()
                ),
            }
        }
    }

    struct BlockedContentClient {
        inner: FixtureClient,
        reached_content: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release_content: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl ExecutorPullClient for BlockedContentClient {
        async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
            if matches!(request, PullRpcRequest::ReadSessionFile { .. }) {
                let sender = self.reached_content.lock().expect("content barrier mutex").take();
                if let Some(sender) = sender {
                    let _ = sender.send(());
                }
                self.release_content.notified().await;
            }
            self.inner.call(request).await
        }
    }

    fn fixture_file_diff() -> String {
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+hello\n"
            .to_string()
    }

    fn fixture_client(session_id: &str) -> FixtureClient {
        let diff = fixture_file_diff();
        FixtureClient {
            diff: SessionDiffPayload {
                session_id: session_id.to_string(),
                from_snapshot_id: "snap-before".to_string(),
                to_snapshot_id: "snap-after".to_string(),
                diff: diff.clone(),
                stat: " src/lib.rs | 2 +-".to_string(),
                files_changed: 1,
                lines_added: 1,
                lines_removed: 1,
                files: vec![json!({
                    "path": "src/lib.rs",
                    "status": "modified",
                    "linesAdded": 1,
                    "linesRemoved": 1,
                    "binary": false
                })],
            },
            content: SessionFilePayload {
                session_id: session_id.to_string(),
                path: "src/lib.rs".to_string(),
                snapshot_id: "snap-after".to_string(),
                content_type: "text/plain; charset=utf-8".to_string(),
                size_bytes: 6,
                bytes_b64: B64.encode(b"hello\n"),
            },
        }
    }

    fn assert_capture_is_unpublished(
        store: &DurableSessionInspectionStore,
        tenant_id: &str,
        session_id: &str,
        context: &str,
    ) {
        let error = store.load(tenant_id, session_id).expect_err(context);
        assert!(
            error.to_string().contains("did not publish a complete bundle"),
            "failed capture must remain unreadable behind its reservation: {error}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_reopens_aliases_and_enforces_tenant_scope() {
        let mut log = TestLog::new("restart-alias-tenant");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-terminal-child";
        let parent = "review-parent-recording";
        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[parent.to_string()],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("capture valid executor inspection");
        log.record("captured canonical child and parent alias");

        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[parent.to_string()],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("idempotently republish an existing content-addressed bundle");
        log.record("idempotent bundle publication reused the durable payload");

        let reopened = DurableSessionInspectionStore::new(temp.path());
        let parent_snapshot = reopened
            .load("tenant-a", parent)
            .expect("load parent alias")
            .expect("parent alias persisted");
        assert_eq!(parent_snapshot.canonical_session_id(), canonical);
        assert_eq!(parent_snapshot.diff().diff, fixture_file_diff());
        assert_eq!(
            parent_snapshot
                .file("src/lib.rs")
                .expect("captured file")
                .content()
                .expect("decode captured file")
                .expect("non-deleted content")
                .bytes,
            b"hello\n"
        );
        assert!(
            reopened
                .load("tenant-b", parent)
                .expect("cross-tenant lookup is a clean miss")
                .is_none(),
            "a tenant must not resolve another tenant's hashed alias"
        );
        let first_alias = reopened
            .read_alias_locked("tenant-a", canonical)
            .expect("read first canonical alias")
            .expect("first canonical alias exists");
        let first_bundle_path = reopened.bundle_path("tenant-a", &first_alias.bundle_hash);

        assert!(reopened.remove_session("tenant-a", parent).expect("remove parent alias"));
        assert!(
            reopened
                .load("tenant-a", canonical)
                .expect("canonical lookup after parent removal")
                .is_some(),
            "removing a parent alias must retain the canonical child bundle"
        );
        assert!(reopened.remove_session("tenant-a", canonical).expect("remove canonical alias"));
        assert!(
            reopened
                .load("tenant-a", canonical)
                .expect("lookup after final alias removal")
                .is_none(),
            "the final alias removal must reclaim the bundle"
        );
        assert!(
            !first_bundle_path.exists(),
            "final alias removal must unlink bundle bytes"
        );

        let reverse_canonical = "vm-session-reverse-removal-child";
        let reverse_parent = "review-reverse-removal-parent";
        reopened
            .capture_and_persist(
                "tenant-a",
                reverse_canonical,
                &[reverse_parent.to_string()],
                Arc::new(fixture_client(reverse_canonical)),
            )
            .await
            .expect("capture reverse-removal fixture");
        let reverse_alias = reopened
            .read_alias_locked("tenant-a", reverse_parent)
            .expect("read reverse parent alias")
            .expect("reverse parent alias exists");
        let reverse_bundle_path = reopened.bundle_path("tenant-a", &reverse_alias.bundle_hash);
        assert!(
            reopened
                .remove_session("tenant-a", reverse_canonical)
                .expect("remove reverse canonical alias")
        );
        assert!(
            reopened
                .load("tenant-a", reverse_parent)
                .expect("load parent after canonical removal")
                .is_some(),
            "removing the canonical key must retain a surviving parent alias"
        );
        assert!(
            reopened
                .remove_session("tenant-a", reverse_parent)
                .expect("remove final reverse parent alias")
        );
        assert!(
            !reverse_bundle_path.exists(),
            "either alias order must reclaim final bundle"
        );
        log.record("restart, tenant isolation, and final bundle reclamation passed");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_binding_checked_removal_preserves_rebound_alias() {
        let mut log = TestLog::new("binding-checked-removal");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let prior = "vm-session-prior-child";
        let replacement = "vm-session-replacement-child";
        let parent = "review-parent-rebound";
        store
            .capture_and_persist(
                "tenant-a",
                prior,
                &[parent.to_string()],
                Arc::new(fixture_client(prior)),
            )
            .await
            .expect("capture prior child");
        store
            .reserve_capture_aliases("tenant-a", replacement, &[parent.to_string()])
            .await
            .expect("reserve replacement binding");
        store
            .capture_and_persist(
                "tenant-a",
                replacement,
                &[parent.to_string()],
                Arc::new(fixture_client(replacement)),
            )
            .await
            .expect("rebind parent to replacement child");

        assert!(
            !store
                .remove_session_if_canonical_async("tenant-a", parent, prior)
                .await
                .expect("binding-checked removal"),
            "an older teardown must not remove a newer durable parent binding"
        );
        let loaded = store
            .load("tenant-a", parent)
            .expect("load rebound parent")
            .expect("rebound parent remains readable");
        assert_eq!(loaded.canonical_session_id(), replacement);

        let reservation = store
            .reserve_capture_aliases_if_canonical_matches("tenant-a", prior, &[parent.to_string()])
            .await
            .expect("binding-checked reservation for older child");
        let captured = store
            .capture_reserved(reservation, Arc::new(fixture_client(prior)))
            .await
            .expect("capture older child after parent rebound");
        store
            .persist_captured(captured)
            .await
            .expect("publish only the older canonical child");
        assert_eq!(
            store
                .load("tenant-a", parent)
                .expect("load parent after older reservation")
                .expect("rebound parent remains published")
                .canonical_session_id(),
            replacement,
            "an older terminal reservation must not overwrite the rebound parent"
        );
        assert!(
            store.load("tenant-a", prior).expect("load older canonical").is_some(),
            "the older canonical snapshot remains independently inspectable"
        );

        let reused_canonical = "vm-session-reused-canonical-binding";
        let replacement_executor = "executor-new-canonical-binding";
        let reservation = store
            .reserve_capture_aliases_for_binding(
                "tenant-a",
                reused_canonical,
                &[],
                replacement_executor,
            )
            .await
            .expect("reserve replacement executor binding");
        let captured = store
            .capture_reserved(reservation, Arc::new(fixture_client(reused_canonical)))
            .await
            .expect("capture replacement executor binding");
        store
            .persist_captured(captured)
            .await
            .expect("publish replacement executor binding");
        assert!(
            !store
                .remove_session_if_binding_matches_async(
                    "tenant-a",
                    reused_canonical,
                    reused_canonical,
                    "executor-old-canonical-binding",
                )
                .await
                .expect("executor-binding-checked removal"),
            "the same canonical id on an older executor must not remove the replacement"
        );
        let error = store
            .reserve_capture_aliases_if_binding_matches(
                "tenant-a",
                reused_canonical,
                &[],
                "executor-old-canonical-binding",
            )
            .await
            .expect_err("the older executor must not reserve over the replacement binding");
        assert!(error.to_string().contains("rebound before capture"));
        assert!(
            store
                .load("tenant-a", reused_canonical)
                .expect("load replacement executor binding")
                .is_some(),
            "the replacement executor's durable alias must survive"
        );
        log.record(
            "older child/executor bindings could neither remove nor reserve over rebound aliases",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_binding_checked_reservation_skips_different_parent_binding() {
        let mut log = TestLog::new("binding-checked-reservation-skips-rebound-parent");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let current_child = "vm-session-current-bound-child";
        let current_executor = "executor-current-bound-child";
        let stale_child = "vm-session-stale-bound-child";
        let stale_executor = "executor-stale-bound-child";
        let parent = "review-parent-current-bound-child";
        let unbound_parent = "review-parent-unbound-different-child";
        let unbound_child = "vm-session-unbound-different-child";

        let current = store
            .reserve_capture_aliases_for_binding(
                "tenant-a",
                current_child,
                &[parent.to_string()],
                current_executor,
            )
            .await
            .expect("reserve current live binding");
        let current = store
            .capture_reserved(current, Arc::new(fixture_client(current_child)))
            .await
            .expect("capture current live binding");
        store.persist_captured(current).await.expect("publish current live binding");
        store
            .capture_and_persist(
                "tenant-a",
                unbound_child,
                &[unbound_parent.to_string()],
                Arc::new(fixture_client(unbound_child)),
            )
            .await
            .expect("publish prior alias without an executor binding");

        let stale = store
            .reserve_capture_aliases_if_binding_matches(
                "tenant-a",
                stale_child,
                &[parent.to_string(), unbound_parent.to_string()],
                stale_executor,
            )
            .await
            .expect("reserve stale canonical while skipping rebound parent");
        assert_eq!(
            store
                .load("tenant-a", parent)
                .expect("load parent after stale reservation")
                .expect("current parent binding remains readable")
                .canonical_session_id(),
            current_child,
            "a stale teardown must not even mark another binding's parent alias pending"
        );
        assert_eq!(
            store
                .load("tenant-a", unbound_parent)
                .expect("load unbound parent after stale reservation")
                .expect("unbound different-child parent remains readable")
                .canonical_session_id(),
            unbound_child,
            "absence of a binding hash cannot authorize a different canonical child"
        );

        let stale = store
            .capture_reserved(stale, Arc::new(fixture_client(stale_child)))
            .await
            .expect("capture stale canonical");
        store.persist_captured(stale).await.expect("publish stale canonical only");
        assert_eq!(
            store
                .load("tenant-a", parent)
                .expect("load parent after stale publication")
                .expect("current parent binding remains published")
                .canonical_session_id(),
            current_child
        );
        assert_eq!(
            store
                .load("tenant-a", unbound_parent)
                .expect("load unbound parent after stale publication")
                .expect("unbound different-child parent remains published")
                .canonical_session_id(),
            unbound_child
        );
        assert!(
            store.load("tenant-a", stale_child).expect("load stale canonical").is_some(),
            "the stale child may retain its own terminal capture"
        );
        log.record(
            "binding-checked stale reservation retained bound and unbound different-child parents before and after stale canonical publication",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_reservation_fences_older_in_flight_capture() {
        let mut log = TestLog::new("reservation-fences-in-flight");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let prior = "vm-session-slow-prior-child";
        let replacement = "vm-session-new-reservation";
        let parent = "review-parent-concurrent-rebind";
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let slow_client = Arc::new(BlockedContentClient {
            inner: fixture_client(prior),
            reached_content: Mutex::new(Some(reached_tx)),
            release_content: release.clone(),
        });
        let slow_store = store.clone();
        let slow_parent = parent.to_string();
        let slow_capture = tokio::spawn(async move {
            slow_store
                .capture_and_persist("tenant-a", prior, &[slow_parent], slow_client)
                .await
        });
        reached_rx.await.expect("slow capture reached final body RPC");

        store
            .reserve_capture_aliases("tenant-a", replacement, &[parent.to_string()])
            .await
            .expect("new child reserves parent while old capture is in flight");
        release.notify_one();
        slow_capture
            .await
            .expect("join slow capture")
            .expect("old canonical capture may finish");

        assert!(
            store.load("tenant-a", prior).expect("load old canonical").is_some(),
            "the old canonical child remains independently inspectable"
        );
        let error = store
            .load("tenant-a", parent)
            .expect_err("an incomplete replacement reservation must fail closed");
        assert!(error.to_string().contains("did not publish a complete bundle"));
        store
            .capture_and_persist(
                "tenant-a",
                replacement,
                &[parent.to_string()],
                Arc::new(fixture_client(replacement)),
            )
            .await
            .expect("replacement publishes through its reservation");
        assert_eq!(
            store
                .load("tenant-a", parent)
                .expect("load replacement parent")
                .expect("replacement parent is published")
                .canonical_session_id(),
            replacement
        );
        log.record("new reservation fenced the older in-flight parent publication");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_reservation_fences_older_same_binding_capture() {
        let mut log = TestLog::new("reservation-fences-same-binding");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-concurrent-same-child";
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let slow_client = Arc::new(BlockedContentClient {
            inner: fixture_client(canonical),
            reached_content: Mutex::new(Some(reached_tx)),
            release_content: Arc::clone(&release),
        });
        let slow_store = store.clone();
        let slow_capture = tokio::spawn(async move {
            slow_store.capture_and_persist("tenant-a", canonical, &[], slow_client).await
        });
        reached_rx.await.expect("older capture reached final body RPC");

        let mut newer_client = fixture_client(canonical);
        newer_client.content.bytes_b64 = B64.encode(b"newer\n");
        store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(newer_client))
            .await
            .expect("newer same-child reservation publishes first");
        release.notify_one();
        let error = slow_capture
            .await
            .expect("join older same-child capture")
            .expect_err("older reservation must not overwrite the newer capture");
        assert!(
            error.to_string().contains("superseded before publication"),
            "unexpected stale-capture fencing error: {error}"
        );
        assert_eq!(
            store
                .load("tenant-a", canonical)
                .expect("load newer same-child capture")
                .expect("newer same-child capture remains published")
                .file("src/lib.rs")
                .expect("captured fixture file")
                .content()
                .expect("decode newer fixture content")
                .expect("newer fixture has content")
                .bytes,
            b"newer\n"
        );
        log.record("new reservation generation fenced an older same-child publication");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_convenience_capture_reserves_before_remote_rpc() {
        let mut log = TestLog::new("convenience-reserves-before-rpc");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let prior = "vm-session-convenience-prior";
        let replacement = "vm-session-convenience-replacement";
        let parent = "review-parent-convenience-rebind";
        store
            .capture_and_persist(
                "tenant-a",
                prior,
                &[parent.to_string()],
                Arc::new(fixture_client(prior)),
            )
            .await
            .expect("capture prior parent binding");

        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let blocked_client = Arc::new(BlockedContentClient {
            inner: fixture_client(replacement),
            reached_content: Mutex::new(Some(reached_tx)),
            release_content: release.clone(),
        });
        let replacement_store = store.clone();
        let parent_alias = parent.to_string();
        let capture = tokio::spawn(async move {
            replacement_store
                .capture_and_persist("tenant-a", replacement, &[parent_alias], blocked_client)
                .await
        });
        reached_rx.await.expect("replacement reached remote content RPC");

        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            parent,
            "replacement convenience call must hide stale parent before its RPC completes",
        );
        assert!(
            store.load("tenant-a", prior).expect("load prior child").is_some(),
            "reusing a parent must not remove the prior canonical child"
        );

        release.notify_one();
        capture
            .await
            .expect("join replacement capture")
            .expect("publish replacement capture");
        assert_eq!(
            store
                .load("tenant-a", parent)
                .expect("load rebound parent")
                .expect("rebound parent exists")
                .canonical_session_id(),
            replacement
        );
        log.record("convenience API fenced a stale parent before remote capture completed");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_rebinding_final_alias_reclaims_superseded_bundle() {
        let mut log = TestLog::new("reservation-reclaims-final-alias");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let prior = "vm-session-final-alias-prior";
        let replacement = "vm-session-final-alias-replacement";
        let parent = "review-parent-final-alias-rebound";
        store
            .capture_and_persist(
                "tenant-a",
                prior,
                &[parent.to_string()],
                Arc::new(fixture_client(prior)),
            )
            .await
            .expect("capture prior parent binding");
        let prior_alias = store
            .read_alias_locked("tenant-a", parent)
            .expect("read prior parent alias")
            .expect("prior parent alias exists");
        let prior_bundle = store.bundle_path("tenant-a", &prior_alias.bundle_hash);
        assert!(
            store.remove_session("tenant-a", prior).expect("remove prior canonical alias"),
            "the parent must become the prior bundle's final alias"
        );
        assert!(
            prior_bundle.exists(),
            "the surviving parent must retain its bundle"
        );

        store
            .reserve_capture_aliases("tenant-a", replacement, &[parent.to_string()])
            .await
            .expect("reserve replacement binding");
        assert!(
            !prior_bundle.exists(),
            "rebinding the final alias must immediately reclaim the superseded bundle"
        );
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            parent,
            "the replacement reservation must remain fail closed",
        );
        log.record("reservation reclaimed the superseded bundle after replacing its final alias");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_failed_recapture_preserves_same_binding() {
        let mut log = TestLog::new("failed-recapture-preserves-binding");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-provider-teardown-retry";
        let parent = "review-parent-provider-teardown-retry";
        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[parent.to_string()],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("publish initial complete capture");

        let mut malformed_retry = fixture_client(canonical);
        malformed_retry.content.bytes_b64 = "%%%=".to_string();
        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[parent.to_string()],
                Arc::new(malformed_retry),
            )
            .await
            .expect_err("malformed retry must fail validation");

        for alias in [canonical, parent] {
            assert_eq!(
                store
                    .load("tenant-a", alias)
                    .expect("load prior complete capture after failed retry")
                    .expect("prior complete capture remains published")
                    .canonical_session_id(),
                canonical,
                "failed same-binding recapture must retain alias {alias}"
            );
        }
        log.record(
            "failed same-binding recapture retained the last complete child and parent aliases",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_rejects_malformed_remote_payload_atomically() {
        let mut log = TestLog::new("malformed-atomic");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-malformed";

        let mut invalid_base64 = fixture_client(canonical);
        invalid_base64.content.bytes_b64 = "%%%=".to_string();
        let error = store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(invalid_base64))
            .await
            .expect_err("invalid base64 must reject the entire capture");
        assert!(error.to_string().contains("invalid base64 content"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after rejected base64 must fail closed",
        );

        let mut traversal = fixture_client(canonical);
        traversal.diff.files[0]["path"] = json!("../secrets");
        let error = store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(traversal))
            .await
            .expect_err("path traversal must reject the entire capture");
        assert!(error.to_string().contains("safe relative path"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after traversal rejection must fail closed",
        );

        let mut malformed_stat = fixture_client(canonical);
        malformed_stat.diff.files[0]
            .as_object_mut()
            .expect("fixture file stat object")
            .remove("status");
        let error = store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(malformed_stat))
            .await
            .expect_err("structurally malformed file stat must reject the entire capture");
        assert!(error.to_string().contains("malformed file stat"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after malformed stat rejection must fail closed",
        );

        let mut inconsistent_count = fixture_client(canonical).diff;
        inconsistent_count.files_changed = 2;
        let error = store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(DiffOnlyClient {
                    diff: inconsistent_count,
                }),
            )
            .await
            .expect_err("changed-file count mismatch must fail before per-file RPCs");
        assert!(error.to_string().contains("changed-file count"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after inconsistent changed-file count must fail closed",
        );

        let mut inconsistent_rename = fixture_client(canonical).diff;
        inconsistent_rename.files[0]["oldPath"] = json!("src/old-lib.rs");
        let error = store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(DiffOnlyClient {
                    diff: inconsistent_rename,
                }),
            )
            .await
            .expect_err("non-rename old path must fail before per-file RPCs");
        assert!(error.to_string().contains("inconsistent with status"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after inconsistent rename metadata must fail closed",
        );

        let mut inconsistent_totals = fixture_client(canonical);
        inconsistent_totals.diff.files[0]["linesAdded"] = json!(2);
        let error = store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(inconsistent_totals))
            .await
            .expect_err("inconsistent file statistics must reject the entire capture");
        assert!(error.to_string().contains("disagree with file stats"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after inconsistent file stats must fail closed",
        );

        let mut ambiguous_paths = fixture_client(canonical);
        ambiguous_paths.diff.files_changed = 2;
        ambiguous_paths.diff.files.push(json!({
            "path": "src/renamed.rs",
            "oldPath": "src/lib.rs",
            "status": "renamed",
            "linesAdded": 0,
            "linesRemoved": 0,
            "binary": false
        }));
        let error = store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(ambiguous_paths))
            .await
            .expect_err("an old path must not ambiguously name another changed file");
        assert!(error.to_string().contains("duplicate or ambiguous changed path"));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after ambiguous path rejection must fail closed",
        );
        log.record(
            "invalid base64, traversal, malformed/count/rename stats, inconsistent totals, and ambiguous paths failed closed",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_rejects_oversized_file_and_aggregate_payloads() {
        let mut log = TestLog::new("oversized");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let canonical = "vm-session-oversized";
        let default_limits = InspectionCaptureLimits::default();
        let store = DurableSessionInspectionStore::with_limits(
            temp.path(),
            InspectionCaptureLimits {
                max_file_bytes: 5,
                max_aggregate_file_bytes: 5,
                ..default_limits
            },
        );
        let error = store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect_err("six-byte file must exceed the five-byte cap");
        assert!(matches!(error, InspectionCaptureError::TooLarge(_)));
        assert_capture_is_unpublished(
            &store,
            "tenant-a",
            canonical,
            "lookup after oversized capture must fail closed",
        );

        let aggregate_store = DurableSessionInspectionStore::with_limits(
            temp.path(),
            InspectionCaptureLimits {
                max_file_bytes: 16,
                max_aggregate_file_bytes: 5,
                ..default_limits
            },
        );
        let error = aggregate_store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect_err("aggregate cap must be independent from the per-file cap");
        assert!(error.to_string().contains("aggregate file content"));
        assert_capture_is_unpublished(
            &aggregate_store,
            "tenant-a",
            canonical,
            "lookup after aggregate rejection must fail closed",
        );

        let mut overlong_encoded = fixture_client(canonical);
        overlong_encoded.content.size_bytes = 5;
        overlong_encoded.content.bytes_b64 = "%".repeat(9);
        let error = store
            .capture_and_persist("tenant-a", canonical, &[], Arc::new(overlong_encoded))
            .await
            .expect_err("encoded input must be bounded before base64 decoding");
        assert!(
            error
                .to_string()
                .contains("base64-encoded individual file content is 9 bytes/items; maximum is 8"),
            "unexpected pre-decode bound error: {error}"
        );

        let file_count_store = DurableSessionInspectionStore::with_limits(
            temp.path(),
            InspectionCaptureLimits {
                max_files: 0,
                ..default_limits
            },
        );
        let error = file_count_store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect_err("file-count cap must be checked before per-file RPCs");
        assert!(error.to_string().contains("changed file count"));
        assert_capture_is_unpublished(
            &file_count_store,
            "tenant-a",
            canonical,
            "lookup after file-count rejection must fail closed",
        );

        let bundle_store = DurableSessionInspectionStore::with_limits(
            temp.path(),
            InspectionCaptureLimits {
                max_bundle_bytes: 128,
                ..default_limits
            },
        );
        let error = bundle_store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect_err("serialized bundle must stop at its configured allocation bound");
        assert!(
            error.to_string().contains("serialized bundle exceeds 128 bytes"),
            "unexpected bounded-serialization error: {error}"
        );
        assert_capture_is_unpublished(
            &bundle_store,
            "tenant-a",
            canonical,
            "lookup after bounded serialization rejection must fail closed",
        );
        log.record(
            "individual, aggregate, file-count, and serialized-bundle limits rejected before publication",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn durable_inspection_preflights_stored_vector_bounds_before_deserialization() {
        let mut log = TestLog::new("stored-vector-preflight");
        let bytes = br#"{
            "version": 1,
            "tenant_id": "tenant-a",
            "canonical_session_id": "session-a",
            "route_session_ids": ["session-a"],
            "diff": {
                "session_id": "session-a",
                "from_snapshot_id": "before",
                "to_snapshot_id": "after",
                "diff": "",
                "stat": "",
                "files_changed": 2,
                "lines_added": 0,
                "lines_removed": 0,
                "files": [{}, {}]
            },
            "files": [{}, {}]
        }"#;
        let limits = InspectionCaptureLimits {
            max_files: 1,
            ..InspectionCaptureLimits::default()
        };
        let error = deserialize_bundle_bounded(bytes, limits)
            .expect_err("stored vectors must be counted before typed element allocation");
        assert!(
            error.to_string().contains("stored file record count exceeds 1 items"),
            "preflight must reject the array before malformed entries are deserialized: {error}"
        );

        let opaque_nested_stat = br#"{
            "version": 1,
            "tenant_id": "tenant-a",
            "canonical_session_id": "session-a",
            "route_session_ids": ["session-a"],
            "diff": {
                "session_id": "session-a",
                "from_snapshot_id": "before",
                "to_snapshot_id": "after",
                "diff": "",
                "stat": "",
                "files_changed": 1,
                "lines_added": 0,
                "lines_removed": 0,
                "files": [{
                    "path": "deleted.txt",
                    "status": "deleted",
                    "linesAdded": 0,
                    "linesRemoved": 0,
                    "binary": false,
                    "attackerControlledNestedValue": [null, null]
                }]
            },
            "files": []
        }"#;
        let bundle = deserialize_bundle_bounded(opaque_nested_stat, limits)
            .expect("known stat fields deserialize without retaining opaque nested values");
        assert!(
            bundle.diff.files[0].get("attackerControlledNestedValue").is_none(),
            "stored stat decoding must not materialize unbounded unknown JSON fields"
        );
        log.record(
            "stored arrays were preflighted and opaque nested stat fields were skipped before typed decoding",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_hashes_hostile_identifiers_and_rejects_hostile_paths() {
        let mut log = TestLog::new("hostile-identifiers-paths");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let tenant = "../../tenant/with/slashes";
        let canonical = "../session/../../canonical";
        let parent = "/absolute-looking/parent";
        store
            .capture_and_persist(
                tenant,
                canonical,
                &[parent.to_string()],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("opaque identifiers are safe because every filesystem key is hashed");
        assert_eq!(
            store
                .load(tenant, parent)
                .expect("load hostile opaque alias")
                .expect("hostile opaque alias exists")
                .canonical_session_id(),
            canonical
        );
        assert!(store.root.starts_with(temp.path()));
        assert!(!temp.path().join("tenant").exists());
        assert!(!temp.path().join("session").exists());

        for malformed in ["", " leading", "trailing ", "line\nfeed", "nul\0byte"] {
            assert!(
                store.load(malformed, "session").is_err(),
                "malformed tenant identifier must fail before filesystem access: {malformed:?}"
            );
            assert!(
                store.load("tenant", malformed).is_err(),
                "malformed session identifier must fail before filesystem access: {malformed:?}"
            );
        }

        for hostile_path in [
            "/absolute",
            "../traversal",
            "src/../secret",
            "src/./file",
            "src//file",
            "src/file/",
            "src\\windows",
            "src/control\nfile",
        ] {
            let mut client = fixture_client(canonical);
            client.diff.files[0]["path"] = json!(hostile_path);
            assert!(
                store.capture(tenant, canonical, &[], Arc::new(client)).await.is_err(),
                "hostile changed path must fail closed: {hostile_path:?}"
            );
        }

        let mut oversized_stat = fixture_client(canonical);
        oversized_stat.diff.files[0]["ignored"] = json!("x".repeat(MAX_FILE_STAT_BYTES));
        let error = store
            .capture(tenant, canonical, &[], Arc::new(oversized_stat))
            .await
            .expect_err("oversized opaque stat fields must be bounded before deserialization");
        assert!(error.to_string().contains("file stat exceeds"));

        let aliases = (0..=MAX_ROUTE_ALIASES)
            .map(|index| format!("alias-{index}"))
            .collect::<Vec<_>>();
        assert!(
            store
                .capture(
                    tenant,
                    canonical,
                    &aliases,
                    Arc::new(fixture_client(canonical))
                )
                .await
                .is_err(),
            "alias count must be bounded before route-id cloning or executor RPCs"
        );
        log.record("opaque identifiers stayed beneath the hash root; malformed ids, paths, stats, and alias counts failed closed");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_detects_alias_bundle_and_collision_corruption() {
        let mut log = TestLog::new("integrity-corruption");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-integrity";
        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("capture integrity fixture");
        let alias = store
            .read_alias_locked("tenant-a", canonical)
            .expect("read integrity alias")
            .expect("integrity alias exists");
        let bundle_path = store.bundle_path("tenant-a", &alias.bundle_hash);
        let original_bundle = fs::read(&bundle_path).expect("read original bundle");
        fs::write(&bundle_path, b"tampered bundle").expect("tamper bundle contents");
        let error = store
            .load("tenant-a", canonical)
            .expect_err("bundle digest mismatch must fail closed");
        assert!(error.to_string().contains("bundle digest mismatch"));
        fs::write(&bundle_path, &original_bundle).expect("restore original bundle");

        let copied_alias = "copied-alias-identity";
        fs::copy(
            store.alias_path("tenant-a", canonical),
            store.alias_path("tenant-a", copied_alias),
        )
        .expect("copy alias under a different hash key");
        let error = store
            .load("tenant-a", copied_alias)
            .expect_err("alias identity mismatch must fail closed");
        assert!(error.to_string().contains("alias identity mismatch"));
        fs::remove_file(store.alias_path("tenant-a", copied_alias))
            .expect("remove copied corrupt alias");

        let corrupt_cleanup_session = "vm-session-corrupt-cleanup";
        store
            .capture_and_persist(
                "tenant-a",
                corrupt_cleanup_session,
                &[],
                Arc::new(fixture_client(corrupt_cleanup_session)),
            )
            .await
            .expect("capture corrupt-cleanup fixture");
        let corrupt_cleanup_alias = store
            .read_alias_locked("tenant-a", corrupt_cleanup_session)
            .expect("read corrupt-cleanup alias")
            .expect("corrupt-cleanup alias exists");
        let corrupt_cleanup_bundle =
            store.bundle_path("tenant-a", &corrupt_cleanup_alias.bundle_hash);
        fs::write(&corrupt_cleanup_bundle, b"corrupt but reclaimable")
            .expect("corrupt bundle before reclamation");
        assert!(
            store
                .remove_session("tenant-a", corrupt_cleanup_session)
                .expect("authenticated alias removal must reclaim corrupt unreferenced bytes")
        );
        assert!(
            !corrupt_cleanup_bundle.exists(),
            "digest corruption must not make an unreferenced bundle undeletable"
        );

        let collision_session = "vm-session-collision";
        let captured = store
            .capture(
                "tenant-a",
                collision_session,
                &[],
                Arc::new(fixture_client(collision_session)),
            )
            .await
            .expect("capture collision fixture");
        let expected_bytes = serialize_bundle_bounded(
            &captured.bundle,
            InspectionCaptureLimits::default().max_bundle_bytes,
        )
        .expect("serialize collision fixture");
        let expected_hash = blake3::hash(&expected_bytes).to_hex().to_string();
        let collision_path = store.bundle_path("tenant-a", &expected_hash);
        fs::write(&collision_path, b"different bytes").expect("seed digest-path collision");
        restrict_file(&File::open(&collision_path).expect("open collision file"))
            .expect("restrict collision file");
        let collision_alias = PersistedInspectionAlias {
            version: STORE_VERSION,
            tenant_id: "tenant-a".to_string(),
            route_session_id: collision_session.to_string(),
            canonical_session_id: collision_session.to_string(),
            bundle_hash: expected_hash,
            pending_capture: false,
            reservation_id: None,
            binding_hash: None,
        };
        write_replace_durable(
            &store.alias_path("tenant-a", collision_session),
            &serde_json::to_vec(&collision_alias).expect("serialize collision alias"),
        )
        .expect("retain collision path through orphan reconciliation");
        let error = store
            .persist_captured(captured)
            .await
            .expect_err("non-identical bytes at a content address must fail closed");
        assert!(error.to_string().contains("content-addressed bundle collision"));
        assert!(
            store
                .load("tenant-a", collision_session)
                .expect_err("collision alias remains fail-closed")
                .to_string()
                .contains("bundle digest mismatch"),
            "collision failure must not publish attacker-controlled bytes"
        );
        log.record(
            "alias identity, bundle digest, and content-address collision corruption failed closed",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_rejects_link_and_mode_tampering() {
        let mut log = TestLog::new("link-mode-tampering");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-link-mode";
        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("capture link fixture");
        let alias_path = store.alias_path("tenant-a", canonical);
        let outside_link = temp.path().join("outside-hardlink");
        fs::hard_link(&alias_path, &outside_link).expect("hard-link durable alias");
        let error = store
            .load("tenant-a", canonical)
            .expect_err("multi-link aliases must fail closed");
        assert!(error.to_string().contains("private single-link regular file"));
        fs::remove_file(&outside_link).expect("remove external hard link");
        assert!(store.load("tenant-a", canonical).expect("load after unlink").is_some());

        let alias = store
            .read_alias_locked("tenant-a", canonical)
            .expect("read alias for bundle link test")
            .expect("alias exists for bundle link test");
        let bundle_path = store.bundle_path("tenant-a", &alias.bundle_hash);
        let outside_bundle_link = temp.path().join("outside-bundle-hardlink");
        fs::hard_link(&bundle_path, &outside_bundle_link).expect("hard-link durable bundle");
        let error = store
            .load("tenant-a", canonical)
            .expect_err("multi-link bundles must fail closed");
        assert!(error.to_string().contains("private single-link regular file"));
        fs::remove_file(&outside_bundle_link).expect("remove external bundle hard link");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&alias_path, fs::Permissions::from_mode(0o644))
                .expect("make durable alias world-readable");
            let error = store
                .load("tenant-a", canonical)
                .expect_err("non-private alias mode must fail closed");
            assert!(error.to_string().contains("private single-link regular file"));
            fs::set_permissions(&alias_path, fs::Permissions::from_mode(0o600))
                .expect("restore durable alias mode");
            let tenant_dir = store.tenant_dir("tenant-a");
            let alias_dir = store.tenant_alias_dir("tenant-a");
            let bundle_dir = store.tenant_bundle_dir("tenant-a");
            fs::set_permissions(&alias_dir, fs::Permissions::from_mode(0o755))
                .expect("make durable alias directory world-readable");
            let error = store
                .load("tenant-a", canonical)
                .expect_err("non-private intermediate directory must fail closed");
            assert!(error.to_string().contains("is not a private directory"));
            fs::set_permissions(&alias_dir, fs::Permissions::from_mode(0o700))
                .expect("restore durable alias directory mode");
            for path in [
                store.root.as_path(),
                tenant_dir.as_path(),
                alias_dir.as_path(),
                bundle_dir.as_path(),
            ] {
                assert_eq!(
                    metadata(path).expect("read durable directory mode").permissions().mode()
                        & 0o077,
                    0,
                    "durable directory must exclude group/other access: {}",
                    path.display()
                );
            }
            let lock_path = store.lock_path();
            for path in [
                alias_path.as_path(),
                bundle_path.as_path(),
                lock_path.as_path(),
            ] {
                assert_eq!(
                    metadata(path).expect("read durable file mode").permissions().mode() & 0o077,
                    0,
                    "durable file must exclude group/other access: {}",
                    path.display()
                );
            }
        }
        assert!(store.load("tenant-a", canonical).expect("load private alias").is_some());
        log.record("hard-link and private-mode invariants rejected tampered aliases");
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn durable_inspection_async_load_does_not_block_runtime_worker() {
        let mut log = TestLog::new("async-load-runtime");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let canonical = "vm-session-async-load";
        store
            .capture_and_persist(
                "tenant-a",
                canonical,
                &[],
                Arc::new(fixture_client(canonical)),
            )
            .await
            .expect("capture fixture before lock-contention check");

        let blocker = store.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let holder = std::thread::spawn(move || {
            let _lock = blocker.lock_exclusive().expect("hold exclusive store lock");
            locked_tx.send(()).expect("signal acquired store lock");
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        });
        locked_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("blocking thread acquired store lock");

        let pending_store = store.clone();
        let pending =
            tokio::spawn(async move { pending_store.load_async("tenant-a", canonical).await });
        let started = Instant::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "store lock contention blocked the single Tokio worker for {:?}",
            started.elapsed()
        );
        release_tx.send(()).expect("release store lock");
        let loaded = pending
            .await
            .expect("join async load")
            .expect("load inspection")
            .expect("inspection exists");
        holder.join().expect("join lock holder");

        let stored_content =
            loaded.bundle.files[0].content.as_ref().expect("fixture stores file content");
        let shared_content = stored_content.clone();
        assert!(
            Arc::ptr_eq(stored_content, &shared_content),
            "async decode must clone shared ownership instead of copying the encoded body"
        );
        drop(shared_content);
        assert_eq!(
            loaded
                .file("src/lib.rs")
                .expect("fixture file")
                .content_async()
                .await
                .expect("decode on blocking pool")
                .expect("fixture content")
                .bytes,
            b"hello\n"
        );
        log.record("lock-contended load and shared-body decode left the Tokio worker responsive");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_sweeps_crash_orphans_before_next_capture() {
        let mut log = TestLog::new("crash-orphan-sweep");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let store = DurableSessionInspectionStore::new(temp.path());
        let abandoned = "vm-session-abandoned-publication";
        store
            .capture_and_persist(
                "tenant-a",
                abandoned,
                &[],
                Arc::new(fixture_client(abandoned)),
            )
            .await
            .expect("capture bundle used to model interrupted publication");
        let abandoned_alias = store
            .read_alias_locked("tenant-a", abandoned)
            .expect("read abandoned alias")
            .expect("abandoned alias exists");
        fs::remove_file(store.alias_path("tenant-a", abandoned))
            .expect("model crash after bundle write but before alias publication");
        let abandoned_bundle = store.bundle_path("tenant-a", &abandoned_alias.bundle_hash);
        assert!(abandoned_bundle.exists());
        fs::write(
            store.tenant_bundle_dir("tenant-a").join(".tmp-crashed-writer"),
            b"partial",
        )
        .expect("model a tempfile left by a crashed writer");

        let replacement = "vm-session-after-restart";
        store
            .capture_and_persist(
                "tenant-a",
                replacement,
                &[],
                Arc::new(fixture_client(replacement)),
            )
            .await
            .expect("next capture reconciles crash leftovers");
        assert!(
            !abandoned_bundle.exists(),
            "unreferenced content-addressed bundle must be reclaimed"
        );
        assert!(
            !store.tenant_bundle_dir("tenant-a").join(".tmp-crashed-writer").exists(),
            "crash-left temporary file must be reclaimed"
        );
        assert!(store.load("tenant-a", replacement).expect("load replacement").is_some());
        log.record("next capture reclaimed abandoned bundle and temporary file");
    }

    fn create_directory_symlink(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("create directory symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(target, link).expect("create directory symlink");
        #[cfg(not(any(unix, windows)))]
        panic!("durable inspection requires filesystem symlink test support");
    }

    fn create_file_symlink(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("create file symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(target, link).expect("create file symlink");
        #[cfg(not(any(unix, windows)))]
        panic!("durable inspection requires filesystem symlink test support");
    }

    fn remove_directory_symlink(path: &Path) {
        #[cfg(unix)]
        fs::remove_file(path).expect("remove directory symlink");
        #[cfg(windows)]
        fs::remove_dir(path).expect("remove directory symlink");
        #[cfg(not(any(unix, windows)))]
        panic!("durable inspection requires filesystem symlink test support");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_rejects_symlinked_store_and_lock_paths() {
        let mut log = TestLog::new("symlink-paths");
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let redirected = temp.path().join("redirected");
        fs::create_dir(&redirected).expect("create symlink target");
        let store = DurableSessionInspectionStore::new(temp.path());
        create_directory_symlink(&redirected, &store.root);
        let error = store
            .load("tenant-a", "session-a")
            .expect_err("store root symlink must fail closed");
        assert!(error.to_string().contains("is not a directory"));

        let recordings_target = temp.path().join("recordings-target");
        fs::create_dir(&recordings_target).expect("create recordings symlink target");
        let recordings_link = temp.path().join("recordings-link");
        create_directory_symlink(&recordings_target, &recordings_link);
        let parent_symlink_store = DurableSessionInspectionStore::new(&recordings_link);
        let error = parent_symlink_store
            .capture_and_persist(
                "tenant-a",
                "session-through-parent-symlink",
                &[],
                Arc::new(fixture_client("session-through-parent-symlink")),
            )
            .await
            .expect_err("recordings parent symlink must fail before creating the store root");
        assert!(error.to_string().contains("is not a directory"));
        assert_eq!(
            fs::read_dir(&recordings_target)
                .expect("read untouched recordings target")
                .count(),
            0
        );

        remove_directory_symlink(&store.root);
        fs::create_dir(&store.root).expect("create real store root");
        let lock_target = temp.path().join("lock-target");
        fs::write(&lock_target, b"must remain untouched").expect("create lock target");
        create_file_symlink(&lock_target, &store.lock_path());
        assert!(
            store.load("tenant-a", "session-a").is_err(),
            "lock symlink must fail closed"
        );
        assert_eq!(
            fs::read(&lock_target).expect("read untouched lock target"),
            b"must remain untouched"
        );
        fs::remove_file(store.lock_path()).expect("remove lock symlink");

        let tenant_target = temp.path().join("tenant-target");
        fs::create_dir(&tenant_target).expect("create tenant symlink target");
        create_directory_symlink(&tenant_target, &store.tenant_dir("tenant-a"));
        let error = store
            .load("tenant-a", "session-a")
            .expect_err("tenant directory symlink must fail closed on reads");
        assert!(error.to_string().contains("is not a directory"));
        let error = store
            .capture_and_persist(
                "tenant-a",
                "session-a",
                &[],
                Arc::new(fixture_client("session-a")),
            )
            .await
            .expect_err("tenant directory symlink must fail closed");
        assert!(error.to_string().contains("is not a directory"));
        assert_eq!(
            fs::read_dir(&tenant_target).expect("read untouched tenant target").count(),
            0,
            "validation must happen before child paths are created through a symlink"
        );
        remove_directory_symlink(&store.tenant_dir("tenant-a"));
        ensure_private_directory(&store.tenant_dir("tenant-a"))
            .expect("create private tenant directory");
        let error = store
            .load("tenant-a", "session-a")
            .expect_err("an initiated tenant store with missing subdirectories must fail closed");
        assert!(error.to_string().contains("is incomplete"));

        let alias_target = temp.path().join("alias-target");
        fs::create_dir(&alias_target).expect("create alias-directory symlink target");
        create_directory_symlink(&alias_target, &store.tenant_alias_dir("tenant-a"));
        let error = store
            .load("tenant-a", "session-a")
            .expect_err("alias directory symlink must fail closed");
        assert!(error.to_string().contains("is not a directory"));
        remove_directory_symlink(&store.tenant_alias_dir("tenant-a"));
        ensure_private_directory(&store.tenant_alias_dir("tenant-a"))
            .expect("create private alias directory");

        let bundle_target = temp.path().join("bundle-target");
        fs::create_dir(&bundle_target).expect("create bundle-directory symlink target");
        create_directory_symlink(&bundle_target, &store.tenant_bundle_dir("tenant-a"));
        let error = store
            .load("tenant-a", "session-a")
            .expect_err("bundle directory symlink must fail closed");
        assert!(error.to_string().contains("is not a directory"));
        assert_eq!(
            fs::read_dir(&bundle_target).expect("read untouched bundle target").count(),
            0
        );
        log.record(
            "store-root, lock-file, and tenant/alias/bundle directory symlinks failed closed",
        );
    }
}
