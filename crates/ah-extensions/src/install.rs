// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The EX18 **atomic installed-store / config-fragment transaction**.
//!
//! An install moves two pieces of durable state that must never disagree: the
//! Extension's byte tree in the installed store, and the `extras` configuration
//! fragment that records the revision, the approvals that were used, the
//! resolved per-part state and the update policy. This module moves them
//! together.
//!
//! # Guarantees
//!
//! - **One artifact.** Every installed byte comes from a single
//!   [`VerifiedArtifact`] snapshot, materialized into a private staging
//!   directory. The live tree is *replaced by rename*, never written into, so a
//!   tree that mixes files from two Extension versions cannot be produced.
//! - **All or nothing.** The fragment is committed only after the store rename
//!   succeeds; a failure at any earlier point leaves both sides untouched, and a
//!   failure of the fragment commit rolls the store back.
//! - **No orphan grants.** Approvals and per-plugin policies are pruned to the
//!   parts this revision actually contains, inside the same commit.
//! - **Honest failure.** A part whose *required* grant is missing is installed
//!   and recorded as `grant-blocked`; it is not skipped, and the other parts of
//!   the same Extension keep their honest state. An optional facility that was not
//!   approved is simply absent from the effective envelope.
//! - **Crash recovery.** A journal describes the in-flight move and the intended
//!   fragment, so [`recover_interrupted_installs`] can complete or undo an
//!   interrupted transaction deterministically. The decision is **total**: every
//!   durable state the sequence below can leave behind maps to exactly one
//!   outcome, and the ones it cannot produce map to a fail-closed outcome rather
//!   than to a fall-through. See [`recover_interrupted_installs`] for the table.
//! - **No lost grant record.** The fragment half is an optimistic
//!   compare-and-swap on [`FragmentGeneration`], so two concurrent installs of
//!   different Extensions cannot erase each other's `installed` / `grants` / `parts`
//!   records. The loser is refused with [`InstallError::FragmentConflict`] and
//!   its store move is rolled back.
//!
//! Every failure mode in this module errs toward recording **fewer** grants. A
//! recovery that cannot prove the new tree became live refuses to commit the
//! approvals that went with it; it never commits approvals for a tree that is
//! not installed.
//!
//! Installation is a management-plane operation. Nothing here launches a
//! runtime, and `Granted` never means "loaded": what a running part may actually
//! do is re-derived from the record this transaction commits, at every use, by
//! [`crate::runtime_grant_projection`]. A `Granted` row is therefore an upper
//! bound on later authority, never a standing permission.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#capability-bearing-parts-and-grants).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as J};

use crate::capability::CapabilitySubject;
use crate::grants::{
    GrantError, PartGrantState, RepositoryNarrowing, ResolvedPart, RuntimeSupport, TrustedGrants,
    TrustedScope, effective_update_policy, resolve_part, write_installed, write_part_states,
};
use crate::market::VerifiedArtifact;
use crate::provenance::{ExtensionProvenance, InstallSource};
use crate::replacement::{InstalledTree, ReleaseFacts};
use crate::update_policy::{CheckStatus, HardCheck, PartKey, UpdatePolicy};

/// Scratch directory for in-flight transactions, inside the store root so every
/// rename stays on one filesystem (a cross-device rename is not atomic).
const WORK_DIR: &str = ".ah-install";

/// Suffix of the temporary file a journal is written to before it is renamed
/// into place. Its extension is deliberately not `journal`, so a half-written
/// journal is never enumerated by [`pending_installs`].
const JOURNAL_TEMP_SUFFIX: &str = ".journal.writing";

/// How long [`FileFragmentStore::commit`] waits for the exclusive fragment lock
/// before refusing. Bounded on purpose: an install must fail closed rather than
/// block forever behind a wedged peer.
const FRAGMENT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// How many times recovery re-reads and re-applies a fragment whose generation
/// moved underneath it before giving up and reporting the journal unresolved.
/// Bounded so a pathologically busy store cannot spin forever.
const RECOVERY_CAS_ATTEMPTS: u32 = 8;

/// One configuration fragment layer: the `extras`-rooted document plus its
/// `enforced` pins array, exactly the pair [`crate::fragment::ExtensionsFragment`]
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
                "extensions".to_string(),
                J::Object(Map::new()),
            )])),
            enforced: Vec::new(),
        }
    }
}

/// Optimistic-concurrency token for one stored fragment.
///
/// Monotonically increasing; [`FragmentGeneration::INITIAL`] is the value of a
/// store that has never been committed to. A caller reads a generation with the
/// document and hands it back to [`FragmentStore::commit`], which refuses the
/// write if the store has moved on. This is what stops two concurrent installs
/// of *different* Extensions from erasing each other's grant records — see
/// [`InstallError::FragmentConflict`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FragmentGeneration(u64);

impl FragmentGeneration {
    /// The generation of a store with no committed document.
    pub const INITIAL: Self = Self(0);

    /// The generation a commit on top of `self` produces.
    pub fn next(self) -> Self {
        // Saturating rather than wrapping: a wrap would let a very old reader's
        // stale generation compare equal again, which is the one thing this
        // token exists to prevent.
        Self(self.0.saturating_add(1))
    }

    /// The raw counter, for diagnostics and for store backends that persist it
    /// in their own column.
    pub fn get(self) -> u64 {
        self.0
    }

    /// Reconstruct a generation read back from a store backend.
    pub fn from_raw(value: u64) -> Self {
        Self(value)
    }
}

impl fmt::Display for FragmentGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A fragment read together with the generation it was read at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFragment {
    /// Generation the document was read at; hand this back to
    /// [`FragmentStore::commit`].
    pub generation: FragmentGeneration,
    /// The document itself.
    pub fragment: FragmentDocument,
}

