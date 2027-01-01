// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sandbox profile catalog and the reduction of configuration to a
//! [`SandboxSpec`].
//!
//! Normative text: `specs/Sandboxing/Sandbox-Profile-Catalog.md`
//! (§ Configuration representation, § Built-in profiles, § Resolution) and
//! `specs/Sandboxing/Sandbox-Spec.md` (§ Reduction at the edge).
//!
//! # Shape
//!
//! - [`SandboxProfileBody`] is the schema of one `[sandbox-profiles.<name>]`
//!   table: the profile-only fields plus the `[sandbox]` key set, which is
//!   [`SandboxConfig`] flattened in, so one type describes both.
//! - [`EffectiveConfig`] is the configuration a launch resolves against: the
//!   layer documents, lowest precedence first, after non-overridable pins were
//!   applied, each tagged with its scope and origin. `config-core` builds it
//!   (`Resolved::sandbox_effective_config`); this crate cannot depend on
//!   `config-core`, which depends on it.
//! - [`SandboxProfileCatalog`] merges `sandbox-profiles.<name>.*` field by field
//!   across those layers, adds the built-ins, applies `extends`, validates, and
//!   produces each profile's [`NormalizedProfile`] (RFC 8785 canonical JSON and
//!   its SHA-256 revision digest).
//! - [`resolve_sandbox_spec`] selects a profile, looks it up, applies the
//!   per-invocation overrides under the profile's `overrides` policy, applies
//!   the monotonic policy floor ([`crate::policy_floor`]) and parses the result
//!   into a [`SandboxSpec`] — or fails with every [`SandboxResolutionError`].
//!
//! # The policy floor sees profile values too
//!
//! A profile's fields are attributed to the layer that set them, and the floor
//! is fed those attributions together with the `[sandbox]` overrides. Without
//! that, a repository could move a relaxation the floor clamps in `[sandbox]`
//! (say `rw-paths = ["~"]`) into a profile it defines and selects, and the floor
//! would never see it. The floor itself is applied unchanged.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::OnceLock;

use ah_domain_types::canonical_json;
use ah_domain_types::sandbox::{
    ByteSize, ConfinementProfile, CpuQuota, Digest, EgressAllowlist, EscapePolicy,
    FilesystemPolicy, FsAccessMode, GuestOs, HostPath, HostView, ImageRef, IoThrottle,
    MAX_BYTE_SIZE, MmapExec, MmapExecPolicy, NestingPolicy, NetworkMode, NetworkPolicy,
    ProcessPolicy, ProfileName, ProfileVersion, ResourceLimits, SandboxBackend, SandboxKind,
    SandboxSpec, SandboxValueError, SpecOrigin, ValidationRule, VmOrchestrator,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::policy_floor::{
    ConfigScopeTier, Constraint, FloorRefusal, KeyRequest, Monotonicity, ScopeRef,
    SecurityCriticalKey, SecurityValue, SessionPolicy, THIRD_PARTY_SANDBOX_PROFILE,
    apply_policy_floor, monotonicity_is_stricter,
};
use crate::sandbox::{SandboxConfig, SandboxLimits};
use crate::sandbox_defaults::{ConfiguredResources, SandboxHostCapacity, resolve_host_resources};

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

/// The configuration key of the keyed profile table.
pub const PROFILES_KEY: &str = "sandbox-profiles";
/// The configuration key of the legacy `[[sandbox-profile]]` list.
pub const LEGACY_PROFILES_KEY: &str = "sandbox-profile";
/// The configuration key of the `[sandbox]` section.
pub const SANDBOX_SECTION_KEY: &str = "sandbox";
/// The longest `extends` chain, counted in links.
pub const MAX_EXTENDS_DEPTH: usize = 8;
/// The version of `third_party_native_minimal_v1` this build implements.
/// Must equal `ah_sandbox::THIRD_PARTY_PROFILE_VERSION`, which the conformance
/// gate matches against artifacts (that crate may not depend on this one).
pub const THIRD_PARTY_PROFILE_VERSION: &str = "1.0.0";

/// A profile's sandbox kind (`kind`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileKindSetting {
    /// Runs on the host; policy-gated.
    Disabled,
    /// The platform's native sandbox.
    Local,
    /// An OCI dev container.
    Devcontainer,
    /// A virtual machine.
    Vm,
}

/// Which per-invocation overrides a profile accepts (`overrides`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum OverridesPolicy {
    /// Any override applies.
    Any,
    /// An override may only move a field toward the stricter end of its order.
    TightenOnly,
}

impl OverridesPolicy {
    /// The configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::TightenOnly => "tighten-only",
        }
    }
}

/// A profile's network mode (`network`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkSetting {
    /// Loopback only.
    None,
    /// Only the `egress-allowlist` destinations.
    Allowlist,
    /// Only through the egress broker.
    Brokered,
    /// Unrestricted egress.
    Host,
}

/// How much of the host tree is visible (`host-view`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HostViewSetting {
    /// The host tree.
    Full,
    /// The system runtime read view.
    System,
    /// The workspace and a scratch area only.
    None,
}

/// The fields of one `[sandbox-profiles.<name>]` table: the profile-only
/// fields plus every key of the `[sandbox]` section ([`SandboxConfig`],
/// flattened), so one type describes both. The configuration schema uses
/// [`SandboxProfileBody`], which closes this set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct SandboxProfileFields {
    /// Free text shown in pickers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The sandbox kind. Inherited through `extends`, else `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProfileKindSetting>,
    /// The parent profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    /// The override policy; `tighten-only` by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<OverridesPolicy>,
    /// The network mode; `none` by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkSetting>,
    /// Host patterns and CIDRs for `network = "allowlist"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_allowlist: Option<Vec<String>>,
    /// The host view; `full` by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_view: Option<HostViewSetting>,
    /// The container or VM image (`devcontainer` and `vm` kinds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The VM orchestrator (`vm` kind), as `ah agent start --vm-orchestrator`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_orchestrator: Option<String>,
    /// The VM guest OS (`vm` kind), as `ah agent start --vm-guest-os`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_guest_os: Option<String>,
    /// The `[sandbox]` key set.
    #[serde(flatten)]
    pub settings: SandboxConfig,
}

/// The schema type of one `[sandbox-profiles.<name>]` table: exactly the keys of
/// [`SandboxProfileFields`] except [`SECTION_ONLY_KEYS`], and no others.
///
/// A newtype with a hand-written schema because `schemars` drops
/// `additionalProperties: false` from a struct with a flattened field
/// (issues/2026-10-05-a-misspelled-configuration-key-is-silently-ignored.org),
/// which would let a misspelled profile key through file validation. `profile`
/// and `sudo` belong to `[sandbox]` only: a profile does not select a profile,
/// and the sudo broker is a separate launch setting (Sandbox-Spec § Out of
/// scope).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SandboxProfileBody(pub SandboxProfileFields);

impl schemars::JsonSchema for SandboxProfileBody {
    fn schema_name() -> String {
        "SandboxProfileBody".to_string()
    }

    fn json_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        let mut schema = SandboxProfileFields::json_schema(generator).into_object();
        let object = schema.object();
        for key in SECTION_ONLY_KEYS {
            object.properties.remove(*key);
        }
        object.additional_properties = Some(Box::new(schemars::schema::Schema::Bool(false)));
        schemars::schema::Schema::Object(schema)
    }
}

/// The profile-only keys of [`SandboxProfileFields`].
pub const PROFILE_ONLY_KEYS: &[&str] = &[
    "description",
    "kind",
    "extends",
    "overrides",
    "network",
    "egress-allowlist",
    "host-view",
    "image",
    "vm-orchestrator",
    "vm-guest-os",
];

/// `[sandbox]` keys that are not accepted inside a profile.
pub const SECTION_ONLY_KEYS: &[&str] = &["profile", "sudo"];

/// The top-level keys of `T`'s JSON schema.
fn schema_keys<T: schemars::JsonSchema>() -> BTreeSet<String> {
    let schema = schemars::schema_for!(T);
    schema
        .schema
        .object
        .as_ref()
        .map(|object| object.properties.keys().cloned().collect())
        .unwrap_or_default()
}

/// The keys of the `[sandbox]` section, from [`SandboxConfig`]'s schema.
pub fn sandbox_section_keys() -> &'static BTreeSet<String> {
    static KEYS: OnceLock<BTreeSet<String>> = OnceLock::new();
    KEYS.get_or_init(schema_keys::<SandboxConfig>)
}

/// The keys of `[sandbox] limits`, from [`SandboxLimits`]'s schema.
pub fn sandbox_limits_keys() -> &'static BTreeSet<String> {
    static KEYS: OnceLock<BTreeSet<String>> = OnceLock::new();
    KEYS.get_or_init(schema_keys::<SandboxLimits>)
}

/// The keys a profile table accepts, from [`SandboxProfileBody`]'s schema.
pub fn profile_body_keys() -> &'static BTreeSet<String> {
    static KEYS: OnceLock<BTreeSet<String>> = OnceLock::new();
    KEYS.get_or_init(schema_keys::<SandboxProfileBody>)
}

// ---------------------------------------------------------------------------
// Input: the layered configuration
// ---------------------------------------------------------------------------

/// One configuration layer as the catalog sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigLayerView {
    /// The scope tag (`user`, `db-org`, …) and the tier of the loaded layer.
    pub scope: ScopeRef,
    /// Where the layer came from: a file path, or a database fragment.
    pub origin: Option<String>,
    /// The layer's document, after non-overridable pins were applied.
    pub document: Value,
}

/// The tag `config-core` gives the environment layer. Unknown `AH_SANDBOX_*`
/// variables are ignored there rather than refused (they are ambient process
/// state, not a misspelled key in a file).
pub const ENVIRONMENT_SCOPE_TAG: &str = "environment";

/// Something in a configuration that holds for every launch under it, whatever
/// the launch itself asks for (`Sandbox-Spec.md` § Crossing process
/// boundaries).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BindingSource {
    /// An administrator's layer: the system file, the account's managed file,
    /// or a database layer.
    Administrator {
        /// The scope tag.
        scope: String,
        /// The file path or database fragment, when known.
        origin: Option<String>,
        /// What the layer sets: a dotted key for each entry of a top-level
        /// table, and the key itself for anything else.
        keys: Vec<String>,
    },
    /// A source of configuration that is there and was not used, so what it
    /// holds is unknown.
    Unreadable {
        /// The scope tag.
        scope: String,
        /// The file path, or where the database layer comes from.
        origin: String,
    },
    /// A key a layer pinned (`enforced`).
    Pin {
        /// The dotted key.
        key: String,
    },
}

impl BindingSource {
    /// Whether this source counts where a spec resolved by another process is
    /// handed over. The one place that says so: an administrator's layer or a
    /// pin counts when it is about something the sandbox resolution reads, and
    /// an unreadable source always, since nobody knows what it is about.
    #[must_use]
    pub fn counts(&self) -> bool {
        match self {
            Self::Administrator { keys, .. } => keys.iter().any(|key| resolution_reads(key)),
            Self::Unreadable { .. } => true,
            Self::Pin { key } => resolution_reads(key),
        }
    }
}

/// Whether the sandbox resolution reads the dotted `key`: `[sandbox]` without
/// its `sudo` (`section_entries`) and the profiles in both spellings
/// ([`SandboxProfileCatalog::from_config`]), each as a whole or in part.
fn resolution_reads(key: &str) -> bool {
    let mut parts = key.split('.');
    match parts.next() {
        Some(SANDBOX_SECTION_KEY) => parts.next() != Some("sudo"),
        Some(PROFILES_KEY | LEGACY_PROFILES_KEY) => true,
        _ => false,
    }
}

impl fmt::Display for BindingSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Administrator {
                scope,
                origin: Some(origin),
                ..
            } => write!(
                f,
                "the administrator's {scope} configuration ({origin}) is in force"
            ),
            Self::Administrator {
                scope,
                origin: None,
                ..
            } => write!(f, "the administrator's {scope} configuration is in force"),
            Self::Unreadable { scope, origin } => {
                write!(f, "the {scope} configuration ({origin}) could not be used")
            }
            Self::Pin { key } => write!(f, "the configuration pins `{key}`"),
        }
    }
}

/// The configuration a resolution runs against: every layer, lowest precedence
/// first. Merged values and per-field provenance are derived from it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectiveConfig {
    layers: Vec<ConfigLayerView>,
    binding: Vec<BindingSource>,
}

impl EffectiveConfig {
    /// From layers ordered lowest precedence first.
    pub fn new(layers: Vec<ConfigLayerView>) -> Self {
        Self {
            layers,
            binding: Vec::new(),
        }
    }

    /// The same configuration, which binds its launches through `binding`.
    #[must_use]
    pub fn with_binding(mut self, binding: Vec<BindingSource>) -> Self {
        self.binding = binding;
        self
    }

    /// Add a source that the loader of the layers does not see itself.
    pub fn bind(&mut self, source: BindingSource) {
        self.binding.push(source);
    }

    /// What binds every launch under this configuration, as the loader found
    /// it. Empty for one built with [`Self::new`] alone.
    pub fn binding(&self) -> &[BindingSource] {
        &self.binding
    }

