// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX13/EX14 — the REST server CONSUMES the structured `ExtensionsRequest`.**
//!
//! The REST task-creation contract already carries a structured
//! [`ExtensionsRequest`] (`with: {name, version?, options?}`, `without`, per-role
//! `roles`), but the task-creation seam used to ignore it. This module is the
//! server-side consumption seam: at task creation it
//!
//! 1. **resolves** the effective session-affecting Extension set through the SHARED
//!    EX12 enablement resolver ([`ah_extensions::resolve_enablement`]) over the
//!    merged `extensions` fragment (the org's database `extensions` fragment) plus the
//!    request's `with`/`without` — so a disabled `affects_sessions = true` Extension
//!    is excluded (the EX16 fail-safe, preserved), and paid Extensions clear the
//!    entitlement gate;
//! 2. **threads the per-task `options`** into materialization through the SHARED
//!    translator ([`ah_agents::extensions_translate::translate_with_options`]), so an
//!    operator-selected option value reaches the materialized skill / MCP
//!    artifact via `${options.<key>}` — not only the manifest default; and
//! 3. **materializes the per-role sets** ([`ah_extensions::role::resolve_role_extensions`]):
//!    each role's effective set is `UNION(task session set, role set) \
//!    role.without`, materialized under its own role-scoped root in the task's
//!    workspace.
//!
//! It reuses the SAME `ah_extensions` / `ah_agents` functions as the `ah-cli`
//! local-launch path (`crates/ah-cli/src/agent/extensions_launch.rs`); the server
//! path differs only in WHERE the merged fragment + options + roles come from
//! (the REST request + the org's database `extensions` fragment) and WHERE
//! materialization lands (the provisioned task workspace). The resolver and the
//! translate seam are shared crates — no resolution / translation logic is
//! reimplemented here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_agents::extensions_translate::{self, MaterializedArtifact, McpDelivery};
use ah_agents::mcp_config::McpServerConfig;
use ah_domain_types::AgentSoftware;
use ah_extensions::enablement::{DisabledExclusion, ExtensionFacts, resolve_enablement};
use ah_extensions::entitlement::EntitlementDecision;
use ah_extensions::role::{ResolvedRoleExtensions, resolve_role_extensions};
use ah_extensions::store::{ExtensionStore, link_note, ref_name};
use ah_extensions::{EntitlementSource, Extension, InMemoryEntitlementSource, load_extension};
use ah_local_db::Database;
use ah_prompt_assembly::RoleSelection;
use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry, RoleExtensionsRequest};
use anyhow::{Context, Result, anyhow};
use serde_json::Value as Json;

/// Whether `error`, returned by [`consume_task_extras`] or
/// [`consume_task_extras_with_builtins`], is the **final
/// enablement-resolution step** refusing the task's Extension set (two
/// providers of an exclusive slot, a missing contract option, an unmet
/// `depends_on`, an effective `conflicts`): a configuration error that refuses
/// the session's launch (`specs/Extensions.md` §"Slots"), as opposed to a
/// materialization failure the executor tolerates.
pub fn is_enablement_refusal(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ah_extensions::enablement::FinalStepFailures>().is_some()
}

/// One resolved, loaded Extension plus the directory it was loaded from (the server
/// analog of the CLI `ResolvedExtension`).
struct ResolvedExtension {
    extra: Extension,
    dir: PathBuf,
}

/// The injectable seam that resolves a `secret-ref` option's **reference** (the
/// name of a vault-backed credential) to its secret value, so a
/// credential-bearing Extension can be materialized with the real secret threaded
/// into its `${options.<key>}` interpolation — never storing plaintext in the
/// org config / database, exactly as the local `ah-cli` launch path resolves a
/// `secret-ref` option through the device vault
/// (`ah extensions options --resolve` / `open_service_secret_by_name`).
///
/// The reference contract mirrors the launch-time injector: a resolver looks up
/// the credential by its `name` and returns the secret, fail-closed on
/// missing/ambiguous. Returning `Ok(None)` means "this reference is not
/// resolvable here" (the consumer fails closed rather than materialize a broken
/// artifact); returning `Err` propagates a fail-closed error.
///
/// **Production boundary.** The REST server process holds no device vault (it has
/// no `ah-vault` dependency and no interactive unlock), so the executor injects
/// **no** resolver today: a `secret-ref` option's reference is left in place
/// (never a plaintext secret) and its resolution is deferred to launch-time
/// credential injection on the executor host, where the daemon-synced team vault
/// lives. This seam completes the materialization contract so a deployment that
/// *can* reach a credential store (a future executor-side service vault) wires a
/// real resolver here, and so the behavior is verifiable under test.
pub trait SecretRefResolver: Send + Sync {
    /// Resolve a `secret-ref` credential `reference` (its vault credential name)
    /// to the secret value, or `Ok(None)` when it cannot be resolved here.
    fn resolve(&self, reference: &str) -> Result<Option<String>>;
}

/// The materialized outcome for one role's effective Extension set.
#[derive(Debug, Default)]
pub struct RoleConsumed {
    /// The role's effective Extension references (`UNION(task set, role set) \ without`).
    pub effective: Vec<String>,
    /// Extensions named for the role that were rejected by the EX14 eligibility gate.
    pub ineligible: Vec<String>,
    /// The root the role's artifacts were materialized under.
    pub root: PathBuf,
    /// The native artifacts written for this role.
    pub artifacts: Vec<MaterializedArtifact>,
}