/// Durable home of one trusted scope's `extensions` fragment.
///
/// `commit` MUST replace the whole document atomically **and** MUST refuse the
/// write when the store's current generation is not `expected`. The
/// compare-and-swap is part of the contract rather than an implementation
/// detail because this trait is the seam the later CLI/REST slice implements
/// against the CFG3 `config_fragments` table, where the natural implementation
/// is `UPDATE … WHERE generation = $expected`. A store-root file lock was the
/// alternative; it was rejected because it does not generalise to a shared,
/// multi-machine backend and because a crashed lock holder needs a staleness
/// heuristic, whereas a failed CAS is wait-free, cannot deadlock, and fails
/// closed with an explicit error.
pub trait FragmentStore {
    /// Read the current fragment and its generation, or the empty default at
    /// [`FragmentGeneration::INITIAL`] when none exists.
    fn load(&self) -> Result<LoadedFragment, InstallError>;
    /// Atomically replace the stored fragment with `next`, but only if the
    /// store is still at `expected`.
    ///
    /// Implementations MUST return [`InstallError::FragmentConflict`] rather
    /// than overwriting when the generation has moved: a silently lost commit
    /// leaves an installed tree with no recorded authority.
    fn commit(
        &self,
        expected: FragmentGeneration,
        next: &FragmentDocument,
    ) -> Result<(), InstallError>;

    /// The install records (each the `installed` object of an
    /// `extensions.<extension>` entry) that the **other** owners of the same
    /// installed store hold for `extension`: on a host where several tenants'
    /// fragments share one store root, every other tenant's record of the
    /// name. The install transaction holds the incoming release to each of
    /// them, together with the installed tree and this store's own record,
    /// under the Extension's write lock (SEC-635): a write replaces the tree all
    /// of them run.
    ///
    /// A store no other owner shares has none, which is the default. A record
    /// that cannot be read must be an error, never skipped: skipping it would
    /// replace a tree that owner runs without comparing against it.
    fn shared_install_records(&self, extension: &str) -> Result<Vec<J>, InstallError> {
        let _ = extension;
        Ok(Vec::new())
    }
}

/// A [`FragmentStore`] backed by one JSON file, replaced by rename.
///
/// The compare-and-swap is made atomic with an exclusive, kernel-held advisory
/// lock on a sibling `.lock` file, taken **only** for the duration of the
/// read-verify-write inside [`FragmentStore::commit`]. Because the lock is held
/// by the OS it is released when the holder exits for any reason, so a crashed
/// installer cannot leave a lock that blocks recovery; because it is never held
/// across another acquisition, and the one other lock this crate takes (an
/// Extension's write lock, [`crate::store_lock`]) is always taken before it,
/// there is no lock order to violate; and because acquisition is bounded by
/// [`FRAGMENT_LOCK_TIMEOUT`] a wedged peer produces an explicit
/// [`InstallError::FragmentLocked`] instead of an indefinite hang.
pub struct FileFragmentStore {
    path: PathBuf,
}

/// On-disk shape: the document plus the generation it was written at. A file
/// written before generations existed reads back as
/// [`FragmentGeneration::INITIAL`], which is also what an absent file reports,
/// so the first CAS against it succeeds exactly once.
#[derive(Serialize, Deserialize)]
struct StoredFragment {
    #[serde(default)]
    generation: FragmentGeneration,
    #[serde(flatten)]
    fragment: FragmentDocument,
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

    /// Path of the advisory lock guarding this store's compare-and-swap.
    fn lock_path(&self) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_else(|| std::ffi::OsString::from("extras-fragment"));
        name.push(".lock");
        self.path.with_file_name(name)
    }

    /// Read the stored document without taking the lock. Callers that intend to
    /// write must hold the lock across this read and the subsequent rename.
    fn read_unlocked(&self) -> Result<LoadedFragment, InstallError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let mut stored: StoredFragment =
                    serde_json::from_slice(&bytes).map_err(|error| {
                        InstallError::Fragment(format!(
                            "malformed extensions fragment at {}: {error}",
                            self.path.display()
                        ))
                    })?;
                // A store written before the `extras` → `extensions` rename
                // (Enabled-Practices EP1) is read in the current spelling; the
                // next commit persists it so, at the same generation rules.
                let fragment = &mut stored.fragment;
                crate::fragment::migrate_legacy_document(
                    &mut fragment.document,
                    &mut fragment.enforced,
                );
                Ok(LoadedFragment {
                    generation: stored.generation,
                    fragment: stored.fragment,
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LoadedFragment {
                generation: FragmentGeneration::INITIAL,
                fragment: FragmentDocument::default(),
            }),
            Err(source) => Err(InstallError::Io {
                context: format!("read extras fragment {}", self.path.display()),
                source,
            }),
        }
    }
}

/// RAII holder of the exclusive fragment lock. The OS releases the lock when
/// the handle closes, including on an abnormal process exit, so the lock can
/// never outlive its holder.
struct FragmentLock {
    file: std::fs::File,
}

impl FragmentLock {
    /// Acquire the exclusive lock, polling until [`FRAGMENT_LOCK_TIMEOUT`].
    fn acquire(path: &Path) -> Result<Self, InstallError> {
        match crate::store_lock::lock_exclusive(path, FRAGMENT_LOCK_TIMEOUT) {
            Ok(file) => Ok(Self { file }),
            Err(crate::store_lock::LockFailure::Contended) => Err(InstallError::FragmentLocked {
                path: path.to_path_buf(),
                waited: FRAGMENT_LOCK_TIMEOUT,
            }),
            Err(crate::store_lock::LockFailure::Io(source)) => Err(InstallError::Io {
                context: format!("lock extras fragment {}", path.display()),
                source,
            }),
        }
    }
}