    /// The layers, lowest precedence first.
    pub fn layers(&self) -> &[ConfigLayerView] {
        &self.layers
    }
}

/// Where a setting came from.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum SettingOrigin {
    /// A built-in profile's definition.
    BuiltIn,
    /// A configuration layer.
    Layer {
        /// The scope tag.
        scope: String,
        /// The file path or database fragment, when known.
        origin: Option<String>,
    },
    /// A command-line flag.
    Flag {
        /// The flag, as spelled (`--allow-network`).
        flag: String,
    },
}

impl SettingOrigin {
    fn of_layer(layer: &ConfigLayerView) -> Self {
        Self::Layer {
            scope: layer.scope.tag.clone(),
            origin: layer.origin.clone(),
        }
    }
}

impl fmt::Display for SettingOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BuiltIn => f.write_str("built-in definition"),
            Self::Layer {
                scope,
                origin: Some(origin),
            } => write!(f, "{scope} layer ({origin})"),
            Self::Layer {
                scope,
                origin: None,
            } => write!(f, "{scope} layer"),
            Self::Flag { flag } => write!(f, "flag {flag}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Errors and warnings
// ---------------------------------------------------------------------------

/// What went wrong.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResolutionErrorKind {
    /// The selected profile does not resolve in this scope.
    UnknownProfile {
        /// The names that do resolve here.
        resolvable: Vec<String>,
    },
    /// A key the schema does not have.
    UnknownKey,
    /// A layer defined a built-in profile's name.
    ReservedProfileName,
    /// A layer defined one name in both the keyed and the legacy form.
    BothProfileForms,
    /// An `extends` chain loops.
    ExtendsCycle {
        /// The chain, ending at the repeated name.
        chain: Vec<String>,
    },
    /// An `extends` chain is longer than [`MAX_EXTENDS_DEPTH`].
    ExtendsTooDeep {
        /// The chain.
        chain: Vec<String>,
    },
    /// An `extends` names a profile that does not exist.
    UnknownParent {
        /// The chain, ending at the unknown name.
        chain: Vec<String>,
    },
    /// Two settings that cannot both be given (`allow-network` and `network`).
    ConflictingKeys,
    /// A value that does not parse or validate.
    InvalidValue {
        /// The validation rule, when the domain type named one.
        rule: Option<ValidationRule>,
    },
    /// An override that widens a `tighten-only` profile.
    WideningOverride,
    /// An override of a field no override may change.
    NotOverridable,
    /// The policy floor refused.
    PolicyFloor(FloorRefusal),
    /// An untrusted-tier layer selected a `disabled` profile, changed what a
    /// profile of a trusted layer is, or made a setting wider than it is without
    /// that layer (`Sandbox-Profile-Catalog.md` § Resolution).
    UntrustedWidening,
    /// A spec resolved by another process, where a pin, an administrator's
    /// configuration or a third-party grant is in force (`Sandbox-Spec.md`
    /// § Crossing process boundaries).
    HandedOverSpec,
}

impl ResolutionErrorKind {
    /// A stable, greppable identifier (`--print-sandbox-spec` and REST bodies
    /// report it).
    pub fn id(&self) -> &'static str {
        match self {
            Self::UnknownProfile { .. } => "sandbox_profile_unknown",
            Self::UnknownKey => "sandbox_key_unknown",
            Self::ReservedProfileName => "sandbox_profile_name_reserved",
            Self::BothProfileForms => "sandbox_profile_defined_twice",
            Self::ExtendsCycle { .. } => "sandbox_profile_extends_cycle",
            Self::ExtendsTooDeep { .. } => "sandbox_profile_extends_too_deep",
            Self::UnknownParent { .. } => "sandbox_profile_extends_unknown",
            Self::ConflictingKeys => "sandbox_keys_conflict",
            Self::InvalidValue { .. } => "sandbox_value_invalid",
            Self::WideningOverride => "sandbox_override_widens_profile",
            Self::NotOverridable => "sandbox_override_not_allowed",
            Self::PolicyFloor(refusal) => refusal.kind.id(),
            Self::UntrustedWidening => "sandbox_untrusted_layer_widens",
            Self::HandedOverSpec => "sandbox_spec_handover_refused",
        }
    }
}

/// One structured resolution error: the key, where it was set, the profile
/// involved, and why. Rendered by the CLI as exit code 2 and by REST as a
/// typed 4xx body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxResolutionError {
    /// What went wrong.
    pub kind: ResolutionErrorKind,
    /// The dotted configuration key (`sandbox-profiles.x.egress-allowlist`,
    /// `sandbox.debug`), when one is involved.
    pub key: Option<String>,
    /// Where the offending setting came from.
    pub origin: Option<SettingOrigin>,
    /// The profile involved.
    pub profile: Option<String>,
    /// Why, in words.
    pub message: String,
}

impl fmt::Display for SandboxResolutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.kind.id())?;
        if let Some(key) = &self.key {
            write!(f, "`{key}` ")?;
        }
        if let Some(origin) = &self.origin {
            write!(f, "(set by the {origin}) ")?;
        }
        if let Some(profile) = &self.profile {
            write!(f, "[profile {profile}] ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for SandboxResolutionError {}

/// Every error of one resolution. Never empty.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxResolutionErrors {
    /// The errors.
    pub errors: Vec<SandboxResolutionError>,
}

impl SandboxResolutionErrors {
    fn one(error: SandboxResolutionError) -> Self {
        Self {
            errors: vec![error],
        }
    }
}

impl fmt::Display for SandboxResolutionErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for SandboxResolutionErrors {}

/// A non-fatal finding, such as a deprecated form.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogWarning {
    /// The layer it concerns.
    pub origin: SettingOrigin,
    /// What to change.
    pub message: String,
}

impl fmt::Display for CatalogWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.origin, self.message)
    }
}

// ---------------------------------------------------------------------------
// Typed settings
// ---------------------------------------------------------------------------

/// One parsed profile or override field.
#[derive(Clone, Debug, PartialEq)]
enum Setting {
    Description(String),
    Kind(SandboxKind),
    Extends(ProfileName),
    Overrides(OverridesPolicy),
    Network(NetworkMode),
    AllowNetwork(bool),
    Egress(EgressAllowlist),
    HostView(HostView),
    Image(ImageRef),
    VmOrchestrator(VmOrchestrator),
    VmGuestOs(GuestOs),
    Mode(FsAccessMode),
    Paths(Vec<HostPath>),
    Flag(bool),
    TmpfsSize(ByteSize),
    MmapPolicy(MmapExecPolicy),
    PidsMax(u32),
    Size(ByteSize),
    Cpu(CpuQuota),
    Io(Vec<IoThrottle>),
    Confinement(ConfinementProfile),
}

/// A parse failure of one field: the reason and, when the domain type named
/// one, its validation rule.
struct FieldError {
    rule: Option<ValidationRule>,
    message: String,
}

impl From<SandboxValueError> for FieldError {
    fn from(e: SandboxValueError) -> Self {
        Self {
            rule: Some(e.rule),
            message: e.message,
        }
    }
}

fn field_error(message: impl Into<String>) -> FieldError {
    FieldError {
        rule: None,
        message: message.into(),
    }
}

/// A boolean, or (from the environment and flag layers, which carry strings)
/// `"true"` / `"false"`.
fn as_bool(value: &Value) -> Result<bool, FieldError> {
    match value {
        Value::Bool(b) => Ok(*b),
        Value::String(s) if s == "true" => Ok(true),
        Value::String(s) if s == "false" => Ok(false),
        _ => Err(field_error("expected true or false")),
    }
}

fn as_text(value: &Value) -> Result<&str, FieldError> {
    value.as_str().ok_or_else(|| field_error("expected a string"))
}

fn as_u64(value: &Value) -> Result<u64, FieldError> {
    match value {
        Value::Number(n) => {
            n.as_u64().ok_or_else(|| field_error("expected a non-negative integer"))
        }
        Value::String(s) => s.parse().map_err(|_| field_error("expected a non-negative integer")),
        _ => Err(field_error("expected a non-negative integer")),
    }
}

/// A list of strings, or a single string split on `separator` (the
/// environment's spelling, e.g. `AH_SANDBOX_RW_PATHS=a:b`).
fn as_list(value: &Value, separator: char) -> Result<Vec<String>, FieldError> {
    match value {
        Value::Array(items) => items.iter().map(|item| as_text(item).map(str::to_string)).collect(),
        Value::String(s) if s.is_empty() => Ok(Vec::new()),
        Value::String(s) => Ok(s.split(separator).map(str::to_string).collect()),
        _ => Err(field_error("expected a list of strings")),
    }
}

fn paths(value: &Value) -> Result<Vec<HostPath>, FieldError> {
    as_list(value, ':')?
        .iter()
        .map(|p| HostPath::parse(p).map_err(FieldError::from))
        .collect()
}

fn size(value: &Value) -> Result<ByteSize, FieldError> {
    match value {
        Value::Number(_) => Ok(ByteSize::from_bytes(as_u64(value)?)?),
        _ => Ok(ByteSize::parse(as_text(value)?)?),
    }
}

/// Parse one field. `key` is the dotted key inside a profile or `[sandbox]`
/// (`network`, `limits.memory-max`).
fn parse_setting(key: &str, value: &Value) -> Result<Setting, FieldError> {
    Ok(match key {
        "description" => Setting::Description(as_text(value)?.to_string()),
        "kind" => Setting::Kind(SandboxKind::parse(as_text(value)?)?),
        "extends" => Setting::Extends(ProfileName::parse(as_text(value)?)?),
        "overrides" => Setting::Overrides(match as_text(value)? {
            "any" => OverridesPolicy::Any,
            "tighten-only" => OverridesPolicy::TightenOnly,
            other => {
                return Err(field_error(format!(
                    "{other:?} is not one of any, tighten-only"
                )));
            }
        }),
        "network" => Setting::Network(NetworkMode::parse(as_text(value)?)?),
        "allow-network" => Setting::AllowNetwork(as_bool(value)?),
        "egress-allowlist" => {
            let entries = as_list(value, ',')?;
            match EgressAllowlist::parse_entries(&entries) {
                Ok(list) => Setting::Egress(list),
                Err(errors) => {
                    let (index, first) = errors.into_iter().next().expect("non-empty");
                    return Err(FieldError {
                        rule: Some(first.rule),
                        message: format!("entry {index}: {}", first.message),
                    });
                }
            }
        }
        "host-view" => Setting::HostView(HostView::parse(as_text(value)?)?),
        "image" => Setting::Image(ImageRef::parse(as_text(value)?)?),
        "vm-orchestrator" => Setting::VmOrchestrator(VmOrchestrator::parse(as_text(value)?)?),
        "vm-guest-os" => Setting::VmGuestOs(GuestOs::parse(as_text(value)?)?),
        "mode" => Setting::Mode(FsAccessMode::parse(as_text(value)?)?),
        "rw-paths" | "overlay-paths" | "blacklist-paths" | "mmap-exec-allowlist" => {
            Setting::Paths(paths(value)?)
        }
        "debug" | "containers" | "vm" | "allow-kvm" | "allow-escape" => {
            Setting::Flag(as_bool(value)?)
        }
        "tmpfs-size" => Setting::TmpfsSize(size(value)?),
        "mmap-exec-policy" => Setting::MmapPolicy(MmapExecPolicy::parse(as_text(value)?)?),
        "limits.pids-max" => Setting::PidsMax(
            u32::try_from(as_u64(value)?).map_err(|_| field_error("pids-max is out of range"))?,
        ),
        "limits.memory-max" | "limits.memory-high" => Setting::Size(size(value)?),
        "limits.cpu-max" => Setting::Cpu(CpuQuota::parse(as_text(value)?)?),
        "limits.io-max" => Setting::Io(IoThrottle::parse_list(as_text(value)?)?),
        "confinement" => {
            // Built-in definitions only; a configured `confinement` key is an
            // unknown key and never reaches here.
            let map = value.as_object().ok_or_else(|| field_error("expected an object"))?;
            let version = map.get("version").and_then(Value::as_str).unwrap_or_default();
            Setting::Confinement(ConfinementProfile::ThirdPartyNativeMinimal {
                version: ProfileVersion::parse(version)?,
            })
        }
        other => return Err(field_error(format!("{other} is not a sandbox setting"))),
    })
}

