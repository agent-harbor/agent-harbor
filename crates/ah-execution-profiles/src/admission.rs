// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure half of admission (`specs/Execution-Profiles.md` § "Admission").
//!
//! Every launch path resolves its settings to a [`ResolvedExecutionContract`]
//! ([`crate::contract::resolve_contract`]); admission then authorizes that
//! contract and seals it into the [`ExecutionContract`] the run executes
//! under, which is persisted before anything is dispatched. This module holds
//! the decisions that need no database or network:
//!
//! - [`untrusted_layer_refusals`]: an untrusted-tier configuration layer (a
//!   repository's own configuration, a workspace file at an unenrolled
//!   revision) may not set the envelope fields that decide how the run is
//!   confined — `sandbox-profile`, `sandbox`, `sudo`, `secret-shielding`,
//!   `network`, `allow-lower-tier-sandbox`, `allow-wildcard-egress` and the
//!   `sub-sessions` envelope ([`TRUSTED_ONLY_FIELDS`]). The
//!   resolver records each layer's tier in its origin; this is where the tier
//!   is enforced, field by field, for the layer that set the value.
//! - [`seal`]: the contract is normalized (the workspace as its `ws_`
//!   identity, grant and requirement lists sorted, the sandbox profile pinned
//!   to its catalog revision), its dependency closure is authorized against
//!   the repository grant (every repository the closure adds must be granted;
//!   a dependency outside the grant is refused with the reason it was added,
//!   never silently granted), the credentials the materialization needs must
//!   be released by the contract's `credential-refs`, and the result is
//!   content-addressed (`sha256:` of its RFC 8785 canonical JSON,
//!   <https://www.rfc-editor.org/rfc/rfc8785>). Caller-owned facts — who
//!   launched, the idempotency key, the field origins — are not part of it, so
//!   equivalent settings from any caller seal to the same digest.
//! - [`revoked_grants`]: at dispatch the grants the contract was admitted with
//!   are checked against the grants that hold **now**; a persisted contract is
//!   a record of what was admitted, never a grant of its own.
//! - [`child_contract`]: a child (an SDK sub-session, an operation's session)
//!   is narrowed from its parent's sealed contract ([`crate::narrow`]) and then
//!   admitted through the same [`seal`].

use std::collections::{BTreeMap, BTreeSet};

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_domain_types::canonical_json;
use ah_rest_api_contract::{
    ContractClosure, ContractContraction, ContractGrants, ContractLaunchSlot, ContractPathFocus,
    ContractRepository, DiagnosticCode, ExecutionContract, FieldDiagnostic, FieldOrigin,
    PinnedSandboxProfile, PreviewWorkspace,
};
use serde_json::{Map, Value, json};

use crate::contract::ResolvedExecutionContract;
use crate::merge::{Merged, MergedField};
use crate::narrow::{ParentUsage, narrow_child};
use crate::preview::PlannedClosure;
use crate::rules::{GRANT_FIELDS, flatten};

/// The version of [`ExecutionContract`] this build writes.
pub const CONTRACT_SCHEMA_VERSION: u32 = 1;

/// The admission rules this build applies. Part of every contract's policy
/// revision, so a change to the rules is visible in the contracts it admits.
pub const ADMISSION_RULES: &str = "ah-admission/1";

/// The fields only a configured or invoking-user layer may set: together they
/// decide how the run is confined. Besides the sandbox, sudo and secret
/// shielding of the run itself, that is its network allowance and the two
/// permission flags that let a sandbox fall to a lower tier or open wildcard
/// egress (the catalog's rule that an untrusted layer may not turn the
/// sandbox off or open egress, `specs/Sandboxing/Sandbox-Profile-Catalog.md`),
/// and the sub-session envelope, which carries its children's sandbox.
pub const TRUSTED_ONLY_FIELDS: &[&str] = &[
    "sandbox-profile",
    "sandbox",
    "sudo",
    "secret-shielding",
    "network",
    "allow-lower-tier-sandbox",
    "allow-wildcard-egress",
    "sub-sessions",
];

/// The tier tag of an untrusted layer (`ConfigScopeTier::Untrusted.id()`).
const UNTRUSTED_TIER: &str = "untrusted";

/// Refuse every trusted-only field an untrusted-tier layer set.
///
/// Only the origins of the value in effect count: a value an untrusted layer
/// set and a configured layer then replaced is not the run's.
pub fn untrusted_layer_refusals(contract: &ResolvedExecutionContract) -> Vec<FieldDiagnostic> {
    let mut out = Vec::new();
    for (path, field) in contract.merged().fields() {
        let top = path.split('.').next().unwrap_or(path);
        if !TRUSTED_ONLY_FIELDS.contains(&top) {
            continue;
        }
        let untrusted: Vec<FieldOrigin> = field
            .origins
            .iter()
            .filter(|origin| matches!(origin, FieldOrigin::Layer { tier, .. } if tier == UNTRUSTED_TIER))
            .cloned()
            .collect();
        if !untrusted.is_empty() {
            out.push(FieldDiagnostic::error(
                path.clone(),
                DiagnosticCode::UntrustedLayer,
                format!(
                    "{top} decides how the run is confined, and an untrusted layer (a \
                     repository's own configuration or an unenrolled workspace file) may not \
                     set it; set it in user, organization, team or workspace configuration"
                ),
                untrusted,
            ));
        }
    }
    out
}

