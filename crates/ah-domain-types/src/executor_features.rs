// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor capability advertisement (Milestone M8.a).
//!
//! These types implement the [Executor Enrollment §6.8 Capability
//! Advertisement] data model. The scheduler matches sessions against
//! capability requirements ("does this executor advertise
//! `browser.automation@>=1.0`?") in addition to the raw resource
//! capacity check.
//!
//! This module is pure data: no protocol, no DB, no probes. Later
//! milestones (M8.b–M8.g) build on these types to add the probe
//! library, the manifest reader, the `Hello`/`Heartbeat` extensions,
//! the placement matcher, and the REST surface.
//!
//! [Executor Enrollment §6.8 Capability Advertisement]: ../../../../specs/Executor-Enrollment.md

use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use rustc_hash::FxHasher;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

// ---------------------------------------------------------------------
// FeatureName
// ---------------------------------------------------------------------

/// Errors that can arise validating a [`FeatureName`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureNameError {
    /// The name was empty.
    Empty,
    /// The name contained characters other than `[A-Za-z0-9_]` (per
    /// segment) or the segment separator `.`.
    InvalidChars,
    /// The name had no `.` separator (canonical names always live
    /// inside a group: `<group>.<name>`).
    MissingGroup,
}

impl fmt::Display for FeatureNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeatureNameError::Empty => write!(f, "feature name is empty"),
            FeatureNameError::InvalidChars => write!(
                f,
                "feature name contains characters outside [A-Za-z0-9_] (group/name segments) or `.`"
            ),
            FeatureNameError::MissingGroup => {
                write!(f, "feature name is missing the `<group>.<name>` separator")
            }
        }
    }
}

impl std::error::Error for FeatureNameError {}

/// Canonical, namespaced feature name in `<group>.<name>` form.
///
/// Examples: `browser.automation`, `vm.kvm`, `messaging.imessage`.
///
/// Each segment matches `[A-Za-z0-9_]+`; the two segments are joined
/// by a single `.`. There is exactly one `.` (no nested groups in v1).
///
/// The version of the capability surface is carried separately on
/// [`FeatureDescriptor::version`] — it is never part of the name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FeatureName(String);

impl FeatureName {
    /// Validates and constructs a new [`FeatureName`].
    pub fn new(s: impl Into<String>) -> Result<Self, FeatureNameError> {
        let value = s.into();
        if value.is_empty() {
            return Err(FeatureNameError::Empty);
        }
        let dot_count = value.bytes().filter(|b| *b == b'.').count();
        if dot_count == 0 {
            return Err(FeatureNameError::MissingGroup);
        }
        if dot_count > 1 {
            return Err(FeatureNameError::InvalidChars);
        }
        // Both segments must be non-empty and match [A-Za-z0-9_]+.
        let mut parts = value.split('.');
        let group = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if group.is_empty() || name.is_empty() {
            return Err(FeatureNameError::InvalidChars);
        }
        if !is_valid_segment(group) || !is_valid_segment(name) {
            return Err(FeatureNameError::InvalidChars);
        }
        Ok(FeatureName(value))
    }

    /// Returns the full canonical string, including the group prefix.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the group segment (everything before the `.`).
    pub fn group(&self) -> &str {
        self.0
            .split('.')
            .next()
            .expect("FeatureName invariants checked at construction")
    }

    /// Returns the name segment (everything after the `.`).
    pub fn name(&self) -> &str {
        let mut parts = self.0.split('.');
        let _ = parts.next();
        parts.next().expect("FeatureName invariants checked at construction")
    }
}

fn is_valid_segment(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl fmt::Display for FeatureName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for FeatureName {
    type Err = FeatureNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        FeatureName::new(s)
    }
}

impl Serialize for FeatureName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for FeatureName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        FeatureName::new(raw).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------
// FeatureScope
// ---------------------------------------------------------------------

/// Where on this executor a feature can be used.
///
/// See [Executor Enrollment §6.8 FeatureScope](../../../../specs/Executor-Enrollment.md).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureScope {
    /// Usable by any session running on this executor concurrently.
    SystemWide,
    /// Capped to `max_concurrent` concurrent sessions (e.g. pre-provisioned
    /// login accounts; one Wayland compositor per nested session).
    PerSessionAccount {
        /// Maximum number of concurrent sessions that may use this feature.
        max_concurrent: u16,
    },
    /// Single-instance lock (e.g. the host's only X server; the only
    /// phone-tethered iMessage account).
    Singleton,
}

// ---------------------------------------------------------------------
// FeatureHealth
// ---------------------------------------------------------------------

/// Current operational health of a feature on its executor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureHealth {
    /// Feature is functioning.
    Available,
    /// Feature is partially functioning; `reason` describes the
    /// degradation (e.g. "browser engine missing headless mode").
    Degraded {
        /// Human-readable description of the degradation.
        reason: String,
    },
    /// Feature is not currently usable; `reason` describes why.
    Unavailable {
        /// Human-readable description of why the feature is unusable.
        reason: String,
    },
}

// ---------------------------------------------------------------------
// FeatureHealthDiff (M8.e)
// ---------------------------------------------------------------------

/// In-place per-feature health updates carried on a heartbeat (M8.e).
///
/// Per [Executor Enrollment §6.8 "Feature health updates"], executors
/// surface transient per-feature health changes (e.g. a browser engine
/// crash, a daemon socket becoming unreachable) without forcing a full
/// `FeaturesReannounce`. The server applies the diff in place to the
/// `executor_features` rows that match the named features; rows that
/// are not in the diff are left untouched.
///
/// Idempotency: applying the same diff twice produces no further
/// changes after the first apply — the persistence layer's UPDATE is a
/// no-op when the stored row already holds the target health.
///
/// This type lives in `ah-domain-types` (rather than in the protocol
/// crate `ah-connectivity`) so both the wire-format envelope
/// (`ControlMessage::Heartbeat.feature_health_diff`) and the
/// persistence layer (`ExecutorFeaturesStore::apply_health_diff_of_org`) can
/// reference it without a dependency cycle.
///
/// [Executor Enrollment §6.8 "Feature health updates"]: ../../../../specs/Executor-Enrollment.md
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct FeatureHealthDiff {
    /// Per-feature health updates. Order is preserved on the wire but
    /// does not affect the applied result — the store applies each
    /// `(name, health)` pair as an independent UPDATE keyed on
    /// `(executor_id, feature_name)`.
    pub changes: Vec<(FeatureName, FeatureHealth)>,
}

impl FeatureHealthDiff {
    /// Create an empty diff. Equivalent to `Default::default()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a `(feature_name, health)` change to the diff.
    pub fn with_change(mut self, name: FeatureName, health: FeatureHealth) -> Self {
        self.changes.push((name, health));
        self
    }

    /// True if the diff carries no changes — the executor surfaces an
    /// empty heartbeat health update, semantically a no-op.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Number of `(name, health)` pairs in the diff.
    pub fn len(&self) -> usize {
        self.changes.len()
    }
}

// ---------------------------------------------------------------------
// FeatureDescriptor
// ---------------------------------------------------------------------

