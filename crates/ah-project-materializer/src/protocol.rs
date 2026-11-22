// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire types of the project materializer protocol, version 1.
//!
//! One JSON request goes to the materializer's stdin and one JSON response
//! comes back on its stdout; diagnostics go to stderr
//! (`specs/Workspace-Repositories.md` §"Project materializer protocol"). The
//! normative description is the JSON Schema
//! `specs/Schemas/project-materializer.v1.schema.json`; these types mirror it
//! and [`crate::schema`] checks every document against it at the seam, so a
//! drift between the two fails loudly rather than being papered over by serde.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// The protocol version this crate speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// Every protocol version this crate speaks, for the
/// `unsupported-protocol-version` refusal.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[PROTOCOL_VERSION];

/// The revision of the version-1 schema this crate speaks: 2 adds path-prefix
/// selections (`PlanParams::paths`, `Plan::path_selection`, the
/// `unknown-path` error). `describe` reports it as `schema_version`; absent
/// means 1 (`specs/Workspace-Repositories.md` § "Path-prefix selections").
pub const SCHEMA_VERSION: u32 = 2;

/// The schema version that introduced path-prefix selections.
pub const PATH_SELECTION_SCHEMA_VERSION: u32 = 2;

/// Path prefixes of one repository of a plan's selection (schema version 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathSelection {
    /// The repository.
    pub repository: String,
    /// Prefixes relative to its root, `/`-separated.
    pub prefixes: Vec<String>,
}

/// How a path-prefix selection separates the selected paths from the rest of
/// the repository. Version 1 has only focus (Named Starting Points,
/// NSP-AREQ11): the whole repository is present and the other paths stay
/// readable; enforced isolation applies to whole repositories only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PathIsolation {
    /// The agents are focused on the prefixes; nothing is hidden.
    FocusOnly,
}

impl PathIsolation {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            PathIsolation::FocusOnly => "focus-only",
        }
    }
}

/// The path selection a plan answers (schema version 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedPathSelection {
    /// The repository.
    pub repository: String,
    /// The prefixes, as requested.
    pub prefixes: Vec<String>,
    /// Always [`PathIsolation::FocusOnly`].
    pub isolation: PathIsolation,
    /// The build inputs of the prefixes: the other directories of the
    /// repository the selected paths need to build, sorted and unique, none
    /// equal to or below a prefix. A sparse session view holds the prefixes
    /// and these (`specs/Workspace-Repositories.md` § "Path-prefix
    /// selections"). Empty (and absent on the wire) when they need nothing
    /// beyond themselves, or the materializer reports none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
}

impl PlannedPathSelection {
    /// The directories a sparse working tree of this selection holds in
    /// full: the prefixes and their build inputs, sorted, without a trailing
    /// `/`.
    pub fn sparse_directories(&self) -> Vec<String> {
        let mut directories: Vec<String> = self
            .prefixes
            .iter()
            .chain(&self.inputs)
            .map(|path| path.strip_suffix('/').unwrap_or(path).to_string())
            .collect();
        directories.sort();
        directories.dedup();
        directories
    }
}

/// One protocol operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    /// Protocol/schema versions, supported platforms and capabilities. No
    /// network, no writes.
    Describe,
    /// Fetch the membership metadata at a source revision and pin every ref
    /// the selection could need. Network allowed; writes only to the
    /// preparer-owned cache.
    Resolve,
    /// Compute the dependency closure and layout from a resolution snapshot.
    /// No network, no writes.
    Plan,
    /// Create the repositories of an authorized plan in a fresh destination.
    Materialize,
}

impl Operation {
    /// Every operation, in protocol order.
    pub const ALL: [Operation; 4] = [
        Operation::Describe,
        Operation::Resolve,
        Operation::Plan,
        Operation::Materialize,
    ];

    /// The operation's wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Describe => "describe",
            Operation::Resolve => "resolve",
            Operation::Plan => "plan",
            Operation::Materialize => "materialize",
        }
    }

    /// The operation named `name`, if any.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.as_str() == name)
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A request envelope, generic over the operation's parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request<P> {
    /// Always [`PROTOCOL_VERSION`] for requests this crate sends.
    pub protocol_version: u32,
    /// The operation.
    pub operation: Operation,
    /// The descriptor's configuration, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    /// The operation's parameters.
    pub params: P,
}

/// `describe` takes no parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescribeParams {}

/// What `describe` reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescribeResult {
    /// The implementation's name (e.g. `plain-git`).
    pub name: String,
    /// The implementation's version.
    pub version: String,
    /// Protocol versions it speaks.
    pub protocol_versions: Vec<u32>,
    /// Platforms it runs on (`linux`, `macos`, `windows`).
    pub platforms: Vec<String>,
    /// Capabilities it may request in a plan (see [`crate::capability`]).
    pub capabilities: Vec<String>,
    /// JSON Schema of its configuration object.
    pub config_schema: Value,
    /// The revision of the version-1 schema it speaks ([`SCHEMA_VERSION`]);
    /// absent means 1. Path-prefix selections need
    /// [`PATH_SELECTION_SCHEMA_VERSION`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
}