impl Drop for FragmentLock {
    fn drop(&mut self) {
        // Best effort: closing the handle releases the lock regardless, and a
        // failure here must never mask the error the caller is reporting.
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

impl FragmentStore for FileFragmentStore {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        self.read_unlocked()
    }

    fn commit(
        &self,
        expected: FragmentGeneration,
        next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        let parent = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent).map_err(|source| InstallError::Io {
            context: format!("create fragment directory {}", parent.display()),
            source,
        })?;
        // Hold the lock across the compare AND the swap: a read-then-write that
        // is not mutually excluded is exactly the lost update this guards.
        let _guard = FragmentLock::acquire(&self.lock_path())?;
        let current = self.read_unlocked()?.generation;
        if current != expected {
            return Err(InstallError::FragmentConflict {
                expected,
                found: current,
            });
        }
        let bytes = serde_json::to_vec_pretty(&StoredFragment {
            generation: expected.next(),
            fragment: next.clone(),
        })
        .map_err(|error| InstallError::Fragment(format!("serialize extras fragment: {error}")))?;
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
    /// Extension name.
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

/// Install one verified Extension, moving the store and the fragment together.
///
/// Every validation that can refuse the whole artifact happens before a single
/// byte is written. After that the commit is a rename sequence with a journal;
/// see the module documentation for the exact failure behaviour.
///
/// Installing over a copy the fragment records keeps it on its publisher and
/// its release line (SEC-419): another publisher's artifact of the name, or an
/// earlier release, is refused with [`InstallError::NeedsApproval`]. A caller
/// holding a person's answer passes it to [`install_verified_extension_with`].
pub fn install_verified_extension(
    request: InstallRequest<'_>,
) -> Result<InstallOutcome, InstallError> {
    install_verified(request, Some(&crate::manage::InstallApprovals::default()))
}

/// [`install_verified_extension`] with a person's answers to the questions an
/// install over the recorded copy raises: a publisher change approved for
/// exactly the new key, or a downgrade.
pub fn install_verified_extension_with(
    request: InstallRequest<'_>,
    approvals: &crate::manage::InstallApprovals,
) -> Result<InstallOutcome, InstallError> {
    install_verified(request, Some(approvals))
}

/// The transaction. `continuity` is `None` only for an update
/// ([`crate::update::apply_update`]), whose plan already applied the package's
/// update policy to the publisher and the release order of exactly this
/// candidate against exactly this record; the installed tree is held to the
/// continuity rule either way ([`require_installed_continuity`]).
pub(crate) fn install_verified(
    request: InstallRequest<'_>,
    continuity: Option<&crate::manage::InstallApprovals>,
) -> Result<InstallOutcome, InstallError> {
    let artifact = request.artifact;
    let name = artifact.identity().name.clone();
    let revision = artifact.revision().to_string();

    // 1. Authentication. A legacy v1 artifact carries only a registry-selected
    //    label, which EX18c established must not become account-bound consent.
    let publisher = artifact
        .authenticated_publisher_id()
        .ok_or_else(|| InstallError::UnauthenticatedPublisher(name.clone()))?
        .to_string();

    // 1b. Trust. A signature that verified against a key only the registry
    //     offered proves the artifact matches that registry, not that anyone
    //     this installation trusts published it. This path has no person to
    //     ask, so it installs only first-party and pinned publishers.
    if let Some(decision) = artifact.publisher_trust().trust_decision() {
        return Err(InstallError::UntrustedPublisher {
            extension: name,
            decision: decision.clone(),
        });
    }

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

    // 4. Derive the complete comparable snapshot of exactly these signed bytes.
    //    It is persisted alongside the resolved states so a later update decides
    //    against what is RECORDED as installed rather than against whatever an
    //    in-memory caller claims; see [`crate::update`].
    let snapshot = artifact
        .revision_snapshot()
        .map_err(|error| InstallError::Derivation(format!("{error:#}")))?;

    // 5. Resolve every part. This is pure; nothing is written yet.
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

    // 6. Build the next fragment. Approvals are pruned to what this revision
    //    actually contains, so the commit cannot record a grant for a part that
    //    did not install.
    //    The Extension's write lock is taken first and held through the
    //    commit, so the continuity check below and the write it allows see the
    //    same installed tree: no other writer of this name, in this process or
    //    another, can replace the tree between them (SEC-635).
    let _lock = crate::store_lock::ExtensionWriteLock::acquire(request.store_root, &name).map_err(
        |source| InstallError::Io {
            context: format!(
                "lock Extension '{name}' for writing under {}",
                request.store_root.display()
            ),
            source,
        },
    )?;
    let LoadedFragment {
        generation,
        fragment: mut next,
    } = request.fragment.load()?;
    let shared = request.fragment.shared_install_records(&name)?;
    require_installed_continuity(
        &next.document,
        &shared,
        request.store_root,
        &name,
        artifact,
        continuity,
    )?;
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
            "payload-digest": snapshot.payload_digest(),
            // The link of each UI plugin the plugin host runs: its manifest id
            // to its part (`specs/Intents.md` § Capabilities, "Whose grant").
            UI_PLUGINS_KEY: artifact.ui_plugin_ids().iter()
                .map(|(path, id)| (id.clone(), J::String(path.clone())))
                .collect::<Map<String, J>>(),
        }),
    );
    write_part_states(
        &mut next.document,
        &mut next.enforced,
        &name,
        &parts,
        &snapshot,
    )?;

    // 7. Commit the store and the fragment together. The generation read in
    //    step 6 is carried through so a fragment that moved underneath this
    //    install is refused rather than overwritten.
    let store_dir = commit(&name, artifact, request, generation, &next)?;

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
    request: InstallRequest<'_>,
    expected: FragmentGeneration,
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
        ExtensionProvenance::from_verified(InstallSource::Marketplace, artifact)
            .write_to_store_dir(&staging)
            .map_err(|error| InstallError::Derivation(format!("record provenance: {error:#}")))
    })();
    if let Err(error) = staged {
        remove_dir(&staging);
        remove_file(&journal_path);
        return Err(error);
    }

    // `had_previous` is decided BEFORE the journal is written so the journal
    // can record it. Recovery must not have to infer, from the absence of a
    // backup directory, whether one was ever supposed to exist: that inference
    // is precisely what made a first install unrecoverable.
    let had_previous = live.exists();
    let journal = PendingInstall {
        extra: name.to_string(),
        live: live.clone(),
        staging: staging.clone(),
        backup: backup.clone(),
        // The exact `name@version+blake3:<hex>` identity the staged tree's
        // provenance sidecar carries. Recovery compares the live tree's sidecar
        // against this to decide, positively, whether the staging rename landed.
        version_identity: artifact.identity().to_string(),
        had_previous,
        base_generation: expected,
        fragment: next.clone(),
    };
    if let Err(error) = journal.write(&journal_path) {
        // Every other error branch removes the journal; this one used to be the
        // exception, and the residue it left poisoned recovery for every other
        // pending transaction in the store.
        remove_file(&journal_path);
        remove_dir(&staging);
        return Err(error);
    }

    // Move the previous tree aside, then rename the new one into place. Rename
    // is the commit marker for the store: no partially copied tree is ever
    // reachable under the live name, and no two versions can share it.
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
    if let Err(failure) = request.fragment.commit(expected, next) {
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

/// What one journal file under the store's work directory turned out to be.
///
/// A journal that cannot be read is represented rather than thrown, because one
/// damaged file must never stop the other pending transactions in the same
/// store from being recovered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalRead {
    /// A well-formed journal describing an interrupted transaction.
    Readable(Box<PendingInstall>),
    /// The bytes are present but do not parse as a journal (a torn write, or a
    /// journal from an incompatible build). The bytes are never discarded; the
    /// sweep quarantines them under a new name and reports them.
    Corrupt(String),
    /// The file could not be read at all — typically transient I/O. It is left
    /// exactly where it is so a later sweep can retry.
    Unreadable(String),
}