/// A single capability advertised by an executor.
///
/// `attributes` is a JSON-shaped attribute bag whose schema depends on
/// the canonical feature (e.g. `browser.automation` carries
/// `engines: ["chromium"]`, `headed: true`, …). The map is sorted by
/// key on serialization so that the [`feature_set_hash`] is stable
/// regardless of insertion order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureDescriptor {
    /// Namespaced canonical (or executor-specific) name.
    pub name: FeatureName,
    /// Semver of the capability surface; bumped on breaking attribute
    /// schema changes. Distinct from the `ah-agent` build version.
    pub version: String,
    /// Attribute bag with kind-specific facts.
    ///
    /// For non-self-describing serializers (postcard/bincode/etc.)
    /// the bag is encoded as a `Vec<u8>` JSON blob to avoid
    /// `serialize_any` on the underlying `serde_json::Value`s.
    #[serde(with = "attribute_bag_serde")]
    pub attributes: BTreeMap<String, serde_json::Value>,
    /// Scope of usability across concurrent sessions.
    pub scope: FeatureScope,
    /// Current health.
    pub health: FeatureHealth,
}

mod attribute_bag_serde {
    use std::collections::BTreeMap;

    use serde::de::DeserializeOwned;
    use serde::ser::{SerializeMap, Serializer};
    use serde::{Deserialize, Deserializer};

    /// Encodes the attribute bag map. For self-describing formats
    /// (JSON, YAML) the map is serialized as-is; for binary formats
    /// (postcard, bincode) the entire map is first JSON-encoded into a
    /// `Vec<u8>` so the binary format never has to call
    /// `serialize_any` on the nested `serde_json::Value`.
    pub fn serialize<S: Serializer>(
        bag: &BTreeMap<String, serde_json::Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            let mut map = serializer.serialize_map(Some(bag.len()))?;
            for (k, v) in bag {
                map.serialize_entry(k, v)?;
            }
            map.end()
        } else {
            // Determine the canonical JSON bytes deterministically:
            // BTreeMap iterates in sorted key order, and
            // serde_json::Value::to_string already sorts inside-map
            // keys by insertion order (we never insert; we encode
            // the typed Value tree). The encoding is the canonical
            // representation we use for the hash too.
            let bytes = serde_json::to_vec(bag).map_err(serde::ser::Error::custom)?;
            serializer.serialize_bytes(&bytes)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, serde_json::Value>, D::Error> {
        if deserializer.is_human_readable() {
            BTreeMap::<String, serde_json::Value>::deserialize(deserializer)
        } else {
            let bytes = <Vec<u8>>::deserialize(deserializer)?;
            decode_json_bag(&bytes).map_err(serde::de::Error::custom)
        }
    }

    fn decode_json_bag<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

// ---------------------------------------------------------------------
// FeatureSetHash + hashing
// ---------------------------------------------------------------------

/// 64-bit FxHash digest of a canonicalized feature list, used as a
/// cheap drift detector on heartbeat.
///
/// See [Executor Enrollment §6.8 Hello extension](../../../../specs/Executor-Enrollment.md).
pub type FeatureSetHash = u64;

/// Computes a [`FeatureSetHash`] over `features`.
///
/// The hash is *order-independent*: features are sorted by
/// [`FeatureName`], attribute keys are sorted, and the scope/health
/// enums are serialized deterministically. The same set of features
/// in any input order, with attribute keys in any insertion order,
/// always produces the same hash.
pub fn feature_set_hash(features: &[FeatureDescriptor]) -> FeatureSetHash {
    let mut sorted: Vec<&FeatureDescriptor> = features.iter().collect();
    sorted.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));

    let mut hasher = FxHasher::default();
    sorted.len().hash(&mut hasher);
    for desc in sorted {
        desc.name.as_str().hash(&mut hasher);
        desc.version.hash(&mut hasher);

        // Attributes: BTreeMap already iterates in sorted key order;
        // we hash the JSON canonicalization of each (key, value) pair.
        desc.attributes.len().hash(&mut hasher);
        for (k, v) in &desc.attributes {
            k.hash(&mut hasher);
            let encoded = canonical_json_bytes(v);
            encoded.hash(&mut hasher);
        }

        // Scope/health: serialize via serde_json with sorted maps for
        // determinism. The enums above use snake_case tags, so the
        // resulting JSON is deterministic.
        let scope_bytes = canonical_json_bytes_of(&desc.scope);
        scope_bytes.hash(&mut hasher);

        let health_bytes = canonical_json_bytes_of(&desc.health);
        health_bytes.hash(&mut hasher);
    }
    hasher.finish()
}

/// Serializes a value with serde_json. BTreeMap-derived maps in our
/// types iterate in sorted order, so this is deterministic.
fn canonical_json_bytes_of<T: Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).expect("FeatureDescriptor subtypes are JSON-encodable")
}

/// Serializes a `serde_json::Value` deterministically. `Value::Object`
/// uses a `serde_json::Map` which, with the default `preserve_order`
/// disabled, sorts by key. We additionally normalize numbers by
/// passing through serde_json directly (which already produces a
/// canonical decimal form for finite numbers).
fn canonical_json_bytes(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("serde_json::Value is always JSON-encodable")
}

// ---------------------------------------------------------------------
// RequiredFeature + matching
// ---------------------------------------------------------------------

/// A constraint that a session places on candidate executors.
///
/// # Two accepted wire forms, one type
///
/// M19 lets a task, a `spawnSession` call and a graph node declare what the
/// work NEEDS (`Task-Orchestration-SDK.md` §"Requirements, not resources"), and
/// the shape a plan author writes there is the short one the SDK spec shows:
///
/// ```jsonc
/// { "feature": "os.windows" }
/// { "feature": "desktop.automation", "attributes": { "os": "windows" } }
/// ```
///
/// That is deserialized into THIS type rather than into a parallel one, and it
/// is normalization, not matching: `attributes` becomes
/// [`AttributeConstraint::Equals`] entries and an absent `versionReq` becomes
/// [`semver::VersionReq::STAR`]. A second requirement type would eventually
/// grow a second matcher, and a second matcher that disagreed about
/// `version_req` or `attribute_constraints` would disagree in the direction
/// that PLACES work rather than refusing it.
///
/// The long, explicit form (`name` / `version_req` / `attribute_constraints` /
/// `scope_required`) is unchanged and still parses — it is what the AMPA
/// adapter manifests and `placement-dryrun` already send, and what
/// [`Serialize`] still emits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RequiredFeatureWire")]
pub struct RequiredFeature {
    /// Required feature name.
    pub name: FeatureName,
    /// Required semver range for [`FeatureDescriptor::version`].
    pub version_req: semver::VersionReq,
    /// Per-attribute constraints; all must be satisfied.
    pub attribute_constraints: Vec<AttributeConstraint>,
    /// Optional scope requirement; if `Some`, the candidate's scope
    /// must match (with `PerSessionAccount` capacity respected by the
    /// scheduler — not checked here).
    pub scope_required: Option<FeatureScope>,
}

