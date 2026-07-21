// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X6 — the versioned **conformance / mock harness** and the machine-checkable
//! **v1 contract freeze**.
//!
//! This module is the graduation of the T0 schema + golden-packet tiers (X0)
//! into a **published, reusable contract test-kit** that plugin authors run
//! against a pinned contract version. It provides three things:
//!
//! 1. A **frozen v1 baseline** ([`FrozenBaseline`]) — the recorded fingerprints
//!    (SHA-256) of the shared schema and every golden packet, plus the frozen
//!    protocol/interface/extension-point versions. [`recorded_baseline`] loads
//!    the pinned baseline; [`compute_baseline`] recomputes it from the current
//!    tree. When they diverge, the contract surface changed and the freeze test
//!    fails — this is what "v1 is frozen" concretely *means*.
//! 2. A **compatibility checker** ([`check_compatibility`]) that compares two
//!    contract versions and reports whether the candidate is a back-compatible
//!    (additive-only) evolution of the baseline or a **breaking** change. It is
//!    what makes the back-compat guarantee enforceable rather than aspirational.
//! 3. A **host mock + plugin mock** ([`MockHost`] / [`MockPlugin`]) so a plugin
//!    author can validate their producer packets against a contract version with
//!    no running core — the T0 tier, packaged for reuse.
//!
//! The whole *framework* stays behind the off-by-default `experimental.plugins`
//! flag; what X6 freezes is the **contract surface** (the wire schema, the
//! version constants, the golden set), not the feature's enablement.

use crate::messages::{PROTOCOL_MAJOR, PROTOCOL_MINOR};
use crate::schema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Frozen v1 contract surface (the version constants that carry the guarantee).
// ---------------------------------------------------------------------------

/// The frozen v1 protocol major. Breaking changes bump this; every minor within
/// it is additive and back-compatible.
pub const CONTRACT_MAJOR: u32 = PROTOCOL_MAJOR;
/// The highest frozen minor of [`CONTRACT_MAJOR`].
pub const CONTRACT_MINOR: u32 = PROTOCOL_MINOR;

/// The service interfaces frozen at v1, `(name, major)`. Promoted from their
/// `repo-stats`-owned drafts (X4/X5) to host-level shared contracts at X6.
pub const FROZEN_SERVICE_INTERFACES: &[(&str, u32)] = &[("forge.provider", 1), ("ci.provider", 1)];

/// The four extension-point contracts frozen at v1.
pub const FROZEN_EXTENSION_POINTS: &[&str] = &["panel", "inbox-item", "activity-feed", "slot"];

/// The documented back-compatibility guarantee for the frozen v1 contract
/// surface. This is the machine-embedded copy of the guarantee written up in
/// `specs/Public/Plugin-Framework.md` §"V1 Contract Freeze"; the freeze test
/// asserts the spec carries it too, so code and spec cannot drift apart.
pub const V1_BACKCOMPAT_GUARANTEE: &str = "\
Within protocol major version 1, the Agent Harbor Plugin Framework guarantees \
backward compatibility: a plugin built against any 1.x contract keeps working on \
any host that speaks 1.y. Minor versions are strictly additive — new optional \
message fields, new methods, and new extension-point/service-interface minors \
may be introduced, but no existing field is removed or retyped and no new \
required field is added. Unknown (newer-minor) fields are preserved, never \
rejected, and versions negotiate down to the highest common minor. A change that \
would break this promise requires a new major version.";

// ---------------------------------------------------------------------------
// Locating the frozen artifacts.
// ---------------------------------------------------------------------------

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The directory holding the shared golden protocol packets.
pub fn goldens_dir() -> PathBuf {
    manifest_dir().join("fixtures/goldens")
}

/// The path of the pinned v1 baseline fingerprint file.
pub fn baseline_path() -> PathBuf {
    manifest_dir().join("fixtures/v1-baseline/contract-v1.json")
}

/// SHA-256 of some bytes, as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

