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
use std::collections::{BTreeMap, BTreeSet};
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
/// `specs/Plugin-Framework.md` §"V1 Contract Freeze"; the freeze test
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
    /// The frozen `major.minor` protocol version, e.g. `"1.1"`.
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
    /// A `type` where the baseline had none: values of any other type that the
    /// baseline accepted are now rejected.
    AddedType,
    /// A property with constraints of its own under an object the baseline left
    /// free-form (no `properties`): any value of that name the baseline
    /// accepted may now be rejected.
    AddedTypedProperty,
    /// `items` with constraints where the baseline had none: arrays whose
    /// elements the baseline accepted may now be rejected.
    AddedItems,
    /// An `enum` (or `const`) that drops a value the baseline allowed, or one
    /// where the baseline had none.
    NarrowedEnum,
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

fn required_set(node: &Value) -> Vec<String> {
    node.get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The values a node admits through `enum` or `const` (`const: x` is
/// `enum: [x]`), or `None` when it admits any value.
fn admitted_values(node: &Value) -> Option<Vec<Value>> {
    if let Some(values) = node.get("enum").and_then(Value::as_array) {
        return Some(values.clone());
    }
    node.get("const").map(|v| vec![v.clone()])
}

/// The `params` schema each method's `if`/`then` branch of the root `allOf`
/// selects, keyed by method, with the JSON pointer of that schema.
fn method_params(schema: &Value) -> BTreeMap<String, (String, &Value)> {
    let mut methods = BTreeMap::new();
    for (i, branch) in
        schema.get("allOf").and_then(Value::as_array).into_iter().flatten().enumerate()
    {
        let method = branch.pointer("/if/properties/method/const").and_then(Value::as_str);
        let params = branch.pointer("/then/properties/params");
        if let (Some(method), Some(params)) = (method, params) {
            methods.insert(
                method.to_string(),
                (format!("#/allOf/{i}/then/properties/params"), params),
            );
        }
    }
    methods
}

/// A schema node reached by the walk: the node, its JSON pointer (the identity
/// the walk uses to stop at cycles) and, when a `$ref` led to it, the name of
/// the `$defs` entry it is.
struct Node<'a> {
    value: &'a Value,
    pointer: String,
    def: Option<&'a str>,
}

/// Follows local `$ref`s (`#/...`, JSON Pointer per RFC 6901) from `value` to
/// the schema they name. A chain longer than the bound, or a reference this
/// schema does not hold, leaves the node as it is: the walk then sees no
/// constraint there, and the candidate's compile step reports a dangling one.
/// Keywords beside a `$ref` are not merged; the protocol schema has none.
fn resolve<'a>(schema: &'a Value, mut value: &'a Value, pointer: &str) -> Node<'a> {
    let mut pointer = pointer.to_string();
    let mut def = None;
    for _ in 0..32 {
        let Some(target) = value.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let Some(resolved) = target.strip_prefix('#').and_then(|p| schema.pointer(p)) else {
            break;
        };
        def = target.strip_prefix("#/$defs/").filter(|name| !name.contains('/'));
        value = resolved;
        pointer = target.to_string();
    }
    Node {
        value,
        pointer,
        def,
    }
}

/// The structural half of [`check_compatibility`]: walks the candidate schema
/// beside the baseline and records each constraint the candidate adds at a
/// point where the baseline had none, so a packet the baseline accepted may now
/// be rejected (`specs/Plugin-Framework.md` § V1 Contract Freeze).
struct Walk<'a> {
    base: &'a Value,
    cand: &'a Value,
    /// Node pairs already compared, by pointer, so each shared definition is
    /// compared once and a recursive one terminates.
    visited: BTreeSet<(String, String)>,
    /// Candidate nodes being expanded under a free-form baseline point, so a
    /// recursive definition reached from there terminates.
    expanding: BTreeSet<String>,
    findings: Vec<BreakingChange>,
}

impl<'a> Walk<'a> {
    fn new(base: &'a Value, cand: &'a Value) -> Self {
        Self {
            base,
            cand,
            visited: BTreeSet::new(),
            expanding: BTreeSet::new(),
            findings: Vec::new(),
        }
    }

    fn push(&mut self, location: &str, kind: BreakKind, detail: String) {
        self.findings.push(BreakingChange {
            location: location.to_string(),
            kind,
            detail,
        });
    }

    /// Runs `compare` into a fresh finding list and returns what it found,
    /// leaving the walk's own findings as they were.
    fn collect(&mut self, compare: impl FnOnce(&mut Self)) -> Vec<BreakingChange> {
        let outer = std::mem::take(&mut self.findings);
        compare(self);
        std::mem::replace(&mut self.findings, outer)
    }

