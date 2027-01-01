// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The refusal of a session whose task has a third-party Extension
//! (`specs/Extensions.md` § "Network egress for third-party Extensions").
//!
//! The server writes the files of a task's Extensions into the workspace, and
//! neither the launcher it starts nor an enrolled executor learns whose they
//! are, so neither limits the session's network for them. A session whose task
//! named the local sandbox and turned its network off, and that works in a Git
//! worktree of its own, is limited already ([`network_is_off`]): it may have those
//! that ask for none and have no prompt program. What the configuration
//! alone enables, the launcher resolves and limits itself; its prompt programs
//! are refused where the prompt is assembled (`crate::session_prompt`).
//!
//! A session started later works among the same files but has no request of its
//! own. So the requests of its whole task count for it, and those of the
//! sessions it branched from, continues or was spawned by ([`stored_requests`]).
//! They count for what they placed: that such a request can't be served any more
//! doesn't end the session ([`Configuration::refuse_launch`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use ah_extensions::EntitlementSource;
use ah_extensions::builtin::InstalledWithBuiltins;
use ah_extensions::enablement::ExtensionFacts;
use ah_extensions::floor::ref_identity;
use ah_extensions::role::resolve_role_extensions;
use ah_extensions::store::ExtensionStore;
use ah_extensions::third_party::{self, Help, SetOf, ThirdPartyRefused};
use ah_local_db::{
    Database, SessionConfigScope, SessionRecord, SessionStore, TaskId, TenantContext,
};
use ah_prompt_assembly::PromptSnapshot;
use ah_rest_api_contract::{ExtensionsRequest, SandboxConfig, Session};
use anyhow::{Context, Result};
use config_core::provenance::Provenance;
use serde::Deserialize as _;

use crate::extensions_consume::{merged_config_for_session, resolve_session_set, role_selections};
use crate::models::StoredExtensionsRequest;
use crate::sub_session_workspace::SubSessionLaunchPlan;
use crate::task_config::TaskConfigInputs;

const NOT_LIMITED: &str = "a server can't limit the network for them: it starts only those that \
                           ask for no network and have no prompt program, on this server, for a \
                           task whose `sandbox` names the local one (`profile` \"local\") \
                           and turns the network off (`allow-network` false), and which works in \
                           a Git worktree of its own (`working_copy_mode` \"git_worktree\")";

/// Refuse the Extensions `missing`, which this server doesn't have.
fn refuse_missing(missing: &BTreeSet<String>) -> Result<()> {
    anyhow::ensure!(
        missing.is_empty(),
        "refusing to launch: Extension(s) {missing:?} are not installed on this server, so it \
         can't tell whose they are, and they count as third-party. Install them on this server \
         too, or start a new task without them (leave them out of its `extensions`)"
    );
    Ok(())
}

/// What a session's Extensions are resolved from.
pub(crate) struct Configuration<'a> {
    /// The server's database.
    pub db: &'a Database,
    /// The session's configuration scope.
    pub scope: &'a SessionConfigScope,
    /// The inputs of the task this server launches, if it does.
    pub task: Option<&'a TaskConfigInputs>,
    /// Who is entitled to paid Extensions.
    pub entitlement: &'a Arc<dyn EntitlementSource + Send + Sync>,
    /// Whether the session runs with its network off ([`network_is_off`]).
    pub network_is_off: bool,
}