/// The flat field keys of a profile table or `[sandbox]` section (`limits.*`
/// expanded), each with its value. Records unknown keys in `unknown`.
fn flatten_fields(
    table: &Map<String, Value>,
    allowed: &BTreeSet<String>,
    unknown: &mut Vec<String>,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (key, value) in table {
        if !allowed.contains(key) {
            unknown.push(key.clone());
            continue;
        }
        if key == "limits" {
            match value.as_object() {
                Some(limits) => {
                    for (limit, v) in limits {
                        if sandbox_limits_keys().contains(limit) {
                            out.push((format!("limits.{limit}"), v.clone()));
                        } else {
                            unknown.push(format!("limits.{limit}"));
                        }
                    }
                }
                None => out.push(("limits".to_string(), value.clone())),
            }
        } else {
            out.push((key.clone(), value.clone()));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The effective, fully defaulted settings of a profile
// ---------------------------------------------------------------------------

/// A profile's merged, inherited, defaulted settings, with the origin of each
/// field that some definition set.
#[derive(Clone, Debug, PartialEq)]
struct Settings {
    kind: SandboxKind,
    overrides: OverridesPolicy,
    image: Option<ImageRef>,
    vm_orchestrator: Option<VmOrchestrator>,
    vm_guest_os: Option<GuestOs>,
    network: NetworkMode,
    egress: EgressAllowlist,
    host_view: HostView,
    mode: FsAccessMode,
    rw_paths: Vec<HostPath>,
    overlay_paths: Vec<HostPath>,
    blacklist_paths: Vec<HostPath>,
    /// `None`: not set by any definition; resolved against the host when the
    /// spec is built ([`crate::sandbox_defaults`]).
    tmpfs_size: Option<ByteSize>,
    debug: bool,
    containers: bool,
    vm: bool,
    allow_kvm: bool,
    allow_escape: bool,
    mmap_policy: MmapExecPolicy,
    mmap_allowlist: Vec<HostPath>,
    pids_max: Option<u32>,
    memory_max: Option<ByteSize>,
    memory_high: Option<ByteSize>,
    cpu_max: Option<CpuQuota>,
    io_max: Vec<IoThrottle>,
    confinement: Option<ConfinementProfile>,
    /// Field key → where it was set. Unset fields hold their default.
    origins: BTreeMap<String, SettingOrigin>,
}

impl Settings {
    /// The documented defaults (`Sandbox-Profile-Catalog.md` § Configuration
    /// representation, and the `[sandbox]` defaults of
    /// [`SandboxConfig`]'s `effective_*` accessors and [`SandboxLimits::default`]).
    /// The resource keys (`tmpfs-size`, `limits.*`) are unset here: their
    /// defaults are host-relative, so they are resolved when the spec is built
    /// and a profile's revision stays the same on every host.
    fn defaults() -> Self {
        let section = SandboxConfig::default();
        let limits = SandboxLimits::default();
        Self {
            kind: SandboxKind::Local,
            overrides: OverridesPolicy::TightenOnly,
            image: None,
            vm_orchestrator: None,
            vm_guest_os: None,
            network: if section.effective_allow_network() {
                NetworkMode::Host
            } else {
                NetworkMode::None
            },
            egress: EgressAllowlist::default(),
            host_view: HostView::Full,
            mode: match section.effective_mode() {
                crate::sandbox::SandboxMode::Dynamic => FsAccessMode::Dynamic,
                crate::sandbox::SandboxMode::Static => FsAccessMode::Static,
            },
            rw_paths: Vec::new(),
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            tmpfs_size: None,
            debug: section.effective_debug(),
            containers: section.effective_containers(),
            vm: section.effective_vm(),
            allow_kvm: section.effective_allow_kvm(),
            allow_escape: section.effective_allow_escape(),
            mmap_policy: match section.effective_mmap_exec_policy() {
                crate::sandbox::MmapExecPolicy::Allow => MmapExecPolicy::Allow,
                crate::sandbox::MmapExecPolicy::DenyWithAllowlist => {
                    MmapExecPolicy::DenyWithAllowlist
                }
                crate::sandbox::MmapExecPolicy::Deny => MmapExecPolicy::Deny,
            },
            mmap_allowlist: Vec::new(),
            pids_max: limits.pids_max,
            memory_max: None,
            memory_high: None,
            cpu_max: limits
                .cpu_max
                .as_deref()
                .map(|c| CpuQuota::parse(c).expect("the default cpu-max parses")),
            io_max: Vec::new(),
            confinement: None,
            origins: BTreeMap::new(),
        }
    }

    /// Apply one parsed field.
    fn apply(&mut self, key: &str, setting: Setting, origin: SettingOrigin) {
        match (key, setting) {
            (_, Setting::Description(_)) | (_, Setting::Extends(_)) => {}
            (_, Setting::Kind(kind)) => self.kind = kind,
            (_, Setting::Overrides(policy)) => self.overrides = policy,
            (_, Setting::Network(mode)) => self.network = mode,
            (_, Setting::AllowNetwork(allow)) => {
                self.network = if allow {
                    NetworkMode::Host
                } else {
                    NetworkMode::None
                };
                self.origins.insert("network".into(), origin.clone());
            }
            (_, Setting::Egress(list)) => self.egress = list,
            (_, Setting::HostView(view)) => self.host_view = view,
            (_, Setting::Image(image)) => self.image = Some(image),
            (_, Setting::VmOrchestrator(o)) => self.vm_orchestrator = Some(o),
            (_, Setting::VmGuestOs(g)) => self.vm_guest_os = Some(g),
            (_, Setting::Mode(mode)) => self.mode = mode,
            ("rw-paths", Setting::Paths(p)) => self.rw_paths = p,
            ("overlay-paths", Setting::Paths(p)) => self.overlay_paths = p,
            ("blacklist-paths", Setting::Paths(p)) => self.blacklist_paths = p,
            ("mmap-exec-allowlist", Setting::Paths(p)) => self.mmap_allowlist = p,
            ("debug", Setting::Flag(b)) => self.debug = b,
            ("containers", Setting::Flag(b)) => self.containers = b,
            ("vm", Setting::Flag(b)) => self.vm = b,
            ("allow-kvm", Setting::Flag(b)) => self.allow_kvm = b,
            ("allow-escape", Setting::Flag(b)) => self.allow_escape = b,
            (_, Setting::TmpfsSize(s)) => self.tmpfs_size = Some(s),
            (_, Setting::MmapPolicy(p)) => self.mmap_policy = p,
            (_, Setting::PidsMax(n)) => self.pids_max = Some(n),
            ("limits.memory-max", Setting::Size(s)) => self.memory_max = Some(s),
            ("limits.memory-high", Setting::Size(s)) => self.memory_high = Some(s),
            (_, Setting::Cpu(c)) => self.cpu_max = Some(c),
            (_, Setting::Io(io)) => self.io_max = io,
            (_, Setting::Confinement(c)) => self.confinement = Some(c),
            (other, setting) => unreachable!("{other} cannot hold {setting:?}"),
        }
        if key != "allow-network" {
            self.origins.insert(key.to_string(), origin);
        }
    }

    fn network_policy(&self) -> NetworkPolicy {
        match self.network {
            NetworkMode::None => NetworkPolicy::None,
            NetworkMode::Allowlist => NetworkPolicy::Allowlist(self.egress.clone()),
            NetworkMode::Brokered => NetworkPolicy::Brokered,
            NetworkMode::Host => NetworkPolicy::Host,
        }
    }

    /// The normalized JSON form: every field, defaulted, in configuration
    /// spelling. `description` and `extends` are not part of a revision: the
    /// first does not change the sandbox, and the second is resolved away.
    fn normalized_json(&self) -> Value {
        let paths = |list: &[HostPath]| -> Value {
            Value::Array(list.iter().map(|p| json!(p.as_str())).collect())
        };
        let mut doc = Map::new();
        doc.insert("kind".into(), json!(self.kind.as_str()));
        doc.insert("overrides".into(), json!(self.overrides.as_str()));
        if let Some(image) = &self.image {
            doc.insert("image".into(), json!(image.as_str()));
        }
        if let Some(o) = self.vm_orchestrator {
            doc.insert("vm-orchestrator".into(), json!(o.as_str()));
        }
        if let Some(g) = self.vm_guest_os {
            doc.insert("vm-guest-os".into(), json!(g.as_str()));
        }
        doc.insert("network".into(), json!(self.network.as_str()));
        doc.insert("egress-allowlist".into(), json!(self.egress.entries()));
        doc.insert("host-view".into(), json!(self.host_view.as_str()));
        doc.insert("mode".into(), json!(self.mode.as_str()));
        doc.insert("rw-paths".into(), paths(&self.rw_paths));
        doc.insert("overlay-paths".into(), paths(&self.overlay_paths));
        doc.insert("blacklist-paths".into(), paths(&self.blacklist_paths));
        if let Some(size) = self.tmpfs_size {
            doc.insert("tmpfs-size".into(), json!(size.bytes()));
        }
        doc.insert("debug".into(), json!(self.debug));
        doc.insert("containers".into(), json!(self.containers));
        doc.insert("vm".into(), json!(self.vm));
        doc.insert("allow-kvm".into(), json!(self.allow_kvm));
        doc.insert("allow-escape".into(), json!(self.allow_escape));
        doc.insert("mmap-exec-policy".into(), json!(self.mmap_policy.as_str()));
        doc.insert("mmap-exec-allowlist".into(), paths(&self.mmap_allowlist));
        let mut limits = Map::new();
        if let Some(n) = self.pids_max {
            limits.insert("pids-max".into(), json!(n));
        }
        if let Some(s) = self.memory_max {
            limits.insert("memory-max".into(), json!(s.bytes()));
        }
        if let Some(s) = self.memory_high {
            limits.insert("memory-high".into(), json!(s.bytes()));
        }
        if let Some(c) = self.cpu_max {
            limits.insert(
                "cpu-max".into(),
                json!({ "quota-us": c.quota_us(), "period-us": c.period_us() }),
            );
        }
        limits.insert(
            "io-max".into(),
            Value::Array(
                self.io_max
                    .iter()
                    .map(|t| {
                        json!({
                            "device": format!("{}:{}", t.major, t.minor),
                            "rbps": t.rbps, "wbps": t.wbps, "riops": t.riops, "wiops": t.wiops,
                        })
                    })
                    .collect(),
            ),
        );
        doc.insert("limits".into(), Value::Object(limits));
        if let Some(ConfinementProfile::ThirdPartyNativeMinimal { version }) = &self.confinement {
            doc.insert(
                "confinement".into(),
                json!({ "name": THIRD_PARTY_SANDBOX_PROFILE, "version": version.as_str() }),
            );
        }
        Value::Object(doc)
    }
}

// ---------------------------------------------------------------------------
// Built-in profiles
// ---------------------------------------------------------------------------

/// The built-in profile names, which no layer may define.
pub const BUILTIN_PROFILES: &[&str] = &[
    "disabled",
    "local",
    "devcontainer",
    "vm",
    "default-tight",
    THIRD_PARTY_SANDBOX_PROFILE,
];

/// The default profile when nothing selects one.
pub const DEFAULT_PROFILE: &str = "local";

/// The default profile of the remote-session commands (`ah ssh`, `ah winrm`)
/// when nothing selects one: a remote session runs in place with no sandbox
/// by default (`specs/SSH-Remote-Sessions.md` §1.3; `specs/CLI/sandbox.md`
/// § Sandbox Profile Selection and Shared Flags).
pub const REMOTE_SESSION_DEFAULT_PROFILE: &str = "disabled";

/// A built-in's definition, as profile fields
/// (`Sandbox-Profile-Catalog.md` § Built-in profiles).
fn builtin_definition(name: &str) -> Option<Value> {
    Some(match name {
        "disabled" => json!({ "kind": "disabled", "overrides": "any" }),
        "local" => json!({ "kind": "local", "overrides": "any" }),
        "devcontainer" => json!({ "kind": "devcontainer", "overrides": "any" }),
        "vm" => json!({ "kind": "vm", "overrides": "any" }),
        "default-tight" => json!({
            "kind": "local",
            "network": "none",
            "host-view": "system",
            "mode": "static",
            "allow-escape": false,
            "overrides": "tighten-only",
        }),
        // The minimum profile of `Sandbox-Profiles.md` § Named, versioned
        // confinement profiles: no host home (host view `none`), brokered egress
        // only, no ptrace, no nested containers or VMs, no escape hatch. Its
        // overrides are pinned by the policy floor; here they may only tighten.
        THIRD_PARTY_SANDBOX_PROFILE => json!({
            "kind": "local",
            "confinement": { "version": THIRD_PARTY_PROFILE_VERSION },
            "network": "brokered",
            "host-view": "none",
            "mode": "static",
            "debug": false,
            "containers": false,
            "vm": false,
            "allow-kvm": false,
            "allow-escape": false,
            "overrides": "tighten-only",
        }),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// The catalog
// ---------------------------------------------------------------------------

/// A profile as merged across layers, before `extends`.
#[derive(Clone, Debug, Default)]
struct MergedProfile {
    /// Field key → (value, origin, tier). Later layers replace earlier ones.
    fields: BTreeMap<String, (Value, SettingOrigin, ConfigScopeTier)>,
    /// The same, from layers that are not of the untrusted tier only: what the
    /// profile would be without any untrusted contribution.
    trusted_fields: BTreeMap<String, (Value, SettingOrigin, ConfigScopeTier)>,
    /// Whether a layer that is not of the untrusted tier defines it, be it as an
    /// empty table.
    trusted: bool,
    /// Where the definition was written (one entry per layer).
    defined_in: Vec<SettingOrigin>,
}

/// A profile's merged, inherited, validated definition and its revision.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedProfile {
    /// The profile's name.
    pub name: ProfileName,
    /// The `description`, if any.
    pub description: Option<String>,
    /// RFC 8785 canonical JSON of the definition.
    pub canonical_json: String,
    /// SHA-256 of [`Self::canonical_json`].
    pub revision: Digest,
    /// Field key → where its value was set (absent: the default applies).
    pub provenance: BTreeMap<String, SettingOrigin>,
    /// The scope tier of the layer that set each field (built-ins: configured).
    tiers: BTreeMap<String, ConfigScopeTier>,
    settings: Settings,
    /// The same definition merged without any untrusted-tier contribution: the
    /// reference the untrusted-widening checks compare against.
    trusted: Settings,
    /// Whether it is a built-in or defined by a layer that is not of the
    /// untrusted tier.
    trusted_defined: bool,
    /// Where an untrusted-tier layer chose a parent in its `extends` chain, if one
    /// did.
    untrusted_parent: Option<SettingOrigin>,
    /// The profiles of the `extends` chain that a trusted layer defines and whose
    /// parent an untrusted-tier layer changed, with the layer that did.
    changed_parents: Vec<(String, SettingOrigin)>,
    /// What the profiles of the chain that only untrusted layers define inherit from
    /// trusted ones ([`SandboxProfileCatalog::passed_on_settings`]).
    inherited: Vec<Settings>,
}

impl NormalizedProfile {
    /// The normalized definition as a JSON value (what
    /// [`Self::canonical_json`] renders).
    pub fn normalized_value(&self) -> Value {
        self.settings.normalized_json()
    }

    /// The sandbox kind.
    pub fn kind(&self) -> SandboxKind {
        self.settings.kind
    }

    /// The override policy.
    pub fn overrides(&self) -> OverridesPolicy {
        self.settings.overrides
    }
}

/// The set of profiles visible in one scope: the built-ins plus every profile
/// the layers of one [`EffectiveConfig`] define, merged field by field.
#[derive(Clone, Debug)]
pub struct SandboxProfileCatalog {
    merged: BTreeMap<String, MergedProfile>,
    /// Errors that make one profile unusable, by profile name.
    profile_errors: BTreeMap<String, Vec<SandboxResolutionError>>,
    warnings: Vec<CatalogWarning>,
}

impl SandboxProfileCatalog {
    /// Build the catalog for the scope `config` describes.
    pub fn from_config(config: &EffectiveConfig) -> Self {
        let mut catalog = Self {
            merged: BTreeMap::new(),
            profile_errors: BTreeMap::new(),
            warnings: Vec::new(),
        };
        for layer in config.layers() {
            catalog.merge_layer(layer);
        }
        catalog
    }

    fn error(&mut self, profile: &str, error: SandboxResolutionError) {
        self.profile_errors.entry(profile.to_string()).or_default().push(error);
    }

    fn merge_layer(&mut self, layer: &ConfigLayerView) {
        let origin = SettingOrigin::of_layer(layer);
        let mut keyed_names: BTreeSet<String> = BTreeSet::new();
        let mut tables: Vec<(String, Map<String, Value>, String)> = Vec::new();

        match layer.document.get(PROFILES_KEY) {
            None | Some(Value::Null) => {}
            Some(Value::Object(profiles)) => {
                for (name, body) in profiles {
                    let key = format!("{PROFILES_KEY}.{name}");
                    match body.as_object() {
                        Some(body) => {
                            keyed_names.insert(name.clone());
                            tables.push((name.clone(), body.clone(), key));
                        }
                        None => self.error(
                            name,
                            SandboxResolutionError {
                                kind: ResolutionErrorKind::InvalidValue { rule: None },
                                key: Some(key),
                                origin: Some(origin.clone()),
                                profile: Some(name.clone()),
                                message: "a profile must be a table".into(),
                            },
                        ),
                    }
                }
            }
            Some(_) => self.error(
                "",
                SandboxResolutionError {
                    kind: ResolutionErrorKind::InvalidValue { rule: None },
                    key: Some(PROFILES_KEY.into()),
                    origin: Some(origin.clone()),
                    profile: None,
                    message: "sandbox-profiles must be a table of profiles".into(),
                },
            ),
        }

        // The legacy list, read as the keyed form.
        if let Some(legacy) = layer.document.get(LEGACY_PROFILES_KEY).and_then(Value::as_array) {
            if !legacy.is_empty() {
                self.warnings.push(CatalogWarning {
                    origin: origin.clone(),
                    message: format!(
                        "[[{LEGACY_PROFILES_KEY}]] is deprecated; write [{PROFILES_KEY}.<name>] \
                         kind = \"<type>\" instead"
                    ),
                });
            }
            for (index, entry) in legacy.iter().enumerate() {
                let key = format!("{LEGACY_PROFILES_KEY}[{index}]");
                let name = entry.get("name").and_then(Value::as_str);
                let Some(name) = name else {
                    self.error(
                        "",
                        SandboxResolutionError {
                            kind: ResolutionErrorKind::InvalidValue { rule: None },
                            key: Some(format!("{key}.name")),
                            origin: Some(origin.clone()),
                            profile: None,
                            message: "a legacy sandbox profile needs a name".into(),
                        },
                    );
                    continue;
                };
                if keyed_names.contains(name) {
                    self.error(
                        name,
                        SandboxResolutionError {
                            kind: ResolutionErrorKind::BothProfileForms,
                            key: Some(format!("{PROFILES_KEY}.{name}")),
                            origin: Some(origin.clone()),
                            profile: Some(name.to_string()),
                            message: format!(
                                "this layer defines {name:?} both as [{PROFILES_KEY}.{name}] and \
                                 in [[{LEGACY_PROFILES_KEY}]]; keep only the keyed form"
                            ),
                        },
                    );
                    continue;
                }
                let mut body = Map::new();
                if let Some(kind) = entry.get("type").and_then(Value::as_str) {
                    // `container` was the legacy spelling of the dev container kind.
                    let kind = if kind == "container" {
                        "devcontainer"
                    } else {
                        kind
                    };
                    body.insert("kind".into(), json!(kind));
                }
                keyed_names.insert(name.to_string());
                tables.push((name.to_string(), body, key));
            }
        }

        for (name, body, key) in tables {
            if BUILTIN_PROFILES.contains(&name.as_str()) {
                self.error(
                    &name,
                    SandboxResolutionError {
                        kind: ResolutionErrorKind::ReservedProfileName,
                        key: Some(key),
                        origin: Some(origin.clone()),
                        profile: Some(name.clone()),
                        message: format!(
                            "{name:?} is a built-in profile and cannot be defined; define a new \
                             name with extends = {name:?} instead"
                        ),
                    },
                );
                continue;
            }
            if let Err(e) = ProfileName::parse(&name) {
                self.error(
                    &name,
                    SandboxResolutionError {
                        kind: ResolutionErrorKind::InvalidValue { rule: Some(e.rule) },
                        key: Some(key),
                        origin: Some(origin.clone()),
                        profile: Some(name.clone()),
                        message: e.message,
                    },
                );
                continue;
            }
            let mut unknown = Vec::new();
            let fields = flatten_fields(&body, profile_body_keys(), &mut unknown);
            for bad in unknown {
                let message = if SECTION_ONLY_KEYS.contains(&bad.as_str()) {
                    format!("{bad} is a [sandbox] setting and is not accepted in a profile")
                } else {
                    format!("unknown key {bad}")
                };
                self.error(
                    &name,
                    SandboxResolutionError {
                        kind: ResolutionErrorKind::UnknownKey,
                        key: Some(format!("{key}.{bad}")),
                        origin: Some(origin.clone()),
                        profile: Some(name.clone()),
                        message,
                    },
                );
            }
            let merged = self.merged.entry(name.clone()).or_default();
            merged.defined_in.push(origin.clone());
            merged.trusted |= layer.scope.tier != ConfigScopeTier::Untrusted;
            for (field, value) in fields {
                let entry = (value, origin.clone(), layer.scope.tier);
                if layer.scope.tier != ConfigScopeTier::Untrusted {
                    merged.trusted_fields.insert(field.clone(), entry.clone());
                }
                merged.fields.insert(field, entry);
            }
        }
    }

    /// Non-fatal findings (deprecated forms), one per layer.
    pub fn warnings(&self) -> &[CatalogWarning] {
        &self.warnings
    }

    /// Every error recorded while merging, by profile name (the empty name for
    /// errors that belong to no single profile).
    pub fn errors(&self) -> &BTreeMap<String, Vec<SandboxResolutionError>> {
        &self.profile_errors
    }

    /// The names that resolve in this scope: the built-ins and every configured
    /// profile, sorted.
    pub fn names(&self) -> Vec<String> {
        let mut names: BTreeSet<String> = BUILTIN_PROFILES.iter().map(|s| s.to_string()).collect();
        names.extend(self.merged.keys().cloned());
        names.into_iter().collect()
    }

    fn defined(&self, name: &str) -> bool {
        BUILTIN_PROFILES.contains(&name) || self.merged.contains_key(name)
    }

    /// Whether `name` is a built-in or defined by a layer that is not of the
    /// untrusted tier.
    fn defined_by_trusted_layer(&self, name: &str) -> bool {
        BUILTIN_PROFILES.contains(&name) || self.merged.get(name).is_some_and(|m| m.trusted)
    }

    /// The fields of `name` as one definition (built-in or merged), each with
    /// its origin and tier.
    fn own_fields(&self, name: &str) -> BTreeMap<String, (Value, SettingOrigin, ConfigScopeTier)> {
        if let Some(Value::Object(map)) = builtin_definition(name) {
            return map
                .into_iter()
                .map(|(k, v)| (k, (v, SettingOrigin::BuiltIn, ConfigScopeTier::Configured)))
                .collect();
        }
        self.merged.get(name).map(|m| m.fields.clone()).unwrap_or_default()
    }

    /// [`Self::own_fields`] without untrusted-tier contributions.
    fn own_trusted_fields(
        &self,
        name: &str,
    ) -> BTreeMap<String, (Value, SettingOrigin, ConfigScopeTier)> {
        if builtin_definition(name).is_some() {
            return self.own_fields(name);
        }
        self.merged.get(name).map(|m| m.trusted_fields.clone()).unwrap_or_default()
    }

    /// The settings of `name` merged without any untrusted-tier contribution
    /// (`Sandbox-Profile-Catalog.md` § Resolution, untrusted layers): the
    /// trusted layers' own `extends` chain, root first. Best effort by
    /// construction — values that do not parse, and chain faults, were already
    /// reported for the full definition, and a missing trusted definition is
    /// the defaults, which is what an untrusted layer is then compared with.
    fn trusted_settings(&self, name: &str) -> Settings {
        let mut chain = vec![name.to_string()];
        while chain.len() <= MAX_EXTENDS_DEPTH {
            let current = chain.last().expect("non-empty").clone();
            let parent = self
                .own_trusted_fields(&current)
                .get("extends")
                .and_then(|(v, _, _)| v.as_str().map(str::to_string));
            match parent {
                Some(parent) if self.defined(&parent) && !chain.contains(&parent) => {
                    chain.push(parent)
                }
                _ => break,
            }
        }
        let mut settings = Settings::defaults();
        for profile in chain.iter().rev() {
            self.apply_trusted_fields(profile, &mut settings);
        }
        if name != THIRD_PARTY_SANDBOX_PROFILE {
            settings.confinement = None;
        }
        settings
    }

    /// What trusted layers write in `profile` itself, over `settings`.
    fn apply_trusted_fields(&self, profile: &str, settings: &mut Settings) {
        for (field, (value, origin, _)) in self.own_trusted_fields(profile) {
            if field == "extends" {
                continue;
            }
            if let Ok(setting) = parse_setting(&field, &value) {
                settings.apply(&field, setting, origin);
            }
        }
    }

    /// The trusted settings that each profile of `chain` which only untrusted layers
    /// define passes on: those of the nearest profile below it that a trusted layer
    /// or `ah` defines, with what trusted layers write in the profiles above it.
    fn passed_on_settings(&self, chain: &[String]) -> Vec<Settings> {
        (0..chain.len())
            .filter(|index| !self.defined_by_trusted_layer(&chain[*index]))
            .filter_map(|index| {
                let below = chain[index + 1..]
                    .iter()
                    .find(|profile| self.defined_by_trusted_layer(profile))?;
                let mut settings = self.trusted_settings(below);
                for profile in chain[..index].iter().rev() {
                    self.apply_trusted_fields(profile, &mut settings);
                }
                Some(settings)
            })
            .collect()
    }

    /// What trusted layers write in the profiles of `chain`, root ancestor first,
    /// whoever wrote the links between them.
    fn trusted_in_chain(&self, chain: &[String]) -> Settings {
        let mut settings = Settings::defaults();
        for profile in chain.iter().rev() {
            self.apply_trusted_fields(profile, &mut settings);
        }
        settings
    }

    /// `normalize(name, scope)`: the merged, inherited, validated definition of
    /// `name` in this catalog's scope, as canonical JSON plus its digest.
    pub fn normalize(&self, name: &str) -> Result<NormalizedProfile, SandboxResolutionErrors> {
        if !self.defined(name) {
            return Err(SandboxResolutionErrors::one(SandboxResolutionError {
                kind: ResolutionErrorKind::UnknownProfile {
                    resolvable: self.names(),
                },
                key: None,
                origin: None,
                profile: Some(name.to_string()),
                message: format!(
                    "no sandbox profile {name:?} in this scope; profiles that resolve here: {}",
                    self.names().join(", ")
                ),
            }));
        }

        // Errors that belong to no single profile (a malformed table, a
        // nameless legacy entry) make every resolution in this scope fail:
        // nothing in the configuration is silently skipped.
        let mut errors: Vec<SandboxResolutionError> =
            self.profile_errors.get("").cloned().unwrap_or_default();
        // Inherit: walk the chain, child first.
        let mut chain = vec![name.to_string()];
        loop {
            let current = chain.last().expect("non-empty").clone();
            if let Some(found) = self.profile_errors.get(&current) {
                errors.extend(found.iter().cloned());
            }
            let parent = self
                .own_fields(&current)
                .get("extends")
                .and_then(|(v, origin, _)| v.as_str().map(|p| (p.to_string(), origin.clone())));
            let Some((parent, origin)) = parent else {
                break;
            };
            let key = Some(format!("{PROFILES_KEY}.{current}.extends"));
            if chain.contains(&parent) {
                chain.push(parent);
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::ExtendsCycle {
                        chain: chain.clone(),
                    },
                    key,
                    origin: Some(origin),
                    profile: Some(name.to_string()),
                    message: format!("extends forms a cycle: {}", chain.join(" -> ")),
                });
                return Err(SandboxResolutionErrors { errors });
            }
            if !self.defined(&parent) {
                chain.push(parent);
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::UnknownParent {
                        chain: chain.clone(),
                    },
                    key,
                    origin: Some(origin),
                    profile: Some(name.to_string()),
                    message: format!(
                        "extends names a profile that does not exist: {}",
                        chain.join(" -> ")
                    ),
                });
                return Err(SandboxResolutionErrors { errors });
            }
            chain.push(parent);
            if chain.len() - 1 > MAX_EXTENDS_DEPTH {
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::ExtendsTooDeep {
                        chain: chain.clone(),
                    },
                    key,
                    origin: Some(origin),
                    profile: Some(name.to_string()),
                    message: format!(
                        "extends is more than {MAX_EXTENDS_DEPTH} deep: {}",
                        chain.join(" -> ")
                    ),
                });
                return Err(SandboxResolutionErrors { errors });
            }
        }
        if !errors.is_empty() {
            return Err(SandboxResolutionErrors { errors });
        }

        // Merge the chain, root ancestor first, so the child's fields win.
        let mut settings = Settings::defaults();
        let mut tiers: BTreeMap<String, ConfigScopeTier> = BTreeMap::new();
        let mut description = None;
        // A profile reached through an `extends` link that an untrusted-tier
        // layer wrote contributes nothing to the trusted definition: the
        // untrusted layer chose that parent.
        let mut reached_by_trusted_links = Vec::with_capacity(chain.len());
        let mut links_trusted = true;
        let mut untrusted_parent = None;
        let mut changed_parents = Vec::new();
        for profile in &chain {
            reached_by_trusted_links.push(links_trusted);
            if let Some((parent, origin, ConfigScopeTier::Untrusted)) =
                self.own_fields(profile).get("extends")
            {
                let before = self.own_trusted_fields(profile).remove("extends");
                // The parent a trusted layer names, repeated, is still its choice.
                if before.map(|(value, _, _)| value).as_ref() == Some(parent) {
                    continue;
                }
                links_trusted = false;
                untrusted_parent.get_or_insert_with(|| origin.clone());
                if self.defined_by_trusted_layer(profile) {
                    changed_parents.push((profile.clone(), origin.clone()));
                }
            }
        }
        for (index, profile) in chain.iter().enumerate().rev() {
            let trusted_parent = reached_by_trusted_links[index];
            let fields = self.own_fields(profile);
            // `allow-network` is shorthand for `network`; both in one profile is
            // ambiguous.
            if fields.contains_key("allow-network") && fields.contains_key("network") {
                let (_, origin, _) = &fields["allow-network"];
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::ConflictingKeys,
                    key: Some(format!("{PROFILES_KEY}.{profile}.allow-network")),
                    origin: Some(origin.clone()),
                    profile: Some(name.to_string()),
                    message: "set either allow-network or network in one profile, not both".into(),
                });
                continue;
            }
            for (field, (value, origin, tier)) in fields {
                if field == "extends" {
                    continue;
                }
                match parse_setting(&field, &value) {
                    Ok(Setting::Description(text)) => description = Some(text),
                    Ok(setting) => {
                        let tier_key = if field == "allow-network" {
                            "network"
                        } else {
                            &field
                        };
                        // Reached through an untrusted `extends`, the value
                        // counts as the untrusted layer's (for the floor too).
                        let tier = if trusted_parent {
                            tier
                        } else {
                            ConfigScopeTier::Untrusted
                        };
                        tiers.insert(tier_key.to_string(), tier);
                        settings.apply(&field, setting, origin);
                    }
                    Err(e) => errors.push(SandboxResolutionError {
                        kind: ResolutionErrorKind::InvalidValue { rule: e.rule },
                        key: Some(format!("{PROFILES_KEY}.{profile}.{field}")),
                        origin: Some(origin),
                        profile: Some(name.to_string()),
                        message: e.message,
                    }),
                }
            }
        }

        // Confinement is not inherited: only the built-in itself is the
        // conformance-gated profile; a profile extending it is an ordinary one
        // with the same field values.
        if name != THIRD_PARTY_SANDBOX_PROFILE {
            settings.confinement = None;
        }

        // Validate the merged definition as a whole.
        let field_origin = |field: &str| settings.origins.get(field).cloned();
        let backend_fields = [
            ("image", settings.image.is_some()),
            ("vm-orchestrator", settings.vm_orchestrator.is_some()),
            ("vm-guest-os", settings.vm_guest_os.is_some()),
        ];
        for (field, set) in backend_fields {
            let used = match settings.kind {
                SandboxKind::Disabled | SandboxKind::Local => false,
                SandboxKind::Devcontainer => field == "image",
                SandboxKind::Vm => true,
            };
            if set && !used {
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::InvalidValue {
                        rule: Some(ValidationRule::BackendSpecificField),
                    },
                    key: Some(format!("{PROFILES_KEY}.{name}.{field}")),
                    origin: field_origin(field),
                    profile: Some(name.to_string()),
                    message: format!("{field} is not a setting of the {} kind", settings.kind),
                });
            }
        }
        if settings.network != NetworkMode::Allowlist
            && (!settings.egress.hosts().is_empty() || !settings.egress.cidrs().is_empty())
        {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::ConflictingKeys,
                key: Some(format!("{PROFILES_KEY}.{name}.egress-allowlist")),
                origin: field_origin("egress-allowlist"),
                profile: Some(name.to_string()),
                message: format!(
                    "egress-allowlist takes effect only with network = \"allowlist\" (network is \
                     {:?})",
                    settings.network.as_str()
                ),
            });
        }
        if let Err(e) = limits_of(&settings) {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::InvalidValue { rule: Some(e.rule) },
                key: Some(format!("{PROFILES_KEY}.{name}.limits.memory-high")),
                origin: field_origin("limits.memory-high"),
                profile: Some(name.to_string()),
                message: e.message,
            });
        }
        if !errors.is_empty() {
            return Err(SandboxResolutionErrors { errors });
        }

        let in_chain = self.trusted_in_chain(&chain);
        let mut trusted = self.trusted_settings(name);
        let mut inherited = self.passed_on_settings(&chain);
        for reference in inherited.iter_mut().chain([&mut trusted]) {
            reference.complete_from(&in_chain);
        }
        let normalized = settings.normalized_json();
        let canonical = canonical_json::canonicalize(&normalized)
            .expect("a normalized profile holds integers within 2^53 only");
        Ok(NormalizedProfile {
            name: ProfileName::parse(name).expect("defined names are valid profile names"),
            description,
            revision: Digest::sha256_of(canonical.as_bytes()),
            canonical_json: canonical,
            provenance: settings.origins.clone(),
            tiers,
            settings,
            trusted,
            trusted_defined: self.defined_by_trusted_layer(name),
            untrusted_parent,
            changed_parents,
            inherited,
        })
    }
}

