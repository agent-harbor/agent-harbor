// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire types of the cache backend protocol, version 1.
//!
//! One JSON request goes to a backend process's stdin and one JSON response
//! comes back on its stdout (`specs/Named-Starting-Points.md` § "Cache
//! algebra" → "The backend contract"). The normative description is the JSON
//! Schema `specs/Schemas/cache-backend.v1.schema.json`; these types mirror it
//! and [`crate::schema`] checks every document against it at the seam, so a
//! drift between the two fails loudly. The same types are the parameters and
//! results of the Rust trait [`crate::CacheBackend`], so an in-process backend
//! and a backend process are held to one contract.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// The protocol version this crate speaks.
pub const PROTOCOL_VERSION: u32 = 1;

/// Every protocol version this crate speaks, for the
/// `unsupported-protocol-version` refusal.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[PROTOCOL_VERSION];

/// The revision of the version-1 schema this crate speaks. `describe` reports
/// it; later additive revisions bump it, as the materializer protocol's
/// `schema_version` does (`specs/Workspace-Repositories.md` § "Path-prefix
/// selections"). Revision 2 adds `contract`'s `paths` (a monorepo path
/// subset, `specs/Named-Starting-Points.md` § "Monorepo path subsets").
/// Revision 3 adds `export`'s `delivery` and the `inspect` operation (a
/// bundle for a target without images, `specs/Named-Starting-Points.md`
/// § "Transport without images").
pub const SCHEMA_VERSION: u32 = 3;

/// The schema revision that introduced `contract`'s `paths`. Agent Harbor
/// never sends `paths` to a backend reporting an earlier revision.
pub const CONTRACT_PATHS_SCHEMA_VERSION: u32 = 2;

/// The schema revision that introduced `export`'s `delivery` and `inspect`.
/// Agent Harbor never sends either to a backend reporting an earlier
/// revision.
pub const DELIVERY_SCHEMA_VERSION: u32 = 3;

/// The longest identity the protocol accepts.
pub const MAX_IDENTITY_LEN: usize = 200;

/// The cache algebra mode a backend declares
/// (`specs/Named-Starting-Points.md` § "Cache algebra"). A starting-point
/// definition declares the same value as `cache.mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheMode {
    /// `produce` per repository, `combine` into any selection.
    Composable,
    /// `produce` only over the exact selection (the default).
    WholeWorkspace,
}

impl CacheMode {
    /// The configuration and wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            CacheMode::Composable => "composable",
            CacheMode::WholeWorkspace => "whole-workspace",
        }
    }
}

impl fmt::Display for CacheMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One protocol operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    /// Name, version, protocol and schema versions, mode.
    Describe,
    /// Build an artifact for a selection.
    Produce,
    /// Combine artifacts into one for a larger selection (composable only).
    Combine,
    /// Whether two artifacts may be combined or substituted, with an
    /// explanation when not.
    Compatible,
    /// An artifact without what derives from excluded repositories, or
    /// "rebuild".
    Contract,
    /// Serialize artifacts into a bundle.
    Export,
    /// Verify and unpack a bundle.
    Import,
    /// Verify a bundle and read its manifest, writing nothing (schema
    /// revision 3).
    Inspect,
}

impl Operation {
    /// Every operation, in protocol order.
    pub const ALL: [Operation; 8] = [
        Operation::Describe,
        Operation::Produce,
        Operation::Combine,
        Operation::Compatible,
        Operation::Contract,
        Operation::Export,
        Operation::Import,
        Operation::Inspect,
    ];

