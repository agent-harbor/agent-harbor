// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capability policy records and routes (`specs/Interactive-Login-Requests.md`
//! APR-AREQ7 to APR-AREQ11; milestone AQ11 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! # One record per workspace (APR-AREQ11)
//!
//! A workspace policy is kept per catalog workspace (`ws_<ULID>`): the
//! workspace a session runs for ([`session_workspace`]), the one a connector
//! proposal of that session is held in. A workspace with no record of its own
//! uses its tenant's, and every record written before APR-AREQ11 (they carry no
//! workspace) is that tenant default. Granting, settling and routing a step
//! read the policy of the step's workspace ([`workspace_policy`]); `org.change`
//! for a workspace's policy is checked against that workspace's org
//! configuration ([`super::approvals::caller_holds_in_workspace`]).
//!
//! # Writes never erase what the client did not send
//!
//! `PUT` replaces only the fields the body names
//! ([`ah_rest_api_contract::CapabilityPolicyUpdate`]); `PATCH` takes a JSON merge
//! patch (RFC 7396), in which `null` removes an entry. Both may name in
//! `If-Match` the revision they were based on, and a stale one is `409`; the
//! revision is checked again inside the write, so two admins cannot overwrite
//! each other unseen. A workspace's first write starts from the tenant default
//! it was using (its fields and its revision), so a field the client leaves
//! out keeps the value the client saw.
//!
//! # Who reads what
//!
//! The full policy (profiles, templates, limits, the audit trail) is a
//! person's. A session's own agent credential reads only the session's
//! effective policy (`GET /api/v1/sessions/{id}/capability-policy`): each
//! operation's effect in the `session` context, where it came from and the
//! revision, with no budget, no other session's grants and no audit entry.
//!
//! Routes:
//! - GET   /api/v1/capability-policy[?workspace=]          - the org policy and a workspace's
//! - PUT   /api/v1/capability-policy/{scope}[?workspace=]  - set the fields the body names
//! - PATCH /api/v1/capability-policy/{scope}[?workspace=]  - a JSON merge patch
//! - GET   /api/v1/capability-policy/presets               - the presets and their entries
//! - GET   /api/v1/capabilities[?workspace=]               - the registry, with effects
//! - GET   /api/v1/sessions/{id}/capability-policy         - a session's effective policy

use super::approvals::{
    Caller, audit_entry, caller_holds_in_workspace, push_audit, require_person, resolve_caller,
    set_field, store_error,
};
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::{
    CreateApprovalRequestParams, LoginRequestFilter, LoginRequestRecord, LoginRequestStore,
    LoginStatus as DbStatus, RequestKind, TenantContext,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    ApprovalActorKind, ApprovalAuditEvent, ApprovalStep, CapRef, Capability, CapabilityListQuery,
    CapabilityPolicy, CapabilityPolicyBody, CapabilityPolicyDocument, CapabilityPolicyQuery,
    CapabilityPolicyUpdate, CapabilityRegistry, CapabilitySummary, Effect, EffectSource, GrantSpec,
    Operation, OperationEffect, PendingSettlement, PendingSettlements, PolicyChangeRecord,
    PolicyContext, PolicyEntryChange, PolicyRef, PolicyScope, PresetDescription,
    SessionEffectivePolicy, SessionOperationEffect, admitted_named_by, effect_changes,
    effective_effects, fill_admitted_on_create, fill_admitted_upgrade, merge_patch, not_admitted,
    resolve_effect, validate_cap, validate_policy_write,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, header},
};
use tracing::warn;

// =============================================================================
// Records
// =============================================================================

/// The document of a policy record.
pub(crate) fn policy_document(
    record: &LoginRequestRecord,
) -> ServerResult<CapabilityPolicyDocument> {
    let value = record.approval.clone().ok_or_else(|| {
        ServerError::BadRequest(format!("policy record {} carries no document", record.id))
    })?;
    serde_json::from_value(value)
        .map_err(|error| ServerError::BadRequest(format!("malformed policy document: {error}")))
}

/// The policy record kept for exactly `scope` and `workspace` (the
/// organization's ignores `workspace`; a workspace scope with `None` is the
/// tenant default), if one was ever written.
pub(crate) async fn find_policy(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    scope: PolicyScope,
    workspace: Option<&str>,
) -> ServerResult<Option<LoginRequestRecord>> {
    let wanted = match scope {
        PolicyScope::Org => None,
        PolicyScope::Workspace => workspace,
    };
    let store = LoginRequestStore::new(db, tenant);
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityPolicy),
            status: Some(DbStatus::Pending),
            ..Default::default()
        })
        .await?;
    for row in rows {
        if policy_document(&row).is_ok_and(|document| {
            document.scope == scope && document.workspace.as_deref() == wanted
        }) {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

/// The workspace policy a step of `workspace` reads (APR-AREQ11): the
/// workspace's own record, else the tenant default; `None` when neither was
/// ever written. The flag says whether it is the tenant default standing in
/// for a workspace that has none.
pub(crate) async fn workspace_policy(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    workspace: Option<&str>,
) -> ServerResult<Option<(LoginRequestRecord, bool)>> {
    if let Some(uid) = workspace {
        if let Some(row) = find_policy(db, tenant, PolicyScope::Workspace, Some(uid)).await? {
            return Ok(Some((row, false)));
        }
    }
    Ok(find_policy(db, tenant, PolicyScope::Workspace, None)
        .await?
        .map(|row| (row, workspace.is_some())))
}

/// The body of the workspace policy a step of `workspace` reads (empty when
/// none was ever written: an empty ceiling grants nothing, the preset is
/// `standard`).
pub(crate) async fn workspace_policy_body(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    workspace: Option<&str>,
) -> ServerResult<CapabilityPolicyBody> {
    Ok(match workspace_policy(db, tenant, workspace).await? {
        Some((row, _)) => policy_document(&row)?.policy,
        None => CapabilityPolicyBody::default(),
    })
}

/// The catalog workspace (`ws_<ULID>`) session `session_id` runs for: its own
/// or its task's (`sessions.workspace_uid`, `tasks.workspace_uid`); `None` for
/// a session that runs for none, whose steps read the tenant default.
pub(crate) async fn session_workspace(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    session_id: &str,
) -> ServerResult<Option<String>> {
    Ok(
        crate::config::session_config_scope(db, tenant.org_id().as_str(), session_id)
            .await
            .map_err(|error| {
                ServerError::Internal(format!("reading session {session_id}'s workspace: {error}"))
            })?
            .and_then(|scope| scope.workspace_uid)
            .filter(|uid| !uid.is_empty()),
    )
}

/// The policy record to audit a refusal on for `workspace`: its own, or the
/// tenant default, created empty when none exists so a refusal always has a
/// record. A refusal never gives a workspace a record of its own, which would
/// detach it from the tenant default it uses.
pub(crate) async fn audit_record(
    state: &AppState,
    tenant: &TenantContext,
    workspace: Option<&str>,
    actor: &Caller,
) -> ServerResult<LoginRequestRecord> {
    if let Some((row, _)) = workspace_policy(state.db.as_ref(), tenant, workspace).await? {
        return Ok(row);
    }
    create_record(
        state,
        tenant,
        PolicyScope::Workspace,
        None,
        CapabilityPolicyBody::default(),
        0,
        actor,
    )
    .await
}

async fn create_record(
    state: &AppState,
    tenant: &TenantContext,
    scope: PolicyScope,
    workspace: Option<&str>,
    policy: CapabilityPolicyBody,
    revision: u64,
    actor: &Caller,
) -> ServerResult<LoginRequestRecord> {
    let document = CapabilityPolicyDocument {
        scope,
        workspace: workspace.map(str::to_string),
        revision,
        policy,
        uses: Default::default(),
        audit: Vec::new(),
        // A policy created after the upgrade fill is never filled by it: its
        // entries got `admitted` from the write that created them
        // ([`fill_admitted_on_create`]).
        admitted_upgraded: true,
    };
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    Ok(store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some(actor.id.clone()),
            approval: serde_json::to_value(&document)
                .map_err(|error| ServerError::BadRequest(error.to_string()))?,
            expires_at: None,
        })
        .await?)
}

// =============================================================================
// The one-time fill of `admitted` (Q18)
// =============================================================================

/// The credential an upgrade's audited change names: no person presented one.
pub const UPGRADE_CREDENTIAL: &str = "none";

/// Fill `admitted` of the entries written before it existed, once per stored
/// workspace policy, at server start and before any write is served
/// (`specs/Department-SaaS-Connectors.md` § "Capability sets", "Entries
/// written before `admitted` existed", operator 2026-11-28, open question 18,
/// option (a)).
///
/// # Where the marker lives, and why
///
/// Each workspace policy record carries its own marker
/// (`CapabilityPolicyDocument::admitted_upgraded`), in the same document as
/// its entries, revision and audit trail. So the fill, its new revision, its
/// audit entry and the marker are one write of one row
/// (`LoginRequestStore::update_approval`, a single transaction), as every
/// policy change is, and no schema migration or separate table is needed: a
/// record written before capability sets simply lacks the field, which reads
/// as "not yet filled". A per-store marker would have to be written in a
/// transaction of its own after every record's, and a server stopped between
/// them would fill again on its next start entries an administrator may have
/// written since. A policy created afterwards is created with the marker
/// (`create_record`).
///
/// # What it writes
///
/// For each workspace-scope record of every organization without the marker,
/// inside one transaction of that record:
///
/// - when some entry keyed by a capability set of `registry` has no
///   `admitted` ([`fill_admitted_upgrade`]): the filled entries, the revision
///   raised by one, a `policy_changed` audit entry with no person
///   (`actor_kind: system`), naming per entry the capabilities it admitted,
///   with the entries' old and new values and every effect the fill moved,
///   and the marker;
/// - otherwise the marker alone, with no new revision.
///
/// The organization cap takes no `admitted`, so its records are not touched.
///
/// A write served on a record that does not carry the marker yet fills it
/// first, in the same write (`plan_change`), so no write is ever applied to
/// an unmarked record and a later start cannot fill an entry an
/// administrator wrote after the upgrade.
///
/// A record that cannot be upgraded (an organization id that is not a
/// tenant id, a store error) is logged and left unmarked, and the scan goes
/// on with the next record and organization; the next start tries it again.
/// Meanwhile its set entries only make their members stricter (step 3 of
/// "How a set's entry applies"), which fails closed.
pub async fn upgrade_admitted_at_start(
    db: &ah_local_db::Database,
    registry: &CapabilityRegistry,
) -> anyhow::Result<AdmittedUpgrade> {
    let orgs = LoginRequestStore::org_ids_with_kind(db, RequestKind::CapabilityPolicy).await?;
    let mut report = AdmittedUpgrade::default();
    for org in orgs {
        let tenant = match ah_local_db::TenantId::new(org.as_str()) {
            Ok(id) => TenantContext::new(id),
            Err(error) => {
                warn!(org = %org, error = %error, "a capability policy's organization is not a tenant id; its policies were not upgraded");
                report.failed += 1;
                continue;
            }
        };
        upgrade_tenant_policies(db, &tenant, registry, &mut report).await;
    }
    Ok(report)
}

/// What [`upgrade_admitted_at_start`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdmittedUpgrade {
    /// Policies whose entries were filled, each in a new revision.
    pub filled: usize,
    /// Policies (or organizations) that could not be upgraded and stay
    /// unmarked.
    pub failed: usize,
}

