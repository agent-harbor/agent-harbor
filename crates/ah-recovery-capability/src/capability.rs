// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `RecoveryCapability` record. Each field answers one bullet of
//! `specs/Agent-Session-Supervision.md` §6 for one [`CapabilityKey`].

use ah_domain_types::agent::InterruptedSubAgentResumeBehavior;
use ah_domain_types::{AhrImportMode, WakeBehavior, canonical_json};
use serde::{Deserialize, Serialize};

use crate::key::CapabilityKey;
use crate::recipe::{IdFormat, LaunchRecipe};

/// A field whose value is either stated by a cited source or explicitly not
/// stated. Registry data never fills a gap with a guess; it says `Undeclared`
/// and why.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Declared<T> {
    Declared { value: T },
    Undeclared { reason: String },
}

impl<T> Declared<T> {
    /// A declared value.
    pub fn of(value: T) -> Self {
        Self::Declared { value }
    }

    /// An undeclared value and why.
    pub fn undeclared(reason: &str) -> Self {
        Self::Undeclared {
            reason: reason.to_string(),
        }
    }

    /// The value, when declared.
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Declared { value } => Some(value),
            Self::Undeclared { .. } => None,
        }
    }
}

/// What kind of durable identity names the session (§6 "durable identity
/// kind").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    /// A session id in the agent's local store.
    LocalSession,
    /// A thread id in the agent's local store (Codex rollouts).
    LocalThread,
    /// A session id scoped by the project/working directory.
    ProjectScopedSession,
    /// A conversation id backed by both local state and a backend.
    HybridConversation,
    /// A thread held authoritatively on the vendor's server.
    ServerThread,
    /// A session negotiated over a protocol (ACP).
    ProtocolSession,
    /// A conversation owned by a GUI application or its provider.
    ProviderConversation,
    /// A remote cloud job/session.
    RemoteJob,
}

/// How AH learns the durable identity (§6 "discovery method").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiscoveryMethod {
    /// AH chooses the id at launch with this flag.
    FixedAtLaunch { flag: String },
    /// AH reads it from the agent's native store after launch.
    NativeStore { location: String },
    /// AH reads it from the agent's structured output stream.
    OutputStream { field: String },
    /// The protocol returns it (ACP `session/new`).
    ProtocolNegotiation,
    /// Not declared.
    Undeclared { reason: String },
}

/// A durable identity: kind, accepted format and discovery.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DurableIdentity {
    pub kind: IdentityKind,
    pub format: IdFormat,
    pub discovery: DiscoveryMethod,
}

/// Where the authoritative session state lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateAuthority {
    Local,
    Hybrid,
    Remote,
}

/// How the state a resume needs is obtained (§6 "native-state export/import
/// or provider-query method").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Materialization {
    /// The agent resumes from its own store, which must survive in place.
    NativeStore { location: String },
    /// The authoritative state is queried from the provider.
    ProviderQuery,
    /// The protocol loads the session (ACP `session/load`).
    ProtocolLoad,
    /// Not declared.
    Undeclared { reason: String },
}

/// One supervision operation (resume, attach or request status).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Operation {
    /// Launch a structured command.
    Launch { recipe: LaunchRecipe },
    /// Send a protocol request (`method` per the protocol's own reference).
    Protocol { method: String, reference: String },
    /// No such operation exists for this integration.
    Unsupported { reason: String },
    /// An operation may exist but no source states it.
    Undeclared { reason: String },
}

impl Operation {
    /// The launch recipe, when the operation is one.
    pub fn recipe(&self) -> Option<&LaunchRecipe> {
        match self {
            Self::Launch { recipe } => Some(recipe),
            _ => None,
        }
    }
}

/// §6 "resume, attach, and request-status operations".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Operations {
    pub resume: Operation,
    pub attach: Operation,
    pub request_status: Operation,
}

/// How a recovery prompt reaches the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptTransport {
    /// In the resume argv ([`crate::recipe::ArgPart::Prompt`]).
    Argv,
    /// Typed at the resumed agent's idle prompt.
    TerminalInput,
    /// A protocol message (ACP `session/prompt`).
    ProtocolMessage,
    /// No transport is declared.
    Undeclared,
}

/// A kind of completion proof a capability accepts (§8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionProofKind {
    ProtocolTerminal,
    ProviderTerminalJob,
    NativeFinalResult,
    AuthorizedTerminalDecision,
}