/// The raw bytes of a golden packet file (used for byte-exact fingerprinting).
fn golden_raw(name: &str) -> Vec<u8> {
    let path = goldens_dir().join(format!("{name}.json"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read golden {}: {e}", path.display()))
}

/// Every golden packet file stem in the fixtures directory, sorted.
pub fn golden_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(goldens_dir())
        .expect("read goldens dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

/// Load every golden packet, parsed, keyed by name.
pub fn load_goldens() -> BTreeMap<String, Value> {
    golden_names()
        .into_iter()
        .map(|name| {
            let text = String::from_utf8(golden_raw(&name)).expect("golden is utf8");
            let v: Value =
                serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse golden {name}: {e}"));
            (name, v)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The frozen baseline: a recorded fingerprint of the whole contract surface.
// ---------------------------------------------------------------------------

/// The recorded fingerprint of a frozen contract version. Byte-exact hashes of
/// the schema and each golden are what make the freeze *machine-checkable*: any
/// edit to the wire contract changes a hash and trips the freeze test, forcing a
/// deliberate version decision instead of a silent drift.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrozenBaseline {
    /// The frozen `major.minor` protocol version, e.g. `"1.0"`.
    pub protocol: String,
    /// Frozen service interfaces: name → frozen major (as a string).
    pub interfaces: BTreeMap<String, String>,
    /// The frozen extension-point catalog.
    pub extension_points: Vec<String>,
    /// SHA-256 of the shared JSON Schema text.
    pub schema_sha256: String,
    /// SHA-256 of each golden packet, keyed by name.
    pub goldens: BTreeMap<String, String>,
}

/// Recompute the baseline fingerprint from the current tree.
pub fn compute_baseline() -> FrozenBaseline {
    let interfaces = FROZEN_SERVICE_INTERFACES
        .iter()
        .map(|(name, major)| (name.to_string(), major.to_string()))
        .collect();
    let goldens = golden_names()
        .into_iter()
        .map(|name| {
            let hash = sha256_hex(&golden_raw(&name));
            (name, hash)
        })
        .collect();
    FrozenBaseline {
        protocol: format!("{CONTRACT_MAJOR}.{CONTRACT_MINOR}"),
        interfaces,
        extension_points: FROZEN_EXTENSION_POINTS.iter().map(|s| s.to_string()).collect(),
        schema_sha256: sha256_hex(schema::SCHEMA_JSON.as_bytes()),
        goldens,
    }
}

/// Load the pinned v1 baseline. When `BLESS_GOLDENS` is set and the file is
/// missing/stale, (re)writes it — the deliberate act of freezing (or re-freezing
/// after an intended, reviewed contract change).
pub fn recorded_baseline() -> FrozenBaseline {
    let path = baseline_path();
    if std::env::var("BLESS_GOLDENS").is_ok() {
        let current = compute_baseline();
        std::fs::create_dir_all(path.parent().unwrap()).ok();
        let pretty = serde_json::to_string_pretty(&current).expect("serialize baseline");
        std::fs::write(&path, format!("{pretty}\n")).expect("write blessed baseline");
        return current;
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "read v1 baseline {}: {e} (run with BLESS_GOLDENS=1 to create)",
            path.display()
        )
    });
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse v1 baseline: {e}"))
}

// ---------------------------------------------------------------------------
// Compatibility checker: additive (compatible) vs breaking, between two versions.
// ---------------------------------------------------------------------------

/// The class of a detected breaking change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakKind {
    /// A message/type definition present in the baseline was removed.
    RemovedDefinition,
    /// A property present in the baseline was removed from a definition.
    RemovedProperty,
    /// A field not required in the baseline became required — old producers omit
    /// it, so their packets are now rejected.
    NewRequiredField,
    /// A property's `type` changed — old values may no longer validate.
    ChangedPropertyType,
    /// A pinned baseline golden packet no longer validates under the candidate
    /// schema — the strongest, end-to-end signal of a broken producer contract.
    GoldenRejected,
}

/// A single breaking-change finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakingChange {
    /// Where the break was found (a `$defs` name, or a golden name).
    pub location: String,
    /// The class of break.
    pub kind: BreakKind,
    /// A human-readable explanation.
    pub detail: String,
}

/// The verdict of comparing a candidate contract against a baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    /// The candidate is an additive, back-compatible evolution (a legal new
    /// minor within the same major).
    Compatible,
    /// The candidate breaks the baseline contract and requires a major bump.
    Breaking(Vec<BreakingChange>),
}

impl Compatibility {
    /// Whether this verdict is breaking.
    pub fn is_breaking(&self) -> bool {
        matches!(self, Compatibility::Breaking(_))
    }