/// One journal found under the store's work directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEntry {
    /// Path of the journal file.
    pub path: PathBuf,
    /// What it says, or why it could not be read.
    pub journal: JournalRead,
}

impl PendingEntry {
    /// The parsed transaction, when this entry is readable.
    pub fn pending(&self) -> Option<&PendingInstall> {
        match &self.journal {
            JournalRead::Readable(journal) => Some(journal),
            _ => None,
        }
    }
}

/// A journal the sweep could not bring to a resolved state, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedJournal {
    /// Where the journal now lives (the quarantine path when `quarantined`).
    pub path: PathBuf,
    /// Extension the journal names, when it could be parsed at all.
    pub extra: Option<String>,
    /// Operator-facing explanation.
    pub detail: String,
    /// Whether the sweep moved the file aside so it stops being enumerated.
    pub quarantined: bool,
}

/// The outcome of one recovery sweep.
///
/// A sweep is *complete* when nothing is left unresolved. An unresolved entry
/// is never a silently dropped journal: it names the file, the Extension (when
/// known) and the reason, so `ah extensions doctor` can surface it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// Extensions whose interrupted transaction reached a terminal state, in the
    /// order the journals were processed.
    pub recovered: Vec<String>,
    /// The subset of `recovered` that was completed by committing the intended
    /// fragment, rather than undone.
    pub rolled_forward: Vec<String>,
    /// Journals that need an operator.
    pub unresolved: Vec<UnresolvedJournal>,
}

impl RecoveryReport {
    /// Whether every journal in the store reached a resolved state.
    pub fn is_complete(&self) -> bool {
        self.unresolved.is_empty()
    }
}

/// Enumerate the interrupted transactions recorded under `store_root`, each
/// with the path of its journal. An empty result means the store and the
/// fragment are not mid-transaction.
///
/// A journal that cannot be parsed is reported as
/// [`JournalRead::Corrupt`] rather than aborting the enumeration: the whole
/// point of this surface is to let an operator see everything the store is
/// holding, and one bad file used to hide all the good ones.
pub fn pending_installs(store_root: &Path) -> Result<Vec<PendingEntry>, InstallError> {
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
    Ok(journals
        .into_iter()
        .map(|path| {
            let journal = PendingInstall::read(&path);
            PendingEntry { path, journal }
        })
        .collect())
}

/// Complete or undo every interrupted transaction under `store_root`.
///
/// # The decision is total
///
/// Let `S` = the staging directory exists, `B` = the backup directory exists,
/// `L` = the live directory exists, and `M` = the live directory's
/// `.provenance.toml` names exactly the journal's `version_identity`. The
/// transaction rolls **forward** if and only if `M && !S` — that is, only when
/// the live tree can be *proved* to be the tree this journal was written for.
/// Everything else rolls **back**, and a state in which both candidate trees
/// exist is reported unresolved rather than guessed at.
///
/// | durable state | reachable from | outcome |
/// |---|---|---|
/// | `S && !B && !L` | first install, crash after the journal, before the rename | roll back: drop staging, no commit |
/// | `S && !B && L && !M` | re-install, crash after the journal, before `live→backup` | roll back: drop staging, leave the old tree, no commit |
/// | `S && B && !L` | re-install, crash between the two renames | roll back: `backup→live`, drop staging, no commit |
/// | `!S && !B && L && M` | **first install**, crash after `staging→live`, before the fragment commit | roll **forward** |
/// | `!S && B && L && M` | re-install, crash after `staging→live`, before the fragment commit | roll **forward**, then drop the backup |
/// | `!S && (B?) && L && M`, fragment already committed | crash after the commit, before cleanup | roll **forward** (re-applying is idempotent) |
/// | recovery itself interrupted, roll-forward | after commit, before the journal is removed | replayed: same shape, same outcome |
/// | recovery itself interrupted, roll-back | after `backup→live`, before the journal is removed | replayed: `!B`, `!M` ⇒ roll back again, a no-op |
/// | `!S && !B && !L` | not reachable from the sequence (staging is created by the reservation and only ever leaves by the rename); externally induced | roll back: nothing to restore, no commit |
/// | `!S && !B && L && !M` | not reachable; an external agent removed a staging remnant | roll back: no commit — this is why the decision proves `M` instead of inferring from `!S` |
/// | `B && L` with `!M` | not reachable; two candidate trees | **unresolved**: the journal is retained for an operator, nothing is committed |
/// | `had_previous && !B && !L` | not reachable; the previous tree is gone | **unresolved**: retained, nothing is committed |
/// | journal unparseable | a torn journal write, or an older build | **quarantined** and reported; the sweep continues |
///
/// A roll-forward re-applies **only this transaction's own `extensions.<name>`
/// subtree and pins** onto the fragment as it stands now, under a
/// compare-and-swap. Replaying the whole captured document would clobber every
/// unrelated change committed between the crash and the sweep.
///
/// Each journal is resolved under its Extension's write lock
/// ([`crate::store_lock::ExtensionWriteLock`]), like every other writer of
/// that name's tree. A transaction holds that lock for as long as its journal
/// exists, so once the sweep holds it, a journal still present was left by an
/// interrupted transaction, and one that is gone belonged to a transaction
/// that finished while the sweep waited. A journal whose name cannot be locked
/// (not an Extension name, or a lock held past the timeout) is reported
/// unresolved and left in place.
pub fn recover_interrupted_installs(
    store_root: &Path,
    fragment: &dyn FragmentStore,
) -> Result<RecoveryReport, InstallError> {
    let mut report = RecoveryReport::default();
    for entry in pending_installs(store_root)? {
        let journal = match entry.journal {
            JournalRead::Readable(journal) => *journal,
            JournalRead::Corrupt(detail) => {
                // Never silently discard: move the bytes aside under a name the
                // sweep no longer enumerates, so this journal has a terminal
                // state, and surface it.
                let (path, quarantined) = quarantine(&entry.path);
                report.unresolved.push(UnresolvedJournal {
                    path,
                    extra: None,
                    detail,
                    quarantined,
                });
                continue;
            }
            JournalRead::Unreadable(detail) => {
                report.unresolved.push(UnresolvedJournal {
                    path: entry.path,
                    extra: None,
                    detail,
                    quarantined: false,
                });
                continue;
            }
        };
        let _lock = match crate::store_lock::ExtensionWriteLock::acquire(store_root, &journal.extra)
        {
            Ok(lock) => lock,
            Err(error) => {
                report.unresolved.push(UnresolvedJournal {
                    path: entry.path,
                    extra: Some(journal.extra),
                    detail: format!(
                        "the Extension's write lock could not be taken to recover it: {error}"
                    ),
                    quarantined: false,
                });
                continue;
            }
        };
        if !entry.path.exists() {
            continue;
        }
        match resolve_journal(&entry.path, &journal, fragment) {
            Ok(rolled_forward) => {
                if rolled_forward {
                    report.rolled_forward.push(journal.extra.clone());
                }
                report.recovered.push(journal.extra);
            }
            Err(detail) => report.unresolved.push(UnresolvedJournal {
                path: entry.path,
                extra: Some(journal.extra),
                detail,
                quarantined: false,
            }),
        }
    }
    Ok(report)
}