/// The `policy_changed` audit entry of an upgrade fill: no person, the
/// capabilities admitted per entry, the entries' old and new values, and
/// every effect the fill moved under `caps`. `during` names the write the
/// fill was folded into, when it was not the start's.
// One parameter per piece of the record.
#[allow(clippy::too_many_arguments)]
fn upgrade_audit_entry(
    registry: &CapabilityRegistry,
    caps: &[CapRef<'_>],
    preset: ah_rest_api_contract::Preset,
    before: &ah_rest_api_contract::PolicyEffects,
    after: &ah_rest_api_contract::PolicyEffects,
    admitted: &std::collections::BTreeMap<String, Vec<String>>,
    revision_before: u64,
    during: Option<&str>,
) -> ah_rest_api_contract::ApprovalAuditEntry {
    let effective = effect_changes(
        &effective_effects(
            registry,
            PolicyRef {
                preset,
                effects: before,
            },
            caps,
        ),
        &effective_effects(
            registry,
            PolicyRef {
                preset,
                effects: after,
            },
            caps,
        ),
    );
    let change = PolicyChangeRecord {
        credential: UPGRADE_CREDENTIAL.to_string(),
        revision_before,
        revision_after: revision_before + 1,
        preset_before: None,
        preset_after: None,
        entries: entry_changes(before, after, ""),
        fields: Vec::new(),
        effective,
    };
    let listed: Vec<String> = admitted
        .iter()
        .map(|(key, names)| format!("{key}: {}", names.join(", ")))
        .collect();
    let mut entry = audit_entry(
        ApprovalAuditEvent::PolicyChanged,
        None,
        None,
        Some(format!(
            "revision {revision_before} -> {}: the upgrade to capability sets admitted{}, to \
             each entry written before `admitted` existed, the operations' capabilities its set \
             then had, so each keeps deciding what it decided before ({})",
            revision_before + 1,
            during.map(|what| format!(" ahead of {what}")).unwrap_or_default(),
            listed.join("; ")
        )),
    );
    entry.policy_change = Some(Box::new(change));
    entry
}

/// [`upgrade_admitted_at_start`] for the workspace policies of one tenant;
/// failures are logged and counted in `report`.
async fn upgrade_tenant_policies(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    registry: &CapabilityRegistry,
    report: &mut AdmittedUpgrade,
) {
    let org = tenant.org_id().as_str().to_string();
    let store = LoginRequestStore::new(db, tenant);
    let rows = match store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityPolicy),
            status: Some(DbStatus::Pending),
            ..Default::default()
        })
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            warn!(org = %org, error = %error, "the capability policies of an organization could not be listed; they were not upgraded");
            report.failed += 1;
            return;
        }
    };
    let pending: Vec<&LoginRequestRecord> = rows
        .iter()
        .filter(|row| {
            policy_document(row).is_ok_and(|document| {
                document.scope == PolicyScope::Workspace && !document.admitted_upgraded
            })
        })
        .collect();
    if pending.is_empty() {
        return;
    }
    // The caps bound the effects the audit entry reports, as for any change.
    let layers = match cap_layers(db, tenant, registry).await {
        Ok(layers) => layers,
        Err(error) => {
            warn!(org = %org, error = %error, "the caps of an organization could not be read; its capability policies were not upgraded");
            report.failed += pending.len();
            return;
        }
    };
    let caps = cap_refs(&layers);
    for row in pending {
        let mut admitted_now = false;
        let result = store
            .update_approval(row.id, |_current, stored| {
                let mut document: CapabilityPolicyDocument = serde_json::from_value(stored.clone())
                    .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
                if document.admitted_upgraded || document.scope != PolicyScope::Workspace {
                    return Ok(None);
                }
                let before = document.policy.effects.clone();
                let admitted = fill_admitted_upgrade(registry, &mut document.policy.effects, false)
                    .unwrap_or_default();
                set_field(stored, "admittedUpgraded", &true)?;
                if admitted.is_empty() {
                    return Ok(None);
                }
                let entry = upgrade_audit_entry(
                    registry,
                    &caps,
                    document.policy.preset,
                    &before,
                    &document.policy.effects,
                    &admitted,
                    document.revision,
                    None,
                );
                set_field(stored, "effects", &document.policy.effects)?;
                set_field(stored, "revision", &(document.revision + 1))?;
                push_audit(stored, &entry)?;
                admitted_now = true;
                Ok(None)
            })
            .await;
        match result {
            Ok(_) if admitted_now => {
                report.filled += 1;
                tracing::info!(
                    target: "ah_audit",
                    event = "capability_policy_admitted_upgrade",
                    policy = %row.id.0,
                    "entries written before `admitted` existed were admitted their sets' operations"
                );
            }
            Ok(_) => {}
            Err(error) => {
                warn!(org = %org, policy = %row.id.0, error = %error, "a capability policy could not be upgraded; it stays unmarked until a later start");
                report.failed += 1;
            }
        }
    }
}

/// The cap layers that bound a workspace's effects (APR-AREQ9): the
/// organization record's `cap`, and `[org.capability_policy.cap]` of the
/// trusted layers of the org configuration (the tenant's and team's database
/// layers and the user's file; never a workspace's or repository's file).
/// `registry` is the server's own (`AppState::capability_registry`, with the
/// connector entries of the Extensions it serves), against which the org
/// configuration's cap keys are checked.
pub(crate) async fn cap_layers(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    registry: &CapabilityRegistry,
) -> ServerResult<Vec<(String, ah_rest_api_contract::PolicyCap)>> {
    let mut layers = Vec::new();
    if let Some(row) = find_policy(db, tenant, PolicyScope::Org, None).await? {
        let cap = policy_document(&row)?.policy.cap;
        if !cap.is_empty() {
            layers.push(("org".to_string(), cap));
        }
    }
    if let Some(cap) = org_configuration_cap(db, tenant, registry).await {
        layers.push(("org-config".to_string(), cap));
    }
    Ok(layers)
}

/// The cap every operation gets when the org configuration's cap cannot be
/// read: nothing runs unattended (fail closed), and a person decides.
fn closed_cap() -> ah_rest_api_contract::PolicyCap {
    [(
        "*".to_string(),
        ah_rest_api_contract::CapEntry {
            setting: ah_rest_api_contract::EffectSetting::both(Effect::Approval),
            ..Default::default()
        },
    )]
    .into()
}

/// `[org.capability_policy.cap]` of the org configuration's trusted layers
/// (APR-AREQ9), `None` when it sets none. A cap that cannot be read fails
/// closed ([`closed_cap`]): it exists to keep a hard rule, which a parse error
/// must not lift.
///
/// Its keys are checked against `registry`, the server's own, exactly as a
/// cap written through `PUT /api/v1/capability-policy/org` is
/// ([`validate_cap`]): a connector key the server registers is a key like any
/// other, and a malformed key, or one naming a capability, family or tier the
/// registry does not know, makes the cap unreadable, so it fails closed. An
/// unknown key would otherwise match nothing and silently drop the hard rule
/// the cap was written to keep (a typo in `"sign"`, a connector the server
/// does not serve).
async fn org_configuration_cap(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    registry: &CapabilityRegistry,
) -> Option<ah_rest_api_contract::PolicyCap> {
    let selectors = crate::config::DbLayerSelectors {
        org_id: tenant.org_id().as_str(),
        team_key: None,
        workspace_key: None,
        repo_key: None,
    };
    // No repository root: the trusted layers only (database, user, system).
    let paths = config_core::paths::discover_paths(None);
    let resolved = match crate::config::resolve_session_config(db, &selectors, &paths, None).await {
        Ok(resolved) => resolved,
        Err(error) => {
            warn!(error = %error, "the org configuration's capability cap cannot be read; nothing runs unattended");
            return Some(closed_cap());
        }
    };
    let raw = resolved.json.pointer("/org/capability_policy/cap")?.as_object()?.clone();
    let mut cap = ah_rest_api_contract::PolicyCap::new();
    for (key, value) in raw {
        match serde_json::from_value::<ah_rest_api_contract::CapEntry>(value) {
            Ok(entry) => {
                cap.insert(key, entry);
            }
            Err(error) => {
                warn!(key = %key, error = %error, "an [org.capability_policy.cap] entry cannot be read; nothing runs unattended");
                return Some(closed_cap());
            }
        }
    }
    if let Err(why) = validate_cap(registry, &cap) {
        warn!(reason = %why, "the [org.capability_policy.cap] cannot be read; nothing runs unattended");
        return Some(closed_cap());
    }
    (!cap.is_empty()).then_some(cap)
}

/// The directory session `session_id` runs in, when it recorded one.
async fn session_root(state: &AppState, session_id: &str) -> Option<std::path::PathBuf> {
    const PLACEHOLDER_MOUNT_PATH: &str = "/tmp/workspace";
    let session = state.session_store.get_session(session_id).await.ok()??;
    let mount = session.session.workspace.mount_path.trim().to_string();
    let path = std::path::PathBuf::from(&mount);
    (mount != PLACEHOLDER_MOUNT_PATH && path.is_absolute() && path.is_dir()).then_some(path)
}

/// `[capability_policy.effects]` of the configuration files in the
/// workspace `root` a session runs in (`.agents/config.toml` and
/// `.agents/config.user.toml`): entries that may only make an effect stricter
/// (APR-AREQ10). They act as a cap layer, so a looser value has no effect; an
/// entry that cannot be read is skipped. Both with a warning.
fn workspace_file_cap(root: &std::path::Path) -> (ah_rest_api_contract::PolicyCap, Vec<String>) {
    let mut cap = ah_rest_api_contract::PolicyCap::new();
    let mut warnings = Vec::new();
    let directory = root.join(config_core::paths::REPO_CONFIG_DIR);
    for name in ["config.toml", "config.user.toml"] {
        let path = directory.join(name);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let document: toml::Value = match toml::from_str(&text) {
            Ok(document) => document,
            Err(error) => {
                warnings.push(format!("{name} cannot be read: {error}"));
                continue;
            }
        };
        let Some(effects) = document
            .get("capability_policy")
            .and_then(|section| section.get("effects"))
            .and_then(|effects| effects.as_table())
        else {
            continue;
        };
        for (key, value) in effects {
            let entry = serde_json::to_value(value).ok().and_then(|value| {
                serde_json::from_value::<ah_rest_api_contract::CapEntry>(value).ok()
            });
            match (entry, ah_rest_api_contract::PolicyKey::parse(key)) {
                (Some(entry), Ok(_)) => {
                    cap.insert(key.clone(), entry);
                }
                _ => warnings.push(format!(
                    "workspace file entry '{key}' in {name} cannot be read and is ignored"
                )),
            }
        }
    }
    (cap, warnings)
}

/// The cap layers a step of session `session_id` reads ([`cap_layers`]),
/// with its workspace files' tightenings, and the warnings about entries
/// there that would loosen an effect (ignored, APR-AREQ10).
pub(crate) async fn session_cap_layers(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
    policy: PolicyRef<'_>,
) -> ServerResult<(Vec<(String, ah_rest_api_contract::PolicyCap)>, Vec<String>)> {
    // The registry as the caller's route last refreshed it.
    let registry = state.capability_registry.current();
    let mut layers = cap_layers(state.db.as_ref(), tenant, &registry).await?;
    let mut warnings = Vec::new();
    let root = match session_id {
        Some(session) => session_root(state, session).await,
        None => None,
    };
    if let Some(root) = root {
        let (cap, mut problems) = workspace_file_cap(&root);
        if !cap.is_empty() {
            problems.extend(looser_file_entries(&registry, policy, &layers, &cap));
            layers.push(("workspace-file".to_string(), cap));
        }
        for problem in &problems {
            warn!(session = session_id.unwrap_or(""), warning = %problem, "workspace capability policy file");
        }
        warnings = problems;
    }
    Ok((layers, warnings))
}

/// The entries of a workspace file that would make some operation looser
/// than the policy and caps give it: ignored, and said so.
fn looser_file_entries(
    registry: &CapabilityRegistry,
    policy: PolicyRef<'_>,
    layers: &[(String, ah_rest_api_contract::PolicyCap)],
    file: &ah_rest_api_contract::PolicyCap,
) -> Vec<String> {
    let caps = cap_refs(layers);
    let mut out = Vec::new();
    for (raw, entry) in file {
        let Ok(key) = ah_rest_api_contract::PolicyKey::parse(raw) else {
            continue;
        };
        let mut looser = false;
        // The operations a call carries: a set's key matches its members,
        // whose own operations are resolved here, and a set has none of its
        // own but a webhook dispatch (`RegistryEntry::own_operations`), so
        // no row nobody resolves is compared.
        for capability in registry.entries().filter(|c| key.matches_capability(c)) {
            for (op, contexts) in capability.own_operations() {
                for context in contexts {
                    let (Some(wanted), Ok(resolution)) = (
                        entry.setting.in_context(context),
                        resolve_effect(registry, policy, &caps, op, context),
                    ) else {
                        continue;
                    };
                    looser |= wanted < resolution.effect;
                }
            }
        }
        if looser {
            out.push(format!(
                "workspace file entry '{raw}' is looser than the workspace policy and is ignored: a \
                 workspace or repository file may only make an effect stricter"
            ));
        }
    }
    out
}

