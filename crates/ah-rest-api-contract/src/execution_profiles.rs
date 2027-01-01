// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contracts for shared execution profiles — `specs/Execution-Profiles.md`
//! § "API and WebUI" and `specs/REST-Service/API.md` § "Execution Profiles"
//! (milestone WA4 of
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! - `POST /api/v1/execution-profiles/preview` takes an
//!   [`ExecutionProfilePreviewRequest`] and returns an
//!   [`ExecutionProfilePreview`]: the resolved fields with their origins, the
//!   pinned sandbox profile, the dependency closure the workspace's project
//!   materializer plans, the executor requirements and connections the run
//!   needs, and field-level diagnostics. Preview is **pure**: it clones
//!   nothing, runs no script, releases no token, registers no subscription
//!   and creates no task.
//! - `POST /api/v1/execution-profiles/{name}/publish` stores the profile's
//!   normalized definition as an immutable [`ExecutionProfileRevision`];
//!   `GET /api/v1/execution-profile-revisions/{revision}` reads one back.
//!
//! The diagnostic and origin types here are shared with the resolver
//! (`ah-execution-profiles`), so the CLI, the server and the WebUI report the
//! same field names, codes and origins.

use std::collections::BTreeMap;

use ah_config_types::execution_profiles::ExecutionProfileBody;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::CreateTaskRequest;

// ---------------------------------------------------------------------------
// Origins and diagnostics
// ---------------------------------------------------------------------------

/// Where a resolved field's value came from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FieldOrigin {
    /// A configuration layer: its scope tag (`user`, `db-team`, …), the trust
    /// tier of the loaded layer and where it came from (a file path or a
    /// database fragment).
    Layer {
        /// The scope tag.
        scope: String,
        /// `configured`, `invoking-user` or `untrusted`.
        tier: String,
        /// The file or fragment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// A published profile revision.
    Revision {
        /// The revision digest.
        revision: String,
    },
    /// A binding's execution overrides.
    Binding {
        /// The binding.
        binding: String,
    },
    /// An explicit per-launch override.
    Override,
    /// An inline launch field.
    Inline {
        /// The request field it was normalized from
        /// (`CreateTaskRequest.sandbox`, `ScheduledTask.timeout_secs`, …).
        field: String,
    },
    /// Inherited from the parent contract (child sessions).
    Parent,
    /// Admission accepted it from whoever asked: a person who may publish it,
    /// or a session whose own contract has it. Beside the field's other origins.
    Accepted,
    /// The schema default.
    Default,
}

impl std::fmt::Display for FieldOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Layer {
                scope,
                tier,
                source,
            } => match source {
                Some(source) => write!(f, "{scope} scope ({tier}, {source})"),
                None => write!(f, "{scope} scope ({tier})"),
            },
            Self::Revision { revision } => write!(f, "published revision {revision}"),
            Self::Binding { binding } => write!(f, "binding {binding}"),
            Self::Override => f.write_str("explicit override"),
            Self::Inline { field } => write!(f, "inline {field}"),
            Self::Parent => f.write_str("parent contract"),
            Self::Accepted => f.write_str("accepted from whoever asked"),
            Self::Default => f.write_str("default"),
        }
    }
}

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum DiagnosticSeverity {
    /// The contract cannot be launched as resolved.
    Error,
    /// The contract can be launched; something deserves attention.
    Warning,
}