/// What [`seal`] admits, besides the contract.
#[derive(Clone, Debug, Default)]
pub struct SealInputs<'a> {
    /// The workspace the contract names, resolved to its identity.
    pub workspace: Option<&'a PreviewWorkspace>,
    /// The sandbox profile pinned to its catalog revision.
    pub sandbox: Option<&'a PinnedSandboxProfile>,
    /// The dependency closure planned for the contract's projects.
    pub closure: Option<&'a PlannedClosure>,
    /// Why the closure could not be planned, when the contract names projects
    /// and none was planned.
    pub closure_unavailable: Option<String>,
    /// The launch slot a child took from its task's sub-session envelope.
    pub launch_slot: Option<ContractLaunchSlot>,
    /// The contraction of a session started from a named starting point
    /// (`specs/Named-Starting-Points.md` § "A contracted session (NSP4)"),
    /// checked by [`contraction_refusals`] and recorded in the contract.
    /// Boxed: admission runs on task-creation paths close to a debug
    /// build's test stack size.
    pub contraction: Option<Box<ContractContraction>>,
    /// The policy revision ([`policy_revision`]).
    pub policy_revision: String,
}

/// An admitted contract, sealed.
#[derive(Clone, Debug, PartialEq)]
pub struct SealedContract {
    /// The contract.
    pub contract: ExecutionContract,
    /// Its RFC 8785 canonical JSON: what is stored.
    pub canonical_json: String,
    /// `sha256:` of the canonical JSON.
    pub digest: String,
}

fn origins_of(contract: &ResolvedExecutionContract, field: &str) -> Vec<FieldOrigin> {
    contract.origins().remove(field).unwrap_or_default()
}

fn sort_list(table: &mut Map<String, Value>, path: &str) {
    let (head, tail) = match path.split_once('.') {
        Some((head, tail)) => (head, Some(tail)),
        None => (path, None),
    };
    let slot = match tail {
        None => table.get_mut(head),
        Some(tail) => {
            table.get_mut(head).and_then(Value::as_object_mut).and_then(|t| t.get_mut(tail))
        }
    };
    match slot {
        Some(Value::Array(items)) => {
            items.sort_by_key(|item| item.to_string());
        }
        Some(Value::Object(map)) => {
            for value in map.values_mut() {
                if let Value::Array(items) = value {
                    items.sort_by_key(|item| item.to_string());
                }
            }
        }
        _ => {}
    }
}

/// The normalized fields of a contract: the workspace as its identity, grant
/// and requirement lists sorted, `description` dropped.
fn normalized_fields(
    body: &ExecutionProfileBody,
    workspace: Option<&PreviewWorkspace>,
) -> Result<ExecutionProfileBody, FieldDiagnostic> {
    let mut body = body.clone();
    body.description = None;
    if body.workspace.is_some() {
        if let Some(workspace) = workspace {
            body.workspace = Some(workspace.id.clone());
        }
    }
    let mut table = match serde_json::to_value(&body) {
        Ok(Value::Object(table)) => table,
        _ => Map::new(),
    };
    for path in GRANT_FIELDS.iter().chain(
        [
            "executor.requires",
            "executor.required-hosts",
            "executor.optional-hosts",
            "projects",
        ]
        .iter(),
    ) {
        sort_list(&mut table, path);
    }
    // A repository URL may carry a credential (user information, a token in
    // the query); the contract is stored, so it records the repository's
    // identity only, as every other launch record does
    // (`specs/Session-Analytics.md`: launch VCS metadata is stored without URL
    // credentials).
    if let Some(Value::Object(source)) = table.get_mut("repository-source") {
        if let Some(Value::String(url)) = source.get("url").cloned() {
            match ah_rest_api_contract::redact_remote_url(&url) {
                Some(redacted) => {
                    source.insert("url".to_string(), Value::String(redacted));
                }
                None => {
                    source.remove("url");
                }
            }
        }
    }
    serde_json::from_value(Value::Object(table)).map_err(|_| {
        FieldDiagnostic::error(
            "(contract)",
            DiagnosticCode::SchemaViolation,
            "the normalized contract does not parse",
            Vec::new(),
        )
    })
}

/// Authorize the closure against the repository grant and the credentials
/// against `credential-refs`, and pin it.
fn admit_closure(
    contract: &ResolvedExecutionContract,
    body: &ExecutionProfileBody,
    planned: &PlannedClosure,
    errors: &mut Vec<FieldDiagnostic>,
) -> (ContractClosure, Vec<String>) {
    let grant: Option<BTreeSet<&String>> = body.repositories.as_ref().map(|r| r.iter().collect());
    let grant_origins = origins_of(contract, "repositories");
    let mut repositories = Vec::new();
    for repo in &planned.plan.repositories {
        let reasons: Vec<String> = repo.reasons.iter().map(ToString::to_string).collect();
        if grant.as_ref().is_some_and(|grant| !grant.contains(&repo.id)) {
            errors.push(FieldDiagnostic::error(
                "repositories",
                DiagnosticCode::ClosureOutsideGrant,
                format!(
                    "the dependency closure adds {} ({}), which the repository grant does not \
                     include; grant it explicitly or narrow the projects",
                    repo.id,
                    reasons.join("; ")
                ),
                grant_origins.clone(),
            ));
        }
        repositories.push(ContractRepository {
            id: repo.id.clone(),
            path: repo.path.clone(),
            commit: repo.commit.clone(),
            reasons,
        });
    }
    repositories.sort_by(|a, b| a.id.cmp(&b.id));

    // A credential is released only when the contract names it: an unset
    // `credential-refs` releases nothing.
    let released: BTreeSet<&String> = body.credential_refs.iter().flatten().collect();
    let mut materialization = Vec::new();
    for credential in &planned.plan.required_credentials {
        if released.contains(&credential.reference) {
            materialization.push(credential.reference.clone());
        } else {
            errors.push(FieldDiagnostic::error(
                "credential-refs",
                DiagnosticCode::CredentialNotReleased,
                format!(
                    "materializing {} needs the credential reference {}, which the contract \
                     does not release; add it to credential-refs",
                    credential.repositories.join(", "),
                    credential.reference
                ),
                origins_of(contract, "credential-refs"),
            ));
        }
    }
    materialization.sort();
    materialization.dedup();
    let mut projects = planned.plan.projects.clone();
    projects.sort();
    (
        ContractClosure {
            materializer: planned.materializer.clone(),
            snapshot_id: planned.plan.snapshot_id.clone(),
            source_commit: planned.source.commit.clone(),
            projects,
            repositories,
        },
        materialization,
    )
}