fn limits_of(settings: &Settings) -> Result<ResourceLimits, SandboxValueError> {
    ResourceLimits::new(
        settings.pids_max,
        settings.memory_max,
        settings.memory_high,
        settings.cpu_max,
        settings.io_max.clone(),
    )
}

// ---------------------------------------------------------------------------
// Tighten-only orders
// ---------------------------------------------------------------------------

/// How an override of one field is ordered under `overrides = "tighten-only"`
/// (`Sandbox-Profile-Catalog.md` § Resolution, the tighten-only table).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TightenOrder {
    /// A [`Monotonicity`] order, shared with the policy floor.
    Lattice(Monotonicity),
    /// The network: `none` is strictest, `host` weakest, `allowlist` and
    /// `brokered` between them and unordered against each other; an allowlist
    /// tightens only to a subset of itself.
    Network,
    /// A limit: lower is stricter, unset (unlimited) is weakest.
    NumericLower,
    /// `tmpfs-size`: lower is stricter, but `0` disables `/tmp` isolation and
    /// is therefore the weakest value. Unset (the host-relative default) is
    /// weaker than every non-zero size, like an unset limit.
    TmpfsSize,
    /// `limits.io-max`: every device the profile throttles stays throttled, each
    /// of its limits no higher; devices may be added.
    IoThrottles,
    /// Not overridable: select another profile. `image` and `vm-*` are
    /// overridable under `overrides = "any"`; `kind` never is.
    NotOverridable,
}