/// What a diagnostic is about. Stable kebab-case codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum DiagnosticCode {
    /// The value does not match the profile schema (unknown key, wrong type).
    SchemaViolation,
    /// A capability name outside the vocabulary.
    UnknownCapability,
    /// The value is well-formed but not acceptable.
    InvalidValue,
    /// Two fields that exclude each other are both set.
    ExclusiveFields,
    /// The same field is set inline and by the profile without an explicit
    /// override.
    AmbiguousField,
    /// No such execution profile.
    UnknownProfile,
    /// No such published revision.
    UnknownRevision,
    /// No such sandbox profile in the catalog.
    UnknownSandboxProfile,
    /// No such workspace in the caller's team.
    UnknownWorkspace,
    /// Two budget layers count different units.
    BudgetUnitMismatch,
    /// Narrowing two network allowances left no egress.
    NetworkNarrowedToNone,
    /// A child asks for more than its parent's envelope.
    WidensParent,
    /// A child's budget exceeds what remains of its parent's.
    ExceedsParentBudget,
    /// A child's runtime exceeds what remains of its parent's.
    ExceedsParentRuntime,
    /// A binding's source credential and a profile's released credential
    /// references were mixed.
    CredentialNotInterchangeable,
    /// The launch field is an operator decision a tenant of a multi-tenant
    /// deployment may not make.
    RefusedForTenant,
    /// The dependency closure could not be computed without side effects.
    ClosureUnavailable,
    /// The dependency closure adds a repository outside the repository grant.
    ClosureOutsideGrant,
    /// An untrusted-tier configuration layer (a repository's own
    /// configuration, an unenrolled workspace file) set a field only a
    /// configured or invoking-user layer may set (`sandbox-profile`,
    /// `sandbox`, `sudo`, `secret-shielding`).
    UntrustedLayer,
    /// The materialization needs a credential the contract does not release.
    CredentialNotReleased,
    /// A grant the contract was admitted with no longer holds: revoked or
    /// narrowed in configuration, or its workspace unenrolled or deleted.
    GrantRevoked,
    /// The caller may not launch in this scope (not an active member of the
    /// team the launch runs for).
    NotAuthorized,
    /// The session's governed repositories permit no common LLM provider or
    /// configured account, or the requested account is outside the permitted
    /// set (`specs/Credentials-Management.md` §"Fail-closed on empty
    /// intersection").
    DisjointRepositoryLlmPolicy,
    /// The binding that starts the launch has spent its budget
    /// (`specs/Execution-Profiles.md` § "Binding budgets"): its ledger, children
    /// included, leaves nothing available.
    BindingBudgetExhausted,
    /// The caller declined the contraction admission offered for a launch
    /// from a named starting point (`specs/Named-Starting-Points.md` §
    /// "Eligibility at admission (NSP5)"); the message carries the offer.
    ContractionDeclined,
    /// A repository admission would remove from a named starting point is a
    /// dependency of one it would keep; the message names each
    /// `repository → dependency` edge. No partial view is offered.
    ContractionCutsDependency,
    /// The launch names a named starting point that has no current
    /// publication for the server's environment (not defined, or not
    /// prepared yet), or the server keeps no named starting points.
    UnknownStartingPoint,
    /// A launch from a named starting point whose accounts the server cannot
    /// determine (`specs/Named-Starting-Points.md` NSP-AREQ12): the server
    /// holds no credential registry, or no usable account of the launch's
    /// agent, the launch does not name exactly one agent, or it brings its own
    /// LLM credential (`llmProvider`). Refused rather than admitted on the
    /// full selection.
    SessionAccountsUndetermined,
    /// A launch from a named starting point reported `configuredAccounts`, and
    /// none of them is an account the server holds for the launch's agent:
    /// caller labels only narrow the server's accounts (NSP-AREQ12), so
    /// nothing is left to admit the launch on.
    ReportedAccountsNotHeld,
    /// A launch from a named starting point also selects another starting
    /// point (`fromSnapshot`, or an execution profile's `starting-point`):
    /// the session of such a launch works in its contracted view and nothing
    /// else (`specs/Named-Starting-Points.md` NSP-AREQ12), so the two are
    /// never combined.
    NamedStartingPointConflictsWithStartingPoint,
    /// A launch from a named starting point inherits a session (in the
    /// lineage the server records, or the one it declares) whose exposure the
    /// server cannot determine: the session is absent or unreadable, has no
    /// admitted contract, its contract records neither a repository LLM
    /// policy, a contraction nor a closure, or the lineage is longer than the
    /// server follows. Refused rather than read as an empty history
    /// (`specs/Named-Starting-Points.md` NSP-AREQ12).
    SessionHistoryUndetermined,
    /// An SDK sub-session, a task-graph node or a GW1 operation's session
    /// whose ancestry includes a session prepared from a named starting point
    /// (or whose ancestry the server cannot determine): until the descendants
    /// of such a session are confined to its contracted view, none is started
    /// under it (`specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"). Nothing is placed.
    NamedStartingPointSubSessionsUnsupported,
    /// The session of a launch from a named starting point would leave
    /// repositories of the starting point out, or a session to start another
    /// one from does. Such a session is not started in this release
    /// (`specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"). Nothing is prepared.
    NamedStartingPointLeavesRepositoriesOut,
}

