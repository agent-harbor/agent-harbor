// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem-backed activation store for daemon hot upgrades.
//!
//! The store owns side-by-side managed payloads under `versions/`, exposes a
//! stable `current` pointer for new process starts, and records live runtime
//! payload references in JSON manifests. Cleanup is deliberately conservative:
//! it refuses to remove any managed version or external root that is still
//! mentioned by a live reference manifest.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, DesiredProgress, SessionObligationState,
    session_obligation_payload_reference_id, session_obligation_release_authority_digest,
};

#[cfg(unix)]
const CURRENT_POINTER: &str = "current";
const CURRENT_JSON: &str = "current.json";
/// The directory of a store that holds its live references, one
/// `<reference_id>.json` file each, for a reader that must not open the store
/// (opening creates its directories and takes its mutation lock).
pub const LIVE_REFERENCES: &str = "live-references";
const STAGING: &str = ".staging";
const VERSION_ROOTS: &str = "versions";
const TERMINAL_RELEASES: &str = "terminal-releases";
const SCHEMA_VERSION: u32 = 1;

static NONCE: AtomicU64 = AtomicU64::new(0);

mod mutation;
mod terminal;
use mutation::MutationGuard;
use terminal::TerminalRelease;

/// Observation-only scheduling/telemetry seam. The callback runs synchronously
/// with the real OS gate held and must not reenter this store. It grants no
/// filesystem or ledger authority and production stores have no observer.
#[doc(hidden)]
pub trait ActivationMutationObserver: std::fmt::Debug + Send + Sync {
    fn acquired(&self, operation: &'static str);
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct VersionId(String);

impl VersionId {
    pub fn new(value: impl Into<String>) -> Result<Self, ActivationStoreError> {
        let value = value.into();
        if !is_portable_component(&value) {
            return Err(ActivationStoreError::InvalidVersionId(value));
        }

        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for VersionId {
    type Error = ActivationStoreError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for VersionId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for VersionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug)]
pub struct ActivationStore {
    root: PathBuf,
    // Resolve the caller-selected store once. Managed subdirectories must not
    // redirect later destructive operations outside this original namespace.
    canonical_root: PathBuf,
    mutation_observer: Option<Arc<dyn ActivationMutationObserver>>,
}

#[derive(Clone, Debug)]
pub struct ImmutableLiveReferenceRecord {
    pub reference_id: String,
    pub kind: LiveReferenceKind,
    pub pid: u32,
    pub channel: String,
    pub root: PathBuf,
    pub gc_root: Option<PathBuf>,
    pub metadata: BTreeMap<String, String>,
}

/// Typed request for the low-level filesystem half of obligation pinning.
///
/// This request is intentionally not proof that the values came from durable
/// state. The high-level database/coordinator boundary must validate the
/// returned [`PinnedPayloadReceipt`] against the immutable persisted capsule
/// before permitting allocation. The release authority is a random capability
/// held by that ledger; only its digest is written to public live-reference
/// manifests.
pub struct SessionObligationPayloadPinRequest<'a> {
    obligation_id: &'a str,
    capsule_revision: &'a str,
    obligation: &'a SessionObligationState,
    payloads: &'a [ActivationPayloadIdentity],
    release_authority: &'a str,
}

impl<'a> SessionObligationPayloadPinRequest<'a> {
    pub fn new(
        obligation_id: &'a str,
        capsule_revision: &'a str,
        obligation: &'a SessionObligationState,
        payloads: &'a [ActivationPayloadIdentity],
        release_authority: &'a str,
    ) -> Self {
        Self {
            obligation_id,
            capsule_revision,
            obligation,
            payloads,
            release_authority,
        }
    }
}

/// Non-serializable proof that one complete typed pin request was applied.
///
/// Fields are private so a caller cannot fabricate a receipt. A caller may
/// obtain one from a fabricated low-level request, but the obligation ledger
/// validates every immutable binding and the private release authority before
/// any allocation or spawn effect.
#[derive(Debug)]
pub struct PinnedPayloadReceipt {
    obligation_id: String,
    session_id: String,
    execution_epoch: u64,
    capsule_revision: String,
    payloads: Vec<ActivationPayloadIdentity>,
    release_authority_digest: String,
    references: Vec<LiveReference>,
}

impl PinnedPayloadReceipt {
    pub fn references(&self) -> &[LiveReference] {
        &self.references
    }

    /// Validate a receipt against authority that remains private to the
    /// persistence boundary. This exposes no receipt fields or release token.
    pub fn validates_persisted_binding(
        &self,
        obligation_id: &str,
        obligation: &SessionObligationState,
        capsule_revision: &str,
        payloads: &[ActivationPayloadIdentity],
        release_authority: &str,
    ) -> bool {
        let Ok(expected_authority_digest) =
            session_obligation_release_authority_digest(release_authority)
        else {
            return false;
        };
        self.obligation_id == obligation_id
            && self.session_id == obligation.session_id()
            && self.execution_epoch == obligation.current_execution_epoch()
            && self.capsule_revision == capsule_revision
            && self.payloads == payloads
            && self.release_authority_digest == expected_authority_digest
            && self.references.len() == payloads.len()
    }
}

/// Capability-bearing terminal release request.
///
/// Construction alone grants no authority: the activation store hashes the
/// supplied random capability and requires an exact match with every pin. The
/// capability is never exposed by [`PinnedPayloadReceipt`] or a live-reference
/// manifest and is loaded only after the ledger verifies a persisted terminal
/// record.
pub struct AuthorizedSessionObligationPayloadRelease<'a> {
    obligation_id: &'a str,
    session_id: &'a str,
    capsule_revision: &'a str,
    payloads: &'a [ActivationPayloadIdentity],
    release_authority: &'a str,
}

impl<'a> AuthorizedSessionObligationPayloadRelease<'a> {
    pub fn new(
        obligation_id: &'a str,
        session_id: &'a str,
        capsule_revision: &'a str,
        payloads: &'a [ActivationPayloadIdentity],
        release_authority: &'a str,
    ) -> Self {
        Self {
            obligation_id,
            session_id,
            capsule_revision,
            payloads,
            release_authority,
        }
    }
}

impl ActivationStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ActivationStoreError> {
        let root = absolute_path(root.into())?;
        create_dir_all(&root)?;
        let canonical_root = canonicalize(&root)?;
        let store = Self {
            root,
            canonical_root,
            mutation_observer: None,
        };
        let _guard = store.mutation_guard("open")?;
        for directory in [VERSION_ROOTS, STAGING, LIVE_REFERENCES, TERMINAL_RELEASES] {
            create_dir_all(&store.root.join(directory))?;
            store.validate_managed_directory(directory)?;
        }
        Ok(store)
    }

    #[doc(hidden)]
    pub fn with_mutation_observer(mut self, observer: Arc<dyn ActivationMutationObserver>) -> Self {
        self.mutation_observer = Some(observer);
        self
    }

    fn mutation_guard(
        &self,
        operation: &'static str,
    ) -> Result<MutationGuard, ActivationStoreError> {
        let guard = MutationGuard::acquire(&self.canonical_root)?;
        if canonicalize(&self.root)? != self.canonical_root {
            return Err(ActivationStoreError::UnsafeManagedPath {
                path: self.root.clone(),
            });
        }
        if let Some(observer) = &self.mutation_observer {
            observer.acquired(operation);
        }
        Ok(guard)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.root.join(VERSION_ROOTS)
    }

    pub fn live_references_dir(&self) -> PathBuf {
        self.root.join(LIVE_REFERENCES)
    }