/// The cache backend modes a contraction record may name.
const CONTRACTION_CACHE_MODES: &[&str] = &["composable", "whole-workspace"];

/// Why a contraction record cannot be sealed (empty when it can): the shape
/// `specs/Named-Starting-Points.md` § "A contracted session (NSP4)" states.
///
/// The remaining and removed repositories are sorted, unique and disjoint;
/// a reason is present exactly when something is removed; only a composable
/// record removes artifacts and only a whole-workspace record rebuilds one,
/// and a record removing repositories names what happens to the
/// starting point's artifact; and when the contract pins a closure, every
/// closure repository is one the session keeps (a removed repository is
/// never materialized for it).
pub fn contraction_refusals(
    contraction: &ContractContraction,
    closure: Option<&ContractClosure>,
) -> Vec<FieldDiagnostic> {
    let mut problems = Vec::new();
    let sorted_unique = |list: &[String]| list.windows(2).all(|pair| pair[0] < pair[1]);
    if contraction.starting_point.is_empty() || contraction.artifact.is_empty() {
        problems.push("it names no starting point or no artifact".to_string());
    }
    if !CONTRACTION_CACHE_MODES.contains(&contraction.cache_mode.as_str()) {
        problems.push(format!(
            "its cache mode {:?} is neither composable nor whole-workspace",
            contraction.cache_mode
        ));
    }
    if contraction.remaining_repositories.is_empty() {
        problems.push("it keeps no repository".to_string());
    }
    for (what, list) in [
        (
            "remaining repositories",
            &contraction.remaining_repositories,
        ),
        ("removed repositories", &contraction.removed_repositories),
        ("removed artifacts", &contraction.removed_artifacts),
        ("rebuilt artifacts", &contraction.rebuilt_artifacts),
    ] {
        if !sorted_unique(list) {
            problems.push(format!("its {what} are not sorted and unique"));
        }
    }
    let remaining: BTreeSet<&String> = contraction.remaining_repositories.iter().collect();
    let both: Vec<&String> = contraction
        .removed_repositories
        .iter()
        .filter(|id| remaining.contains(id))
        .collect();
    if !both.is_empty() {
        problems.push(format!("it both keeps and removes {both:?}"));
    }
    let removes = !contraction.removed_repositories.is_empty();
    match (removes, contraction.reason.as_deref()) {
        (true, None) | (true, Some("")) => {
            problems.push("it removes repositories without a reason".to_string());
        }
        (false, Some(_)) if contraction.focus.is_none() => {
            problems.push("it gives a reason but removes nothing".to_string());
        }
        _ => {}
    }
    // NSP5: admission's per-repository reasons name exactly the removed
    // repositories, each with a reason.
    if !contraction.removal_reasons.is_empty() {
        let explained: Vec<&String> = contraction.removal_reasons.keys().collect();
        let removed: Vec<&String> = contraction.removed_repositories.iter().collect();
        if explained != removed {
            problems.push(format!(
                "its removal reasons name {explained:?}, not the removed repositories {removed:?}"
            ));
        }
        if contraction.removal_reasons.values().any(|reason| reason.trim().is_empty()) {
            problems.push("it gives an empty removal reason".to_string());
        }
    }
    let composable = contraction.cache_mode == "composable";
    if composable && !contraction.rebuilt_artifacts.is_empty() {
        problems.push("a composable contraction rebuilds no artifact".to_string());
    }
    if !composable && !contraction.removed_artifacts.is_empty() {
        problems.push("a whole-workspace contraction removes no artifact; it rebuilds".to_string());
    }
    let touches_artifacts =
        !contraction.removed_artifacts.is_empty() || !contraction.rebuilt_artifacts.is_empty();
    let focused = contraction.focus.is_some();
    if !removes && !focused && touches_artifacts {
        problems.push("it removes or rebuilds artifacts but no repository".to_string());
    }
    if (removes || focused)
        && !composable
        && contraction.rebuilt_artifacts != [contraction.artifact.clone()]
    {
        problems.push(
            "a whole-workspace contraction that removes repositories rebuilds exactly the \
             starting point's artifact"
                .to_string(),
        );
    }
    if let Some(focus) = &contraction.focus {
        problems.extend(path_focus_problems(focus, &remaining));
    }
    if let Some(closure) = closure {
        let outside: Vec<&String> = closure
            .repositories
            .iter()
            .map(|repo| &repo.id)
            .filter(|id| !remaining.contains(id))
            .collect();
        if !outside.is_empty() {
            problems.push(format!(
                "the contract's closure holds {outside:?}, which the contraction does not keep"
            ));
        }
    }
    problems
        .into_iter()
        .map(|problem| {
            FieldDiagnostic::error(
                "(contraction)",
                DiagnosticCode::InvalidValue,
                format!(
                    "the contraction of starting point {} cannot be sealed: {problem}",
                    contraction.starting_point
                ),
                Vec::new(),
            )
        })
        .collect()
}

/// The isolation a path focus may record: focus-only (NSP-AREQ11).
const FOCUS_ONLY: &str = "focus-only";