    /// The findings (empty when compatible).
    pub fn changes(&self) -> &[BreakingChange] {
        match self {
            Compatibility::Compatible => &[],
            Compatibility::Breaking(c) => c,
        }
    }
}

fn defs(schema: &Value) -> BTreeMap<String, Value> {
    schema
        .get("$defs")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

fn required_set(def: &Value) -> Vec<String> {
    def.get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str()).map(str::to_string).collect())
        .unwrap_or_default()
}

fn properties(def: &Value) -> BTreeMap<String, Value> {
    def.get("properties")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// Compare a candidate contract (its schema) against a frozen baseline (schema +
/// goldens) and decide whether it is a back-compatible additive evolution or a
/// breaking change.
///
/// Two independent, genuine signals are combined:
///
/// - **Structural schema diff.** Adding a new required field, removing a field or
///   whole definition, or retyping a field are all breaking (an existing
///   producer's packets stop validating, or an existing consumer loses a field it
///   reads). Adding a new optional field, a new definition, or a new method is
///   additive — *not* flagged.
/// - **Golden re-validation.** Every pinned baseline golden packet (a real
///   producer packet from the frozen version) must still validate under the
///   candidate schema. A rejected golden is a proven break.
pub fn check_compatibility(
    baseline_schema: &Value,
    baseline_goldens: &BTreeMap<String, Value>,
    candidate_schema: &Value,
) -> Compatibility {
    let mut findings = Vec::new();

    // --- Structural $defs diff ------------------------------------------------
    let base_defs = defs(baseline_schema);
    let cand_defs = defs(candidate_schema);

    for (name, base_def) in &base_defs {
        let Some(cand_def) = cand_defs.get(name) else {
            findings.push(BreakingChange {
                location: name.clone(),
                kind: BreakKind::RemovedDefinition,
                detail: format!("definition `{name}` was removed"),
            });
            continue;
        };

        // A field that becomes required breaks old producers that omit it.
        let base_required = required_set(base_def);
        for req in required_set(cand_def) {
            if !base_required.contains(&req) {
                findings.push(BreakingChange {
                    location: name.clone(),
                    kind: BreakKind::NewRequiredField,
                    detail: format!("`{name}.{req}` became required"),
                });
            }
        }

        // Removed or retyped properties break existing consumers/producers.
        let base_props = properties(base_def);
        let cand_props = properties(cand_def);
        for (prop, base_prop) in &base_props {
            match cand_props.get(prop) {
                None => findings.push(BreakingChange {
                    location: name.clone(),
                    kind: BreakKind::RemovedProperty,
                    detail: format!("property `{name}.{prop}` was removed"),
                }),
                Some(cand_prop) => {
                    let base_ty = base_prop.get("type");
                    let cand_ty = cand_prop.get("type");
                    if base_ty.is_some() && base_ty != cand_ty {
                        findings.push(BreakingChange {
                            location: name.clone(),
                            kind: BreakKind::ChangedPropertyType,
                            detail: format!(
                                "property `{name}.{prop}` type changed {base_ty:?} → {cand_ty:?}"
                            ),
                        });
                    }
                }
            }
        }
    }

    // --- Golden re-validation -------------------------------------------------
    // A frozen producer packet that no longer validates is a proven break.
    match jsonschema::validator_for(candidate_schema) {
        Ok(validator) => {
            for (name, packet) in baseline_goldens {
                if !validator.is_valid(packet) {
                    let errs: Vec<String> =
                        validator.iter_errors(packet).map(|e| e.to_string()).collect();
                    findings.push(BreakingChange {
                        location: name.clone(),
                        kind: BreakKind::GoldenRejected,
                        detail: format!("golden `{name}` no longer validates: {}", errs.join("; ")),
                    });
                }
            }
        }
        Err(e) => findings.push(BreakingChange {
            location: "<schema>".to_string(),
            kind: BreakKind::GoldenRejected,
            detail: format!("candidate schema does not compile: {e}"),
        }),
    }

    if findings.is_empty() {
        Compatibility::Compatible
    } else {
        Compatibility::Breaking(findings)
    }
}

// ---------------------------------------------------------------------------
// Host mock + plugin mock: the reusable T0 kit a plugin author runs.
// ---------------------------------------------------------------------------

/// A mock **host** for a contract version: it validates every packet a plugin
/// produces against that version's schema, exactly as the real core does, with
/// no running core. This is the "host mock" half of the published test-kit.
pub struct MockHost {
    validator: jsonschema::Validator,
}

impl MockHost {
    /// A mock host speaking the current (frozen v1) contract.
    pub fn at_v1() -> Self {
        Self::from_schema(&schema::schema_value())
    }

    /// A mock host speaking an arbitrary contract schema (e.g. a candidate v2).
    pub fn from_schema(schema: &Value) -> Self {
        Self {
            validator: jsonschema::validator_for(schema).expect("mock host schema compiles"),
        }
    }

    /// Whether the host accepts a packet, with validation errors on rejection.
    pub fn accepts(&self, packet: &Value) -> Result<(), Vec<String>> {
        let errs: Vec<String> = self.validator.iter_errors(packet).map(|e| e.to_string()).collect();
        if errs.is_empty() { Ok(()) } else { Err(errs) }
    }
}

/// A mock **plugin**: a set of producer packets to run against a [`MockHost`].
/// The default v1 plugin replays the frozen golden set, so a plugin author has a
/// ready corpus of conformant packets to diff their own producer against.
pub struct MockPlugin {
    packets: Vec<(String, Value)>,
}

impl MockPlugin {
    /// A conformant v1 plugin: every frozen golden packet.
    pub fn conformant_v1() -> Self {
        Self {
            packets: load_goldens().into_iter().collect(),
        }
    }

    /// A plugin from an explicit packet list (name, packet).
    pub fn from_packets(packets: Vec<(String, Value)>) -> Self {
        Self { packets }
    }

    /// The packets this plugin produces.
    pub fn packets(&self) -> &[(String, Value)] {
        &self.packets
    }
}

/// The result of running a plugin mock against a host mock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceReport {
    /// How many packets were checked.
    pub checked: usize,
    /// The packets that failed, `(name, errors)`.
    pub failures: Vec<(String, Vec<String>)>,
}

