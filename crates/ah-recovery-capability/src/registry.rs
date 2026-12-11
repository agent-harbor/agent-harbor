// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry data and its fail-closed lookups.
//!
//! Every `AgentSoftware` variant is classified for each backend it is
//! reachable through (`specs/Agent-Session-Supervision.md` §6, "Baseline agent
//! families"). A software × backend pair may hold several entries, one per
//! tested version range: a range asserts every field of its entry for every
//! version in it, so a version measured separately gets its own entry rather
//! than a wider range. The ranges of one pair never overlap, so a probed
//! version selects at most one entry (SS-7). The pair's first entry is its
//! *classification*: the entry a lookup without a probed version names (the
//! revision a refused admission records, the native resume recipe, the AHR
//! import declaration), and the coverage test requires every entry of a pair
//! to agree with it on what such lookups read.
//!
//! An entry is `Supported` only when a real interrupted/resumed scenario names
//! it as evidence (§13): the native resume history matrix
//! (`test_session_supervision_native_resume_history_matrix`).
//!
//! Each entry's `sources` names the code and spec it was read from. Where a
//! source does not state a value, the entry says `Undeclared` with the reason
//! instead of filling the gap.

use std::ffi::OsString;
use std::sync::OnceLock;

use ah_domain_types::agent_version::parse_agent_version;
use ah_domain_types::{AgentSoftware, AhrImportMode, WakeBehavior};
use serde::Serialize;

use crate::capability::{
    ActiveExecutionProof, AhrImportDeclaration, CompletionPredicate, CompletionProofKind,
    Containment, DanglingToolCalls, Declared, DiscoveryMethod, DurableIdentity, IdentityKind,
    IncompatibilityPolicy, InterruptedSubAgentResumeBehaviorData as Dangling,
    LiveUpgradeDeclaration, Materialization, Operation, Operations, ProbeSpec, PromptTransport,
    RecoveryCapability, RequestHistory, StateAuthority, TestDisposition,
};
use crate::key::{Backend, CapabilityKey, VersionRange};
use crate::migration::{CompatibleMigration, RecoverySelection};
use crate::recipe::{
    ArgPart, CwdPolicy, EnvBinding, EnvValue, IdFormat, LaunchRecipe, OptionPreservation,
    ParserConventions, PathRole, PromptSlot, RenderError, RenderInput, SecretRef, ValueSlot,
};

/// The ACP reference for `session/load` (the `loadSession` agent capability).
const ACP_SESSION_LOAD: &str =
    "https://agentclientprotocol.com/protocol/session-setup#loading-sessions";

/// Why an entry no real scenario covers is unproven. The text is part of
/// every such entry's revision digest, so it stays as recorded.
const UNPROVEN_NO_SCENARIO: &str = "no real interrupted/resumed scenario has proven this entry \
     (Agent-Session-Supervision.md §13); evidence arrives with the native resume history matrix";

/// The test that proves a native entry: a real binary of the entry's version
/// resumes the exact id of a session Agent Harbor imported through the
/// production writer, launched by the entry's recipe, and its first
/// mocked-LLM request carries the recorded history
/// (`tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs`).
pub const NATIVE_RESUME_HISTORY_MATRIX: &str =
    "test_session_supervision_native_resume_history_matrix";

/// What the native resume history matrix proves of an entry it supports, as
/// the entry's source.
const NATIVE_RESUME_HISTORY_MATRIX_SOURCE: &str = "tests/e2e-tests/acp-client-runs-scenario \
     resume_from_ahr_matrix.rs test_session_supervision_native_resume_history_matrix (the real \
     binary resumes the exact imported id through this recipe; the first mocked-LLM request \
     carries the history)";

/// Why a lab-measured live-upgrade field is undeclared for a version the lab
/// did not measure.
const NOT_MEASURED_ON_THIS_VERSION: &str =
    "measured in the lab on another version only; unmeasured on this one";

/// The disposition of an entry the native resume history matrix proves.
fn supported_by_native_resume_history_matrix() -> TestDisposition {
    TestDisposition::Supported {
        evidence_test: s(NATIVE_RESUME_HISTORY_MATRIX),
    }
}

/// A native entry for exactly the dev-shell `version` of an agent, derived
/// from the agent's classification `entry`: the same identity, recipe,
/// probe, AHR import and code-stated fields, which the native resume history
/// matrix proves on that version (its `disposition`). A field the
/// classification took from a lab measurement of another version is the
/// caller's to undeclare. The entry is revision 1 of its own key.
fn version_entry(
    mut entry: RecoveryCapability,
    version: &str,
    disposition: TestDisposition,
) -> RecoveryCapability {
    entry.key.versions = VersionRange::tested(version, version);
    entry.revision = 1;
    entry.disposition = disposition;
    entry.sources.push(s(NATIVE_RESUME_HISTORY_MATRIX_SOURCE));
    entry
}

/// What the native resume history matrix proves of a native-id entry it
/// supports, as the entry's source: no AHR import exists for the agent, so
/// the cell resumes a session the real agent itself created.
const NATIVE_ID_RESUME_MATRIX_SOURCE: &str = "tests/e2e-tests/acp-client-runs-scenario \
     resume_from_ahr_matrix.rs test_session_supervision_native_resume_history_matrix, \
     native-id cell (the real binary resumes, through this recipe, the exact recorded id of a \
     session it created against the mocked LLM, beside a decoy session; the first resumed \
     request carries the prior turn)";

/// A native entry for exactly the dev-shell `version` of an agent Agent
/// Harbor writes no session for ([`Registry::native_id_resume_software`]):
/// [`version_entry`] with the native-id cell as its source instead of the
/// AHR-import one.
fn native_id_version_entry(
    entry: RecoveryCapability,
    version: &str,
    disposition: TestDisposition,
) -> RecoveryCapability {
    let mut entry = version_entry(entry, version, disposition);
    entry.sources.pop();
    entry.sources.push(s(NATIVE_ID_RESUME_MATRIX_SOURCE));
    entry
}

/// Why no entry declares platforms yet.
const NO_PLATFORM_EVIDENCE: &str = "no platform-scoped recovery evidence has been recorded";

/// The whole registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Registry {
    entries: Vec<RecoveryCapability>,
}

/// The process-wide registry.
pub fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Registry {
        entries: build_entries(),
    })
}

/// Why a lookup, selection or admission was refused. Every refusal is final
/// for the request: nothing falls back to a default capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum Refusal {
    /// The name is no canonical agent software or alias.
    UnknownSoftware { name: String },
    /// The name reads as two different agents (the REST wire name and the
    /// alias registry disagree), so no safety policy is chosen for it.
    AmbiguousSoftwareName {
        name: String,
        wire: AgentSoftware,
        alias: AgentSoftware,
    },
    /// The software is not reachable through this backend.
    UnsupportedBackend {
        software: AgentSoftware,
        backend: Backend,
    },
    /// The probe did not succeed.
    ProbeFailed { reason: String },
    /// The probe's executable digest is not `sha256:<64 hex>`.
    ProbeDigestInvalid { digest: String },
    /// The probe's version output has no readable version.
    VersionUnreadable { output: String },
    /// The entry declares no tested version range.
    NoTestedVersionRange { key: String },
    /// The probed version is outside the tested range.
    VersionOutsideRange { key: String, version: String },
    /// The entry declares no probe.
    ProbeUndeclared { key: String, reason: String },
    /// The entry is not `Supported`; its incompatibility policy refuses.
    NotSupported {
        key: String,
        disposition: TestDisposition,
    },
    /// The software has no native resume launch recipe: its resume operation
    /// is a protocol request, unsupported, or undeclared.
    NoResumeRecipe { key: String, reason: String },
    /// The software resumes by a native recipe, but Agent Harbor has no
    /// production session writer for it (§7.3: no AHR import mode), so there
    /// is no session Agent Harbor can write for that recipe to resume.
    NoSessionWriter { key: String, store: String },
    /// A session record lacks a field recovery needs to re-resolve its
    /// capability (the software, integration kind or capability revision).
    RecordIncomplete { field: String },
    /// The record's integration kind names no backend.
    UnknownIntegrationKind { kind: String },
    /// The recorded capability revision is not the registry's current one and
    /// no compatible migration lists the pair (§6: recovery uses the recorded
    /// revision unless a compatible migration is explicitly proven).
    RevisionNotMigrated { recorded: String, current: String },
    /// The record's admission refused the capability selection (it records
    /// `refused:<refusal>`), so the launch was never promised supervision
    /// and recovery does not promise it afterwards (SS-7, SS-8).
    SelectionRefusedAtAdmission { selection: String },
    /// The entry is no remote or attach-only strategy (SS-9: an Amp server
    /// thread, an ACP adapter, a GUI or a cloud entry), so the remote
    /// recovery decision does not apply to it.
    NotRemoteStrategy { key: String },
    /// The recorded identity is of another kind than the entry's durable
    /// identity, so it cannot name the entry's remote thread, session or job.
    RemoteIdentityKindMismatch {
        key: String,
        expected: IdentityKind,
        recorded: IdentityKind,
    },
    /// The authoritative remote state has no thread, session or job with the
    /// recorded identity. Nothing is created in its place (SS-9).
    RemoteIdentityNotFound { key: String, id: String },
    /// The recorded thread, session or job is terminal at the provider, so
    /// there is nothing to attach to or continue.
    RemoteStateTerminal { key: String, id: String },
    /// The authoritative remote state does not name exactly the recorded
    /// identity: several candidates match, or the provider reports another
    /// id than the recorded one.
    RemoteStateAmbiguous {
        key: String,
        id: String,
        detail: String,
    },
    /// The provider cannot report the state of the recorded identity.
    RemoteQueryUnsupported { key: String, reason: String },
    /// The query of the authoritative remote state failed.
    RemoteQueryFailed { key: String, reason: String },
    /// The recorded thread or session awaits input, but the entry is not
    /// `Supported` for continuing it (or is attach-only), so recovery does
    /// not continue it.
    RemoteContinuationUnsupported {
        key: String,
        id: String,
        reason: String,
    },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownSoftware { name } => write!(f, "unknown agent software {name:?}"),
            Self::AmbiguousSoftwareName { name, wire, alias } => write!(
                f,
                "agent name {name:?} is ambiguous: it is {wire:?} on the wire and {alias:?} as \
                 an alias"
            ),
            Self::UnsupportedBackend { software, backend } => {
                write!(
                    f,
                    "{software:?} is not classified for the {backend} backend"
                )
            }
            Self::ProbeFailed { reason } => write!(f, "the capability probe failed: {reason}"),
            Self::ProbeDigestInvalid { digest } => {
                write!(
                    f,
                    "the probe's executable digest {digest:?} is not sha256:<hex>"
                )
            }
            Self::VersionUnreadable { output } => {
                write!(f, "no version can be read from {output:?}")
            }
            Self::NoTestedVersionRange { key } => {
                write!(f, "{key} declares no tested version range")
            }
            Self::VersionOutsideRange { key, version } => {
                write!(f, "version {version} is outside the tested range of {key}")
            }
            Self::ProbeUndeclared { key, reason } => {
                write!(f, "{key} declares no probe: {reason}")
            }
            Self::NotSupported { key, disposition } => {
                write!(f, "{key} is not supported for supervision: {disposition:?}")
            }
            Self::NoResumeRecipe { key, reason } => {
                write!(f, "{key} has no native resume recipe: {reason}")
            }
            Self::NoSessionWriter { key, store } => write!(
                f,
                "Agent Harbor has no session writer for {key}, so it cannot produce the native \
                 store ({store}) its resume reads"
            ),
            Self::RecordIncomplete { field } => {
                write!(f, "the session record has no {field} to recover with")
            }
            Self::UnknownIntegrationKind { kind } => {
                write!(f, "integration kind {kind:?} names no recovery backend")
            }
            Self::RevisionNotMigrated { recorded, current } => write!(
                f,
                "the recorded capability {recorded} is not the current {current}, and no \
                 compatible migration lists the pair"
            ),
            Self::SelectionRefusedAtAdmission { selection } => write!(
                f,
                "the launch recorded its capability selection as {selection:?}, so it was never \
                 promised supervision"
            ),
            Self::NotRemoteStrategy { key } => {
                write!(f, "{key} is no remote or attach-only recovery strategy")
            }
            Self::RemoteIdentityKindMismatch {
                key,
                expected,
                recorded,
            } => write!(
                f,
                "the recorded identity is a {recorded:?}, but {key} is identified by a {expected:?}"
            ),
            Self::RemoteIdentityNotFound { key, id } => write!(
                f,
                "the provider of {key} has no {id:?}; recovery creates nothing in its place"
            ),
            Self::RemoteStateTerminal { key, id } => {
                write!(f, "{id:?} of {key} is terminal at the provider")
            }
            Self::RemoteStateAmbiguous { key, id, detail } => write!(
                f,
                "the remote state of {key} does not name exactly {id:?}: {detail}"
            ),
            Self::RemoteQueryUnsupported { key, reason } => write!(
                f,
                "the provider of {key} cannot report the recorded state: {reason}"
            ),
            Self::RemoteQueryFailed { key, reason } => {
                write!(f, "the remote state query of {key} failed: {reason}")
            }
            Self::RemoteContinuationUnsupported { key, id, reason } => write!(
                f,
                "{id:?} of {key} awaits input, but recovery does not continue it: {reason}"
            ),
        }
    }
}