/// The override key set and the order of each key.
pub const TIGHTEN_ORDERS: &[(&str, TightenOrder)] = &[
    ("network", TightenOrder::Network),
    ("allow-network", TightenOrder::Network),
    ("egress-allowlist", TightenOrder::Network),
    (
        "host-view",
        TightenOrder::Lattice(Monotonicity::Ladder(&["full", "system", "none"])),
    ),
    (
        "mode",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxMode.lattice()),
    ),
    (
        "rw-paths",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxRwPaths.lattice()),
    ),
    (
        "overlay-paths",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxOverlayPaths.lattice()),
    ),
    (
        "blacklist-paths",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxBlacklistPaths.lattice()),
    ),
    (
        "debug",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxDebug.lattice()),
    ),
    (
        "containers",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxContainers.lattice()),
    ),
    (
        "vm",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxVm.lattice()),
    ),
    (
        "allow-kvm",
        TightenOrder::Lattice(SecurityCriticalKey::SandboxAllowKvm.lattice()),
    ),
    (
        "allow-escape",
        TightenOrder::Lattice(Monotonicity::BoolSafe(false)),
    ),
    ("limits.pids-max", TightenOrder::NumericLower),
    ("limits.memory-max", TightenOrder::NumericLower),
    ("limits.memory-high", TightenOrder::NumericLower),
    ("limits.cpu-max", TightenOrder::NumericLower),
    ("limits.io-max", TightenOrder::IoThrottles),
    ("tmpfs-size", TightenOrder::TmpfsSize),
    (
        "mmap-exec-policy",
        TightenOrder::Lattice(Monotonicity::Ladder(&[
            "allow",
            "deny-with-allowlist",
            "deny",
        ])),
    ),
    (
        "mmap-exec-allowlist",
        TightenOrder::Lattice(Monotonicity::GrowIsRelaxing),
    ),
    ("kind", TightenOrder::NotOverridable),
    ("image", TightenOrder::NotOverridable),
    ("vm-orchestrator", TightenOrder::NotOverridable),
    ("vm-guest-os", TightenOrder::NotOverridable),
];

/// The order of an override key, if it is one.
pub fn tighten_order(key: &str) -> Option<TightenOrder> {
    TIGHTEN_ORDERS.iter().find(|(k, _)| *k == key).map(|(_, o)| *o)
}

fn path_strings(paths: &[HostPath]) -> Vec<String> {
    paths.iter().map(|p| p.as_str().to_string()).collect()
}

fn set_of(list: &[String]) -> BTreeSet<&String> {
    list.iter().collect()
}

