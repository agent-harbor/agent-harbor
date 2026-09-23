// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dedicated Active Proxy package protocol values, independent of the UI plugin
//! protocol, filesystem services, signature verification, and owner approval.
//! See <https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extras.md>.

use crate::extra_capability::CapabilityRequest;
use serde::{Deserialize, Serialize};

/// Supported, explicit package target (no ambient interpreter selection).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Platform {
    /// Windows AMD64.
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
    /// Windows ARM64.
    WindowsAarch64,
    /// Linux AMD64.
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    /// Linux ARM64.
    LinuxAarch64,
    /// macOS AMD64.
    #[serde(rename = "macos-x86_64")]
    MacosX86_64,
    /// macOS ARM64.
    MacosAarch64,
}

impl Platform {
    /// Identify this build target; unsupported hosts fail closed.
    pub fn current() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => Some(Self::WindowsX86_64),
            ("windows", "aarch64") => Some(Self::WindowsAarch64),
            ("linux", "x86_64") => Some(Self::LinuxX86_64),
            ("linux", "aarch64") => Some(Self::LinuxAarch64),
            ("macos", "x86_64") => Some(Self::MacosX86_64),
            ("macos", "aarch64") => Some(Self::MacosAarch64),
            _ => None,
        }
    }
}

/// Provider-neutral complete logical items; opaque media is not supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Complete structured tool call.
    ToolCall,
    /// Complete text item.
    Text,
}

/// Roles define authority, not process scheduling order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuleRole {
    /// Advisory inspection of the immutable original.
    ObserveOriginal,
    /// Propose changes to declared targets.
    Mutate,
    /// Validate the final candidate without repairing it.
    ValidateFinal,
    /// Advisory inspection after commit.
    ObserveFinal,
}

/// Ambient facilities are explicit requests, never implicit process privileges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AmbientFacility {
    /// Wall-clock access.
    Clock,
    /// Non-deterministic entropy.
    Random,
    /// Inherited environment (high risk; host may refuse).
    Environment,
    /// Creation of additional processes (high risk; host may refuse).
    ChildProcesses,
}

/// Exact static filter sets; an empty set means no constraint on that dimension.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Applicability {
    /// Exact provider-profile identifiers.
    pub providers: Vec<String>,
    /// Exact client-profile identifiers.
    pub clients: Vec<String>,
    /// Exact tool identifiers.
    pub tools: Vec<String>,
}

/// Typed response field; tool pointers have exact RFC 6901 semantics.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ResponseTarget {
    /// One exact tool argument field, not all descendants.
    ToolField {
        /// Exact tool name.
        tool: String,
        /// Non-root JSON pointer.
        pointer: String,
    },
    /// Provider text, excluding tool arguments and credentials.
    Text {},
}

/// Bounded process concurrency. Cross-session sharing is not expressible.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Concurrency {
    /// Maximum simultaneously evaluating items.
    pub max_in_flight: u32,
    /// Decisions may not depend on evaluation order; required for mutation.
    pub order_independent: bool,
}

/// Requested maxima; neither these values nor installation configure a runtime.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
// RuntimeConfig already exposes a distinct CPU/memoryMiB ResourceLimits schema.
// Keep this component identity separate without changing any JSON/TOML field.
#[cfg_attr(feature = "utoipa", schema(as = ActiveProxyResourceLimits))]
#[serde(deny_unknown_fields)]
pub struct ResourceLimits {
    /// Per-item deadline.
    pub deadline_ms: u32,
    /// Maximum resident memory.
    pub memory_bytes: u64,
    /// Maximum protocol line size.
    pub max_message_bytes: u32,
    /// Maximum waiting requests.
    pub queue_capacity: u32,
    /// Bounded captured diagnostic output.
    pub stderr_bytes: u32,
    /// Maximum crash restarts for this process instance.
    pub restart_budget: u32,
}

/// One platform's package-relative executable with exact argv and content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Entrypoint {
    /// Explicit supported platform.
    pub platform: Platform,
    /// Relative to the Extra root, never PATH or an option template.
    pub path: String,
    /// Blake3 hex digest of captured executable bytes.
    pub digest: String,
    /// Frozen arguments, excluding argv[0]; no shell expansion/interpolation.
    pub argv: Vec<String>,
}

/// A packaged grammar, launcher input, or other immutable required data file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// Extra-root-relative path.
    pub path: String,
    /// Blake3 hex digest of captured bytes.
    pub digest: String,
}

/// One versioned correction rule. Composition is later compiled by the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum RiskClass {
    /// Advisory-only detector.
    ObserveOnly,
    /// Claimed unique, deterministic authority-preserving correction.
    SilentSafe,
    /// Requires an independent owner approval channel.
    ApprovalRequired,
}

/// Atomic failure behavior; repository options cannot weaken it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FallbackPolicy {
    /// Roll back to the complete original item.
    Passthrough,
    /// Release no partial item.
    Block,
}

/// Brokered executable identity/version requirement (not own packaged code).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ExecutableRequirement {
    /// Trusted catalog entry identifier, never PATH.
    pub catalog_id: String,
    /// Exact external executable digest.
    pub digest: String,
    /// Supported executable SemVer range.
    pub version_range: String,
}

impl ExecutableRequirement {
    /// Parse and canonicalize a supported SemVer requirement without selecting
    /// or launching any catalog executable.
    pub fn canonical_version_range(&self) -> Result<String, String> {
        semver::VersionReq::parse(&self.version_range)
            .map(|range| range.to_string())
            .map_err(|e| e.to_string())
    }
}