fn cap_refs(layers: &[(String, ah_rest_api_contract::PolicyCap)]) -> Vec<CapRef<'_>> {
    layers.iter().map(|(layer, entries)| CapRef { layer, entries }).collect()
}

/// Check that `workspace` names a workspace of the tenant's catalog.
async fn check_workspace(
    state: &AppState,
    tenant: &TenantContext,
    workspace: &str,
) -> ServerResult<()> {
    ah_core::workspace::WorkspaceUid::parse(workspace).map_err(ServerError::BadRequest)?;
    let org_id = tenant.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let found = ah_local_db::WorkspaceCatalog::get(tx.as_mut(), org_id, workspace).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    found
        .map(|_| ())
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace} not found")))
}

/// The workspace a query names, checked against the catalog; `None` for the
/// tenant default.
async fn queried_workspace(
    state: &AppState,
    tenant: &TenantContext,
    query: &CapabilityPolicyQuery,
) -> ServerResult<Option<String>> {
    match query.workspace.as_deref().map(str::trim).filter(|uid| !uid.is_empty()) {
        Some(uid) => {
            check_workspace(state, tenant, uid).await?;
            Ok(Some(uid.to_string()))
        }
        None => Ok(None),
    }
}

fn policy_response(record: &LoginRequestRecord, inherited: bool) -> ServerResult<CapabilityPolicy> {
    let document = policy_document(record)?;
    Ok(CapabilityPolicy {
        scope: document.scope,
        workspace: document.workspace,
        inherited,
        revision: document.revision,
        policy: document.policy,
        audit: document.audit,
    })
}

fn empty_response(scope: PolicyScope, workspace: Option<String>) -> CapabilityPolicy {
    CapabilityPolicy {
        scope,
        inherited: workspace.is_some(),
        workspace,
        revision: 0,
        policy: CapabilityPolicyBody::default(),
        audit: Vec::new(),
    }
}

/// The current revision of the policy a step of `workspace` reads, for the
/// answers the server gives a gateway (APR-AREQ11).
pub(crate) async fn policy_revision(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    workspace: Option<&str>,
) -> ServerResult<u64> {
    Ok(match workspace_policy(db, tenant, workspace).await? {
        Some((row, _)) => policy_document(&row)?.revision,
        None => 0,
    })
}

// =============================================================================
// Reads
// =============================================================================

/// GET /api/v1/capability-policy: the organization's policy and a workspace's
/// (`?workspace=`; the tenant default without it). A workspace with no policy
/// of its own is served the tenant default, marked `inherited`.
#[utoipa::path(
    get,
    path = "/api/v1/capability-policy",
    params(("workspace" = Option<String>, Query, description = "The workspace (`ws_<ULID>`); absent: the tenant default")),
    responses(
        (status = 200, description = "The organization's policy and the workspace's, in that order (a scope never written is served empty)", body = [CapabilityPolicy]),
        (status = 400, description = "A malformed workspace identity", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such workspace in the tenant's catalog", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn get_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Query(query): Query<CapabilityPolicyQuery>,
) -> ServerResult<Json<Vec<CapabilityPolicy>>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "capability policies are read by people, not agents; a session reads its own effective \
         policy at /api/v1/sessions/{id}/capability-policy",
    )?;
    let workspace = queried_workspace(&state, &tenant, &query).await?;
    let org = match find_policy(state.db.as_ref(), &tenant, PolicyScope::Org, None).await? {
        Some(row) => policy_response(&row, false)?,
        None => empty_response(PolicyScope::Org, None),
    };
    let own = match workspace_policy(state.db.as_ref(), &tenant, workspace.as_deref()).await? {
        Some((row, inherited)) => policy_response(&row, inherited)?,
        None => empty_response(PolicyScope::Workspace, workspace.clone()),
    };
    Ok(Json(vec![org, own]))
}

/// GET /api/v1/capability-policy/presets: the presets Agent Harbor owns and
/// their entries (APR-AREQ8).
#[utoipa::path(
    get,
    path = "/api/v1/capability-policy/presets",
    responses(
        (status = 200, description = "Every preset, the strictest first, with its entries", body = [PresetDescription])
    ),
    tag = "capability-grants"
)]
pub async fn list_policy_presets() -> Json<Vec<PresetDescription>> {
    Json(PresetDescription::all())
}

/// GET /api/v1/capabilities: the registry (APR-AREQ7), and with `?workspace=`
/// each capability's effective effect per context and tier and its source.
#[utoipa::path(
    get,
    path = "/api/v1/capabilities",
    params(
        ("workspace" = Option<String>, Query, description = "Resolve the effects under this workspace's policy (`ws_<ULID>`, or `default` for the tenant default)"),
        ("family" = Option<String>, Query, description = "Only this family"),
        ("class" = Option<String>, Query, description = "Only this class")
    ),
    responses(
        (status = 200, description = "The registry, with each capability's effects when a workspace is named", body = [CapabilitySummary]),
        (status = 400, description = "A malformed workspace identity or class", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such workspace in the tenant's catalog", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn list_capabilities(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Query(query): Query<CapabilityListQuery>,
) -> ServerResult<Json<Vec<CapabilitySummary>>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "the capability registry with a workspace's effects is read by people; a session reads \
         its own effective policy at /api/v1/sessions/{id}/capability-policy",
    )?;
    let class = match query.class.as_deref() {
        Some(raw) => Some(
            ah_rest_api_contract::CapabilityClass::parse(raw).ok_or_else(|| {
                ServerError::BadRequest(format!("'{raw}' is not a capability class"))
            })?,
        ),
        None => None,
    };
    // Rebuilt first when the served connectors changed (§ "How the sets are
    // derived").
    let refreshed = state.capability_registry.refreshed();
    let registry = refreshed.as_ref();
    let mut entries = None;
    let effects = match query.workspace.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
        None => None,
        Some(raw) => {
            let workspace = if raw == "default" {
                None
            } else {
                check_workspace(&state, &tenant, raw).await?;
                Some(raw.to_string())
            };
            let body =
                workspace_policy_body(state.db.as_ref(), &tenant, workspace.as_deref()).await?;
            let layers = cap_layers(state.db.as_ref(), &tenant, registry).await?;
            let caps = cap_refs(&layers);
            let rows = effective_effects(
                registry,
                PolicyRef {
                    preset: body.preset,
                    effects: &body.effects,
                },
                &caps,
            );
            entries = Some(body.effects);
            Some(rows)
        }
    };
    let mut out = Vec::new();
    for entry in registry.entries() {
        if query.family.as_deref().is_some_and(|family| family != entry.family)
            || class.is_some_and(|class| class != entry.class)
        {
            continue;
        }
        // A set's own entry, keyed by its name as written: its exclusions
        // and the members it has not admitted (§ "Connector records and
        // surfaces").
        let own = entries.as_ref().and_then(|entries| entries.get(&entry.name));
        out.push(CapabilitySummary {
            entry: entry.clone(),
            effects: effects
                .as_ref()
                .map(|all| all.iter().filter(|row| row.capability == entry.name).cloned().collect())
                .unwrap_or_default(),
            exclude: own.and_then(|own| own.exclude.clone()).unwrap_or_default(),
            not_admitted: own
                .map(|own| not_admitted(registry, &entry.name, own))
                .unwrap_or_default(),
        });
    }
    Ok(Json(out))
}

/// The session's effective policy: every operation's effect in the `session`
/// context, with a `deny` spec of the session making an `unattended` step
/// `approval` for it (APR-AREQ9 rule 4).
pub(crate) async fn session_effective_policy(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> ServerResult<SessionEffectivePolicy> {
    let workspace = session_workspace(state.db.as_ref(), tenant, session_id).await?;
    let (body, revision, inherited) =
        match workspace_policy(state.db.as_ref(), tenant, workspace.as_deref()).await? {
            Some((row, inherited)) => {
                let document = policy_document(&row)?;
                (document.policy, document.revision, inherited)
            }
            None => (CapabilityPolicyBody::default(), 0, workspace.is_some()),
        };
    let (layers, warnings) = session_cap_layers(
        state,
        tenant,
        Some(session_id),
        PolicyRef {
            preset: body.preset,
            effects: &body.effects,
        },
    )
    .await?;
    let caps = cap_refs(&layers);
    let denied = session_denials(state.db.as_ref(), tenant, session_id, &body.defaults).await?;
    // Rebuilt first when the served connectors changed (§ "How the sets are
    // derived").
    let refreshed = state.capability_registry.refreshed();
    let registry = refreshed.as_ref();
    let rows = effective_effects(
        registry,
        PolicyRef {
            preset: body.preset,
            effects: &body.effects,
        },
        &caps,
    );
    let operations = rows
        .into_iter()
        .map(|row: OperationEffect| {
            let (effect, source) = match (
                &row.session.effect,
                denied.iter().find(|d| d.0 == row.capability),
            ) {
                (Effect::Unattended, Some((_, by))) => (
                    Effect::Approval,
                    EffectSource::SessionDeny { by: by.clone() },
                ),
                _ => (row.session.effect, row.session.source),
            };
            SessionOperationEffect {
                capability: row.capability,
                tier: row.tier,
                class: row.class,
                effect,
                source,
            }
        })
        .collect();
    Ok(SessionEffectivePolicy {
        session_id: session_id.to_string(),
        workspace,
        inherited,
        revision,
        preset: body.preset,
        operations,
        warnings,
    })
}

/// What the policy of session `session_id`'s workspace does with one
/// connector operation, as the server's own resolution decides it.
#[derive(Debug, Clone)]
pub(crate) struct ConnectorOperationEffect {
    /// The effect in the `session` context.
    pub effect: Effect,
    /// Where it came from.
    pub source: EffectSource,
    /// The policy revision it was resolved under.
    pub revision: u64,
    /// The record of the workspace policy it was resolved under (the
    /// workspace's own or the tenant default); `None` when none was ever
    /// written, so the effect is `standard`'s and the caps'.
    pub policy_id: Option<ah_local_db::LoginRequestId>,
}

impl ConnectorOperationEffect {
    /// The policy key that decided the effect, as the policy names it: the
    /// entry's, the preset's or the cap's key, through any `refines`; or the
    /// source itself when no key did (`default`).
    pub fn key(&self) -> String {
        fn key_of(source: &EffectSource) -> String {
            match source {
                EffectSource::Entry { key }
                | EffectSource::Preset { key, .. }
                | EffectSource::Cap { key, .. } => key.clone(),
                EffectSource::Refines { from, .. } => key_of(from),
                other => other.to_string(),
            }
        }
        key_of(&self.source)
    }
}

/// Resolve the operation `(capability, tier)` of a connector call made by
/// session `session_id`, in the `session` context
/// (`specs/Department-SaaS-Connectors.md` § "What each effect does to a
/// connector call"), exactly as the session's effective policy resolves it
/// ([`session_effective_policy`]): the policy of the session's workspace (or
/// the tenant default), the organization's and the org configuration's caps
/// from the server's registry, and the tightenings of the session's
/// workspace files. A `deny` spec of the session only turns `unattended`
/// into `approval`, which holds the call either way, so it is not read here.
///
/// `session_id` is `None` only for a proposal recorded before a proposal
/// named its session: its call is resolved under the tenant default policy
/// and the caps, with no workspace file.
pub(crate) async fn connector_operation_effect(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
    capability: &str,
    tier: &str,
) -> ServerResult<ConnectorOperationEffect> {
    let workspace = match session_id {
        Some(session) => session_workspace(state.db.as_ref(), tenant, session).await?,
        None => None,
    };
    let (body, revision, policy_id) =
        match workspace_policy(state.db.as_ref(), tenant, workspace.as_deref()).await? {
            Some((row, _)) => {
                let document = policy_document(&row)?;
                (document.policy, document.revision, Some(row.id))
            }
            None => (CapabilityPolicyBody::default(), 0, None),
        };
    let policy = PolicyRef {
        preset: body.preset,
        effects: &body.effects,
    };
    // The registry is rebuilt first when the served connectors changed, so a
    // connector installed or upgraded since the server started is known
    // (§ "Capability sets", "How the sets are derived"). An operation whose
    // capability it still does not hold (its connector changed between the
    // rebuild and the read of its rule) is refused, not resolved.
    let registry = state.capability_registry.refreshed();
    if registry.get(capability).is_none() {
        return Err(ServerError::UnprocessableEntity(format!(
            "'{capability}' is not a capability of this server's registry (its connector \
             changed while the call was judged), so the call cannot be judged and is refused; \
             it can be retried"
        )));
    }
    let (layers, _warnings) = session_cap_layers(state, tenant, session_id, policy).await?;
    let caps = cap_refs(&layers);
    let resolution = resolve_effect(
        &registry,
        policy,
        &caps,
        Operation::in_tier(capability, tier),
        PolicyContext::Session,
    )
    .map_err(ServerError::Internal)?;
    Ok(ConnectorOperationEffect {
        effect: resolution.effect,
        source: resolution.source,
        revision,
        policy_id,
    })
}

/// The capabilities session `session_id` is narrowed away from: a `deny`
/// grant of its own in force, or a `deny` default of its workspace it holds no
/// grant record of (a default it was given and then raised is its own grant).
/// Each with what narrowed it.
pub(crate) async fn session_denials(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    session_id: &str,
    defaults: &[GrantSpec],
) -> ServerResult<Vec<(String, String)>> {
    let store = LoginRequestStore::new(db, tenant);
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityGrant),
            session_id: Some(session_id.to_string()),
            ..Default::default()
        })
        .await?;
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for row in &rows {
        let Some(document) = row.approval.clone().and_then(|value| {
            serde_json::from_value::<ah_rest_api_contract::CapabilityGrantDocument>(value).ok()
        }) else {
            continue;
        };
        seen.insert(document.spec.capability);
        if row.is_pending()
            && document.spec.deny
            && !super::approvals::is_past(row.expires_at.as_deref())
        {
            out.push((
                document.spec.capability.name().to_string(),
                format!("grant {}", row.id.0),
            ));
        }
    }
    for spec in defaults.iter().filter(|spec| spec.deny) {
        if !seen.contains(&spec.capability) {
            out.push((
                spec.capability.name().to_string(),
                "workspace default".to_string(),
            ));
        }
    }
    Ok(out)
}