    pub fn version_root(&self, version: &VersionId) -> PathBuf {
        self.versions_dir().join(version.as_str())
    }

    pub fn stage_version(&self, version: VersionId) -> Result<StagedVersion, ActivationStoreError> {
        let _guard = self.mutation_guard("stage")?;
        self.validate_managed_path(VERSION_ROOTS, &self.version_root(&version))?;
        if self.version_root(&version).exists() {
            return Err(ActivationStoreError::VersionAlreadyExists { version });
        }

        let staging_root = self.root.join(STAGING).join(format!(
            "{}.{}.{}",
            version.as_str(),
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        self.validate_managed_path(STAGING, &staging_root)?;
        create_dir(&staging_root)?;

        Ok(StagedVersion {
            store: self.clone(),
            version,
            staging_root,
            committed: false,
        })
    }

    pub fn activate_version(&self, version: &VersionId) -> Result<(), ActivationStoreError> {
        self.activate_version_with_metadata(version, BTreeMap::new())
    }

    /// [`Self::activate_version`], recording `metadata` in the current
    /// pointer, as [`Self::activate_immutable_package_root`] does: what the
    /// activation was for (the daemon it handed over) and how to repeat it.
    pub fn activate_version_with_metadata(
        &self,
        version: &VersionId,
        metadata: BTreeMap<String, String>,
    ) -> Result<(), ActivationStoreError> {
        let _guard = self.mutation_guard("activate")?;
        let version_root = self.version_root(version);
        self.validate_managed_path(VERSION_ROOTS, &version_root)?;
        if !version_root.is_dir() {
            return Err(ActivationStoreError::VersionNotFound {
                version: version.clone(),
            });
        }

        self.write_current_runtime(&CurrentRuntime::activation_store_version(
            version.clone(),
            version_root,
            metadata,
        ))
    }

    pub fn activate_immutable_package_root(
        &self,
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
        metadata: BTreeMap<String, String>,
    ) -> Result<CurrentRuntime, ActivationStoreError> {
        let _guard = self.mutation_guard("activate")?;
        let root = absolute_path(root.into())?;
        let current = CurrentRuntime::immutable_package_root(channel, root, metadata);
        self.write_current_runtime(&current)?;
        Ok(current)
    }

    pub fn current_runtime(&self) -> Result<Option<CurrentRuntime>, ActivationStoreError> {
        let _guard = self.mutation_guard("read-current")?;
        self.current_runtime_locked()
    }

    fn current_runtime_locked(&self) -> Result<Option<CurrentRuntime>, ActivationStoreError> {
        let current_json = self.root.join(CURRENT_JSON);
        self.validate_managed_path("", &current_json)?;
        match read_current_runtime_json(&current_json) {
            Ok(pointer) => {
                self.validate_reference_root_locked(&RuntimeRoot {
                    root: pointer.root.clone(),
                    source: pointer.source.clone(),
                    gc_root: None,
                })?;
                return Ok(Some(pointer));
            }
            Err(ActivationStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        #[cfg(unix)]
        {
            let current = self.root.join(CURRENT_POINTER);
            match fs::read_link(&current) {
                Ok(target) => {
                    let target = if target.is_absolute() {
                        target
                    } else {
                        self.root.join(target)
                    };
                    let version = target
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(VersionId::new)
                        .transpose()?;
                    let current = version.map(|version| {
                        CurrentRuntime::activation_store_version(version, target, BTreeMap::new())
                    });
                    if let Some(pointer) = &current {
                        self.validate_reference_root_locked(&RuntimeRoot {
                            root: pointer.root.clone(),
                            source: pointer.source.clone(),
                            gc_root: None,
                        })?;
                    }
                    return Ok(current);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(ActivationStoreError::Io {
                        op: "read current pointer",
                        path: current,
                        source,
                    });
                }
            }
        }

        Ok(None)
    }

    pub fn current_root(&self) -> Result<Option<PathBuf>, ActivationStoreError> {
        Ok(self.current_runtime()?.map(|runtime| runtime.root))
    }

    pub fn current_version(&self) -> Result<Option<VersionId>, ActivationStoreError> {
        match self.current_runtime()? {
            Some(CurrentRuntime {
                source: RuntimeRootSource::ActivationStoreVersion { version },
                ..
            }) => Ok(Some(version)),
            _ => Ok(None),
        }
    }

    pub fn write_live_reference(
        &self,
        reference: &LiveReference,
    ) -> Result<(), ActivationStoreError> {
        let _guard = self.mutation_guard("write-reference")?;
        validate_reference_id(&reference.reference_id)?;
        self.validate_reference_root_locked(&reference.runtime_root)?;
        let path = self.reference_path(&reference.reference_id);
        self.validate_managed_path(LIVE_REFERENCES, &path)?;
        if reference.kind == LiveReferenceKind::SessionObligation {
            return Err(ActivationStoreError::CheckedObligationReferenceRequired);
        }
        if path.exists()
            && self.read_reference_locked(&path)?.kind == LiveReferenceKind::SessionObligation
        {
            return Err(ActivationStoreError::CheckedObligationReferenceRequired);
        }
        write_json_atomically(&path, reference)
    }

    /// Apply one complete typed payload-pin request and issue an opaque receipt.
    ///
    /// This is deliberately the narrow filesystem trust boundary, not launch
    /// authorization: launch-facing callers use `ah-session-supervision`, and
    /// the ledger must bind the returned receipt to its immutable capsule
    /// before an allocation effect. All existing references are preflighted
    /// before the first write. Later publication can still fail: already
    /// published references and GC roots remain owned by the admitted open
    /// obligation until exact authorized terminal release. A failed batch is
    /// not authority to undo resources another actor may already have adopted.
    pub fn pin_session_obligation_payloads(
        &self,
        request: SessionObligationPayloadPinRequest<'_>,
    ) -> Result<PinnedPayloadReceipt, ActivationStoreError> {
        let _guard = self.mutation_guard("pin")?;
        if request.obligation_id.trim().is_empty() || request.capsule_revision.trim().is_empty() {
            return Err(ActivationStoreError::IncompleteObligationPayloadPlan);
        }
        if request.payloads.is_empty() {
            return Err(ActivationStoreError::IncompleteObligationPayloadPlan);
        }
        let release_authority_digest = session_obligation_release_authority_digest(
            request.release_authority,
        )
        .map_err(|source| ActivationStoreError::InvalidObligationState {
            reason: source.to_string(),
        })?;
        let mut payload_identities = std::collections::BTreeSet::new();
        let mut references = Vec::with_capacity(request.payloads.len());
        for payload in request.payloads {
            if !payload_identities.insert(payload.component.as_str()) {
                return Err(ActivationStoreError::IncompleteObligationPayloadPlan);
            }
            references.push(self.session_obligation_payload_reference(
                &request,
                payload,
                &release_authority_digest,
            )?);
        }

        let terminal = TerminalRelease::new(
            request.obligation_id,
            request.obligation.session_id(),
            request.capsule_revision,
            request.payloads,
            &release_authority_digest,
        )?;
        if self.terminal_release_locked(&terminal)?.is_some() {
            return Err(ActivationStoreError::TerminalObligationCannotPin {
                session_id: request.obligation.session_id().to_owned(),
            });
        }

        // Validate every existing binding before the first write. A second
        // check after create-if-absent closes concurrent conflict races.
        for reference in &references {
            self.validate_payload_root_locked(&reference.runtime_root)?;
            let path = self.reference_path(&reference.reference_id);
            match self.read_reference_locked(&path) {
                Ok(existing) if session_obligation_binding_matches(&existing, reference) => {}
                Ok(_) => {
                    return Err(ActivationStoreError::ObligationReferenceConflict {
                        reference_id: reference.reference_id.clone(),
                    });
                }
                Err(ActivationStoreError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }

        for reference in &mut references {
            let path = self.reference_path(&reference.reference_id);
            if let Some(gc_root) = reference.runtime_root.gc_root.as_deref() {
                check_gc_root_publication(gc_root, &reference.runtime_root.root)?;
            }
            if !write_json_if_absent(&path, reference)? {
                let existing: LiveReference = read_json(&path)?;
                if !session_obligation_binding_matches(&existing, reference) {
                    return Err(ActivationStoreError::ObligationReferenceConflict {
                        reference_id: reference.reference_id.clone(),
                    });
                }
                // An idempotent retry must report the reference that is
                // actually persisted. The freshly built one carries a new
                // `created_at_unix_seconds`, so returning it made a retry's
                // receipt differ from the first call's whenever the clock
                // crossed a second boundary.
                *reference = existing;
            }
            // Publish authority-bound release ownership BEFORE creating a GC root.
            // Otherwise a failed JSON write leaves a root that terminal
            // cleanup cannot discover. Do not undo either published resource
            // if this later effect fails.
            if let Some(gc_root) = reference.runtime_root.gc_root.as_deref() {
                ensure_gc_root(gc_root, &reference.runtime_root.root)?;
            }
        }
        Ok(PinnedPayloadReceipt {
            obligation_id: request.obligation_id.to_string(),
            session_id: request.obligation.session_id().to_string(),
            execution_epoch: request.obligation.current_execution_epoch(),
            capsule_revision: request.capsule_revision.to_string(),
            payloads: request.payloads.to_vec(),
            release_authority_digest,
            references,
        })
    }

    fn session_obligation_payload_reference(
        &self,
        request: &SessionObligationPayloadPinRequest<'_>,
        payload: &ActivationPayloadIdentity,
        release_authority_digest: &str,
    ) -> Result<LiveReference, ActivationStoreError> {
        request.obligation.validate().map_err(|source| {
            ActivationStoreError::InvalidObligationState {
                reason: source.to_string(),
            }
        })?;
        if request.obligation.desired_progress() == DesiredProgress::Terminal {
            return Err(ActivationStoreError::TerminalObligationCannotPin {
                session_id: request.obligation.session_id().to_string(),
            });
        }
        if payload.component.trim().is_empty() {
            return Err(ActivationStoreError::InvalidPayloadIdentity);
        }
        let reference_id = session_obligation_payload_reference_id(
            request.obligation.session_id(),
            &payload.component,
        )
        .map_err(|source| ActivationStoreError::InvalidObligationState {
            reason: source.to_string(),
        })?;
        let mut reference = match &payload.source {
            ActivationPayloadSource::ActivationStoreVersion => LiveReference::activation_version(
                reference_id,
                LiveReferenceKind::SessionObligation,
                None,
                VersionId::new(payload.version.clone())?,
                PathBuf::from(&payload.root),
            ),
            ActivationPayloadSource::ImmutablePackageRoot { channel, gc_root } => {
                LiveReference::immutable_package_root_with_gc_root(
                    reference_id,
                    LiveReferenceKind::SessionObligation,
                    None,
                    channel,
                    PathBuf::from(&payload.root),
                    gc_root.as_ref().map(PathBuf::from),
                )
            }
        };
        reference.metadata.insert(
            "session_id".to_string(),
            request.obligation.session_id().to_string(),
        );
        reference.metadata.insert(
            "obligation_id".to_string(),
            request.obligation_id.to_string(),
        );
        reference.metadata.insert(
            "launch_capsule_revision".to_string(),
            request.capsule_revision.to_string(),
        );
        reference.metadata.insert(
            "pinned_execution_epoch".to_string(),
            request.obligation.current_execution_epoch().to_string(),
        );
        reference
            .metadata
            .insert("payload_identity".to_string(), payload.component.clone());
        reference
            .metadata
            .insert("payload_version".to_string(), payload.version.clone());
        reference.metadata.insert(
            "obligation_lifetime".to_string(),
            "open_until_terminal".to_string(),
        );
        reference.metadata.insert(
            "release_authority_digest".to_string(),
            release_authority_digest.to_string(),
        );
        validate_runtime_root(&reference.runtime_root)?;
        Ok(reference)
    }

    /// Release all payloads authorized by the ledger's private terminal token.
    ///
    /// The caller-facing terminal decision belongs in the obligation store or
    /// high-level supervisor. This filesystem boundary never accepts a caller-
    /// constructed terminal aggregate. It preflights every surviving pin and
    /// verifies the unforgeable authority digest before deleting any; missing
    /// pins are accepted for idempotent crash recovery.
    pub fn release_authorized_session_obligation_payloads(
        &self,
        request: AuthorizedSessionObligationPayloadRelease<'_>,
    ) -> Result<usize, ActivationStoreError> {
        let _guard = self.mutation_guard("release")?;
        if request.obligation_id.trim().is_empty()
            || request.session_id.trim().is_empty()
            || request.capsule_revision.trim().is_empty()
            || request.payloads.is_empty()
        {
            return Err(ActivationStoreError::UnauthorizedObligationPayloadRelease);
        }
        let authority_digest = session_obligation_release_authority_digest(
            request.release_authority,
        )
        .map_err(|source| ActivationStoreError::InvalidObligationState {
            reason: source.to_string(),
        })?;
        let terminal = TerminalRelease::new(
            request.obligation_id,
            request.session_id,
            request.capsule_revision,
            request.payloads,
            &authority_digest,
        )?;
        self.terminal_release_locked(&terminal)?;
        // Validate every peer before publishing even the terminal marker.
        let peers = self.live_references_locked()?;
        let expected_ids = request
            .payloads
            .iter()
            .map(|payload| {
                session_obligation_payload_reference_id(request.session_id, &payload.component)
                    .map_err(|source| ActivationStoreError::InvalidObligationState {
                        reason: source.to_string(),
                    })
            })
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        if peers.iter().any(|reference| {
            reference.metadata.get("release_authority_digest") == Some(&authority_digest)
                && !expected_ids.contains(&reference.reference_id)
        }) {
            return Err(ActivationStoreError::UnauthorizedObligationPayloadRelease);
        }
        let mut identities = std::collections::BTreeSet::new();
        let mut releases = Vec::with_capacity(request.payloads.len());
        for payload in request.payloads {
            if !identities.insert(payload.component.as_str()) {
                return Err(ActivationStoreError::UnauthorizedObligationPayloadRelease);
            }
            let reference_id =
                session_obligation_payload_reference_id(request.session_id, &payload.component)
                    .map_err(|source| ActivationStoreError::InvalidObligationState {
                        reason: source.to_string(),
                    })?;
            let path = self.reference_path(&reference_id);
            let reference = match self.read_reference_locked(&path) {
                Ok(reference) => reference,
                Err(ActivationStoreError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            let expected_root = match &payload.source {
                ActivationPayloadSource::ActivationStoreVersion => RuntimeRoot {
                    root: PathBuf::from(&payload.root),
                    source: RuntimeRootSource::ActivationStoreVersion {
                        version: VersionId::new(payload.version.clone())?,
                    },
                    gc_root: None,
                },
                ActivationPayloadSource::ImmutablePackageRoot { channel, gc_root } => RuntimeRoot {
                    root: PathBuf::from(&payload.root),
                    source: RuntimeRootSource::ImmutablePackageRoot {
                        channel: channel.clone(),
                    },
                    gc_root: gc_root.as_ref().map(PathBuf::from),
                },
            };
            let matches = reference.kind == LiveReferenceKind::SessionObligation
                && reference.reference_id == reference_id
                && reference.pid.is_none()
                && reference.runtime_root == expected_root
                && reference.metadata.len() == 8
                && reference.metadata.get("session_id").map(String::as_str)
                    == Some(request.session_id)
                && reference.metadata.get("obligation_id").map(String::as_str)
                    == Some(request.obligation_id)
                && reference.metadata.get("launch_capsule_revision").map(String::as_str)
                    == Some(request.capsule_revision)
                && reference.metadata.get("payload_identity").map(String::as_str)
                    == Some(payload.component.as_str())
                && reference.metadata.get("payload_version").map(String::as_str)
                    == Some(payload.version.as_str())
                && reference.metadata.get("obligation_lifetime").map(String::as_str)
                    == Some("open_until_terminal")
                && reference.metadata.get("release_authority_digest").map(String::as_str)
                    == Some(authority_digest.as_str())
                && reference
                    .metadata
                    .get("pinned_execution_epoch")
                    .and_then(|value| value.parse::<u64>().ok())
                    .is_some();
            if !matches {
                return Err(ActivationStoreError::ObligationReferenceMismatch { reference_id });
            }
            if let Some(gc_root) = reference.runtime_root.gc_root.as_deref() {
                // A capsule path is not authority to remove a foreign root.
                // Preflight the expected target before deleting ANY member of
                // this session's batch. Cross-process replacement after this
                // check still requires a separate filesystem fencing protocol.
                inspect_gc_root(gc_root, &reference.runtime_root.root)?;
            }
            self.preflight_gc_release_locked(&reference, &peers)?;
            releases.push((path, reference));
        }
        let removed = releases.len();
        self.publish_terminal_release_locked(&terminal)?;
        for (path, reference) in releases {
            self.remove_reference_locked(&path, &reference)?;
        }
        Ok(removed)
    }

    pub fn record_immutable_live_reference(
        &self,
        record: ImmutableLiveReferenceRecord,
    ) -> Result<LiveReference, ActivationStoreError> {
        validate_reference_id(&record.reference_id)?;
        let root = absolute_path(record.root)?;
        let gc_root = record.gc_root.map(absolute_path).transpose()?;

        let mut reference = LiveReference::immutable_package_root_with_gc_root(
            record.reference_id,
            record.kind,
            Some(record.pid),
            record.channel,
            root,
            gc_root,
        );
        reference.metadata = record.metadata;
        self.write_live_reference(&reference)?;
        Ok(reference)
    }

    pub fn remove_live_reference(&self, reference_id: &str) -> Result<(), ActivationStoreError> {
        let _guard = self.mutation_guard("remove-reference")?;
        validate_reference_id(reference_id)?;
        let path = self.reference_path(reference_id);
        self.validate_managed_path(LIVE_REFERENCES, &path)?;
        let reference = match self.read_reference_locked(&path) {
            Ok(reference) => Some(reference),
            Err(ActivationStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        if reference
            .as_ref()
            .is_some_and(|reference| reference.kind == LiveReferenceKind::SessionObligation)
        {
            return Err(ActivationStoreError::CheckedObligationReferenceRequired);
        }
        match reference {
            Some(reference) => self.remove_reference_locked(&path, &reference),
            None => Ok(()),
        }
    }

    fn preflight_gc_release_locked(
        &self,
        reference: &LiveReference,
        peers: &[LiveReference],
    ) -> Result<bool, ActivationStoreError> {
        let Some(gc_root) = &reference.runtime_root.gc_root else {
            return Ok(false);
        };
        inspect_gc_root(gc_root, &reference.runtime_root.root)?;
        let mut shared = false;
        for peer in peers {
            if peer.reference_id == reference.reference_id {
                continue;
            }
            if let Some(peer_root) = &peer.runtime_root.gc_root {
                if same_gc_link(gc_root, peer_root)? {
                    inspect_gc_root(peer_root, &peer.runtime_root.root)?;
                    shared = true;
                }
            }
        }
        Ok(shared)
    }

    fn remove_reference_locked(
        &self,
        path: &Path,
        reference: &LiveReference,
    ) -> Result<(), ActivationStoreError> {
        let peers = self.live_references_locked()?;
        let shared = self.preflight_gc_release_locked(reference, &peers)?;
        if let Some(gc_root) = &reference.runtime_root.gc_root {
            if !shared {
                remove_gc_root_if_exists(gc_root)?;
            }
        }
        remove_file_if_exists(path)
    }

    fn validate_payload_root_locked(&self, root: &RuntimeRoot) -> Result<(), ActivationStoreError> {
        validate_runtime_root(root)?;
        let actual = canonicalize(&root.root)?;
        if let RuntimeRootSource::ActivationStoreVersion { version } = &root.source {
            let expected = self.version_root(version);
            self.validate_managed_path(VERSION_ROOTS, &expected)?;
            if canonicalize(&expected)? != actual || !expected.is_dir() {
                return Err(ActivationStoreError::UnsafeManagedPath {
                    path: root.root.clone(),
                });
            }
        }
        Ok(())
    }

    /// Generic managed references may name mapped files below a version, but
    /// cannot relabel an unrelated absolute root with that version's identity.
    /// Missing descendants still retain their version (e.g. an unlinked mapped
    /// executable); permission/redirect failures are not treated as absence.
    fn validate_reference_root_locked(
        &self,
        root: &RuntimeRoot,
    ) -> Result<(), ActivationStoreError> {
        validate_runtime_root(root)?;
        if let RuntimeRootSource::ActivationStoreVersion { version } = &root.source {
            let expected = self.version_root(version);
            self.validate_managed_path(VERSION_ROOTS, &expected)?;
            if !resolve_reference_root(&root.root)?.starts_with(resolve_reference_root(&expected)?)
            {
                return Err(ActivationStoreError::UnsafeManagedPath {
                    path: root.root.clone(),
                });
            }
        }
        Ok(())
    }

    pub fn live_references(&self) -> Result<Vec<LiveReference>, ActivationStoreError> {
        let _guard = self.mutation_guard("read-references")?;
        self.live_references_locked()
    }

    fn read_reference_locked(&self, path: &Path) -> Result<LiveReference, ActivationStoreError> {
        self.validate_managed_path(LIVE_REFERENCES, path)?;
        let reference: LiveReference = read_json(path)?;
        self.validate_reference_root_locked(&reference.runtime_root)?;
        if self.reference_path(&reference.reference_id) != path {
            return Err(ActivationStoreError::UnsafeManagedPath {
                path: path.to_path_buf(),
            });
        }
        Ok(reference)
    }

    fn live_references_locked(&self) -> Result<Vec<LiveReference>, ActivationStoreError> {
        let mut references: Vec<LiveReference> = Vec::new();
        let dir = self.live_references_dir();
        // Even an empty redirected directory must not conceal live blockers.
        self.validate_managed_directory(LIVE_REFERENCES)?;
        for entry in read_dir(&dir)? {
            let entry = entry.map_err(|source| ActivationStoreError::Io {
                op: "read directory entry",
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            self.validate_managed_path(LIVE_REFERENCES, &path)?;
            references.push(self.read_reference_locked(&path)?);
        }
        references.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));
        Ok(references)
    }

    pub fn blockers_for_root(
        &self,
        root: impl AsRef<Path>,
    ) -> Result<Vec<CleanupBlocker>, ActivationStoreError> {
        let _guard = self.mutation_guard("read-blockers")?;
        self.blockers_for_root_locked(root.as_ref())
    }

    fn blockers_for_root_locked(
        &self,
        root: &Path,
    ) -> Result<Vec<CleanupBlocker>, ActivationStoreError> {
        let mut blockers = Vec::new();
        for reference in self.live_references_locked()? {
            if roots_overlap(root, &reference.runtime_root.root) {
                blockers.push(CleanupBlocker::from(reference));
            }
        }
        Ok(blockers)
    }

    pub fn cleanup_version(
        &self,
        version: &VersionId,
    ) -> Result<CleanupOutcome, ActivationStoreError> {
        let _guard = self.mutation_guard("cleanup")?;
        let root = self.version_root(version);
        self.validate_managed_path(VERSION_ROOTS, &root)?;
        // Windows case aliases (and current immutable roots inside versions/)
        // can identify the same payload without equal VersionId strings.
        if self.current_runtime_locked()?.is_some_and(|current| {
            matches!(&current.source, RuntimeRootSource::ActivationStoreVersion { version: active } if active == version)
                || roots_overlap(&root, &current.root)
        }) {
            return Err(ActivationStoreError::CurrentVersion {
                version: version.clone(),
            });
        }

        let blockers = self.blockers_for_root_locked(&root)?;
        if !blockers.is_empty() {
            return Err(ActivationStoreError::LiveReferences { root, blockers });
        }

        if root.exists() {
            fs::remove_dir_all(&root).map_err(|source| ActivationStoreError::Io {
                op: "remove version root",
                path: root.clone(),
                source,
            })?;
        }

        Ok(CleanupOutcome::RemovedVersion {
            version: version.clone(),
            root,
        })
    }

    pub fn cleanup_external_root(
        &self,
        root: impl Into<PathBuf>,
    ) -> Result<CleanupOutcome, ActivationStoreError> {
        let _guard = self.mutation_guard("cleanup-external")?;
        let root = absolute_path(root.into())?;
        let blockers = self.blockers_for_root_locked(&root)?;
        if !blockers.is_empty() {
            return Err(ActivationStoreError::LiveReferences { root, blockers });
        }

        Ok(CleanupOutcome::ExternalRootNotManaged { root })
    }

    fn reference_path(&self, reference_id: &str) -> PathBuf {
        self.live_references_dir().join(format!("{reference_id}.json"))
    }

    /// Reject existing namespace redirections before managed I/O. This is a
    /// fail-closed ownership check, not protection against an adversary racing
    /// filesystem replacement after validation; cooperating mutation locking
    /// and obligation publication fencing are separate lifetime requirements.
    fn validate_managed_path(
        &self,
        directory: &str,
        path: &Path,
    ) -> Result<(), ActivationStoreError> {
        let parent = self.root.join(directory);
        let unsafe_path = || ActivationStoreError::UnsafeManagedPath {
            path: path.to_path_buf(),
        };
        if path.parent() != Some(parent.as_path()) {
            return Err(unsafe_path());
        }
        let canonical_parent = self.validate_managed_directory(directory)?;
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if is_redirect(&metadata)
                    || canonicalize(path)?.parent() != Some(canonical_parent.as_path())
                {
                    return Err(unsafe_path());
                }
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(ActivationStoreError::Io {
                    op: "inspect managed path",
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
        Ok(())
    }

    fn validate_managed_directory(&self, directory: &str) -> Result<PathBuf, ActivationStoreError> {
        let parent = self.root.join(directory);
        let unsafe_path = || ActivationStoreError::UnsafeManagedPath {
            path: parent.clone(),
        };
        if canonicalize(&self.root)? != self.canonical_root {
            return Err(unsafe_path());
        }
        // The caller may explicitly select a store through a root alias. Its
        // canonical identity is fixed at open, unlike managed child redirects.
        if directory.is_empty() {
            return Ok(self.canonical_root.clone());
        }
        let parent_metadata =
            fs::symlink_metadata(&parent).map_err(|source| ActivationStoreError::Io {
                op: "inspect managed directory",
                path: parent.clone(),
                source,
            })?;
        if is_redirect(&parent_metadata)
            || !parent_metadata.is_dir()
            || canonicalize(&parent)?.parent() != Some(self.canonical_root.as_path())
        {
            return Err(unsafe_path());
        }
        canonicalize(&parent)
    }

    fn write_current_runtime(&self, current: &CurrentRuntime) -> Result<(), ActivationStoreError> {
        self.validate_managed_path("", &self.root.join(CURRENT_JSON))?;
        #[cfg(unix)]
        {
            let pointer_path = self.root.join(CURRENT_POINTER);
            replace_symlink_or_manifest(&pointer_path, &current.root)?;
        }

        write_json_atomically(&self.root.join(CURRENT_JSON), current)
    }
}

#[derive(Debug)]
pub struct StagedVersion {
    store: ActivationStore,
    version: VersionId,
    staging_root: PathBuf,
    committed: bool,
}

impl StagedVersion {
    pub fn path(&self) -> &Path {
        &self.staging_root
    }

    pub fn commit(mut self) -> Result<PathBuf, ActivationStoreError> {
        let _guard = self.store.mutation_guard("commit-stage")?;
        let final_root = self.store.version_root(&self.version);
        self.store.validate_managed_path(STAGING, &self.staging_root)?;
        self.store.validate_managed_path(VERSION_ROOTS, &final_root)?;
        if final_root.exists() {
            return Err(ActivationStoreError::VersionAlreadyExists {
                version: self.version.clone(),
            });
        }
        fs::rename(&self.staging_root, &final_root).map_err(|source| ActivationStoreError::Io {
            op: "commit staged version",
            path: final_root.clone(),
            source,
        })?;
        self.committed = true;
        Ok(final_root)
    }
}

impl Drop for StagedVersion {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let Ok(_guard) = self.store.mutation_guard("drop-stage") else {
            return;
        };
        if self.store.validate_managed_path(STAGING, &self.staging_root).is_ok() {
            let _ = fs::remove_dir_all(&self.staging_root);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LiveReference {
    pub schema_version: u32,
    #[serde(deserialize_with = "deserialize_reference_id")]
    pub reference_id: String,
    pub kind: LiveReferenceKind,
    pub pid: Option<u32>,
    pub runtime_root: RuntimeRoot,
    pub created_at_unix_seconds: u64,
    pub metadata: BTreeMap<String, String>,
}

impl LiveReference {
    /// Records a live process or resource whose runtime payload comes from a
    /// managed activation-store version root.
    ///
    /// Package hooks and cleanup jobs use this manifest to decide whether a
    /// version root can be removed. The `root` may name either the version root
    /// itself or a file/directory below it, such as a daemon executable, runner
    /// library directory, mounted filesystem host binary, mapped shim, or voice
    /// session asset.
    pub fn activation_version(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::new(
            reference_id,
            kind,
            pid,
            RuntimeRoot {
                root: root.into(),
                source: RuntimeRootSource::ActivationStoreVersion { version },
                gc_root: None,
            },
        )
    }

    pub fn activation_runner(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::Runner,
            Some(pid),
            version,
            root,
        )
    }

    pub fn activation_daemon(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::Daemon,
            Some(pid),
            version,
            root,
        )
    }

    pub fn activation_mount(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::Mount,
            Some(pid),
            version,
            root,
        )
    }

    pub fn activation_mapped_shim(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::MappedShim,
            Some(pid),
            version,
            root,
        )
    }

    pub fn immutable_package_root(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::immutable_package_root_with_gc_root(reference_id, kind, pid, channel, root, None)
    }

    pub fn immutable_package_root_with_gc_root(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
        gc_root: Option<PathBuf>,
    ) -> Self {
        Self::new(
            reference_id,
            kind,
            pid,
            RuntimeRoot {
                root: root.into(),
                source: RuntimeRootSource::ImmutablePackageRoot {
                    channel: channel.into(),
                },
                gc_root,
            },
        )
    }

    fn new(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        runtime_root: RuntimeRoot,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            reference_id: reference_id.into(),
            kind,
            pid,
            runtime_root,
            created_at_unix_seconds: unix_seconds_now(),
            metadata: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CurrentRuntime {
    pub schema_version: u32,
    pub root: PathBuf,
    pub source: RuntimeRootSource,
    pub activated_at_unix_seconds: u64,
    pub metadata: BTreeMap<String, String>,
}

impl CurrentRuntime {
    pub fn activation_store_version(
        version: VersionId,
        root: impl Into<PathBuf>,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        Self::new(
            root,
            RuntimeRootSource::ActivationStoreVersion { version },
            metadata,
        )
    }

    pub fn immutable_package_root(
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        Self::new(
            root,
            RuntimeRootSource::ImmutablePackageRoot {
                channel: channel.into(),
            },
            metadata,
        )
    }

    fn new(
        root: impl Into<PathBuf>,
        source: RuntimeRootSource,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            root: root.into(),
            source,
            activated_at_unix_seconds: unix_seconds_now(),
            metadata,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveReferenceKind {
    Daemon,
    Runner,
    Mount,
    MappedShim,
    VoiceSession,
    /// Runtime/install payload retained by an open durable session obligation,
    /// even while the supervised process is absent or awaiting input.
    SessionObligation,
    External,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuntimeRoot {
    pub root: PathBuf,
    pub source: RuntimeRootSource,
    pub gc_root: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeRootSource {
    ActivationStoreVersion {
        version: VersionId,
    },
    ImmutablePackageRoot {
        channel: String,
    },
    /// Legacy compatibility for current/live-reference manifests written by
    /// pre-M7 development builds. New package integrations should use
    /// `ImmutablePackageRoot { channel }` and keep package-manager-specific
    /// pinning outside this crate.
    NixStorePath,
    ExternalDependency,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CleanupBlocker {
    pub reference_id: String,
    pub kind: LiveReferenceKind,
    pub pid: Option<u32>,
    pub root: PathBuf,
    pub gc_root: Option<PathBuf>,
}

impl From<LiveReference> for CleanupBlocker {
    fn from(reference: LiveReference) -> Self {
        Self {
            reference_id: reference.reference_id,
            kind: reference.kind,
            pid: reference.pid,
            root: reference.runtime_root.root,
            gc_root: reference.runtime_root.gc_root,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CleanupOutcome {
    RemovedVersion { version: VersionId, root: PathBuf },
    ExternalRootNotManaged { root: PathBuf },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessFileReference {
    pub pid: u32,
    pub kind: ProcessFileReferenceKind,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ProcessFileReferenceKind {
    Executable,
    MappedFile,
}

/// Collects executable-image and mapped-file references for `pid` that point
/// under `root`.
///
/// On Linux this reads `/proc/<pid>/exe` and `/proc/<pid>/maps`, which is the
/// kernel source of truth for live process images and memory mappings. Other
/// platforms currently return an empty vector because they need platform-native
/// process inspection APIs; Linux tests must assert the expected references are
/// present rather than treating an empty result as success.
pub fn collect_process_file_references_under_root(
    pid: u32,
    root: impl AsRef<Path>,
) -> Result<Vec<ProcessFileReference>, ActivationStoreError> {
    let root = root.as_ref();
    if !root.is_absolute() {
        return Err(ActivationStoreError::RelativeRuntimeRoot {
            path: root.to_path_buf(),
        });
    }

    #[cfg(target_os = "linux")]
    {
        collect_linux_process_file_references_under_root(pid, root)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Ok(Vec::new())
    }
}

#[derive(Debug, Error)]
pub enum ActivationStoreError {
    #[error("invalid activation-store version id `{0}`")]
    InvalidVersionId(String),
    #[error("invalid live-reference id `{0}`")]
    InvalidReferenceId(String),
    #[error("refusing redirected or unowned activation-store path `{path}`")]
    UnsafeManagedPath { path: PathBuf },
    #[error("invalid durable session obligation state: {reason}")]
    InvalidObligationState { reason: String },
    #[error("terminal session obligation `{session_id}` cannot acquire a new payload pin")]
    TerminalObligationCannotPin { session_id: String },
    #[error("session-obligation payload release is not authorized by the durable ledger")]
    UnauthorizedObligationPayloadRelease,
    #[error("session-obligation live reference `{reference_id}` does not match terminal proof")]
    ObligationReferenceMismatch { reference_id: String },
    #[error(
        "session-obligation live reference `{reference_id}` is already bound to another payload"
    )]
    ObligationReferenceConflict { reference_id: String },
    #[error("session-obligation references must use the checked obligation pin API")]
    CheckedObligationReferenceRequired,
    #[error("session-obligation payload identity must not be empty")]
    InvalidPayloadIdentity,
    #[error("session-obligation payload plan must be complete and contain unique identities")]
    IncompleteObligationPayloadPlan,
    #[error("activation version `{version}` already exists")]
    VersionAlreadyExists { version: VersionId },
    #[error("activation version `{version}` does not exist")]
    VersionNotFound { version: VersionId },
    #[error("refusing to clean current activation version `{version}`")]
    CurrentVersion { version: VersionId },
    #[error("refusing to clean `{root}` because live references still point at it: {blockers:?}")]
    LiveReferences {
        root: PathBuf,
        blockers: Vec<CleanupBlocker>,
    },
    #[error("live-reference runtime root must be absolute: `{path}`")]
    RelativeRuntimeRoot { path: PathBuf },
    #[error("live-reference GC root must be absolute: `{path}`")]
    RelativeGcRoot { path: PathBuf },
    #[error("refusing to remove non-symlink GC root `{path}`")]
    UnsafeGcRoot { path: PathBuf },
    #[error("GC root `{path}` does not point at immutable runtime `{expected}`")]
    GcRootConflict { path: PathBuf, expected: PathBuf },
    #[error("{op} failed for `{path}`")]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON parse/write failed for `{path}`")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LegacyCurrentPointer {
    schema_version: u32,
    version: VersionId,
    root: PathBuf,
}

fn read_current_runtime_json(path: &Path) -> Result<CurrentRuntime, ActivationStoreError> {
    let raw = fs::read_to_string(path).map_err(|source| ActivationStoreError::Io {
        op: "read current JSON file",
        path: path.to_path_buf(),
        source,
    })?;

    if let Ok(current) = serde_json::from_str::<CurrentRuntime>(&raw) {
        return Ok(current);
    }

    let legacy = serde_json::from_str::<LegacyCurrentPointer>(&raw).map_err(|source| {
        ActivationStoreError::Json {
            path: path.to_path_buf(),
            source,
        }
    })?;
    Ok(CurrentRuntime::activation_store_version(
        legacy.version,
        legacy.root,
        BTreeMap::new(),
    ))
}

fn create_dir_all(path: &Path) -> Result<(), ActivationStoreError> {
    fs::create_dir_all(path).map_err(|source| ActivationStoreError::Io {
        op: "create directory",
        path: path.to_path_buf(),
        source,
    })
}

fn create_dir(path: &Path) -> Result<(), ActivationStoreError> {
    fs::create_dir(path).map_err(|source| ActivationStoreError::Io {
        op: "create directory",
        path: path.to_path_buf(),
        source,
    })
}

fn read_dir(path: &Path) -> Result<fs::ReadDir, ActivationStoreError> {
    fs::read_dir(path).map_err(|source| ActivationStoreError::Io {
        op: "read directory",
        path: path.to_path_buf(),
        source,
    })
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ActivationStoreError> {
    let file = File::open(path).map_err(|source| ActivationStoreError::Io {
        op: "open JSON file",
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_reader(file).map_err(|source| ActivationStoreError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Create, write and sync the exact temporary inode we exclusively own. Both
/// replacement and create-if-absent publication use this once, never an outer
/// unreserved temporary pathname which a second rename could overwrite.
fn create_temporary_json<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<PathBuf, ActivationStoreError> {
    if let Some(parent) = path.parent() {
        create_dir_all(parent)?;
    }

    let tmp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    {
        let mut file = File::create_new(&tmp).map_err(|source| ActivationStoreError::Io {
            op: "create temporary JSON file",
            path: tmp.clone(),
            source,
        })?;
        serde_json::to_writer_pretty(&mut file, value).map_err(|source| {
            ActivationStoreError::Json {
                path: tmp.clone(),
                source,
            }
        })?;
        file.write_all(b"\n").map_err(|source| ActivationStoreError::Io {
            op: "finish JSON file",
            path: tmp.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| ActivationStoreError::Io {
            op: "sync JSON file",
            path: tmp.clone(),
            source,
        })?;
    }
    Ok(tmp)
}

fn write_json_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), ActivationStoreError> {
    let tmp = create_temporary_json(path, value)?;
    fs::rename(&tmp, path).map_err(|source| ActivationStoreError::Io {
        op: "commit JSON file",
        path: path.to_path_buf(),
        source,
    })
}

/// Publish a complete JSON object without ever replacing an existing identity.
/// The temporary file and destination share a directory, so the hard-link
/// operation is an atomic create-if-absent boundary on every supported store
/// filesystem. Readers can therefore never observe a partially written pin.
fn write_json_if_absent<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<bool, ActivationStoreError> {
    let tmp = create_temporary_json(path, value)?;
    let linked = match fs::hard_link(&tmp, path) {
        Ok(()) => true,
        Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(source) => {
            let _ = remove_file_if_exists(&tmp);
            return Err(ActivationStoreError::Io {
                op: "publish immutable JSON file",
                path: path.to_path_buf(),
                source,
            });
        }
    };
    remove_file_if_exists(&tmp)?;
    Ok(linked)
}

#[cfg(unix)]
fn replace_symlink_or_manifest(path: &Path, target: &Path) -> Result<(), ActivationStoreError> {
    use std::os::unix::fs::symlink;

    let tmp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    symlink(target, &tmp).map_err(|source| ActivationStoreError::Io {
        op: "create temporary symlink",
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| ActivationStoreError::Io {
        op: "commit symlink",
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

fn validate_runtime_root(runtime_root: &RuntimeRoot) -> Result<(), ActivationStoreError> {
    if !runtime_root.root.is_absolute() {
        return Err(ActivationStoreError::RelativeRuntimeRoot {
            path: runtime_root.root.clone(),
        });
    }
    if let Some(gc_root) = &runtime_root.gc_root {
        if !gc_root.is_absolute() {
            return Err(ActivationStoreError::RelativeGcRoot {
                path: gc_root.clone(),
            });
        }
    }
    Ok(())
}

/// Inspect without mutation; absence is acceptable for interrupted publication
/// and release. A foreign regular file or different link target is not ours.
fn inspect_gc_root(path: &Path, target: &Path) -> Result<(), ActivationStoreError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(ActivationStoreError::Io {
                op: "inspect existing GC root",
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if cfg!(not(unix)) || !metadata.file_type().is_symlink() {
        return Err(ActivationStoreError::UnsafeGcRoot {
            path: path.to_path_buf(),
        });
    }
    let existing = fs::read_link(path).map_err(|source| ActivationStoreError::Io {
        op: "read existing GC root",
        path: path.to_path_buf(),
        source,
    })?;
    if existing != target {
        return Err(ActivationStoreError::GcRootConflict {
            path: path.to_path_buf(),
            expected: target.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(unix)]
fn check_gc_root_publication(path: &Path, target: &Path) -> Result<(), ActivationStoreError> {
    inspect_gc_root(path, target)
}

#[cfg(not(unix))]
fn check_gc_root_publication(path: &Path, target: &Path) -> Result<(), ActivationStoreError> {
    // Unsupported publication must fail before publishing this component's
    // reference, and this implementation performs no filesystem mutation.
    ensure_gc_root(path, target).map(|_| ())
}

#[cfg(unix)]
/// Create the package-manager GC root owned by one obligation, or validate an
/// identical root left by a crash. Never replaces an existing path.
fn ensure_gc_root(path: &Path, target: &Path) -> Result<bool, ActivationStoreError> {
    use std::os::unix::fs::symlink;

    if let Some(parent) = path.parent() {
        create_dir_all(parent)?;
    }
    match symlink(target, path) {
        Ok(()) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata =
                fs::symlink_metadata(path).map_err(|source| ActivationStoreError::Io {
                    op: "inspect existing GC root",
                    path: path.to_path_buf(),
                    source,
                })?;
            if !metadata.file_type().is_symlink() {
                return Err(ActivationStoreError::UnsafeGcRoot {
                    path: path.to_path_buf(),
                });
            }
            let existing = fs::read_link(path).map_err(|source| ActivationStoreError::Io {
                op: "read existing GC root",
                path: path.to_path_buf(),
                source,
            })?;
            if existing != target {
                return Err(ActivationStoreError::GcRootConflict {
                    path: path.to_path_buf(),
                    expected: target.to_path_buf(),
                });
            }
            Ok(false)
        }
        Err(source) => Err(ActivationStoreError::Io {
            op: "create obligation GC root",
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(not(unix))]
fn ensure_gc_root(path: &Path, _target: &Path) -> Result<bool, ActivationStoreError> {
    Err(ActivationStoreError::Io {
        op: "create obligation GC root",
        path: path.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "package-manager GC roots are not supported on this platform",
        ),
    })
}

fn remove_gc_root_if_exists(path: &Path) -> Result<(), ActivationStoreError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(ActivationStoreError::Io {
                op: "inspect GC root",
                path: path.to_path_buf(),
                source,
            });
        }
    };

    if !metadata.file_type().is_symlink() {
        return Err(ActivationStoreError::UnsafeGcRoot {
            path: path.to_path_buf(),
        });
    }

    #[cfg(not(unix))]
    return Err(ActivationStoreError::UnsafeGcRoot {
        path: path.to_path_buf(),
    });
    #[cfg(unix)]
    remove_file_if_exists(path)
}

/// Compare the link itself, never its target: distinct registered links can
/// retain the same payload without sharing release ownership.
fn same_gc_link(left: &Path, right: &Path) -> Result<bool, ActivationStoreError> {
    if left == right {
        return Ok(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let inspect = |path: &Path| -> Result<Option<PathBuf>, ActivationStoreError> {
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(source) => {
                    return Err(ActivationStoreError::Io {
                        op: "identify GC root link",
                        path: path.to_path_buf(),
                        source,
                    });
                }
            };
            let parent = path.parent().ok_or_else(|| ActivationStoreError::UnsafeGcRoot {
                path: path.to_path_buf(),
            })?;
            let parent = canonicalize(parent)?;
            let mut aliases = Vec::new();
            for entry in read_dir(&parent)? {
                let entry = entry.map_err(|source| ActivationStoreError::Io {
                    op: "identify GC directory entry",
                    path: parent.clone(),
                    source,
                })?;
                if Some(entry.file_name().as_os_str()) == path.file_name() {
                    return Ok(Some(entry.path()));
                }
                let candidate = fs::symlink_metadata(entry.path()).map_err(|source| {
                    ActivationStoreError::Io {
                        op: "inspect GC directory entry",
                        path: entry.path(),
                        source,
                    }
                })?;
                if (candidate.dev(), candidate.ino()) == (metadata.dev(), metadata.ino()) {
                    aliases.push(entry.path());
                }
            }
            // Case-insensitive filesystems may resolve a spelling not returned
            // by read_dir. An ambiguous hard-linked alias retains ownership by
            // failing closed instead of conflating distinct unlink targets.
            if aliases.len() == 1 {
                return Ok(aliases.pop());
            }
            Err(ActivationStoreError::UnsafeGcRoot {
                path: path.to_path_buf(),
            })
        };
        let left = inspect(left)?;
        Ok(left.is_some() && left == inspect(right)?)
    }
    // Non-Unix publication/removal of package-manager roots is unsupported.
    #[cfg(not(unix))]
    Ok(false)
}

fn remove_file_if_exists(path: &Path) -> Result<(), ActivationStoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ActivationStoreError::Io {
            op: "remove file",
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn validate_reference_id(reference_id: &str) -> Result<(), ActivationStoreError> {
    if !is_portable_component(reference_id) {
        return Err(ActivationStoreError::InvalidReferenceId(
            reference_id.to_owned(),
        ));
    }
    Ok(())
}

fn deserialize_reference_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    validate_reference_id(&value).map_err(serde::de::Error::custom)?;
    Ok(value)
}

/// IDs cross platform boundaries in manifests, so Unix's Path::components is
/// insufficient: Windows prefixes replace joined paths, and DOS devices/ADS
/// and trailing dots/spaces do not identify ordinary distinct child names.
/// https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file
/// https://doc.rust-lang.org/std/path/struct.PathBuf.html#method.push
fn is_portable_component(value: &str) -> bool {
    if value.is_empty()
        || value.ends_with(['.', ' '])
        || value.chars().any(|c| {
            c <= '\u{1f}' || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let stem = value.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn canonicalize(path: &Path) -> Result<PathBuf, ActivationStoreError> {
    path.canonicalize().map_err(|source| ActivationStoreError::Io {
        op: "resolve managed path",
        path: path.to_path_buf(),
        source,
    })
}

fn resolve_reference_root(path: &Path) -> Result<PathBuf, ActivationStoreError> {
    match path.canonicalize() {
        Ok(canonical) => Ok(canonical),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or_else(|| ActivationStoreError::UnsafeManagedPath {
                path: path.to_path_buf(),
            })?;
            let name = path.file_name().ok_or_else(|| ActivationStoreError::UnsafeManagedPath {
                path: path.to_path_buf(),
            })?;
            Ok(resolve_reference_root(parent)?.join(name))
        }
        Err(source) => Err(ActivationStoreError::Io {
            op: "resolve referenced runtime root",
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn is_redirect(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions, not only symlinks.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn session_obligation_binding_matches(left: &LiveReference, right: &LiveReference) -> bool {
    left.schema_version == right.schema_version
        && left.reference_id == right.reference_id
        && left.kind == LiveReferenceKind::SessionObligation
        && right.kind == LiveReferenceKind::SessionObligation
        && left.pid.is_none()
        && right.pid.is_none()
        && left.runtime_root == right.runtime_root
        && left.metadata.len() == 8
        && right.metadata.len() == 8
        && [
            "session_id",
            "obligation_id",
            "launch_capsule_revision",
            "payload_identity",
            "payload_version",
            "obligation_lifetime",
            "release_authority_digest",
        ]
        .into_iter()
        .all(|key| left.metadata.get(key) == right.metadata.get(key))
        && left.metadata.contains_key("pinned_execution_epoch")
        && right.metadata.contains_key("pinned_execution_epoch")
        && left
            .metadata
            .get("pinned_execution_epoch")
            .and_then(|value| value.parse::<u64>().ok())
            .is_some()
        && right
            .metadata
            .get("pinned_execution_epoch")
            .and_then(|value| value.parse::<u64>().ok())
            .is_some()
}

fn unix_seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn absolute_path(path: PathBuf) -> Result<PathBuf, ActivationStoreError> {
    if path.is_absolute() {
        return Ok(path);
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|source| ActivationStoreError::Io {
            op: "resolve current directory",
            path: PathBuf::from("."),
            source,
        })
}

fn roots_overlap(candidate: &Path, referenced: &Path) -> bool {
    let candidate = canonical_or_absolute(candidate);
    let referenced = canonical_or_absolute(referenced);
    referenced.starts_with(&candidate) || candidate.starts_with(&referenced)
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    let absolute = absolute_path(path.to_path_buf()).unwrap_or_else(|_| path.to_path_buf());
    canonicalize_existing_ancestor(&absolute)
}

fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }

    let mut ancestor = path;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(file_name) = ancestor.file_name() else {
            return path.to_path_buf();
        };
        suffix.push(file_name.to_os_string());
        let Some(parent) = ancestor.parent() else {
            return path.to_path_buf();
        };
        ancestor = parent;
    }

    let mut canonical = ancestor.canonicalize().unwrap_or_else(|_| ancestor.to_path_buf());
    for component in suffix.iter().rev() {
        canonical.push(component);
    }
    canonical
}

#[cfg(target_os = "linux")]
fn collect_linux_process_file_references_under_root(
    pid: u32,
    root: &Path,
) -> Result<Vec<ProcessFileReference>, ActivationStoreError> {
    let root = canonical_or_absolute(root);
    let proc_dir = PathBuf::from("/proc").join(pid.to_string());
    let mut references = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    let exe_path = proc_dir.join("exe");
    let exe = fs::read_link(&exe_path).map_err(|source| ActivationStoreError::Io {
        op: "read process executable link",
        path: exe_path.clone(),
        source,
    })?;
    if path_is_under_root(&exe, &root)
        && seen.insert((ProcessFileReferenceKind::Executable, exe.clone()))
    {
        references.push(ProcessFileReference {
            pid,
            kind: ProcessFileReferenceKind::Executable,
            path: exe,
        });
    }

    let maps_path = proc_dir.join("maps");
    let maps = fs::read_to_string(&maps_path).map_err(|source| ActivationStoreError::Io {
        op: "read process maps",
        path: maps_path.clone(),
        source,
    })?;
    for line in maps.lines() {
        let Some(path) = parse_linux_maps_path(line) else {
            continue;
        };
        if !path_is_under_root(&path, &root) {
            continue;
        }
        if seen.insert((ProcessFileReferenceKind::MappedFile, path.clone())) {
            references.push(ProcessFileReference {
                pid,
                kind: ProcessFileReferenceKind::MappedFile,
                path,
            });
        }
    }

    references.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| format!("{:?}", left.kind).cmp(&format!("{:?}", right.kind)))
    });
    Ok(references)
}

#[cfg(target_os = "linux")]
fn parse_linux_maps_path(line: &str) -> Option<PathBuf> {
    let mut fields = line.split_whitespace();
    for _ in 0..5 {
        fields.next()?;
    }
    let pathname = fields.collect::<Vec<_>>().join(" ");
    if pathname.is_empty() || !pathname.starts_with('/') {
        return None;
    }
    let pathname = pathname.strip_suffix(" (deleted)").unwrap_or(pathname.as_str());
    Some(PathBuf::from(pathname))
}

#[cfg(target_os = "linux")]
fn path_is_under_root(path: &Path, root: &Path) -> bool {
    canonical_or_absolute(path).starts_with(root)
}