/// The result of consuming a task's structured [`ExtensionsRequest`]: the resolved
/// per-task set (with its materialized artifacts), the per-role materializations,
/// and the disabled-state exclusions surfaced for audit.
#[derive(Debug, Default)]
pub struct ConsumedExtensions {
    /// The resolved session-affecting Extension references for the task.
    pub session_extras: Vec<String>,
    /// The native artifacts materialized for the per-task set.
    pub artifacts: Vec<MaterializedArtifact>,
    /// Per-role effective sets + their materializations, keyed by role name.
    pub roles: BTreeMap<String, RoleConsumed>,
    /// Extensions excluded by the disabled-state clamp (EX16), by name.
    pub disabled: Vec<DisabledExclusion>,
    /// The root the per-task artifacts were materialized under.
    pub root: PathBuf,
    /// The per-task set's MCP servers that reach the agent through its launch
    /// rather than through a file in the workspace
    /// ([`extensions_translate::McpDelivery::SessionLaunchConfig`]; Claude Code). The
    /// executor writes them into a file of the session's own and passes it to the
    /// launch as `--mcp-config` (`TaskExecutor::session_extension_mcp_config`).
    pub launch_mcp_servers: Vec<McpServerConfig>,
    /// The Extension directories of the per-task set's connectors that the
    /// executor hands to the launcher it spawns
    /// ([`ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV`];
    /// [`ah_extensions::gateway_launch::is_handed_off_connector`]): those declaring
    /// a credential and those declaring `shield_patterns`.
    ///
    /// A credential is brokered (Department SaaS Connectors M7d, decision G):
    /// this server, which holds no vault, materializes none of them, and the
    /// launcher starts the session's egress broker for them, puts their
    /// placeholders (`ah_broker_ref:<svc>:<cred>`) into their declared targets
    /// and gives their servers the broker's proxy and CA. A shield pattern runs
    /// in the session's LLM proxy (M7f, decision E), which this server does not
    /// run: the launcher hands the patterns of these connectors to the proxy it
    /// wraps the agent in, or refuses the launch.
    pub handed_off_connectors: Vec<PathBuf>,
}

/// Load the merged configuration document a session resolves — its `extras`
/// subtree is the EX11 key model (`extensions.<name>.enabled` / `.disabled` /
/// `.options`) the EX12 resolver reads.
///
/// A task this server launches resolves its own configuration
/// ([`crate::task_config::resolve_task_configuration`] over `task`, its
/// inputs): the host files, its workspace's selected workspace file, its
/// repository's files and the database layers its scope selects — the same
/// resolution its launcher makes (`specs/Configuration.md` § "Per-task
/// resolution"). A caller with no task (a request that names no workspace)
/// passes `None` and gets the database layers alone: the organization's, and
/// the session's team and workspace layers when it has them
/// ([`crate::config::DbLayerSelectors::for_session`]), so an Extension a DB
/// workspace value enables reaches that workspace's sessions and no other's.
pub(crate) async fn merged_config_for_session(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    task: Option<&crate::task_config::TaskConfigInputs>,
    builtin_defaults: Option<config_core::InjectedLayer>,
) -> Result<config_core::Resolved> {
    if let Some(task) = task {
        return crate::task_config::resolve_task_configuration_blocking(
            task.clone(),
            builtin_defaults.into_iter().collect(),
        )
        .await;
    }
    let selectors = crate::config::DbLayerSelectors::for_session(scope);
    crate::config::resolve_database_configuration_with(
        db,
        &selectors,
        builtin_defaults.into_iter().collect(),
    )
    .await
}

/// The per-task option selections the structured `with` entries carry, keyed
/// by Extension name (an entry with no options contributes nothing; a name
/// listed twice merges, the later entry winning a key).
///
/// The structured counterpart of the CLI's inline `--with name:key=value`
/// form, shared by materialization and prompt assembly.
pub(crate) fn with_options(
    with: &[ExtensionsWithEntry],
) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut per_task: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for entry in with {
        if let Some(options) = entry.options.as_ref().filter(|options| !options.is_empty()) {
            per_task
                .entry(entry.name.clone())
                .or_default()
                .extend(options.iter().map(|(key, value)| (key.clone(), value.clone())));
        }
    }
    per_task
}

/// One role's selection on a task request (`extras.roles.<role>`, EX14): its
/// `with` references, its `without` names and its `with` entries' options.
///
/// Materialization and prompt assembly both read a role's selection through
/// this, and both layer its options over the task's with
/// [`RoleSelection::options_over`], so a role's skills and its prompt
/// fragments come from the same set with the same options.
fn role_selection(request: &RoleExtensionsRequest) -> RoleSelection {
    RoleSelection {
        with: request.with.iter().map(ExtensionsWithEntry::reference).collect(),
        without: request.without.clone(),
        options: with_options(&request.with),
    }
}

/// Every role's selection on a task request, by role.
pub(crate) fn role_selections(request: &ExtensionsRequest) -> BTreeMap<String, RoleSelection> {
    request
        .roles
        .iter()
        .map(|(role, selection)| (role.clone(), role_selection(selection)))
        .collect()
}

