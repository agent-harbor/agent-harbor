// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The EX18 **atomic installed-store / config-fragment transaction**.
//!
//! An install moves two pieces of durable state that must never disagree: the
//! Extra's byte tree in the installed store, and the `extras` configuration
//! fragment that records the revision, the approvals that were used, the
//! resolved per-part state and the update policy. This module moves them
//! together.
//!
//! # Guarantees
//!
//! - **One artifact.** Every installed byte comes from a single
//!   [`VerifiedArtifact`] snapshot, materialized into a private staging
//!   directory. The live tree is *replaced by rename*, never written into, so a
//!   tree that mixes files from two Extra versions cannot be produced.
//! - **All or nothing.** The fragment is committed only after the store rename
//!   succeeds; a failure at any earlier point leaves both sides untouched, and a
//!   failure of the fragment commit rolls the store back.
//! - **No orphan grants.** Approvals and per-plugin policies are pruned to the
//!   parts this revision actually contains, inside the same commit.
//! - **Honest failure.** A part whose *required* grant is missing is installed
//!   and recorded as `grant-blocked`; it is not skipped, and the other parts of
//!   the same Extra keep their honest state. An optional facility that was not
//!   approved is simply absent from the effective envelope.
//! - **Crash recovery.** A journal describes the in-flight move and the intended
//!   fragment, so [`recover_interrupted_installs`] can complete or undo an
//!   interrupted transaction deterministically.
//!
//! Installation is a management-plane operation. Nothing here launches a
//! runtime, and `Granted` never means "loaded": the runtime projection and the
//! broker re-check are a later EX18 slice.
//!
//! See [Extras](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extras.md#capability-bearing-parts-and-grants).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as J};

use crate::capability::CapabilitySubject;
use crate::grants::{
    GrantError, PartGrantState, RepositoryNarrowing, ResolvedPart, RuntimeSupport, TrustedGrants,
    effective_update_policy, resolve_part, write_installed, write_part_states,
};
use crate::market::VerifiedArtifact;
use crate::provenance::{ExtraProvenance, InstallSource};
use crate::update_policy::{CheckStatus, HardCheck, PartKey, UpdatePolicy};

/// Scratch directory for in-flight transactions, inside the store root so every
/// rename stays on one filesystem (a cross-device rename is not atomic).
const WORK_DIR: &str = ".ah-install";

/// One configuration fragment layer: the `extras`-rooted document plus its
/// `enforced` pins array, exactly the pair [`crate::fragment::ExtrasFragment`]
/// produces and the CFG3 `config_fragments` store persists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FragmentDocument {
    /// The `extras`-rooted document.
    pub document: J,
    /// Non-overridable pins (dotted key paths).
    pub enforced: Vec<String>,
}

impl Default for FragmentDocument {
    fn default() -> Self {
        Self {
            document: J::Object(Map::from_iter([(
                "extras".to_string(),
                J::Object(Map::new()),
            )])),
            enforced: Vec::new(),
        }
    }
}

/// Durable home of one trusted scope's `extras` fragment.
///
/// `commit` MUST replace the whole document atomically. This trait is the seam
/// the later CLI/REST slice implements against the CFG3 `config_fragments`
/// table; the filesystem implementation below is what a single-machine install
/// uses.
pub trait FragmentStore {
    /// Read the current fragment, or the empty default when none exists.
    fn load(&self) -> Result<FragmentDocument, InstallError>;
    /// Atomically replace the stored fragment with `next`.
    fn commit(&self, next: &FragmentDocument) -> Result<(), InstallError>;
}

/// A [`FragmentStore`] backed by one JSON file, replaced by rename.
pub struct FileFragmentStore {
    path: PathBuf,
}