impl Configuration<'_> {
    /// Refuse a session over the third-party Extensions of `request`, those it
    /// names for roles included. Returns the names it asked about.
    ///
    /// # Errors
    ///
    /// When there is one, or when the set doesn't resolve or has an Extension
    /// that isn't installed: nobody can tell then whose it is.
    async fn refuse_request(&self, request: &ExtensionsRequest) -> Result<BTreeSet<String>> {
        let store = extension_store();
        // Before the resolution, which only says that it doesn't know them.
        let asked = request.with.iter().map(|entry| ref_identity(&entry.reference())).collect();
        refuse_missing(&not_installed(&asked, &store))?;
        let set = resolve_session_set(
            self.db,
            self.scope,
            self.task,
            request,
            &store,
            store.default_enablement_layer(),
            self.entitlement,
        )
        .await?;
        let Some(enablement) = set.enablement else {
            return Ok(BTreeSet::new());
        };
        let own = enablement.session_extras;
        let mut of_roles: Vec<String> = Vec::new();
        for (role, selection) in role_selections(request) {
            let role_set =
                resolve_role_extensions(&role, &own, &selection.with, &selection.without, |name| {
                    ExtensionFacts::from_store(&store, name)
                });
            of_roles.extend(role_set.effective.into_iter().filter(|name| !own.contains(name)));
        }
        self.refuse_third_party(&set.provenance, &own, SetOf::Session, &store)?;
        self.refuse_third_party(&set.provenance, &of_roles, SetOf::Role, &store)?;
        let names = own.iter().chain(&of_roles).map(|reference| ref_identity(reference)).collect();
        refuse_missing(&not_installed(&names, &store))?;
        Ok(names)
    }

    /// Refuse a session over the `request` that another placed its files for
    /// (whose network was off, if `limited`). When it doesn't resolve any more,
    /// only the origin of what it names counts: one that isn't installed any more
    /// can't be somebody else's unless that session was limited, since a session
    /// that isn't gets none of those.
    async fn refuse_request_of_another(
        &self,
        request: &ExtensionsRequest,
        limited: bool,
    ) -> Result<BTreeSet<String>> {
        let error = match self.refuse_request(request).await {
            Err(error) if !error.is::<ThirdPartyRefused>() => error,
            outcome => return outcome,
        };
        tracing::warn!("the Extensions of another session don't resolve any more: {error:#}");
        let store = extension_store();
        let defaults = store.default_enablement_layer();
        let config = merged_config_for_session(self.db, self.scope, self.task, defaults).await?;
        let references = |with: Vec<String>, without: &[String]| -> Vec<String> {
            // Each on its own, so that one that is gone doesn't hide the others.
            with.into_iter()
                .flat_map(|reference| {
                    let one = std::slice::from_ref(&reference);
                    ah_extensions::expand_connector_selection_in(one, &store)
                        .unwrap_or_else(|_| vec![reference.clone()])
                })
                .filter(|reference| !without.contains(&ref_identity(reference)))
                .collect()
        };
        let mut own = references(
            request.with.iter().map(|entry| entry.reference()).collect(),
            &request.without,
        );
        own.extend(references(
            ah_extensions::fragment::enabled_flags(&config.json).into_iter().collect(),
            &request.without,
        ));
        let of_roles: Vec<String> = role_selections(request)
            .into_values()
            .flat_map(|selection| references(selection.with, &selection.without))
            .filter(|reference| !own.contains(reference))
            .collect();
        self.refuse_third_party(&config.provenance, &own, SetOf::Session, &store)?;
        self.refuse_third_party(&config.provenance, &of_roles, SetOf::Role, &store)?;
        let names = own.iter().chain(&of_roles).map(|reference| ref_identity(reference)).collect();
        if limited {
            refuse_missing(&not_installed(&names, &store))?;
        }
        Ok(names)
    }

    /// Refuse a session over the request stored with it, which an executor runs.
    ///
    /// # Errors
    ///
    /// As [`Self::refuse_request`], or when the request can't be read.
    pub(crate) async fn refuse_stored(
        &self,
        stored: &StoredExtensionsRequest,
    ) -> Result<BTreeSet<String>> {
        match stored {
            StoredExtensionsRequest::Request { request } => self.refuse_request(request).await,
            StoredExtensionsRequest::Unreadable { error } => Err(anyhow::anyhow!(
                "its task named Extensions, and the stored request cannot be read ({error})"
            )),
        }
    }

    /// Refuse a session over the third-party Extensions its role adds to its
    /// `prompt`, or, when the session runs elsewhere (`on_an_executor`), over any
    /// in the prompt.
    ///
    /// A session that comes from another may have taken its prompt over, with
    /// Extensions that its own configuration doesn't name. `asked_about` has then
    /// the names of its requests ([`Self::refuse_launch`]); any other counts as
    /// third-party.
    ///
    /// # Errors
    ///
    /// When there is one, or the configuration can't be read.
    pub(crate) async fn refuse_prompt(
        &self,
        prompt: &PromptSnapshot,
        on_an_executor: bool,
        asked_about: Option<&BTreeSet<String>>,
    ) -> Result<()> {
        let of_the_task: Vec<String> =
            prompt.task_extensions.iter().map(|version| version.name.clone()).collect();
        let of_the_role: Vec<String> = prompt
            .extensions
            .iter()
            .map(|extension| extension.version.name.clone())
            .filter(|name| !of_the_task.contains(name))
            .collect();
        let all: Vec<String> = of_the_role.iter().chain(&of_the_task).cloned().collect();
        let asked = if on_an_executor { &all } else { &of_the_role };
        if asked.is_empty() && (all.is_empty() || asked_about.is_none()) {
            return Ok(());
        }
        let config = merged_config_for_session(self.db, self.scope, self.task, None)
            .await
            .context("reading the configuration that names the prompt's Extensions")?;
        let store = extension_store();
        self.refuse_third_party(&config.provenance, asked, SetOf::Role, &store)?;
        if let Some(asked_about) = asked_about {
            let nobodys = third_party::extensions_nobody_names(
                &config.provenance,
                all.iter().map(String::as_str),
                asked_about,
                store.installed(),
            );
            self.refuse_unlimited(nobodys, &store)?;
        }
        Ok(())
    }

    fn refuse_third_party(
        &self,
        resolution: &Provenance,
        references: &[String],
        set: SetOf,
        store: &InstalledWithBuiltins,
    ) -> Result<()> {
        let references = references.iter().map(String::as_str);
        let found =
            third_party::third_party_extensions(resolution, references, set, store.installed());
        self.refuse_unlimited(found, store)
    }

    /// Refuse the third-party Extensions `found`, but for those that a session
    /// whose network is off already limits.
    fn refuse_unlimited(
        &self,
        mut found: Vec<String>,
        store: &InstalledWithBuiltins,
    ) -> Result<()> {
        let installed = store.installed();
        found.retain(|name| {
            !(self.network_is_off && third_party::runs_without_the_network(name, installed))
        });
        third_party::refuse(found, NOT_LIMITED, Help::NewTask)?;
        Ok(())
    }

    /// Refuse a session that this server launches, over its `own` request and
    /// the others of `requests` ([`stored_requests`]). Returns the names it asked
    /// about.
    ///
    /// # Errors
    ///
    /// When there is a third-party Extension, or another's request can't be read
    /// or names an Extension that nobody can tell and whose files may still lie
    /// in the workspace. That another's request can't be served any more, because
    /// one of ours was removed or a paid one isn't granted, is no reason. An own
    /// request that can't be read or doesn't resolve is left to the launch, which
    /// refuses it next.
    pub(crate) async fn refuse_launch(
        &self,
        own: Option<&StoredExtensionsRequest>,
        requests: &[RequestOfAnother],
    ) -> Result<BTreeSet<String>> {
        let mut asked_about = BTreeSet::new();
        if let Some(StoredExtensionsRequest::Request { request }) = own {
            match self.refuse_request(request).await {
                Err(error) if error.is::<ThirdPartyRefused>() => return Err(error),
                names => asked_about.extend(names.unwrap_or_default()),
            }
        }
        for other in requests.iter().filter(|other| Some(&other.stored) != own) {
            let names = match &other.stored {
                StoredExtensionsRequest::Request { request } => {
                    self.refuse_request_of_another(request, other.limited).await
                }
                unreadable => self.refuse_stored(unreadable).await,
            }
            .context("the session works among the files of its task's Extensions")?;
            asked_about.extend(names);
        }
        Ok(asked_about)
    }
}