/// §6 "completion proof": which proofs may close a session, and the agent's
/// turn-end signal (which is never by itself completion). A process exit is
/// never sufficient (§8), so it is not a member of [`CompletionProofKind`].
/// Nor is any of the ways an execution is lost (§2.1, SS-2): an exit with
/// status zero or non-zero and no stop to explain it, a lost recorder, or a
/// SIGTERM delivered at reboot or logout is an interrupted execution to
/// recover, never completion and never a failed outcome.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompletionPredicate {
    pub accepted_proofs: Vec<CompletionProofKind>,
    pub turn_end_signal: Declared<String>,
}

/// §6 "active-execution proof": what shows the execution is still running.
/// The absence of this proof (the process is gone) shows only that the
/// execution was lost, not how the session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveExecutionProof {
    /// The supervised process tree (identity + start time) is alive.
    SupervisedProcessTree,
    /// The protocol connection reports the session active.
    ProtocolSession,
    /// The provider reports the job/thread active.
    ProviderQuery,
    /// Not declared: liveness cannot be proven, so recovery must stay
    /// ambiguous rather than relaunch.
    Undeclared,
}

/// Where the execution is contained, so it can be fenced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Containment {
    /// A local process tree under the session supervisor.
    SupervisorProcessTree,
    /// A desktop application outside AH's process tree.
    ExternalApplication,
    /// The provider's infrastructure.
    ProviderManaged,
}

/// §6 "idempotency/request-history support".
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestHistory {
    /// The native transcript shows whether a request was delivered.
    NativeTranscript { location: String },
    /// The provider can be asked.
    ProviderQuery,
    /// Not declared: a lost acknowledgement stays ambiguous.
    Undeclared { reason: String },
}

/// What happens when no capability matches (§6 last paragraph).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IncompatibilityPolicy {
    /// Refuse the supervised launch.
    Refuse,
    /// Offer an explicit best-effort mode; `weaker_behavior` is shown before
    /// consent.
    BestEffortWithConsent { weaker_behavior: String },
}

/// The agent's handling of a dangling tool call (a sub-agent call without a
/// result) on resume. Moved here from
/// `AgentSoftware::interrupted_subagent_resume_behavior`, which still answers
/// the same and is checked against this data by the coverage test.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DanglingToolCalls {
    pub behavior: InterruptedSubAgentResumeBehaviorData,
    /// The version and method of the observation, when there was one.
    pub evidence: Declared<String>,
}

/// Serializable mirror of [`InterruptedSubAgentResumeBehavior`] (the domain
/// enum is not `Hash`, and `ah-domain-types` changes only additively here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptedSubAgentResumeBehaviorData {
    DropDanglingCall,
    SynthesizeAbortedResult,
    SessionCorrupts,
    NotApplicable,
}

impl From<InterruptedSubAgentResumeBehaviorData> for InterruptedSubAgentResumeBehavior {
    fn from(value: InterruptedSubAgentResumeBehaviorData) -> Self {
        match value {
            InterruptedSubAgentResumeBehaviorData::DropDanglingCall => Self::DropDanglingCall,
            InterruptedSubAgentResumeBehaviorData::SynthesizeAbortedResult => {
                Self::SynthesizeAbortedResult
            }
            InterruptedSubAgentResumeBehaviorData::SessionCorrupts => Self::SessionCorrupts,
            InterruptedSubAgentResumeBehaviorData::NotApplicable => Self::NotApplicable,
        }
    }
}

/// The Live-upgrade declaration for this version range
/// (`specs/Live-Upgrades.md` § Per-agent declarations). The agent spec is the
/// authority; `source` names its block, and each field is a short summary of
/// that block or `Undeclared` when the spec has no such block or field.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LiveUpgradeDeclaration {
    pub source: Declared<String>,
    pub resume: Declared<String>,
    pub quit: Declared<String>,
    pub idle_prompt: Declared<String>,
    pub turn_end_report: Declared<String>,
    pub sub_agent_report: Declared<String>,
    pub background_store: Declared<String>,
    pub watcher_classes: Declared<String>,
    pub rearm: Declared<String>,
    pub resume_behavior: Declared<String>,
    pub draft: Declared<String>,
    pub quirks: Declared<String>,
    pub tested_versions: Declared<String>,
}

impl LiveUpgradeDeclaration {
    /// Every field undeclared, for an agent whose spec carries no block.
    pub fn absent(reason: &str) -> Self {
        let field = || Declared::undeclared(reason);
        Self {
            source: field(),
            resume: field(),
            quit: field(),
            idle_prompt: field(),
            turn_end_report: field(),
            sub_agent_report: field(),
            background_store: field(),
            watcher_classes: field(),
            rearm: field(),
            resume_behavior: field(),
            draft: field(),
            quirks: field(),
            tested_versions: field(),
        }
    }
}

/// An operating system an entry may be proven on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Linux,
    Macos,
    Windows,
}