    /// The operation's wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Describe => "describe",
            Operation::Produce => "produce",
            Operation::Combine => "combine",
            Operation::Compatible => "compatible",
            Operation::Contract => "contract",
            Operation::Export => "export",
            Operation::Import => "import",
            Operation::Inspect => "inspect",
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
#[serde(deny_unknown_fields)]
pub struct Request<P> {
    /// Always [`PROTOCOL_VERSION`] for requests this crate sends.
    pub protocol_version: u32,
    /// The operation.
    pub operation: Operation,
    /// The operation's parameters.
    pub params: P,
}

/// `describe` takes no parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescribeParams {}

/// What `describe` reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendDescription {
    /// The implementation's name (`whole-workspace-default`, `reprobuild`).
    pub name: String,
    /// The implementation's version.
    pub version: String,
    /// Protocol versions it speaks.
    pub protocol_versions: Vec<u32>,
    /// The revision of the version-1 schema it speaks ([`SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// The cache algebra mode it declares.
    pub mode: CacheMode,
}

/// One repository of a selection: its revision and where it is in the
/// layout.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    /// The pinned revision (a commit).
    pub revision: String,
    /// The path relative to the workspace root, `/`-separated.
    pub path: String,
}

/// `produce` parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProduceParams {
    /// The tenant (organization) the artifact is built for.
    pub tenant: String,
    /// The selection: repository id → revision and layout path.
    pub members: BTreeMap<String, Member>,
    /// The build configuration, an object Agent Harbor does not interpret.
    pub configuration: serde_json::Map<String, Value>,
    /// Toolchain identities by name.
    pub toolchain: BTreeMap<String, String>,
    /// Absolute path of the materialized layout. Incidental: it never enters
    /// an identity.
    pub workspace_root: String,
}

/// A part of a combined artifact: one of the per-repository artifacts it is
/// made of.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPart {
    /// Its identity.
    pub identity: String,
    /// Its members.
    pub members: BTreeMap<String, Member>,
    /// Its content digest.
    pub content_digest: String,
}

/// An artifact, as a backend reports it. Agent Harbor reads the identity,
/// members, content digest and parents; it never reads the contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// The backend-chosen identity.
    pub identity: String,
    /// The repositories it covers.
    pub members: BTreeMap<String, Member>,
    /// `sha256:<hex>` digest of its contents, as the backend computes it.
    pub content_digest: String,
    /// For a combined artifact, the per-repository artifacts it is made of,
    /// sorted by identity; empty otherwise.
    pub parents: Vec<ArtifactPart>,
}

/// `combine` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CombineParams {
    /// The artifacts to combine, by identity.
    pub artifacts: Vec<String>,
}

/// `compatible` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompatibleParams {
    /// One artifact.
    pub left: String,
    /// The other.
    pub right: String,
}

/// One input on which two artifacts differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Difference {
    /// The input: `tenant`, `toolchain.<name>`, `selection`, `revision`,
    /// `path`, `configuration.<key>`, or a backend's own input name.
    pub input: String,
    /// The repository it concerns, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The left artifact's value (`null` when it has none).
    pub left: Value,
    /// The right artifact's value.
    pub right: Value,
}

/// What `compatible` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    /// Whether the two may be combined or substituted.
    pub compatible: bool,
    /// Why not; empty exactly when compatible.
    pub explanation: Vec<Difference>,
}

/// `contract` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractParams {
    /// The artifact to contract.
    pub artifact: String,
    /// The repositories to remove.
    pub excluded: Vec<String>,
    /// Schema revision 2: keep, of one remaining repository, only what
    /// derives from these directories (a monorepo path subset). Absent: the
    /// remaining repositories are kept whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<ContractPaths>,
}

/// The part of one repository a `contract` keeps (schema revision 2): the
/// directories a sparse working tree of the subset holds in full (the
/// selected prefixes and their build inputs). By Git's cone rule the files
/// directly in the repository's root and in every directory leading to a
/// kept directory are kept too
/// (<https://git-scm.com/docs/git-sparse-checkout#_internalscone_pattern_set>).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractPaths {
    /// The repository (a member of the artifact, not excluded).
    pub repository: String,
    /// Directories relative to its root, `/`-separated, sorted and unique.
    pub keep: Vec<String>,
}
/// What `contract` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ContractOutcome {
    /// The artifact without the excluded repositories' contents.
    Contracted {
        /// The contracted artifact.
        artifact: Artifact,
    },
    /// No sound contraction exists; produce over the remaining selection.
    Rebuild {
        /// Why.
        reason: String,
    },
}