/// GET /api/v1/sessions/{id}/capability-policy: the session's effective policy
/// (APR-AREQ11), to the session's own agent credential (and the Connector Tool
/// Gateway acting for it) or a person. It holds no remaining budget, no other
/// session's grants and no audit entry.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/capability-policy",
    params(("id" = String, Path, description = "The session id")),
    responses(
        (status = 200, description = "The session's effective policy and the policy revision", body = SessionEffectivePolicy),
        (status = 403, description = "An agent credential of another session or task", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such session", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn get_session_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionEffectivePolicy>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let session_id = session_id.trim().to_string();
    if caller.kind != ApprovalActorKind::Person {
        let own = match (&caller.task_scope, sdk.as_ref().map(|s| &s.0)) {
            (Some(task), Some(sdk)) => {
                match sdk.session_id.as_deref().filter(|id| !id.trim().is_empty()) {
                    // A token minted for one session reads that session's only.
                    Some(own) => own == session_id,
                    None => {
                        crate::sdk_auth::session_belongs_to_task(&state, &tenant, &session_id, task)
                            .await?
                    }
                }
            }
            _ => false,
        };
        if !own {
            warn!(
                target: "ah_audit",
                event = "agent_session_refused",
                actor = %caller.id,
                session = %session_id,
                "an agent asked for the effective capability policy of a session not its own"
            );
            return Err(ServerError::Forbidden(
                "an agent credential reads only its own session's effective capability policy"
                    .to_string(),
            ));
        }
    }
    if state.session_store.get_session(&session_id).await?.is_none() {
        return Err(ServerError::SessionNotFound(session_id));
    }
    Ok(Json(
        session_effective_policy(&state, &tenant, &session_id).await?,
    ))
}

// =============================================================================
// Writes
// =============================================================================

fn parse_scope(raw: &str) -> ServerResult<PolicyScope> {
    match raw {
        "org" => Ok(PolicyScope::Org),
        "workspace" => Ok(PolicyScope::Workspace),
        other => Err(ServerError::BadRequest(format!(
            "policy scope must be 'org' or 'workspace'; got '{other}'"
        ))),
    }
}

/// The revision `If-Match` names, if any: `"3"`, `3` or `W/"3"`; `*` names
/// none (it matches whatever exists).
fn if_match_revision(headers: &HeaderMap) -> ServerResult<Option<u64>> {
    let Some(raw) = headers.get(header::IF_MATCH) else {
        return Ok(None);
    };
    let raw = raw
        .to_str()
        .map_err(|_| ServerError::BadRequest("If-Match is not text".to_string()))?
        .trim();
    if raw == "*" {
        return Ok(None);
    }
    let bare = raw.trim_start_matches("W/").trim_matches('"');
    bare.parse::<u64>().map(Some).map_err(|_| {
        ServerError::BadRequest(format!(
            "If-Match must name a policy revision (a whole number); got '{raw}'"
        ))
    })
}

/// The label of the person credential a change presented, for its audit entry.
fn credential_label(headers: &HeaderMap, confirmed: bool) -> String {
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            if value.starts_with("AhUiToken ") {
                "ui-token"
            } else if value.to_ascii_lowercase().starts_with("bearer ") {
                "jwt"
            } else {
                "other"
            }
        })
        .unwrap_or("none");
    if confirmed {
        format!("{presented}+person-confirmation")
    } else {
        presented.to_string()
    }
}

/// Shape rules of the fields a scope may hold, and of the grant specs.
fn check_body_shape(
    scope: PolicyScope,
    body: &CapabilityPolicyBody,
    registry: &CapabilityRegistry,
) -> ServerResult<()> {
    let mut seen = std::collections::BTreeSet::new();
    for entry in &body.ceiling {
        if !seen.insert(entry.capability) {
            return Err(ServerError::BadRequest(format!(
                "the ceiling names {:?} twice",
                entry.capability
            )));
        }
    }
    match scope {
        PolicyScope::Org => {
            if !body.defaults.is_empty()
                || !body.profiles.is_empty()
                || !body.templates.is_empty()
                || !body.effects.is_empty()
                || body.preset != ah_rest_api_contract::Preset::default()
            {
                return Err(ServerError::BadRequest(
                    "the organization policy only caps; defaults, profiles, templates, a preset and effects belong to the workspace"
                        .to_string(),
                ));
            }
            validate_cap(registry, &body.cap).map_err(ServerError::BadRequest)?;
        }
        PolicyScope::Workspace => {
            if !body.cap.is_empty() {
                return Err(ServerError::BadRequest(
                    "a cap belongs to the organization policy, not a workspace's".to_string(),
                ));
            }
        }
    }
    for (name, specs) in &body.profiles {
        if name.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "a profile needs a name".to_string(),
            ));
        }
        super::session_capabilities::check_specs_shape(specs)?;
    }
    super::session_capabilities::check_specs_shape(&body.defaults)?;
    for (name, template) in &body.templates {
        if name.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "a template needs a name".to_string(),
            ));
        }
        template
            .fields()
            .and_then(|_| template.check_subject())
            .map_err(|why| ServerError::BadRequest(format!("template '{name}': {why}")))?;
    }
    Ok(())
}

/// What a write asks for: the new body made from the current one.
enum Change {
    /// `PUT`: replace the fields the update names.
    Put(CapabilityPolicyUpdate),
    /// `PATCH`: a JSON merge patch over the body.
    Patch(serde_json::Value),
}

/// A change applied: the new body, the fields the request named, and the
/// keys of `effects` whose entry it names `admitted` for, `null` included
/// ([`admitted_named_by`], read from the request before serde reads a
/// `null` as absent).
type Applied = (
    CapabilityPolicyBody,
    Vec<String>,
    std::collections::BTreeSet<String>,
);

impl Change {
    fn apply(self, current: &CapabilityPolicyBody) -> ServerResult<Applied> {
        match self {
            Change::Put(update) => {
                let named = named_fields(&serde_json::to_value(&update).unwrap_or_default());
                let admitted = update.admitted_named.clone();
                Ok((update.apply_to(current), named, admitted))
            }
            Change::Patch(patch) => {
                if !patch.is_object() {
                    return Err(ServerError::BadRequest(
                        "a merge patch of a policy is a JSON object".to_string(),
                    ));
                }
                let mut value = serde_json::to_value(current)
                    .map_err(|error| ServerError::Internal(error.to_string()))?;
                merge_patch(&mut value, &patch);
                let body: CapabilityPolicyBody =
                    serde_json::from_value(value).map_err(|error| {
                        ServerError::BadRequest(format!("the patched policy is malformed: {error}"))
                    })?;
                let admitted = patch.get("effects").map(admitted_named_by).unwrap_or_default();
                Ok((body, named_fields(&patch), admitted))
            }
        }
    }
}

fn named_fields(value: &serde_json::Value) -> Vec<String> {
    value.as_object().map(|map| map.keys().cloned().collect()).unwrap_or_default()
}

/// The entries of two maps that differ, with their old and new values.
fn entry_changes<V: serde::Serialize + PartialEq>(
    before: &std::collections::BTreeMap<String, V>,
    after: &std::collections::BTreeMap<String, V>,
    prefix: &str,
) -> Vec<PolicyEntryChange> {
    let keys: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    keys.into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .map(|key| PolicyEntryChange {
            key: format!("{prefix}{key}"),
            before: before.get(key).and_then(|value| serde_json::to_value(value).ok()),
            after: after.get(key).and_then(|value| serde_json::to_value(value).ok()),
        })
        .collect()
}

/// The fields other than entries and the preset whose values differ.
fn changed_fields(before: &CapabilityPolicyBody, after: &CapabilityPolicyBody) -> Vec<String> {
    let mut out = Vec::new();
    if before.ceiling != after.ceiling {
        out.push("ceiling".to_string());
    }
    if before.defaults != after.defaults {
        out.push("defaults".to_string());
    }
    if before.profiles != after.profiles {
        out.push("profiles".to_string());
    }
    if before.templates != after.templates {
        out.push("templates".to_string());
    }
    out
}

/// What a checked write carries into the record.
struct Planned {
    record: Option<LoginRequestRecord>,
    seed_revision: u64,
    based_on: Option<u64>,
    body: CapabilityPolicyBody,
    change: PolicyChangeRecord,
    /// The audit entry of the upgrade fill folded into this write, when the
    /// policy had not been upgraded and the fill admitted something.
    upgrade_entry: Option<ah_rest_api_contract::ApprovalAuditEntry>,
}

/// A change checked and resolved, not yet confirmed or written: what `PUT`,
/// `PATCH` and the preview share.
struct PlannedChange {
    scope: PolicyScope,
    workspace: Option<String>,
    record: Option<LoginRequestRecord>,
    seed_revision: u64,
    based_on: Option<u64>,
    current: CapabilityPolicyBody,
    body: CapabilityPolicyBody,
    named: Vec<String>,
    effective: Vec<ah_rest_api_contract::EffectChange>,
    /// The `spend` and `binding` capabilities the change makes unattended.
    loosened_money: Vec<String>,
    /// The unattended entries with no limits.
    uncapped: Vec<String>,
    /// The audit entry of the upgrade fill the write makes first, when the
    /// policy it starts from was not upgraded yet.
    upgrade_entry: Option<ah_rest_api_contract::ApprovalAuditEntry>,
}

impl PlannedChange {
    fn pays(specs: &[GrantSpec]) -> Option<GrantSpec> {
        specs
            .iter()
            .find(|spec| spec.capability == Capability::Pay && !spec.deny)
            .cloned()
    }

    /// A default or profile that pays, in the new policy.
    fn paying(&self) -> Option<GrantSpec> {
        Self::pays(&self.body.defaults)
            .or_else(|| self.body.profiles.values().find_map(|specs| Self::pays(specs)))
    }

    /// A paying default the change adds.
    fn new_paying_default(&self) -> Option<GrantSpec> {
        Self::pays(&self.body.defaults).filter(|_| Self::pays(&self.current.defaults).is_none())
    }

    /// Whether saving needs the person's confirmation of APR-AREQ6.
    fn needs_confirmation(&self) -> bool {
        !self.loosened_money.is_empty() || self.new_paying_default().is_some()
    }

    fn change_record(&self, credential: String) -> PolicyChangeRecord {
        let mut entries = entry_changes(&self.current.effects, &self.body.effects, "");
        entries.extend(entry_changes(&self.current.cap, &self.body.cap, "cap:"));
        let mut fields = changed_fields(&self.current, &self.body);
        if fields.is_empty() && self.named.is_empty() {
            fields.push("(none)".to_string());
        }
        PolicyChangeRecord {
            credential,
            revision_before: self.seed_revision,
            revision_after: self.seed_revision + 1,
            preset_before: (self.current.preset != self.body.preset).then_some(self.current.preset),
            preset_after: (self.current.preset != self.body.preset).then_some(self.body.preset),
            entries,
            fields,
            effective: self.effective.clone(),
        }
    }
}