/// Bring one journal to a terminal state. `Ok(true)` means the transaction was
/// completed by committing; `Ok(false)` means it was undone. `Err` leaves the
/// journal in place for an operator and commits nothing.
fn resolve_journal(
    path: &Path,
    journal: &PendingInstall,
    fragment: &dyn FragmentStore,
) -> Result<bool, String> {
    if staging_rename_landed(journal) {
        // The store already moved and the live tree is provably this
        // transaction's. Finish it.
        roll_forward(journal, fragment)?;
        remove_dir(&journal.backup);
        remove_dir(&journal.staging);
        remove_file(path);
        return Ok(true);
    }
    // Roll back. Nothing is committed on this path, which is what keeps the
    // whole failure surface biased toward recording FEWER grants.
    if journal.backup.is_dir() {
        if journal.live.exists() {
            return Err(format!(
                "both the previous tree ({}) and a live tree ({}) exist and the live tree is not \
                 this transaction's; refusing to choose between them",
                journal.backup.display(),
                journal.live.display()
            ));
        }
        std::fs::rename(&journal.backup, &journal.live).map_err(|source| {
            format!(
                "restore previous install to {}: {source}",
                journal.live.display()
            )
        })?;
    } else if journal.had_previous && !journal.live.exists() {
        return Err(format!(
            "this transaction moved a previous tree aside, but neither the backup ({}) nor the \
             live tree ({}) is present",
            journal.backup.display(),
            journal.live.display()
        ));
    }
    remove_dir(&journal.staging);
    remove_file(path);
    Ok(false)
}

/// Whether the `staging → live` rename already landed.
///
/// Proved positively, from the installed tree's own provenance sidecar, instead
/// of being inferred from the ABSENCE of the staging directory. Absence is not
/// proof: if anything else removed a staging remnant, an inference-only rule
/// would read a transaction that never reached the rename as installed and
/// would then commit its approvals for a tree that is not live — a grant for
/// something that did not install. Requiring the sidecar to name exactly this
/// journal's `version_identity` makes that direction impossible; the worst a
/// missing or stale sidecar can do is force a roll back, which records nothing.
fn staging_rename_landed(journal: &PendingInstall) -> bool {
    !journal.staging.exists()
        && ExtensionProvenance::load_from_store_dir(&journal.live)
            .and_then(|provenance| provenance.version_identity)
            .is_some_and(|identity| identity == journal.version_identity)
}

