// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capacity pools (Balance-Model.md, Capacity pools; Snapshot additions,
//! Pools).
//!
//! A pool is one requirement class: the normalized set of
//! [`RequiredFeature`]s a work item declares
//! (`specs/Task-Orchestration-SDK.md`, Requirements, not resources). Work
//! without requirements belongs to the pool `any`, which every executor
//! satisfies. The requirement and the executor's advertised features are
//! the executor-features domain types (`ah_domain_types::executor_features`,
//! Executor Enrollment §6.8), and satisfaction is their own matcher.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use ah_domain_types::executor_features::{
    AttributeConstraint, FeatureDescriptor, FeatureHealth, FeatureScope, RequiredFeature,
};
use ah_rest_api_contract::fleet_balance::ANY_POOL;

/// The group of the always-emitted operating-system feature (`os.linux`,
/// `os.macos`, `os.windows`; `executor_features::canonical::OS_GROUP`).
const OS_GROUP: &str = "os";

/// The `os.*` attribute that carries the executor's CPU architecture
/// (`std::env::consts::ARCH`; `executor_features::canonical::architecture`).
const ARCH_ATTRIBUTE: &str = "arch";

/// One requirement class: the requirements a work item declares.
///
/// Normalized on construction: each requirement's attribute constraints
/// are sorted and deduplicated, and the requirements are sorted by their
/// canonical form and deduplicated, so two spellings of one requirement set
/// (another order, a repeated requirement) are one class and one pool.
/// Equality, order and hashing are those of the canonical form.
#[derive(Debug, Clone, Default)]
pub struct RequirementClass {
    requirements: Vec<RequiredFeature>,
    /// The canonical form: one line per requirement, sorted.
    key: String,
}

impl PartialEq for RequirementClass {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for RequirementClass {}

impl PartialOrd for RequirementClass {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RequirementClass {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key)
    }
}

impl Hash for RequirementClass {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

impl RequirementClass {
    /// The class of work without requirements: the pool `any`.
    pub fn any() -> Self {
        Self::default()
    }