impl std::error::Error for Refusal {}

/// The native resume recipe of one integration, with what rendering it needs.
/// Every surface that resumes an agent by its own command line renders from
/// this, so they cannot disagree on the spelling.
#[derive(Debug, Clone, Copy)]
pub struct ResumeRecipe<'a> {
    /// The capability the recipe belongs to; `None` only for a test-only
    /// entry ([`test_only`]), which no production lookup returns.
    pub capability: Option<&'a RecoveryCapability>,
    /// The identity format the native id is checked against.
    pub id_format: &'a IdFormat,
    /// The recipe.
    pub recipe: &'a LaunchRecipe,
}

impl ResumeRecipe<'_> {
    /// The executable the recipe runs (`claude`, `codex`, `agy`).
    pub fn program(&self) -> &str {
        &self.recipe.program
    }

    /// [`LaunchRecipe::passthrough_args`]: what an `ah <agent>` launcher
    /// hands the agent after `--` to resume `native_id`.
    pub fn passthrough_args(&self, native_id: &str) -> Result<Vec<String>, RenderError> {
        self.recipe.passthrough_args(self.id_format, native_id)
    }

    /// [`LaunchRecipe::direct_argv`]: the direct command's arguments, run in
    /// the caller's own environment and working directory.
    pub fn direct_argv(
        &self,
        native_id: &str,
        prompt: Option<&str>,
    ) -> Result<Vec<String>, RenderError> {
        self.recipe.direct_argv(self.id_format, native_id, prompt)
    }

    /// [`LaunchRecipe::render_argv`]: the direct command's arguments.
    pub fn render_argv(&self, input: &RenderInput) -> Result<Vec<OsString>, RenderError> {
        self.recipe.render_argv(self.id_format, input)
    }
}

/// What a probe of the actual binary or backend returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ProbeOutcome {
    Succeeded {
        /// The raw version output (`codex-cli 0.165.0`).
        version_output: String,
        /// `sha256:<hex>` of the resolved executable.
        executable_digest: String,
    },
    Failed {
        reason: String,
    },
}

/// A probed, version-matched entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Selection<'a> {
    pub capability: &'a RecoveryCapability,
    pub version: semver::Version,
    pub executable_digest: String,
    pub revision_id: String,
}

/// The admission decision for a supervised launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Admission {
    /// Supervision is promised under `revision_id`.
    Supervised { revision_id: String },
    /// Only an explicit best-effort mode is offered; `weaker_behavior` must be
    /// shown before consent.
    BestEffortRequiresConsent {
        revision_id: String,
        weaker_behavior: String,
    },
}

impl Registry {
    /// Every entry.
    pub fn entries(&self) -> &[RecoveryCapability] {
        &self.entries
    }

    /// The backends `software` is classified for, each once, in registry
    /// order.
    pub fn backends_of(&self, software: AgentSoftware) -> Vec<Backend> {
        let mut backends = Vec::new();
        for entry in self.entries.iter().filter(|entry| entry.key.software == software) {
            if !backends.contains(&entry.key.backend) {
                backends.push(entry.key.backend);
            }
        }
        backends
    }

    /// Every entry of canonical `software` through `backend`, one per tested
    /// version range, the classification first. Empty when the pair is not
    /// classified.
    pub fn entries_of(
        &self,
        software: AgentSoftware,
        backend: Backend,
    ) -> Vec<&RecoveryCapability> {
        self.entries
            .iter()
            .filter(|entry| entry.key.software == software && entry.key.backend == backend)
            .collect()
    }

    /// The classification of canonical `software` through `backend`: the
    /// pair's first entry (see the module documentation). A lookup that has
    /// a probed version selects by it instead ([`Self::select_software`],
    /// [`Self::entry_for_version`]).
    pub fn classification(
        &self,
        software: AgentSoftware,
        backend: Backend,
    ) -> Result<&RecoveryCapability, Refusal> {
        self.entries_of(software, backend)
            .into_iter()
            .next()
            .ok_or(Refusal::UnsupportedBackend { software, backend })
    }

    /// The entry of canonical `software` through `backend` whose tested
    /// range contains `version`, as selection by probe finds it, without the
    /// probe's own checks. Refused as selection refuses: the pair is not
    /// classified, declares no tested range, or no range holds `version`.
    pub fn entry_for_version(
        &self,
        software: AgentSoftware,
        backend: Backend,
        version: &semver::Version,
    ) -> Result<&RecoveryCapability, Refusal> {
        let entries = self.entries_of(software, backend);
        if entries.is_empty() {
            return Err(Refusal::UnsupportedBackend { software, backend });
        }
        entry_in_range(&entries, version)
    }

    /// The entry for a software *name* (any canonical alias or REST wire
    /// name) through `backend`. Unknown and ambiguous names fail closed.
    pub fn classify_name(
        &self,
        name: &str,
        backend: Backend,
    ) -> Result<&RecoveryCapability, Refusal> {
        self.classification(canonical_software(name)?, backend)
    }

    /// Select the entry for a probed binary: the probe must have succeeded,
    /// name a valid executable digest and a version inside the entry's tested
    /// range.
    pub fn select(
        &self,
        name: &str,
        backend: Backend,
        probe: &ProbeOutcome,
    ) -> Result<Selection<'_>, Refusal> {
        self.select_software(canonical_software(name)?, backend, probe)
    }

    /// [`Self::select`] for canonical `software`, as admission has it: the
    /// entry of the pair whose tested range holds the probed version.
    pub fn select_software(
        &self,
        software: AgentSoftware,
        backend: Backend,
        probe: &ProbeOutcome,
    ) -> Result<Selection<'_>, Refusal> {
        let entries = self.entries_of(software, backend);
        if entries.is_empty() {
            return Err(Refusal::UnsupportedBackend { software, backend });
        }
        select_among(&entries, probe)
    }

    /// What must be probed before `software` through `backend` can be
    /// selected. An entry that declares no probe, or no tested version range,
    /// can never be selected whatever a probe returns, so it is refused here
    /// and nothing is run (§6: a probe must succeed before supervision is
    /// promised; an undeclared range matches no version).
    ///
    /// With several entries the pair is planned when any entry declares a
    /// probe and a tested range; the coverage test requires the entries with
    /// a tested range to declare the same probe, so the plan is theirs.
    pub fn probe_plan(
        &self,
        software: AgentSoftware,
        backend: Backend,
    ) -> Result<&ProbeSpec, Refusal> {
        let entries = self.entries_of(software, backend);
        let first = entries.first().ok_or(Refusal::UnsupportedBackend { software, backend })?;
        let probed = probed_entries(&entries).ok_or_else(|| Refusal::ProbeUndeclared {
            key: first.key.to_string(),
            reason: undeclared_probe_reason(first),
        })?;
        probed
            .iter()
            .find(|entry| matches!(entry.key.versions, VersionRange::Tested { .. }))
            .map(|entry| &entry.probe)
            .ok_or_else(|| Refusal::NoTestedVersionRange {
                key: probed[0].key.to_string(),
            })
    }

    /// Re-resolve a recorded capability revision at recovery (§6, §4 step
    /// 10). The current entries of `software` through `backend` are the
    /// registry's. Recovery proceeds only when
    ///
    /// - `recorded_revision` is the current revision of one of them, or
    ///   `migrations` lists exactly the pair (recorded, that entry's
    ///   current revision): pairs are not chained, so every accepted step is
    ///   a stated one; and
    /// - the fresh `probe` selects that same entry, exactly as admission
    ///   does (succeeded, valid digest, version inside its tested range). A
    ///   version in another entry's range is outside the recorded one's.
    ///
    /// Anything else is a [`Refusal`]; nothing falls back to another entry
    /// on its own.
    pub fn select_for_recovery<'a>(
        &'a self,
        software: AgentSoftware,
        backend: Backend,
        recorded_revision: &str,
        probe: &ProbeOutcome,
        migrations: &[CompatibleMigration<'_>],
    ) -> Result<RecoverySelection<'a>, Refusal> {
        let entries = self.entries_of(software, backend);
        if entries.is_empty() {
            return Err(Refusal::UnsupportedBackend { software, backend });
        }
        let current = entries.iter().map(|entry| (entry, entry.revision_id()));
        let mut migrated = false;
        let mut target = None;
        for (entry, revision) in current.clone() {
            if revision == recorded_revision {
                target = Some(*entry);
                break;
            }
            if migrations
                .iter()
                .any(|migration| migration.from == recorded_revision && migration.to == revision)
            {
                target = Some(*entry);
                migrated = true;
                break;
            }
        }
        let Some(capability) = target else {
            return Err(Refusal::RevisionNotMigrated {
                recorded: recorded_revision.to_string(),
                current: current.map(|(_, revision)| revision).collect::<Vec<_>>().join(", "),
            });
        };
        Ok(RecoverySelection {
            selection: select_entry(capability, probe)?,
            recorded_revision: recorded_revision.to_string(),
            migrated,
        })
    }

    /// A registry of exactly `entries`, for tests that change an entry (a
    /// recipe bump) and must see what recovery then decides. Production code
    /// reads [`registry`] only.
    pub fn from_entries(entries: Vec<RecoveryCapability>) -> Self {
        Self { entries }
    }

    /// The native resume recipe of canonical `software`: the resume
    /// operation of its native CLI entry, when that is a launch. Every other
    /// software, and an operation that is a protocol request or undeclared,
    /// is refused; nothing falls back to a generic spelling.
    pub fn native_resume(&self, software: AgentSoftware) -> Result<ResumeRecipe<'_>, Refusal> {
        let capability = self.classification(software, Backend::NativeCli)?;
        match &capability.operations.resume {
            Operation::Launch { recipe } => Ok(ResumeRecipe {
                capability: Some(capability),
                id_format: &capability.identity.format,
                recipe,
            }),
            Operation::Protocol { method, .. } => Err(Refusal::NoResumeRecipe {
                key: capability.key.to_string(),
                reason: format!("its resume is the protocol request {method}"),
            }),
            Operation::Unsupported { reason } | Operation::Undeclared { reason } => {
                Err(Refusal::NoResumeRecipe {
                    key: capability.key.to_string(),
                    reason: reason.clone(),
                })
            }
        }
    }

    /// The native resume recipe of `software` when Agent Harbor can also
    /// write the session it resumes: the entry has a production session
    /// writer (§7.3, an AHR import mode). This is the condition under which a
    /// fork or a dormant session is restored by resuming the agent rather
    /// than by replaying its prompts.
    pub fn seeded_resume(&self, software: AgentSoftware) -> Result<ResumeRecipe<'_>, Refusal> {
        let resume = self.native_resume(software)?;
        let capability = resume.capability.expect("a registry lookup names its capability");
        if capability.ahr_import.is_none() {
            let store = match &capability.materialization {
                Materialization::NativeStore { location } => location.clone(),
                Materialization::ProviderQuery => "the provider's state".to_string(),
                Materialization::ProtocolLoad => "the protocol's session".to_string(),
                Materialization::Undeclared { reason } => reason.clone(),
            };
            return Err(Refusal::NoSessionWriter {
                key: capability.key.to_string(),
                store,
            });
        }
        Ok(resume)
    }

    /// The software whose sessions Agent Harbor can write and then resume
    /// natively ([`Self::seeded_resume`]), in `AgentSoftware::all()` order:
    /// the cells of the native resume history matrix.
    pub fn seeded_resume_software(&self) -> Vec<AgentSoftware> {
        AgentSoftware::all()
            .iter()
            .copied()
            .filter(|software| self.seeded_resume(*software).is_ok())
            .collect()
    }

    /// The software whose own sessions are resumed by their recorded native
    /// id, with no session Agent Harbor writes: the native CLI resumes by a
    /// launch recipe ([`Self::native_resume`]), Agent Harbor has no session
    /// writer for it (no AHR import, so [`Self::seeded_resume`] refuses it),
    /// and the session's state is not held only by the vendor's server (a
    /// remote thread is queried first, `specs/Agent-Session-Supervision.md`
    /// SS-9). In `AgentSoftware::all()` order: the native-id cells of the
    /// native resume history matrix, each of which proves the resume of a
    /// session the agent itself created.
    pub fn native_id_resume_software(&self) -> Vec<AgentSoftware> {
        AgentSoftware::all()
            .iter()
            .copied()
            .filter(|software| {
                self.native_resume(*software).is_ok_and(|resume| {
                    resume.capability.is_some_and(|capability| {
                        capability.ahr_import.is_none()
                            && capability.state_authority != StateAuthority::Remote
                    })
                })
            })
            .collect()
    }

    /// Decide a supervised launch for a selection: only a `Supported` entry
    /// is admitted; otherwise the entry's incompatibility policy either
    /// refuses or offers explicit best-effort.
    pub fn admit_supervised(&self, selection: &Selection<'_>) -> Result<Admission, Refusal> {
        let capability = selection.capability;
        if capability.supervision_promised() {
            return Ok(Admission::Supervised {
                revision_id: selection.revision_id.clone(),
            });
        }
        match (&capability.disposition, &capability.incompatibility) {
            (_, IncompatibilityPolicy::BestEffortWithConsent { weaker_behavior }) => {
                Ok(Admission::BestEffortRequiresConsent {
                    revision_id: selection.revision_id.clone(),
                    weaker_behavior: weaker_behavior.clone(),
                })
            }
            (disposition, IncompatibilityPolicy::Refuse) => Err(Refusal::NotSupported {
                key: capability.key.to_string(),
                disposition: disposition.clone(),
            }),
        }
    }
}