impl FileFragmentStore {
    /// A store persisting to `path`. The parent directory is created on commit.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The backing file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl FragmentStore for FileFragmentStore {
    fn load(&self) -> Result<FragmentDocument, InstallError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                InstallError::Fragment(format!(
                    "malformed extras fragment at {}: {error}",
                    self.path.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(FragmentDocument::default())
            }
            Err(source) => Err(InstallError::Io {
                context: format!("read extras fragment {}", self.path.display()),
                source,
            }),
        }
    }

    fn commit(&self, next: &FragmentDocument) -> Result<(), InstallError> {
        let parent = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent).map_err(|source| InstallError::Io {
            context: format!("create fragment directory {}", parent.display()),
            source,
        })?;
        let bytes = serde_json::to_vec_pretty(next).map_err(|error| {
            InstallError::Fragment(format!("serialize extras fragment: {error}"))
        })?;
        // Write-then-rename: a reader sees either the whole previous document or
        // the whole next one, never a truncated file.
        let temporary = tempfile::Builder::new()
            .prefix(".extras-fragment-")
            .tempfile_in(parent)
            .map_err(|source| InstallError::Io {
                context: format!("stage extras fragment in {}", parent.display()),
                source,
            })?;
        let mut temporary = temporary;
        let write = (|| -> std::io::Result<()> {
            let file = temporary.as_file_mut();
            file.write_all(&bytes)?;
            file.sync_all()
        })();
        write.map_err(|source| InstallError::Io {
            context: "write staged extras fragment".to_string(),
            source,
        })?;
        temporary.persist(&self.path).map_err(|error| InstallError::Io {
            context: format!("replace extras fragment {}", self.path.display()),
            source: error.error,
        })?;
        Ok(())
    }
}

/// Everything one atomic install needs. Each authority term is supplied
/// separately and none of them can substitute for another.
pub struct InstallRequest<'a> {
    /// Immutable verified evidence for exactly the bytes to install.
    pub artifact: &'a VerifiedArtifact,
    /// Installed-store root (`$AH_HOME/extras` in production).
    pub store_root: &'a Path,
    /// Owner-scope fragment this transaction commits into.
    pub fragment: &'a dyn FragmentStore,
    /// Owner approvals. An absent record denies the part.
    pub owner: &'a TrustedGrants,
    /// Administrator ceiling. An absent record imposes no constraint.
    pub admin: &'a TrustedGrants,
    /// Repository input; may narrow or select, never approve or widen.
    pub repository: &'a RepositoryNarrowing,
    /// What each runtime declares it can confine. Absent means unsupported.
    pub runtime: &'a RuntimeSupport,
    /// Fresh activation checks. Anything other than `Passed` refuses the
    /// install; an omitted check is `Unchecked`, which is never a pass.
    pub checks: &'a BTreeMap<HardCheck, CheckStatus>,
}

/// The committed result of an install.
#[derive(Clone, Debug)]
pub struct InstallOutcome {
    /// Extra name.
    pub extra: String,
    /// Installed version string.
    pub version: String,
    /// Installed revision (verified content hash) every grant is bound to.
    pub revision: String,
    /// Account authenticated by the v2 publication signature.
    pub publisher: String,
    /// Resolved state of every capability-bearing part, in registry order.
    pub parts: Vec<ResolvedPart>,
    /// Effective package default update policy after the administrator ceiling.
    pub package_policy: UpdatePolicy,
    /// The live store directory the artifact now occupies.
    pub store_dir: PathBuf,
}

impl InstallOutcome {
    /// Parts installed but not loadable because a required grant is missing.
    pub fn grant_blocked(&self) -> Vec<&ResolvedPart> {
        self.parts.iter().filter(|p| p.state == PartGrantState::GrantBlocked).collect()
    }
}