/// Whether moving `key` from `base` to `candidate` keeps it at least as strict.
fn is_not_wider(key: &str, order: TightenOrder, candidate: &Settings, base: &Settings) -> bool {
    let lattice_value = |s: &Settings| -> SecurityValue {
        match key {
            "host-view" => SecurityValue::text(s.host_view.as_str()),
            "mode" => SecurityValue::text(s.mode.as_str()),
            "mmap-exec-policy" => SecurityValue::text(s.mmap_policy.as_str()),
            "rw-paths" => SecurityValue::List(path_strings(&s.rw_paths)),
            "overlay-paths" => SecurityValue::List(path_strings(&s.overlay_paths)),
            "blacklist-paths" => SecurityValue::List(path_strings(&s.blacklist_paths)),
            "mmap-exec-allowlist" => SecurityValue::List(path_strings(&s.mmap_allowlist)),
            "debug" => SecurityValue::Bool(s.debug),
            "containers" => SecurityValue::Bool(s.containers),
            "vm" => SecurityValue::Bool(s.vm),
            "allow-kvm" => SecurityValue::Bool(s.allow_kvm),
            "allow-escape" => SecurityValue::Bool(s.allow_escape),
            other => unreachable!("{other} has no lattice value"),
        }
    };
    match order {
        TightenOrder::Lattice(lattice) => {
            let (c, b) = (lattice_value(candidate), lattice_value(base));
            let equal = match (&c, &b) {
                // Lists compare as sets: reordering is not a change.
                (SecurityValue::List(c), SecurityValue::List(b)) => set_of(c) == set_of(b),
                _ => c == b,
            };
            equal || monotonicity_is_stricter(lattice, &c, &b)
        }
        TightenOrder::Network => {
            network_not_wider(&candidate.network_policy(), &base.network_policy())
        }
        TightenOrder::NumericLower => match key {
            "limits.pids-max" => at_most(candidate.pids_max, base.pids_max, |c, b| c <= b),
            "limits.memory-max" => at_most(candidate.memory_max, base.memory_max, |c, b| c <= b),
            "limits.memory-high" => at_most(candidate.memory_high, base.memory_high, |c, b| c <= b),
            "limits.cpu-max" => at_most(candidate.cpu_max, base.cpu_max, |c, b| c.is_at_most(b)),
            other => unreachable!("{other} is not a numeric limit"),
        },
        TightenOrder::TmpfsSize => {
            let (c, b) = (
                candidate.tmpfs_size.map(ByteSize::bytes),
                base.tmpfs_size.map(ByteSize::bytes),
            );
            match (c, b) {
                // 0 disables /tmp isolation: the weakest value, allowed only over itself.
                (_, Some(0)) => true,
                (Some(0), _) => false,
                // Unset is the host-relative default, isolated but unbounded
                // by the profile: weaker than any size.
                (_, None) => true,
                (None, Some(_)) => false,
                (Some(c), Some(b)) => c <= b,
            }
        }
        TightenOrder::IoThrottles => base.io_max.iter().all(|b| {
            candidate.io_max.iter().any(|c| {
                (c.major, c.minor) == (b.major, b.minor)
                    && at_most(c.rbps, b.rbps, |c, b| c <= b)
                    && at_most(c.wbps, b.wbps, |c, b| c <= b)
                    && at_most(c.riops, b.riops, |c, b| c <= b)
                    && at_most(c.wiops, b.wiops, |c, b| c <= b)
            })
        }),
        TightenOrder::NotOverridable => false,
    }
}

/// `candidate <= base` where `None` is unlimited (the weakest value).
fn at_most<T: Copy>(candidate: Option<T>, base: Option<T>, le: impl Fn(T, T) -> bool) -> bool {
    match (candidate, base) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(c), Some(b)) => le(c, b),
    }
}

fn network_not_wider(candidate: &NetworkPolicy, base: &NetworkPolicy) -> bool {
    match (candidate, base) {
        (NetworkPolicy::None, _) | (_, NetworkPolicy::Host) => true,
        (NetworkPolicy::Brokered, NetworkPolicy::Brokered) => true,
        (NetworkPolicy::Allowlist(c), NetworkPolicy::Allowlist(b)) => {
            c.hosts().iter().all(|h| b.hosts().contains(h))
                && c.cidrs().iter().all(|n| b.cidrs().contains(n))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// A value given on the command line, and the flag that gave it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlagValue {
    /// The value.
    pub value: String,
    /// The flag, as spelled (`--sandbox-profile`).
    pub flag: String,
}

/// A per-invocation override from a flag: a profile field key
/// (`allow-network`, `limits.memory-max`, `host-view`) and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct FlagOverride {
    /// The field key.
    pub key: String,
    /// The value, as a flag or JSON value.
    pub value: Value,
    /// The flag, as spelled.
    pub flag: String,
}

/// What one invocation asks for: a selection and overrides from its flags, the
/// session's policy (whether a third-party grant is in force), and the capacity
/// of the host the sandbox will run on.
#[derive(Clone, Debug, PartialEq)]
pub struct SandboxRequest {
    /// `--sandbox-profile` / `--sandbox=NAME` / `--no-sandbox` (≡ `disabled`).
    pub profile: Option<FlagValue>,
    /// The profile used when neither `profile` nor a configuration layer's
    /// `sandbox.profile` selects one: [`DEFAULT_PROFILE`] for every command
    /// but the remote-session ones ([`REMOTE_SESSION_DEFAULT_PROFILE`]).
    pub default_profile: String,
    /// Override flags, in the order given.
    pub overrides: Vec<FlagOverride>,
    /// The session policy the floor applies.
    pub session: SessionPolicy,
    /// The host the sandbox runs on. Resource keys no definition or override
    /// sets (`tmpfs-size`, `limits.*`) are resolved against it
    /// ([`crate::sandbox_defaults`]). A launching command passes
    /// [`SandboxHostCapacity::detect`]; the default is an unknown host, which
    /// gets the bounded fallbacks.
    pub host: SandboxHostCapacity,
    /// Agent Harbor's own sensitive state on the host the sandbox runs on: the
    /// daemon and CLI databases, key files, recordings and the vault
    /// ([`ah_domain_types::agent_harbor_state`]). Every resolved spec hides
    /// these paths in addition to the profile's `blacklist-paths`, whatever
    /// the profile says. The default is the running host's set
    /// ([`ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths`]),
    /// so a request built without thinking about it still hides them.
    pub sensitive_data_paths: Vec<std::path::PathBuf>,
}

impl Default for SandboxRequest {
    fn default() -> Self {
        Self {
            profile: None,
            default_profile: DEFAULT_PROFILE.to_string(),
            overrides: Vec::new(),
            session: SessionPolicy::UNRESTRICTED,
            host: SandboxHostCapacity::UNKNOWN,
            sensitive_data_paths:
                ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths(),
        }
    }
}

/// One override in effect: the field, its value and where it came from.
struct Override {
    key: String,
    value: Value,
    origin: SettingOrigin,
    scope: ScopeRef,
}

/// The `[sandbox]` entries of every layer, flattened, lowest precedence first.
fn section_entries(
    config: &EffectiveConfig,
    errors: &mut Vec<SandboxResolutionError>,
) -> Vec<Override> {
    let mut out = Vec::new();
    for layer in config.layers() {
        let Some(section) = layer.document.get(SANDBOX_SECTION_KEY) else {
            continue;
        };
        let origin = SettingOrigin::of_layer(layer);
        let Some(section) = section.as_object() else {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::InvalidValue { rule: None },
                key: Some(SANDBOX_SECTION_KEY.into()),
                origin: Some(origin),
                profile: None,
                message: "[sandbox] must be a table".into(),
            });
            continue;
        };
        let mut unknown = Vec::new();
        for (key, value) in flatten_fields(section, sandbox_section_keys(), &mut unknown) {
            // `sudo` belongs to the sudo broker (Sandbox-Spec § Out of scope).
            if key == "sudo" {
                continue;
            }
            out.push(Override {
                key,
                value,
                origin: origin.clone(),
                scope: layer.scope.clone(),
            });
        }
        if layer.scope.tag != ENVIRONMENT_SCOPE_TAG {
            for bad in unknown {
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::UnknownKey,
                    key: Some(format!("{SANDBOX_SECTION_KEY}.{bad}")),
                    origin: Some(origin.clone()),
                    profile: None,
                    message: format!("unknown key {bad} in [sandbox]"),
                });
            }
        }
    }
    out
}

/// The tag the floor and diagnostics use for flags.
const COMMAND_LINE_TAG: &str = "command-line";
/// The tag the floor uses for built-in definitions.
const BUILT_IN_TAG: &str = "built-in";

fn scope_of(origin: &SettingOrigin, tier: ConfigScopeTier) -> ScopeRef {
    match origin {
        SettingOrigin::BuiltIn => ScopeRef::new(BUILT_IN_TAG, ConfigScopeTier::Configured),
        SettingOrigin::Layer { scope, .. } => ScopeRef::new(scope.clone(), tier),
        SettingOrigin::Flag { .. } => {
            ScopeRef::new(COMMAND_LINE_TAG, ConfigScopeTier::InvokingUser)
        }
    }
}

/// Reduce a request and configuration to a [`SandboxSpec`]
/// (`Sandbox-Spec.md` § Reduction at the edge): select, look up, override,
/// floor, parse.
pub fn resolve_sandbox_spec(
    request: &SandboxRequest,
    config: &EffectiveConfig,
    catalog: &SandboxProfileCatalog,
) -> Result<SandboxSpec, SandboxResolutionErrors> {
    let mut errors = Vec::new();
    let entries = section_entries(config, &mut errors);
    let (selections, mut overrides): (Vec<Override>, Vec<Override>) =
        entries.into_iter().partition(|o| o.key == "profile");
    for flag in &request.overrides {
        overrides.push(Override {
            key: flag.key.clone(),
            value: flag.value.clone(),
            origin: SettingOrigin::Flag {
                flag: flag.flag.clone(),
            },
            scope: ScopeRef::new(COMMAND_LINE_TAG, ConfigScopeTier::InvokingUser),
        });
    }

    // 1. Select. The floor's `sandbox.profile` row decides here, because under
    //    a third-party grant it pins the selection itself.
    let mut history: Vec<(ScopeRef, SecurityValue)> = Vec::new();
    for selection in &selections {
        match selection.value.as_str() {
            Some(name) => history.push((selection.scope.clone(), SecurityValue::text(name))),
            None => errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::InvalidValue { rule: None },
                key: Some("sandbox.profile".into()),
                origin: Some(selection.origin.clone()),
                profile: None,
                message: "sandbox.profile must be a profile name".into(),
            }),
        }
    }
    if let Some(flag) = &request.profile {
        history.push((
            ScopeRef::new(COMMAND_LINE_TAG, ConfigScopeTier::InvokingUser),
            SecurityValue::text(flag.value.clone()),
        ));
    }
    // The winning selection when an untrusted layer wrote it (a flag is the invoking
    // user's), and the last name that a layer of another tier selects.
    let untrusted_selection = selections
        .last()
        .filter(|s| request.profile.is_none() && s.scope.tier == ConfigScopeTier::Untrusted);
    let trusted_selection = selections
        .iter()
        .rfind(|s| s.scope.tier != ConfigScopeTier::Untrusted)
        .and_then(|s| s.value.as_str());
    let selection_origin = request
        .profile
        .as_ref()
        .map(|flag| SettingOrigin::Flag {
            flag: flag.flag.clone(),
        })
        .or_else(|| selections.last().map(|s| s.origin.clone()));
    let report = apply_policy_floor(
        &[KeyRequest {
            key: SecurityCriticalKey::SandboxProfile,
            history,
        }],
        request.session,
    );
    let row = &report.rows[0];
    let name = match (&row.constraint, &row.effective) {
        (Constraint::Refused(refusal), _) => {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::PolicyFloor(refusal.clone()),
                key: Some("sandbox.profile".into()),
                origin: selection_origin,
                profile: None,
                message: refusal.to_string(),
            });
            return Err(SandboxResolutionErrors { errors });
        }
        (_, Some(SecurityValue::Text(name))) => name.clone(),
        _ => request.default_profile.clone(),
    };

    // 2. Look up.
    let profile = match catalog.normalize(&name) {
        Ok(profile) => profile,
        Err(found) => {
            errors.extend(found.errors);
            return Err(SandboxResolutionErrors { errors });
        }
    };

    // 2b. Untrusted layers cannot turn the sandbox off or open what the floor
    //     does not cover (kind, network, host-view).
    check_untrusted_widening(
        &profile,
        untrusted_selection,
        trusted_selection,
        &name,
        &mut errors,
    );

    // 3. Override, under the profile's policy. The last override of each key
    //    wins (flags after every layer); a tighten-only profile refuses one
    //    that widens its own value.
    let base = profile.settings.clone();
    let mut settings = profile.settings.clone();
    // `allow-network` is shorthand for `network`: the two share one slot, so
    // the later of them wins rather than whichever sorts last.
    let mut winners: BTreeMap<&str, &Override> = BTreeMap::new();
    for o in &overrides {
        let slot = if o.key == "allow-network" {
            "network"
        } else {
            o.key.as_str()
        };
        winners.insert(slot, o);
    }
    for o in winners.values() {
        let key = &o.key;
        let config_key = match &o.origin {
            SettingOrigin::Flag { .. } => key.clone(),
            _ => format!("{SANDBOX_SECTION_KEY}.{key}"),
        };
        let Some(order) = tighten_order(key) else {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::UnknownKey,
                key: Some(config_key),
                origin: Some(o.origin.clone()),
                profile: Some(name.clone()),
                message: format!("{key} is not an overridable sandbox setting"),
            });
            continue;
        };
        let setting = match parse_setting(key, &o.value) {
            Ok(setting) => setting,
            Err(e) => {
                errors.push(SandboxResolutionError {
                    kind: ResolutionErrorKind::InvalidValue { rule: e.rule },
                    key: Some(config_key),
                    origin: Some(o.origin.clone()),
                    profile: Some(name.clone()),
                    message: e.message,
                });
                continue;
            }
        };
        // `kind` is never overridable, and `image` / `vm-*` only under
        // `overrides = "any"`: select another profile instead.
        if order == TightenOrder::NotOverridable
            && (key == "kind" || profile.overrides() == OverridesPolicy::TightenOnly)
        {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::NotOverridable,
                key: Some(config_key),
                origin: Some(o.origin.clone()),
                profile: Some(name.clone()),
                message: format!("{key} cannot be overridden; select another profile"),
            });
            continue;
        }
        // A backend-specific field only on the kind that uses it.
        let used_by_kind = match key.as_str() {
            "image" => matches!(settings.kind, SandboxKind::Devcontainer | SandboxKind::Vm),
            "vm-orchestrator" | "vm-guest-os" => settings.kind == SandboxKind::Vm,
            _ => true,
        };
        if !used_by_kind {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::InvalidValue {
                    rule: Some(ValidationRule::BackendSpecificField),
                },
                key: Some(config_key),
                origin: Some(o.origin.clone()),
                profile: Some(name.clone()),
                message: format!("{key} is not a setting of the {} kind", settings.kind),
            });
            continue;
        }
        let mut candidate = settings.clone();
        candidate.apply(key, setting, o.origin.clone());
        let allowed = match profile.overrides() {
            OverridesPolicy::Any => true,
            OverridesPolicy::TightenOnly => is_not_wider(key, order, &candidate, &base),
        };
        if !allowed {
            errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::WideningOverride,
                key: Some(config_key),
                origin: Some(o.origin.clone()),
                profile: Some(name.clone()),
                message: format!(
                    "profile {name:?} is overrides = \"tighten-only\" and this override widens \
                     {key}"
                ),
            });
            continue;
        }
        settings = candidate;
    }

    // 4. Floor. Each security-critical sandbox key is judged on everything that
    //    asked for a value: the profile's own field (attributed to the layer
    //    that set it), then every override in precedence order.
    let requested = settings.clone();
    apply_floor_to_settings(
        request.session,
        &profile,
        &overrides,
        &name,
        &mut settings,
        &mut errors,
    );
    // 4b. The result as a whole is no wider than what the trusted layers and the
    //     user's own input give. Compared only when nothing else was refused: a
    //     refused override is in neither.
    if errors.is_empty() {
        let trusted = with_trusted_overrides(&profile.trusted, &overrides, profile.trusted_defined);
        settle_path_lists(&mut settings, &requested, &trusted);
        check_untrusted_result(
            &profile,
            &settings,
            &trusted,
            &request.host,
            &overrides,
            config,
            &mut errors,
        );
    }
    if !errors.is_empty() {
        return Err(SandboxResolutionErrors { errors });
    }

    // 5. Resolve the host-relative resource defaults, then parse into the
    //    domain type.
    let mut spec = build_spec(&profile, &settings_for_host(settings, &request.host))?;

    // 6. Hide Agent Harbor's own state. This is not a profile field, so no
    //    definition, layer or flag can remove it
    //    (`Sensitive-Data-Sources.md` § "Session availability").
    hide_sensitive_data(
        &mut spec.filesystem.hidden_paths,
        &request.sensitive_data_paths,
        &name,
    )?;
    Ok(spec)
}