/// Build the per-Extension **option override map** threaded into the translator: the
/// stored per-scope `extensions.<name>.options.<key>` values from the merged
/// fragment, with the per-task option selections (`per_task`, by Extension
/// name: [`with_options`], or a role's [`RoleSelection::options_over`]) layered
/// on top (per-task wins). Extensions with no stored or per-task options are
/// omitted.
///
/// Mirrors `extensions_launch::build_launch_option_overrides`, which reads the
/// per-task overrides off the CLI's inline `--with name:key=value` string form.
fn build_option_overrides(
    merged: &Json,
    resolved: &[ResolvedExtension],
    per_task: &BTreeMap<String, BTreeMap<String, String>>,
    secret_ref_resolver: Option<&(dyn SecretRefResolver + Sync)>,
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for item in resolved {
        let name = item.extra.name();
        let mut overrides: BTreeMap<String, String> = BTreeMap::new();
        if let Some(options) = merged
            .get("extensions")
            .and_then(|e| e.get(name))
            .and_then(|n| n.get("options"))
            .and_then(|o| o.as_object())
        {
            for (key, value) in options {
                if let Some(text) = json_scalar_to_string(value) {
                    overrides.insert(key.clone(), text);
                }
            }
        }
        if let Some(task) = per_task.get(name) {
            for (key, value) in task {
                overrides.insert(key.clone(), value.clone());
            }
        }

        // Resolve `secret-ref` option values (a credential reference name) to
        // the real secret via the injected resolver, so the credential reaches
        // the materialized `${options.<key>}` artifact — while the stored config
        // / database keeps only the reference (never plaintext). A `secret-ref`
        // whose value is unresolvable fails closed rather than materializing a
        // broken artifact. With NO resolver (the current server default), the
        // reference is left in place, deferred to launch-time injection on the
        // executor — never a plaintext secret in config or on disk.
        for (key, value) in overrides.iter_mut() {
            if !item.extra.manifest.option_is_secret_ref(key) {
                continue;
            }
            if let Some(resolver) = secret_ref_resolver {
                match resolver.resolve(value).with_context(|| {
                    format!(
                        "resolving secret-ref option '{key}' of Extension '{name}' → credential \
                         '{value}'"
                    )
                })? {
                    Some(secret) => *value = secret,
                    None => {
                        return Err(anyhow!(
                            "refusing to materialize: secret-ref option '{key}' of Extension \
                             '{name}' names credential '{value}', which the credential resolver \
                             could not resolve (fail-closed, no plaintext written)"
                        ));
                    }
                }
            }
        }

        if !overrides.is_empty() {
            out.insert(name.to_string(), overrides);
        }
    }
    Ok(out)
}