impl DiagnosticCode {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SchemaViolation => "schema-violation",
            Self::UnknownCapability => "unknown-capability",
            Self::InvalidValue => "invalid-value",
            Self::ExclusiveFields => "exclusive-fields",
            Self::AmbiguousField => "ambiguous-field",
            Self::UnknownProfile => "unknown-profile",
            Self::UnknownRevision => "unknown-revision",
            Self::UnknownSandboxProfile => "unknown-sandbox-profile",
            Self::UnknownWorkspace => "unknown-workspace",
            Self::BudgetUnitMismatch => "budget-unit-mismatch",
            Self::NetworkNarrowedToNone => "network-narrowed-to-none",
            Self::WidensParent => "widens-parent",
            Self::ExceedsParentBudget => "exceeds-parent-budget",
            Self::ExceedsParentRuntime => "exceeds-parent-runtime",
            Self::CredentialNotInterchangeable => "credential-not-interchangeable",
            Self::RefusedForTenant => "refused-for-tenant",
            Self::ClosureUnavailable => "closure-unavailable",
            Self::ClosureOutsideGrant => "closure-outside-grant",
            Self::UntrustedLayer => "untrusted-layer",
            Self::CredentialNotReleased => "credential-not-released",
            Self::GrantRevoked => "grant-revoked",
            Self::NotAuthorized => "not-authorized",
            Self::DisjointRepositoryLlmPolicy => "disjoint-repository-llm-policy",
            Self::BindingBudgetExhausted => "binding-budget-exhausted",
            Self::ContractionDeclined => "contraction-declined",
            Self::ContractionCutsDependency => "contraction-cuts-dependency",
            Self::UnknownStartingPoint => "unknown-starting-point",
            Self::SessionAccountsUndetermined => "session-accounts-undetermined",
            Self::ReportedAccountsNotHeld => "reported-accounts-not-held",
            Self::NamedStartingPointConflictsWithStartingPoint => {
                "named-starting-point-conflicts-with-starting-point"
            }
            Self::SessionHistoryUndetermined => "session-history-undetermined",
            Self::NamedStartingPointSubSessionsUnsupported => {
                "named-starting-point-sub-sessions-unsupported"
            }
            Self::NamedStartingPointLeavesRepositoriesOut => {
                "named-starting-point-leaves-repositories-out"
            }
        }
    }
}

/// One field-level diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FieldDiagnostic {
    /// The profile field (`repositories`, `executor.required-hosts`, …).
    pub field: String,
    /// What it is about.
    pub code: DiagnosticCode,
    /// How serious it is.
    pub severity: DiagnosticSeverity,
    /// A human explanation. Never quotes a secret: profiles carry credential
    /// references, not values.
    pub message: String,
    /// Every origin involved (both sides of an ambiguity, every layer of a
    /// conflict).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<FieldOrigin>,
}

impl FieldDiagnostic {
    /// An error diagnostic.
    pub fn error(
        field: impl Into<String>,
        code: DiagnosticCode,
        message: impl Into<String>,
        origins: Vec<FieldOrigin>,
    ) -> Self {
        Self {
            field: field.into(),
            code,
            severity: DiagnosticSeverity::Error,
            message: message.into(),
            origins,
        }
    }

    /// A warning diagnostic.
    pub fn warning(
        field: impl Into<String>,
        code: DiagnosticCode,
        message: impl Into<String>,
        origins: Vec<FieldOrigin>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            ..Self::error(field, code, message, origins)
        }
    }

    /// Whether this diagnostic blocks a launch.
    pub fn is_error(&self) -> bool {
        self.severity == DiagnosticSeverity::Error
    }
}