/// Canonicalize a software name. The REST wire spelling (the exact variant
/// name) and the alias registry are both consulted; when they disagree
/// (`Cursor` is the GUI on the wire but `cursor` is the CLI alias;
/// `AntiGravity` is the CLI on the wire but normalizes to the `antigravity`
/// GUI alias) the name is refused, so a spelling never silently selects a
/// different safety policy (§6, last paragraph).
pub fn canonical_software(name: &str) -> Result<AgentSoftware, Refusal> {
    let wire =
        serde_json::from_value::<AgentSoftware>(serde_json::Value::String(name.to_string())).ok();
    let alias = AgentSoftware::from_str_flexible(name);
    match (wire, alias) {
        (Some(wire), Some(alias)) if wire != alias => Err(Refusal::AmbiguousSoftwareName {
            name: name.to_string(),
            wire,
            alias,
        }),
        (Some(software), _) | (None, Some(software)) => Ok(software),
        (None, None) => Err(Refusal::UnknownSoftware {
            name: name.to_string(),
        }),
    }
}

/// Select `capability` for a probe outcome: the probe must have succeeded,
/// name a valid executable digest and a version inside the tested range.
fn select_entry<'a>(
    capability: &'a RecoveryCapability,
    probe: &ProbeOutcome,
) -> Result<Selection<'a>, Refusal> {
    select_among(&[capability], probe)
}

/// The entries of `entries` that declare a probe, or `None` when none does.
fn probed_entries<'a>(entries: &[&'a RecoveryCapability]) -> Option<Vec<&'a RecoveryCapability>> {
    let probed: Vec<_> = entries
        .iter()
        .copied()
        .filter(|entry| !matches!(entry.probe, ProbeSpec::Undeclared { .. }))
        .collect();
    (!probed.is_empty()).then_some(probed)
}

/// Why `entry` declares no probe (its own reason).
fn undeclared_probe_reason(entry: &RecoveryCapability) -> String {
    match &entry.probe {
        ProbeSpec::Undeclared { reason } => reason.clone(),
        _ => String::new(),
    }
}

/// The entry of `entries` (one software × backend pair) whose tested range
/// holds `version`. None does: no entry declares a tested range, or the
/// version is outside every declared one (the refusal names them all).
fn entry_in_range<'a>(
    entries: &[&'a RecoveryCapability],
    version: &semver::Version,
) -> Result<&'a RecoveryCapability, Refusal> {
    let tested: Vec<_> = entries
        .iter()
        .copied()
        .filter(|entry| matches!(entry.key.versions, VersionRange::Tested { .. }))
        .collect();
    if tested.is_empty() {
        return Err(Refusal::NoTestedVersionRange {
            key: entries.first().map(|entry| entry.key.to_string()).unwrap_or_default(),
        });
    }
    tested
        .iter()
        .copied()
        .find(|entry| entry.key.versions.contains(version))
        .ok_or_else(|| Refusal::VersionOutsideRange {
            key: tested.iter().map(|entry| entry.key.to_string()).collect::<Vec<_>>().join(", "),
            version: version.to_string(),
        })
}

/// Select among the entries of one software × backend pair for a probe
/// outcome: some entry must declare a probe, the probe must have succeeded
/// and name a valid executable digest, and its version must be inside the
/// tested range of an entry that declares a probe. The ranges of a pair do
/// not overlap (the coverage test), so at most one entry holds the version.
fn select_among<'a>(
    entries: &[&'a RecoveryCapability],
    probe: &ProbeOutcome,
) -> Result<Selection<'a>, Refusal> {
    let first = entries.first().expect("a classified pair has an entry");
    let probed = probed_entries(entries).ok_or_else(|| Refusal::ProbeUndeclared {
        key: first.key.to_string(),
        reason: undeclared_probe_reason(first),
    })?;
    let (version_output, executable_digest) = match probe {
        ProbeOutcome::Failed { reason } => {
            return Err(Refusal::ProbeFailed {
                reason: reason.clone(),
            });
        }
        ProbeOutcome::Succeeded {
            version_output,
            executable_digest,
        } => (version_output, executable_digest),
    };
    if !is_sha256_address(executable_digest) {
        return Err(Refusal::ProbeDigestInvalid {
            digest: executable_digest.clone(),
        });
    }
    let version = probe_version(version_output).ok_or_else(|| Refusal::VersionUnreadable {
        output: version_output.clone(),
    })?;
    let capability = entry_in_range(&probed, &version)?;
    Ok(Selection {
        capability,
        version,
        executable_digest: executable_digest.clone(),
        revision_id: capability.revision_id(),
    })
}

/// The version a probe's output reports: `parse_agent_version` of the
/// output, or, when it reads none, of the output with one full stop that
/// ends a token removed. A version can end a sentence: GitHub Copilot CLI
/// 1.0.40 answers `--version` with `GitHub Copilot CLI 1.0.40.`. Only one
/// stop is removed, so `1.0.40..` and `1.0.` stay unreadable.
fn probe_version(output: &str) -> Option<semver::Version> {
    parse_agent_version(output).or_else(|| {
        let stripped: Vec<&str> = output
            .split_whitespace()
            .map(|token| token.strip_suffix('.').unwrap_or(token))
            .collect();
        parse_agent_version(&stripped.join(" "))
    })
}