/// The probe that must succeed before AH promises supervision (§6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProbeSpec {
    /// Run `program version_args` in a scratch home; read the version with
    /// `ah_domain_types::agent_version::parse_agent_version`; digest the
    /// resolved executable.
    VersionCommand {
        program: String,
        version_args: Vec<String>,
    },
    /// Negotiate the protocol and require these capabilities.
    ProtocolNegotiation { required_capabilities: Vec<String> },
    /// No probe is declared; selection by probe always fails closed.
    Undeclared { reason: String },
}

/// The test disposition of an entry. Only `Supported` admits supervision, and
/// only with a named evidence test.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TestDisposition {
    Supported { evidence_test: String },
    Unproven { reason: String },
    Blocked { reason: String },
}

/// The AHR import of one entry (`specs/Agent-Session-Supervision.md` §7.3,
/// "Target execution profile and capability"): the import mode the
/// production session writer provides and what the target does with the
/// history it is given. Part of the entry, so its revision digest covers it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AhrImportDeclaration {
    /// The import mode.
    pub mode: AhrImportMode,
    /// The most history, in tokens, the target holds before it compacts or
    /// truncates it. The window belongs to the model a target profile
    /// selects, not to the agent, so no entry declares one today; an
    /// undeclared limit never proves that a history fits.
    pub context_limit_tokens: Declared<u64>,
    /// Whether the target compacts (summarizes) its history by itself, and
    /// the cited source. The writers never compact; this is the agent's own
    /// behaviour once it runs.
    pub target_compaction: Declared<String>,
}

impl AhrImportDeclaration {
    /// An import in `mode` whose context limit no source states.
    pub fn new(mode: AhrImportMode, target_compaction: Declared<String>) -> Self {
        Self {
            mode,
            context_limit_tokens: Declared::undeclared(
                "the context window is the target model's; no source states it for a target \
                 profile",
            ),
            target_compaction,
        }
    }
}

/// One versioned recovery capability (§6).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecoveryCapability {
    pub key: CapabilityKey,
    /// Bumped whenever the entry changes; the digest proves it did.
    pub revision: u32,
    pub identity: DurableIdentity,
    pub state_authority: StateAuthority,
    pub materialization: Materialization,
    pub operations: Operations,
    pub wake: WakeBehavior,
    /// The evidence for `wake` (the declaration's `resume_behavior`).
    pub wake_evidence: Declared<String>,
    pub prompt_transport: PromptTransport,
    pub credentials: Declared<String>,
    pub completion: CompletionPredicate,
    pub active_execution: ActiveExecutionProof,
    pub containment: Containment,
    pub request_history: RequestHistory,
    pub ambiguous_boundaries: Vec<String>,
    pub live_upgrade: LiveUpgradeDeclaration,
    pub platforms: Declared<Vec<Platform>>,
    pub probe: ProbeSpec,
    pub incompatibility: IncompatibilityPolicy,
    pub dangling_tool_calls: DanglingToolCalls,
    /// The §7.3 AHR import the production session writer provides, if any.
    /// `None` even where a writer exists (`agy`): a writer's presence alone
    /// never makes the software a continuation target.
    pub ahr_import: Option<AhrImportDeclaration>,
    pub disposition: TestDisposition,
    /// Code and spec locations this entry was taken from.
    pub sources: Vec<String>,
}

impl RecoveryCapability {
    /// `sha256:<hex>` over the RFC 8785 canonical JSON of the whole entry.
    pub fn digest(&self) -> String {
        let value =
            serde_json::to_value(self).expect("a recovery capability always serializes to JSON");
        canonical_json::sha256_digest(&value)
            .expect("a recovery capability carries no integer beyond 2^53")
    }

    /// The capability revision stored in a session obligation:
    /// `<key>#r<revision>+sha256:<hex>`. Any change to the entry changes the
    /// digest, so a recipe change is visible even when `revision` was not
    /// bumped.
    pub fn revision_id(&self) -> String {
        format!("{}#r{}+{}", self.key, self.revision, self.digest())
    }

    /// The resume launch recipe, if resume is a launch.
    pub fn resume_recipe(&self) -> Option<&LaunchRecipe> {
        self.operations.resume.recipe()
    }

    /// Whether the entry promises supervision: it is `Supported` and names
    /// its evidence test. Every other disposition (`Unproven`, `Blocked`, or
    /// a `Supported` that names no test) promises nothing, wherever it is
    /// shown or counted (§6, §13: an unsupported cell cannot pass).
    pub fn supervision_promised(&self) -> bool {
        matches!(
            &self.disposition,
            TestDisposition::Supported { evidence_test } if !evidence_test.trim().is_empty()
        )
    }
}