/// The permissive input shape [`RequiredFeature`] deserializes through.
///
/// Every field but the name is optional, and the name is spelled `name` or
/// `feature` (the SDK spec's word). `attributes` is sugar for a list of
/// `Equals` constraints, which is the only kind a short form can express — a
/// plan wanting `OneOf` or `Contains` writes `attributeConstraints` explicitly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredFeatureWire {
    #[serde(alias = "feature")]
    name: FeatureName,
    #[serde(default, alias = "versionReq")]
    version_req: Option<semver::VersionReq>,
    #[serde(default, alias = "attributeConstraints")]
    attribute_constraints: Vec<AttributeConstraint>,
    /// `{"os": "windows"}` ⇒ one `Equals` constraint per key.
    #[serde(default)]
    attributes: BTreeMap<String, serde_json::Value>,
    #[serde(default, alias = "scopeRequired")]
    scope_required: Option<FeatureScope>,
}

impl From<RequiredFeatureWire> for RequiredFeature {
    fn from(wire: RequiredFeatureWire) -> Self {
        // The sugar is APPENDED to any explicit list rather than replacing it:
        // both were written by the same author about the same feature, and
        // dropping one silently would loosen the requirement — which is the
        // direction that places work rather than refusing it.
        let mut attribute_constraints = wire.attribute_constraints;
        for (key, value) in wire.attributes {
            attribute_constraints.push(AttributeConstraint::Equals { key, value });
        }
        Self {
            name: wire.name,
            version_req: wire.version_req.unwrap_or(semver::VersionReq::STAR),
            attribute_constraints,
            scope_required: wire.scope_required,
        }
    }
}

/// A single attribute constraint, applied to one key in the
/// [`FeatureDescriptor::attributes`] bag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributeConstraint {
    /// `attributes[key] == value`.
    Equals {
        /// Attribute key.
        key: String,
        /// Required exact value.
        value: serde_json::Value,
    },
    /// `attributes[key]` is one of `values`.
    OneOf {
        /// Attribute key.
        key: String,
        /// Allowed values; satisfied if the descriptor's value matches any.
        values: Vec<serde_json::Value>,
    },
    /// `attributes[key]` is an array that contains `value`.
    Contains {
        /// Attribute key (must be array-valued in the descriptor).
        key: String,
        /// Element value that the array must contain.
        value: serde_json::Value,
    },
}

impl AttributeConstraint {
    fn matches(&self, attributes: &BTreeMap<String, serde_json::Value>) -> bool {
        match self {
            AttributeConstraint::Equals { key, value } => {
                attributes.get(key).map(|v| v == value).unwrap_or(false)
            }
            AttributeConstraint::OneOf { key, values } => attributes
                .get(key)
                .map(|v| values.iter().any(|allowed| allowed == v))
                .unwrap_or(false),
            AttributeConstraint::Contains { key, value } => match attributes.get(key) {
                Some(serde_json::Value::Array(items)) => items.iter().any(|item| item == value),
                _ => false,
            },
        }
    }
}

/// Returns `true` if `scope` is acceptable for `required`.
///
/// `Singleton` and `SystemWide` must match exactly; `PerSessionAccount`
/// is acceptable if the candidate's `max_concurrent` is at least the
/// requested one. The scheduler is responsible for tracking and
/// rejecting overflow at placement time — this function only checks
/// the static scope shape.
fn scope_compatible(candidate: &FeatureScope, required: &FeatureScope) -> bool {
    match (candidate, required) {
        (FeatureScope::SystemWide, FeatureScope::SystemWide) => true,
        (FeatureScope::Singleton, FeatureScope::Singleton) => true,
        (
            FeatureScope::PerSessionAccount {
                max_concurrent: cand,
            },
            FeatureScope::PerSessionAccount {
                max_concurrent: req,
            },
        ) => cand >= req,
        _ => false,
    }
}