/// Whether `text` is `sha256:` followed by 64 lowercase hex digits.
pub fn is_sha256_address(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn s(text: &str) -> String {
    text.to_string()
}

fn declared(text: &str) -> Declared<String> {
    Declared::of(s(text))
}

fn path_env(name: &str) -> EnvBinding {
    EnvBinding {
        name: s(name),
        value: EnvValue::PathRef {
            role: PathRole::NativeStoreRoot,
        },
        required: true,
    }
}

/// An optional API-key binding. The variable is the first of the agent's
/// credential role in `ah-agents` `llm_credentials.rs`; an operator who holds
/// an OAuth login in the agent home has none, so it is optional.
fn credential_env(name: &str, software: AgentSoftware) -> EnvBinding {
    EnvBinding {
        name: s(name),
        value: EnvValue::SecretRef {
            reference: SecretRef {
                id: format!("agent-credential:{}", software.cli_arg()),
            },
        },
        required: false,
    }
}

fn id_option(flag: &str) -> ArgPart {
    ArgPart::NativeId {
        slot: ValueSlot::Option { flag: s(flag) },
    }
}

/// The dangling-tool-call data of `software`, the knowledge previously held
/// only in the doc comment of
/// `AgentSoftware::interrupted_subagent_resume_behavior` (last verified
/// 2026-04-30).
fn dangling(software: AgentSoftware) -> DanglingToolCalls {
    let (behavior, evidence) = match software {
        AgentSoftware::Claude => (
            Dangling::DropDanglingCall,
            declared("Claude Code 2.1.77: diagnostic E2E (real binary + mock LLM)"),
        ),
        AgentSoftware::Goose => (
            Dangling::DropDanglingCall,
            declared("Goose 1.23.2: source analysis of conversation/mod.rs fix_tool_calling()"),
        ),
        AgentSoftware::AntiGravity => (
            Dangling::DropDanglingCall,
            Declared::undeclared(
                "agent.rs classifies agy as DropDanglingCall without naming a version or method",
            ),
        ),
        AgentSoftware::Codex => (
            Dangling::SynthesizeAbortedResult,
            declared(
                "Codex 0.118.0: source analysis of codex-rs normalize.rs ensure_call_outputs_present()",
            ),
        ),
        AgentSoftware::Opencode => (
            Dangling::SessionCorrupts,
            declared("OpenCode 1.2.27: upstream issue anomalyco/opencode#21326"),
        ),
        AgentSoftware::Zcode => (
            Dangling::SynthesizeAbortedResult,
            declared(
                "ZCode 0.18.0 (tag v4.0.0): source analysis of packages/core/src/agent/\
                 session-history-hydrator.ts addToolResultsFromParts(), which answers a tool \
                 part left pending or running with INTERRUPTED_TOOL_RESULT",
            ),
        ),
        _ => (
            Dangling::NotApplicable,
            Declared::undeclared("agent.rs records no dangling-tool-call behavior for this agent"),
        ),
    };
    DanglingToolCalls { behavior, evidence }
}

/// Declare the AHR import of a native entry (§7.3) and the target's own
/// compaction behaviour, and bump the entry's revision by one: the revision
/// before it recorded only the import mode (M2 P3, 2026-11-13). Call it after
/// any other revision assignment of the entry.
fn set_ahr_import(
    entry: &mut RecoveryCapability,
    mode: AhrImportMode,
    target_compaction: Declared<String>,
) {
    entry.ahr_import = Some(AhrImportDeclaration::new(mode, target_compaction));
    entry.revision += 1;
}

/// The conservative skeleton every entry starts from: nothing declared, the
/// supervised launch refused, the disposition unproven.
fn base(software: AgentSoftware, backend: Backend, identity: IdentityKind) -> RecoveryCapability {
    let native = matches!(backend, Backend::NativeCli | Backend::AppServer);
    RecoveryCapability {
        key: CapabilityKey {
            software,
            backend,
            versions: VersionRange::Undeclared,
        },
        revision: 1,
        identity: DurableIdentity {
            kind: identity,
            format: IdFormat::opaque(),
            discovery: DiscoveryMethod::Undeclared {
                reason: s("no source states how the identity is discovered"),
            },
        },
        state_authority: StateAuthority::Local,
        materialization: Materialization::Undeclared {
            reason: s("no source states where the resumable state lives"),
        },
        operations: Operations {
            resume: Operation::Undeclared {
                reason: s("no source states a resume operation"),
            },
            attach: Operation::Undeclared {
                reason: s(
                    "no vendor attach operation is stated; reattachment to a surviving \
                           execution is the runner hand-over, not an agent operation",
                ),
            },
            request_status: Operation::Undeclared {
                reason: s("no source states a request-status operation"),
            },
        },
        wake: WakeBehavior::ResumeWithPrompt,
        wake_evidence: Declared::undeclared("resume_behavior is not measured for this entry"),
        prompt_transport: PromptTransport::Undeclared,
        credentials: Declared::undeclared("no source states how credentials survive a resume"),
        completion: CompletionPredicate {
            accepted_proofs: vec![CompletionProofKind::AuthorizedTerminalDecision],
            turn_end_signal: Declared::undeclared("no turn-finished signal is declared"),
        },
        active_execution: ActiveExecutionProof::SupervisedProcessTree,
        containment: Containment::SupervisorProcessTree,
        request_history: RequestHistory::Undeclared {
            reason: s("no source states how request delivery is checked"),
        },
        ambiguous_boundaries: if native {
            vec![
                s(
                    "the recovery prompt was written to the agent but its native transcript does \
                   not yet show it",
                ),
                s("the execution ended between a tool call and the record of its result"),
            ]
        } else {
            vec![s("a request was sent and its acknowledgement was lost")]
        },
        live_upgrade: LiveUpgradeDeclaration::absent(
            "the agent's spec under specs/3rd-Party-Agents/ has no Live-upgrade declaration block",
        ),
        platforms: Declared::undeclared(NO_PLATFORM_EVIDENCE),
        probe: ProbeSpec::Undeclared {
            reason: s("no probe is declared for this entry"),
        },
        incompatibility: IncompatibilityPolicy::Refuse,
        dangling_tool_calls: dangling(software),
        ahr_import: None,
        disposition: TestDisposition::Unproven {
            reason: s(UNPROVEN_NO_SCENARIO),
        },
        sources: Vec::new(),
    }
}

fn version_probe(program: &str) -> ProbeSpec {
    ProbeSpec::VersionCommand {
        program: s(program),
        version_args: vec![s("--version")],
    }
}

/// An ACP adapter entry: the session resumes by `session/load`, only when the
/// adapter negotiates `loadSession` (§6: "never infer support from a display
/// name").
///
/// An ACP session has no self-completion path (SS-16, operator decision
/// 2026-11-23): the protocol has no session-terminal event (a `stopReason`
/// ends one prompt turn, which is a wait for the operator, SS-11), so the
/// entry accepts no completion proof. It ends only by an authorized terminal
/// action of the operator, or of the main manager examining a turn-ended
/// session.
fn acp_entry(software: AgentSoftware, launch: &str) -> RecoveryCapability {
    let mut entry = base(software, Backend::AcpAdapter, IdentityKind::ProtocolSession);
    // r2 (2026-11-23, M3 P4): `protocol_terminal` is no longer an accepted
    // completion proof (SS-16).
    entry.revision = 2;
    entry.identity.discovery = DiscoveryMethod::ProtocolNegotiation;
    entry.materialization = Materialization::ProtocolLoad;
    entry.operations.resume = Operation::Protocol {
        method: s("session/load"),
        reference: s(ACP_SESSION_LOAD),
    };
    entry.prompt_transport = PromptTransport::ProtocolMessage;
    entry.completion.accepted_proofs = vec![CompletionProofKind::AuthorizedTerminalDecision];
    entry.active_execution = ActiveExecutionProof::ProtocolSession;
    entry.probe = ProbeSpec::ProtocolNegotiation {
        required_capabilities: vec![s("loadSession")],
    };
    entry.sources = vec![
        format!("ah-domain-types agent.rs acp_binary_name/acp_args: `{launch}`"),
        s("ah-agents agent_init.rs: loadSession capability negotiation"),
    ];
    entry
}

/// A provider-hosted cloud entry: reconnect while active, retry only through a
/// proven idempotent provider operation (§6 baseline table).
fn cloud_entry(software: AgentSoftware) -> RecoveryCapability {
    let mut entry = base(software, Backend::Cloud, IdentityKind::RemoteJob);
    entry.state_authority = StateAuthority::Remote;
    entry.materialization = Materialization::ProviderQuery;
    entry.wake = WakeBehavior::AttachOnly;
    entry.completion.accepted_proofs = vec![
        CompletionProofKind::ProviderTerminalJob,
        CompletionProofKind::AuthorizedTerminalDecision,
    ];
    entry.active_execution = ActiveExecutionProof::ProviderQuery;
    entry.containment = Containment::ProviderManaged;
    entry.ambiguous_boundaries = vec![
        s("a job-creation request whose response was lost"),
        s("a follow-up message whose acknowledgement was lost"),
    ];
    entry.sources = vec![s(
        "Agent-Session-Supervision.md §6 baseline: Cloud Codex, Copilot, \
                            Cursor, and Jules",
    )];
    entry
}

/// A desktop GUI entry: provider-specific attach/import (§6 baseline table).
fn gui_entry(software: AgentSoftware, source: &str) -> RecoveryCapability {
    let mut entry = base(software, Backend::Gui, IdentityKind::ProviderConversation);
    entry.state_authority = StateAuthority::Hybrid;
    entry.wake = WakeBehavior::AttachOnly;
    entry.active_execution = ActiveExecutionProof::Undeclared;
    entry.containment = Containment::ExternalApplication;
    entry.sources = vec![
        s("Agent-Session-Supervision.md §6 baseline: Cursor and AntiGravity GUI"),
        s(source),
    ];
    entry
}

// ---------------------------------------------------------------------------
// The entries
// ---------------------------------------------------------------------------

fn build_entries() -> Vec<RecoveryCapability> {
    vec![
        claude_native(),
        claude_native_2_1_322(),
        acp_entry(AgentSoftware::Claude, "claude-code-acp"),
        codex_native(),
        codex_native_0_154_0(),
        acp_entry(AgentSoftware::Codex, "codex-acp"),
        codex_app_server(),
        copilot_native(),
        copilot_native_1_0_40(),
        gemini_native(),
        gemini_native_0_40_1(),
        opencode_native(),
        opencode_native_1_14_31(),
        acp_entry(AgentSoftware::Opencode, "opencode acp"),
        qwen_native(),
        qwen_native_0_23_4(),
        cursor_cli_native(),
        cursor_cli_native_2026_9_28(),
        gui_entry(
            AgentSoftware::Cursor,
            "specs/3rd-Party-Agents/Cursor.md (GUI; no resume operation stated)",
        ),
        goose_native(),
        goose_native_1_50_1(),
        acp_entry(AgentSoftware::Goose, "goose acp"),
        grok_native(),
        grok_native_0_2_82(),
        acp_entry(AgentSoftware::Grok, "grok agent stdio"),
        amp_native(),
        muse_native(),
        muse_native_1_4_14(),
        zcode_native(),
        minimax_code_native(),
        antigravity_cli_native(),
        antigravity_cli_native_1_2_3(),
        gui_entry(
            AgentSoftware::Antigravity,
            "specs/3rd-Party-Agents/AntiGravity.md § Session continuation (GUI conversations \
             addressed through the local /_agentapi/ service)",
        ),
        acp_entry(AgentSoftware::Acp, "acp-client stdio"),
        cloud_entry(AgentSoftware::CloudCodex),
        cloud_entry(AgentSoftware::CloudCopilot),
        cloud_entry(AgentSoftware::CloudCursor),
        cloud_entry(AgentSoftware::CloudJules),
    ]
}

fn claude_native() -> RecoveryCapability {
    let software = AgentSoftware::Claude;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    // r2 (2026-11-13, NI-M5): the live-upgrade declaration's sub-agent report
    // is the task ledger, no longer the PreToolUse / SubagentStop hooks.
    // `set_ahr_import` below bumps it to r3 (2026-11-13, M2 P3), and the
    // promotion to Supported at its end to r4 (2026-11-14, M2 P5).
    entry.revision = 2;
    entry.key.versions = VersionRange::tested("2.1.312", "2.1.312");
    entry.identity = DurableIdentity {
        kind: IdentityKind::LocalSession,
        format: IdFormat::Uuid,
        discovery: DiscoveryMethod::FixedAtLaunch {
            flag: s("--session-id"),
        },
    };
    let store = "$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl";
    entry.materialization = Materialization::NativeStore { location: s(store) };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("claude"),
            argv: vec![
                ArgPart::Model,
                ArgPart::Approval,
                id_option("--resume"),
                ArgPart::Prompt {
                    slot: PromptSlot::Positional {
                        always_end_of_options: true,
                    },
                },
            ],
            env: vec![
                path_env("CLAUDE_CONFIG_DIR"),
                credential_env("ANTHROPIC_API_KEY", software),
            ],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared(
                "the Claude launcher passes no sandbox flag; Agent Harbor's sandbox contains it",
            ),
            approval: OptionPreservation::Flag {
                value_flag: Some(s("--permission-mode")),
                bypass_switch: Some(s("--dangerously-skip-permissions")),
            },
            // claude.rs: "past `--` Claude parses nothing as an option", and
            // the launcher always puts `--` before an interactive prompt.
            parser: ParserConventions {
                joined_option_values: false,
                end_of_options: true,
            },
        },
    };
    entry.wake_evidence = declared(
        "resume_behavior measured on 2.1.312 (mock LLM): claude --resume starts no turn by \
         itself after a checkpoint or mid-turn stop",
    );
    entry.prompt_transport = PromptTransport::Argv;
    entry.credentials = declared(
        "the agent home's login, or ANTHROPIC_API_KEY (llm_credentials.rs CLAUDE_API_KEY_ROLE)",
    );
    entry.completion.turn_end_signal = declared("the Stop hook (verified, lab)");
    entry.request_history = RequestHistory::NativeTranscript { location: s(store) };
    entry.live_upgrade = LiveUpgradeDeclaration {
        source: declared("specs/3rd-Party-Agents/Claude-Code.md#live-upgrade-declaration"),
        resume: declared("claude --resume <id>; the id can be fixed at launch with --session-id"),
        quit: declared("/exit at the idle prompt (assumption)"),
        idle_prompt: declared(
            "the ❯ input box between two rules, mode line below (verified, 2.1.312)",
        ),
        turn_end_report: declared("the Stop hook → Session awaiting input (verified, lab)"),
        sub_agent_report: declared(
            "the task ledger: an async_launched toolUseResult starts the sub-agent, its \
             <task-notification> with a <status> ends it (measured, 2.1.312, NI-M5)",
        ),
        background_store: declared(
            "background shells and Monitor watchers are processes in the session tree and do \
             not survive a restart (verified, 2.1.312); wakeups/crons readable only from the \
             transcript (assumption)",
        ),
        watcher_classes: declared(
            "Bash call: ah-command-relay child; auto-backgrounded: relay keeper reparented to \
             the supervisor; Monitor: non-relayed shell child of claude (verified, 2.1.312)",
        ),
        rearm: declared(
            "2.1.312 lab: re-arms neither Monitor watchers nor a killed turn's background tail",
        ),
        resume_behavior: declared("2.1.312 lab: starts no turn by itself after either stop"),
        draft: declared("assumption: read from the input box on screen; no draft store known"),
        quirks: declared(
            "an auto-backgrounded task reported ended while its relay keeper ran on (verified)",
        ),
        tested_versions: declared(
            "2.1.312 (lab measurements; native resume by \
             test_session_supervision_native_resume_history_matrix)",
        ),
    };
    entry.probe = version_probe("claude");
    set_ahr_import(
        &mut entry,
        AhrImportMode::Native,
        declared(
            "auto-compacts when its context window fills: the PreCompact/PostCompact `auto` trigger (specs/3rd-Party-Agents/Claude-Code-Hooks.md § PreCompact)",
        ),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (ClaudeCode)"),
        s("ah-cli session_resume_archived.rs resume_argv"),
        s("ah-agents claude.rs launcher (--model, --permission-mode, \
           --dangerously-skip-permissions, `--` before the prompt)"),
        s(
            "specs/3rd-Party-Agents/Claude-Code.md § Session continuation, § Live-upgrade declaration",
        ),
        s(NATIVE_RESUME_HISTORY_MATRIX_SOURCE),
    ];
    entry.revision += 1;
    entry.disposition = supported_by_native_resume_history_matrix();
    entry
}