/// Check and resolve a change (APR-AREQ10, APR-AREQ11): a person with the UI
/// credential holding `org.change` in the policy's workspace, a fresh
/// revision, a valid policy after it, and the effects it changes.
// One parameter per piece of the request the plan needs.
#[allow(clippy::too_many_arguments)]
async fn plan_change(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    caller: &Caller,
    headers: &HeaderMap,
    method: &Method,
    scope: &str,
    query: &CapabilityPolicyQuery,
    change: Change,
) -> ServerResult<PlannedChange> {
    require_person(
        caller,
        "an agent's credential cannot change a capability policy",
    )?;
    // A policy sets what sessions may be granted and do alone: the person's,
    // as a grant is (APR-AREQ6, APR-AREQ10).
    if let Err(refusal) = crate::person_credential::require_person_ui_credential(
        state,
        headers,
        method,
        "changing a capability policy",
    ) {
        warn!(
            target: "ah_audit",
            event = "person_credential_refused",
            actor = %caller.id,
            reason = %refusal,
            "a capability policy change was refused without the person credential"
        );
        return Err(ServerError::Forbidden(refusal));
    }
    let scope = parse_scope(scope)?;
    let workspace = match scope {
        PolicyScope::Org => {
            if query.workspace.is_some() {
                return Err(ServerError::BadRequest(
                    "the organization policy is not kept per workspace; drop ?workspace="
                        .to_string(),
                ));
            }
            None
        }
        PolicyScope::Workspace => queried_workspace(state, tenant, query).await?,
    };
    // A workspace's policy is changed under `org.change` in that workspace's
    // org configuration; the organization's and the tenant default's under
    // the organization's own (APR-AREQ10, APR-AREQ11).
    if !caller_holds_in_workspace(
        state,
        tenant,
        principal,
        RequestCategory::OrgChange,
        workspace.as_deref(),
    )
    .await
    {
        return Err(ServerError::Forbidden(match &workspace {
            Some(uid) => format!(
                "changing workspace {uid}'s capability policy needs the org.change grant in that workspace's org configuration"
            ),
            None => "changing a capability policy needs the org.change grant".to_string(),
        }));
    }
    let based_on = if_match_revision(headers)?;

    // The current record: the workspace's own, or the tenant default its
    // first write starts from.
    let record = find_policy(state.db.as_ref(), tenant, scope, workspace.as_deref()).await?;
    // Whether the policy it starts from carries the upgrade marker (a
    // policy never written has nothing to fill).
    let (mut current, seed_revision, upgraded) = match (&record, scope, &workspace) {
        (Some(row), _, _) => {
            let document = policy_document(row)?;
            (
                document.policy,
                document.revision,
                document.admitted_upgraded,
            )
        }
        (None, PolicyScope::Workspace, Some(_)) => {
            match find_policy(state.db.as_ref(), tenant, PolicyScope::Workspace, None).await? {
                Some(row) => {
                    let document = policy_document(&row)?;
                    (
                        document.policy,
                        document.revision,
                        document.admitted_upgraded,
                    )
                }
                None => (CapabilityPolicyBody::default(), 0, true),
            }
        }
        (None, _, _) => (CapabilityPolicyBody::default(), 0, true),
    };
    if let Some(expected) = based_on {
        if expected != seed_revision {
            return Err(stale(expected, seed_revision));
        }
    }
    // Rebuilt first when the served connectors changed (§ "How the sets are
    // derived").
    let refreshed = state.capability_registry.refreshed();
    let registry = refreshed.as_ref();
    // A policy the start's upgrade fill has not reached (it failed there) is
    // filled first, and the write stores it with the marker
    // ([`upgrade_admitted_at_start`]): no write is applied to an unmarked
    // policy, so no later fill can admit into an entry this write leaves.
    let mut upgrade = None;
    if scope == PolicyScope::Workspace && !upgraded {
        let before = current.effects.clone();
        if let Some(admitted) = fill_admitted_upgrade(registry, &mut current.effects, false) {
            if !admitted.is_empty() {
                upgrade = Some((before, admitted));
            }
        }
    }
    let (mut body, named, admitted_named) = change.apply(&current)?;
    check_body_shape(scope, &body, registry)?;
    if scope == PolicyScope::Workspace {
        // `admitted` of each entry keyed by a capability set: kept as the
        // request names it (`null` admits nothing), kept from before when
        // the request does not name it, and filled with the set's
        // operations' capabilities when the request creates the entry
        // without it (§ "Capability sets", "Admitted members"). The preview
        // shows what the fill admitted, as the entry's new value.
        fill_admitted_on_create(
            registry,
            &current.effects,
            &mut body.effects,
            &admitted_named,
        );
    }

    // The effects before and after, for the checks and the audit.
    let layers_before = cap_layers(state.db.as_ref(), tenant, registry).await?;
    let (workspace_body_before, workspace_body_after, layers_after) = match scope {
        PolicyScope::Workspace => (current.clone(), body.clone(), layers_before.clone()),
        PolicyScope::Org => {
            // A cap change bounds every workspace; its effective change is
            // reported against the tenant default.
            let default_body = workspace_policy_body(state.db.as_ref(), tenant, None).await?;
            let mut after = layers_before.clone();
            after.retain(|(layer, _)| layer != "org");
            if !body.cap.is_empty() {
                after.push(("org".to_string(), body.cap.clone()));
            }
            (default_body.clone(), default_body, after)
        }
    };
    let caps_before = cap_refs(&layers_before);
    let caps_after = cap_refs(&layers_after);
    let upgrade_entry = upgrade.map(|(before, admitted)| {
        upgrade_audit_entry(
            registry,
            &caps_before,
            current.preset,
            &before,
            &current.effects,
            &admitted,
            seed_revision,
            Some("this write"),
        )
    });
    let before = effective_effects(
        registry,
        PolicyRef {
            preset: workspace_body_before.preset,
            effects: &workspace_body_before.effects,
        },
        &caps_before,
    );
    let after_policy = PolicyRef {
        preset: workspace_body_after.preset,
        effects: &workspace_body_after.effects,
    };
    if scope == PolicyScope::Workspace {
        // Checked against what the policy held before: an entry kept for a
        // connector that is no longer installed matches nothing and blocks no
        // write; only creating one is refused (§ "Capability sets", "When the
        // store changes").
        validate_policy_write(registry, &current.effects, after_policy, &caps_after)
            .map_err(ServerError::BadRequest)?;
        for (raw, entry) in &body.effects {
            let (Some(limits), Ok(key)) =
                (&entry.limits, ah_rest_api_contract::PolicyKey::parse(raw))
            else {
                continue;
            };
            for capability in registry.entries().filter(|c| key.matches_capability(c)) {
                for op in capability.operations() {
                    ah_rest_api_contract::limits_within_caps(capability, op, limits, &caps_after)
                        .map_err(|why| ServerError::BadRequest(format!("entry '{raw}': {why}")))?;
                }
            }
        }
    }
    let after = effective_effects(registry, after_policy, &caps_after);
    let effective = effect_changes(&before, &after);
    // Making a capability of class spend or binding unattended, by any key,
    // needs the person's confirmation of APR-AREQ6 (APR-AREQ10).
    let mut loosened_money: Vec<String> = effective
        .iter()
        .filter(|change| change.after == Effect::Unattended)
        .filter(|change| {
            registry
                .get(&change.capability)
                .is_some_and(|entry| entry.class.needs_os_confirmation_to_be_unattended())
        })
        .map(|change| change.capability.clone())
        .collect();
    loosened_money.dedup();
    let uncapped = body
        .effects
        .iter()
        .filter(|(_, entry)| {
            PolicyContext::ALL
                .iter()
                .any(|context| entry.setting.in_context(*context) == Some(Effect::Unattended))
                && entry.limits.as_ref().is_none_or(|limits| {
                    ah_rest_api_contract::LimitField::set_in(limits).is_empty()
                })
        })
        .map(|(key, _)| key.clone())
        .collect();
    Ok(PlannedChange {
        scope,
        workspace,
        record,
        seed_revision,
        based_on,
        current,
        body,
        named,
        effective,
        loosened_money,
        uncapped,
        upgrade_entry,
    })
}

/// The write both `PUT` and `PATCH` make (APR-AREQ10, APR-AREQ11).
// One parameter per piece of the request the write needs.
#[allow(clippy::too_many_arguments)]
async fn write_policy(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    caller: &Caller,
    headers: &HeaderMap,
    method: &Method,
    scope: &str,
    query: &CapabilityPolicyQuery,
    change: Change,
) -> ServerResult<CapabilityPolicy> {
    let plan = Box::pin(plan_change(
        state, tenant, principal, caller, headers, method, scope, query, change,
    ))
    .await?;
    let workspace = plan.workspace.as_deref();
    // A default or a profile that pays grants the payment capability to
    // sessions: refused, like a grant, where APR-AREQ6 is not met. A paying
    // default is materialized for every new session with nobody asked, so the
    // person confirms it now (APR-AREQ6).
    if let Some(spec) = plan.paying() {
        if let Err(why) = crate::person_credential::apr_areq6_status(state) {
            return Err(super::session_capabilities::refuse_grant(
                state,
                tenant,
                workspace,
                caller,
                &spec,
                &crate::person_credential::payment_refusal(&why),
            )
            .await);
        }
    }
    let mut confirmed = false;
    if let Some(spec) = plan.new_paying_default() {
        // Boxed: the prompt's future would otherwise sit inline in this
        // handler's, on a stack a debug build already runs near its end
        // (issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org).
        if let Err(refusal) = Box::pin(crate::person_credential::require_person_for_payment(
            state,
            headers,
            method,
            tenant.org_id().as_str(),
            &caller.id,
            "making the payment capability a default of every new Agent Harbor session",
        ))
        .await
        {
            return Err(super::session_capabilities::refuse_grant(
                state, tenant, workspace, caller, &spec, &refusal,
            )
            .await);
        }
        confirmed = true;
    }
    if !plan.loosened_money.is_empty() && !confirmed {
        if let Err(refusal) = Box::pin(crate::person_credential::require_person_confirmation(
            state,
            headers,
            method,
            tenant.org_id().as_str(),
            &caller.id,
            &format!(
                "making {} run unattended in Agent Harbor",
                plan.loosened_money.join(", ")
            ),
            crate::person_credential::unattended_spend_refusal,
        ))
        .await
        {
            refuse_change(state, tenant, workspace, caller, &refusal).await;
            return Err(ServerError::Forbidden(refusal));
        }
        confirmed = true;
    }
    let change = plan.change_record(credential_label(headers, confirmed));
    let planned = Planned {
        record: plan.record,
        seed_revision: plan.seed_revision,
        based_on: plan.based_on,
        body: plan.body,
        change,
        upgrade_entry: plan.upgrade_entry,
    };
    let updated = commit(
        state,
        tenant,
        plan.scope,
        plan.workspace.as_deref(),
        caller,
        planned,
    )
    .await?;
    // A tightening applies to every step not yet run: a pending request
    // whose capability is now denied is rejected (APR-AREQ10).
    Box::pin(super::approvals::after_policy_change(state, tenant)).await;
    policy_response(&updated, false)
}