/// Install one verified Extra, moving the store and the fragment together.
///
/// Every validation that can refuse the whole artifact happens before a single
/// byte is written. After that the commit is a rename sequence with a journal;
/// see the module documentation for the exact failure behaviour.
pub fn install_verified_extra(request: InstallRequest<'_>) -> Result<InstallOutcome, InstallError> {
    let artifact = request.artifact;
    let name = artifact.identity().name.clone();
    let revision = artifact.revision().to_string();

    // 1. Authentication. A legacy v1 artifact carries only a registry-selected
    //    label, which EX18c established must not become account-bound consent.
    let publisher = artifact
        .authenticated_publisher_id()
        .ok_or_else(|| InstallError::UnauthenticatedPublisher(name.clone()))?
        .to_string();

    // 2. Current activation checks. Omission is never a pass.
    for check in HardCheck::ALL {
        let status = request.checks.get(&check).copied().unwrap_or_default();
        if status != CheckStatus::Passed {
            return Err(InstallError::HardCheck { check, status });
        }
    }

    // 3. Derive the signed request of every capability-bearing part. A part that
    //    cannot be addressed by a grant aborts the install rather than being
    //    installed ungated.
    let envelopes = artifact
        .part_envelopes()
        .map_err(|error| InstallError::Derivation(format!("{error:#}")))?;

    let mut installed: BTreeMap<PartKey, CapabilitySubject> = BTreeMap::new();
    for envelope in &envelopes {
        let subject = envelope.subject();
        let part = PartKey {
            part_type: subject.part_type(),
            part_id: subject.part_id().to_string(),
        };
        if installed.insert(part.clone(), subject.clone()).is_some() {
            return Err(InstallError::DuplicatePart(part.part_id));
        }
    }
    for grant in request.owner.grants().values() {
        if grant.subject().extra() != name {
            return Err(InstallError::ForeignGrant {
                extra: name.clone(),
                subject_extra: grant.subject().extra().to_string(),
            });
        }
    }

    // 4. Resolve every part. This is pure; nothing is written yet.
    let mut parts = Vec::with_capacity(envelopes.len());
    for envelope in &envelopes {
        parts.push(resolve_part(
            envelope,
            &revision,
            request.owner,
            request.admin,
            request.repository,
            request.runtime,
        )?);
    }
    let package_policy = effective_update_policy(None, request.owner, request.admin);

    // 5. Build the next fragment. Approvals are pruned to what this revision
    //    actually contains, so the commit cannot record a grant for a part that
    //    did not install.
    let mut next = request.fragment.load()?;
    let mut pruned = request.owner.clone();
    pruned.retain_installed(&installed);
    pruned.write_into(&mut next.document, &mut next.enforced, &name);
    write_installed(
        &mut next.document,
        &mut next.enforced,
        &name,
        &serde_json::json!({
            "version": artifact.identity().version,
            "revision": revision,
            "publisher": publisher,
            "publisher-key": artifact.publisher_key(),
            "version-identity": artifact.identity().to_string(),
        }),
    );
    write_part_states(&mut next.document, &mut next.enforced, &name, &parts);

    // 6. Commit the store and the fragment together.
    let store_dir = commit(&name, artifact, &publisher, request, &next)?;

    Ok(InstallOutcome {
        extra: name,
        version: artifact.identity().version.clone(),
        revision,
        publisher,
        parts,
        package_policy,
        store_dir,
    })
}

/// The rename sequence. Returns the live store directory on success.
fn commit(
    name: &str,
    artifact: &VerifiedArtifact,
    publisher: &str,
    request: InstallRequest<'_>,
    next: &FragmentDocument,
) -> Result<PathBuf, InstallError> {
    let work = request.store_root.join(WORK_DIR);
    create_dir_all(&work)?;
    let nonce = reserve(&work)?;
    let staging = work.join(format!("{nonce}.staging"));
    let backup = work.join(format!("{nonce}.backup"));
    let journal_path = work.join(format!("{nonce}.journal"));
    let live = request.store_root.join(name);

    // Materialize only captured bytes, into a private directory. Failure here
    // touches neither the live tree nor the fragment.
    let staged = (|| -> Result<(), InstallError> {
        artifact.materialize(&staging).map_err(|error| {
            InstallError::Derivation(format!("materialize verified artifact: {error:#}"))
        })?;
        ExtraProvenance::known_publisher(
            InstallSource::Marketplace,
            publisher,
            artifact.identity().to_string(),
        )
        .write_to_store_dir(&staging)
        .map_err(|error| InstallError::Derivation(format!("record provenance: {error:#}")))
    })();
    if let Err(error) = staged {
        remove_dir(&staging);
        remove_file(&journal_path);
        return Err(error);
    }

    let journal = PendingInstall {
        extra: name.to_string(),
        live: live.clone(),
        staging: staging.clone(),
        backup: backup.clone(),
        fragment: next.clone(),
    };
    if let Err(error) = journal.write(&journal_path) {
        remove_dir(&staging);
        return Err(error);
    }

    // Move the previous tree aside, then rename the new one into place. Rename
    // is the commit marker for the store: no partially copied tree is ever
    // reachable under the live name, and no two versions can share it.
    let had_previous = live.exists();
    if had_previous {
        if let Err(source) = std::fs::rename(&live, &backup) {
            remove_dir(&staging);
            remove_file(&journal_path);
            return Err(InstallError::Io {
                context: format!("move previous install aside from {}", live.display()),
                source,
            });
        }
    }
    if let Err(source) = std::fs::rename(&staging, &live) {
        let restore = if had_previous {
            std::fs::rename(&backup, &live)
        } else {
            Ok(())
        };
        let failure = InstallError::Io {
            context: format!("install staged tree into {}", live.display()),
            source,
        };
        return Err(unwind(
            restore,
            name,
            &journal_path,
            failure,
            &[&staging, &backup],
        ));
    }

    // The fragment commit is the transaction's commit point. If it fails, the
    // store goes back exactly as it was.
    if let Err(failure) = request.fragment.commit(next) {
        let restore = std::fs::rename(&live, &staging).and_then(|()| {
            if had_previous {
                std::fs::rename(&backup, &live)
            } else {
                Ok(())
            }
        });
        return Err(unwind(
            restore,
            name,
            &journal_path,
            failure,
            &[&staging, &backup],
        ));
    }

    remove_file(&journal_path);
    remove_dir(&backup);
    remove_dir(&staging);
    Ok(live)
}