impl std::fmt::Display for FieldDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} ({})",
            self.field,
            self.message,
            self.code.as_str()
        )?;
        if !self.origins.is_empty() {
            let origins: Vec<String> = self.origins.iter().map(ToString::to_string).collect();
            write!(f, " [from {}]", origins.join("; "))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------

/// `POST /api/v1/execution-profiles/preview`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionProfilePreviewRequest {
    /// The profile to preview, by name. Omitted: preview the anonymous profile
    /// of `launch` alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Preview this published revision instead of the profile's live
    /// configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The workspace whose configuration scope the profile resolves in, by
    /// `ws_` identity or name within the caller's team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Explicit overrides of the profile, under the profile merge rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<Object>))]
    pub overrides: Option<ExecutionProfileBody>,
    /// An inline launch, normalized to an anonymous profile; a field it sets
    /// that the profile also sets without an override is ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Box<CreateTaskRequest>>,
    /// The caller's configured credential accounts (`RAR6`), so the preview can
    /// resolve the repository LLM policy the server cannot see by itself.
    ///
    /// Labels only, never secret material. Omitted or empty leaves the policy
    /// unresolved, as before: with no inventory no account could be bound and
    /// every governed repository would read as refused.
    ///
    /// Note that this struct is `deny_unknown_fields`, so a client that sends
    /// this to a server predating it is refused rather than silently ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_accounts: Option<Vec<PreviewConfiguredAccount>>,
}

/// One credential account a preview caller reports (`RAR6`): the agent
/// spelling, the account label, and the upstream provider when the caller
/// knows it. Deliberately not a credential -- nothing here can authenticate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewConfiguredAccount {
    /// The agent software spelling (`claude`, `codex`, …) that qualifies the
    /// account token (`claude:company-a`).
    pub agent: String,
    /// The account label.
    pub name: String,
    /// The upstream provider, when the caller knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// The sandbox profile a contract pins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PinnedSandboxProfile {
    /// The catalog name.
    pub name: String,
    /// The normalized revision (`sha256:…`).
    pub revision: String,
    /// The sandbox kind.
    pub kind: String,
}

/// The workspace a contract names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreviewWorkspace {
    /// The `ws_<ULID>` identity.
    pub id: String,
    /// The name within its team.
    pub name: String,
}

/// The workspace source revision a closure was planned from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ClosureSource {
    /// Repository URL or path.
    pub repository: String,
    /// The requested revision.
    pub revision: String,
    /// The commit it resolved to.
    pub commit: String,
}

/// One repository of the dependency closure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ClosureRepository {
    /// Stable repository ID.
    pub id: String,
    /// Path relative to the materialization root.
    pub path: String,
    /// Where it is fetched from.
    pub url: String,
    /// The pinned commit.
    pub commit: String,
    /// Why it is in the closure (`member of project frontend`, `dependency
    /// of web`, `selected`).
    pub reasons: Vec<String>,
    /// Whether the repository grant covers it. A repository outside the grant
    /// is also an `closure-outside-grant` diagnostic.
    pub in_grant: bool,
}

/// A credential reference the materialization needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ClosureCredential {
    /// The reference (never a secret).
    pub reference: String,
    /// The repositories it fetches.
    pub repositories: Vec<String>,
}

/// The dependency closure the workspace's project materializer planned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreviewClosure {
    /// The materializer.
    pub materializer: String,
    /// The resolution snapshot the plan was made from.
    pub snapshot_id: String,
    /// The workspace source revision of that snapshot.
    pub source: ClosureSource,
    /// How `plan` was isolated (`sandbox` or `unconfined`).
    pub plan_isolation: String,
    /// The requested projects.
    pub projects: Vec<String>,
    /// The closure.
    pub repositories: Vec<ClosureRepository>,
    /// Credentials the materialization needs.
    pub required_credentials: Vec<ClosureCredential>,
    /// Capabilities the materialization needs.
    pub required_capabilities: Vec<String>,
}

/// Executor requirements of the resolved contract.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreviewExecutorRequirements {
    /// Executor features every executor running the work must advertise.
    #[cfg_attr(feature = "utoipa", schema(value_type = Vec<Object>))]
    pub requires: Vec<Value>,
    /// Executors the work must run on.
    pub required_hosts: Vec<String>,
    /// The sandbox kind the executor must host, when a sandbox profile is
    /// pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_kind: Option<String>,
}