/// Re-apply this transaction's own per-extra subtree onto the fragment as it
/// stands now, under the store's compare-and-swap.
///
/// Committing the whole document the crashed install captured would erase every
/// unrelated change made between the crash and the sweep, so only
/// `extensions.<name>` and the pins this transaction introduced are replayed. That
/// is idempotent: replaying it after it already landed reproduces byte-identical
/// content.
fn roll_forward(journal: &PendingInstall, fragment: &dyn FragmentStore) -> Result<(), String> {
    let mut conflict = None;
    for _ in 0..RECOVERY_CAS_ATTEMPTS {
        let current = fragment.load().map_err(|error| error.to_string())?;
        let next = replay_onto(&current.fragment, journal);
        match fragment.commit(current.generation, &next) {
            Ok(()) => return Ok(()),
            // Someone committed between the load and the commit. Re-read and
            // re-apply; the merge is order independent, so this converges.
            Err(error @ InstallError::FragmentConflict { .. }) => {
                conflict = Some(error.to_string());
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(conflict.unwrap_or_else(|| "fragment generation kept moving".to_string()))
}

/// `current`, with this journal's `extensions.<name>` subtree and pins applied.
fn replay_onto(current: &FragmentDocument, journal: &PendingInstall) -> FragmentDocument {
    let mut next = current.clone();
    let intended = journal
        .fragment
        .document
        .get("extensions")
        .and_then(|extras| extras.get(&journal.extra))
        .cloned();
    let extras = next
        .document
        .as_object_mut()
        .map(|root| root.entry("extensions".to_string()).or_insert_with(|| J::Object(Map::new())))
        .and_then(|extras| extras.as_object_mut());
    if let (Some(extras), Some(intended)) = (extras, intended) {
        extras.insert(journal.extra.clone(), intended);
    }
    let prefix = format!("extensions.{}.", journal.extra);
    for key in &journal.fragment.enforced {
        if key.starts_with(&prefix) && !next.enforced.iter().any(|existing| existing == key) {
            next.enforced.push(key.clone());
        }
    }
    next
}

/// Move an unparseable journal aside so the sweep stops enumerating it, keeping
/// its bytes for inspection. Returns the resulting path and whether the move
/// succeeded; on failure the original path is reported unchanged, so the
/// operator is still told about the file.
fn quarantine(path: &Path) -> (PathBuf, bool) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut name = path.as_os_str().to_os_string();
    // The resulting extension is `corrupt-<nanos>`, not `journal`, so
    // `pending_installs` no longer returns it and the sweep is unblocked.
    name.push(format!(".corrupt-{nanos:x}"));
    let target = PathBuf::from(name);
    match std::fs::rename(path, &target) {
        Ok(()) => (target, true),
        Err(_) => (path.to_path_buf(), false),
    }
}

/// Durable description of an in-flight transaction.
///
/// Public because recovery is an operator-facing concern: a diagnostic command
/// must be able to enumerate what a crashed install left behind
/// ([`pending_installs`]) before deciding to complete it
/// ([`recover_interrupted_installs`]).
///
/// The shape is strict (`deny_unknown_fields`, no defaulted fields) on purpose:
/// a journal written by a build whose recovery rules differ must be surfaced to
/// an operator, not silently reinterpreted under today's rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingInstall {
    /// Extension the transaction belongs to.
    pub extra: String,
    /// Live store directory the transaction installs into.
    pub live: PathBuf,
    /// Staging directory holding the fully materialized new tree.
    pub staging: PathBuf,
    /// Directory the previous tree was moved aside to, if there was one.
    pub backup: PathBuf,
    /// The `name@version+blake3:<hex>` identity of the tree being installed, as
    /// recorded in the staged tree's provenance sidecar. Recovery compares the
    /// live tree's sidecar against this to decide, positively, whether the
    /// `staging → live` rename already landed.
    pub version_identity: String,
    /// Whether a previous tree was moved aside. Recorded rather than inferred
    /// from the presence of `backup`, so recovery can tell "there never was a
    /// previous tree" apart from "the previous tree has gone missing".
    pub had_previous: bool,
    /// Fragment generation the transaction read before building `fragment`.
    /// Retained for operator diagnostics; a roll-forward re-reads the current
    /// generation and merges, because the store may legitimately have advanced.
    pub base_generation: FragmentGeneration,
    /// The fragment the transaction intends to commit. Recorded so a
    /// transaction whose store move already landed can roll forward.
    pub fragment: FragmentDocument,
}

impl PendingInstall {
    /// Write the journal durably.
    ///
    /// Written to a sibling temporary name and renamed into place, so a journal
    /// is either absent or complete: a torn `write_all` can never be observed
    /// under the `.journal` extension the sweep enumerates.
    fn write(&self, path: &Path) -> Result<(), InstallError> {
        let bytes = serde_json::to_vec(self).map_err(|error| {
            InstallError::Fragment(format!("serialize install journal: {error}"))
        })?;
        let mut temporary = path.as_os_str().to_os_string();
        temporary.push(JOURNAL_TEMP_SUFFIX);
        let temporary = PathBuf::from(temporary);
        let write = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, path)
        })();
        if let Err(source) = write {
            remove_file(&temporary);
            return Err(InstallError::Io {
                context: format!("write install journal {}", path.display()),
                source,
            });
        }
        Ok(())
    }

    /// Classify one journal file. Never returns `Err`: an unreadable journal is
    /// a value the sweep must be able to route around.
    fn read(path: &Path) -> JournalRead {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(source) => {
                return JournalRead::Unreadable(format!(
                    "read install journal {}: {source}",
                    path.display()
                ));
            }
        };
        match serde_json::from_slice::<PendingInstall>(&bytes) {
            Ok(mut journal) => {
                // A journal written before the `extras` → `extensions` rename
                // (Enabled-Practices EP1) intends the legacy spelling; roll it
                // forward in the current one.
                let fragment = &mut journal.fragment;
                crate::fragment::migrate_legacy_document(
                    &mut fragment.document,
                    &mut fragment.enforced,
                );
                JournalRead::Readable(Box::new(journal))
            }
            Err(error) => JournalRead::Corrupt(format!(
                "malformed install journal {}: {error}",
                path.display()
            )),
        }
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
        "Extension '{0}' was not published with an account-authenticated signature; a legacy \
         artifact cannot seed account-bound capability grants"
    )]
    UnauthenticatedPublisher(String),
    /// The artifact is signed by a key no configured publisher trust root pins
    /// ([`crate::trust_root`]): its registry offered the key, and a registry
    /// cannot vouch for itself. Nothing was installed; a person decides
    /// whether to trust the key (the decision carries its fingerprint).
    #[error("Extension '{extension}' is refused: {decision}")]
    UntrustedPublisher {
        /// The Extension that was to be installed.
        extension: String,
        /// The publisher and the fingerprint of the offered key.
        decision: crate::trust_root::NeedsTrustDecision,
    },
    /// Installing over the recorded copy would change its publisher or move
    /// it to an earlier release, and the request approves neither (SEC-419).
    /// Nothing was installed; the question names exactly what to approve
    /// ([`install_verified_extension_with`]).
    #[error(transparent)]
    NeedsApproval(Box<crate::manage::InstallApprovalNeeded>),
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
    /// An approval names a different Extension than the one being installed.
    #[error("owner approval for Extension '{subject_extra}' cannot be applied to '{extra}'")]
    ForeignGrant {
        /// Extension being installed.
        extra: String,
        /// Extension the stray approval belongs to.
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
    /// The fragment moved underneath this transaction between its `load` and
    /// its `commit`, so committing would have erased another install's record.
    /// The store half is rolled back; nothing is half-recorded.
    #[error(
        "the extras fragment changed underneath this install (read generation {expected}, store \
         is at {found}); the installation was rolled back rather than overwriting another \
         install's record"
    )]
    FragmentConflict {
        /// Generation the transaction read.
        expected: FragmentGeneration,
        /// Generation the store is actually at.
        found: FragmentGeneration,
    },
    /// The exclusive fragment lock could not be taken within the bounded wait.
    /// Failing here is deliberate: blocking indefinitely behind a wedged peer
    /// would leave the store half of the transaction in flight.
    #[error("could not acquire the exclusive extras-fragment lock at {path} within {waited:?}")]
    FragmentLocked {
        /// Lock file that stayed contended.
        path: PathBuf,
        /// How long acquisition was attempted.
        waited: Duration,
    },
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
        /// Extension whose transaction is pending.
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
        .get("extensions")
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

/// A change to an installed Extension's approvals: given the approvals the
/// owner layer holds now and the installed parts' envelopes, the approvals in
/// force from now on.
pub type ApprovalChange<'f> = dyn Fn(
        &TrustedGrants,
        &[crate::capability::CapabilityEnvelope],
    ) -> Result<TrustedGrants, InstallError>
    + 'f;