/// Append the sensitive-data set to a spec's hidden paths, skipping paths
/// already hidden.
///
/// # Errors
///
/// A path that cannot be represented as a [`HostPath`] (a control character
/// in an environment-derived path). Resolution then fails rather than run a
/// sandbox that leaves that path visible. The error names `profile`, the
/// profile being resolved.
fn hide_sensitive_data(
    hidden: &mut Vec<HostPath>,
    sensitive: &[std::path::PathBuf],
    profile: &str,
) -> Result<(), SandboxResolutionErrors> {
    for path in sensitive {
        let text = path.to_string_lossy();
        let host_path = HostPath::parse(&text).map_err(|err| SandboxResolutionErrors {
            errors: vec![SandboxResolutionError {
                kind: ResolutionErrorKind::InvalidValue {
                    rule: Some(err.rule),
                },
                key: None,
                origin: None,
                profile: Some(profile.to_string()),
                message: format!(
                    "Agent Harbor's sensitive state path {text:?} cannot be hidden: {}",
                    err.message
                ),
            }],
        })?;
        if !hidden.contains(&host_path) {
            hidden.push(host_path);
        }
    }
    Ok(())
}

/// Fill the resource keys nothing set from the host's capacity, through the
/// same function every launch path uses ([`resolve_host_resources`]). A value
/// set by a definition or override is kept.
fn settings_for_host(mut settings: Settings, host: &SandboxHostCapacity) -> Settings {
    let resolved = resolve_host_resources(
        ConfiguredResources {
            pids_max: settings.pids_max,
            memory_max: settings.memory_max.map(ByteSize::bytes),
            memory_high: settings.memory_high.map(ByteSize::bytes),
            tmpfs_size: settings.tmpfs_size.map(ByteSize::bytes),
        },
        host,
    );
    // Clamped to `ByteSize`'s range (2^53 - 1 bytes, far above any host's
    // memory), so the conversion cannot fail.
    let size = |bytes: u64| {
        ByteSize::from_bytes(bytes.min(MAX_BYTE_SIZE)).expect("clamped to MAX_BYTE_SIZE")
    };
    settings.pids_max = Some(resolved.pids_max);
    settings.memory_max = Some(settings.memory_max.unwrap_or_else(|| size(resolved.memory_max)));
    settings.tmpfs_size = Some(settings.tmpfs_size.unwrap_or_else(|| size(resolved.tmpfs_size)));
    settings
}

/// `Sandbox-Profile-Catalog.md` § Resolution, "Untrusted layers cannot open what
/// the floor does not cover": an untrusted-tier selection of a `disabled`
/// profile, and an untrusted-tier profile value that makes `kind`, `network`
/// (with its allowlist) or `host-view` wider than the profile merged without
/// untrusted contributions, are refused. The floor covers the other
/// security-critical keys; these three have no floor row.
fn check_untrusted_widening(
    profile: &NormalizedProfile,
    selection: Option<&Override>,
    trusted_selection: Option<&str>,
    name: &str,
    errors: &mut Vec<SandboxResolutionError>,
) {
    let (full, trusted) = (&profile.settings, &profile.trusted);
    let untrusted = |field: &str| profile.tiers.get(field) == Some(&ConfigScopeTier::Untrusted);
    let mut refuse = |key: String, origin: Option<SettingOrigin>, message: String| {
        errors.push(SandboxResolutionError {
            kind: ResolutionErrorKind::UntrustedWidening,
            key: Some(key),
            origin,
            profile: Some(name.to_string()),
            message,
        });
    };
    // The floor lets the selection of a trusted layer stand against an untrusted one,
    // with several trusted ones not always the last. So another kind than `local` needs
    // the last trusted layer's word, and `disabled` is refused in any case.
    if let Some(selection) = selection {
        let refused = match full.kind {
            SandboxKind::Local => None,
            SandboxKind::Disabled => Some("--no-sandbox"),
            SandboxKind::Devcontainer | SandboxKind::Vm => {
                (trusted_selection != Some(name)).then_some("--sandbox-profile")
            }
        };
        if let Some(flag) = refused {
            refuse(
                "sandbox.profile".into(),
                Some(selection.origin.clone()),
                format!(
                    "an untrusted {} layer cannot select {name:?}, a profile of kind {:?}; \
                     select it with {flag} or in your own configuration",
                    selection.scope.tag,
                    full.kind.as_str()
                ),
            );
        }
    }
    if full.kind == SandboxKind::Disabled
        && trusted.kind != SandboxKind::Disabled
        && untrusted("kind")
    {
        refuse(
            format!("{PROFILES_KEY}.{name}.kind"),
            full.origins.get("kind").cloned(),
            "an untrusted layer cannot set kind = \"disabled\"".into(),
        );
    }
    if (untrusted("network") || untrusted("egress-allowlist"))
        && !network_not_wider(&full.network_policy(), &trusted.network_policy())
    {
        let field = if untrusted("egress-allowlist") {
            "egress-allowlist"
        } else {
            "network"
        };
        refuse(
            format!("{PROFILES_KEY}.{name}.{field}"),
            full.origins.get(field).cloned(),
            format!(
                "an untrusted layer cannot widen the network (network {:?}, wider than {:?} \
                 without it)",
                full.network.as_str(),
                trusted.network.as_str()
            ),
        );
    }
    let host_view = TightenOrder::Lattice(Monotonicity::Ladder(&["full", "system", "none"]));
    if untrusted("host-view") && !is_not_wider("host-view", host_view, full, trusted) {
        refuse(
            format!("{PROFILES_KEY}.{name}.host-view"),
            full.origins.get("host-view").cloned(),
            format!(
                "an untrusted layer cannot widen host-view to {:?} (it is {:?} without it)",
                full.host_view.as_str(),
                trusted.host_view.as_str()
            ),
        );
    }
}

/// `definition` with the overrides of every tier but the untrusted one, applied as
/// the resolver applies them. With `stated`, a trusted layer wrote the definition
/// and its override policy holds; one that only untrusted layers wrote has no
/// policy of its own to hold the user to.
fn with_trusted_overrides(definition: &Settings, overrides: &[Override], stated: bool) -> Settings {
    let tighten_only = stated && definition.overrides == OverridesPolicy::TightenOnly;
    let mut trusted = definition.clone();
    if !stated {
        trusted.overrides = OverridesPolicy::Any;
    }
    for o in overrides.iter().filter(|o| o.scope.tier != ConfigScopeTier::Untrusted) {
        // A value that does not parse was refused before.
        let Ok(setting) = parse_setting(&o.key, &o.value) else {
            continue;
        };
        let mut candidate = trusted.clone();
        candidate.apply(&o.key, setting, o.origin.clone());
        let applies = !tighten_only
            || tighten_order(&o.key)
                .is_some_and(|order| is_not_wider(&o.key, order, &candidate, definition));
        if applies {
            trusted = candidate;
        }
    }
    trusted
}

/// The path lists after the floor. Where the trusted layers give lists of which none
/// contains the other, the floor clamps an untrusted list to the first of them,
/// while the last one applies without that layer. Then the requested list stands if
/// it is no wider than that one, and that one does otherwise.
fn settle_path_lists(settings: &mut Settings, requested: &Settings, trusted: &Settings) {
    fn list<'a>(settings: &'a mut Settings, key: &str) -> &'a mut Vec<HostPath> {
        match key {
            "rw-paths" => &mut settings.rw_paths,
            "overlay-paths" => &mut settings.overlay_paths,
            "blacklist-paths" => &mut settings.blacklist_paths,
            other => unreachable!("{other} is not a path list"),
        }
    }
    for key in ["rw-paths", "overlay-paths", "blacklist-paths"] {
        let order = tighten_order(key).expect("every path list has an order");
        let mut requested = requested.clone();
        let clamped = list(settings, key) != list(&mut requested, key);
        if !clamped || is_not_wider(key, order, settings, trusted) {
            continue;
        }
        let mut source = if is_not_wider(key, order, &requested, trusted) {
            requested
        } else {
            trusted.clone()
        };
        *list(settings, key) = std::mem::take(list(&mut source, key));
    }
}

impl Settings {
    /// Completes a reference of [`check_untrusted_result`], whose own `extends` chain
    /// may end at an untrusted profile, with what trusted layers write in the whole
    /// chain: the override policy, and the limits it does not state, which would
    /// otherwise be compared with the host's defaults. The backend is not among them: a
    /// trusted layer states it on the profile itself or along its own links.
    fn complete_from(&mut self, in_chain: &Settings) {
        self.overrides = in_chain.overrides;
        self.pids_max = self.pids_max.or(in_chain.pids_max);
        self.memory_max = self.memory_max.or(in_chain.memory_max);
        self.memory_high = self.memory_high.or(in_chain.memory_high);
        self.tmpfs_size = self.tmpfs_size.or(in_chain.tmpfs_size);
    }
}

fn loosens_overrides(settings: &Settings, trusted: &Settings) -> bool {
    settings.overrides == OverridesPolicy::Any && trusted.overrides == OverridesPolicy::TightenOnly
}