/// Connections the run needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreviewConnections {
    /// Credential references released to the run.
    pub credential_refs: Vec<String>,
    /// Connector capabilities the run requests.
    pub capabilities: Vec<String>,
    /// Credential references the materialization needs.
    pub materialization_credentials: Vec<String>,
}

/// The answer of `POST /api/v1/execution-profiles/preview`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutionProfilePreview {
    /// The previewed profile, if one was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The revision the profile would be published as (live configuration),
    /// or the revision previewed. Absent when the profile does not resolve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The resolved fields, in profile spelling.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub fields: Value,
    /// Every resolved field's origins (several for grants and narrowed
    /// fields, which every contributing layer constrains).
    pub origins: BTreeMap<String, Vec<FieldOrigin>>,
    /// The repository LLM policy the preview resolved (`RAR6`): the governed
    /// repositories, the intersected providers and accounts, and the account a
    /// launch would bind. `None` when no policy applies, or when the caller
    /// reported no account inventory -- without this field a server-side
    /// resolution is invisible to the caller that asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_policy: Option<ContractLlmPolicy>,
    /// The sandbox profile the contract pins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<PinnedSandboxProfile>,
    /// The workspace the contract names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PreviewWorkspace>,
    /// The dependency closure (absent with a `closure-unavailable` diagnostic
    /// when it cannot be planned without side effects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure: Option<PreviewClosure>,
    /// Executor requirements.
    pub executor_requirements: PreviewExecutorRequirements,
    /// Connections and credentials the run needs.
    pub required_connections: PreviewConnections,
    /// Field-level diagnostics.
    pub diagnostics: Vec<FieldDiagnostic>,
    /// Whether the contract has no error diagnostic.
    pub launchable: bool,
}

// ---------------------------------------------------------------------------
// Publication
// ---------------------------------------------------------------------------

/// `POST /api/v1/execution-profiles/{name}/publish`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishExecutionProfileRequest {
    /// The workspace whose configuration scope the profile resolves in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The caller's configured credential accounts (`RAR6`), as on
    /// [`ExecutionProfilePreviewRequest::configured_accounts`]: labels only, so
    /// the published contract's repository LLM policy resolves against the same
    /// inventory a preview would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_accounts: Option<Vec<PreviewConfiguredAccount>>,
}

/// An immutable published profile revision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutionProfileRevision {
    /// `sha256:` of the RFC 8785 canonical JSON of `document`.
    pub revision: String,
    /// The profile name it was published from.
    pub name: String,
    /// The profile schema version.
    pub schema_version: u32,
    /// The normalized definition: workspace identity, pinned sandbox profile
    /// revision, sorted grants, canonical runtime.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub document: Value,
    /// Who published it first.
    pub published_by: String,
    /// When it was first published (RFC 3339).
    pub published_at: String,
    /// Whether this request stored it (`false`: an identical revision already
    /// existed, and it is returned unchanged).
    pub created: bool,
}

// ---------------------------------------------------------------------------
// Admission: the profile a launch names, and the contract it was admitted
// under (`specs/Execution-Profiles.md` § "Admission")
// ---------------------------------------------------------------------------

/// The execution profile a launch runs under (`CreateTaskRequest.executionProfile`).
///
/// Resolved with the launch's inline fields exactly as a preview resolves
/// them: the profile's layers (or the pinned `revision`), then `overrides`,
/// then the inline fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchExecutionProfile {
    /// The profile, by name, resolved from live configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// A published revision to launch instead of the live configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Explicit per-launch overrides, under the profile merge rules (a grant
    /// can only be narrowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<Object>))]
    pub overrides: Option<ExecutionProfileBody>,
    /// NSP5: start the session from a named starting point of the launch's
    /// workspace; admission decides its contraction
    /// (`specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"). Boxed: launch requests travel on task-creation paths that
    /// run close to the test stack size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<LaunchNamedStartingPoint>))]
    pub named_starting_point: Option<Box<LaunchNamedStartingPoint>>,
}