/// Everything re-resolving an installed Extension's grants needs.
pub struct RegrantRequest<'a> {
    /// The Extension's name.
    pub extra: &'a str,
    /// The live store directory of its installed tree.
    pub store_dir: &'a Path,
    /// The owner layer holding its install record and approvals, committed
    /// into.
    pub fragment: &'a dyn FragmentStore,
    /// How the owner layer is classified; it must approve.
    pub owner_scope: TrustedScope,
    /// The change: given the approvals the owner layer holds now and the
    /// installed parts' envelopes, the approvals in force from now on. Each
    /// must be bound to the installed revision.
    pub change: &'a ApprovalChange<'a>,
    /// Administrator ceiling.
    pub admin: &'a TrustedGrants,
    /// What each runtime declares it can confine.
    pub runtime: &'a RuntimeSupport,
}

/// Refuse to replace what is installed for `extra` with another publisher's
/// artifact or an earlier release, unless `approvals` approves exactly that
/// ([`crate::manage::require_continuity`], the rule every install path
/// applies, SEC-419, SEC-635). It compares the candidate with:
///
/// - the tree installed under `store_root`, always. On a host that serves
///   several tenants it is the one copy all of them run, whichever tenant's
///   record names it, and a tree no record names (installed by the CLI, or
///   left behind when its last record was removed) is still what runs;
/// - every other owner's install record of the store
///   ([`FragmentStore::shared_install_records`], `shared`), always;
/// - the caller's own install record in `document`, when `approvals` is given.
///   An update passes `None`: its plan already judged this candidate against
///   this record, and the tree and the other records are then held to the
///   rule with nothing approved.
///
/// A tree installed before its sidecar recorded the publisher's key is read
/// with the key an install record of the same release recorded
/// ([`with_recorded_key`]), so an Extension installed before keys were
/// recorded keeps updating from its own publisher.
///
/// Nothing installed means a first install, which continues nothing.
fn require_installed_continuity(
    document: &J,
    shared: &[J],
    store_root: &Path,
    extra: &str,
    artifact: &VerifiedArtifact,
    approvals: Option<&crate::manage::InstallApprovals>,
) -> Result<(), InstallError> {
    let own = document
        .get("extensions")
        .and_then(|e| e.get(extra))
        .and_then(|e| e.get(crate::grants::INSTALLED_KEY))
        .map(|record| recorded_release(extra, record));
    let others: Vec<ReleaseFacts<'_>> =
        shared.iter().map(|record| recorded_release(extra, record)).collect();
    // Every record can vouch for the tree's key, the own record included even
    // where it is not compared (an update).
    let records: Vec<ReleaseFacts<'_>> = own.into_iter().chain(others.iter().copied()).collect();
    let tree = InstalledTree::read(extra, &store_root.join(extra));
    let mut installed: Vec<ReleaseFacts<'_>> =
        approvals.and(own).into_iter().chain(others.iter().copied()).collect();
    installed.extend(tree.iter().map(|tree| with_recorded_key(tree.facts(), &records)));
    let nothing_approved = crate::manage::InstallApprovals::default();
    crate::manage::require_continuity(
        extra,
        &installed,
        &ReleaseFacts::of_artifact(artifact),
        approvals.unwrap_or(&nothing_approved),
    )
    .map_err(
        |error| match error.downcast::<crate::manage::InstallApprovalNeeded>() {
            Ok(needed) => InstallError::NeedsApproval(Box::new(needed)),
            Err(error) => InstallError::Fragment(format!(
                "what is installed for '{extra}' cannot be compared with the candidate: {error:#}"
            )),
        },
    )
}