/// `export` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportParams {
    /// The artifacts to export, by identity.
    pub artifacts: Vec<String>,
    /// Absolute path of the bundle file to create; it must not exist.
    pub destination: String,
    /// Schema revision 3: make the bundle a **delivery** for a target that
    /// offers no reusable images. Absent: a bundle of the artifacts alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryParams>,
}

/// What a delivery bundle carries besides the artifacts (schema revision 3,
/// `specs/Named-Starting-Points.md` § "Transport without images").
///
/// The bundle holds, for a target with no backend, the artifacts in the form
/// a build there uses them, the checkouts of the artifacts' repositories as
/// the layout at `workspace_root` holds them (at the artifacts' revisions),
/// and the software their build needs, with an entry that verifies and
/// restores it all on the target. It holds nothing of any other repository
/// of the layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryParams {
    /// Absolute path of the layout (the session's working tree) whose
    /// checkouts are delivered.
    pub workspace_root: String,
}

/// `inspect` parameters (schema revision 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectParams {
    /// Absolute path of the bundle file.
    pub bundle: String,
    /// The digest `export` reported.
    pub digest: String,
}

/// The backend that wrote a bundle: what `describe` reported when it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleBackend {
    /// The implementation's name.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Its mode.
    pub mode: CacheMode,
}

/// What a directory a delivery needs on its target is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RootRole {
    /// Where the delivered checkouts are restored.
    Workspace,
    /// The backend's store on the target.
    Store,
    /// The backend's action cache on the target.
    ActionCache,
    /// Where the delivered software is restored.
    Software,
    /// The home directory builds on the target run with.
    Home,
}

/// An absolute directory a delivery restores into on its target. Bundles of
/// some backends are path-locked: the target must provide exactly this path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleRoot {
    /// What it is for.
    pub role: RootRole,
    /// The absolute path.
    pub path: String,
}

/// How a target with no backend verifies and restores a delivery bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreEntry {
    /// The program, relative to the root of the unpacked bundle, run with no
    /// arguments as the target's administrator. It verifies what it restores
    /// (the backend's validity check, on the target) before it writes into
    /// any root, and exits non-zero on any refusal.
    pub entry: String,
    /// The commands the target must already have for it to run.
    pub requires: Vec<String>,
}

/// What `inspect` answers: a bundle's manifest, read without importing it
/// (schema revision 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleManifest {
    /// The backend that wrote it.
    pub backend: BundleBackend,
    /// The tenant its artifacts were built for.
    pub tenant: String,
    /// The artifacts it holds, by identity, sorted.
    pub artifacts: Vec<String>,
    /// The repositories whose checkouts it holds, sorted; empty for a bundle
    /// that is not a delivery.
    pub repositories: Vec<String>,
    /// Whether it holds the software the repositories' build needs.
    pub software: bool,
    /// The directories it restores into on a target, sorted; empty for a
    /// bundle that is not a delivery.
    pub roots: Vec<BundleRoot>,
    /// How a target restores it; absent for a bundle that is not a delivery
    /// (it is imported by a backend instead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreEntry>,
    /// After a restore: an absolute path on the target of a shell script that,
    /// sourced, sets the environment a build in the delivered workspace runs
    /// in (the software on `PATH`, the backend's roots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<String>,
}

/// What `export` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportResult {
    /// The bundle file written.
    pub bundle: String,
    /// `sha256:<hex>` of the bundle's bytes.
    pub digest: String,
    /// The artifacts it holds, by identity.
    pub artifacts: Vec<String>,
}

/// `import` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportParams {
    /// Absolute path of the bundle file.
    pub bundle: String,
    /// The digest `export` reported.
    pub digest: String,
}

/// What `import` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportResult {
    /// The artifacts the bundle made available, sorted by identity.
    pub artifacts: Vec<Artifact>,
}