/// Which caller launched the work a contract was admitted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum LaunchCallerKind {
    /// `POST /api/v1/tasks` from the CLI, the WebUI, an SDK or any client.
    Manual,
    /// An occurrence of a scheduled task.
    Schedule,
    /// A delegated agent's session.
    DelegatedAgent,
    /// A sub-session an SDK program spawned inside a task (`spawnSession`).
    SubSession,
    /// A durable session operation (Graph Workflows GW1).
    Operation,
    /// An inbound conversation message (chat or email) dispatched onto task
    /// creation (`specs/External-Conversation-Routing.md` § "Conversation
    /// dispatch").
    Conversation,
    /// A session the server spawns for one evaluation of the Manager
    /// (`specs/Manager-Agent.md` § The seed, "the fresh spawn host").
    Manager,
}

impl LaunchCallerKind {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Schedule => "schedule",
            Self::DelegatedAgent => "delegated-agent",
            Self::SubSession => "sub-session",
            Self::Operation => "operation",
            Self::Conversation => "conversation",
            Self::Manager => "manager",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Manual,
            Self::Schedule,
            Self::DelegatedAgent,
            Self::SubSession,
            Self::Operation,
            Self::Conversation,
            Self::Manager,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == value)
    }
}

/// The caller of one admitted launch: caller-owned, outside the contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LaunchCaller {
    /// Which caller.
    pub kind: LaunchCallerKind,
    /// The caller's own identity of the launch: a schedule occurrence (its
    /// run id), a delegated agent and scope key, an operation, a sub-session's
    /// role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// One repository of an admitted contract's dependency closure, pinned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContractRepository {
    /// Stable repository ID.
    pub id: String,
    /// Path relative to the materialization root.
    pub path: String,
    /// The pinned commit.
    pub commit: String,
    /// Why it is in the closure.
    pub reasons: Vec<String>,
}

/// The dependency closure an admitted contract pins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContractClosure {
    /// The materializer that planned it.
    pub materializer: String,
    /// The resolution snapshot it was planned from.
    pub snapshot_id: String,
    /// The workspace source commit of that snapshot.
    pub source_commit: String,
    /// The requested projects.
    pub projects: Vec<String>,
    /// The closure, each repository at its commit.
    pub repositories: Vec<ContractRepository>,
}

/// The grants an admitted contract holds, by reference (never a secret).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContractGrants {
    /// Repositories the run may see; absent: unconstrained by the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<String>>,
    /// Connector capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    /// Credential references released to the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_refs: Option<Vec<String>>,
    /// Sensitive data sources the run may read (SDS7); absent: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_sources: Option<Vec<String>>,
    /// Credential references released to the materialization of the closure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materialization_credentials: Vec<String>,
}

/// The settings of the launch slot a sub-session took from its task's
/// sub-session envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContractLaunchSlot {
    /// The slot name (`launchSlot`).
    pub name: String,
    /// The slot's settings, as the envelope declares them.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub settings: Value,
}

/// The repository LLM governance an admitted contract was resolved under
/// (`specs/Execution-Profiles.md` § "Admission", RAR3): the session's
/// governed repositories and the providers and accounts they permit. A fork,
/// resume or migration recovers it with the contract, so the session keeps its
/// `associatedAccount` and a runtime credential switch stays inside
/// `allowedAccounts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContractLlmPolicy {
    /// GovernedRepos(S): the remaining repositories plus the
    /// inherited history-exposed ones, sorted.
    pub governed_repositories: Vec<String>,
    /// The effective providers over the governed repositories.
    pub allowed_providers: Vec<String>,
    /// The permitted account labels, preferred first.
    pub allowed_accounts: Vec<String>,
    /// The account the session is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_account: Option<String>,
}