/// Render a stored option JSON scalar (`string`/`bool`/`int`) as the string form
/// `${options.<key>}` interpolation substitutes.
pub(crate) fn json_scalar_to_string(value: &Json) -> Option<String> {
    match value {
        Json::String(s) => Some(s.clone()),
        Json::Bool(b) => Some(b.to_string()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Load every reference from the store, fail-closed on a missing / unresolvable
/// Extension (no partial materialization).
fn load_resolved(refs: &[String], store: &dyn ExtensionStore) -> Result<Vec<ResolvedExtension>> {
    let mut out = Vec::with_capacity(refs.len());
    for reference in refs {
        let dir = ref_name(reference).and_then(|name| store.extra_dir(&name)).ok_or_else(|| {
            anyhow!(
                "refusing to materialize: Extension '{reference}' is not available (no source \
                 directory found) (fail-closed){}",
                link_note(store, [reference.as_str()])
            )
        })?;
        let extra = load_extension(&dir)
            .with_context(|| format!("Extension '{reference}' is unresolvable (fail-closed)"))?;
        out.push(ResolvedExtension { extra, dir });
    }
    Ok(out)
}

/// Translate the resolved Extensions (threading the per-Extension option overrides) and
/// materialize their native artifacts under `root`, reusing the SHARED translate
/// seam ([`translate_with_options`](extensions_translate::translate_with_options)).
///
/// With `for_launch` (the task's own session set), MCP servers go the way the
/// agent's launch takes them ([`extensions_translate::launch_mcp_delivery`]): for
/// Claude Code they are returned for the session's `--mcp-config` and no
/// `.mcp.json` is written into the workspace. A role's set (materialized under
/// its own root for the role's sessions) keeps the native file.
fn translate_and_materialize(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
    for_launch: bool,
    session_id: Option<&str>,
) -> Result<(Vec<MaterializedArtifact>, Vec<McpServerConfig>)> {
    // Department SaaS Connectors operator decision C (2026-11-08), as M7d
    // leaves it: refuse a write-gated connector whose credential would reach
    // the sandbox in cleartext, before anything is translated or written. The
    // task's own set is handed to the launcher, which brokers every connector
    // credential (decision G; [`ConsumedExtensions::handed_off_connectors`]), so it
    // is refused only where no broker runs (a platform without one). A role's
    // set is materialized for the role's sessions, to which nothing hands its
    // connectors, so there it is still refused.
    let delivery = if for_launch && cfg!(unix) {
        ah_extensions::gateway_launch::ConnectorCredentialDelivery::Brokered
    } else {
        ah_extensions::gateway_launch::ConnectorCredentialDelivery::Cleartext
    };
    ah_extensions::gateway_launch::refuse_cleartext_write_gated_credentials(
        resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
        delivery,
    )?;
    // Decision B, widened by Department SaaS Connectors § "Every connector
    // call has a session": every connector runs only for a session, here the
    // task's own (the executor always passes it). A launch without one, which
    // only `consume_task_extras` makes, is refused for any connector.
    ah_extensions::gateway_launch::require_session_for_connectors(
        resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
        session_id,
    )?;
    // Department SaaS Connectors operator decisions F3 and E (M7f): a
    // third-party session's credentialed connectors are refused, and so is a
    // connector with `shield_patterns` in a role's set (nothing hands those to
    // a role session's LLM proxy), before anything is written. The task's own
    // set has its patterns resolved here, so an unknown name refuses the
    // launch before anything is written; the launcher this server spawns is
    // handed those connectors and runs their patterns in the session's LLM
    // proxy ([`ConsumedExtensions::handed_off_connectors`]). The executor runs the
    // same checks earlier, before the workspace is provisioned
    // ([`refuse_unlaunchable_connector_set`]); this one also covers a
    // relaunch.
    refuse_connector_set_on_server_launch(
        resolved,
        ah_config_types::session_trust::third_party_grant_presence_from_env(),
        if for_launch {
            ConnectorSetUse::TaskSet(ServerLaunchRoute::ThisServer)
        } else {
            ConnectorSetUse::RoleSet
        },
    )?;
    let sources: Vec<extensions_translate::ExtensionPayload<'_>> = resolved
        .iter()
        .map(|item| extensions_translate::ExtensionPayload::new(&item.extra, &item.dir))
        .collect();
    let mut outcome =
        extensions_translate::translate_with_options(&sources, agent, version, option_overrides)
            .with_context(|| {
                format!("translating {} Extension(s) for {agent:?}", resolved.len())
            })?;
    if for_launch {
        outcome = outcome.for_launch();
    }
    // Department SaaS Connectors M3: a connector's MCP server runs behind the
    // Connector Tool Gateway on this path too, so its `[connector_policy]` tiers
    // are enforced whoever launched the task. Fail closed (before anything is
    // written) when a connector server cannot be proxied or no `ah` can run the
    // gateway.
    let connectors = ah_extensions::gateway_launch::connector_servers(
        resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
    );
    if !connectors.is_empty() {
        let ah = ah_extensions::gateway_launch::gateway_executable()?;
        ah_extensions::gateway_launch::wrap_connector_servers(
            &mut outcome.mcp_servers,
            &connectors,
            &ah,
            session_id,
            ah_config_types::session_trust::third_party_grant_presence_from_env(),
        )?;
    }
    let artifacts = extensions_translate::materialize(&outcome, root)
        .with_context(|| format!("materializing Extensions under {}", root.display()))?;
    let launch_servers = if outcome.mcp_delivery == McpDelivery::SessionLaunchConfig {
        outcome.mcp_servers.clone()
    } else {
        Vec::new()
    };
    Ok((artifacts, launch_servers))
}

/// Where a REST server's task runs its agent, as far as the server can tell
/// before the session's workspace is provisioned (Department SaaS Connectors
/// M7f, operator decision E; `TaskExecutor::connector_check_route`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerLaunchRoute {
    /// This server launches the agent itself, through the launcher it spawns
    /// (`ah <agent>`, `ah agent start` or `ah acp client`). It is handed the
    /// task's connectors ([`ConsumedExtensions::handed_off_connectors`]) and runs
    /// their `shield_patterns` in the session's LLM proxy. This is also the
    /// route of a task another server handed to this one over REST: this
    /// server receives it as a task of its own.
    ThisServer,
    /// The task's image starting point is launched by a launcher that returns
    /// a local workspace (this server then launches the agent, as on
    /// [`Self::ThisServer`]) or a remote REST access point, and never runs the
    /// session itself. The remote REST hand-off (`dispatch_remote_rest_task`)
    /// delivers the task's Extension selection as the target task's
    /// `extensions` (SaaS M8 slice B1), and the target server, which receives
    /// it as a task of its own, resolves it and shields it on
    /// [`Self::ThisServer`] (M7f S2). The patterns are resolved here too, so an
    /// unknown name refuses the task before anything is launched.
    MayHandOffOverRest,
    /// The task's image starting point may be launched as a child session in
    /// a cloud VM (a delegated VM: the launcher runs the agent in the guest,
    /// whose executor daemon starts it), or its launch cannot be told before
    /// provisioning (no launcher, or a starting point that does not resolve),
    /// which fails closed. Nothing delivers the selection to the guest yet
    /// (M7f S3, after SaaS M8 slice B2); see [`DELEGATED_VM_UNSHIELDED_WHY`].
    MayRunInDelegatedVm,
}

/// Which of a REST server's task's Extension sets a check is applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectorSetUse {
    /// The task's own session set, launched on the route given.
    TaskSet(ServerLaunchRoute),
    /// A role's effective set, materialized for the role's sessions.
    RoleSet,
}

/// Why a task that may run in a delegated VM
/// ([`ServerLaunchRoute::MayRunInDelegatedVm`]) is refused a connector
/// declaring `shield_patterns`, for the shared M7f refusal
/// ([`ah_extensions::gateway_launch::refuse_shield_patterns_without_a_shielding_proxy`]).
/// The remote REST hand-off is not refused: it delivers the selection, and
/// the receiving server shields it (M7f S2).
pub const DELEGATED_VM_UNSHIELDED_WHY: &str = "the task's image starting point may run the session as a child session in a cloud VM, \
     and that hand-off does not yet deliver the task's Extension selection to the guest that \
     runs the session's LLM proxy";

/// Why a role's set is refused a connector declaring `shield_patterns`: the
/// role's set is materialized for the role's sessions, and nothing hands its
/// connectors (or their patterns) to a role session's LLM proxy, as nothing
/// hands them its credentials.
pub const ROLE_SET_UNSHIELDED_WHY: &str = "the connector is in a role's Extension set, which is materialized for the role's \
     sessions, and nothing hands a role's connector shield patterns to those sessions' LLM \
     proxies";

/// The checks a REST server's task launch runs on a connector set before
/// anything is written, as the CLI's launch runs them, through the same shared
/// functions so the two paths cannot disagree:
///
/// - decision F3: a `third_party_no_store` session (`grant` present) is
///   refused every connector that declares a credential;
/// - M7f, decision E: on [`ServerLaunchRoute::ThisServer`] and
///   [`ServerLaunchRoute::MayHandOffOverRest`] the task set's
///   `shield_patterns` are resolved in the department registry (an unknown
///   name refuses), since the launcher this server spawns, or the target
///   server the remote REST hand-off delivers the selection to, runs them in
///   the session's LLM proxy (S1, S2); a task that
///   [`ServerLaunchRoute::MayRunInDelegatedVm`], and every role set, is
///   refused any connector that declares one ([`DELEGATED_VM_UNSHIELDED_WHY`],
///   [`ROLE_SET_UNSHIELDED_WHY`]).
fn refuse_connector_set_on_server_launch(
    resolved: &[ResolvedExtension],
    grant: ah_config_types::session_trust::ThirdPartyGrantPresence,
    set: ConnectorSetUse,
) -> Result<()> {
    let manifests = || resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest));
    ah_extensions::gateway_launch::refuse_credentialed_connectors_in_third_party_session(
        manifests(),
        grant,
    )?;
    match set {
        ConnectorSetUse::TaskSet(
            ServerLaunchRoute::ThisServer | ServerLaunchRoute::MayHandOffOverRest,
        ) => {
            ah_extensions::gateway_launch::connector_shield_patterns(manifests())?;
        }
        ConnectorSetUse::TaskSet(ServerLaunchRoute::MayRunInDelegatedVm) => {
            ah_extensions::gateway_launch::refuse_shield_patterns_without_a_shielding_proxy(
                manifests(),
                DELEGATED_VM_UNSHIELDED_WHY,
            )?;
        }
        ConnectorSetUse::RoleSet => {
            ah_extensions::gateway_launch::refuse_shield_patterns_without_a_shielding_proxy(
                manifests(),
                ROLE_SET_UNSHIELDED_WHY,
            )?;
        }
    }
    Ok(())
}

