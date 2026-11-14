// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry data and its fail-closed lookups.
//!
//! Every `AgentSoftware` variant has exactly one entry per backend it is
//! reachable through (`specs/Agent-Session-Supervision.md` §6, "Baseline agent
//! families"). In this phase no entry is `Supported`: each needs a real
//! interrupted/resumed scenario first (§13), which later phases attach.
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

/// The reason every entry is unproven in this phase.
const UNPROVEN_NO_SCENARIO: &str = "no real interrupted/resumed scenario has proven this entry \
     (Agent-Session-Supervision.md §13); evidence arrives with the native resume history matrix";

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

    /// The backends `software` is classified for.
    pub fn backends_of(&self, software: AgentSoftware) -> Vec<Backend> {
        self.entries
            .iter()
            .filter(|entry| entry.key.software == software)
            .map(|entry| entry.key.backend)
            .collect()
    }

    /// The single entry for canonical `software` through `backend`.
    pub fn classification(
        &self,
        software: AgentSoftware,
        backend: Backend,
    ) -> Result<&RecoveryCapability, Refusal> {
        let mut matching = self
            .entries
            .iter()
            .filter(|entry| entry.key.software == software && entry.key.backend == backend);
        match (matching.next(), matching.next()) {
            (Some(entry), None) => Ok(entry),
            // A duplicate is a registry bug the coverage test rejects; refuse
            // rather than pick one.
            _ => Err(Refusal::UnsupportedBackend { software, backend }),
        }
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
        select_entry(self.classify_name(name, backend)?, probe)
    }

    /// [`Self::select`] for canonical `software`, as admission has it.
    pub fn select_software(
        &self,
        software: AgentSoftware,
        backend: Backend,
        probe: &ProbeOutcome,
    ) -> Result<Selection<'_>, Refusal> {
        select_entry(self.classification(software, backend)?, probe)
    }

    /// What must be probed before `software` through `backend` can be
    /// selected. An entry that declares no probe, or no tested version range,
    /// can never be selected whatever a probe returns, so it is refused here
    /// and nothing is run (§6: a probe must succeed before supervision is
    /// promised; an undeclared range matches no version).
    pub fn probe_plan(
        &self,
        software: AgentSoftware,
        backend: Backend,
    ) -> Result<&ProbeSpec, Refusal> {
        let capability = self.classification(software, backend)?;
        let key = capability.key.to_string();
        if let ProbeSpec::Undeclared { reason } = &capability.probe {
            return Err(Refusal::ProbeUndeclared {
                key,
                reason: reason.clone(),
            });
        }
        if matches!(capability.key.versions, VersionRange::Undeclared) {
            return Err(Refusal::NoTestedVersionRange { key });
        }
        Ok(&capability.probe)
    }

    /// Re-resolve a recorded capability revision at recovery (§6, §4 step
    /// 10). The entry for `software` through `backend` is the registry's
    /// current one. Recovery proceeds only when
    ///
    /// - `recorded_revision` is the current entry's revision, or
    ///   `migrations` lists exactly the pair (recorded, current): pairs are
    ///   not chained, so every accepted step is a stated one; and
    /// - the fresh `probe` selects the current entry, exactly as admission
    ///   does (succeeded, valid digest, version inside the tested range).
    ///
    /// Anything else is a [`Refusal`]; nothing falls back to the current
    /// entry on its own.
    pub fn select_for_recovery<'a>(
        &'a self,
        software: AgentSoftware,
        backend: Backend,
        recorded_revision: &str,
        probe: &ProbeOutcome,
        migrations: &[CompatibleMigration<'_>],
    ) -> Result<RecoverySelection<'a>, Refusal> {
        let capability = self.classification(software, backend)?;
        let current = capability.revision_id();
        let migrated = if recorded_revision == current {
            false
        } else if migrations
            .iter()
            .any(|migration| migration.from == recorded_revision && migration.to == current)
        {
            true
        } else {
            return Err(Refusal::RevisionNotMigrated {
                recorded: recorded_revision.to_string(),
                current,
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
    let key = capability.key.to_string();
    if let ProbeSpec::Undeclared { reason } = &capability.probe {
        return Err(Refusal::ProbeUndeclared {
            key,
            reason: reason.clone(),
        });
    }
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
    let version =
        parse_agent_version(version_output).ok_or_else(|| Refusal::VersionUnreadable {
            output: version_output.clone(),
        })?;
    match &capability.key.versions {
        VersionRange::Undeclared => return Err(Refusal::NoTestedVersionRange { key }),
        range if !range.contains(&version) => {
            return Err(Refusal::VersionOutsideRange {
                key,
                version: version.to_string(),
            });
        }
        _ => {}
    }
    Ok(Selection {
        capability,
        version,
        executable_digest: executable_digest.clone(),
        revision_id: capability.revision_id(),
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
fn acp_entry(software: AgentSoftware, launch: &str) -> RecoveryCapability {
    let mut entry = base(software, Backend::AcpAdapter, IdentityKind::ProtocolSession);
    entry.identity.discovery = DiscoveryMethod::ProtocolNegotiation;
    entry.materialization = Materialization::ProtocolLoad;
    entry.operations.resume = Operation::Protocol {
        method: s("session/load"),
        reference: s(ACP_SESSION_LOAD),
    };
    entry.prompt_transport = PromptTransport::ProtocolMessage;
    entry.completion.accepted_proofs = vec![
        CompletionProofKind::ProtocolTerminal,
        CompletionProofKind::AuthorizedTerminalDecision,
    ];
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
        acp_entry(AgentSoftware::Claude, "claude-code-acp"),
        codex_native(),
        acp_entry(AgentSoftware::Codex, "codex-acp"),
        codex_app_server(),
        copilot_native(),
        gemini_native(),
        opencode_native(),
        acp_entry(AgentSoftware::Opencode, "opencode acp"),
        qwen_native(),
        cursor_cli_native(),
        gui_entry(
            AgentSoftware::Cursor,
            "specs/3rd-Party-Agents/Cursor.md (GUI; no resume operation stated)",
        ),
        goose_native(),
        acp_entry(AgentSoftware::Goose, "goose acp"),
        grok_native(),
        acp_entry(AgentSoftware::Grok, "grok agent stdio"),
        amp_native(),
        muse_native(),
        antigravity_cli_native(),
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
    // `set_ahr_import` below bumps it to r3 (2026-11-13, M2 P3).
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
        tested_versions: declared("2.1.312 (lab measurements); no automated test yet"),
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
    ];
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
        s("ah-cli resume_launch.rs RESUME_OPTION (`--resume <id>`)"),
        s("ah-core session_forker.rs agent_restore_support (`--resume[=<id>]`; no writer)"),
        s("ah-agents copilot.rs launcher (--model, --allow-all-tools)"),
        s("specs/3rd-Party-Agents/GitHub-Copilot-CLI.md (`copilot --resume session-id`)"),
    ];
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
    set_ahr_import(
        &mut entry,
        AhrImportMode::StructuredContext,
        Declared::undeclared("no Qwen Code spec states its compaction behaviour"),
    );
    entry.sources = vec![
        s("ah-core session_forker.rs AgentLaunchConfig::to_cli_args (Qwen: `-r <id>`)"),
        s("ah-cli resume_launch.rs RESUME_OPTION (`--resume <id>`)"),
        s("ah-agents qwen.rs launcher (--model, --approval-mode)"),
    ];
    entry.disposition = TestDisposition::Blocked {
        reason: s(
            "the resume spellings disagree (session_forker.rs `-r <id>`, resume_launch.rs \
                   `--resume <id>`) and no Qwen Code agent spec under specs/3rd-Party-Agents/ \
                   states either; the entry keeps the forker's spelling until a spec decides",
        ),
    };
    entry
}

fn cursor_cli_native() -> RecoveryCapability {
    let software = AgentSoftware::CursorCli;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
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
        s("ah-cli resume_launch.rs RESUME_OPTION (`--resume <id>`)"),
        s("specs/3rd-Party-Agents/Cursor-CLI.md (`cursor-agent --resume <chatId>`)"),
    ];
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
    // ah-agents ahr_import.rs offers it only with the `grok-build` feature.
    set_ahr_import(
        &mut entry,
        AhrImportMode::StructuredContext,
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

fn amp_native() -> RecoveryCapability {
    let software = AgentSoftware::Amp;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::ServerThread);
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
        s("ah-cli resume_launch.rs RESUME_OPTION (`--resume <id>`)"),
        s("ah-agents amp.rs launcher (--dangerously-allow-all)"),
    ];
    entry
}

fn muse_native() -> RecoveryCapability {
    let software = AgentSoftware::Muse;
    let mut entry = base(software, Backend::NativeCli, IdentityKind::LocalSession);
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
        s("ah-cli resume_launch.rs RESUME_OPTION (`--resume <id>`)"),
        s("specs/3rd-Party-Agents/Muse.md § Session continuation (`muse resume <uuid|name>`)"),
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
        s("ah-cli resume_launch.rs RESUME_OPTION (`--resume <id>`)"),
        s("ah-agents antigravity.rs launcher (--model, --dangerously-skip-permissions)"),
    ];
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