/// The contraction of a session started from a named starting point
/// (`specs/Named-Starting-Points.md` § "A contracted session (NSP4)"): which
/// repositories of the starting point's closure the session keeps, which it
/// removes, what happens to the cache artifacts derived from them, and why.
///
/// A session over the full selection records an empty contraction: nothing
/// removed, no artifact removed or rebuilt, no reason. The session's
/// preparation reads the record from the admitted contract and prepares
/// exactly what it says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContractContraction {
    /// The named starting point the session starts from.
    pub starting_point: String,
    /// The identity of the cache artifact the starting point's publication
    /// serves (what the session would get uncontracted).
    pub artifact: String,
    /// The publication's cache backend mode: `composable` or
    /// `whole-workspace`.
    pub cache_mode: String,
    /// The repositories the session keeps, sorted.
    pub remaining_repositories: Vec<String>,
    /// The closure repositories the session removes, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_repositories: Vec<String>,
    /// Composable backend: the removed repositories' own artifacts, which
    /// are not in the session (sorted identities).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_artifacts: Vec<String>,
    /// Whole-workspace backend: the publication's artifact, which the
    /// session does not get and which is rebuilt over the remaining
    /// selection (sorted identities).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rebuilt_artifacts: Vec<String>,
    /// Why the repositories were removed; present exactly when something
    /// is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// NSP5: why admission removed each repository (removed repository id →
    /// the policy that excluded it), when admission offered the contraction
    /// (`specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"). Empty for a contraction the caller chose, and for the full
    /// selection; when present its keys are exactly `removedRepositories`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub removal_reasons: BTreeMap<String, String>,
    /// A monorepo path subset the session is focused on: path prefixes of
    /// one remaining repository (`specs/Named-Starting-Points.md`
    /// § "Monorepo path subsets (NSP6)"). Focus-only in version 1
    /// (NSP-AREQ11). Absent: every remaining repository is whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<ContractPathFocus>,
}

impl ContractContraction {
    /// Whether the session keeps the full selection (nothing removed, no
    /// path focus).
    pub fn is_empty(&self) -> bool {
        self.removed_repositories.is_empty()
            && self.removed_artifacts.is_empty()
            && self.rebuilt_artifacts.is_empty()
            && self.reason.is_none()
            && self.removal_reasons.is_empty()
            && self.focus.is_none()
    }

    /// The record as the CLI, the TUI and the WebUI show it, one line each
    /// (NSP5, `specs/Named-Starting-Points.md` § "Eligibility at admission
    /// (NSP5)"): the starting point and cache mode, then each removed
    /// repository with its reason (admission's `removalReasons`, else the
    /// record's `reason`), the remaining repositories, and the removed or
    /// rebuilt artifacts; a full selection reads "nothing removed".
    pub fn display_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "starting point {} ({} cache, artifact {})",
            self.starting_point, self.cache_mode, self.artifact
        )];
        if self.removed_repositories.is_empty() {
            lines.push("full selection: nothing removed".to_string());
        }
        for repository in &self.removed_repositories {
            let why = self
                .removal_reasons
                .get(repository)
                .or(self.reason.as_ref())
                .map(String::as_str)
                .unwrap_or("no reason recorded");
            lines.push(format!("removed {repository}: {why}"));
        }
        lines.push(format!(
            "remaining {}",
            self.remaining_repositories.join(", ")
        ));
        if !self.removed_artifacts.is_empty() {
            lines.push(format!(
                "removed artifacts {}",
                self.removed_artifacts.join(", ")
            ));
        }
        if !self.rebuilt_artifacts.is_empty() {
            lines.push(format!(
                "rebuilt artifacts {}",
                self.rebuilt_artifacts.join(", ")
            ));
        }
        if let Some(reason) = &self.reason {
            lines.push(format!("reason: {reason}"));
        }
        lines
    }
}

/// What the caller does with the contraction admission offers for a launch
/// from a named starting point (NSP5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ContractionChoice {
    /// Accept the largest admissible selection admission offers (the
    /// default): an agent not admissible on every repository is admitted on
    /// the contracted starting point.
    #[default]
    Accept,
    /// Decline any contraction: a launch admission would contract is
    /// refused (`contraction-declined`), the offer in the refusal.
    Decline,
}