/// Refuse a task whose effective Extension set — the task's session set and
/// every role's set, resolved exactly as [`consume_task_extras_with_builtins`]
/// resolves them — contains a connector this server cannot launch on `route`
/// ([`refuse_connector_set_on_server_launch`]): one declaring a credential
/// when `grant` is present (the session is `third_party_no_store`; operator
/// decision F3); one declaring an unknown shield pattern; and one declaring
/// `shield_patterns` in a role's set, or in the task's set when the task
/// [`ServerLaunchRoute::MayRunInDelegatedVm`] (Department SaaS Connectors M7f,
/// operator decision E).
///
/// The executor calls this before the session's workspace is provisioned and
/// before the launch is routed (local, remote REST executor or delegated VM),
/// so a refused task has no side effect at all. Only this refusal is an
/// error: a set that does not resolve returns `Ok`, and an Extension of it
/// that does not load is skipped while the rest are still checked, because
/// consumption, which runs next on a local launch, reports those with the
/// established refusal (and its tests).
pub async fn refuse_unlaunchable_connector_set(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    request: &ExtensionsRequest,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    grant: ah_config_types::session_trust::ThirdPartyGrantPresence,
    route: ServerLaunchRoute,
) -> Result<()> {
    refuse_unlaunchable_task_connector_set(
        db,
        scope,
        None,
        request,
        store,
        entitlement,
        grant,
        route,
    )
    .await
}

/// [`refuse_unlaunchable_connector_set`] over the configuration of the task
/// whose inputs are `task` ([`merged_config_for_session`]).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn refuse_unlaunchable_task_connector_set(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    task: Option<&crate::task_config::TaskConfigInputs>,
    request: &ExtensionsRequest,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    grant: ah_config_types::session_trust::ThirdPartyGrantPresence,
    route: ServerLaunchRoute,
) -> Result<()> {
    let Ok(ResolvedSessionSet {
        enablement: Some(enablement),
        ..
    }) = resolve_session_set(
        db,
        scope,
        task,
        request,
        store,
        store.default_enablement_layer(),
        entitlement,
    )
    .await
    else {
        return Ok(());
    };
    let facts = |name: &str| ExtensionFacts::from_store(store, name);
    let mut role_names: Vec<String> = Vec::new();
    for (role, selection) in role_selections(request) {
        let role_set = resolve_role_extensions(
            &role,
            &enablement.session_extras,
            &selection.with,
            &selection.without,
            facts,
        );
        for name in role_set.effective {
            if !role_names.contains(&name) {
                role_names.push(name);
            }
        }
    }
    // Load each Extension on its own: one that does not load is consumption's
    // to report, and must not hide a connector beside it that does load and
    // would be refused (a remote or delegated route never runs consumption
    // here).
    let load_each = |names: &[String]| -> Vec<ResolvedExtension> {
        names
            .iter()
            .filter_map(|name| load_resolved(std::slice::from_ref(name), store).ok())
            .flatten()
            .collect()
    };
    refuse_connector_set_on_server_launch(
        &load_each(&enablement.session_extras),
        grant,
        ConnectorSetUse::TaskSet(route),
    )?;
    refuse_connector_set_on_server_launch(&load_each(&role_names), grant, ConnectorSetUse::RoleSet)
}