    /// Records one finding of `kind` at `location` that sums up `inner`, the
    /// constraints found below it, when there are any.
    fn push_summary(
        &mut self,
        location: &str,
        kind: BreakKind,
        what: &str,
        inner: Vec<BreakingChange>,
    ) {
        if inner.is_empty() {
            return;
        }
        let details: Vec<String> = inner.into_iter().map(|c| c.detail).collect();
        self.push(
            location,
            kind,
            format!("`{location}` {what}: {}", details.join("; ")),
        );
    }

    /// Compares the candidate node at `cand` with the baseline node at `base`,
    /// `None` when the baseline put no constraint at that point (a property of
    /// a free-form object, the elements of an array with no `items`).
    /// `location` names the point in findings: a `$defs` name when both sides
    /// are the same definition, otherwise the path from the last such name.
    fn compare(
        &mut self,
        base: Option<(&'a Value, &str)>,
        cand: (&'a Value, &str),
        location: String,
    ) {
        let c = resolve(self.cand, cand.0, cand.1);
        let b = base.map(|(value, pointer)| resolve(self.base, value, pointer));
        // A boolean candidate: `true` admits everything; `false`, which admits
        // nothing, is not compared here (the protocol schema has none) and is
        // left to the golden re-validation.
        if !c.value.is_object() {
            return;
        }
        let b = match b {
            Some(b) if b.value.is_object() => Some(b),
            // A baseline `false` admitted nothing, so nothing can break.
            Some(b) if b.value == &Value::Bool(false) => return,
            _ => None,
        };
        let location = match (b.as_ref().and_then(|b| b.def), c.def) {
            (Some(bd), Some(cd)) if bd == cd => cd.to_string(),
            _ => location,
        };
        match b {
            Some(b) => {
                if !self.visited.insert((b.pointer.clone(), c.pointer.clone())) {
                    return;
                }
                self.compare_nodes(Some(b.value), c.value, &b.pointer, &c.pointer, &location);
            }
            None => {
                if !self.expanding.insert(c.pointer.clone()) {
                    return;
                }
                self.compare_nodes(None, c.value, "", &c.pointer, &location);
                self.expanding.remove(&c.pointer);
            }
        }
    }

    fn compare_nodes(
        &mut self,
        b: Option<&'a Value>,
        c: &'a Value,
        bp: &str,
        cp: &str,
        location: &str,
    ) {
        // `type`: one where the baseline had none rejects every other type; a
        // changed or dropped one retypes the field for producers and consumers.
        let bt = b.and_then(|b| b.get("type"));
        match (bt, c.get("type")) {
            (None, Some(ct)) => self.push(
                location,
                BreakKind::AddedType,
                format!("`{location}` gained `type` {ct} where the baseline had none"),
            ),
            (Some(bt), ct) if Some(bt) != ct => self.push(
                location,
                BreakKind::ChangedPropertyType,
                format!("property `{location}` type changed {bt:?} → {ct:?}"),
            ),
            _ => {}
        }

        // `enum` / `const`: a value the baseline admitted must stay admitted.
        if let Some(cv) = admitted_values(c) {
            match b.and_then(admitted_values) {
                None => self.push(
                    location,
                    BreakKind::NarrowedEnum,
                    format!(
                        "`{location}` gained an `enum` {} where the baseline admitted any value",
                        Value::Array(cv)
                    ),
                ),
                Some(bv) => {
                    let dropped: Vec<Value> = bv.into_iter().filter(|v| !cv.contains(v)).collect();
                    if !dropped.is_empty() {
                        self.push(
                            location,
                            BreakKind::NarrowedEnum,
                            format!(
                                "`{location}` enum no longer admits {}",
                                Value::Array(dropped)
                            ),
                        );
                    }
                }
            }
        }

        // `required`: old producers omit a field that was optional.
        let base_required = b.map(required_set).unwrap_or_default();
        for req in required_set(c) {
            if !base_required.contains(&req) {
                self.push(
                    location,
                    BreakKind::NewRequiredField,
                    format!("`{location}.{req}` became required"),
                );
            }
        }

        // `properties`.
        let cand_props = c.get("properties").and_then(Value::as_object);
        match b.and_then(|b| b.get("properties")).and_then(Value::as_object) {
            // The baseline listed its fields: each must survive and stay
            // compatible; a new one is an optional field, which is additive.
            Some(base_props) => {
                for (prop, base_prop) in base_props {
                    let at = format!("{location}.{prop}");
                    match cand_props.and_then(|props| props.get(prop)) {
                        None => self.push(
                            location,
                            BreakKind::RemovedProperty,
                            format!("property `{at}` was removed"),
                        ),
                        Some(cand_prop) => self.compare(
                            Some((base_prop, &format!("{bp}/properties/{prop}"))),
                            (cand_prop, &format!("{cp}/properties/{prop}")),
                            at,
                        ),
                    }
                }
            }
            // The baseline left this object free-form: a property it now
            // constrains may reject a value the baseline accepted. Unknown
            // properties were checked against `additionalProperties`, if any.
            None => {
                let base_extra = b.and_then(|b| b.get("additionalProperties"));
                if base_extra == Some(&Value::Bool(false)) {
                    // The baseline rejected every property it did not list.
                } else {
                    let base_extra = base_extra.filter(|v| v.is_object());
                    for (prop, cand_prop) in cand_props.into_iter().flatten() {
                        let at = format!("{location}.{prop}");
                        let cpp = format!("{cp}/properties/{prop}");
                        let bap = format!("{bp}/additionalProperties");
                        let inner = self.collect(|w| {
                            w.compare(
                                base_extra.map(|v| (v, bap.as_str())),
                                (cand_prop, &cpp),
                                at.clone(),
                            )
                        });
                        let what = format!(
                            "was added with constraints where the baseline left `{location}` free-form"
                        );
                        self.push_summary(&at, BreakKind::AddedTypedProperty, &what, inner);
                    }
                }
            }
        }

        // `items`.
        if let Some(cand_items) = c.get("items") {
            let at = format!("{location}[]");
            let cip = format!("{cp}/items");
            match b.and_then(|b| b.get("items")) {
                Some(base_items) => {
                    let bip = format!("{bp}/items");
                    self.compare(Some((base_items, &bip)), (cand_items, &cip), at);
                }
                None => {
                    let inner = self.collect(|w| w.compare(None, (cand_items, &cip), at.clone()));
                    self.push_summary(
                        &at,
                        BreakKind::AddedItems,
                        "gained `items` where the baseline had none",
                        inner,
                    );
                }
            }
        }
    }
}

/// Compare a candidate contract (its schema) against a frozen baseline (schema +
/// goldens) and decide whether it is a back-compatible additive evolution or a
/// breaking change.
///
/// Two independent, genuine signals are combined:
///
/// - **Structural walk.** The candidate is walked beside the baseline from the
///   root and from each method's `params`, following `$ref`s, and then over every
///   baseline `$defs` entry, so a constraint the candidate adds below a property
///   the baseline left free-form, or inside a definition only the candidate
///   references, is found. Breaking: removing a definition or a listed property,
///   retyping one, a new `required` field, a `type` or `items` where the baseline
///   had none ([`BreakKind::AddedType`], [`BreakKind::AddedItems`]), a property
///   with constraints of its own under an object the baseline left free-form (no
///   `properties`: [`BreakKind::AddedTypedProperty`]) and a narrowed `enum` or
///   `const` ([`BreakKind::NarrowedEnum`]) — an existing producer's packets stop
///   validating, or an existing consumer loses a field it reads. Additive, *not*
///   flagged: a new optional field on an object that already listed its fields,
///   a widened `enum`, a new definition, a new method
///   (`specs/Plugin-Framework.md` § V1 Contract Freeze). Other keywords
///   (`minimum`, `maxLength`, `additionalProperties`, `pattern`, …) are not
///   compared; the golden re-validation below is the backstop for them.
/// - **Golden re-validation.** Every pinned baseline golden packet (a real
///   producer packet from the frozen version) must still validate under the
///   candidate schema. A rejected golden is a proven break.
pub fn check_compatibility(
    baseline_schema: &Value,
    baseline_goldens: &BTreeMap<String, Value>,
    candidate_schema: &Value,
) -> Compatibility {
    let mut findings = Vec::new();

    // --- Structural walk ---------------------------------------------------
    // From the root and each method's `params` first, so a constraint the
    // candidate adds below a point the baseline left free-form, or inside a
    // definition that only the candidate references, is found; then every
    // baseline definition, so one no method reaches is still compared. Each
    // node pair is compared once.
    let mut walk = Walk::new(baseline_schema, candidate_schema);
    walk.compare(
        Some((baseline_schema, "#")),
        (candidate_schema, "#"),
        "<root>".to_string(),
    );
    let cand_methods = method_params(candidate_schema);
    for (method, (base_ptr, base_params)) in method_params(baseline_schema) {
        // A method the candidate dropped leaves its params unconstrained.
        if let Some((cand_ptr, cand_params)) = cand_methods.get(&method) {
            walk.compare(
                Some((base_params, &base_ptr)),
                (cand_params, cand_ptr),
                format!("{method}.params"),
            );
        }
    }
    let empty = serde_json::Map::new();
    let cand_defs = candidate_schema.get("$defs").and_then(Value::as_object).unwrap_or(&empty);
    let base_defs = baseline_schema.get("$defs").and_then(Value::as_object).unwrap_or(&empty);
    for (name, base_def) in base_defs {
        let pointer = format!("#/$defs/{name}");
        match cand_defs.get(name) {
            None => walk.push(
                name,
                BreakKind::RemovedDefinition,
                format!("definition `{name}` was removed"),
            ),
            Some(cand_def) => walk.compare(
                Some((base_def, &pointer)),
                (cand_def, &pointer),
                name.clone(),
            ),
        }
    }
    findings.extend(walk.findings);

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
        assert_eq!(b.protocol, "1.8");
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