/// POST /api/v1/capability-policy/{scope}/preview
///
/// What a merge patch of the policy would change, checked as a write is and
/// not written (APR-AREQ11, the WebUI's review step): every capability whose
/// effect would change, whether saving needs the person's confirmation of
/// APR-AREQ6 and how (`os` locally, `passkey` on a hosted deployment), and the
/// unattended entries with no limits. Nothing is asked of the person.
#[utoipa::path(
    post,
    path = "/api/v1/capability-policy/{scope}/preview",
    params(
        ("scope" = String, Path, description = "`org` or `workspace`"),
        ("workspace" = Option<String>, Query, description = "The workspace (`ws_<ULID>`); absent: the tenant default"),
        ("If-Match" = Option<String>, Header, description = "The revision the change is based on")
    ),
    request_body(content = serde_json::Value, description = "A JSON merge patch of the policy"),
    responses(
        (status = 200, description = "What the change would do", body = ah_rest_api_contract::PolicyPreview),
        (status = 400, description = "A change a write would refuse", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "As PUT", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "If-Match names an older revision", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn preview_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(scope): Path<String>,
    Query(query): Query<CapabilityPolicyQuery>,
    headers: HeaderMap,
    Json(patch): Json<serde_json::Value>,
) -> ServerResult<Json<ah_rest_api_contract::PolicyPreview>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let plan = Box::pin(plan_change(
        &state,
        &tenant,
        &principal,
        &caller,
        &headers,
        &Method::POST,
        &scope,
        &query,
        Change::Patch(patch),
    ))
    .await?;
    let confirmation = plan.needs_confirmation().then(|| {
        if matches!(
            state.config.deployment_mode,
            crate::config::DeploymentMode::MultiTenant
        ) {
            "passkey".to_string()
        } else {
            "os".to_string()
        }
    });
    Ok(Json(ah_rest_api_contract::PolicyPreview {
        change: plan.change_record("preview".to_string()),
        confirmation,
        uncapped: plan.uncapped,
    }))
}

fn stale(expected: u64, current: u64) -> ServerError {
    ServerError::Conflict(format!(
        "the policy is at revision {current}, not {expected}: read it again and reapply the change"
    ))
}

/// Write `planned` into the record, checking inside the write that the
/// revision is still the one the change was based on.
async fn commit(
    state: &AppState,
    tenant: &TenantContext,
    scope: PolicyScope,
    workspace: Option<&str>,
    caller: &Caller,
    planned: Planned,
) -> ServerResult<LoginRequestRecord> {
    let Planned {
        record,
        seed_revision,
        based_on,
        body,
        change,
        upgrade_entry,
    } = planned;
    let record = match record {
        Some(record) => record,
        // A workspace's first write: a record of its own, starting at the
        // tenant default's revision the client saw.
        None => {
            create_record(
                state,
                tenant,
                scope,
                workspace,
                CapabilityPolicyBody::default(),
                seed_revision,
                caller,
            )
            .await?
        }
    };
    let expected = based_on.unwrap_or(seed_revision);
    let mut entry = audit_entry(
        ApprovalAuditEvent::PolicyChanged,
        Some(caller),
        Some(RequestCategory::OrgChange.as_str()),
        None,
    );
    entry.detail = Some(format!(
        "revision {} -> {}",
        change.revision_before, change.revision_after
    ));
    entry.policy_change = Some(Box::new(change));
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let conflict = std::sync::Mutex::new(None);
    let result = store
        .update_approval(record.id, |_current, document| {
            let revision = document.get("revision").and_then(|value| value.as_u64()).unwrap_or(0);
            if revision != expected {
                *conflict.lock().unwrap() = Some(revision);
                return Err(ah_local_db::Error::generic("stale policy revision"));
            }
            let value = serde_json::to_value(&body)
                .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
            if let (Some(target), serde_json::Value::Object(fields)) =
                (document.as_object_mut(), value)
            {
                for (name, value) in fields {
                    target.insert(name, value);
                }
            }
            set_field(document, "revision", &(revision + 1))?;
            // A workspace policy written now is upgraded: the fill this write
            // made first is audited before the person's change, and the
            // marker stored with it.
            if scope == PolicyScope::Workspace {
                if let Some(upgrade) = &upgrade_entry {
                    push_audit(document, upgrade)?;
                }
                set_field(document, "admittedUpgraded", &true)?;
            }
            push_audit(document, &entry)?;
            Ok(None)
        })
        .await;
    match result {
        Ok(updated) => Ok(updated),
        Err(error) => match conflict.into_inner().unwrap() {
            Some(current) => Err(stale(expected, current)),
            None => Err(store_error(error)),
        },
    }
}

/// Record a refused policy change on the record it would have changed.
async fn refuse_change(
    state: &AppState,
    tenant: &TenantContext,
    workspace: Option<&str>,
    caller: &Caller,
    why: &str,
) {
    let entry = audit_entry(
        ApprovalAuditEvent::Refused,
        Some(caller),
        Some(RequestCategory::OrgChange.as_str()),
        Some(format!("policy change refused: {why}")),
    );
    match audit_record(state, tenant, workspace, caller).await {
        Ok(row) => {
            let store = LoginRequestStore::new(state.db.as_ref(), tenant);
            if let Err(error) = store
                .update_approval(row.id, |_current, document| {
                    push_audit(document, &entry)?;
                    Ok(None)
                })
                .await
            {
                warn!(error = %error, "a refused policy change could not be audited");
            }
        }
        Err(error) => warn!(error = %error, "a refused policy change has no record to audit on"),
    }
    warn!(
        target: "ah_audit",
        event = "capability_policy_change_refused",
        actor = %caller.id,
        reason = why,
        "capability policy change refused"
    );
}

/// PUT /api/v1/capability-policy/{scope}
///
/// A person holding `org.change` (in the workspace's org configuration, for a
/// workspace's policy) sets the fields the body names; a field the body leaves
/// out keeps its value (APR-AREQ11). On a single-user daemon it needs the
/// person's UI credential (APR-AREQ6). A default that pays, or a change that
/// makes a `spend` or `binding` capability `unattended`, also needs the
/// person's confirmation of APR-AREQ6 (APR-AREQ10). Each change raises the
/// revision by one and appends a `policy_changed` audit entry.
#[utoipa::path(
    put,
    path = "/api/v1/capability-policy/{scope}",
    params(
        ("scope" = String, Path, description = "`org` or `workspace`"),
        ("workspace" = Option<String>, Query, description = "The workspace (`ws_<ULID>`); absent: the tenant default"),
        ("If-Match" = Option<String>, Header, description = "The revision the change is based on")
    ),
    request_body = CapabilityPolicyUpdate,
    responses(
        (status = 200, description = "The policy as set, with its revision and audit trail", body = CapabilityPolicy),
        (status = 400, description = "Unknown scope, a malformed field, an unknown key, limits that cannot apply, an unattended spend capability without both caps, or a field the scope does not hold", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential, no person credential (APR-AREQ6), no `org.change` grant, or a change needing the person's confirmation that was not given", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such workspace in the tenant's catalog", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "If-Match names an older revision; nothing was changed", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn put_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(scope): Path<String>,
    Query(query): Query<CapabilityPolicyQuery>,
    headers: HeaderMap,
    Json(body): Json<CapabilityPolicyUpdate>,
) -> ServerResult<Json<CapabilityPolicy>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    Box::pin(write_policy(
        &state,
        &tenant,
        &principal,
        &caller,
        &headers,
        &Method::PUT,
        &scope,
        &query,
        Change::Put(body),
    ))
    .await
    .map(Json)
}