/// Pre-resolve the paid-SKU entitlement decisions the EX12 resolver would query,
/// **off the async worker**, into a cached in-memory source.
///
/// The production [`EntitlementSource`] (`PlatformEntitlementSource`) makes a
/// **blocking** `ureq` HTTP call inside its synchronous `is_entitled`. Because
/// `resolve_enablement` invokes that clamp inline, calling it directly on a tokio
/// worker would block the worker for the duration of the HTTP request (up to
/// ~5s). Instead we:
///
/// 1. collect the unique paid SKUs among the candidate Extensions (a *superset* of
///    what the resolver queries — over-collecting only adds a cheap blocking
///    lookup, it never changes a decision, since the resolver only consults the
///    source for candidates it actually routes). Free Extensions carry no SKU and are
///    skipped, so a free / no-paid task performs **zero** `spawn_blocking` work;
/// 2. resolve each unique SKU's decision via [`tokio::task::spawn_blocking`], so
///    the blocking HTTP runs on the blocking pool. K concurrent paid resolutions
///    thus run in parallel on the blocking pool rather than serializing on — or
///    blocking — the async workers; and
/// 3. seed an [`InMemoryEntitlementSource`] with the decisions, preserving the
///    EXACT fail-closed semantics: `Entitled` ⇒ grant; `NotEntitled` ⇒ default
///    deny; `Unknown` or a transport `Err` ⇒ recorded `Unknown` (still refused).
///    The returned source's lookups are then instant + non-blocking when
///    `resolve_enablement` consults it inline.
pub(crate) async fn preresolve_paid_entitlements<F>(
    merged: &Json,
    with_refs: &[String],
    org_id: &str,
    facts: &F,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> Result<InMemoryEntitlementSource>
where
    F: Fn(&str) -> Option<ExtensionFacts>,
{
    // Candidate names: the merged enabled base plus every `--with` addition — a
    // superset of the session + workspace candidates the resolver routes.
    let mut candidate_names: BTreeSet<String> = ah_extensions::fragment::enabled_flags(merged);
    for reference in with_refs {
        candidate_names.extend(ref_name(reference));
    }

    // The unique paid SKUs among those candidates (free Extensions have no SKU).
    let mut paid_skus: BTreeSet<String> = BTreeSet::new();
    for name in &candidate_names {
        if let Some(sku) = facts(name).and_then(|f| f.paid_sku) {
            paid_skus.insert(sku);
        }
    }

    let mut cache = InMemoryEntitlementSource::new();
    if paid_skus.is_empty() {
        // No paid candidates: skip the blocking pool entirely (no overhead for the
        // common free / no-extras task-creation path).
        return Ok(cache);
    }

    // Resolve each SKU's decision on the blocking pool, in parallel. Each
    // `spawn_blocking` occupies a blocking-pool thread (never an async worker) for
    // the duration of its HTTP call, so the async workers stay free to serve other
    // requests while the lookups are in flight.
    let mut handles = Vec::with_capacity(paid_skus.len());
    for sku in paid_skus {
        let source = Arc::clone(entitlement);
        let org = org_id.to_string();
        handles.push(tokio::task::spawn_blocking(move || {
            let decision = source.is_entitled(&org, &sku);
            (sku, decision)
        }));
    }

    for handle in handles {
        let (sku, decision) =
            handle.await.context("paid-Extension entitlement pre-resolve task panicked")?;
        match decision {
            Ok(EntitlementDecision::Entitled) => cache = cache.grant(org_id, &sku),
            // A positive not-entitled is the in-memory source's default; leave it.
            Ok(EntitlementDecision::NotEntitled { .. }) => {}
            // Unknown / undetermined stays fail-closed (the gate refuses Unknown).
            Ok(EntitlementDecision::Unknown { reason }) => {
                cache = cache.with_unknown(org_id, &sku, &reason)
            }
            // A transport `Err` is fail-closed too: record it as Unknown so the
            // gate refuses (mirrors `enforce_entitlement`'s `Err` arm).
            Err(error) => {
                cache = cache.with_unknown(
                    org_id,
                    &sku,
                    &format!("entitlement source error: {error:#}"),
                )
            }
        }
    }

    Ok(cache)
}

/// Consume a task's structured [`ExtensionsRequest`] at the REST task-creation seam:
/// resolve the effective session-affecting set via the SHARED EX12 resolver over
/// the org's merged `extensions` fragment + the request's `with`/`without`, thread
/// the per-task `options` into materialization, and materialize the per-role
/// sets under the provisioned `workspace_root`.
///
/// Returns `Ok(None)` when there is nothing to consume (no `with`, no `roles`,
/// and no enabled `extensions.<name>.enabled` key in the org fragment) — a strict
/// no-op that touches no workspace. **Fails closed** on a missing / unresolvable
/// Extension. A disabled `affects_sessions = true` Extension is excluded by the resolver
/// (EX16 fail-safe) and nothing is materialized for it.
///
/// This seam consumes without a session, so a set with a connector is
/// refused (Department SaaS Connectors § "Every connector call has a
/// session"); the executor consumes through
/// [`consume_task_extras_with_builtins`] with the task's session.
#[allow(clippy::too_many_arguments)]
pub async fn consume_task_extras(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    request: &ExtensionsRequest,
    store: &(dyn ExtensionStore + Sync),
    agent: AgentSoftware,
    version: &str,
    workspace_root: &Path,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    secret_ref_resolver: Option<&(dyn SecretRefResolver + Sync)>,
) -> Result<Option<ConsumedExtensions>> {
    consume_task_extras_in(
        db,
        scope,
        None,
        request,
        store,
        None,
        agent,
        version,
        workspace_root,
        entitlement,
        secret_ref_resolver,
        None,
    )
    .await
}

/// [`consume_task_extras`] over the installed store **with the built-in
/// Extensions** beneath it (Enabled-Practices EP1): built-ins resolve by name
/// ("installed by default"), and their declared default enablement merges as
/// the lowest-precedence layer of the session's configuration.
#[allow(clippy::too_many_arguments)]
pub async fn consume_task_extras_with_builtins(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    request: &ExtensionsRequest,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    agent: AgentSoftware,
    version: &str,
    workspace_root: &Path,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    secret_ref_resolver: Option<&(dyn SecretRefResolver + Sync)>,
    // The task's session, recorded on every proposal a connector's gateway
    // holds (`--session`).
    session_id: Option<&str>,
) -> Result<Option<ConsumedExtensions>> {
    consume_task_extras_for_task(
        db,
        scope,
        None,
        request,
        store,
        agent,
        version,
        workspace_root,
        entitlement,
        secret_ref_resolver,
        session_id,
    )
    .await
}

/// [`consume_task_extras_with_builtins`] over the configuration of the task
/// whose inputs are `task` ([`merged_config_for_session`]): what the executor
/// consumes a task it launches with.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn consume_task_extras_for_task(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    task: Option<&crate::task_config::TaskConfigInputs>,
    request: &ExtensionsRequest,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    agent: AgentSoftware,
    version: &str,
    workspace_root: &Path,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    secret_ref_resolver: Option<&(dyn SecretRefResolver + Sync)>,
    session_id: Option<&str>,
) -> Result<Option<ConsumedExtensions>> {
    consume_task_extras_in(
        db,
        scope,
        task,
        request,
        store,
        store.default_enablement_layer(),
        agent,
        version,
        workspace_root,
        entitlement,
        secret_ref_resolver,
        session_id,
    )
    .await
}