/// A protocol error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    /// The request's protocol version is not one the backend speaks.
    UnsupportedProtocolVersion,
    /// The request named an operation the protocol version does not define.
    UnknownOperation,
    /// The request is malformed.
    InvalidRequest,
    /// An identity the backend's store does not hold.
    UnknownArtifact,
    /// A repository the artifact does not cover.
    UnknownRepository,
    /// `combine` on a whole-workspace backend.
    NotComposable,
    /// `combine` of artifacts that are not compatible.
    Incompatible,
    /// A bundle that fails its digest or the backend's validity check.
    BundleInvalid,
    /// `export`'s `delivery` asked of a backend that cannot write a bundle a
    /// target without the backend restores (schema revision 3).
    DeliveryUnsupported,
    /// An identity the store holds with other contents.
    IdentityConflict,
    /// The build failed.
    BuildFailed,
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
            ErrorCode::UnknownArtifact => "unknown-artifact",
            ErrorCode::UnknownRepository => "unknown-repository",
            ErrorCode::NotComposable => "not-composable",
            ErrorCode::Incompatible => "incompatible",
            ErrorCode::BundleInvalid => "bundle-invalid",
            ErrorCode::DeliveryUnsupported => "delivery-unsupported",
            ErrorCode::IdentityConflict => "identity-conflict",
            ErrorCode::BuildFailed => "build-failed",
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
    /// With [`ErrorCode::Incompatible`]: what differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Vec<Difference>>,
}

impl ProtocolError {
    /// An error with `code` and `message`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            supported_versions: None,
            explanation: None,
        }
    }

    /// The refusal of a document in protocol version `found`.
    pub fn unsupported_version(found: &Value) -> Self {
        Self {
            code: ErrorCode::UnsupportedProtocolVersion,
            message: format!(
                "cache backend protocol version {found} is not supported; this side speaks {SUPPORTED_PROTOCOL_VERSIONS:?}"
            ),
            supported_versions: Some(SUPPORTED_PROTOCOL_VERSIONS.to_vec()),
            explanation: None,
        }
    }

    /// The refusal of an operation the protocol version does not define.
    pub fn unknown_operation(found: &Value) -> Self {
        Self::new(
            ErrorCode::UnknownOperation,
            format!(
                "{found} is not an operation of cache backend protocol version {PROTOCOL_VERSION}"
            ),
        )
    }

    /// The refusal of `combine` over artifacts that differ by `explanation`.
    pub fn incompatible(explanation: Vec<Difference>) -> Self {
        let inputs: Vec<String> = explanation
            .iter()
            .map(|difference| match &difference.repository {
                Some(repository) => format!("{} of {repository}", difference.input),
                None => difference.input.clone(),
            })
            .collect();
        Self {
            code: ErrorCode::Incompatible,
            message: format!("the artifacts are not compatible: {}", inputs.join(", ")),
            supported_versions: None,
            explanation: Some(explanation),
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
#[serde(bound(deserialize = "R: Deserialize<'de>"), deny_unknown_fields)]
pub struct Response<R> {
    /// The responder's protocol version.
    pub protocol_version: u32,
    /// The operation answered, as the request named it; absent when the
    /// request named none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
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
            operation: Some(operation.as_str().to_string()),
            result: Some(result),
            error: None,
        }
    }

    /// A failed response to a request that named `operation`.
    pub fn error(operation: Option<String>, error: ProtocolError) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            operation,
            result: None,
            error: Some(error),
        }
    }
}

/// Whether `identity` is a well-formed identity: 1 to [`MAX_IDENTITY_LEN`]
/// letters, digits, `.`, `_`, `:`, `+` or `-`, starting with a letter or
/// digit. Such an identity is safe as a file name and in a log line.
pub fn valid_identity(identity: &str) -> bool {
    let mut chars = identity.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    identity.len() <= MAX_IDENTITY_LEN
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '+' | '-'))
}
