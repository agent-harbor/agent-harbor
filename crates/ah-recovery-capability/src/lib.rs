// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The versioned recovery capability registry of
//! Agent Session Supervision §6 (`specs/Agent-Session-Supervision.md`).
//!
//! Resume support is a property of an exact agent integration and version,
//! not a Boolean on an agent enum. This crate holds the
//! [`RecoveryCapability`] entries of each canonical `AgentSoftware` ×
//! [`Backend`], one per tested [`VersionRange`], and the structured [`LaunchRecipe`]s that
//! resume, attach to or query a session. It is a leaf crate (it depends on
//! `ah-domain-types` and ordinary libraries only) so that every surface that
//! launches or recovers an agent — `ah-core`'s forker, `ah-agents`' launchers,
//! `ah-rest-server`'s executor, `ah-cli` and `ah-session-supervision` — can
//! consume the same data.
//!
//! Everything fails closed:
//!
//! - an unknown or ambiguous software name, an unclassified backend, a failed
//!   probe, an unreadable version or one outside the tested range is a
//!   [`Refusal`];
//! - an entry admits supervision only when its [`TestDisposition`] is
//!   `Supported` with a named evidence test;
//! - a recipe that cannot place a value exactly (an option-like id the CLI has
//!   no escape for, a setting it cannot preserve, a prompt it cannot deliver)
//!   is a [`RenderError`].
//!
//! [`RecoveryCapability::revision_id`] is the string a session obligation
//! stores: the key, a revision number and a SHA-256 over the RFC 8785
//! canonical JSON of the whole entry, so any change to a recipe changes it.
//! Recovery re-resolves it with [`Registry::select_for_recovery`], which
//! admits a changed revision only through an explicit
//! [`CompatibleMigration`] ([`COMPATIBLE_MIGRATIONS`]).
//!
//! A remote or attach-only strategy (an Amp server thread, an ACP adapter, a
//! GUI or a cloud entry) recovers through [`recover_remote`]: it queries the
//! authoritative remote state of the recorded identity and attaches to it,
//! continues it, or refuses; it can never create a new job (SS-9).
//!
//! Whether an observed end of an execution completes the session is decided
//! by the obligation's recorded revision through [`judge_execution_end`]
//! (§8): no process exit, closed PTY, lost recorder or daemon restart ever
//! does.

pub mod capability;
pub mod completion;
pub mod key;
pub mod migration;
pub mod recipe;
pub mod registry;
pub mod remote;

pub use capability::{
    ActiveExecutionProof, AhrImportDeclaration, CompletionPredicate, CompletionProofKind,
    Containment, DanglingToolCalls, Declared, DiscoveryMethod, DurableIdentity, IdentityKind,
    IncompatibilityPolicy, InterruptedSubAgentResumeBehaviorData, LiveUpgradeDeclaration,
    Materialization, Operation, Operations, Platform, ProbeSpec, PromptTransport,
    RecoveryCapability, RequestHistory, StateAuthority, TestDisposition,
};
pub use completion::{
    CompletionRefusal, CompletionVerdict, SupervisedExecutionEnd, completion_proof_kind,
    judge_execution_end,
};
pub use key::{Backend, CapabilityKey, VersionRange};
pub use migration::{COMPATIBLE_MIGRATIONS, CompatibleMigration, RecoverySelection};
pub use recipe::{
    ArgPart, CwdPolicy, EnvBinding, EnvValue, IdFormat, LaunchRecipe, NoSecrets,
    OptionPreservation, ParserConventions, PathRole, PolicySetting, PromptSlot, RenderError,
    RenderInput, RenderedEnvValue, SecretRef, SecretResolver, SecretValue, Setting,
    StructuredLaunch, ValueSlot,
};
pub use registry::{
    Admission, NATIVE_RESUME_HISTORY_MATRIX, ProbeOutcome, Refusal, Registry, ResumeRecipe,
    Selection, canonical_software, is_sha256_address, registry, test_only,
};
pub use remote::{
    RecordedRemoteIdentity, RemoteAction, RemoteRecovery, RemoteStateQuery, RemoteStateReport,
    RemoteSupervision, decide_remote_recovery, is_remote_strategy, recover_remote,
};