/// The fields in which `settings` is wider than `trusted`, by the tighten-only
/// orders. An unset limit or size is the default `host` gives it, on both sides.
fn wider_fields(
    settings: &Settings,
    trusted: &Settings,
    host: &SandboxHostCapacity,
) -> Vec<&'static str> {
    let on_host = (
        settings_for_host(settings.clone(), host),
        settings_for_host(trusted.clone(), host),
    );
    TIGHTEN_ORDERS
        .iter()
        .filter(|(key, order)| {
            // `network` stands for its two companions.
            !matches!(*key, "allow-network" | "egress-allowlist")
                && *order != TightenOrder::NotOverridable
                // The allowlist means something only under the policy that has one;
                // the policies themselves are compared by their own row.
                && (*key != "mmap-exec-allowlist"
                    || (settings.mmap_policy, trusted.mmap_policy)
                        == (
                            MmapExecPolicy::DenyWithAllowlist,
                            MmapExecPolicy::DenyWithAllowlist,
                        ))
                // Unset on both sides, the size follows from memory-max.
                && (*key != "tmpfs-size"
                    || settings.tmpfs_size.is_some()
                    || trusted.tmpfs_size.is_some())
                && !is_not_wider(key, *order, &on_host.0, &on_host.1)
        })
        .map(|(key, _)| match *key {
            // Nobody states it: a larger memory-high raised its default.
            "limits.memory-max"
                if settings.memory_max.is_none() && trusted.memory_max.is_none() =>
            {
                "limits.memory-high"
            }
            key => key,
        })
        .collect()
}

/// What `settings` changes in the profile itself: which backend and image it runs on,
/// and how it may be overridden, is a trusted layer's to say. A backend may enforce
/// less than another, so an untrusted layer chooses none, except the `local` one for a
/// profile that is `disabled` without it.
fn changed_statements(settings: &Settings, trusted: &Settings) -> Vec<&'static str> {
    let confined = (trusted.kind, settings.kind) == (SandboxKind::Disabled, SandboxKind::Local);
    let changed = [
        ("overrides", loosens_overrides(settings, trusted)),
        ("kind", settings.kind != trusted.kind && !confined),
        ("image", settings.image != trusted.image),
        (
            "vm-orchestrator",
            settings.vm_orchestrator != trusted.vm_orchestrator,
        ),
        ("vm-guest-os", settings.vm_guest_os != trusted.vm_guest_os),
    ];
    changed.iter().filter(|(_, changed)| *changed).map(|(key, _)| *key).collect()
}

/// `Sandbox-Profile-Catalog.md` § Resolution, "An untrusted layer only tightens the
/// selected profile": compares the resolved `settings`, field by field and defaults
/// included, with `trusted`, what the same launch gives without any untrusted-tier
/// contribution ([`with_trusted_overrides`]).
fn check_untrusted_result(
    profile: &NormalizedProfile,
    settings: &Settings,
    trusted: &Settings,
    host: &SandboxHostCapacity,
    overrides: &[Override],
    config: &EffectiveConfig,
    errors: &mut Vec<SandboxResolutionError>,
) {
    let name = profile.name.as_str();
    // Which profile a trusted layer's profile extends is that layer's to say, also
    // when the other parent is as strict.
    for (changed, origin) in &profile.changed_parents {
        errors.push(SandboxResolutionError {
            kind: ResolutionErrorKind::UntrustedWidening,
            key: Some(format!("{PROFILES_KEY}.{changed}.extends")),
            origin: Some(origin.clone()),
            profile: Some(name.to_string()),
            message: format!(
                "an untrusted layer cannot change the parent of {changed:?}, which a trusted \
                 layer defines"
            ),
        });
    }
    // Runs on the host: no other field has an effect.
    if settings.kind == SandboxKind::Disabled {
        return;
    }
    let mut wider = wider_fields(settings, trusted, host);
    // A profile that untrusted layers define may only tighten what it inherits, also
    // where a trusted layer's profile extends it.
    for inherited in &profile.inherited {
        let inherited = with_trusted_overrides(inherited, overrides, true);
        wider.extend(wider_fields(settings, &inherited, host));
        if loosens_overrides(settings, &inherited) {
            wider.push("overrides");
        }
    }
    wider.extend(changed_statements(settings, trusted));

    let untrusted_scopes: BTreeSet<&str> = config
        .layers()
        .iter()
        .filter(|layer| layer.scope.tier == ConfigScopeTier::Untrusted)
        .map(|layer| layer.scope.tag.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    wider.retain(|key| seen.insert(*key));
    for key in wider {
        let origin = settings.origins.get(key);
        // An override set it when its origin is not the profile's own.
        let overridden = origin != profile.settings.origins.get(key);
        let set_by_untrusted = matches!(
            origin,
            Some(SettingOrigin::Layer { scope, .. }) if untrusted_scopes.contains(scope.as_str())
        );
        errors.push(SandboxResolutionError {
            kind: ResolutionErrorKind::UntrustedWidening,
            key: Some(if overridden {
                format!("{SANDBOX_SECTION_KEY}.{key}")
            } else {
                format!("{PROFILES_KEY}.{name}.{key}")
            }),
            // Otherwise the layer that chose the parent.
            origin: if set_by_untrusted {
                origin.cloned()
            } else {
                profile.untrusted_parent.clone().or_else(|| origin.cloned())
            },
            profile: Some(name.to_string()),
            message: format!(
                "a repository's or workspace's configuration cannot make {key} wider than, or \
                 different from, what the other layers or this host's defaults give; set it in your own \
                 configuration file, as an AH_SANDBOX_* variable or with a flag"
            ),
        });
    }
}

/// The floor's keys, how each reads from [`Settings`], and the profile field
/// and override keys that feed it.
const FLOOR_KEYS: &[(SecurityCriticalKey, &str, &[&str])] = &[
    (SecurityCriticalKey::SandboxMode, "mode", &["mode"]),
    (
        SecurityCriticalKey::SandboxAllowNetwork,
        "network",
        &["network", "allow-network"],
    ),
    (SecurityCriticalKey::SandboxDebug, "debug", &["debug"]),
    (
        SecurityCriticalKey::SandboxContainers,
        "containers",
        &["containers"],
    ),
    (SecurityCriticalKey::SandboxVm, "vm", &["vm"]),
    (
        SecurityCriticalKey::SandboxAllowKvm,
        "allow-kvm",
        &["allow-kvm"],
    ),
    (
        SecurityCriticalKey::SandboxRwPaths,
        "rw-paths",
        &["rw-paths"],
    ),
    (
        SecurityCriticalKey::SandboxOverlayPaths,
        "overlay-paths",
        &["overlay-paths"],
    ),
    (
        SecurityCriticalKey::SandboxBlacklistPaths,
        "blacklist-paths",
        &["blacklist-paths"],
    ),
];

fn floor_value(key: SecurityCriticalKey, settings: &Settings) -> SecurityValue {
    match key {
        SecurityCriticalKey::SandboxMode => SecurityValue::text(settings.mode.as_str()),
        SecurityCriticalKey::SandboxAllowNetwork => {
            SecurityValue::Bool(settings.network == NetworkMode::Host)
        }
        SecurityCriticalKey::SandboxDebug => SecurityValue::Bool(settings.debug),
        SecurityCriticalKey::SandboxContainers => SecurityValue::Bool(settings.containers),
        SecurityCriticalKey::SandboxVm => SecurityValue::Bool(settings.vm),
        SecurityCriticalKey::SandboxAllowKvm => SecurityValue::Bool(settings.allow_kvm),
        SecurityCriticalKey::SandboxRwPaths => {
            SecurityValue::List(path_strings(&settings.rw_paths))
        }
        SecurityCriticalKey::SandboxOverlayPaths => {
            SecurityValue::List(path_strings(&settings.overlay_paths))
        }
        SecurityCriticalKey::SandboxBlacklistPaths => {
            SecurityValue::List(path_strings(&settings.blacklist_paths))
        }
        other => unreachable!("{other:?} is not a sandbox floor key"),
    }
}

/// Write the floor's effective value back into `settings`.
fn set_floor_value(key: SecurityCriticalKey, value: &SecurityValue, settings: &mut Settings) {
    let to_paths = |list: &[String]| -> Vec<HostPath> {
        // Values the floor returns are values some scope requested, all of
        // which parsed already.
        list.iter().filter_map(|p| HostPath::parse(p).ok()).collect()
    };
    match (key, value) {
        (SecurityCriticalKey::SandboxMode, SecurityValue::Text(t)) => {
            if let Ok(mode) = FsAccessMode::parse(t) {
                settings.mode = mode;
            }
        }
        (SecurityCriticalKey::SandboxAllowNetwork, SecurityValue::Bool(false)) => {
            if settings.network == NetworkMode::Host {
                settings.network = NetworkMode::None;
            }
        }
        (SecurityCriticalKey::SandboxAllowNetwork, SecurityValue::Bool(true)) => {
            settings.network = NetworkMode::Host;
        }
        (SecurityCriticalKey::SandboxDebug, SecurityValue::Bool(b)) => settings.debug = *b,
        (SecurityCriticalKey::SandboxContainers, SecurityValue::Bool(b)) => {
            settings.containers = *b
        }
        (SecurityCriticalKey::SandboxVm, SecurityValue::Bool(b)) => settings.vm = *b,
        (SecurityCriticalKey::SandboxAllowKvm, SecurityValue::Bool(b)) => settings.allow_kvm = *b,
        (SecurityCriticalKey::SandboxRwPaths, SecurityValue::List(l)) => {
            settings.rw_paths = to_paths(l)
        }
        (SecurityCriticalKey::SandboxOverlayPaths, SecurityValue::List(l)) => {
            settings.overlay_paths = to_paths(l)
        }
        (SecurityCriticalKey::SandboxBlacklistPaths, SecurityValue::List(l)) => {
            settings.blacklist_paths = to_paths(l)
        }
        _ => {}
    }
}

fn apply_floor_to_settings(
    session: SessionPolicy,
    profile: &NormalizedProfile,
    overrides: &[Override],
    name: &str,
    settings: &mut Settings,
    errors: &mut Vec<SandboxResolutionError>,
) {
    let mut requests = Vec::new();
    for (key, field, sources) in FLOOR_KEYS {
        let mut history = Vec::new();
        // The profile's own value, when some definition set it.
        if let Some(origin) = profile.provenance.get(*field) {
            let tier = profile.tiers.get(*field).copied().unwrap_or(ConfigScopeTier::Configured);
            history.push((scope_of(origin, tier), floor_value(*key, &profile.settings)));
        }
        // Each override of the key, in precedence order, as the value it asks for.
        for o in overrides.iter().filter(|o| sources.contains(&o.key.as_str())) {
            if let Ok(setting) = parse_setting(&o.key, &o.value) {
                let mut asked = profile.settings.clone();
                asked.apply(&o.key, setting, o.origin.clone());
                history.push((o.scope.clone(), floor_value(*key, &asked)));
            }
        }
        requests.push(KeyRequest { key: *key, history });
    }
    let report = apply_policy_floor(&requests, session);
    for row in &report.rows {
        match (&row.constraint, &row.effective) {
            (Constraint::Refused(refusal), _) => errors.push(SandboxResolutionError {
                kind: ResolutionErrorKind::PolicyFloor(refusal.clone()),
                key: Some(row.key.dotted().to_string()),
                origin: None,
                profile: Some(name.to_string()),
                message: refusal.to_string(),
            }),
            (Constraint::Honoured, _) => {}
            (_, Some(value)) => set_floor_value(row.key, value, settings),
            (_, None) => {}
        }
    }
}

fn build_spec(
    profile: &NormalizedProfile,
    settings: &Settings,
) -> Result<SandboxSpec, SandboxResolutionErrors> {
    let backend = match settings.kind {
        SandboxKind::Disabled => SandboxBackend::Disabled,
        SandboxKind::Local => SandboxBackend::Local,
        SandboxKind::Devcontainer => SandboxBackend::Devcontainer {
            image: settings.image.clone(),
        },
        SandboxKind::Vm => SandboxBackend::Vm {
            orchestrator: settings.vm_orchestrator.unwrap_or(VmOrchestrator::Auto),
            guest_os: settings.vm_guest_os.unwrap_or(GuestOs::Auto),
            image: settings.image.clone(),
        },
    };
    let limits = limits_of(settings).map_err(|e| {
        SandboxResolutionErrors::one(SandboxResolutionError {
            kind: ResolutionErrorKind::InvalidValue { rule: Some(e.rule) },
            key: Some("limits.memory-high".into()),
            origin: settings.origins.get("limits.memory-high").cloned(),
            profile: Some(profile.name.to_string()),
            message: e.message,
        })
    })?;
    Ok(SandboxSpec {
        origin: SpecOrigin {
            profile: profile.name.clone(),
            revision: profile.revision.clone(),
        },
        backend,
        filesystem: FilesystemPolicy {
            access: settings.mode,
            host_view: settings.host_view,
            rw_paths: settings.rw_paths.clone(),
            overlay_paths: settings.overlay_paths.clone(),
            hidden_paths: settings.blacklist_paths.clone(),
            tmpfs_size: settings
                .tmpfs_size
                .expect("settings_for_host resolves tmpfs-size before the spec is built"),
        },
        network: settings.network_policy(),
        nesting: NestingPolicy {
            containers: settings.containers,
            vms: settings.vm,
            kvm: settings.allow_kvm,
        },
        process: ProcessPolicy {
            debug: settings.debug,
            mmap_exec: MmapExec {
                policy: settings.mmap_policy,
                allowlist: settings.mmap_allowlist.clone(),
            },
        },
        escape: if settings.allow_escape {
            EscapePolicy::Allowed
        } else {
            EscapePolicy::Denied
        },
        limits,
        confinement: settings.confinement.clone(),
    })
}

#[cfg(test)]
mod tests;