/// Why a contraction's path focus cannot be sealed
/// (`specs/Named-Starting-Points.md` § "Monorepo path subsets (NSP6)"): its
/// repository is one the session keeps, its prefixes are sorted, unique paths
/// inside the repository, and its isolation is `focus-only`. Asking for
/// enforced isolation over part of a repository is refused with the reason:
/// version 1 cannot enforce it (NSP-AREQ11).
fn path_focus_problems(focus: &ContractPathFocus, remaining: &BTreeSet<&String>) -> Vec<String> {
    let mut problems = Vec::new();
    if !remaining.contains(&focus.repository) {
        problems.push(format!(
            "its path focus is on {}, which the session does not keep",
            focus.repository
        ));
    }
    if focus.prefixes.is_empty() {
        problems.push("its path focus names no prefix".to_string());
    }
    if !focus.prefixes.windows(2).all(|pair| pair[0] < pair[1]) {
        problems.push("its path focus prefixes are not sorted and unique".to_string());
    }
    let bad: Vec<&String> = focus
        .prefixes
        .iter()
        .filter(|prefix| {
            prefix.is_empty()
                || prefix.starts_with('/')
                || prefix.ends_with('/')
                || prefix.contains(['\\', '\0'])
                || prefix.split('/').any(|part| matches!(part, "" | "." | ".." | ".git"))
        })
        .collect();
    if !bad.is_empty() {
        problems.push(format!(
            "its path focus prefixes {bad:?} are not paths inside the repository"
        ));
    }
    if focus.isolation != FOCUS_ONLY {
        problems.push(format!(
            "its path focus asks for {:?} isolation of part of {}, but a monorepo path subset \
             is focus-only in version 1 (NSP-AREQ11): the repository's object store holds \
             every path, so the excluded paths cannot be made unreadable; enforced isolation \
             applies to whole repositories only",
            focus.isolation, focus.repository
        ));
    }
    problems
}

/// Authorize and seal a resolved contract. Refused with every error
/// diagnostic: the resolution's own, untrusted-layer refusals, an
/// unresolved workspace or sandbox profile, a closure outside the grant, a
/// credential the contract does not release.
pub fn seal(
    contract: &ResolvedExecutionContract,
    inputs: &SealInputs<'_>,
) -> Result<SealedContract, Vec<FieldDiagnostic>> {
    let mut errors: Vec<FieldDiagnostic> =
        contract.diagnostics.iter().filter(|d| d.is_error()).cloned().collect();
    errors.extend(untrusted_layer_refusals(contract));
    let body = contract.body();

    if body.workspace.is_some() && inputs.workspace.is_none() {
        errors.push(FieldDiagnostic::error(
            "workspace",
            DiagnosticCode::UnknownWorkspace,
            "the contract names a workspace that did not resolve to an enrolled identity",
            origins_of(contract, "workspace"),
        ));
    }
    if let Some(name) = &body.sandbox_profile {
        if inputs.sandbox.is_none_or(|pin| &pin.name != name) {
            errors.push(FieldDiagnostic::error(
                "sandbox-profile",
                DiagnosticCode::UnknownSandboxProfile,
                format!("sandbox profile {name} was not pinned to a catalog revision"),
                origins_of(contract, "sandbox-profile"),
            ));
        }
    }

    let mut closure = None;
    let mut materialization = Vec::new();
    if body.projects.is_some() {
        match (inputs.closure, body.workspace.is_some()) {
            (Some(planned), _) => {
                let (pinned, released) = admit_closure(contract, &body, planned, &mut errors);
                closure = Some(pinned);
                materialization = released;
            }
            (None, false) => errors.push(FieldDiagnostic::error(
                "projects",
                DiagnosticCode::InvalidValue,
                "projects are a workspace's projects, and the contract names no workspace",
                origins_of(contract, "projects"),
            )),
            (None, true) => errors.push(FieldDiagnostic::error(
                "projects",
                DiagnosticCode::ClosureUnavailable,
                format!(
                    "the dependency closure must be authorized before admission and could not \
                     be planned: {}",
                    inputs.closure_unavailable.as_deref().unwrap_or("no closure planner")
                ),
                origins_of(contract, "projects"),
            )),
        }
    }

    if let Some(contraction) = &inputs.contraction {
        errors.extend(contraction_refusals(contraction, closure.as_ref()));
    }

    let fields = match normalized_fields(&body, inputs.workspace) {
        Ok(fields) => fields,
        Err(diagnostic) => {
            errors.push(diagnostic);
            body.clone()
        }
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    let grants = ContractGrants {
        repositories: fields.repositories.clone(),
        capabilities: fields.capabilities.clone(),
        credential_refs: fields.credential_refs.clone(),
        data_sources: fields.data_sources.clone(),
        materialization_credentials: materialization,
    };
    let sealed = ExecutionContract {
        schema_version: CONTRACT_SCHEMA_VERSION,
        profile: contract.profile.clone(),
        profile_revision: contract.profile_revision.clone(),
        fields,
        workspace: inputs.workspace.cloned(),
        sandbox: inputs.sandbox.cloned(),
        closure,
        grants,
        launch_slot: inputs.launch_slot.clone(),
        llm_policy: contract.sealed_llm_policy(),
        contraction: inputs.contraction.clone(),
        policy_revision: inputs.policy_revision.clone(),
    };
    canonicalize(sealed).map_err(|diagnostic| vec![diagnostic])
}

/// Canonicalize a contract and compute its digest.
pub fn canonicalize(contract: ExecutionContract) -> Result<SealedContract, FieldDiagnostic> {
    let canonical = canonical_json::canonicalize(&json!(contract)).map_err(|_| {
        FieldDiagnostic::error(
            "(contract)",
            DiagnosticCode::InvalidValue,
            "the contract has no canonical JSON (a non-finite number?)",
            Vec::new(),
        )
    })?;
    let digest = canonical_json::sha256_address(canonical.as_bytes());
    Ok(SealedContract {
        contract,
        canonical_json: canonical,
        digest,
    })
}

/// Re-read a stored contract, verifying that its digest is its content
/// address. A tampered or truncated record is refused rather than launched.
pub fn verify_stored(digest: &str, document: &str) -> Result<ExecutionContract, String> {
    let value: Value =
        serde_json::from_str(document).map_err(|_| format!("contract {digest} is not JSON"))?;
    let canonical = canonical_json::canonicalize(&value)
        .map_err(|_| format!("contract {digest} has no canonical JSON"))?;
    let computed = canonical_json::sha256_address(canonical.as_bytes());
    if computed != digest {
        return Err(format!(
            "contract {digest} does not match its content (computed {computed})"
        ));
    }
    serde_json::from_value(value)
        .map_err(|_| format!("contract {digest} is not an execution contract"))
}

/// One configuration pin in force at admission: the key, the scope whose pin
/// bound it, and a digest of the pinned value (the value itself may be a
/// secret, so it never enters a contract).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PolicyPin {
    /// The dotted key.
    pub key: String,
    /// The pinning scope's tag.
    pub scope: String,
    /// `sha256:` of the pinned value's canonical JSON.
    pub value_digest: String,
}