/// PATCH /api/v1/capability-policy/{scope}
///
/// A JSON merge patch (RFC 7396, `application/merge-patch+json`) of the
/// policy: an entry of `effects`, `cap`, `profiles` or `templates` is changed
/// or, with `null`, removed one at a time; the rest is kept. Otherwise as
/// `PUT`.
#[utoipa::path(
    patch,
    path = "/api/v1/capability-policy/{scope}",
    params(
        ("scope" = String, Path, description = "`org` or `workspace`"),
        ("workspace" = Option<String>, Query, description = "The workspace (`ws_<ULID>`); absent: the tenant default"),
        ("If-Match" = Option<String>, Header, description = "The revision the change is based on")
    ),
    request_body(content = serde_json::Value, content_type = "application/merge-patch+json", description = "A JSON merge patch of the policy"),
    responses(
        (status = 200, description = "The policy as patched", body = CapabilityPolicy),
        (status = 400, description = "Not a JSON object, or a patched policy a PUT would refuse", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "As PUT", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such workspace in the tenant's catalog", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "If-Match names an older revision; nothing was changed", body = ah_rest_api_contract::ProblemDetails),
        (status = 415, description = "Not application/merge-patch+json or application/json", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn patch_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(scope): Path<String>,
    Query(query): Query<CapabilityPolicyQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<CapabilityPolicy>> {
    let media = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .unwrap_or_default();
    if media != "application/merge-patch+json" && media != "application/json" {
        return Err(ServerError::UnsupportedMediaType(format!(
            "a policy patch is application/merge-patch+json; got '{media}'"
        )));
    }
    let patch: serde_json::Value = serde_json::from_slice(&body).map_err(|error| {
        ServerError::BadRequest(format!("the merge patch is not JSON: {error}"))
    })?;
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    Box::pin(write_policy(
        &state,
        &tenant,
        &principal,
        &caller,
        &headers,
        &Method::PATCH,
        &scope,
        &query,
        Change::Patch(patch),
    ))
    .await
    .map(Json)
}

// =============================================================================
// Steps: what the policy does with one (APR-AREQ9)
// =============================================================================

/// The capability a step needing `category` is taken under, for the policy
/// (APR-AREQ7): the one capability of its kind and category. A message is
/// `message_approved` when its counterparty is approved
/// ([`approved_counterparty`]) and `message_new` otherwise. `None` for a step
/// no capability covers (a site pack's gates, reserved for a person).
pub(crate) fn step_capability(
    step: &ApprovalStep,
    category: RequestCategory,
    counterparty_approved: bool,
) -> Option<Capability> {
    let candidates: Vec<Capability> = Capability::covering(step.kind)
        .iter()
        .copied()
        .filter(|capability| capability.category() == category)
        .collect();
    if candidates.contains(&Capability::MessageApproved) {
        return Some(if counterparty_approved {
            Capability::MessageApproved
        } else {
            Capability::MessageNew
        });
    }
    candidates.first().copied()
}

/// Whether `address` is an approved counterparty (APR-AREQ7, after EML-AREQ2:
/// "the first message to a counterparty the person has not approved … waits
/// on an approval request"). A counterparty is approved when a person approved
/// it:
///
/// 1. a person approved a message to that address (a request decided with
///    `decision.kind = person`, which binds the thread it started); or
/// 2. the address is in the `counterparties` limit of a grant of the session
///    in force, or of an entry of the policy in force: both are set by a
///    person.
///
/// A message the policy or a grant settled on its own does not approve its
/// address: only a person does.
pub(crate) async fn approved_counterparty(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
    body: &CapabilityPolicyBody,
    address: &str,
) -> ServerResult<bool> {
    let address = address.trim();
    if address.is_empty() {
        return Ok(false);
    }
    let listed =
        |names: &[String]| names.iter().any(|name| name.trim().eq_ignore_ascii_case(address));
    if body
        .effects
        .values()
        .filter_map(|entry| entry.limits.as_ref())
        .any(|limits| listed(&limits.counterparties))
    {
        return Ok(true);
    }
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    if let Some(session) = session_id {
        let grants = store
            .list(&LoginRequestFilter {
                kind: Some(RequestKind::CapabilityGrant),
                status: Some(DbStatus::Pending),
                session_id: Some(session.to_string()),
                ..Default::default()
            })
            .await?;
        let granted = grants
            .iter()
            .filter(|row| !super::approvals::is_past(row.expires_at.as_deref()))
            .any(|row| {
                row.approval
                    .clone()
                    .and_then(|value| {
                        serde_json::from_value::<ah_rest_api_contract::CapabilityGrantDocument>(
                            value,
                        )
                        .ok()
                    })
                    .is_some_and(|document| {
                        !document.spec.deny && listed(&document.spec.limits.counterparties)
                    })
            });
        if granted {
            return Ok(true);
        }
    }
    let decided = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            status: Some(DbStatus::Completed),
            ..Default::default()
        })
        .await?;
    Ok(decided.iter().any(|row| {
        super::approvals::approval_document(row).is_ok_and(|document| {
            document.step.kind == ah_rest_api_contract::ApprovalStepKind::Message
                && document
                    .step
                    .counterparty
                    .as_deref()
                    .is_some_and(|c| c.trim().eq_ignore_ascii_case(address))
                && document.decision.as_ref().is_some_and(|decision| {
                    decision.outcome == ah_rest_api_contract::ApprovalOutcome::Approved
                        && decision.settled_by() == ah_rest_api_contract::DecisionKind::Person
                })
        })
    }))
}

/// One capability of a step the policy settles, with the entry that settles
/// it.
#[derive(Debug, Clone)]
pub(crate) struct PlanItem {
    /// The capability.
    pub capability: Capability,
    /// The key a use is recorded under: the admin's entry, or the preset's.
    pub key: String,
    /// The entry's period cap, which the use is counted against.
    pub period: Option<ah_rest_api_contract::PeriodCap>,
}

/// A step the policy settles: its entries, and the cancel window it waits.
#[derive(Debug, Clone)]
pub(crate) struct PolicyPlan {
    /// The policy record the uses are recorded on.
    pub policy_id: ah_local_db::LoginRequestId,
    /// Its workspace (`None`: the tenant default).
    pub workspace: Option<String>,
    /// Its revision.
    pub revision: u64,
    /// One per capability the step needs.
    pub items: Vec<PlanItem>,
    /// The longest of their cancel windows.
    pub window_seconds: u64,
}

impl PolicyPlan {
    /// The settlement record of the entry that settles the step's own
    /// capability.
    pub fn settlement(&self) -> ah_rest_api_contract::PolicySettlement {
        ah_rest_api_contract::PolicySettlement {
            scope: PolicyScope::Workspace,
            workspace: self.workspace.clone(),
            revision: self.revision,
            key: self.items.first().map(|item| item.key.clone()).unwrap_or_default(),
            context: PolicyContext::Session,
            effect: Effect::Unattended,
        }
    }

    /// `policy:<id>@<revision>`, the settlement's subject.
    pub fn subject(&self) -> String {
        format!("policy:{}@{}", self.policy_id.0, self.revision)
    }

    /// "Settled by workspace policy revision N, key K, context session".
    pub fn note(&self) -> String {
        let settlement = self.settlement();
        format!(
            "Settled by workspace policy revision {}, key {}, context session",
            settlement.revision, settlement.key
        )
    }
}

/// What the policy does with a step (APR-AREQ9).
#[derive(Debug, Clone)]
pub(crate) enum StepVerdict {
    /// Refused: no request is raised, and no grant or person lets it through.
    Denied {
        /// The capability denied.
        capability: String,
        /// The key (or source) that denied it.
        key: String,
        /// The policy revision.
        revision: u64,
    },
    /// Taken without a person, within the entries' limits.
    Unattended(PolicyPlan),
    /// A person decides, unless a session grant covers it. `outside` says why
    /// an `unattended` entry did not cover it, when one did not.
    Approval {
        /// Why the step is outside the `unattended` entry's limits.
        outside: Option<String>,
    },
}

impl StepVerdict {
    /// The `403 capability-denied` answer of a denied step.
    pub fn denied_error(&self) -> Option<ServerError> {
        match self {
            StepVerdict::Denied {
                capability,
                key,
                revision,
            } => Some(ServerError::CapabilityDenied(format!(
                "capability '{capability}' is denied by workspace policy revision {revision} (key \
                 {key}); no request was raised, and only a change of the policy lets this step \
                 through"
            ))),
            _ => None,
        }
    }
}

/// Resolve what the policy of the step's workspace does with a step needing
/// `category` and each of `also_requires`, raised for `session_id` (APR-AREQ9):
/// `denied` if any of its capabilities is; `unattended` when every one is,
/// for this session (a `deny` spec of the session makes it `approval`), and the
/// step is within each entry's limits; `approval` otherwise. Nothing is
/// written: the uses are reserved by [`reserve_plan`].
pub(crate) async fn judge_step(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
    workspace: Option<&str>,
    category: RequestCategory,
    also_requires: &[RequestCategory],
    step: &ApprovalStep,
) -> ServerResult<StepVerdict> {
    // A step capability's resolution: no connector changes it, so the
    // registry is read as last built.
    let current = state.capability_registry.current();
    let registry = current.as_ref();
    let (record, body, revision, owner) =
        match workspace_policy(state.db.as_ref(), tenant, workspace).await? {
            Some((row, _)) => {
                let document = policy_document(&row)?;
                (
                    Some(row),
                    document.policy,
                    document.revision,
                    document.workspace,
                )
            }
            None => (None, CapabilityPolicyBody::default(), 0, None),
        };
    let policy = PolicyRef {
        preset: body.preset,
        effects: &body.effects,
    };
    let (layers, _warnings) = session_cap_layers(state, tenant, session_id, policy).await?;
    let caps = cap_refs(&layers);
    // Every category the step needs, and the step a capability of it judges.
    let mut needed = vec![(category, step.clone())];
    let mut uncovered = false;
    for extra in also_requires {
        match super::session_capabilities::step_under_category(step, *extra) {
            Some(extra_step) => needed.push((*extra, extra_step)),
            None => uncovered = true,
        }
    }
    let denials = match session_id {
        Some(session) => {
            session_denials(state.db.as_ref(), tenant, session, &body.defaults).await?
        }
        None => Vec::new(),
    };
    let mut items = Vec::new();
    let mut all_unattended = !uncovered;
    let mut outside = None;
    let mut window_seconds = 0;
    for (needed_category, needed_step) in &needed {
        let counterparty_approved = match needed_step.counterparty.as_deref() {
            Some(address)
                if needed_step.kind == ah_rest_api_contract::ApprovalStepKind::Message =>
            {
                approved_counterparty(state, tenant, session_id, &body, address).await?
            }
            _ => false,
        };
        let Some(capability) =
            step_capability(needed_step, *needed_category, counterparty_approved)
        else {
            all_unattended = false;
            continue;
        };
        let op = Operation::of(capability.name());
        let resolution = resolve_effect(registry, policy, &caps, op, PolicyContext::Session)
            .map_err(ServerError::Internal)?;
        match resolution.effect {
            Effect::Denied => {
                return Ok(StepVerdict::Denied {
                    capability: capability.name().to_string(),
                    key: match &resolution.source {
                        EffectSource::Entry { key } => key.clone(),
                        other => other.to_string(),
                    },
                    revision,
                });
            }
            Effect::Approval => all_unattended = false,
            Effect::Unattended => {
                if denials.iter().any(|(name, _)| name == capability.name()) {
                    all_unattended = false;
                    continue;
                }
                // An unattended payment still pays only where APR-AREQ6 is met
                // (APR-AREQ9).
                if capability == Capability::Pay {
                    if let Err(why) = crate::person_credential::apr_areq6_status(state) {
                        all_unattended = false;
                        outside.get_or_insert(crate::person_credential::payment_refusal(&why));
                        continue;
                    }
                }
                let entry = resolution.entry_key.as_deref().and_then(|key| body.effects.get(key));
                let limits = entry.and_then(|entry| entry.limits.clone());
                if let Some(limits) = &limits {
                    if let Err(why) = limits.covers(capability, needed_step) {
                        all_unattended = false;
                        outside.get_or_insert(format!(
                            "limit_exceeded: {} is outside the limits of entry {}: {why}",
                            capability.name(),
                            resolution.entry_key.as_deref().unwrap_or("")
                        ));
                        continue;
                    }
                }
                let Some(registry_entry) = registry.get(capability.name()) else {
                    all_unattended = false;
                    continue;
                };
                window_seconds = window_seconds.max(ah_rest_api_contract::cancel_window_seconds(
                    registry_entry,
                    entry,
                    &caps,
                    op,
                ));
                let key = match (&resolution.entry_key, &resolution.source) {
                    (Some(key), _) => key.clone(),
                    (None, EffectSource::Preset { preset, key }) => {
                        format!("preset:{}:{key}", preset.as_str())
                    }
                    (None, source) => source.to_string(),
                };
                items.push(PlanItem {
                    capability,
                    key,
                    period: limits.and_then(|limits| limits.period_cap),
                });
            }
        }
    }
    match (all_unattended, record) {
        (true, Some(record)) if !items.is_empty() => Ok(StepVerdict::Unattended(PolicyPlan {
            policy_id: record.id,
            workspace: owner,
            revision,
            items,
            window_seconds,
        })),
        _ => Ok(StepVerdict::Approval { outside }),
    }
}

/// Record the uses of a step the policy settles on the entries of `plan`,
/// re-checking inside the write that the policy is still at the revision it
/// was judged under and that each entry's period cap has room for the step
/// (a period cap counts the uses recorded on the entry, across all the
/// workspace's sessions). `Err` says why the step is not settled, and nothing
/// was recorded.
pub(crate) async fn reserve_plan(
    state: &AppState,
    tenant: &TenantContext,
    plan: &PolicyPlan,
    request_id: &str,
    amount_minor: Option<u64>,
) -> ServerResult<Result<Vec<String>, String>> {
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let now = chrono::Utc::now();
    let at = super::approvals::timestamp(now);
    let why = std::sync::Mutex::new(None::<String>);
    let result = store
        .update_approval(plan.policy_id, |current, document| {
            let refuse = |reason: String| {
                *why.lock().unwrap() = Some(reason);
                Err(ah_local_db::Error::generic("policy use not reserved"))
            };
            if !current.is_pending() {
                return refuse("the policy record is no longer in force".to_string());
            }
            let revision = document.get("revision").and_then(|value| value.as_u64()).unwrap_or(0);
            if revision != plan.revision {
                return refuse(format!(
                    "the policy changed (revision {revision}) while the step was judged under revision {}",
                    plan.revision
                ));
            }
            let mut uses: std::collections::BTreeMap<String, Vec<ah_rest_api_contract::PolicyUse>> =
                document
                    .get("uses")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|error| ah_local_db::Error::generic(error.to_string()))?
                    .unwrap_or_default();
            for item in &plan.items {
                if let (Some(cap), Some(amount)) = (item.period, amount_minor) {
                    let cutoff = super::approvals::timestamp(
                        now - chrono::Duration::seconds(
                            i64::try_from(cap.window_seconds).unwrap_or(i64::MAX / 2),
                        ),
                    );
                    let spent: u64 = uses
                        .get(&item.key)
                        .into_iter()
                        .flatten()
                        .filter(|used| !used.cancelled && used.at.as_str() >= cutoff.as_str())
                        .filter_map(|used| used.amount_minor)
                        .sum();
                    if spent.saturating_add(amount) > cap.max_minor {
                        return refuse(format!(
                            "limit_exceeded: the period cap of entry {} ({} per {} s) has {} left",
                            item.key,
                            cap.max_minor,
                            cap.window_seconds,
                            cap.max_minor.saturating_sub(spent)
                        ));
                    }
                }
            }
            for item in &plan.items {
                uses.entry(item.key.clone()).or_default().push(ah_rest_api_contract::PolicyUse {
                    at: at.clone(),
                    request_id: request_id.to_string(),
                    capability: item.capability.name().to_string(),
                    amount_minor,
                    cancelled: false,
                });
            }
            set_field(document, "uses", &uses)?;
            Ok(None)
        })
        .await;
    match result {
        Ok(_) => Ok(Ok(plan.items.iter().map(|item| item.key.clone()).collect())),
        Err(error) => match why.into_inner().unwrap() {
            Some(reason) => Ok(Err(reason)),
            None => Err(store_error(error)),
        },
    }
}

/// Give back the uses step `request_id` recorded on `keys` of policy record
/// `policy_id`: it was cancelled, rejected, expired, withdrawn or returned to a
/// person, so it no longer counts against a period cap (APR-AREQ9).
pub(crate) async fn give_back_uses(
    state: &AppState,
    tenant: &TenantContext,
    policy_id: &str,
    keys: &[String],
    request_id: &str,
) {
    let Ok(id) = super::approvals::parse_id(policy_id) else {
        return;
    };
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    if let Err(error) = store
        .update_approval(id, |_current, document| {
            let mut uses: std::collections::BTreeMap<String, Vec<ah_rest_api_contract::PolicyUse>> =
                document
                    .get("uses")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|error| ah_local_db::Error::generic(error.to_string()))?
                    .unwrap_or_default();
            for key in keys {
                for used in uses.get_mut(key).into_iter().flatten() {
                    if used.request_id == request_id {
                        used.cancelled = true;
                    }
                }
            }
            set_field(document, "uses", &uses)?;
            Ok(None)
        })
        .await
    {
        warn!(policy_id, request_id, error = %error, "a policy use could not be given back");
    }
}

/// Whether `caller` may cancel a step the policy settled in workspace
/// `workspace` during its cancel window as a policy admin (APR-AREQ9): a
/// person holding `org.change` there.
pub(crate) async fn is_policy_admin(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    workspace: Option<&str>,
) -> bool {
    caller_holds_in_workspace(
        state,
        tenant,
        principal,
        RequestCategory::OrgChange,
        workspace,
    )
    .await
}