/// Claude Code 2.1.322, the dev shell's since cffd334524: the 2.1.312
/// entry's identity, recipe and code-stated declarations. On 2.1.322,
/// `claude --help` states the same options the recipe renders (`--resume`,
/// `--session-id`, `--model`, `--permission-mode`,
/// `--dangerously-skip-permissions`); a `--session-id` launch against the
/// mocked LLM wrote its transcript at the store the entry names; and the
/// native resume history matrix proves the resume of an imported session,
/// whose dangling call the production writer drops as the entry declares. A
/// Stop hook fired at the end of a mocked-LLM turn. The live-upgrade fields
/// and the wake evidence the lab measured on 2.1.312 are not measured on
/// 2.1.322.
///
/// The dangling-call behavior stays the agent's `DropDanglingCall`, which
/// the domain function and the writer follow, but its evidence is
/// undeclared: resumed with an unanswered `tool_use` in its own transcript,
/// 2.1.322 (and 2.1.312) closed the call itself with an error `tool_result`
/// instead of dropping it (issues/2026-11-16-the-registry-dangling-tool-call-
/// declarations-predate-the-tested-agent-versions.org).
fn claude_native_2_1_322() -> RecoveryCapability {
    let mut entry = version_entry(
        claude_native(),
        "2.1.322",
        supported_by_native_resume_history_matrix(),
    );
    // The 2.1.312 entry already names the matrix as a source.
    entry.sources.pop();
    entry.sources.push(s(
        "claude 2.1.322 --help (2026-11-17): the options the recipe and the identity use \
         (-r/--resume, --session-id, --model, --permission-mode, \
         --dangerously-skip-permissions) read as on 2.1.312; a `claude -p --session-id <uuid>` \
         turn against the mocked LLM wrote $CLAUDE_CONFIG_DIR/projects/<slug>/<uuid>.jsonl",
    ));
    entry.wake_evidence =
        Declared::undeclared("resume_behavior is measured on 2.1.312 only; unmeasured on 2.1.322");
    entry.completion.turn_end_signal =
        declared("the Stop hook (verified, 2.1.322: it fired at the end of a mocked-LLM turn)");
    entry.dangling_tool_calls.evidence = Declared::undeclared(
        "measured on 2.1.322 (mock LLM, 2026-11-17): resumed with an unanswered tool_use in its \
         transcript, claude closed the call itself with an is_error tool_result \
         (`[Tool call interrupted: the session ended before this call's result was recorded, \
         ...]`) rather than dropping it; the declared behavior awaits the registry's dangling \
         re-measurement",
    );
    let declaration = &mut entry.live_upgrade;
    declaration.idle_prompt = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.turn_end_report = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.sub_agent_report = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.background_store = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.watcher_classes = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.rearm = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.resume_behavior = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.quirks = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.tested_versions = declared(
        "2.1.322 (native resume by test_session_supervision_native_resume_history_matrix)",
    );
    entry
}

fn codex_native() -> RecoveryCapability {
    let software = AgentSoftware::Codex;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalThread);
    entry.key.versions = VersionRange::tested("0.165.0", "0.165.0");
    let store = "$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<thread>.jsonl";
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("the rollout's session_meta thread id (no flag sets it)"),
    };
    entry.materialization = Materialization::NativeStore { location: s(store) };
    let bypass = "--dangerously-bypass-approvals-and-sandbox";
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("codex"),
            argv: vec![
                ArgPart::Model,
                ArgPart::Sandbox,
                ArgPart::Approval,
                ArgPart::lit("resume"),
                ArgPart::NativeId {
                    slot: ValueSlot::Positional,
                },
                ArgPart::Prompt {
                    slot: PromptSlot::Positional {
                        always_end_of_options: false,
                    },
                },
            ],
            env: vec![
                path_env("CODEX_HOME"),
                credential_env("OPENAI_API_KEY", software),
            ],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::Flag {
                value_flag: Some(s("--sandbox")),
                bypass_switch: Some(s(bypass)),
            },
            approval: OptionPreservation::Flag {
                value_flag: Some(s("--ask-for-approval")),
                bypass_switch: Some(s(bypass)),
            },
            // clap: `--flag=value` and `--`; codex.rs puts `--` before an
            // option-like prompt.
            parser: ParserConventions {
                joined_option_values: true,
                end_of_options: true,
            },
        },
    };
    entry.wake_evidence = declared(
        "resume_behavior measured on 0.165.0 (mock LLM): codex resume starts no turn by itself",
    );
    entry.prompt_transport = PromptTransport::Argv;
    entry.credentials =
        declared("the CODEX_HOME login, or OPENAI_API_KEY (llm_credentials.rs codex role)");
    entry.completion.turn_end_signal =
        declared("notify agent-turn-complete and the rollout's task_complete (in code)");
    entry.request_history = RequestHistory::NativeTranscript { location: s(store) };
    entry.live_upgrade = LiveUpgradeDeclaration {
        source: declared("specs/3rd-Party-Agents/Codex.md#live-upgrade-declaration"),
        resume: declared("codex resume <id>; the id is the rollout's session_meta thread id"),
        quit: declared("assumption: /quit at the idle prompt"),
        idle_prompt: declared("the › composer line with the model line below (verified, 0.165.0)"),
        turn_end_report: declared("notify agent-turn-complete and rollout task_complete (in code)"),
        sub_agent_report: declared("assumption: none"),
        background_store: declared("assumption: background terminals are recorded in the rollout"),
        watcher_classes: declared("assumption: every command runs through the command relay"),
        rearm: declared("0.165.0 lab: a killed turn's background tail is gone and not re-armed"),
        resume_behavior: declared("0.165.0 lab: starts no turn by itself after either stop"),
        draft: declared("assumption: read from the › composer on screen"),
        quirks: declared("none recorded"),
        tested_versions: declared("codex-cli 0.165.0 (lab)"),
    };
    entry.probe = version_probe("codex");
    set_ahr_import(
        &mut entry,
        AhrImportMode::Native,
        declared(
            "compacts automatically as well as on /compact: compact_prompt applies to every local compaction, manual and automatic (specs/Persistent-Agents.md § Bounding an Accumulating Agent: Compaction)",
        ),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (Codex: `resume <id>`)"),
        s(
            "ah-agents codex.rs launcher (options before the passthrough `resume <id>`, \
           --model/--sandbox/--ask-for-approval, `--` before an option-like prompt)",
        ),
        s("ah-cli session_resume_archived.rs resume_argv"),
        s("specs/3rd-Party-Agents/Codex.md § Session continuation, § Live-upgrade declaration"),
    ];
    entry
}

/// Codex 0.154.0, the dev shell's: the 0.165.0 entry's identity, recipe and
/// code-stated declarations, which the native resume history matrix proves
/// on 0.154.0. The live-upgrade fields the lab measured on 0.165.0, and the
/// wake evidence, are not measured on 0.154.0.
fn codex_native_0_154_0() -> RecoveryCapability {
    let mut entry = version_entry(
        codex_native(),
        "0.154.0",
        supported_by_native_resume_history_matrix(),
    );
    entry.wake_evidence =
        Declared::undeclared("resume_behavior is measured on 0.165.0 only; unmeasured on 0.154.0");
    let declaration = &mut entry.live_upgrade;
    declaration.idle_prompt = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.rearm = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.resume_behavior = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.quirks = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.tested_versions = declared(
        "codex-cli 0.154.0 (native resume by test_session_supervision_native_resume_history_matrix)",
    );
    entry
}

fn codex_app_server() -> RecoveryCapability {
    let mut entry = base(
        AgentSoftware::Codex,
        Backend::AppServer,
        IdentityKind::LocalThread,
    );
    entry.operations.resume = Operation::Undeclared {
        reason: s(
            "neither code nor spec names the app-server thread-resume request; the code \
                   uses only thread/start, turn/start, thread/fork and thread/unsubscribe",
        ),
    };
    entry.prompt_transport = PromptTransport::ProtocolMessage;
    entry.sources = vec![
        s("ah-agents agent_fork/codex_app_server.rs"),
        s("Agent-Session-Supervision.md §6 baseline: Codex app-server thread resume"),
    ];
    entry
}