/// Whether this server starts `session` in the local sandbox with the network
/// off: its launcher is given `--sandbox-profile local --allow-network false`.
/// Without a profile of its own the session runs in the one that the launcher's
/// configuration or environment selects, where that may have no effect. One with
/// an external ACP agent has another launcher and isn't counted.
///
/// Nor is one whose task's launch envelope (`plan`) runs the agent elsewhere, or
/// one that doesn't work in a Git worktree of its own: the files of its
/// Extensions would stay in a folder where another session, with the network,
/// finds them.
pub(crate) fn network_is_off(session: &Session, plan: Option<&SubSessionLaunchPlan>) -> bool {
    plan.is_none_or(|plan| plan.agent_runs_on_this_host)
        && crate::executor::works_in_its_own_git_worktree(session)
        && !crate::executor::session_launches_through_acp(session)
        && session.sandbox.as_ref().is_some_and(|sandbox| {
            sandbox.allow_network == Some(false)
                && crate::executor::names_the_local_sandbox(sandbox)
        })
}

/// Whether the session with this `runtime_config` may have run in the local
/// sandbox with its network off. This is wider than [`network_is_off`]: one
/// without a profile may have, and so may one whose sandbox can't be read.
fn may_have_been_limited(runtime_config: Option<&str>) -> bool {
    let config = runtime_config
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .unwrap_or_default();
    config
        .get("sandbox")
        .filter(|sandbox| !sandbox.is_null())
        .is_some_and(|sandbox| {
            SandboxConfig::deserialize(sandbox).map_or(true, |sandbox| {
                sandbox.allow_network == Some(false)
                    && (sandbox.profile.is_none()
                        || crate::executor::names_the_local_sandbox(&sandbox))
            })
        })
}