/// What the workspace policy says about solving a captcha on `site` for
/// `session_id` through a solver service (`solve_captcha`, APR-AREQ9), before
/// any grant: `Some(cover)` when the policy decides (denied, or unattended
/// within the entry's sites and recorded as a use of it), `None` when a grant
/// or the person decides. The browser host calls this over the daemon's own
/// database, with the registry the daemon's server builds
/// ([`super::connector_catalog::load_capability_registry`]): the policy and
/// the caps may name connector keys, which only that registry knows.
pub(crate) async fn policy_captcha_cover(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    registry: &CapabilityRegistry,
    session_id: &str,
    step: &ApprovalStep,
    attempt_id: &str,
) -> ServerResult<Option<super::session_capabilities::CaptchaCover>> {
    use super::session_capabilities::CaptchaCover;
    let workspace = session_workspace(db, tenant, session_id).await?;
    let Some((record, _)) = workspace_policy(db, tenant, workspace.as_deref()).await? else {
        return Ok(None);
    };
    let document = policy_document(&record)?;
    let body = document.policy;
    let layers = cap_layers(db, tenant, registry).await?;
    let caps = cap_refs(&layers);
    let op = Operation::of(Capability::SolveCaptcha.name());
    let resolution = resolve_effect(
        registry,
        PolicyRef {
            preset: body.preset,
            effects: &body.effects,
        },
        &caps,
        op,
        PolicyContext::Session,
    )
    .map_err(ServerError::Internal)?;
    match resolution.effect {
        Effect::Denied => Ok(Some(CaptchaCover::Denied {
            reason: format!(
                "solving captchas through a solver service is denied by workspace policy revision {} ({})",
                document.revision, resolution.source
            ),
        })),
        Effect::Approval => Ok(None),
        Effect::Unattended => {
            let denials = session_denials(db, tenant, session_id, &body.defaults).await?;
            if denials.iter().any(|(name, _)| name == Capability::SolveCaptcha.name()) {
                return Ok(None);
            }
            let entry = resolution.entry_key.as_deref().and_then(|key| body.effects.get(key));
            if let Some(limits) = entry.and_then(|entry| entry.limits.as_ref()) {
                if limits.covers(Capability::SolveCaptcha, step).is_err() {
                    return Ok(None);
                }
            }
            let Some(capability) = registry.get(op.capability) else {
                return Ok(None);
            };
            let window = ah_rest_api_contract::cancel_window_seconds(capability, entry, &caps, op);
            let label = format!("policy:{}@{}", record.id.0, document.revision);
            if window > 0 {
                return Ok(Some(CaptchaCover::HasCancelWindow {
                    grant_id: label,
                    window_seconds: window,
                }));
            }
            let key = match (&resolution.entry_key, &resolution.source) {
                (Some(key), _) => key.clone(),
                (None, EffectSource::Preset { preset, key }) => {
                    format!("preset:{}:{key}", preset.as_str())
                }
                (None, source) => source.to_string(),
            };
            let at = super::approvals::now_timestamp();
            let entry = audit_entry(
                ApprovalAuditEvent::Used,
                None,
                None,
                Some(format!(
                    "captcha solve {attempt_id} on {}: Settled by workspace policy revision {}, key {key}, context session",
                    step.site.as_deref().unwrap_or(""),
                    document.revision
                )),
            );
            let revision = document.revision;
            let store = LoginRequestStore::new(db, tenant);
            store
                .update_approval(record.id, |current, stored| {
                    if !current.is_pending()
                        || stored.get("revision").and_then(|value| value.as_u64()).unwrap_or(0)
                            != revision
                    {
                        return Err(ah_local_db::Error::generic(
                            "Cannot transition: the policy changed",
                        ));
                    }
                    let mut uses: std::collections::BTreeMap<
                        String,
                        Vec<ah_rest_api_contract::PolicyUse>,
                    > = stored
                        .get("uses")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|error| ah_local_db::Error::generic(error.to_string()))?
                        .unwrap_or_default();
                    uses.entry(key.clone()).or_default().push(ah_rest_api_contract::PolicyUse {
                        at: at.clone(),
                        request_id: attempt_id.to_string(),
                        capability: Capability::SolveCaptcha.name().to_string(),
                        amount_minor: None,
                        cancelled: false,
                    });
                    set_field(stored, "uses", &uses)?;
                    push_audit(stored, &entry)?;
                    Ok(None)
                })
                .await
                .map_err(store_error)?;
            Ok(Some(CaptchaCover::CoveredByPolicy {
                policy_id: record.id.0.to_string(),
                revision,
                key,
            }))
        }
    }
}

// =============================================================================
// Settling the pending requests a loosening would settle (APR-AREQ10)
// =============================================================================

/// Pending settlements are of a workspace policy: the organization's only
/// caps.
fn require_workspace_scope(scope: &str) -> ServerResult<()> {
    match parse_scope(scope)? {
        PolicyScope::Workspace => Ok(()),
        PolicyScope::Org => Err(ServerError::BadRequest(
            "pending settlements are of a workspace policy; the organization policy only caps"
                .to_string(),
        )),
    }
}

/// The pending requests of `workspace`'s policy that the policy in force
/// would settle: waiting for a person (no grant or policy window running) and
/// `unattended` within their entries' limits now. A request of a workspace
/// with its own policy is the workspace's; one of a workspace without, or of
/// no session, is the tenant default's.
async fn pending_settlements(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    workspace: Option<&str>,
) -> ServerResult<(u64, Vec<(LoginRequestRecord, PendingSettlement)>)> {
    let revision = policy_revision(state.db.as_ref(), tenant, workspace).await?;
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let pending = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            status: Some(DbStatus::Pending),
            ..Default::default()
        })
        .await?;
    let (_role, authority) = state
        .grantee_resolver
        .resolve_in_workspace(principal.0.as_ref(), tenant, workspace)
        .await;
    let mut out = Vec::new();
    for record in pending {
        let Ok(document) = super::approvals::approval_document(&record) else {
            continue;
        };
        if document.decision.is_some()
            || document.pending_grant.is_some()
            || document.pending_policy.is_some()
        {
            continue;
        }
        let own = match record.session_id.as_deref() {
            Some(session) => session_workspace(state.db.as_ref(), tenant, session).await?,
            None => None,
        };
        // Whose policy the request reads: its workspace's own, or the
        // tenant default.
        let reads = match &own {
            Some(uid) => find_policy(state.db.as_ref(), tenant, PolicyScope::Workspace, Some(uid))
                .await?
                .map(|_| uid.clone()),
            None => None,
        };
        if reads.as_deref() != workspace {
            continue;
        }
        let Some(category) = RequestCategory::parse(&document.category) else {
            continue;
        };
        let also: Vec<RequestCategory> = document
            .also_requires
            .iter()
            .filter_map(|raw| RequestCategory::parse(raw))
            .collect();
        let verdict = judge_step(
            state,
            tenant,
            record.session_id.as_deref(),
            own.as_deref(),
            category,
            &also,
            &document.step,
        )
        .await?;
        let StepVerdict::Unattended(plan) = verdict else {
            continue;
        };
        // Approving it as the admin's own approval needs what approving it one
        // by one needs: every category, and a spend envelope that covers it.
        let mut why_not = None;
        let holds = authority.authenticated && authority.bound_identity;
        for needed in std::iter::once(category).chain(also.iter().copied()) {
            if !(holds && authority.holds(needed)) {
                why_not = Some(format!("approving it needs the {} grant", needed.as_str()));
                break;
            }
        }
        if why_not.is_none() && category == RequestCategory::SpendApprove {
            if let Some(envelope) = &authority.spend_envelope {
                let usd = match (
                    document.step.amount_minor,
                    document.step.currency.as_deref(),
                ) {
                    (Some(amount), Some(currency)) if currency.eq_ignore_ascii_case("USD") => {
                        Some(amount as f64 / 100.0)
                    }
                    _ => None,
                };
                if !envelope.covers(usd) {
                    why_not = Some("the amount is outside your spend envelope".to_string());
                }
            }
        }
        out.push((
            record.clone(),
            PendingSettlement {
                request_id: record.id.0.to_string(),
                summary: document.step.summary.clone(),
                capabilities: plan
                    .items
                    .iter()
                    .map(|item| item.capability.name().to_string())
                    .collect(),
                approvable: why_not.is_none(),
                why_not,
            },
        ));
    }
    Ok((revision, out))
}

/// GET /api/v1/capability-policy/{scope}/pending-settlements: the pending
/// requests the policy in force would settle, for the WebUI's "settle the N
/// pending requests" after a loosening (APR-AREQ10).
#[utoipa::path(
    get,
    path = "/api/v1/capability-policy/{scope}/pending-settlements",
    params(
        ("scope" = String, Path, description = "`workspace`: settlements are of a workspace policy"),
        ("workspace" = Option<String>, Query, description = "The workspace (`ws_<ULID>`); absent: the tenant default")
    ),
    responses(
        (status = 200, description = "The pending requests the policy would settle, and whether the caller may approve each", body = PendingSettlements),
        (status = 403, description = "An agent's credential", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such workspace in the tenant's catalog", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn list_pending_settlements(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(scope): Path<String>,
    Query(query): Query<CapabilityPolicyQuery>,
) -> ServerResult<Json<PendingSettlements>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(&caller, "pending settlements are a person's to see")?;
    require_workspace_scope(&scope)?;
    let workspace = queried_workspace(&state, &tenant, &query).await?;
    let (revision, found) =
        pending_settlements(&state, &tenant, &principal, workspace.as_deref()).await?;
    Ok(Json(PendingSettlements {
        revision,
        items: found.into_iter().map(|(_, item)| item).collect(),
        settled: Vec::new(),
    }))
}

/// POST /api/v1/capability-policy/{scope}/pending-settlements: settle the
/// pending requests the caller selected among those the policy in force would
/// settle, each recorded as the caller's own approval (`decision.kind =
/// person`), with everything approving it by hand needs: the category, the
/// spend envelope and the person credential of APR-AREQ6, confirmed per
/// request (APR-AREQ10). A request not selected, not one the policy would
/// settle, or one the caller may not approve stays pending.
#[utoipa::path(
    post,
    path = "/api/v1/capability-policy/{scope}/pending-settlements",
    params(
        ("scope" = String, Path, description = "`workspace`: settlements are of a workspace policy"),
        ("workspace" = Option<String>, Query, description = "The workspace (`ws_<ULID>`); absent: the tenant default")
    ),
    request_body = ah_rest_api_contract::SettlePendingRequests,
    responses(
        (status = 200, description = "The selected requests considered, and those approved", body = PendingSettlements),
        (status = 403, description = "An agent's credential, or no person credential (APR-AREQ6)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such workspace in the tenant's catalog", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn settle_pending_requests(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(scope): Path<String>,
    Query(query): Query<CapabilityPolicyQuery>,
    headers: HeaderMap,
    Json(selection): Json<ah_rest_api_contract::SettlePendingRequests>,
) -> ServerResult<Json<PendingSettlements>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(&caller, "only a person settles pending requests")?;
    require_workspace_scope(&scope)?;
    let selected: std::collections::BTreeSet<&str> =
        selection.request_ids.iter().map(|id| id.trim()).collect();
    let workspace = queried_workspace(&state, &tenant, &query).await?;
    let (revision, found) =
        pending_settlements(&state, &tenant, &principal, workspace.as_deref()).await?;
    let mut settled = Vec::new();
    let mut items = Vec::new();
    for (record, mut item) in found {
        if !selected.contains(item.request_id.as_str()) {
            continue;
        }
        if item.approvable {
            let decided = Box::pin(super::approvals::decide_approval_request(
                Extension(tenant.clone()),
                Extension(principal.clone()),
                Extension(tenant_principal.clone()),
                sdk.clone(),
                State(state.clone()),
                Path(record.id.0.to_string()),
                headers.clone(),
                Json(ah_rest_api_contract::ApprovalDecisionRequest {
                    decision: ah_rest_api_contract::ApprovalVerdict::Approve,
                    edited_text: None,
                    reason: Some(format!(
                        "settled with the pending requests the workspace policy revision {revision} would settle"
                    )),
                }),
            ))
            .await;
            match decided {
                Ok(_) => settled.push(item.request_id.clone()),
                Err(error) => {
                    item.approvable = false;
                    item.why_not = Some(error.to_string());
                }
            }
        }
        items.push(item);
    }
    Ok(Json(PendingSettlements {
        revision,
        items,
        settled,
    }))
}