impl PolicyPin {
    /// A pin of `key` by `scope` to `value`.
    pub fn new(key: impl Into<String>, scope: impl Into<String>, value: &Value) -> Self {
        let canonical = canonical_json::canonicalize(value).unwrap_or_default();
        Self {
            key: key.into(),
            scope: scope.into(),
            value_digest: canonical_json::sha256_address(canonical.as_bytes()),
        }
    }
}

/// The policy revision a contract was admitted under: `sha256:` of the
/// admission rules and the configuration pins in force.
pub fn policy_revision(pins: impl IntoIterator<Item = PolicyPin>) -> String {
    let mut pins: Vec<PolicyPin> = pins.into_iter().collect();
    pins.sort();
    pins.dedup();
    let document = json!({
        "rules": ADMISSION_RULES,
        "pins": pins
            .iter()
            .map(|pin| json!({ "key": pin.key, "scope": pin.scope, "value": pin.value_digest }))
            .collect::<Vec<_>>(),
    });
    let canonical = canonical_json::canonicalize(&document).unwrap_or_default();
    canonical_json::sha256_address(canonical.as_bytes())
}

/// The grants of `contract` that the grants in force now no longer cover.
///
/// `current` is the profile as it resolves now, from the same scope; a grant
/// it leaves unset does not constrain. A grant the contract was admitted with
/// unconstrained that `current` now sets is revoked: the run would otherwise
/// hold more than the profile grants. A contract resolved from a profile that
/// no longer resolves holds nothing: `current` is `None`, and every grant the
/// contract holds is revoked.
pub fn revoked_grants(
    contract: &ExecutionContract,
    current: Option<&ExecutionProfileBody>,
) -> Vec<FieldDiagnostic> {
    let held = |field: &str| -> Option<Vec<String>> {
        match field {
            "repositories" => contract.grants.repositories.clone(),
            "capabilities" => contract.grants.capabilities.clone(),
            "credential-refs" => contract.grants.credential_refs.clone(),
            _ => None,
        }
    };
    let mut out = Vec::new();
    for field in ["repositories", "capabilities", "credential-refs"] {
        let now = match current {
            None => Some(Vec::new()),
            Some(body) => match field {
                "repositories" => body.repositories.clone(),
                "capabilities" => body.capabilities.clone(),
                _ => body.credential_refs.clone(),
            },
        };
        // A grant the profile leaves unset now does not constrain the run.
        let Some(now) = now else { continue };
        let Some(held) = held(field) else {
            // Admitted unconstrained (no contributor set the grant), and the
            // profile constrains it now: the run would hold more than the
            // profile grants, so the unconstrained grant is revoked too.
            out.push(FieldDiagnostic::error(
                field,
                DiagnosticCode::GrantRevoked,
                format!(
                    "the launch was admitted with {field} unconstrained, and the profile now \
                     limits it to [{}]; the admitted contract does not revive a revoked grant",
                    now.join(", ")
                ),
                Vec::new(),
            ));
            continue;
        };
        let now: BTreeSet<&String> = now.iter().collect();
        let revoked: Vec<&str> =
            held.iter().filter(|item| !now.contains(item)).map(String::as_str).collect();
        if !revoked.is_empty() {
            out.push(FieldDiagnostic::error(
                field,
                DiagnosticCode::GrantRevoked,
                format!(
                    "{} {} no longer granted; the admitted contract does not revive a revoked \
                     grant",
                    revoked.join(", "),
                    if revoked.len() == 1 { "is" } else { "are" }
                ),
                Vec::new(),
            ));
        }
    }
    // `data-sources` is a closed grant: unset grants nothing, both in the
    // contract and in the profile now, so every source the contract holds
    // that the profile no longer grants is revoked
    // (`specs/Sensitive-Data-Sources.md` § "Session availability").
    let held: Vec<String> = contract.grants.data_sources.clone().unwrap_or_default();
    let now: BTreeSet<String> = current
        .and_then(|body| body.data_sources.clone())
        .unwrap_or_default()
        .into_iter()
        .collect();
    let revoked: Vec<&str> =
        held.iter().filter(|item| !now.contains(*item)).map(String::as_str).collect();
    if !revoked.is_empty() {
        out.push(FieldDiagnostic::error(
            "data-sources",
            DiagnosticCode::GrantRevoked,
            format!(
                "{} {} no longer granted; the admitted contract does not revive a revoked grant",
                revoked.join(", "),
                if revoked.len() == 1 { "is" } else { "are" }
            ),
            Vec::new(),
        ));
    }
    out
}