impl DescribeResult {
    /// The schema version it reports (1 when absent).
    pub fn schema_version(&self) -> u32 {
        self.schema_version.unwrap_or(1)
    }
}

/// A workspace source: a repository and a revision of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSpec {
    /// Repository URL or absolute local path.
    pub repository: String,
    /// A ref or commit of that repository.
    pub revision: String,
}

/// `resolve` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveParams {
    /// The workspace source to resolve.
    pub source: SourceSpec,
    /// Absolute path of the preparer-owned cache, the only place `resolve`
    /// may write.
    pub cache_dir: String,
}

/// The source of a snapshot, with the commit its revision resolved to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedSource {
    /// Repository URL or path, as requested.
    pub repository: String,
    /// The requested revision.
    pub revision: String,
    /// The commit it resolved to.
    pub commit: String,
}

/// A content-addressed resolution snapshot: everything `plan` needs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolutionSnapshot {
    /// `sha256:<hex>` of the canonical JSON of the other fields (see
    /// [`crate::canonical::snapshot_id`]).
    pub id: String,
    /// The materializer that produced it.
    pub materializer: String,
    /// The resolved workspace source.
    pub source: ResolvedSource,
    /// Materializer-specific content, opaque to the preparer.
    pub data: Value,
}

/// `resolve` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveResult {
    /// The snapshot.
    pub snapshot: ResolutionSnapshot,
}

/// `plan` parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanParams {
    /// The snapshot `resolve` returned.
    pub snapshot: ResolutionSnapshot,
    /// The selected projects.
    pub projects: Vec<String>,
    /// An optional subset of the projects' repositories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<String>>,
    /// Path prefixes of one repository of the selection (schema version 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<PathSelection>,
}

/// Why a repository is in the closure.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ClosureReason {
    /// A member of a selected project.
    Project {
        /// The project.
        project: String,
    },
    /// Named explicitly in the repository subset.
    Selected,
    /// A dependency of another repository of the closure.
    Dependency {
        /// The repository that depends on it.
        of: String,
    },
}

impl fmt::Display for ClosureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClosureReason::Project { project } => write!(f, "member of project {project}"),
            ClosureReason::Selected => f.write_str("selected"),
            ClosureReason::Dependency { of } => write!(f, "dependency of {of}"),
        }
    }
}

/// One repository of a plan's closure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedRepository {
    /// Stable repository ID.
    pub id: String,
    /// Path relative to the materialization root.
    pub path: String,
    /// Where it is fetched from.
    pub url: String,
    /// The ref the commit was resolved from, when there was one.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// The pinned commit.
    pub commit: String,
    /// Repositories it depends on (each also in the closure).
    pub depends_on: Vec<String>,
    /// Why it is in the closure.
    pub reasons: Vec<ClosureReason>,
    /// Credential reference needed to fetch it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// The branches the workspace event feed follows in this repository
    /// (`specs/Workspace-Repositories.md` §"Tracked branches"), possibly
    /// none. It affects neither the closure nor what is materialized. Optional
    /// in the schema, so a materializer that predates it reports nothing
    /// tracked; always written by this side.
    #[serde(default)]
    pub track: Vec<String>,
}

/// A project of the snapshot's catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogProject {
    /// Project name.
    pub name: String,
    /// Human description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its member repositories.
    pub repositories: Vec<String>,
}

/// A digest-pinned build input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildInput {
    /// Input name.
    pub name: String,
    /// Content digest.
    pub digest: String,
}

/// A credential reference a plan needs, and for which repositories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredCredential {
    /// The reference (never a secret).
    pub reference: String,
    /// The repositories it fetches.
    pub repositories: Vec<String>,
}

/// A plan: the closure, its layout and what it needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// The snapshot it was planned from.
    pub snapshot_id: String,
    /// The requested projects.
    pub projects: Vec<String>,
    /// Every project the snapshot defines.
    pub catalog: Vec<CatalogProject>,
    /// The dependency closure.
    pub repositories: Vec<PlannedRepository>,
    /// Pinned build inputs.
    pub build_inputs: Vec<BuildInput>,
    /// Credentials the materialization needs.
    pub required_credentials: Vec<RequiredCredential>,
    /// Capabilities the materialization needs.
    pub required_capabilities: Vec<String>,
    /// The path selection the request carried, answered focus-only (schema
    /// version 2); absent when it carried none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_selection: Option<PlannedPathSelection>,
}