impl RequiredFeature {
    /// Returns `true` if `feature` satisfies every part of this requirement.
    ///
    /// The check is purely structural: name, version range, every
    /// attribute constraint, and (if specified) scope shape. The
    /// scheduler additionally checks `health == Available` and the
    /// per-feature concurrency budget before committing a placement.
    pub fn matches(&self, feature: &FeatureDescriptor) -> bool {
        if feature.name != self.name {
            return false;
        }
        let parsed_version = match semver::Version::parse(&feature.version) {
            Ok(v) => v,
            Err(_) => return false,
        };
        if !self.version_req.matches(&parsed_version) {
            return false;
        }
        for constraint in &self.attribute_constraints {
            if !constraint.matches(&feature.attributes) {
                return false;
            }
        }
        if let Some(required_scope) = &self.scope_required {
            if !scope_compatible(&feature.scope, required_scope) {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------
// Canonical feature catalog (v1)
// ---------------------------------------------------------------------

/// Canonical feature names defined by the Executor Enrollment §6.8
/// catalog. These are the names every executor probe library uses by
/// default; non-canonical names are accepted by the protocol but
/// flagged as "non-canonical" in the WebUI.
///
/// Each constant is a `LazyLock<FeatureName>` initialized from a
/// validated string. The [`all`] function exposes the full set for
/// catalog enumeration.
pub mod canonical {
    use super::FeatureName;
    use std::sync::LazyLock;

    macro_rules! canonical_feature {
        ($ident:ident, $literal:expr) => {
            #[doc = concat!("Canonical name `", $literal, "`.")]
            pub static $ident: LazyLock<FeatureName> = LazyLock::new(|| {
                FeatureName::new($literal).expect("static canonical name validated at compile time")
            });
        };
    }

    canonical_feature!(BROWSER_AUTOMATION, "browser.automation");
    canonical_feature!(DESKTOP_AUTOMATION, "desktop.automation");
    canonical_feature!(DESKTOP_RUSTDESK, "desktop.rustdesk");
    canonical_feature!(DESKTOP_VNC, "desktop.vnc");
    canonical_feature!(VM_KVM, "vm.kvm");
    canonical_feature!(VM_APPLE_VIRTUALIZATION, "vm.apple_virtualization");
    canonical_feature!(VM_HYPERV, "vm.hyperv");
    canonical_feature!(VM_WSL2, "vm.wsl2");
    canonical_feature!(CONTAINER_DOCKER, "container.docker");
    canonical_feature!(CONTAINER_PODMAN, "container.podman");
    canonical_feature!(CONTAINER_GVISOR, "container.gvisor");
    canonical_feature!(GPU_CUDA, "gpu.cuda");
    canonical_feature!(GPU_ROCM, "gpu.rocm");
    canonical_feature!(GPU_METAL, "gpu.metal");
    canonical_feature!(MESSAGING_IMESSAGE, "messaging.imessage");
    canonical_feature!(MESSAGING_SIGNAL_DESKTOP, "messaging.signal_desktop");
    canonical_feature!(MESSAGING_KAKAOTALK_DESKTOP, "messaging.kakaotalk_desktop");
    canonical_feature!(MESSAGING_WECHAT_DESKTOP, "messaging.wechat_desktop");
    canonical_feature!(NETWORK_EGRESS_PUBLIC, "network.egress_public");
    canonical_feature!(NETWORK_PORT_FORWARD, "network.port_forward");
    canonical_feature!(CRYPTO_TPM2, "crypto.tpm2");
    canonical_feature!(CRYPTO_SECURE_ENCLAVE, "crypto.secure_enclave");
    canonical_feature!(OS_LINUX, "os.linux");
    canonical_feature!(OS_MACOS, "os.macos");
    canonical_feature!(OS_WINDOWS, "os.windows");
    canonical_feature!(OPERATIONS_PROGRAM, "operations.program");
    canonical_feature!(SESSIONS_RESUME, "sessions.resume");
    canonical_feature!(SESSIONS_PROMPT_SNAPSHOT, "sessions.prompt_snapshot");

    /// All canonical feature names, in the order they appear in the
    /// Executor Enrollment §6.8 catalog table.
    pub fn all() -> &'static [&'static LazyLock<FeatureName>] {
        static ALL: &[&LazyLock<FeatureName>] = &[
            &BROWSER_AUTOMATION,
            &DESKTOP_AUTOMATION,
            &DESKTOP_RUSTDESK,
            &DESKTOP_VNC,
            &VM_KVM,
            &VM_APPLE_VIRTUALIZATION,
            &VM_HYPERV,
            &VM_WSL2,
            &CONTAINER_DOCKER,
            &CONTAINER_PODMAN,
            &CONTAINER_GVISOR,
            &GPU_CUDA,
            &GPU_ROCM,
            &GPU_METAL,
            &MESSAGING_IMESSAGE,
            &MESSAGING_SIGNAL_DESKTOP,
            &MESSAGING_KAKAOTALK_DESKTOP,
            &MESSAGING_WECHAT_DESKTOP,
            &NETWORK_EGRESS_PUBLIC,
            &NETWORK_PORT_FORWARD,
            &CRYPTO_TPM2,
            &CRYPTO_SECURE_ENCLAVE,
            &OS_LINUX,
            &OS_MACOS,
            &OS_WINDOWS,
            &OPERATIONS_PROGRAM,
            &SESSIONS_RESUME,
            &SESSIONS_PROMPT_SNAPSHOT,
        ];
        ALL
    }
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_descriptor() -> FeatureDescriptor {
        let mut attrs = BTreeMap::new();
        attrs.insert("engines".to_string(), json!(["chromium", "firefox"]));
        attrs.insert("headed".to_string(), json!(true));
        attrs.insert("cdp_screencast".to_string(), json!(false));
        FeatureDescriptor {
            name: FeatureName::new("browser.automation").unwrap(),
            version: "1.2.0".to_string(),
            attributes: attrs,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    /// Self-Hosted-Fleet M4: an enrolled executor's platform is projected from
    /// its usable `os.*` feature, and an unavailable one projects nothing.
    #[test]
    fn operating_system_and_architecture_come_from_the_usable_os_feature() {
        use capability_vocabulary::{architecture, operating_system};
        let os = |health: FeatureHealth| FeatureDescriptor {
            name: FeatureName::new("os.linux").unwrap(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::from([
                ("family".to_string(), json!("linux")),
                ("arch".to_string(), json!("aarch64")),
            ]),
            scope: FeatureScope::SystemWide,
            health,
        };
        let usable = vec![sample_descriptor(), os(FeatureHealth::Available)];
        assert_eq!(operating_system(&usable).as_deref(), Some("linux"));
        assert_eq!(architecture(&usable).as_deref(), Some("aarch64"));

        let withdrawn = vec![os(FeatureHealth::Unavailable {
            reason: "withdrawn".to_string(),
        })];
        assert_eq!(operating_system(&withdrawn), None);
        assert_eq!(architecture(&withdrawn), None);

        assert_eq!(operating_system(&[sample_descriptor()]), None);
        assert_eq!(architecture(&[]), None);
    }

    #[test]
    fn feature_name_validation() {
        assert_eq!(FeatureName::new(""), Err(FeatureNameError::Empty));
        assert_eq!(
            FeatureName::new("nogroup"),
            Err(FeatureNameError::MissingGroup)
        );
        assert_eq!(
            FeatureName::new("invalid spaces"),
            Err(FeatureNameError::MissingGroup),
            "names without a `.` separator should report MissingGroup before InvalidChars"
        );
        assert_eq!(
            FeatureName::new("bad.name with spaces"),
            Err(FeatureNameError::InvalidChars)
        );
        assert_eq!(
            FeatureName::new(".missing"),
            Err(FeatureNameError::InvalidChars)
        );
        assert_eq!(
            FeatureName::new("missing."),
            Err(FeatureNameError::InvalidChars)
        );
        assert_eq!(
            FeatureName::new("a.b.c"),
            Err(FeatureNameError::InvalidChars),
            "v1 canonical names have exactly one `.`"
        );

        let ok = FeatureName::new("browser.automation").expect("valid name");
        assert_eq!(ok.as_str(), "browser.automation");
        assert_eq!(ok.group(), "browser");
        assert_eq!(ok.name(), "automation");
    }

    #[test]
    fn feature_name_from_str_round_trip() {
        let parsed: FeatureName = "vm.kvm".parse().unwrap();
        assert_eq!(parsed.as_str(), "vm.kvm");
        assert_eq!(parsed.group(), "vm");
        assert_eq!(parsed.name(), "kvm");
    }

    #[test]
    fn canonical_catalog_has_every_documented_name() {
        // The §6.8 catalog table lists 28 canonical names; verify
        // all 28 are present and the helper returns them all.
        let names: Vec<&str> = canonical::all().iter().map(|n| n.as_str()).collect();
        assert_eq!(names.len(), 28);
        assert!(names.contains(&"operations.program"));
        assert!(names.contains(&"sessions.resume"));
        assert!(names.contains(&"sessions.prompt_snapshot"));
        assert!(names.contains(&"browser.automation"));
        assert!(names.contains(&"messaging.imessage"));
        assert!(names.contains(&"os.linux"));
        assert!(names.contains(&"crypto.secure_enclave"));
    }

    #[test]
    fn feature_descriptor_serde_json() {
        let descriptor = sample_descriptor();
        let json = serde_json::to_string(&descriptor).expect("encode");
        let back: FeatureDescriptor = serde_json::from_str(&json).expect("decode");
        assert_eq!(back, descriptor);

        // Spot-check that the JSON form is the expected snake_case shape.
        assert!(json.contains("\"scope\":\"system_wide\""));
        assert!(json.contains("\"health\":\"available\""));
    }

    #[test]
    fn feature_descriptor_serde_json_every_scope_and_health_variant() {
        // Exhaustively round-trip every variant of FeatureScope and
        // FeatureHealth to satisfy the M8.a "every variant" verifier.
        let variants: Vec<(FeatureScope, FeatureHealth)> = vec![
            (FeatureScope::SystemWide, FeatureHealth::Available),
            (
                FeatureScope::PerSessionAccount { max_concurrent: 4 },
                FeatureHealth::Degraded {
                    reason: "browser headless mode unavailable".to_string(),
                },
            ),
            (
                FeatureScope::Singleton,
                FeatureHealth::Unavailable {
                    reason: "RustDesk service crashed".to_string(),
                },
            ),
        ];
        for (scope, health) in variants {
            let mut descriptor = sample_descriptor();
            descriptor.scope = scope.clone();
            descriptor.health = health.clone();
            let encoded = serde_json::to_string(&descriptor).expect("encode");
            let decoded: FeatureDescriptor = serde_json::from_str(&encoded).expect("decode");
            assert_eq!(decoded, descriptor);
            // Byte identity on a second pass (canonical form is stable).
            let reencoded = serde_json::to_string(&decoded).expect("encode");
            assert_eq!(reencoded, encoded);
        }
    }

    #[test]
    fn feature_set_hash_deterministic_order_independence() {
        let a = sample_descriptor();
        let mut b = sample_descriptor();
        b.name = FeatureName::new("vm.kvm").unwrap();
        b.attributes.clear();
        b.attributes.insert("nested_virt".to_string(), json!(true));
        b.attributes.insert("kernel_min".to_string(), json!("5.10"));

        let h1 = feature_set_hash(&[a.clone(), b.clone()]);
        let h2 = feature_set_hash(&[b, a]);
        assert_eq!(h1, h2, "feature_set_hash must be order-independent");
    }

    #[test]
    fn feature_set_hash_attribute_key_order_independence() {
        // Two descriptors with the same attribute keys/values but
        // inserted in different order produce the same hash. Because
        // we store attributes in a BTreeMap, in-memory order is
        // already canonical; this test guards against future refactors
        // that swap BTreeMap for a preserve-order map.
        let mut a = sample_descriptor();
        a.attributes.clear();
        a.attributes.insert("engines".to_string(), json!(["chromium"]));
        a.attributes.insert("headed".to_string(), json!(true));
        a.attributes.insert("cdp_screencast".to_string(), json!(false));

        let mut b = sample_descriptor();
        b.attributes.clear();
        b.attributes.insert("headed".to_string(), json!(true));
        b.attributes.insert("cdp_screencast".to_string(), json!(false));
        b.attributes.insert("engines".to_string(), json!(["chromium"]));

        assert_eq!(feature_set_hash(&[a]), feature_set_hash(&[b]));
    }

    #[test]
    fn feature_set_hash_changes_when_content_changes() {
        let a = sample_descriptor();
        let mut b = a.clone();
        b.version = "1.3.0".to_string();
        assert_ne!(feature_set_hash(&[a]), feature_set_hash(&[b]));
    }

    #[test]
    fn required_feature_matches_contains() {
        let descriptor = sample_descriptor();

        let req_ok = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::Contains {
                key: "engines".to_string(),
                value: json!("chromium"),
            }],
            scope_required: None,
        };
        assert!(req_ok.matches(&descriptor));

        let req_miss = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::Contains {
                key: "engines".to_string(),
                value: json!("webkit"),
            }],
            scope_required: None,
        };
        assert!(!req_miss.matches(&descriptor));
    }

    #[test]
    fn required_feature_matches_equals_and_one_of() {
        let descriptor = sample_descriptor();
        let eq_ok = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::Equals {
                key: "headed".to_string(),
                value: json!(true),
            }],
            scope_required: None,
        };
        assert!(eq_ok.matches(&descriptor));

        let eq_miss = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::Equals {
                key: "headed".to_string(),
                value: json!(false),
            }],
            scope_required: None,
        };
        assert!(!eq_miss.matches(&descriptor));

        let one_of_ok = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::OneOf {
                key: "headed".to_string(),
                values: vec![json!(true), json!(false)],
            }],
            scope_required: None,
        };
        assert!(one_of_ok.matches(&descriptor));

        let one_of_miss = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![AttributeConstraint::OneOf {
                key: "headed".to_string(),
                values: vec![json!("yes"), json!("no")],
            }],
            scope_required: None,
        };
        assert!(!one_of_miss.matches(&descriptor));
    }

    #[test]
    fn required_feature_matches_version_req() {
        let mut descriptor = sample_descriptor();
        descriptor.version = "1.2.0".to_string();

        let ok = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=1.0").unwrap(),
            attribute_constraints: vec![],
            scope_required: None,
        };
        assert!(ok.matches(&descriptor));

        let too_new = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::parse(">=2.0").unwrap(),
            attribute_constraints: vec![],
            scope_required: None,
        };
        assert!(!too_new.matches(&descriptor));
    }

    #[test]
    fn required_feature_matches_scope() {
        let mut descriptor = sample_descriptor();
        descriptor.scope = FeatureScope::PerSessionAccount { max_concurrent: 4 };

        let acceptable = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::STAR,
            attribute_constraints: vec![],
            scope_required: Some(FeatureScope::PerSessionAccount { max_concurrent: 2 }),
        };
        assert!(
            acceptable.matches(&descriptor),
            "candidate with higher capacity should satisfy a smaller-cap requirement"
        );

        let too_small = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::STAR,
            attribute_constraints: vec![],
            scope_required: Some(FeatureScope::PerSessionAccount { max_concurrent: 8 }),
        };
        assert!(!too_small.matches(&descriptor));

        let wrong_shape = RequiredFeature {
            name: FeatureName::new("browser.automation").unwrap(),
            version_req: semver::VersionReq::STAR,
            attribute_constraints: vec![],
            scope_required: Some(FeatureScope::SystemWide),
        };
        assert!(!wrong_shape.matches(&descriptor));
    }

    #[test]
    fn required_feature_rejects_wrong_name() {
        let descriptor = sample_descriptor();
        let req = RequiredFeature {
            name: FeatureName::new("vm.kvm").unwrap(),
            version_req: semver::VersionReq::STAR,
            attribute_constraints: vec![],
            scope_required: None,
        };
        assert!(!req.matches(&descriptor));
    }

    // -----------------------------------------------------------------
    // M19: the short wire form a plan writes
    // -----------------------------------------------------------------

    /// `{ "feature": "os.windows" }` deserializes into the SAME type the
    /// matcher already takes, with no requirement lost.
    ///
    /// The alternative would have been a second requirement type for the SDK,
    /// which would eventually grow a second matcher — and a second matcher that
    /// disagreed about `version_req` or `attribute_constraints` would disagree
    /// in the direction that PLACES work rather than refusing it.
    #[test]
    fn the_short_sdk_form_normalizes_into_the_one_required_feature_type() {
        let required: RequiredFeature =
            serde_json::from_value(serde_json::json!({ "feature": "os.windows" }))
                .expect("the short form parses");
        assert_eq!(required.name.as_str(), "os.windows");
        assert_eq!(required.version_req, semver::VersionReq::STAR);
        assert!(required.attribute_constraints.is_empty());

        let windows = FeatureDescriptor {
            name: FeatureName::new("os.windows").unwrap(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        };
        assert!(required.matches(&windows));
    }

    /// `attributes` is sugar for equality constraints, and the constraint is
    /// REALLY enforced — a descriptor that does not carry it is rejected.
    ///
    /// This is the half that matters: sugar that parsed but did not constrain
    /// would place a desktop-automation node on a headless host while the plan
    /// said it could not.
    #[test]
    fn the_attributes_shorthand_produces_a_constraint_that_actually_refuses() {
        let required: RequiredFeature = serde_json::from_value(serde_json::json!({
            "feature": "desktop.automation",
            "attributes": { "os": "windows" },
        }))
        .expect("the short form parses");
        assert_eq!(
            required.attribute_constraints,
            vec![AttributeConstraint::Equals {
                key: "os".to_string(),
                value: serde_json::json!("windows"),
            }]
        );

        let mut on_windows = BTreeMap::new();
        on_windows.insert("os".to_string(), serde_json::json!("windows"));
        let mut on_linux = BTreeMap::new();
        on_linux.insert("os".to_string(), serde_json::json!("linux-wayland"));
        let descriptor = |attributes: BTreeMap<String, serde_json::Value>| FeatureDescriptor {
            name: FeatureName::new("desktop.automation").unwrap(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        };
        assert!(required.matches(&descriptor(on_windows)));
        assert!(
            !required.matches(&descriptor(on_linux)),
            "the attributes shorthand must CONSTRAIN, not merely parse"
        );
    }

    /// The explicit form the AMPA manifests and `placement-dryrun` already send
    /// is unchanged, and `Serialize` still emits it.
    #[test]
    fn the_explicit_wire_form_still_round_trips() {
        let wire = serde_json::json!({
            "name": "gpu.cuda",
            "version_req": ">=12.0",
            "attribute_constraints": [{ "equals": { "key": "vendor", "value": "nvidia" } }],
            "scope_required": null,
        });
        let required: RequiredFeature =
            serde_json::from_value(wire.clone()).expect("the explicit form parses");
        assert_eq!(required.name.as_str(), "gpu.cuda");
        assert_eq!(required.version_req.to_string(), ">=12.0");
        assert_eq!(required.attribute_constraints.len(), 1);
        let round_tripped: RequiredFeature =
            serde_json::from_value(serde_json::to_value(&required).unwrap()).unwrap();
        assert_eq!(round_tripped, required);
    }

    /// A misspelled key is REFUSED, not silently dropped.
    ///
    /// `{"feature": "os.windows", "attribute": {...}}` (singular) that parsed as
    /// an unconstrained `os.windows` would place the work on a host the plan
    /// meant to exclude — the exact failure `requires` exists to prevent, in
    /// the exact direction that places work.
    #[test]
    fn a_misspelled_requirement_key_is_refused_rather_than_silently_dropped() {
        let result: Result<RequiredFeature, _> = serde_json::from_value(serde_json::json!({
            "feature": "desktop.automation",
            "attribute": { "os": "windows" },
        }));
        assert!(
            result.is_err(),
            "an unknown key must not parse into a weaker requirement"
        );
    }
}

// ---------------------------------------------------------------------
// Capability vocabulary (agentic-UX M9)
// ---------------------------------------------------------------------

/// The vocabulary an *agent* matches an executor against.
///
/// §6.8's [`FeatureDescriptor`] list is the executor's own vocabulary:
/// namespaced names, a version, an attribute bag and a health. That is the
/// right shape for the placement matcher and the wrong shape for "can I ask
/// this machine for a `cow-overlay` workspace?", because the answer is spread
/// across several feature names and a caller would have to know which.
///
/// This module is the one place that translates between the two. It lives in
/// `ah-domain-types` rather than in either consumer because *both* ends read
/// it: the REST server projects an executor's advertised features into the
/// discovery shape with it, and `ah-executor-features`' requirement matcher
/// decides a refusal with it. Two copies of the mapping would let the fleet
/// view and the refusal disagree about what an executor can do, which is the
/// confusion M9 exists to remove.
pub mod capability_vocabulary {
    use super::{FeatureDescriptor, FeatureHealth};

    /// The group prefix snapshot-provider features live under
    /// (`snapshot.zfs`, `snapshot.btrfs`, …).
    ///
    /// Deliberately **not** in [`super::canonical`]: the §6.8 catalog table
    /// is a published list of 25 names and growing it is a specification
    /// change, while the manifest already supports executor-specific names
    /// (an unknown manifest feature is appended). A deployment advertises its
    /// snapshot providers through the manifest today; promoting them to the
    /// canonical catalog is `Executor-Enrollment.md`'s decision, not this
    /// milestone's.
    pub const SNAPSHOT_GROUP: &str = "snapshot";

    /// Snapshot providers that can serve a copy-on-write overlay working
    /// copy, in preference order.
    ///
    /// Read off the providers that implement it rather than guessed: `zfs`
    /// and `btrfs` are the two CoW filesystems
    /// `specs/FS-Snapshots/FS-Snapshots-Overview.md` names for Linux, and
    /// `agentharborfs` is Agent Harbor's own user-space provider. `git` and
    /// `copy` cannot: a git worktree is a checkout and a copy is a copy.
    pub const COW_OVERLAY_PROVIDERS: &[&str] = &["zfs", "btrfs", "agentharborfs"];

    /// Container runtimes that make the `devcontainer` sandbox reachable.
    pub const DEVCONTAINER_FEATURES: &[&str] = &["container.docker", "container.podman"];

    /// Hypervisors that make the `vm` sandbox reachable.
    pub const VM_SANDBOX_FEATURES: &[&str] =
        &["vm.kvm", "vm.apple_virtualization", "vm.hyperv", "vm.wsl2"];

    /// Operating systems with a local (process-level) sandbox implementation.
    pub const LOCAL_SANDBOX_OPERATING_SYSTEMS: &[&str] = &["linux", "macos"];

    /// Is this feature usable right now?
    ///
    /// `Degraded` counts as usable — it is a working feature with a caveat —
    /// while `Unavailable` does not. A capability list that advertised an
    /// unavailable provider would send a caller to a refusal it could have
    /// been spared, which is the whole point of advertising capabilities.
    #[must_use]
    pub fn is_usable(feature: &FeatureDescriptor) -> bool {
        !matches!(feature.health, FeatureHealth::Unavailable { .. })
    }

    /// The snapshot providers this feature set advertises as usable, by their
    /// bare provider name (`zfs`, not `snapshot.zfs`), sorted and deduplicated.
    ///
    /// The bare name is what the CLI's `--fs-snapshots` and
    /// `WorkspacePrepareOutput::provider` already spell, so a caller matches
    /// the discovery output against the flag it is about to pass rather than
    /// against a namespace it has to strip.
    #[must_use]
    pub fn snapshot_providers(features: &[FeatureDescriptor]) -> Vec<String> {
        let mut providers: Vec<String> = features
            .iter()
            .filter(|feature| feature.name.group() == SNAPSHOT_GROUP)
            .filter(|feature| is_usable(feature))
            .map(|feature| feature.name.name().to_string())
            .collect();
        providers.sort();
        providers.dedup();
        providers
    }

    /// The group the always-emitted operating-system feature lives under
    /// (`os.linux`, `os.macos`, `os.windows`; §6.8 catalog, "Always emitted
    /// (one per executor)").
    pub const OS_GROUP: &str = "os";

    /// The usable `os.*` feature of this feature set, if any.
    fn usable_os_feature(features: &[FeatureDescriptor]) -> Option<&FeatureDescriptor> {
        features
            .iter()
            .filter(|feature| feature.name.group() == OS_GROUP)
            .filter(|feature| is_usable(feature))
            .min_by(|a, b| a.name.as_str().cmp(b.name.as_str()))
    }

    /// The operating system this feature set advertises (`linux` for a usable
    /// `os.linux`), or `None` when it advertises no usable `os.*` feature.
    ///
    /// This is the durable evidence of an enrolled executor's platform: the
    /// access point persists the feature inventory a `Hello` carries, and not
    /// its display labels. An advertised-but-unavailable OS feature yields
    /// `None`, the same answer the matcher gives a requirement on it.
    #[must_use]
    pub fn operating_system(features: &[FeatureDescriptor]) -> Option<String> {
        usable_os_feature(features).map(|feature| feature.name.name().to_string())
    }

    /// The CPU architecture the usable `os.*` feature reports in its `arch`
    /// attribute (the executor's `std::env::consts::ARCH`), if any.
    #[must_use]
    pub fn architecture(features: &[FeatureDescriptor]) -> Option<String> {
        usable_os_feature(features)
            .and_then(|feature| feature.attributes.get("arch"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|arch| !arch.is_empty())
            .map(str::to_string)
    }

    /// The sandbox profiles a session on this executor could select.
    ///
    /// `os` is `None` when the server holds no durable evidence of the
    /// executor's platform, and then `local` is **absent** rather than
    /// guessed: the local sandbox is a per-OS implementation, so claiming it
    /// for a machine whose OS is unknown is exactly the prose-shaped answer
    /// M9 refuses to emit.
    ///
    /// `disabled` is unconditional, because running without a sandbox needs
    /// nothing from the host.
    #[must_use]
    pub fn sandbox_profiles(os: Option<&str>, features: &[FeatureDescriptor]) -> Vec<String> {
        let advertises = |names: &[&str]| {
            features
                .iter()
                .any(|feature| names.contains(&feature.name.as_str()) && is_usable(feature))
        };
        let mut profiles = vec!["disabled".to_string()];
        if os.is_some_and(|os| LOCAL_SANDBOX_OPERATING_SYSTEMS.contains(&os)) {
            profiles.push("local".to_string());
        }
        if advertises(DEVCONTAINER_FEATURES) {
            profiles.push("devcontainer".to_string());
        }
        if advertises(VM_SANDBOX_FEATURES) {
            profiles.push("vm".to_string());
        }
        profiles.sort();
        profiles
    }
}

/// Whether the account an executor runs agent sessions as can become root:
/// the informational exposure label of Executor-Enrollment §3.1.1 ("Identity
/// domains") and §6.8 (`session.root_access`).
///
/// An agent session that can become root on its executor can read the
/// executor's SVID key, so on a personal, BYO or operator host (where the
/// session and the identity share one operating system) the label says
/// whether the agents there can act with the executor's identity. For such
/// an executor it is **informational only**: no placement rule reads it, and
/// nothing is refused because of it (owner decision, 2026-10-26). Placement
/// reads it only for a managed-class executor, whose issuance the platform
/// minted (Executor-Enrollment §3.1.1, K2, decision D4; Batch K2b).
///
/// The executor reports it in its `Hello`, as the non-canonical feature
/// [`session_root::FEATURE`] that the enrollment daemon appends after its
/// probes and the manifest merge (so a manifest cannot rewrite it). Carrying
/// it in the feature inventory keeps the wire backward compatible in both
/// directions and gets it persisted with the rest of the inventory
/// (`executor_features`), which is what the executor listing reads. An
/// executor that predates the label advertises no such feature and is read
/// as [`session_root::SessionRootAccess::Unknown`]
/// ([`session_root::SessionRootReport::from_features`]).
pub mod session_root {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Serialize};

    use super::{FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope};

    /// The feature name the label travels under.
    pub const FEATURE: &str = "session.root_access";
    /// The version of [`FEATURE`]'s attribute schema.
    pub const VERSION: &str = "1.0.0";
    /// The attribute carrying [`SessionRootAccess`].
    pub const ACCESS_ATTRIBUTE: &str = "access";
    /// The attribute naming the session account the probe examined.
    pub const ACCOUNT_ATTRIBUTE: &str = "account";
    /// The attribute naming how the account gains root (`sudo`, `doas`,
    /// `uid0`, `administrators`).
    pub const VIA_ATTRIBUTE: &str = "via";
    /// The attribute carrying the probe's one-line explanation.
    pub const DETAIL_ATTRIBUTE: &str = "detail";

    /// Can the session account become root (or Administrator) without a
    /// credential it does not hold?
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
    pub enum SessionRootAccess {
        /// It can: passwordless `sudo` or `doas` to root for any command,
        /// uid 0, or membership of the local Administrators group.
        Yes,
        /// The probe ran and found no such path: `sudo`/`doas` absent, not
        /// permitted, or asking for a password.
        No,
        /// Not known: the executor predates the label, the session account
        /// is decided per request, or the probe could not answer (a narrower
        /// passwordless rule, a probe it may not run). Any value a later
        /// version adds also reads as unknown here.
        #[default]
        #[serde(other)]
        Unknown,
    }

    impl SessionRootAccess {
        /// The wire spelling (`yes`, `no`, `unknown`).
        pub fn as_str(self) -> &'static str {
            match self {
                SessionRootAccess::Yes => "yes",
                SessionRootAccess::No => "no",
                SessionRootAccess::Unknown => "unknown",
            }
        }

        fn parse(value: &str) -> Self {
            match value {
                "yes" => SessionRootAccess::Yes,
                "no" => SessionRootAccess::No,
                _ => SessionRootAccess::Unknown,
            }
        }
    }

    /// What an executor reports about its session account's root access.
    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
    pub struct SessionRootReport {
        /// The verdict.
        #[serde(default)]
        pub access: SessionRootAccess,
        /// The session account the probe examined, when one was resolved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub account: Option<String>,
        /// How the account gains root, when it can (`sudo`, `doas`, `uid0`,
        /// `administrators`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub via: Option<String>,
        /// The probe's one-line explanation of its verdict.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub detail: Option<String>,
    }

    impl SessionRootReport {
        /// An unknown verdict, explained.
        pub fn unknown(account: Option<String>, detail: impl Into<String>) -> Self {
            Self {
                access: SessionRootAccess::Unknown,
                account,
                via: None,
                detail: Some(detail.into()),
            }
        }

        /// The [`FEATURE`] descriptor an executor advertises in its `Hello`.
        /// Always `Available` and system-wide: the feature carries a fact,
        /// not a capability, so its health never varies.
        pub fn to_feature(&self) -> FeatureDescriptor {
            let mut attributes = BTreeMap::from([(
                ACCESS_ATTRIBUTE.to_string(),
                serde_json::Value::String(self.access.as_str().to_string()),
            )]);
            for (key, value) in [
                (ACCOUNT_ATTRIBUTE, &self.account),
                (VIA_ATTRIBUTE, &self.via),
                (DETAIL_ATTRIBUTE, &self.detail),
            ] {
                if let Some(value) = value {
                    attributes.insert(key.to_string(), serde_json::Value::String(value.clone()));
                }
            }
            FeatureDescriptor {
                name: FeatureName(FEATURE.to_string()),
                version: VERSION.to_string(),
                attributes,
                scope: FeatureScope::SystemWide,
                health: FeatureHealth::Available,
            }
        }

        /// The report an executor's advertised `features` carry: the
        /// [`FEATURE`] entry's attributes, or [`SessionRootAccess::Unknown`]
        /// when it advertises none (an executor that predates the label).
        pub fn from_features(features: &[FeatureDescriptor]) -> Self {
            let Some(feature) = features.iter().find(|f| f.name.as_str() == FEATURE) else {
                return Self::default();
            };
            let text = |key: &str| {
                feature
                    .attributes
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            Self {
                access: text(ACCESS_ATTRIBUTE)
                    .map(|value| SessionRootAccess::parse(&value))
                    .unwrap_or_default(),
                account: text(ACCOUNT_ATTRIBUTE),
                via: text(VIA_ATTRIBUTE),
                detail: text(DETAIL_ATTRIBUTE),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The report survives the feature encoding, and an executor that
        /// advertises nothing (it predates the label) reads as unknown.
        #[test]
        fn the_report_round_trips_through_the_feature_and_absence_is_unknown() {
            let report = SessionRootReport {
                access: SessionRootAccess::Yes,
                account: Some("agent".to_string()),
                via: Some("sudo".to_string()),
                detail: Some("(ALL) NOPASSWD: ALL".to_string()),
            };
            let feature = report.to_feature();
            assert_eq!(feature.name.as_str(), FEATURE);
            assert!(FeatureName::new(FEATURE).is_ok(), "a valid feature name");
            assert_eq!(SessionRootReport::from_features(&[feature]), report);
            assert_eq!(
                SessionRootReport::from_features(&[]).access,
                SessionRootAccess::Unknown
            );
        }

        /// A value a later version adds reads as unknown rather than failing
        /// the whole message: the label is informational.
        #[test]
        fn an_unrecognised_verdict_reads_as_unknown() {
            let parsed: SessionRootAccess =
                serde_json::from_str("\"via_a_future_mechanism\"").expect("tolerated");
            assert_eq!(parsed, SessionRootAccess::Unknown);
            let mut feature = SessionRootReport::default().to_feature();
            feature.attributes.insert(
                ACCESS_ATTRIBUTE.to_string(),
                serde_json::Value::String("maybe".to_string()),
            );
            assert_eq!(
                SessionRootReport::from_features(&[feature]).access,
                SessionRootAccess::Unknown
            );
        }
    }
}

/// How an executor runs its agent sessions: each in a guest VM of its own, or
/// on the host's own operating system (Executor-Enrollment §3.1.1, K2,
/// decisions D2 and D4).
///
/// A managed host keeps the executor's identity on the host and runs every
/// session in a per-session guest, so root inside a session reaches nothing
/// but that session. Whether a host does so is the host's own claim, carried
/// in its `Hello` as the non-canonical feature [`session_shape::FEATURE`], and
/// it is **trusted only from a managed-class issuance** (D4): placement reads
/// it only for a managed-class executor, and nothing else on the server reads
/// it. The gateway persists every executor's `Hello` as reported; on a
/// personal, BYO or operator host the feature means nothing.
///
/// An executor that advertises no such feature runs its sessions on the host
/// ([`session_shape::SessionShape::Bare`]): the fail-closed reading, and the
/// truth for every executor until the guest-session runtime exists (K2c).
pub mod session_shape {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Serialize};

    use super::{FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope};

    /// The feature name the shape travels under.
    pub const FEATURE: &str = "session.shape";
    /// The version of [`FEATURE`]'s attribute schema.
    pub const VERSION: &str = "1.0.0";
    /// The attribute carrying [`SessionShape`].
    pub const SHAPE_ATTRIBUTE: &str = "shape";

    /// Where an executor runs each agent session.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
    pub enum SessionShape {
        /// Every session runs in a guest VM of its own (a QEMU/KVM guest or a
        /// microVM, D1) that shares no credential namespace with the host.
        Guest,
        /// Sessions run on the host's own operating system, under the session
        /// account (Executor-Enrollment §2.3.3). Also what an executor that
        /// reports no shape, or a shape this server does not know, reads as.
        #[default]
        #[serde(other)]
        Bare,
    }

    impl SessionShape {
        /// The wire spelling (`guest`, `bare`).
        pub fn as_str(self) -> &'static str {
            match self {
                SessionShape::Guest => "guest",
                SessionShape::Bare => "bare",
            }
        }

        /// The [`FEATURE`] descriptor an executor advertises in its `Hello`.
        /// Always `Available` and system-wide: it carries a fact, not a
        /// capability.
        pub fn to_feature(self) -> FeatureDescriptor {
            FeatureDescriptor {
                name: FeatureName(FEATURE.to_string()),
                version: VERSION.to_string(),
                attributes: BTreeMap::from([(
                    SHAPE_ATTRIBUTE.to_string(),
                    serde_json::Value::String(self.as_str().to_string()),
                )]),
                scope: FeatureScope::SystemWide,
                health: FeatureHealth::Available,
            }
        }

        /// The shape an executor's advertised `features` report:
        /// [`SessionShape::Guest`] only when the [`FEATURE`] entry says
        /// exactly `guest`; [`SessionShape::Bare`] otherwise, including when
        /// it advertises no such feature.
        pub fn from_features(features: &[FeatureDescriptor]) -> Self {
            let guest = features.iter().any(|feature| {
                feature.name.as_str() == FEATURE
                    && feature.attributes.get(SHAPE_ATTRIBUTE).and_then(serde_json::Value::as_str)
                        == Some(SessionShape::Guest.as_str())
            });
            if guest {
                SessionShape::Guest
            } else {
                SessionShape::Bare
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The shape survives the feature encoding; absence and an unknown
        /// value read as bare, the fail-closed shape.
        #[test]
        fn the_shape_round_trips_and_anything_else_reads_as_bare() {
            assert_eq!(
                SessionShape::from_features(&[SessionShape::Guest.to_feature()]),
                SessionShape::Guest
            );
            assert_eq!(
                SessionShape::from_features(&[SessionShape::Bare.to_feature()]),
                SessionShape::Bare
            );
            assert_eq!(SessionShape::from_features(&[]), SessionShape::Bare);
            let mut odd = SessionShape::Guest.to_feature();
            odd.attributes.insert(
                SHAPE_ATTRIBUTE.to_string(),
                serde_json::Value::String("Guest ".to_string()),
            );
            assert_eq!(SessionShape::from_features(&[odd]), SessionShape::Bare);
            assert!(FeatureName::new(FEATURE).is_ok(), "a valid feature name");
            let parsed: SessionShape =
                serde_json::from_str("\"a_future_shape\"").expect("tolerated");
            assert_eq!(parsed, SessionShape::Bare);
        }
    }
}