impl ConformanceReport {
    /// Whether every packet conformed.
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Run every packet a plugin produces through a host mock at some contract
/// version — the T0 conformance tier, packaged for reuse.
pub fn run_conformance(plugin: &MockPlugin, host: &MockHost) -> ConformanceReport {
    let mut failures = Vec::new();
    for (name, packet) in plugin.packets() {
        if let Err(errs) = host.accepts(packet) {
            failures.push((name.clone(), errs));
        }
    }
    ConformanceReport {
        checked: plugin.packets().len(),
        failures,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_roundtrips_and_matches_constants() {
        let b = compute_baseline();
        assert_eq!(b.protocol, "1.0");
        assert_eq!(
            b.interfaces.get("forge.provider").map(String::as_str),
            Some("1")
        );
        assert_eq!(b.extension_points.len(), 4);
        assert!(!b.goldens.is_empty());
        assert_eq!(b.schema_sha256.len(), 64);
    }

    #[test]
    fn mock_host_accepts_conformant_v1_plugin() {
        let report = run_conformance(&MockPlugin::conformant_v1(), &MockHost::at_v1());
        assert!(
            report.passed(),
            "v1 goldens must conform: {:?}",
            report.failures
        );
        assert!(report.checked > 0);
    }

    #[test]
    fn additive_candidate_is_compatible() {
        let base = schema::schema_value();
        let goldens = load_goldens();
        let mut cand = base.clone();
        // Add a NEW OPTIONAL property to an existing def — additive.
        cand["$defs"]["PanelWebFrameParams"]["properties"]["priority"] =
            serde_json::json!({ "type": "number" });
        assert_eq!(
            check_compatibility(&base, &goldens, &cand),
            Compatibility::Compatible
        );
    }

    #[test]
    fn new_required_field_is_breaking() {
        let base = schema::schema_value();
        let goldens = load_goldens();
        let mut cand = base.clone();
        cand["$defs"]["PanelWebFrameParams"]["properties"]["checksum"] =
            serde_json::json!({ "type": "string" });
        cand["$defs"]["PanelWebFrameParams"]["required"] =
            serde_json::json!(["contributionId", "html", "checksum"]);
        let verdict = check_compatibility(&base, &goldens, &cand);
        assert!(verdict.is_breaking());
        assert!(verdict.changes().iter().any(|c| c.kind == BreakKind::NewRequiredField));
        assert!(verdict.changes().iter().any(|c| c.kind == BreakKind::GoldenRejected));
    }
}