    /// The class requiring every one of `requirements`, normalized.
    pub fn new(requirements: impl IntoIterator<Item = RequiredFeature>) -> Self {
        let mut keyed: Vec<(String, RequiredFeature)> = requirements
            .into_iter()
            .map(|mut r| {
                let mut constraints: Vec<(String, AttributeConstraint)> =
                    r.attribute_constraints.drain(..).map(|c| (constraint_key(&c), c)).collect();
                constraints.sort_by(|a, b| a.0.cmp(&b.0));
                constraints.dedup_by(|a, b| a.0 == b.0);
                r.attribute_constraints = constraints.into_iter().map(|(_, c)| c).collect();
                (requirement_key(&r), r)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        keyed.dedup_by(|a, b| a.0 == b.0);
        let key = keyed.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join("\n");
        Self {
            requirements: keyed.into_iter().map(|(_, r)| r).collect(),
            key,
        }
    }

    /// The normalized requirements.
    pub fn requirements(&self) -> &[RequiredFeature] {
        &self.requirements
    }

    /// Whether this is the pool `any`.
    pub fn is_any(&self) -> bool {
        self.requirements.is_empty()
    }

    /// Whether an executor advertising `advertised` satisfies every
    /// requirement: some advertised feature matches it under
    /// [`RequiredFeature::matches`] (name, version range, attribute
    /// constraints, scope shape) and is `Available`.
    ///
    /// Health follows the placement matcher (`ah-local-db`'s
    /// `evaluate_requirement`, M8.f), which accepts only `Available`: a
    /// `Degraded` or `Unavailable` feature cannot take new work, so it
    /// supplies no capacity to the pool.
    pub fn is_satisfied_by(&self, advertised: &[FeatureDescriptor]) -> bool {
        self.requirements.iter().all(|r| {
            advertised.iter().any(|f| r.matches(f) && f.health == FeatureHealth::Available)
        })
    }

    /// Whether `advertised` satisfies every requirement structurally (name,
    /// version, attributes, scope), whatever the features' health now.
    ///
    /// This is pool membership for executors that contribute no spare
    /// (`full`, `unknown`, `offline`): their feature health is stale or
    /// irrelevant, and they must still count in their pools' executors and
    /// `unknown.executors`.
    pub fn is_structurally_satisfied_by(&self, advertised: &[FeatureDescriptor]) -> bool {
        self.requirements.iter().all(|r| advertised.iter().any(|f| r.matches(f)))
    }

    /// The pool identifier (Snapshot additions, Pools): `any`, or a name
    /// derived only from this class's normalized requirements, never from
    /// which other classes exist, so it is "the same on every server and
    /// across restarts".
    ///
    /// The derivation is this crate's choice, as the spec asks only for
    /// determinism. A class in the **canonical spelling** gets a readable
    /// id alone:
    ///
    /// - at most one `os.*` requirement, which gives the OS name, followed
    ///   by its architecture when it constrains `arch` with `Equals` to a
    ///   value an executor reports (`std::env::consts::ARCH`, see
    ///   [`CANONICAL_ARCHES`]). `aarch64` is written `arm64`, Apple's spelling
    ///   and the fixtures' (`os.macos` with `arch = "aarch64"` is
    ///   `macos-arm64`);
    /// - every other requirement gives its bare feature name (`gpu.cuda`);
    /// - the parts are joined by `-`. OS names, canonical architectures and
    ///   feature names contain no `-`, feature names always contain a `.`
    ///   and the others never do, so the readable id determines the class:
    ///   two canonical classes never share one.
    ///
    /// Anything else (a non-canonical architecture such as a literal
    /// `"arm64"` or `" aarch64"`, a second `os.*` requirement, another
    /// attribute constraint, a version range other than `*`, a scope) is
    /// not spelled out: the id gains `~` and eight hex digits of a stable
    /// FNV-1a hash of the canonical form, always, whatever other classes
    /// are present. Only a 32-bit hash collision can then give two classes
    /// one id, and the model refuses that as impossible structure.
    pub fn pool_id(&self) -> String {
        if self.is_any() {
            return ANY_POOL.to_string();
        }
        let mut os_parts = Vec::new();
        let mut other_parts = Vec::new();
        let mut detailed = false;
        let mut os_requirements = 0;
        for r in &self.requirements {
            detailed |= r.version_req.to_string() != "*" || r.scope_required.is_some();
            if r.name.group() == OS_GROUP {
                os_requirements += 1;
                os_parts.push(r.name.name().to_string());
                for c in &r.attribute_constraints {
                    match c {
                        AttributeConstraint::Equals { key, value } if key == ARCH_ATTRIBUTE => {
                            match value.as_str().filter(|a| CANONICAL_ARCHES.contains(a)) {
                                Some(arch) => os_parts.push(arch_spelling(arch).to_string()),
                                None => detailed = true,
                            }
                        }
                        _ => detailed = true,
                    }
                }
            } else {
                other_parts.push(r.name.as_str().to_string());
                detailed |= !r.attribute_constraints.is_empty();
            }
        }
        detailed |= os_requirements > 1;
        let mut id = os_parts.into_iter().chain(other_parts).collect::<Vec<_>>().join("-");
        if detailed {
            id.push_str(&format!("~{:08x}", fnv1a(&self.key) as u32));
        }
        id
    }

    /// The pool's display name ("Any", "macOS").
    ///
    /// The operating system's display name, followed by the other required
    /// feature names, joined by ` + `. The architecture is left out because
    /// the label is what the popup shows beside the pool and the approved
    /// fixtures label `macos-arm64` "macOS"; the identifier still tells two
    /// architectures apart.
    pub fn label(&self) -> String {
        if self.is_any() {
            return "Any".to_string();
        }
        let os = self
            .requirements
            .iter()
            .filter(|r| r.name.group() == OS_GROUP)
            .map(|r| os_display_name(r.name.name()));
        let rest = self
            .requirements
            .iter()
            .filter(|r| r.name.group() != OS_GROUP)
            .map(|r| r.name.as_str().to_string());
        os.chain(rest).collect::<Vec<_>>().join(" + ")
    }
}

/// The architectures an executor reports in its `os.*` feature's `arch`
/// attribute: the values of Rust's `std::env::consts::ARCH`
/// (<https://doc.rust-lang.org/std/env/consts/constant.ARCH.html>).
pub const CANONICAL_ARCHES: &[&str] = &[
    "x86",
    "x86_64",
    "arm",
    "aarch64",
    "m68k",
    "csky",
    "mips",
    "mips32r6",
    "mips64",
    "mips64r6",
    "powerpc",
    "powerpc64",
    "riscv32",
    "riscv64",
    "s390x",
    "sparc",
    "sparc64",
    "hexagon",
    "loongarch32",
    "loongarch64",
];

fn arch_spelling(arch: &str) -> &str {
    match arch {
        "aarch64" => "arm64",
        other => other,
    }
}

fn os_display_name(os: &str) -> String {
    match os {
        "macos" => "macOS".to_string(),
        "linux" => "Linux".to_string(),
        "windows" => "Windows".to_string(),
        other => other.to_string(),
    }
}

/// One requirement's canonical form: name, version range, constraints in
/// their canonical order, scope.
fn requirement_key(r: &RequiredFeature) -> String {
    let constraints: Vec<String> = r.attribute_constraints.iter().map(constraint_key).collect();
    let scope = match &r.scope_required {
        None => "-".to_string(),
        Some(FeatureScope::SystemWide) => "system_wide".to_string(),
        Some(FeatureScope::Singleton) => "singleton".to_string(),
        Some(FeatureScope::PerSessionAccount { max_concurrent }) => {
            format!("per_session_account:{max_concurrent}")
        }
    };
    format!(
        "{}@{}[{}]{}",
        r.name.as_str(),
        r.version_req,
        constraints.join(","),
        scope
    )
}

/// An attribute constraint's canonical form. Values are written as JSON;
/// `serde_json` writes object keys sorted (its default `BTreeMap` map), so
/// the form does not depend on how the constraint was spelled.
fn constraint_key(c: &AttributeConstraint) -> String {
    let json = |v: &serde_json::Value| v.to_string();
    match c {
        AttributeConstraint::Equals { key, value } => format!("{key}={}", json(value)),
        AttributeConstraint::OneOf { key, values } => {
            let mut values: Vec<String> = values.iter().map(json).collect();
            values.sort();
            values.dedup();
            format!("{key}∈[{}]", values.join(","))
        }
        AttributeConstraint::Contains { key, value } => format!("{key}∋{}", json(value)),
    }
}

/// 64-bit FNV-1a (<http://www.isthe.com/chongo/tech/comp/fnv/>): a fixed,
/// dependency-free hash, so an id does not change with a hasher's seed or
/// version.
fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