/// The session's merged configuration and its resolved Extension set: the
/// part of consumption that decides *which* Extensions a session has, shared
/// by materialization ([`consume_task_extras`]) and prompt assembly
/// ([`resolve_prompt_task_set`]) so the two cannot disagree.
pub(crate) struct ResolvedSessionSet {
    /// The merged configuration document (the database layers and the
    /// built-in defaults).
    pub merged: Json,
    /// Where each key of it came from.
    pub provenance: config_core::provenance::Provenance,
    /// The resolved enablement, or `None` when there was nothing to resolve
    /// (no request and no enabled key).
    pub enablement: Option<ah_extensions::enablement::ResolvedEnablement>,
}

/// Resolve the session's set: merge its configuration, run the shared EX12
/// resolver with the entitlement clamp pre-resolved off the async worker,
/// refuse a refused paid Extension, and run the final enablement step.
pub(crate) async fn resolve_session_set(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    task: Option<&crate::task_config::TaskConfigInputs>,
    request: &ExtensionsRequest,
    store: &(dyn ExtensionStore + Sync),
    builtin_defaults: Option<config_core::InjectedLayer>,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> Result<ResolvedSessionSet> {
    let resolved = merged_config_for_session(db, scope, task, builtin_defaults).await?;
    let merged = resolved.json;
    let provenance = resolved.provenance;
    let org_id = scope.org_id.as_str();

    // Strict no-op only when there is genuinely nothing to resolve.
    let has_enabled = !ah_extensions::fragment::enabled_flags(&merged).is_empty();
    if request.with.is_empty()
        && request.without.is_empty()
        && request.roles.is_empty()
        && !has_enabled
    {
        return Ok(ResolvedSessionSet {
            merged,
            provenance,
            enablement: None,
        });
    }

    // Classify an Extension by loading its manifest from the store (an unresolvable
    // name is treated conservatively as session-affecting with no SKU, matching
    // the resolver's `None` handling).
    let facts = |name: &str| ExtensionFacts::from_store(store, name);

    // The `--with` reference list (bare `name[@version]`; the per-task option
    // overrides ride the materialization option map, not the set resolver).
    let with_refs: Vec<String> = request.with.iter().map(|entry| entry.reference()).collect();
    // A requested SaaS connector or department preset also brings its
    // transitive `depends_on` Extensions, and an unknown name fails closed
    // listing the known ones: the same expansion the CLI launch applies
    // (`specs/Department-SaaS-Connectors.md` "`--with` Selection").
    let with_refs = ah_extensions::expand_connector_selection_in(&with_refs, store)
        .map_err(|error| anyhow!("refusing to materialize: {error}"))?;

    // EX9 NON-BLOCKING pre-resolve. `resolve_enablement`'s paid-SKU clamp calls
    // `EntitlementSource::is_entitled` SYNCHRONOUSLY, and the production server
    // source performs a BLOCKING HTTP request (up to ~5s). Running that inline on
    // a tokio worker starves the runtime under load (N concurrent paid-Extension
    // creations pin N workers). So we resolve the paid decisions OFF the worker on
    // the blocking pool and hand `resolve_enablement` a cached in-memory source
    // whose lookups are instant + non-blocking.
    let cached_entitlement =
        preresolve_paid_entitlements(&merged, &with_refs, org_id, &facts, entitlement).await?;

    // Resolve: union base + with/without + disabled/entitlement clamps +
    // `affects_sessions` routing — the SHARED EX12 resolver. It now consults the
    // pre-populated in-memory source, so its `is_entitled` lookups never block.
    let enablement = resolve_enablement(
        &merged,
        &with_refs,
        &request.without,
        facts,
        &cached_entitlement,
        Some(org_id),
    );

    // EX9 fail-closed: refuse if any paid Extension failed the entitlement gate.
    if !enablement.entitlement_refused.is_empty() {
        let details = enablement
            .entitlement_refused
            .iter()
            .map(|r| format!("'{}' requires SKU '{}' ({})", r.name, r.sku, r.reason))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(anyhow!(
            "refusing to materialize: {} paid Extension(s) refused by the entitlement gate \
             (fail-closed): {details}",
            enablement.entitlement_refused.len()
        ));
    }

    // The final enablement-resolution step (Enabled-Practices EP1): slots,
    // contracts, `depends_on` and `conflicts` over the whole clamped set,
    // explained with every involved key's origin. Nothing is materialized for
    // a set that does not resolve.
    let effective: Vec<String> = enablement
        .session_extras
        .iter()
        .chain(enablement.workspace_extras.iter())
        .cloned()
        .collect();
    let manifest_of = |name: &str| -> Option<ah_extensions::ExtensionManifest> {
        let dir = store.extra_dir(name)?;
        load_extension(&dir).ok().map(|extra| extra.manifest)
    };
    let without = request.without.clone();
    if let Err(failures) =
        ah_extensions::enablement::check_final_step(&effective, manifest_of, |name| {
            ah_extensions::enablement::describe_enablement_origin(
                name,
                &provenance,
                &with_refs,
                &without,
                &|scope| format!("{} scope", scope.policy_tag()),
            )
        })
    {
        // Typed, so the executor can tell this configuration error — which
        // refuses the session's launch — from a best-effort materialization
        // hiccup (see `is_enablement_refusal`).
        return Err(anyhow::Error::new(failures)
            .context("refusing to materialize: Extension enablement does not resolve"));
    }

    Ok(ResolvedSessionSet {
        merged,
        provenance,
        enablement: Some(enablement),
    })
}

/// The configuration and task Extension set a session's prompt is assembled
/// from (`specs/Enabled-Practices.md` § "Prompt assembly", EP2).
pub(crate) struct PromptTaskSet {
    /// The merged configuration document.
    pub merged: Json,
    /// Where each key of it came from.
    pub provenance: config_core::provenance::Provenance,
    /// The task's session-affecting Extension set.
    pub session_extras: Vec<String>,
    /// The per-task option selections, by Extension name.
    pub per_task: BTreeMap<String, BTreeMap<String, String>>,
    /// The request's `with` references and `without` names, for describing
    /// an Extension's origin.
    pub with_refs: Vec<String>,
    /// The request's `without` names.
    pub without: Vec<String>,
    /// The request's per-role selections (`extras.roles`), by role.
    pub roles: BTreeMap<String, RoleSelection>,
}

/// Resolve the configuration and task Extension set of a session's prompt,
/// through the same resolution its Extensions are materialized by. A session
/// whose task carried no `ExtensionsRequest` (an SDK sub-session, a task created
/// without one) resolves its configuration's enablement alone.
pub(crate) async fn resolve_prompt_task_set(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    task: Option<&crate::task_config::TaskConfigInputs>,
    request: Option<&ExtensionsRequest>,
    store: &ah_extensions::builtin::InstalledWithBuiltins,
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
) -> Result<PromptTaskSet> {
    let empty = ExtensionsRequest::default();
    let request = request.unwrap_or(&empty);
    let set = resolve_session_set(
        db,
        scope,
        task,
        request,
        store,
        store.default_enablement_layer(),
        entitlement,
    )
    .await?;
    Ok(PromptTaskSet {
        session_extras: set
            .enablement
            .map(|enablement| enablement.session_extras)
            .unwrap_or_default(),
        merged: set.merged,
        provenance: set.provenance,
        per_task: with_options(&request.with),
        with_refs: request.with.iter().map(ExtensionsWithEntry::reference).collect(),
        without: request.without.clone(),
        roles: role_selections(request),
    })
}

#[allow(clippy::too_many_arguments)]
async fn consume_task_extras_in(
    db: &Database,
    scope: &ah_local_db::SessionConfigScope,
    // The task's configuration inputs, when the caller launches a task
    // ([`merged_config_for_session`]).
    task: Option<&crate::task_config::TaskConfigInputs>,
    request: &ExtensionsRequest,
    // `Sync` so the store may be held across the merged-config await when this runs
    // inside the executor's spawned (Send) task future.
    store: &(dyn ExtensionStore + Sync),
    // The built-in Extensions' default-enablement layer, merged lowest.
    builtin_defaults: Option<config_core::InjectedLayer>,
    agent: AgentSoftware,
    version: &str,
    workspace_root: &Path,
    // The paid-Extension entitlement source. Held as an `Arc` (not a bare `&dyn`) so
    // its *blocking* `is_entitled` HTTP call can be moved OFF the async worker via
    // `tokio::task::spawn_blocking` during the non-blocking pre-resolve below,
    // rather than run inline on the worker inside `resolve_enablement`.
    entitlement: &Arc<dyn EntitlementSource + Send + Sync>,
    // Resolves `secret-ref` option references to their vault secret values so a
    // credential-bearing Extension materializes with the real secret (never
    // plaintext in config/db). `None` on deployments with no server-reachable
    // credential store — secret-refs are then left as references, deferred to
    // launch-time injection on the executor.
    secret_ref_resolver: Option<&(dyn SecretRefResolver + Sync)>,
    session_id: Option<&str>,
) -> Result<Option<ConsumedExtensions>> {
    let ResolvedSessionSet {
        merged, enablement, ..
    } = resolve_session_set(
        db,
        scope,
        task,
        request,
        store,
        builtin_defaults,
        entitlement,
    )
    .await?;
    let Some(enablement) = enablement else {
        return Ok(None);
    };
    // Classify an Extension by loading its manifest from the store, for the
    // per-role eligibility gate below.
    let facts = |name: &str| ExtensionFacts::from_store(store, name);

    let session_extras = enablement.session_extras.clone();
    let resolved = load_resolved(&session_extras, store)?;
    let task_options = with_options(&request.with);
    let option_overrides =
        build_option_overrides(&merged, &resolved, &task_options, secret_ref_resolver)?;

    let root = workspace_root.to_path_buf();
    let (artifacts, launch_mcp_servers) = if resolved.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        translate_and_materialize(
            &resolved,
            agent,
            version,
            &root,
            &option_overrides,
            true,
            session_id,
        )?
    };

    // EX14: resolve + materialize each per-role effective set against the task's
    // session-affecting set, under its own role-scoped root in the workspace.
    let mut roles: BTreeMap<String, RoleConsumed> = BTreeMap::new();
    for (role, selection) in role_selections(request) {
        let ResolvedRoleExtensions {
            effective,
            ineligible,
            ..
        } = resolve_role_extensions(
            &role,
            &session_extras,
            &selection.with,
            &selection.without,
            facts,
        );

        let role_root = root.join(".ah").join("roles").join(&role);
        let role_resolved = load_resolved(&effective, store)?;
        // Thread BOTH the task's per-task `with` options (so an Extension inherited
        // from the task session set keeps its per-task override in the role) and
        // the role's own `with` options (role wins), mirroring the CLI
        // `apply_launch_role_extensions` reuse of the task option map. Prompt
        // assembly layers a role's options through the same `options_over`.
        let role_option_overrides = build_option_overrides(
            &merged,
            &role_resolved,
            &selection.options_over(&task_options),
            secret_ref_resolver,
        )?;
        let role_artifacts = if role_resolved.is_empty() {
            Vec::new()
        } else {
            translate_and_materialize(
                &role_resolved,
                agent,
                version,
                &role_root,
                &role_option_overrides,
                false,
                session_id,
            )?
            .0
        };
        roles.insert(
            role,
            RoleConsumed {
                effective,
                ineligible: ineligible.into_iter().map(|i| i.extra).collect(),
                root: role_root,
                artifacts: role_artifacts,
            },
        );
    }

    let handed_off_connectors = resolved
        .iter()
        .filter(|item| ah_extensions::gateway_launch::is_handed_off_connector(&item.extra.manifest))
        .map(|item| item.dir.clone())
        .collect();

    Ok(Some(ConsumedExtensions {
        session_extras,
        artifacts,
        roles,
        disabled: enablement.disabled,
        root,
        launch_mcp_servers,
        handed_off_connectors,
    }))
}