/// Report the original failure when rollback succeeded, or an explicit
/// unrecovered error naming the journal when it did not.
fn unwind(
    restore: std::io::Result<()>,
    extra: &str,
    journal: &Path,
    failure: InstallError,
    scratch: &[&Path],
) -> InstallError {
    match restore {
        Ok(()) => {
            remove_file(journal);
            for path in scratch {
                remove_dir(path);
            }
            failure
        }
        Err(source) => InstallError::Unrecovered {
            extra: extra.to_string(),
            journal: journal.to_path_buf(),
            detail: format!("{failure}; rollback also failed: {source}"),
        },
    }
}

/// Enumerate the interrupted transactions recorded under `store_root`, each
/// with the path of its journal. An empty result means the store and the
/// fragment are not mid-transaction.
pub fn pending_installs(store_root: &Path) -> Result<Vec<(PathBuf, PendingInstall)>, InstallError> {
    let work = store_root.join(WORK_DIR);
    let entries = match std::fs::read_dir(&work) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(InstallError::Io {
                context: format!("scan install journals in {}", work.display()),
                source,
            });
        }
    };
    let mut journals: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "journal"))
        .collect();
    journals.sort();
    journals
        .into_iter()
        .map(|path| PendingInstall::read(&path).map(|journal| (path, journal)))
        .collect()
}

/// Complete or undo every interrupted transaction under `store_root`.
///
/// The decision is unambiguous because the journal records the intended
/// fragment: once the new tree is live the transaction rolls **forward** by
/// re-committing that document (a full-document replace, hence idempotent);
/// before that point it rolls back. Returns the Extra names that were recovered.
pub fn recover_interrupted_installs(
    store_root: &Path,
    fragment: &dyn FragmentStore,
) -> Result<Vec<String>, InstallError> {
    let mut recovered = Vec::new();
    for (path, journal) in pending_installs(store_root)? {
        if journal.backup.is_dir() && journal.live.is_dir() {
            // The store already moved; finish the transaction.
            fragment.commit(&journal.fragment)?;
            remove_dir(&journal.backup);
        } else if journal.backup.is_dir() {
            // The previous tree was moved aside but the new one never landed.
            std::fs::rename(&journal.backup, &journal.live).map_err(|source| InstallError::Io {
                context: format!("restore previous install to {}", journal.live.display()),
                source,
            })?;
        }
        remove_dir(&journal.staging);
        remove_file(&path);
        recovered.push(journal.extra);
    }
    Ok(recovered)
}

/// Durable description of an in-flight transaction.
///
/// Public because recovery is an operator-facing concern: a diagnostic command
/// must be able to enumerate what a crashed install left behind
/// ([`pending_installs`]) before deciding to complete it
/// ([`recover_interrupted_installs`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingInstall {
    /// Extra the transaction belongs to.
    pub extra: String,
    /// Live store directory the transaction installs into.
    pub live: PathBuf,
    /// Staging directory holding the fully materialized new tree.
    pub staging: PathBuf,
    /// Directory the previous tree was moved aside to, if there was one.
    pub backup: PathBuf,
    /// The fragment the transaction intends to commit. Recorded so a
    /// transaction whose store move already landed can roll forward.
    pub fragment: FragmentDocument,
}

impl PendingInstall {
    fn write(&self, path: &Path) -> Result<(), InstallError> {
        let bytes = serde_json::to_vec(self).map_err(|error| {
            InstallError::Fragment(format!("serialize install journal: {error}"))
        })?;
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(path)?;
            file.write_all(&bytes)?;
            file.sync_all()
        })();
        write.map_err(|source| InstallError::Io {
            context: format!("write install journal {}", path.display()),
            source,
        })
    }

    fn read(path: &Path) -> Result<Self, InstallError> {
        let bytes = std::fs::read(path).map_err(|source| InstallError::Io {
            context: format!("read install journal {}", path.display()),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|error| {
            InstallError::Fragment(format!(
                "malformed install journal {}: {error}",
                path.display()
            ))
        })
    }
}