fn copilot_native() -> RecoveryCapability {
    let software = AgentSoftware::Copilot;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    // r2 (2026-12-11): the sources no longer cite `ah-cli resume_launch.rs
    // RESUME_OPTION`, a constant gone since M2 P2, when resume_launch.rs
    // began rendering this registry's recipe (`Registry::native_resume`).
    entry.revision = 2;
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("$HOME/.copilot/"),
    };
    entry.materialization = Materialization::NativeStore {
        location: s("$HOME/.copilot/"),
    };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("copilot"),
            argv: vec![ArgPart::Model, ArgPart::Approval, id_option("--resume")],
            env: vec![credential_env("GH_TOKEN", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("no sandbox flag is stated for copilot"),
            approval: OptionPreservation::Flag {
                value_flag: None,
                bypass_switch: Some(s("--allow-all-tools")),
            },
            // session_forker.rs agent_restore_support: `--resume[=<id>]`.
            parser: ParserConventions {
                joined_option_values: true,
                end_of_options: false,
            },
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.credentials = declared("GH_TOKEN/GITHUB_TOKEN (llm_credentials.rs copilot role)");
    entry.probe = version_probe("copilot");
    entry.sources = vec![
        s("ah-core session_forker.rs agent_restore_support (`--resume[=<id>]`; no writer)"),
        s("ah-agents copilot.rs launcher (--model, --allow-all-tools)"),
        s("specs/3rd-Party-Agents/GitHub-Copilot-CLI.md (`copilot --resume session-id`)"),
    ];
    entry
}

/// Copilot CLI 1.0.40, the dev shell's: native-id resume only (operator
/// decision 2026-11-15, `specs/Agent-Session-Supervision.md` SS-9). The
/// classification's recipe, `copilot --resume <id>`, measured on 1.0.40 and
/// proven by the native-id cell of the native resume history matrix
/// (2026-11-15). r2 (2026-12-11) is r1 without the classification's stale
/// `resume_launch.rs` source; a launch that probed 1.0.40 recorded r1, so r1
/// migrates to r2 by an explicit pair.
fn copilot_native_1_0_40() -> RecoveryCapability {
    let mut entry = native_id_version_entry(
        copilot_native(),
        "1.0.40",
        supported_by_native_resume_history_matrix(),
    );
    entry.revision = 2;
    entry
}

fn gemini_native() -> RecoveryCapability {
    let software = AgentSoftware::Gemini;
    let mut entry = base(
        software,
        Backend::NativeCli,
        IdentityKind::ProjectScopedSession,
    );
    // `gemini --resume` also takes `latest` and a list index
    // (third-party/gemini-cli packages/cli/src/config/config.ts), so neither
    // may be mistaken for a session id.
    entry.identity.format = IdFormat::Opaque {
        reserved: vec![s("latest")],
        reject_all_digits: true,
    };
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("the per-project chats directory (ConversationRecord JSONL sessionId)"),
    };
    entry.materialization = Materialization::NativeStore {
        location: s("~/.gemini/tmp/<project>/chats/"),
    };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("gemini"),
            argv: vec![ArgPart::Model, ArgPart::Approval, id_option("--resume")],
            env: vec![credential_env("GEMINI_API_KEY", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("the gemini launcher passes no sandbox flag"),
            approval: OptionPreservation::value_flag("--approval-mode"),
            // yargs (gemini-cli config.ts) reads `--resume=<id>`.
            parser: ParserConventions {
                joined_option_values: true,
                end_of_options: false,
            },
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.credentials = declared("GEMINI_API_KEY/GOOGLE_API_KEY (llm_credentials.rs gemini role)");
    entry.probe = version_probe("gemini");
    set_ahr_import(
        &mut entry,
        AhrImportMode::StructuredContext,
        declared(
            "compresses automatically: PreCompress fires with trigger `auto` before each automatic compression check (specs/3rd-Party-Agents/Gemini-CLI.md § Support for custom hooks)",
        ),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (Gemini: `--resume <id>`)"),
        s("ah-agents gemini.rs launcher (--model, --approval-mode)"),
        s("third-party/gemini-cli packages/cli/src/config/config.ts (`--resume`, alias -r)"),
        s("specs/3rd-Party-Agents/Gemini-CLI.md documents only `/chat resume <tag>`"),
    ];
    entry.disposition = TestDisposition::Unproven {
        reason: s(
            "the Gemini CLI spec does not document `--resume <id>`; the code and the \
                   upstream CLI agree on it. No real interrupted/resumed scenario yet",
        ),
    };
    entry
}

/// Gemini CLI 0.40.1, the dev shell's: the classification's identity and
/// `--resume <id>` recipe, which the native resume history matrix proves on
/// 0.40.1. The agent's spec carries no live-upgrade declaration.
fn gemini_native_0_40_1() -> RecoveryCapability {
    version_entry(
        gemini_native(),
        "0.40.1",
        supported_by_native_resume_history_matrix(),
    )
}

fn opencode_native() -> RecoveryCapability {
    let software = AgentSoftware::Opencode;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    entry.key.versions = VersionRange::tested("1.19.4", "1.19.4");
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("opencode.db"),
    };
    entry.materialization = Materialization::NativeStore {
        location: s("opencode.db"),
    };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("opencode"),
            argv: vec![
                ArgPart::Model,
                id_option("--session"),
                ArgPart::Prompt {
                    slot: PromptSlot::Option {
                        flag: s("--prompt"),
                    },
                },
            ],
            env: vec![credential_env("OPENCODE_API_KEY", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("the opencode launcher passes no sandbox flag"),
            approval: OptionPreservation::undeclared(
                "the opencode launcher passes no approval flag",
            ),
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.wake_evidence = declared(
        "resume_behavior measured on 1.19.4 (mock LLM): opencode --session starts no turn by itself",
    );
    entry.prompt_transport = PromptTransport::Argv;
    entry.credentials =
        declared("OPENCODE_API_KEY (or OPENAI_API_KEY/ANTHROPIC_API_KEY), llm_credentials.rs");
    entry.completion.turn_end_signal =
        declared("the root session.status idle event, read by the AH plugin (in code)");
    entry.live_upgrade = LiveUpgradeDeclaration {
        source: declared("specs/3rd-Party-Agents/OpenCode.md#live-upgrade-declaration"),
        resume: declared("opencode --session <id>; the id is in opencode.db"),
        quit: declared("assumption: /exit"),
        idle_prompt: Declared::undeclared("the declaration states only `assumption.`"),
        turn_end_report: declared("root session.status idle (AH plugin, in code)"),
        sub_agent_report: declared("assumption: child sessions in session.status"),
        background_store: declared("assumption: none beyond the process tree"),
        watcher_classes: declared("assumption: as the generic relay rules"),
        rearm: declared(
            "1.19.4 lab: a killed turn's background tail survived as an orphan, not re-armed",
        ),
        resume_behavior: declared("1.19.4 lab: starts no turn by itself after either stop"),
        draft: declared("assumption: read from the input box on screen"),
        quirks: declared("no AH_OPENCODE_BINARY override"),
        tested_versions: declared("1.19.4 (lab)"),
    };
    entry.probe = version_probe("opencode");
    set_ahr_import(
        &mut entry,
        AhrImportMode::StructuredContext,
        Declared::undeclared("specs/3rd-Party-Agents/OpenCode.md states no compaction behaviour"),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (OpenCode: `--session <id>`)"),
        s("ah-agents opencode.rs launcher (--model; TUI prompt via --prompt)"),
        s("specs/3rd-Party-Agents/OpenCode.md § Session continuation, § Live-upgrade declaration"),
    ];
    entry
}

/// OpenCode 1.14.31, the dev shell's: the 1.19.4 entry's identity, recipe
/// and code-stated declarations, which the native resume history matrix
/// proves on 1.14.31. The live-upgrade fields the lab measured on 1.19.4,
/// and the wake evidence, are not measured on 1.14.31.
fn opencode_native_1_14_31() -> RecoveryCapability {
    let mut entry = version_entry(
        opencode_native(),
        "1.14.31",
        supported_by_native_resume_history_matrix(),
    );
    entry.wake_evidence =
        Declared::undeclared("resume_behavior is measured on 1.19.4 only; unmeasured on 1.14.31");
    let declaration = &mut entry.live_upgrade;
    declaration.rearm = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.resume_behavior = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.tested_versions = declared(
        "1.14.31 (native resume by test_session_supervision_native_resume_history_matrix)",
    );
    entry
}

fn qwen_native() -> RecoveryCapability {
    let software = AgentSoftware::Qwen;
    let mut entry = base(
        software,
        Backend::NativeCli,
        IdentityKind::ProjectScopedSession,
    );
    // Qwen Code forks Gemini CLI, whose `-r` also reads `latest` and indexes.
    entry.identity.format = IdFormat::Opaque {
        reserved: vec![s("latest")],
        reject_all_digits: true,
    };
    let store = "~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl";
    entry.identity.discovery = DiscoveryMethod::NativeStore { location: s(store) };
    entry.materialization = Materialization::NativeStore { location: s(store) };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("qwen"),
            argv: vec![ArgPart::Model, ArgPart::Approval, id_option("-r")],
            env: vec![credential_env("OPENAI_API_KEY", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("the qwen launcher passes no sandbox flag"),
            approval: OptionPreservation::value_flag("--approval-mode"),
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.probe = version_probe("qwen");
    // `set_ahr_import` below made r1 into r2 (2026-11-13, M2 P3). M2 P5
    // (2026-11-14) made the resume spelling a sourced fact (Qwen-Code.md) and
    // lifted the Blocked disposition, so the entry starts at 2 and is r3.
    entry.revision = 2;
    set_ahr_import(
        &mut entry,
        AhrImportMode::StructuredContext,
        Declared::undeclared("specs/3rd-Party-Agents/Qwen-Code.md states no compaction behaviour"),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (Qwen: `-r <id>`)"),
        s("ah-agents qwen.rs launcher (--model, --approval-mode)"),
        s(
            "specs/3rd-Party-Agents/Qwen-Code.md § Session continuation (`-r, --resume <id>` is \
           one option, qwen 0.23.4 --help)",
        ),
    ];
    entry
}

/// Qwen Code 0.23.4, the dev shell's: the classification's identity and
/// `-r <id>` recipe, which the native resume history matrix proves on
/// 0.23.4. `qwen --help` of 0.23.4 states `-r, --resume` as one option
/// (specs/3rd-Party-Agents/Qwen-Code.md § Session continuation).
fn qwen_native_0_23_4() -> RecoveryCapability {
    version_entry(
        qwen_native(),
        "0.23.4",
        supported_by_native_resume_history_matrix(),
    )
}

fn cursor_cli_native() -> RecoveryCapability {
    let software = AgentSoftware::CursorCli;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    // r2 (2026-12-11): the sources no longer cite `ah-cli resume_launch.rs
    // RESUME_OPTION`, a constant gone since M2 P2, when resume_launch.rs
    // began rendering this registry's recipe (`Registry::native_resume`).
    entry.revision = 2;
    entry.state_authority = StateAuthority::Hybrid;
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("chats/<md5>/<id>/store.db"),
    };
    entry.materialization = Materialization::NativeStore {
        location: s("~/.cursor/chats/<md5>/<id>/store.db"),
    };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("cursor-agent"),
            argv: vec![ArgPart::Model, id_option("--resume")],
            env: vec![credential_env("CURSOR_API_KEY", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("the cursor launcher passes no sandbox flag"),
            approval: OptionPreservation::undeclared("no approval flag is stated for cursor-agent"),
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.credentials = declared("CURSOR_API_KEY (llm_credentials.rs CURSOR_API_KEY_ROLE)");
    entry.probe = version_probe("cursor-agent");
    entry.sources = vec![
        s("ah-core session_forker.rs agent_restore_support (`cursor-agent --resume <id>`)"),
        s("specs/3rd-Party-Agents/Cursor-CLI.md (`cursor-agent --resume <chatId>`)"),
    ];
    entry
}

/// Cursor Agent CLI 2026.09.28 (`2026.09.28-64d2043`, read as 2026.9.28),
/// the dev shell's: native-id resume only (operator decision 2026-11-15,
/// SS-9). The classification's recipe, `cursor-agent --resume <id>`, proven
/// by the native-id cell of the native resume history matrix once the mocked
/// Cursor endpoint serves the conversation state Cursor's protocol carries
/// (M2 P7, 2026-11-15). r1 (M2 P6) was the same entry, `Unproven` until the
/// cell passed, and r2 (M2 P7) the same entry with the classification's
/// stale `resume_launch.rs` source, removed on 2026-12-11 (r3). A launch
/// that probed 2026.9.28 recorded r1 or r2, so each migrates to r3 by an
/// explicit pair of its own.
fn cursor_cli_native_2026_9_28() -> RecoveryCapability {
    let mut entry = native_id_version_entry(
        cursor_cli_native(),
        "2026.9.28",
        supported_by_native_resume_history_matrix(),
    );
    entry.revision = 3;
    entry
}

fn goose_native() -> RecoveryCapability {
    let software = AgentSoftware::Goose;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("sessions.db (ah_core::agent_paths::goose_sessions_dir)"),
    };
    entry.materialization = Materialization::NativeStore {
        location: s("sessions.db"),
    };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("goose"),
            // goose's own CLI (third-party/goose crates/goose-cli/src/cli.rs):
            // `goose session --resume --session-id <id>`, where
            // `--session-id` "Requires --resume". `session` is the
            // interactive mode; the `ah goose` launcher picks it, or `run`
            // for one non-interactive turn, which takes the same options.
            argv: vec![
                ArgPart::LauncherMode {
                    value: s("session"),
                },
                ArgPart::lit("--resume"),
                id_option("--session-id"),
            ],
            env: Vec::new(),
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::undeclared(
                "the goose launcher passes --provider/--model only to `goose run`, not to \
                 `goose session`",
            ),
            sandbox: OptionPreservation::undeclared("no sandbox flag is stated for goose"),
            approval: OptionPreservation::undeclared("no approval flag is stated for goose"),
            // clap (third-party/goose crates/goose-cli/src/cli.rs).
            parser: ParserConventions {
                joined_option_values: true,
                end_of_options: true,
            },
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.probe = version_probe("goose");
    set_ahr_import(
        &mut entry,
        AhrImportMode::StructuredContext,
        Declared::undeclared("specs/3rd-Party-Agents/Goose.md states no compaction behaviour"),
    );
    entry.sources = vec![
        s(
            "ah-core session_forker.rs AgentLaunchConfig::to_cli_args (Goose: `--resume \
           --session-id <id>`)",
        ),
        s("ah-agents goose/mod.rs launcher (`session` without a prompt)"),
        s(
            "third-party/goose crates/goose-cli/src/cli.rs (`goose session --resume --session-id \
           <id>`; `--session-id` requires --resume)",
        ),
        s("specs/3rd-Party-Agents/Goose.md § Session continuation (resume by id)"),
    ];
    entry
}

/// goose 1.50.1, the dev shell's: the classification's identity and
/// `session --resume --session-id <id>` recipe, which the native resume
/// history matrix proves on 1.50.1. The agent's spec carries no
/// live-upgrade declaration.
fn goose_native_1_50_1() -> RecoveryCapability {
    version_entry(
        goose_native(),
        "1.50.1",
        supported_by_native_resume_history_matrix(),
    )
}

fn grok_native() -> RecoveryCapability {
    let software = AgentSoftware::Grok;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    entry.key.versions = VersionRange::tested("1.0.70", "1.0.70");
    let store = "$GROK_HOME/sessions/<encoded-cwd>/<session-uuid>/";
    entry.identity = DurableIdentity {
        kind: IdentityKind::LocalSession,
        format: IdFormat::Uuid,
        discovery: DiscoveryMethod::FixedAtLaunch {
            flag: s("--session-id"),
        },
    };
    entry.materialization = Materialization::NativeStore { location: s(store) };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("grok"),
            argv: vec![ArgPart::Model, ArgPart::Approval, id_option("--resume")],
            env: vec![
                path_env("GROK_HOME"),
                credential_env("XAI_API_KEY", software),
            ],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("-m"),
            sandbox: OptionPreservation::undeclared("the grok launcher passes no sandbox flag"),
            approval: OptionPreservation::Flag {
                value_flag: None,
                bypass_switch: Some(s("--always-approve")),
            },
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.wake_evidence = declared(
        "resume_behavior measured on 1.0.70 (mock LLM): grok --resume starts no turn by itself",
    );
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.credentials = declared("XAI_API_KEY (llm_credentials.rs XAI_API_KEY_ROLE)");
    entry.completion.turn_end_signal =
        declared("Stop / StopFailure / StopCancelled hooks → ah agent turn-boundary (in code)");
    entry.live_upgrade = LiveUpgradeDeclaration {
        source: declared("specs/3rd-Party-Agents/Grok-Build.md#live-upgrade-declaration"),
        resume: declared(
            "grok --resume <id>; the id is the UUIDv7 directory under $GROK_HOME/sessions/",
        ),
        quit: declared("assumption: /exit"),
        idle_prompt: Declared::undeclared("the declaration states only `assumption.`"),
        turn_end_report: declared("Stop / StopFailure / StopCancelled hooks (in code)"),
        sub_agent_report: declared("assumption: none"),
        background_store: declared("assumption: none beyond the process tree"),
        watcher_classes: declared("assumption: as the generic relay rules"),
        rearm: declared("1.0.70 lab: a killed turn left no background process"),
        resume_behavior: declared("1.0.70 lab: starts no turn by itself after either stop"),
        draft: declared("assumption: read from the input line on screen"),
        quirks: declared("no AH_GROK_BINARY override"),
        tested_versions: declared("1.0.70 (lab)"),
    };
    entry.probe = version_probe("grok");
    // `set_ahr_import` below made r1 into r2 (2026-11-13, M2 P3). M2 P7
    // (2026-11-15) made the import `native`: it installs the session in
    // `$GROK_HOME` (operator decision, provisional; §7.3), so the entry
    // starts at 2 and is r3. ah-agents ahr_import.rs offers the import only
    // with the `grok-build` feature.
    entry.revision = 2;
    set_ahr_import(
        &mut entry,
        AhrImportMode::Native,
        declared(
            "compacts manually and automatically: /compact, with compaction_checkpoints/ (specs/3rd-Party-Agents/Grok-Build.md § Checkpointing)",
        ),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (Grok: `--resume <id>`)"),
        s("ah-agents grok.rs launcher (-m, --always-approve)"),
        s(
            "specs/3rd-Party-Agents/Grok-Build.md § Session continuation, § Live-upgrade declaration",
        ),
    ];
    entry
}

/// Grok Build 0.2.82 (`grok 0.2.82 (6d0b07d2de)`), the dev shell's: the
/// classification's identity, `--resume <id>` recipe and native AHR import,
/// which the native resume history matrix proves on 0.2.82 (the production
/// import installs the session in `$GROK_HOME`, and the real binary resumes
/// it). What the lab measured on 1.0.70 only (the wake evidence and the
/// live-upgrade re-arm and resume behaviour) is not measured on 0.2.82.
fn grok_native_0_2_82() -> RecoveryCapability {
    let mut entry = version_entry(
        grok_native(),
        "0.2.82",
        supported_by_native_resume_history_matrix(),
    );
    entry.wake_evidence =
        Declared::undeclared("resume_behavior is measured on 1.0.70 only; unmeasured on 0.2.82");
    let declaration = &mut entry.live_upgrade;
    declaration.rearm = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.resume_behavior = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.tested_versions =
        declared("0.2.82 (native resume by test_session_supervision_native_resume_history_matrix)");
    entry
}

fn amp_native() -> RecoveryCapability {
    let software = AgentSoftware::Amp;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::ServerThread);
    // r2 (2026-12-11): the sources no longer cite `ah-cli resume_launch.rs
    // RESUME_OPTION` (`--resume <id>`), a constant gone since M2 P2 and never
    // this entry's recipe.
    entry.revision = 2;
    entry.state_authority = StateAuthority::Remote;
    entry.identity.discovery = DiscoveryMethod::OutputStream {
        field: s("stream-JSON session_id"),
    };
    entry.materialization = Materialization::ProviderQuery;
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("amp"),
            argv: vec![
                ArgPart::Approval,
                ArgPart::lit("threads"),
                ArgPart::lit("continue"),
                ArgPart::NativeId {
                    slot: ValueSlot::Positional,
                },
            ],
            env: vec![credential_env("AMP_API_KEY", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::undeclared("the amp launcher passes no model flag"),
            sandbox: OptionPreservation::undeclared("no sandbox flag is stated for amp"),
            approval: OptionPreservation::Flag {
                value_flag: None,
                bypass_switch: Some(s("--dangerously-allow-all")),
            },
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.operations.request_status = Operation::Undeclared {
        reason: s("§6 requires querying the thread first; no thread-status command is stated"),
    };
    entry.wake_evidence = Declared::undeclared(
        "resume_behavior unmeasured: blocked in the lab (the scenario mock keeps no threads)",
    );
    entry.credentials = declared("AMP_API_KEY (llm_credentials.rs amp role)");
    entry.completion.turn_end_signal =
        declared("none: Amp has no hooks, and agent.end was not seen in the TUI");
    entry.live_upgrade = LiveUpgradeDeclaration {
        source: declared("specs/3rd-Party-Agents/Amp.md#live-upgrade-declaration"),
        resume: declared("amp threads continue <thread-id>; the id is the stream-JSON session_id"),
        quit: Declared::undeclared("declared unknown"),
        idle_prompt: Declared::undeclared("declared unknown"),
        turn_end_report: declared("none: no hooks; agent.end not seen in the TUI"),
        sub_agent_report: Declared::undeclared("declared unknown"),
        background_store: Declared::undeclared("declared unknown; threads are on Amp's servers"),
        watcher_classes: Declared::undeclared("declared unknown"),
        rearm: Declared::undeclared("unmeasured: the scenario mock keeps no threads"),
        resume_behavior: Declared::undeclared("unmeasured: blocked in the lab"),
        draft: Declared::undeclared("declared —"),
        quirks: declared("no AH_AMP_BINARY override"),
        tested_versions: Declared::undeclared("declared none"),
    };
    entry.probe = version_probe("amp");
    entry.sources = vec![
        s("specs/3rd-Party-Agents/Amp.md § Live-upgrade declaration (`amp threads continue`)"),
        s("ah-agents amp.rs launcher (--dangerously-allow-all)"),
    ];
    entry
}

fn muse_native() -> RecoveryCapability {
    let software = AgentSoftware::Muse;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    // r2 (2026-12-11): the sources no longer cite `ah-cli resume_launch.rs
    // RESUME_OPTION` (`--resume <id>`), a constant gone since M2 P2 and never
    // this entry's recipe.
    entry.revision = 2;
    entry.identity.discovery = DiscoveryMethod::NativeStore {
        location: s("$XDG_DATA_HOME/muse/sessions/"),
    };
    entry.materialization = Materialization::NativeStore {
        location: s("$XDG_DATA_HOME/muse/sessions/"),
    };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("muse"),
            argv: vec![
                ArgPart::Model,
                ArgPart::Sandbox,
                ArgPart::Approval,
                ArgPart::lit("resume"),
                ArgPart::NativeId {
                    slot: ValueSlot::Positional,
                },
            ],
            env: vec![credential_env("META_API_KEY", software)],
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::Flag {
                value_flag: None,
                bypass_switch: Some(s("--disable-sandbox")),
            },
            approval: OptionPreservation::value_flag("--approval-mode"),
            parser: ParserConventions::UNKNOWN,
        },
    };
    // muse.rs: "`muse resume` takes no prompt; send it once the session …".
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.credentials = declared("META_API_KEY (llm_credentials.rs META_API_KEY_ROLE)");
    entry.probe = version_probe("muse");
    entry.sources = vec![
        s("ah-agents muse.rs MuseLaunchMode::Tui { resume } (`muse resume <ref>`)"),
        s("specs/3rd-Party-Agents/Muse.md § Session continuation (`muse resume <uuid|name>`)"),
    ];
    entry
}

/// Muse Code 1.4.14 (`Muse Code 1.4.14 (1.4.14-R7309.1)`), the dev shell's:
/// native-id resume only (no AHR import, §7.3). The classification's recipe,
/// `muse … resume <id>` (the TUI, which takes the prompt from the terminal),
/// measured on 1.4.14 and proven by the native-id cell of the native resume
/// history matrix (2026-11-15). The agent's spec carries no live-upgrade
/// declaration. The dev shell does not pin Muse Code, so the cell ran the
/// host profile's binary; the entry's sources say so. r2 (2026-12-11) is r1
/// without the classification's stale `resume_launch.rs` source; a launch
/// that probed 1.4.14 recorded r1, so r1 migrates to r2 by an explicit pair.
fn muse_native_1_4_14() -> RecoveryCapability {
    let mut entry = native_id_version_entry(
        muse_native(),
        "1.4.14",
        supported_by_native_resume_history_matrix(),
    );
    entry.revision = 2;
    entry.sources.push(s(
        "binary provenance: the agent-harbor dev shell pins no Muse Code; the native-id cell \
         ran the first `muse` on PATH, Muse Code 1.4.14 (1.4.14-R7309.1) from the host user's \
         Nix profile (issues/2026-11-16-muse-code-is-not-in-the-dev-shell-so-the-resume-matrix-\
         runs-whatever-muse-the-host-has.org)",
    ));
    entry
}

/// ZCode (`zcode`): a native-id resume through the TUI, `zcode --cwd <dir>
/// --resume <sess_…>`, which takes the prompt from the terminal (the TUI has
/// no initial-prompt input). No version is tested yet: the recipe is stated
/// by the CLI's `--help` and the adapter, not proven by a matrix cell
/// (ZCode campaign M14). ZCode has no model or sandbox flag — the model
/// lives in `provider_config.json` — so neither is preserved by argv.
fn zcode_native() -> RecoveryCapability {
    let software = AgentSoftware::Zcode;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    let store = "~/.zcode/cli/db/db.sqlite";
    entry.identity.discovery = DiscoveryMethod::NativeStore { location: s(store) };
    entry.materialization = Materialization::NativeStore { location: s(store) };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("zcode"),
            argv: vec![ArgPart::Approval, id_option("--resume")],
            env: Vec::new(),
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::undeclared(
                "zcode has no model flag; the model is provider_config.json's \
                 defaultModelSelection",
            ),
            sandbox: OptionPreservation::undeclared("zcode has no sandbox flag"),
            approval: OptionPreservation::value_flag("--mode"),
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.probe = version_probe("zcode");
    entry.sources = vec![
        s("ah-agents zcode.rs ZcodeLaunchMode::Tui { resume } (`zcode --resume <id>`)"),
        s("zcode 0.18.0 --help: `--resume <sessionId>  Resume a persisted session by sessionId`"),
        s("specs/3rd-Party-Agents/Zai-ZCode.md § Session continuation (same data dir and cwd)"),
    ];
    entry
}

/// MiniMax Code (`mcode`): a native-id resume through the TUI, `mcode
/// [--model <provider/model>] --session <mvs_…>`, which takes the prompt from
/// the terminal. No version is matrix-proven yet (MiniMax Code campaign M14);
/// the recipe is stated by `mcode --help` (0.7.6) and was exercised headlessly
/// (`mcode exec --session <id>`) in the M1 PoC. The TUI has no approval or
/// sandbox flag (`--permission` is `exec`-only), so neither is preserved by
/// argv.
fn minimax_code_native() -> RecoveryCapability {
    let software = AgentSoftware::MinimaxCode;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
    // r2 (2026-11-25, MiniMax Code M19): the credential is declared
    // (`MCODE_PROVIDER_API_KEY`, the REST executor's environment handoff).
    entry.revision = 2;
    let store = "~/.minimax/v2/sessions/";
    entry.identity.discovery = DiscoveryMethod::NativeStore { location: s(store) };
    entry.materialization = Materialization::NativeStore { location: s(store) };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("mcode"),
            argv: vec![ArgPart::Model, id_option("--session")],
            env: Vec::new(),
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("mcode has no sandbox flag"),
            approval: OptionPreservation::undeclared(
                "the mcode TUI has no approval flag (`--permission` is exec-only)",
            ),
            parser: ParserConventions::UNKNOWN,
        },
    };
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.credentials = declared(
        "MCODE_PROVIDER_API_KEY (llm_credentials.rs MINIMAX_CODE_API_KEY_ROLE); an endpoint \
         launch's key is written into config.yaml",
    );
    entry.probe = version_probe("mcode");
    entry.sources = vec![
        s(
            "ah-agents minimax_code.rs MinimaxCodeLaunchMode::Tui { session } (`mcode --session <id>`)",
        ),
        s("mcode 0.7.6 --help: `--session [id]  open a Session by id`"),
        s("specs/3rd-Party-Agents/MiniMax-Code.md § Session continuation"),
    ];
    entry
}

fn antigravity_cli_native() -> RecoveryCapability {
    let software = AgentSoftware::AntiGravity;
    let mut entry = base(
        software,
        Backend::NativeCli,
        IdentityKind::HybridConversation,
    );
    // r2 (2026-12-11): the sources no longer cite `ah-cli resume_launch.rs
    // RESUME_OPTION` (`--resume <id>`), a constant gone since M2 P2 and never
    // this entry's recipe. A launch that probed 1.3.5 recorded r1, so r1
    // migrates to r2 by an explicit pair.
    entry.revision = 2;
    entry.key.versions = VersionRange::tested("1.3.5", "1.3.5");
    entry.state_authority = StateAuthority::Hybrid;
    let store = "~/.gemini/antigravity-cli/conversations/<id>.db";
    entry.identity.discovery = DiscoveryMethod::NativeStore { location: s(store) };
    entry.materialization = Materialization::NativeStore { location: s(store) };
    entry.operations.resume = Operation::Launch {
        recipe: LaunchRecipe {
            program: s("agy"),
            argv: vec![
                ArgPart::Model,
                ArgPart::Approval,
                ArgPart::NativeId {
                    slot: ValueSlot::Joined {
                        flag: s("--conversation"),
                    },
                },
            ],
            env: Vec::new(),
            cwd: CwdPolicy::ExactRecordedDirectory,
            model: OptionPreservation::value_flag("--model"),
            sandbox: OptionPreservation::undeclared("the agy launcher passes no sandbox flag"),
            approval: OptionPreservation::Flag {
                value_flag: None,
                bypass_switch: Some(s("--dangerously-skip-permissions")),
            },
            parser: ParserConventions {
                joined_option_values: true,
                end_of_options: false,
            },
        },
    };
    entry.wake_evidence = declared(
        "resume_behavior measured on 1.3.5: no turn by itself; after a mid-turn stop it shows \
         \"Interrupted\" and waits",
    );
    entry.prompt_transport = PromptTransport::TerminalInput;
    entry.completion.turn_end_signal = declared("the Stop hook → turn boundary (in code)");
    entry.live_upgrade = LiveUpgradeDeclaration {
        source: declared("specs/3rd-Party-Agents/AntiGravity.md#live-upgrade-declaration"),
        resume: declared(
            "agy --conversation=<id>; not in code (restored by prompt replay; LU-M6 adds the argv)",
        ),
        quit: declared("assumption: /exit (the lab used Ctrl+C twice on 1.3.5)"),
        idle_prompt: Declared::undeclared("the declaration states only `assumption.`"),
        turn_end_report: declared("the Stop hook → turn boundary (in code)"),
        sub_agent_report: declared("assumption: none"),
        background_store: declared("assumption: none beyond the process tree"),
        watcher_classes: Declared::undeclared(
            "unobserved; run_command is a direct child of agy, not a relay (1.3.5)",
        ),
        rearm: declared("1.3.5: a foreground command killed with agy is not run again"),
        resume_behavior: declared("1.3.5: no turn by itself after either stop"),
        draft: declared("assumption: read from the input box on screen"),
        quirks: declared("1.3.5: store is <id>.db; a title request precedes the first turn"),
        tested_versions: declared("1.3.5 (agy_1_3_5_resume_behavior_is_measured, lab)"),
    };
    entry.probe = version_probe("agy");
    entry.sources = vec![
        s(
            "specs/3rd-Party-Agents/AntiGravity.md § Session continuation, § Live-upgrade declaration",
        ),
        s("ah-core session_forker.rs agent_restore_support (Stateless: no fork writes the store)"),
        s("ah-agents antigravity.rs launcher (--model, --dangerously-skip-permissions)"),
    ];
    entry
}

/// AntiGravity CLI 1.2.3 (`agy --version` prints `1.2.3`), the dev shell's:
/// native-id resume only (agy resumes only its own `conversations/<id>.db`,
/// so there is no AHR import, §7.3). The classification's recipe,
/// `agy --conversation=<id>`, measured on 1.2.3 and proven by the native-id
/// cell of the native resume history matrix (2026-11-15). What the lab
/// measured on 1.3.5 only (the wake evidence, and the live-upgrade quit,
/// watcher classes, re-arm, resume behaviour and quirks) is not measured on
/// 1.2.3. r2 (2026-12-11) is r1 without the classification's stale
/// `resume_launch.rs` source; a launch that probed 1.2.3 recorded r1, so r1
/// migrates to r2 by an explicit pair.
fn antigravity_cli_native_1_2_3() -> RecoveryCapability {
    let mut entry = native_id_version_entry(
        antigravity_cli_native(),
        "1.2.3",
        supported_by_native_resume_history_matrix(),
    );
    entry.revision = 2;
    entry.wake_evidence =
        Declared::undeclared("resume_behavior is measured on 1.3.5 only; unmeasured on 1.2.3");
    let declaration = &mut entry.live_upgrade;
    declaration.quit = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.watcher_classes = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.rearm = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.resume_behavior = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.quirks = Declared::undeclared(NOT_MEASURED_ON_THIS_VERSION);
    declaration.tested_versions = declared(
        "1.2.3 (native-id resume by test_session_supervision_native_resume_history_matrix)",
    );
    entry
}

/// Recipes for test agents. They are not registry entries: no production
/// lookup ([`Registry::native_resume`], [`canonical_software`]) returns them,
/// and they carry no [`RecoveryCapability`], so they can never admit a
/// supervised launch. They exist so that tests driving the forker with the
/// in-repo mock agent use a declared recipe instead of a generic fallback.
pub mod test_only {
    use std::sync::OnceLock;

    use super::ResumeRecipe;
    use crate::recipe::{
        ArgPart, CwdPolicy, IdFormat, LaunchRecipe, OptionPreservation, ParserConventions,
        ValueSlot,
    };

    /// The resume of `crates/mock-agent`: `mock-agent --resume <session file>`.
    /// Its "native id" is the path of the session file the forker wrote.
    pub fn mock_agent_resume() -> ResumeRecipe<'static> {
        static RECIPE: OnceLock<(IdFormat, LaunchRecipe)> = OnceLock::new();
        let (id_format, recipe) = RECIPE.get_or_init(|| {
            let test_only = "the mock agent is a test fixture";
            (
                IdFormat::opaque(),
                LaunchRecipe {
                    program: "mock-agent".to_string(),
                    argv: vec![ArgPart::NativeId {
                        slot: ValueSlot::Option {
                            flag: "--resume".to_string(),
                        },
                    }],
                    env: Vec::new(),
                    cwd: CwdPolicy::ExactRecordedDirectory,
                    model: OptionPreservation::undeclared(test_only),
                    sandbox: OptionPreservation::undeclared(test_only),
                    approval: OptionPreservation::undeclared(test_only),
                    parser: ParserConventions::UNKNOWN,
                },
            )
        });
        ResumeRecipe {
            capability: None,
            id_format,
            recipe,
        }
    }
}

#[cfg(test)]
mod probe_version_tests {
    use super::*;

    fn probe(output: &str) -> ProbeOutcome {
        ProbeOutcome::Succeeded {
            version_output: output.to_string(),
            executable_digest: format!("sha256:{}", "a".repeat(64)),
        }
    }

    /// A version that ends a sentence is read without its full stop, and
    /// only one stop is removed.
    #[test]
    fn a_sentence_final_version_is_read() {
        assert_eq!(
            probe_version("GitHub Copilot CLI 1.0.40.\nRun 'copilot update' to check for updates."),
            Some(semver::Version::new(1, 0, 40))
        );
        assert_eq!(
            probe_version("codex-cli 0.154.0"),
            Some(semver::Version::new(0, 154, 0))
        );
        assert_eq!(probe_version("GitHub Copilot CLI 1.0.40.."), None);
        assert_eq!(probe_version("GitHub Copilot CLI 1.0."), None);
        assert_eq!(probe_version("1.0"), None);
    }

    /// Copilot CLI 1.0.40's real `--version` banner selects its entry; a
    /// malformed one is refused as unreadable.
    #[test]
    fn copilot_banner_selects_its_entry() {
        let registry = registry();
        let selection = registry
            .select_software(
                AgentSoftware::Copilot,
                Backend::NativeCli,
                &probe("GitHub Copilot CLI 1.0.40.\nRun 'copilot update' to check for updates."),
            )
            .expect("the 1.0.40 banner selects");
        assert_eq!(selection.version, semver::Version::new(1, 0, 40));
        assert_eq!(
            selection.capability.key.versions,
            VersionRange::tested("1.0.40", "1.0.40")
        );
        for unreadable in ["GitHub Copilot CLI 1.0.40..", "GitHub Copilot CLI 1.0"] {
            assert!(
                matches!(
                    registry.select_software(
                        AgentSoftware::Copilot,
                        Backend::NativeCli,
                        &probe(unreadable)
                    ),
                    Err(Refusal::VersionUnreadable { .. })
                ),
                "{unreadable}"
            );
        }
    }
}