impl Plan {
    /// The closure entry with `id`.
    pub fn repository(&self, id: &str) -> Option<&PlannedRepository> {
        self.repositories.iter().find(|repo| repo.id == id)
    }
}

/// `materialize` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaterializeParams {
    /// The authorized plan.
    pub plan: Plan,
    /// Absolute path of the fresh staging directory to create the layout in.
    pub destination: String,
    /// The durable invocation key.
    pub invocation_key: String,
}

/// A repository as materialized.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaterializedRepository {
    /// Repository ID.
    pub id: String,
    /// Path relative to the destination.
    pub path: String,
    /// The commit checked out.
    pub commit: String,
}

/// A dependency link between two materialized repositories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyLink {
    /// The dependent repository.
    pub from: String,
    /// The repository it depends on.
    pub to: String,
}

/// Verification evidence for one repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// The repository.
    pub repository: String,
    /// Evidence kind; `git-head` is the only one in version 1.
    pub kind: String,
    /// `HEAD` as observed.
    pub head: String,
    /// `HEAD^{tree}` as observed.
    pub tree: String,
}

/// The kind of [`Evidence`] version 1 defines.
pub const EVIDENCE_GIT_HEAD: &str = "git-head";

/// `materialize` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaterializeResult {
    /// Actual commits and layout.
    pub repositories: Vec<MaterializedRepository>,
    /// Dependency links.
    pub dependency_links: Vec<DependencyLink>,
    /// Verification evidence.
    pub evidence: Vec<Evidence>,
}

/// A protocol error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    /// The request's protocol version is not one the materializer speaks.
    UnsupportedProtocolVersion,
    /// The request named an operation the materializer does not know.
    UnknownOperation,
    /// The request is malformed.
    InvalidRequest,
    /// The configuration object is invalid.
    InvalidConfiguration,
    /// A requested project is not in the snapshot's catalog.
    UnknownProject,
    /// A requested repository is not a member of the selected projects.
    UnknownRepository,
    /// A path prefix names no directory of its repository (schema version 2).
    UnknownPath,
    /// The membership metadata is invalid.
    InvalidMembership,
    /// The selection needs a capability the materializer lacks.
    UnsupportedCapability,
    /// `resolve` failed.
    ResolveFailed,
    /// `plan` failed.
    PlanFailed,
    /// `materialize` failed.
    MaterializeFailed,
    /// Anything else.
    Internal,
}

impl ErrorCode {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::UnsupportedProtocolVersion => "unsupported-protocol-version",
            ErrorCode::UnknownOperation => "unknown-operation",
            ErrorCode::InvalidRequest => "invalid-request",
            ErrorCode::InvalidConfiguration => "invalid-configuration",
            ErrorCode::UnknownProject => "unknown-project",
            ErrorCode::UnknownRepository => "unknown-repository",
            ErrorCode::UnknownPath => "unknown-path",
            ErrorCode::InvalidMembership => "invalid-membership",
            ErrorCode::UnsupportedCapability => "unsupported-capability",
            ErrorCode::ResolveFailed => "resolve-failed",
            ErrorCode::PlanFailed => "plan-failed",
            ErrorCode::MaterializeFailed => "materialize-failed",
            ErrorCode::Internal => "internal",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A protocol error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolError {
    /// The code.
    pub code: ErrorCode,
    /// Human message.
    pub message: String,
    /// With [`ErrorCode::UnsupportedProtocolVersion`]: the versions spoken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_versions: Option<Vec<u32>>,
}

impl ProtocolError {
    /// An error with `code` and `message`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            supported_versions: None,
        }
    }

    /// The refusal of a request in `requested` version.
    pub fn unsupported_version(requested: &Value) -> Self {
        Self {
            code: ErrorCode::UnsupportedProtocolVersion,
            message: format!(
                "protocol version {requested} is not supported; this materializer speaks {SUPPORTED_PROTOCOL_VERSIONS:?}"
            ),
            supported_versions: Some(SUPPORTED_PROTOCOL_VERSIONS.to_vec()),
        }
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// A response envelope: a result or an error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(deserialize = "R: Deserialize<'de>"))]
pub struct Response<R> {
    /// The responder's protocol version.
    pub protocol_version: u32,
    /// The operation answered; absent when the request named none known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<Operation>,
    /// The result, on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<R>,
    /// The error, on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ProtocolError>,
}

impl<R> Response<R> {
    /// A successful response.
    pub fn ok(operation: Operation, result: R) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            operation: Some(operation),
            result: Some(result),
            error: None,
        }
    }

    /// A failed response.
    pub fn error(operation: Option<Operation>, error: ProtocolError) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            operation,
            result: None,
            error: Some(error),
        }
    }
}

/// Wire name of a platform this process runs on, as `describe` reports it.
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}