/// A launch from a named starting point (`specs/Named-Starting-Points.md` §
/// "Eligibility at admission (NSP5)"): the session starts from the current
/// publication of the starting point `name` of the launch's workspace, and
/// admission decides its contraction.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchNamedStartingPoint {
    /// The starting point's name in the launch's workspace.
    pub name: String,
    /// Whether the caller accepts the offered contraction.
    #[serde(default)]
    pub contraction: ContractionChoice,
    /// The session whose transcript this launch inherits (a fork or a seeded
    /// continuation). Its admitted contract's governed repositories are added to
    /// the launch's history-exposed repositories, so the repository LLM policy
    /// (RAR3) governs them as well, whatever the contraction removes. It can only
    /// add history: the lineage the server records for the launch (its
    /// `parentSessionId`) is inherited whether or not it is named here
    /// (NSP-AREQ12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits_from_session: Option<String>,
    /// The launching client's configured LLM credential accounts, as labels
    /// only. They can only narrow (NSP-AREQ12): admission decides the
    /// contraction from the accounts the server holds for the launch's agent
    /// (its credential registry), restricted to those named here (matched by
    /// agent and name; a reported provider is not trusted). Absent: all of the
    /// server's accounts of the agent. None of them held by the server:
    /// refused (`reported-accounts-not-held`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_accounts: Option<Vec<PreviewConfiguredAccount>>,
}

/// The path subset of one repository a contracted session is focused on.
/// The whole repository is still present in the session (its object store
/// holds every path), so the subset focuses the agents and does not isolate
/// them: `isolation` is always `focus-only` (Named Starting Points,
/// NSP-AREQ11), and a record asking for anything else is refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContractPathFocus {
    /// The repository (one of the remaining repositories).
    pub repository: String,
    /// Path prefixes relative to its root, `/`-separated, sorted and unique.
    pub prefixes: Vec<String>,
    /// `focus-only`.
    pub isolation: String,
}

/// An admitted execution contract: what the run executes under. Caller-owned
/// facts (who launched, the idempotency key, the parent) are outside it, so
/// equivalent settings from any caller admit the same contract, with the same
/// digest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionContract {
    /// The contract schema version.
    pub schema_version: u32,
    /// The profile it was resolved from, when one was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The published revision it was resolved from, when pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<String>,
    /// The resolved fields, normalized: the workspace as its identity, grant
    /// and requirement lists sorted.
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub fields: ExecutionProfileBody,
    /// The workspace, when the contract names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PreviewWorkspace>,
    /// The sandbox profile pinned to its catalog revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<PinnedSandboxProfile>,
    /// The dependency closure, each repository at its commit, when the
    /// contract names projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure: Option<ContractClosure>,
    /// The grants held, by reference.
    pub grants: ContractGrants,
    /// The launch slot a sub-session took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_slot: Option<ContractLaunchSlot>,
    /// The repository LLM policy it was resolved under, when admission
    /// resolved one (absent: the launch made no repository LLM policy
    /// decision, as the server does not see the requester's checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_policy: Option<ContractLlmPolicy>,
    /// The contraction of a session started from a named starting point
    /// (absent: the session does not start from one). Boxed: the contract
    /// travels on task-creation paths that run close to the test stack size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<ContractContraction>))]
    pub contraction: Option<Box<ContractContraction>>,
    /// `sha256:` of the admission rules and the configuration pins applied.
    pub policy_revision: String,
}

/// A persisted admission: the contract and the launch it was admitted for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutionContractRecord {
    /// The record identity (`ctr_…`).
    pub id: String,
    /// `sha256:` of the RFC 8785 canonical JSON of `contract`.
    pub digest: String,
    /// The contract.
    pub contract: ExecutionContract,
    /// Every resolved field's origins (caller-owned: they name the request
    /// field or layer each value came from).
    pub origins: BTreeMap<String, Vec<FieldOrigin>>,
    /// Who launched.
    pub caller: LaunchCaller,
    /// The task the launch belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The session a child launch (sub-session, operation, delegated agent)
    /// admitted the contract for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The contract a child launch was narrowed from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_contract_id: Option<String>,
    /// The launch's idempotency key, when it sent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// The binding that started the launch (`schedule:<id>`,
    /// `conversation:<channel-id>`), inherited by every
    /// child launch; its budget ledger counts the launch
    /// (`specs/Execution-Profiles.md` § "Binding budgets").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    /// When it was admitted (RFC 3339).
    pub created_at: String,
}