/// Rule-scoped security maxima, compared semantically by the capability registry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct RulePolicy {
    /// Complete logical kinds admitted to this rule.
    pub item_kinds: Vec<ItemKind>,
    /// Publisher risk claim; not proof that silent correction is safe.
    pub risk_class: RiskClass,
    /// Failure disposition.
    pub fallback_policy: FallbackPolicy,
    /// Per-rule ceilings, bounded by the plugin-wide ceiling.
    pub limits: ResourceLimits,
    /// Project-relative read subtrees needed as immutable evidence.
    pub required_project_evidence: Vec<String>,
    /// Broker identities and supported version ranges.
    pub required_executables: Vec<ExecutableRequirement>,
}

/// Named implementations within this plugin's signed executable; none is a
/// shell command, path, dynamically imported module, or option template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct RuleStages {
    /// Static/semantic matcher implementation.
    pub matcher: String,
    /// Input validator implementation.
    pub validator: String,
    /// Optional transform implementation; required exactly for mutators.
    pub transformer: Option<String>,
    /// Output validator implementation.
    pub output_validator: String,
}

/// One versioned correction rule. Composition is later compiled by the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Stable ID, unique within this plugin.
    pub id: String,
    /// Publisher's immutable rule revision.
    pub revision: String,
    /// Authority role.
    pub role: RuleRole,
    /// Exact static applicability constraints.
    pub applicability: Applicability,
    /// Declared provider-content inspection targets.
    pub read_set: Vec<ResponseTarget>,
    /// Declared mutation targets; empty for non-mutators.
    pub write_set: Vec<ResponseTarget>,
    /// Rule IDs this mutator explicitly composes after (not a total order).
    pub composes_after: Vec<String>,
    /// Same input and immutable context produce the same decision.
    pub deterministic: bool,
    /// Reapplying its transformation produces no further change.
    pub idempotent: bool,
    /// Typed security policy and evidence requirements.
    pub policy: RulePolicy,
    /// Implementation identities, frozen as part of this code revision.
    pub stages: RuleStages,
    /// Captured pairwise composition fixtures, required when composing.
    pub compatibility_fixtures: Vec<Resource>,
}

/// Version 1 dedicated Active Proxy manifest. Fields are closed and security
/// maxima are explicit; v1 has no configurable security fields or interpolation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ActiveProxyManifest {
    /// Exactly 1; unknown schema versions fail closed.
    pub schema_version: u32,
    /// Dedicated Active Proxy protocol SemVer range, not the UI protocol.
    pub protocol_range: String,
    /// Minimum Agent Harbor host SemVer.
    pub minimum_host_version: String,
    /// Exact supported targets, matching entrypoints one-to-one.
    pub platforms: Vec<Platform>,
    /// Immutable executable launch identities.
    pub entrypoints: Vec<Entrypoint>,
    /// Referenced data files, each covered by the whole-artifact hash.
    pub resources: Vec<Resource>,
    /// Complete logical kinds that may be delivered to this plugin.
    pub item_kinds: Vec<ItemKind>,
    /// Ordered declaration is not execution order; session policy orders mutators.
    pub rules: Vec<Rule>,
    /// Explicit broker requests, validated by the shared capability registry.
    pub capabilities: Vec<CapabilityRequest>,
    /// Process concurrency contract.
    pub concurrency: Concurrency,
    /// Requested resource ceilings.
    pub limits: ResourceLimits,
}

impl ActiveProxyManifest {
    /// Structural version validation only; this does not assert host compatibility.
    pub fn validate_versions(&self) -> Result<(), String> {
        if self.schema_version != 1 {
            return Err("unsupported Active Proxy manifest schema version".into());
        }
        semver::VersionReq::parse(&self.protocol_range).map_err(|e| e.to_string())?;
        semver::Version::parse(&self.minimum_host_version).map_err(|e| e.to_string())?;
        for executable in self.rules.iter().flat_map(|r| &r.policy.required_executables) {
            semver::VersionReq::parse(&executable.version_range).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Explicit compatibility against an actual host/platform/protocol tuple.
    /// Passing this check is not grant approval or evidence of runtime support.
    pub fn compatible_with(&self, platform: Platform, host: &str, protocol: &str) -> bool {
        let Ok(minimum) = semver::Version::parse(&self.minimum_host_version) else {
            return false;
        };
        let Ok(host) = semver::Version::parse(host) else {
            return false;
        };
        let Ok(protocol) = semver::Version::parse(protocol) else {
            return false;
        };
        let Ok(range) = semver::VersionReq::parse(&self.protocol_range) else {
            return false;
        };
        self.schema_version == 1
            && self.platforms.contains(&platform)
            && host >= minimum
            && range.matches(&protocol)
    }
}

/// Captured audit projection, shared by CLI, HTTP and catalog. This is a request
/// display, not authenticated signing evidence or a grant/launch plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ActiveProxyInspection {
    /// Stable part identifier.
    pub id: String,
    /// Package-relative nested manifest path.
    pub manifest_path: String,
    /// Typed metadata parsed from held captured bytes.
    pub manifest: ActiveProxyManifest,
    /// Explicit requests including derived item, role, read/write and code atoms.
    pub requests: Vec<CapabilityRequest>,
    /// Informational host tuple check; catalog structure may be valid elsewhere.
    pub host_compatible: bool,
    /// All parts remain inert until approval and the dedicated runtime exist.
    pub state: ActiveProxyAvailability,
}

/// No enabled/approved variant exists while the host/approval runtime is absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ActiveProxyAvailability {
    /// Installation/inspection never grants execution or mutation.
    GrantBlockedRuntimeUnavailable,
}