/// Reserve a unique transaction id by creating its marker directory with
/// `create_dir` — an atomic no-clobber reservation, not an exists check.
fn reserve(work: &Path) -> Result<String, InstallError> {
    let mut last = None;
    for attempt in 0..64u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let nonce = format!("{}-{nanos:x}-{attempt:x}", std::process::id());
        match std::fs::create_dir(work.join(format!("{nonce}.staging"))) {
            Ok(()) => return Ok(nonce),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(source) => last = Some(source),
        }
    }
    Err(InstallError::Io {
        context: format!("reserve an install transaction in {}", work.display()),
        source: last.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "no free install transaction id",
            )
        }),
    })
}

fn create_dir_all(path: &Path) -> Result<(), InstallError> {
    std::fs::create_dir_all(path).map_err(|source| InstallError::Io {
        context: format!("create {}", path.display()),
        source,
    })
}

/// Best-effort scratch cleanup. A leftover directory under the private work
/// directory is inert; it must never mask the error that is being reported.
fn remove_dir(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

fn remove_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Install failures. None of these can be confused with a successful install.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The artifact carries only a legacy signature, which authenticates the
    /// key tuple but not the publisher account, so it cannot seed grants.
    #[error(
        "Extra '{0}' was not published with an account-authenticated signature; a legacy \
         artifact cannot seed account-bound capability grants"
    )]
    UnauthenticatedPublisher(String),
    /// A required activation check did not pass at install time.
    #[error("activation check {check:?} is {status:?}; installation is refused")]
    HardCheck {
        /// The failed or unchecked constraint.
        check: HardCheck,
        /// Its fresh status.
        status: CheckStatus,
    },
    /// Two declarations claim the same typed part identity.
    #[error("duplicate capability-bearing part identity '{0}'")]
    DuplicatePart(String),
    /// An approval names a different Extra than the one being installed.
    #[error("owner approval for Extra '{subject_extra}' cannot be applied to '{extra}'")]
    ForeignGrant {
        /// Extra being installed.
        extra: String,
        /// Extra the stray approval belongs to.
        subject_extra: String,
    },
    /// Grant persistence/authority failure, including the repository invariant.
    #[error(transparent)]
    Grant(#[from] GrantError),
    /// Request derivation or byte materialization failed.
    #[error("{0}")]
    Derivation(String),
    /// The fragment store refused to load or commit.
    #[error("extras fragment: {0}")]
    Fragment(String),
    /// Filesystem failure, with the operation that attempted it.
    #[error("{context}: {source}")]
    Io {
        /// Operation being performed.
        context: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The transaction failed AND could not be rolled back. The journal is
    /// retained deliberately: [`recover_interrupted_installs`] completes it.
    #[error(
        "install of '{extra}' failed and could not be rolled back automatically; the journal at \
         {journal} describes the pending transaction: {detail}"
    )]
    Unrecovered {
        /// Extra whose transaction is pending.
        extra: String,
        /// Retained journal path.
        journal: PathBuf,
        /// Original failure plus the rollback failure.
        detail: String,
    },
}

/// Read back the persisted per-part states for `extra` from a fragment
/// document, so a consumer (or a test) inspects exactly what was committed
/// rather than re-deriving it.
pub fn installed_part_states(document: &J, extra: &str) -> BTreeMap<PartKey, PartGrantState> {
    let mut states = BTreeMap::new();
    let Some(parts) = document
        .get("extras")
        .and_then(|e| e.get(extra))
        .and_then(|e| e.get(crate::grants::PARTS_KEY))
        .and_then(|e| e.as_object())
    else {
        return states;
    };
    for (part_type, inner) in parts {
        let Ok(part_type) = serde_json::from_value(J::String(part_type.clone())) else {
            continue;
        };
        for (part_id, record) in inner.as_object().into_iter().flatten() {
            if let Some(state) =
                record.get("state").and_then(|s| serde_json::from_value(s.clone()).ok())
            {
                states.insert(
                    PartKey {
                        part_type,
                        part_id: part_id.clone(),
                    },
                    state,
                );
            }
        }
    }
    states
}

/// Every capability atom the fragment records as effective for `extra`.
pub fn installed_effective_atoms(document: &J, extra: &str) -> BTreeSet<String> {
    let mut atoms = BTreeSet::new();
    let Some(parts) = document
        .get("extras")
        .and_then(|e| e.get(extra))
        .and_then(|e| e.get(crate::grants::PARTS_KEY))
        .and_then(|e| e.as_object())
    else {
        return atoms;
    };
    for inner in parts.values() {
        for record in inner.as_object().into_iter().flatten().map(|(_, v)| v) {
            for atom in record.get("effective").and_then(|e| e.as_array()).into_iter().flatten() {
                atoms.insert(atom.to_string());
            }
        }
    }
    atoms
}