/// The facts of an installed tree, with the publisher key filled in from the
/// install records when its sidecar names the publisher but not the key.
///
/// A sidecar written before keys were recorded
/// ([`crate::provenance::ExtensionProvenance::known_publisher`] without
/// `publisher_key`) names the publisher account and the exact release (its
/// version identity) but not the key, and an unknown key never continues a
/// signed release. Every install record has recorded the key that verified
/// its release (`publisher-key`). So when the records that name the tree's
/// release (the same publisher account, version and content hash) agree on
/// one key, that is the tree's key. Otherwise, with no such record or with
/// records that disagree, the key stays unknown and the rule refuses a signed
/// release over the tree, asking a person to approve the publisher.
fn with_recorded_key<'a>(tree: ReleaseFacts<'a>, records: &[ReleaseFacts<'a>]) -> ReleaseFacts<'a> {
    let (Some(publisher), None, Some(version), Some(content)) = (
        tree.publisher,
        tree.publisher_key,
        tree.version,
        tree.content,
    ) else {
        return tree;
    };
    let mut keys = records
        .iter()
        .filter(|record| {
            record.publisher == Some(publisher)
                && record.version == Some(version)
                && record.content.is_some_and(|recorded| recorded.eq_ignore_ascii_case(content))
        })
        .filter_map(|record| record.publisher_key);
    let Some(key) = keys.next() else {
        return tree;
    };
    if keys.any(|other| !other.eq_ignore_ascii_case(key)) {
        return tree;
    }
    ReleaseFacts {
        publisher_key: Some(key),
        ..tree
    }
}

/// The release an install record (`extensions.<extra>.installed`) names:
/// the publisher account and key that verified it, its version and its
/// content hash (`revision`). A field the record lacks is unknown.
fn recorded_release<'a>(extra: &'a str, record: &'a J) -> ReleaseFacts<'a> {
    let text = |key: &str| record.get(key).and_then(J::as_str);
    ReleaseFacts {
        extension: extra,
        publisher: text("publisher"),
        publisher_key: text("publisher-key"),
        version: text("version"),
        content: text("revision"),
    }
}

/// The signed request envelope of each capability-bearing part of the
/// installed Extension, rebuilt from its installed tree at `store_dir`. The
/// tree must be exactly the bytes the install record in `document` verified
/// (its version identity, which names their content hash); a tree replaced
/// since is refused rather than read.
pub fn installed_part_envelopes(
    document: &J,
    extra: &str,
    store_dir: &Path,
) -> Result<
    (
        Vec<crate::capability::CapabilityEnvelope>,
        crate::update_policy::ExtensionRevision,
    ),
    InstallError,
> {
    let installed = document
        .get("extensions")
        .and_then(|e| e.get(extra))
        .and_then(|e| e.get(crate::grants::INSTALLED_KEY))
        .ok_or_else(|| InstallError::Fragment(format!("'{extra}' is not installed")))?;
    let text = |key: &str| {
        installed.get(key).and_then(J::as_str).ok_or_else(|| {
            InstallError::Fragment(format!("the install record of '{extra}' has no {key}"))
        })
    };
    let (identity, publisher, key) = (
        text("version-identity")?,
        text("publisher")?,
        text("publisher-key")?,
    );
    let snapshot = crate::payload::PayloadSnapshot::capture(store_dir)
        .map_err(|error| InstallError::Derivation(format!("{error:#}")))?;
    let captured = snapshot.extra().version_identity();
    if captured.to_string() != identity {
        return Err(InstallError::Derivation(format!(
            "the installed tree of '{extra}' is {captured}, not the recorded {identity}; install it \
             again"
        )));
    }
    let envelopes = crate::part_requests::derive_part_requests(snapshot.extra())
        .map_err(|error| InstallError::Derivation(format!("{error:#}")))?
        .into_iter()
        .map(|part| {
            let subject =
                CapabilitySubject::new(extra, part.part_type, &part.part_id, publisher, key)
                    .map_err(|error| InstallError::Derivation(format!("{error:#}")))?;
            crate::capability::CapabilityEnvelope::new(subject, part.requests)
                .map_err(|error| InstallError::Derivation(format!("{error:#}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let revision = crate::revision::derive(
        snapshot.extra(),
        &captured,
        publisher,
        key,
        snapshot.files(),
        snapshot.executables(),
    )
    .map_err(|error| InstallError::Derivation(format!("{error:#}")))?;
    Ok((envelopes, revision))
}

/// Change an installed Extension's owner approvals with `request.change` and
/// re-resolve every part's recorded state against them, in one
/// compare-and-swap commit of the owner layer. This is how an approval given,
/// narrowed or revoked after the install takes effect: the recorded rows are
/// the upper bound the runtime broker projects from.
pub fn regrant_installed(request: RegrantRequest<'_>) -> Result<Vec<ResolvedPart>, InstallError> {
    let extra = request.extra;
    let LoadedFragment {
        generation,
        fragment: mut next,
    } = request.fragment.load()?;
    let (envelopes, snapshot) = installed_part_envelopes(&next.document, extra, request.store_dir)?;
    let revision = next
        .document
        .get("extensions")
        .and_then(|e| e.get(extra))
        .and_then(|e| e.get(crate::grants::INSTALLED_KEY))
        .and_then(|installed| installed.get("revision"))
        .and_then(J::as_str)
        .unwrap_or_default()
        .to_string();
    let mut installed: BTreeMap<PartKey, CapabilitySubject> = BTreeMap::new();
    for envelope in &envelopes {
        let subject = envelope.subject();
        installed.insert(
            PartKey {
                part_type: subject.part_type(),
                part_id: subject.part_id().to_string(),
            },
            subject.clone(),
        );
    }
    let current = TrustedGrants::from_document(&next.document, extra, request.owner_scope)?;
    let owner = (request.change)(&current, &envelopes)?;
    for grant in owner.grants().values() {
        if grant.subject().extra() != extra {
            return Err(InstallError::ForeignGrant {
                extra: extra.to_string(),
                subject_extra: grant.subject().extra().to_string(),
            });
        }
    }
    let mut parts = Vec::with_capacity(envelopes.len());
    for envelope in &envelopes {
        parts.push(resolve_part(
            envelope,
            &revision,
            &owner,
            request.admin,
            &RepositoryNarrowing::unrestricted(),
            request.runtime,
        )?);
    }
    // The old approvals are replaced whole: a record the new view lacks is a
    // revocation.
    if let Some(entry) = next
        .document
        .get_mut("extensions")
        .and_then(|e| e.get_mut(extra))
        .and_then(J::as_object_mut)
    {
        entry.remove(crate::grants::GRANTS_KEY);
    }
    let mut pruned = owner;
    pruned.retain_installed(&installed);
    pruned.write_into(&mut next.document, &mut next.enforced, extra);
    write_part_states(
        &mut next.document,
        &mut next.enforced,
        extra,
        &parts,
        &snapshot,
    )?;
    request.fragment.commit(generation, &next)?;
    Ok(parts)
}

/// Key of the installed record's map from each UI plugin's `ah-plugin.json` id
/// to its part id (the plugin's `path`).
pub const UI_PLUGINS_KEY: &str = "ui-plugins";

/// The installed Extension a plugin the plugin host runs belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiPluginLink {
    /// The installed Extension's name.
    pub extension: String,
    /// The `ui_plugin` part id (its `path` in `extension.toml`).
    pub part_id: String,
    /// The publisher account that signed the installed revision.
    pub publisher: String,
    /// The installed revision.
    pub revision: String,
}

/// Find the installed Extension whose install record names `plugin_id` (an
/// `ah-plugin.json` id) among its UI plugins. A plugin no installed Extension
/// names, or one that two installed Extensions both name, has no link.
pub fn ui_plugin_link(document: &J, plugin_id: &str) -> Option<UiPluginLink> {
    let extensions = document.get("extensions")?.as_object()?;
    let mut found = None;
    for (extension, entry) in extensions {
        let Some(installed) = entry.get(crate::grants::INSTALLED_KEY) else {
            continue;
        };
        let Some(part_id) = installed
            .get(UI_PLUGINS_KEY)
            .and_then(|plugins| plugins.get(plugin_id))
            .and_then(J::as_str)
        else {
            continue;
        };
        let text = |key: &str| installed.get(key).and_then(J::as_str).map(str::to_string);
        let link = UiPluginLink {
            extension: extension.clone(),
            part_id: part_id.to_string(),
            publisher: text("publisher")?,
            revision: text("revision")?,
        };
        if found.replace(link).is_some() {
            return None;
        }
    }
    found
}

/// Remove everything `document` records for `extra` (its install record,
/// approvals, part states and policies) together with its pins. Returns
/// whether there was anything to remove.
pub fn forget_installed(document: &mut J, enforced: &mut Vec<String>, extra: &str) -> bool {
    let removed = document
        .get_mut("extensions")
        .and_then(J::as_object_mut)
        .and_then(|extensions| extensions.remove(extra))
        .is_some();
    let prefix = format!("extensions.{extra}.");
    let before = enforced.len();
    enforced.retain(|pin| !pin.starts_with(&prefix) && pin != &format!("extensions.{extra}"));
    removed || enforced.len() != before
}

/// Every capability atom the fragment records as effective for `extra`.
pub fn installed_effective_atoms(document: &J, extra: &str) -> BTreeSet<String> {
    let mut atoms = BTreeSet::new();
    let Some(parts) = document
        .get("extensions")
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