/// Those of `names` that the store doesn't have, and that aren't built in.
fn not_installed(names: &BTreeSet<String>, store: &InstalledWithBuiltins) -> BTreeSet<String> {
    names
        .iter()
        .filter(|name| store.extension_dir(name).is_none())
        .cloned()
        .collect()
}

/// The request of another session, among whose files a session works.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RequestOfAnother {
    stored: StoredExtensionsRequest,
    /// Whether that session may have run with its network off, and so with
    /// third-party Extensions ([`may_have_been_limited`]).
    limited: bool,
}

fn extension_store() -> InstalledWithBuiltins {
    InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots())
}

/// The sessions `session` comes from.
pub(crate) fn origins(session: &Session) -> Vec<String> {
    let forked_from = session.forked_from.iter().map(|fork| &fork.parent_session_id);
    session
        .parent_session_ids
        .iter()
        .chain(&session.continues_from)
        .chain(forked_from)
        .cloned()
        .collect()
}

/// [`origins`] of a stored session.
fn recorded_origins(record: &SessionRecord) -> Result<Vec<String>> {
    let mut origins: Vec<String> = match record.parent_session_ids.as_deref() {
        Some(parents) if !parents.is_empty() => serde_json::from_str(parents)
            .with_context(|| format!("reading the parents of session {}", record.id))?,
        _ => Vec::new(),
    };
    origins.extend(record.continues_from.clone());
    origins.extend(record.forked_from_session_id.clone());
    Ok(origins)
}

/// The Extension requests stored with the sessions of `task_id`, and with those
/// that a session with `origins` comes from, directly or not, and with their
/// tasks; each once. What another session of a task comes from is its own.
///
/// # Errors
///
/// When the sessions can't be read: nobody knows then what they brought.
pub(crate) async fn stored_requests(
    db: &Database,
    tenant: &TenantContext,
    task_id: Option<String>,
    mut origins: Vec<String>,
) -> Result<Vec<RequestOfAnother>> {
    let store = SessionStore::for_database(db, tenant);
    let mut tasks: BTreeSet<String> = task_id.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut records = Vec::new();
    while let Some(session) = origins.pop() {
        if !seen.insert(session.clone()) {
            continue;
        }
        let record =
            store.get(&session).await.context("reading the session this one comes from")?;
        if let Some(record) = record {
            origins.extend(recorded_origins(&record)?);
            tasks.extend(record.task_id.clone());
            records.push(record);
        }
    }
    for task in tasks {
        let of_the_task = store.list_by_task(&TaskId(task)).await;
        records.extend(of_the_task.context("reading the task's sessions")?);
    }
    let mut requests: Vec<RequestOfAnother> = Vec::new();
    for record in records {
        let config = record.runtime_config.as_deref();
        let request =
            StoredExtensionsRequest::of_runtime_config(config).map(|stored| RequestOfAnother {
                stored,
                limited: may_have_been_limited(config),
            });
        requests.extend(request.filter(|request| !requests.contains(request)));
    }
    Ok(requests)
}