/// The contract a child asks for within `parent`'s envelope, given what the
/// parent has used so far, as a resolved contract ready for [`seal`].
///
/// Every field the child inherits unchanged has the origin
/// [`FieldOrigin::Parent`]; a field the child set (or narrowed) has the origin
/// `child_origin(path)`. Violations of the parent's envelope are field-level
/// diagnostics ([`narrow_child`]).
pub fn child_contract(
    parent: &ExecutionContract,
    usage: ParentUsage,
    child: &ExecutionProfileBody,
    child_origin: impl Fn(&str) -> FieldOrigin,
) -> Result<ResolvedExecutionContract, Vec<FieldDiagnostic>> {
    let narrowed = narrow_child(&parent.fields, usage, child)?;
    let table = |body: &ExecutionProfileBody| match serde_json::to_value(body) {
        Ok(Value::Object(table)) => table,
        _ => Map::new(),
    };
    let inherited: BTreeMap<String, Value> = flatten(&table(&parent.fields)).into_iter().collect();
    let mut merged = Merged::default();
    for (path, value) in flatten(&table(&narrowed)) {
        let origin = if inherited.get(&path) == Some(&value) {
            FieldOrigin::Parent
        } else {
            child_origin(&path)
        };
        merged.set(
            &path,
            MergedField {
                value,
                origins: vec![origin],
            },
        );
    }
    Ok(ResolvedExecutionContract::from_parts(
        parent.profile.clone(),
        parent.profile_revision.clone(),
        merged,
        Vec::new(),
    )
    .with_inherited_llm_policy(parent.llm_policy.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ResolvedProfile;
    use crate::contract::{LaunchSettings, resolve_contract};
    use crate::merge::Contribution;

    fn layer(tier: &str) -> FieldOrigin {
        FieldOrigin::Layer {
            scope: if tier == UNTRUSTED_TIER {
                "repo".into()
            } else {
                "user".into()
            },
            tier: tier.to_string(),
            source: None,
        }
    }

    fn profile(layers: Vec<(FieldOrigin, Value)>) -> ResolvedProfile {
        let contributions: Vec<Contribution> = layers
            .into_iter()
            .map(|(origin, table)| Contribution {
                origin,
                table: table.as_object().cloned().unwrap_or_default(),
            })
            .collect();
        ResolvedProfile {
            name: "p".into(),
            merged: Merged::of(&contributions),
            diagnostics: Vec::new(),
        }
    }

    /// An untrusted layer setting any trusted-only field is refused naming
    /// the field and the layer; the same fields from a trusted layer, and an
    /// untrusted value a trusted layer replaced, are not.
    #[test]
    fn untrusted_layers_cannot_set_the_confinement_fields() {
        let fields = json!({
            "sandbox-profile": "local",
            "sandbox": { "mode": "static" },
            "sudo": { "enabled": false },
            "secret-shielding": { "mode": "off" },
            "network": { "mode": "host" },
            "allow-lower-tier-sandbox": true,
            "allow-wildcard-egress": true,
            "sub-sessions": { "sandbox": false },
            "capabilities": ["issues.read"],
        });
        let untrusted = resolve_contract(&LaunchSettings {
            profile: Some(profile(vec![(layer(UNTRUSTED_TIER), fields.clone())])),
            ..LaunchSettings::default()
        });
        let refused = untrusted_layer_refusals(&untrusted);
        // One refusal per top-level field (a table's leaves name the field).
        let mut refused_fields: Vec<&str> =
            refused.iter().map(|d| d.field.split('.').next().unwrap_or(&d.field)).collect();
        refused_fields.sort();
        refused_fields.dedup();
        // Spelled out, not read from `TRUSTED_ONLY_FIELDS`: dropping a field
        // from the list must turn this red.
        assert_eq!(
            refused_fields,
            vec![
                "allow-lower-tier-sandbox",
                "allow-wildcard-egress",
                "network",
                "sandbox",
                "sandbox-profile",
                "secret-shielding",
                "sub-sessions",
                "sudo",
            ],
            "{refused:?}"
        );
        assert!(refused.iter().all(|d| d.code == DiagnosticCode::UntrustedLayer && d.is_error()));

        let trusted = resolve_contract(&LaunchSettings {
            profile: Some(profile(vec![(layer("configured"), fields.clone())])),
            ..LaunchSettings::default()
        });
        assert!(untrusted_layer_refusals(&trusted).is_empty());

        let replaced = resolve_contract(&LaunchSettings {
            profile: Some(profile(vec![
                (
                    layer(UNTRUSTED_TIER),
                    json!({ "sandbox-profile": "disabled" }),
                ),
                (layer("configured"), json!({ "sandbox-profile": "local" })),
            ])),
            ..LaunchSettings::default()
        });
        assert!(untrusted_layer_refusals(&replaced).is_empty());
    }

    /// A revoked or narrowed grant is reported; unchanged or unconstrained
    /// grants are not, and a profile that no longer resolves revokes all.
    #[test]
    fn revoked_grants_are_reported_by_field() {
        let contract = ExecutionContract {
            schema_version: CONTRACT_SCHEMA_VERSION,
            profile: Some("p".into()),
            profile_revision: None,
            fields: ExecutionProfileBody::default(),
            workspace: None,
            sandbox: None,
            closure: None,
            grants: ContractGrants {
                repositories: Some(vec!["app".into(), "lib".into()]),
                capabilities: Some(vec!["issues.read".into()]),
                credential_refs: None,
                data_sources: None,
                materialization_credentials: Vec::new(),
            },
            launch_slot: None,
            llm_policy: None,
            contraction: None,
            policy_revision: policy_revision([]),
        };
        let same: ExecutionProfileBody = serde_json::from_value(json!({
            "repositories": ["app", "lib", "tool"],
            "capabilities": ["issues.read"],
        }))
        .unwrap();
        assert!(revoked_grants(&contract, Some(&same)).is_empty());
        assert!(revoked_grants(&contract, Some(&ExecutionProfileBody::default())).is_empty());
        let narrowed: ExecutionProfileBody =
            serde_json::from_value(json!({ "repositories": ["app"] })).unwrap();
        let revoked = revoked_grants(&contract, Some(&narrowed));
        assert_eq!(revoked.len(), 1, "{revoked:?}");
        assert_eq!(revoked[0].field, "repositories");
        assert_eq!(revoked[0].code, DiagnosticCode::GrantRevoked);
        assert!(revoked[0].message.contains("lib"));
        // No `credential-refs` was held (unconstrained): a profile that no
        // longer resolves grants nothing, so it is revoked along with the rest.
        let gone = revoked_grants(&contract, None);
        assert_eq!(
            gone.iter().map(|d| d.field.as_str()).collect::<Vec<_>>(),
            vec!["repositories", "capabilities", "credential-refs"]
        );
        // Admitted unconstrained, constrained now: the run would hold more
        // than the profile grants, which is a revocation too.
        let constrained: ExecutionProfileBody =
            serde_json::from_value(json!({ "credential-refs": ["vault:deploy"] })).unwrap();
        let revoked = revoked_grants(&contract, Some(&constrained));
        assert_eq!(revoked.len(), 1, "{revoked:?}");
        assert_eq!(revoked[0].field, "credential-refs");
        assert_eq!(revoked[0].code, DiagnosticCode::GrantRevoked);
        assert!(revoked[0].message.contains("vault:deploy"), "{revoked:?}");
    }

    /// A sealed contract records a repository's identity, never the
    /// credential its URL carried (`specs/Session-Analytics.md`).
    #[test]
    fn sealed_contracts_store_no_repository_credentials() {
        let overrides: ExecutionProfileBody = serde_json::from_value(json!({
            "repository-source": {
                "mode": "git",
                "url": "https://user:secret-token@example.invalid/project.git?access_token=secret",
            },
        }))
        .unwrap();
        let contract = resolve_contract(&LaunchSettings {
            overrides: Some(overrides),
            ..LaunchSettings::default()
        });
        let sealed = seal(
            &contract,
            &SealInputs {
                policy_revision: policy_revision([]),
                ..SealInputs::default()
            },
        )
        .expect("sealed");
        assert!(
            !sealed.canonical_json.contains("secret"),
            "{}",
            sealed.canonical_json
        );
        assert_eq!(
            sealed.contract.fields.repository_source.as_ref().and_then(|s| s.get("url")),
            Some(&json!("https://example.invalid/project.git"))
        );
    }

    /// The policy revision depends on the rules and the pins, not their order.
    #[test]
    fn policy_revision_is_a_function_of_the_pins() {
        let a = PolicyPin::new("sandbox.mode", "db-org", &json!("static"));
        let b = PolicyPin::new("network.mode", "system", &json!("none"));
        assert_eq!(
            policy_revision([a.clone(), b.clone()]),
            policy_revision([b.clone(), a.clone()])
        );
        assert_ne!(policy_revision([a.clone()]), policy_revision([a, b]));
        assert!(policy_revision([]).starts_with("sha256:"));
    }

    fn contraction(mode: &str, remaining: &[&str], removed: &[&str]) -> ContractContraction {
        let removes = !removed.is_empty();
        ContractContraction {
            starting_point: "trio".into(),
            artifact: "art-full".into(),
            cache_mode: mode.into(),
            remaining_repositories: remaining.iter().map(|s| s.to_string()).collect(),
            removed_repositories: removed.iter().map(|s| s.to_string()).collect(),
            removed_artifacts: if removes && mode == "composable" {
                vec!["art-gamma".into()]
            } else {
                Vec::new()
            },
            rebuilt_artifacts: if removes && mode == "whole-workspace" {
                vec!["art-full".into()]
            } else {
                Vec::new()
            },
            reason: removes.then(|| "not admissible on gamma".to_string()),
            removal_reasons: Default::default(),
            focus: None,
        }
    }

    /// NSP6: a contraction focused on part of a repository is sealed when it
    /// is focus-only, and refused, naming NSP-AREQ11 and the object store,
    /// when it asks for enforced isolation; a malformed focus is refused.
    #[test]
    fn path_focus_is_sealed_focus_only_and_enforced_is_refused() {
        let alpha_beta = closure_of(&["alpha", "beta"]);
        let focused = |mode: &str, isolation: &str, prefixes: &[&str]| {
            let mut record = contraction(mode, &["alpha", "beta", "gamma"], &[]);
            record.focus = Some(ContractPathFocus {
                repository: "alpha".into(),
                prefixes: prefixes.iter().map(|p| p.to_string()).collect(),
                isolation: isolation.into(),
            });
            if mode == "whole-workspace" {
                record.rebuilt_artifacts = vec!["art-full".into()];
            }
            record
        };
        // Negative controls: focus-only records are sealed, and are not empty.
        for good in [
            focused("composable", "focus-only", &["packages/a"]),
            focused("whole-workspace", "focus-only", &["libs", "packages/a"]),
        ] {
            assert!(!good.is_empty());
            let refusals = contraction_refusals(&good, Some(&alpha_beta));
            assert!(refusals.is_empty(), "{good:?}: {refusals:?}");
        }
        let enforced = focused("composable", "enforced", &["packages/a"]);
        let refusals = contraction_refusals(&enforced, Some(&alpha_beta));
        assert!(
            refusals.iter().any(|d| d.is_error()
                && d.message.contains("NSP-AREQ11")
                && d.message.contains("object store")),
            "{refusals:?}"
        );
        let mut bad = Vec::new();
        let mut elsewhere = focused("composable", "focus-only", &["packages/a"]);
        elsewhere.focus.as_mut().unwrap().repository = "delta".into();
        bad.push((elsewhere, "does not keep"));
        bad.push((focused("composable", "focus-only", &[]), "names no prefix"));
        bad.push((
            focused("composable", "focus-only", &["packages/b", "packages/a"]),
            "not sorted",
        ));
        for escape in ["../x", "/abs", "a/.git", "a/", "a//b"] {
            bad.push((
                focused("composable", "focus-only", &[escape]),
                "not paths inside",
            ));
        }
        let mut not_rebuilt = focused("whole-workspace", "focus-only", &["packages/a"]);
        not_rebuilt.rebuilt_artifacts.clear();
        bad.push((not_rebuilt, "rebuilds exactly"));
        for (record, needle) in bad {
            let refusals = contraction_refusals(&record, Some(&alpha_beta));
            assert!(
                refusals.iter().any(|d| d.is_error() && d.message.contains(needle)),
                "{record:?} must be refused with {needle:?}: {refusals:?}"
            );
        }
        // Sealing refuses the enforced record as a whole.
        let contract = resolve_contract(&LaunchSettings::default());
        let sealed = seal(
            &contract,
            &SealInputs {
                contraction: Some(Box::new(enforced)),
                policy_revision: policy_revision([]),
                ..SealInputs::default()
            },
        );
        assert!(sealed.is_err(), "an enforced path focus is never sealed");
    }

    fn closure_of(ids: &[&str]) -> ContractClosure {
        ContractClosure {
            materializer: "plain-git".into(),
            snapshot_id: "snap".into(),
            source_commit: "0".repeat(40),
            projects: vec!["p".into()],
            repositories: ids
                .iter()
                .map(|id| ContractRepository {
                    id: id.to_string(),
                    path: id.to_string(),
                    commit: "1".repeat(40),
                    reasons: vec!["requested".into()],
                })
                .collect(),
        }
    }

    /// NSP4: well-formed contraction records seal and are recorded in the
    /// contract (the empty one of a full selection included); every
    /// malformed shape is refused naming what is wrong, and a closure
    /// repository the contraction removes is refused.
    #[test]
    fn contraction_records_are_sealed_or_refused() {
        let alpha_beta = closure_of(&["alpha", "beta"]);
        for good in [
            contraction("composable", &["alpha", "beta"], &["gamma"]),
            contraction("whole-workspace", &["alpha", "beta"], &["gamma"]),
            contraction("composable", &["alpha", "beta", "gamma"], &[]),
        ] {
            assert!(
                contraction_refusals(&good, Some(&alpha_beta)).is_empty(),
                "{good:?}: {:?}",
                contraction_refusals(&good, Some(&alpha_beta))
            );
        }
        let empty = contraction("whole-workspace", &["alpha", "beta"], &[]);
        assert!(empty.is_empty());
        assert!(!contraction("composable", &["alpha"], &["beta"]).is_empty());

        let mut bad = Vec::new();
        let mut no_reason = contraction("composable", &["alpha", "beta"], &["gamma"]);
        no_reason.reason = None;
        bad.push((no_reason, "without a reason"));
        let mut idle_reason = contraction("composable", &["alpha", "beta"], &[]);
        idle_reason.reason = Some("why".into());
        bad.push((idle_reason, "removes nothing"));
        bad.push((
            contraction("composable", &["alpha", "gamma"], &["gamma"]),
            "both keeps and removes",
        ));
        bad.push((
            contraction("composable", &["beta", "alpha"], &["gamma"]),
            "not sorted",
        ));
        let mut rebuilt_composable = contraction("composable", &["alpha", "beta"], &["gamma"]);
        rebuilt_composable.rebuilt_artifacts = vec!["art-full".into()];
        bad.push((rebuilt_composable, "rebuilds no artifact"));
        let mut wrong_rebuild = contraction("whole-workspace", &["alpha", "beta"], &["gamma"]);
        wrong_rebuild.rebuilt_artifacts = vec!["art-other".into()];
        bad.push((wrong_rebuild, "rebuilds exactly"));
        bad.push((contraction("cargo", &["alpha"], &[]), "neither composable"));
        bad.push((contraction("composable", &[], &[]), "keeps no repository"));
        // NSP5: admission's removal reasons name exactly the removed
        // repositories, none empty.
        let mut explained = contraction("composable", &["alpha", "beta"], &["gamma"]);
        explained
            .removal_reasons
            .insert("gamma".into(), "permits no account of the agent".into());
        assert!(contraction_refusals(&explained, Some(&alpha_beta)).is_empty());
        let mut misexplained = explained.clone();
        misexplained.removal_reasons.insert("beta".into(), "why".into());
        bad.push((misexplained, "removal reasons name"));
        let mut blank = explained.clone();
        blank.removal_reasons.insert("gamma".into(), " ".into());
        bad.push((blank, "empty removal reason"));
        bad.push((
            contraction("composable", &["alpha"], &["beta", "gamma"]),
            "does not keep",
        ));
        for (record, needle) in bad {
            let refusals = contraction_refusals(&record, Some(&alpha_beta));
            assert!(
                refusals.iter().any(|d| d.is_error()
                    && d.code == DiagnosticCode::InvalidValue
                    && d.message.contains(needle)),
                "{record:?} must be refused with {needle:?}: {refusals:?}"
            );
        }

        // Sealed: the record is in the contract, and part of its digest.
        let contract = resolve_contract(&LaunchSettings::default());
        let full = contraction("composable", &["alpha", "beta", "gamma"], &[]);
        let contracted = contraction("composable", &["alpha", "beta"], &["gamma"]);
        let seal_with = |record: Option<ContractContraction>| {
            seal(
                &contract,
                &SealInputs {
                    contraction: record.map(Box::new),
                    policy_revision: policy_revision([]),
                    ..SealInputs::default()
                },
            )
        };
        let sealed = seal_with(Some(contracted.clone())).expect("sealed");
        assert_eq!(sealed.contract.contraction.as_deref(), Some(&contracted));
        assert!(sealed.canonical_json.contains("\"removedRepositories\":[\"gamma\"]"));
        let sealed_full = seal_with(Some(full.clone())).expect("sealed");
        assert_eq!(sealed_full.contract.contraction.as_deref(), Some(&full));
        assert_ne!(sealed.digest, sealed_full.digest);
        let none = seal_with(None).expect("sealed");
        assert_eq!(none.contract.contraction, None);
        assert!(!none.canonical_json.contains("contraction"));
        let mut broken = contracted;
        broken.reason = None;
        assert!(seal_with(Some(broken)).is_err());
    }
}
