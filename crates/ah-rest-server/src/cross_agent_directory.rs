// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live population of the Cross-Agent messaging [`Directory`] (Session-Sharing
//! **M3**, item A8).
//!
//! The [`ah_rest_api_contract::cross_agent_messaging`] `Directory` is a
//! deliberately **pure** snapshot: it owns the addressing / resolution rules but
//! embeds no I/O, so it can be unit-tested and driven from the CLI, the REST
//! server, and the scenario harness alike. That purity leaves a seam — *something*
//! has to snapshot the four fields from the systems that already hold the truth
//! before [`Directory::resolve`] can return real delivery targets. This module is
//! that seam.
//!
//! It composes the three live sources the milestone names — with **no parallel
//! registry**, each field is a projection of an existing system:
//!
//! - **Task-DAG peers** ← the session store (`GET /api/v1/tasks/{id}/sessions`'s
//!   backing `SessionStore::list_sessions_for_tenant`).
//! - **Capability agents** ← the `ah-local-db` executor-features store (the same
//!   table `ExecutorFeaturesStore::find_executors_by_feature` queries for
//!   placement); every known executor of the requester's organization is
//!   snapshotted with its advertised [`FeatureDescriptor`]s so the pure resolver
//!   can match `os=windows` / `engines=chromium` capability queries. The
//!   snapshot is read in the organization's signed transaction
//!   ([`Database::begin_tenant_tx`]): on hosted PostgreSQL the inventory and the
//!   executor assignments are forced row-level security, so it names that
//!   organization's executors only, never another organization's executor under
//!   the same id, and on the bare request pool it would name none.
//! - **Org members** ← Organizational Context (the merged `[org]` configuration
//!   via [`crate::config::resolve_session_org_context`]) — people, the roles
//!   they hold, and their bound chat channel.
//!
//! The **standing-agent** field (responsibility-labelled deployment/service
//! agents) has no dedicated live source in M3 for Delegated-Agent purposes /
//! Scheduled-Task owners (a documented follow-up). It does hold the
//! **explicit directory entries**: the operator's responsibility bindings
//! (`specs/Session-Handles.md` SH-AREQ9), each the live holder of the handle
//! its label is bound to ([`DirectorySources::responsibility_bindings`]).
//!
//! The sources are injected behind [`DirectorySources`] so a test can supply
//! fakes; [`LiveDirectorySources`] is the production wiring off [`AppState`].

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use ah_domain_types::executor_features::{FeatureDescriptor, FeatureHealth};
use ah_local_db::{Database, ExecutorFeaturesStore};
use ah_org_context::OrgContext;
use ah_rest_api_contract::FilterQuery;
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::cross_agent_messaging::{
    CapabilityAgent, Directory, OrgMember, RecipientDescriptor, ResolvedRecipient, StandingAgent,
    TaskPeer,
};

use crate::models::SessionStore;

/// The live sources a [`Directory`] snapshot is composed from.
///
/// Injected as a trait so the server wires [`LiveDirectorySources`] while unit
/// tests supply fakes. Every method returns whatever it can and never errors —
/// an unreachable source degrades to an empty projection rather than failing the
/// send (resolution simply returns fewer candidates).
#[async_trait]
pub trait DirectorySources: Send + Sync {
    /// Peer sessions in the task DAG. When `task_id` is `Some`, scope to that
    /// task; `None` snapshots every session the tenant can see.
    async fn task_peers(&self, task_id: Option<&str>) -> Vec<TaskPeer>;

    /// Capability-bearing executor agents, each with its advertised feature set.
    async fn capability_agents(&self) -> Vec<CapabilityAgent>;

    /// Org members (people) resolved through Organizational Context.
    async fn org_members(&self) -> Vec<OrgMember>;

    /// Responsibility-labelled standing/service agents. No live source in M3, so
    /// the default is empty; override in a fake to exercise the leg.
    async fn standing_agents(&self) -> Vec<StandingAgent> {
        Vec::new()
    }

    /// The explicit directory entries: each responsibility the operator bound
    /// to a handle (`specs/Session-Handles.md` SH-AREQ9) whose handle a live
    /// session holds, as a standing agent of that label. A binding with no
    /// live holder is absent. Kept apart from [`Self::standing_agents`] so a
    /// `responsibility:<label>` reference, which reads the binding itself,
    /// can tell the sources apart.
    async fn responsibility_bindings(&self) -> Vec<StandingAgent> {
        Vec::new()
    }
}

/// Snapshot a [`Directory`] from the live sources, ready for
/// [`Directory::resolve`].
pub async fn populate_directory(
    sources: &dyn DirectorySources,
    task_id: Option<&str>,
) -> Directory {
    let mut standing_agents = sources.standing_agents().await;
    standing_agents.extend(sources.responsibility_bindings().await);
    Directory {
        capability_agents: sources.capability_agents().await,
        standing_agents,
        task_peers: sources.task_peers(task_id).await,
        org_members: sources.org_members().await,
    }
}

/// Populate the directory from the live sources and resolve `descriptor` against
/// it — the end-to-end "recipient descriptor → concrete delivery targets" seam.
pub async fn resolve_recipient(
    sources: &dyn DirectorySources,
    task_id: Option<&str>,
    descriptor: &RecipientDescriptor,
) -> Vec<ResolvedRecipient> {
    populate_directory(sources, task_id).await.resolve(descriptor)
}

/// True when a session in this state is reachable — resumable / startable — and
/// so a candidate recipient. A terminally finished session (completed, failed,
/// cancelled, finished, reclaimed) is omitted from resolution.
///
/// `Stopped` and `Interrupted` stay reachable, which is why this is not simply
/// `!status.is_terminal()`: a stopped or interrupted session is dormant and
/// can be resumed, so addressing it is meaningful. The two resource-axis states are not parked —
/// `Finished`'s agent exited and `Reclaimed` has given its substrate back —
/// so both are omitted, like the outcomes.
fn session_reachable(status: &SessionStatus) -> bool {
    !matches!(
        status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Finished
            | SessionStatus::Reclaimed
    )
}

/// Project the loaded [`OrgContext`] roster into [`OrgMember`]s.
///
/// Each `[[people]]` entry becomes a member addressed by its first bound
/// AH account id (falling back to the person id), carrying the roles it holds and
/// its first bound chat channel (the platform Notification Routing reaches it on).
/// A person with **no** addressable identity — no chat binding and no AH account —
/// is marked unreachable, so it is absent from resolution (there is no channel to
/// deliver on). Org-context models no per-person responsibility labels, so
/// [`OrgMember::responsibilities`] is empty (responsibility addressing resolves via
/// standing agents).
pub fn org_members_from_context(ctx: &OrgContext) -> Vec<OrgMember> {
    ctx.people
        .iter()
        .map(|person| {
            let ah_user_id = person
                .ah_user_ids
                .as_ref()
                .and_then(|ids| ids.first().cloned())
                .unwrap_or_else(|| person.id.clone());
            let display_name = person.name.clone().unwrap_or_else(|| person.id.clone());
            let channel = person.chat.as_ref().and_then(|bindings| bindings.keys().next().cloned());
            let has_account =
                person.ah_user_ids.as_ref().map(|ids| !ids.is_empty()).unwrap_or(false);
            let reachable = channel.is_some() || has_account;
            OrgMember {
                ah_user_id,
                display_name,
                roles: person.roles.clone(),
                responsibilities: Vec::new(),
                channel,
                reachable,
            }
        })
        .collect()
}

/// Production [`DirectorySources`] wired off [`AppState`] — the session store for
/// task peers, the DB-backed executor-features store for capability agents, and
/// the workspace's Organizational Context for org members.
pub struct LiveDirectorySources {
    session_store: Arc<dyn SessionStore>,
    db: Arc<Database>,
    org_id: String,
    allow_unscoped: bool,
    workspace_root: Option<PathBuf>,
    /// The responsibility bindings declared in configuration, label to full
    /// handle ([`crate::ServerConfig::responsibility_bindings`]).
    configured_responsibilities: std::collections::BTreeMap<String, String>,
}

impl LiveDirectorySources {
    /// Construct from the pieces a handler already holds off [`AppState`].
    pub fn new(
        session_store: Arc<dyn SessionStore>,
        db: Arc<Database>,
        org_id: impl Into<String>,
        allow_unscoped: bool,
        workspace_root: Option<PathBuf>,
    ) -> Self {
        Self {
            session_store,
            db,
            org_id: org_id.into(),
            allow_unscoped,
            workspace_root,
            configured_responsibilities: std::collections::BTreeMap::new(),
        }
    }

    /// Also read the responsibility bindings declared in configuration
    /// (which win over the store's for the same label).
    #[must_use]
    pub fn with_configured_responsibilities(
        mut self,
        configured: std::collections::BTreeMap<String, String>,
    ) -> Self {
        self.configured_responsibilities = configured;
        self
    }

    /// The bindings and their live holders, read in the organization's
    /// transaction; only a store that claims handles keeps any.
    async fn bound_live_holders(&self) -> ah_local_db::Result<Vec<StandingAgent>> {
        use ah_local_db::session_responsibilities::{HandleHolder, SessionResponsibilities};
        if !crate::session_handles::serves_handles(&self.db) {
            return Ok(Vec::new());
        }
        let context = crate::session_handles::ResponsibilityContext {
            configured: self.configured_responsibilities.clone(),
            sources: None,
        };
        let mut tx = self.db.begin_tenant_tx(&self.org_id).await?;
        let mut out = Vec::new();
        for (binding, _) in context.bindings_on(tx.as_mut(), &self.org_id).await? {
            if let HandleHolder::Live(live) =
                SessionResponsibilities::holder_on(tx.as_mut(), &self.org_id, &binding).await?
            {
                out.push(StandingAgent {
                    session_id: live.session_id,
                    display_name: binding.handle_display(),
                    responsibility: binding.label.as_str().to_string(),
                    production: false,
                    reachable: true,
                });
            }
        }
        tx.commit().await?;
        Ok(out)
    }

    /// Resolve an advertising executor id to an actual, non-terminal **session**
    /// id. `assigned_sessions` are the sessions the organization's hosted
    /// executor assignments place on it ([`OrgExecutorInventory`]). Returns
    /// `None` when the executor has no running session, so a capability match
    /// with no live session is dropped rather than mis-delivered into the
    /// [`CapabilityAgent::session_id`] slot.
    async fn resolve_executor_to_running_session(
        &self,
        executor_id: &str,
        assigned_sessions: &[String],
    ) -> Option<String> {
        use ah_local_db::models::SessionStore as DbSessionStore;
        let tenant = ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(self.org_id.clone()).unwrap_or_default(),
        );
        let store = DbSessionStore::for_database(&self.db, &tenant);
        // (a) The executor id is itself a running session (the self-hosted /
        //     capability-advertising-session case): use it directly.
        if let Ok(Some(record)) = store.get(executor_id).await {
            if !status_is_terminal(&record.status) {
                return Some(record.id);
            }
        }
        // (b) Otherwise, a running session placed on this executor via the
        //     hosted executor-assignment table.
        for session_id in assigned_sessions {
            if let Ok(Some(record)) = store.get(session_id).await {
                if !status_is_terminal(&record.status) {
                    return Some(record.id);
                }
            }
        }
        None
    }

    /// Snapshot the organization's executor inventory: every executor it
    /// knows, with its advertised features and the sessions its hosted
    /// executor assignments place on it.
    ///
    /// Every read runs in the organization's signed transaction
    /// ([`Database::begin_tenant_tx`]), which only reads. On hosted PostgreSQL
    /// `executor_features` and `hosted_executor_assignments` are forced
    /// row-level security keyed on the organization, so the snapshot holds this
    /// organization's executors only; another organization's executor under the
    /// same id is not part of it. Locally (SQLite) the transaction carries no
    /// org context: a single-user deployment has one organization.
    async fn org_executor_inventory(&self) -> ah_local_db::Result<Vec<OrgExecutorInventory>> {
        let mut tx = self.db.begin_tenant_tx(&self.org_id).await?;
        let executors = ExecutorFeaturesStore::list_known_executors_on(&mut tx).await?;
        let assignments_sql = ah_local_db::dialect::portable_conn(
            &mut tx,
            "SELECT session_id FROM hosted_executor_assignments \
             WHERE executor_id = ? AND status IN ('assigned', 'running')",
        );
        let mut inventory = Vec::with_capacity(executors.len());
        for executor_id in executors {
            let features =
                ExecutorFeaturesStore::list_for_executor_on(&mut tx, &executor_id).await?;
            let assigned: Vec<(String,)> =
                sqlx::query_as(&assignments_sql).bind(&executor_id).fetch_all(&mut *tx).await?;
            inventory.push(OrgExecutorInventory {
                executor_id,
                features,
                assigned_sessions: assigned.into_iter().map(|(session_id,)| session_id).collect(),
            });
        }
        tx.commit().await?;
        Ok(inventory)
    }
}

/// One executor of the requester's organization, as
/// [`LiveDirectorySources::org_executor_inventory`] snapshots it.
struct OrgExecutorInventory {
    executor_id: String,
    features: Vec<FeatureDescriptor>,
    /// Sessions the organization's hosted executor assignments place on it.
    assigned_sessions: Vec<String>,
}

/// A session in a terminal status (`completed`, `failed`, `cancelled`,
/// `finished`, `reclaimed`) is not reachable for delivery. Mirrors
/// [`session_reachable`]'s terminal set for the DB record's raw status string
/// (a `stopped`/paused session is still reachable — resumable — and so remains
/// a candidate).
///
/// `finished` and `reclaimed` are NOT resumable the way `stopped` is: the
/// work ended rather than being parked, and `reclaimed` has given its
/// substrate back. Delivering to either would address an agent that is gone.
fn status_is_terminal(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "completed" | "failed" | "cancelled" | "canceled" | "finished" | "reclaimed"
    )
}

#[async_trait]
impl DirectorySources for LiveDirectorySources {
    async fn task_peers(&self, task_id: Option<&str>) -> Vec<TaskPeer> {
        let filters = FilterQuery {
            task_id: task_id.map(str::to_string),
            org_id: Some(self.org_id.clone()),
            ..FilterQuery::default()
        };
        let sessions = self
            .session_store
            .list_sessions_for_tenant(&filters, &self.org_id, self.allow_unscoped)
            .await
            .unwrap_or_default();
        sessions
            .into_iter()
            .map(|session| TaskPeer {
                session_id: session.id.clone(),
                display_name: session.id,
                reachable: session_reachable(&session.status),
            })
            .collect()
    }

    async fn capability_agents(&self) -> Vec<CapabilityAgent> {
        // Fails open like every source: an unreadable inventory is no
        // capability agent, not a failed send.
        let inventory = match self.org_executor_inventory().await {
            Ok(inventory) => inventory,
            Err(error) => {
                tracing::warn!(
                    org_id = %self.org_id,
                    error = %error,
                    "cross-agent directory could not read the org's executor inventory"
                );
                return Vec::new();
            }
        };
        let mut out = Vec::with_capacity(inventory.len());
        for executor in inventory {
            // Bug-fix: [`find_executors_by_feature`]/`list_known_executors` return
            // *executor* ids, which are NOT necessarily live sessions. Resolve each
            // advertising executor to an actual, non-terminal **session** before it
            // becomes a deliverable recipient; an executor with no running session
            // is SKIPPED (never routed to via the bare executor id in the
            // `session_id` slot).
            let Some(session_id) = self
                .resolve_executor_to_running_session(
                    &executor.executor_id,
                    &executor.assigned_sessions,
                )
                .await
            else {
                continue;
            };
            // An executor with at least one available feature is reachable; one
            // whose whole advertised set is degraded/unavailable is omitted.
            let reachable = executor
                .features
                .iter()
                .any(|feature| matches!(feature.health, FeatureHealth::Available));
            out.push(CapabilityAgent {
                session_id,
                display_name: executor.executor_id,
                features: executor.features,
                reachable,
            });
        }
        out
    }

    async fn org_members(&self) -> Vec<OrgMember> {
        // CFG4: org members come from the merged **org configuration** (org/team
        // fragment + in-tree `[org]` sections), not the former `.ah/org/org.toml`.
        // Fails open: no `[org]` sections, or a malformed configuration, yields no
        // org members rather than failing resolution.
        match crate::config::resolve_session_org_context(
            &self.db,
            &self.org_id,
            self.workspace_root.as_deref(),
        )
        .await
        {
            Ok(Some(ctx)) => org_members_from_context(&ctx),
            _ => Vec::new(),
        }
    }

    async fn responsibility_bindings(&self) -> Vec<StandingAgent> {
        // Fails open like every source.
        match self.bound_live_holders().await {
            Ok(bound) => bound,
            Err(error) => {
                tracing::warn!(
                    org_id = %self.org_id,
                    error = %error,
                    "cross-agent directory could not read the responsibility bindings"
                );
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::executor_features::{FeatureDescriptor, FeatureName, FeatureScope};
    use ah_rest_api_contract::cross_agent_messaging::{ResolvedTarget, parse_recipient};
    use std::collections::BTreeMap;

    fn os_feature(os: &str) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(format!("os.{os}")).unwrap(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    /// A fully in-memory [`DirectorySources`] fake so the population + resolution
    /// can be exercised without a DB / session store / org.toml.
    #[derive(Default)]
    struct FakeSources {
        peers: Vec<TaskPeer>,
        capability: Vec<CapabilityAgent>,
        members: Vec<OrgMember>,
        standing: Vec<StandingAgent>,
        last_task_scope: std::sync::Mutex<Option<Option<String>>>,
    }

    #[async_trait]
    impl DirectorySources for FakeSources {
        async fn task_peers(&self, task_id: Option<&str>) -> Vec<TaskPeer> {
            *self.last_task_scope.lock().unwrap() = Some(task_id.map(str::to_string));
            self.peers.clone()
        }
        async fn capability_agents(&self) -> Vec<CapabilityAgent> {
            self.capability.clone()
        }
        async fn org_members(&self) -> Vec<OrgMember> {
            self.members.clone()
        }
        async fn standing_agents(&self) -> Vec<StandingAgent> {
            self.standing.clone()
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn populate_and_resolve_each_recipient_kind_from_live_sources() {
        let sources = FakeSources {
            // Two task peers: one reachable, one finished (unreachable).
            peers: vec![
                TaskPeer {
                    session_id: "sess-peer".to_string(),
                    display_name: "sess-peer".to_string(),
                    reachable: true,
                },
                TaskPeer {
                    session_id: "sess-done".to_string(),
                    display_name: "sess-done".to_string(),
                    reachable: false,
                },
            ],
            // A Windows builder discovered through executor capability advertisement.
            capability: vec![CapabilityAgent {
                session_id: "exec-win".to_string(),
                display_name: "exec-win".to_string(),
                features: vec![os_feature("windows")],
                reachable: true,
            }],
            // Dana holds the sre role on Slack.
            members: vec![OrgMember {
                ah_user_id: "u-dana".to_string(),
                display_name: "Dana".to_string(),
                roles: vec!["sre".to_string()],
                responsibilities: vec![],
                channel: Some("slack".to_string()),
                reachable: true,
            }],
            standing: vec![StandingAgent {
                session_id: "deploy-agent".to_string(),
                display_name: "Staging Deployer".to_string(),
                responsibility: "staging-deploy".to_string(),
                production: true,
                reachable: true,
            }],
            ..FakeSources::default()
        };

        // A session id resolves from the live task-sessions listing.
        let by_id = resolve_recipient(
            &sources,
            Some("task-1"),
            &parse_recipient("id:sess-peer").unwrap(),
        )
        .await;
        assert_eq!(by_id.len(), 1);
        assert!(matches!(
            &by_id[0].target,
            ResolvedTarget::AgentSession { session_id, .. } if session_id == "sess-peer"
        ));
        // The task scope was threaded through to the peers source.
        assert_eq!(
            *sources.last_task_scope.lock().unwrap(),
            Some(Some("task-1".to_string()))
        );

        // A finished session is unreachable and absent from resolution.
        let done =
            resolve_recipient(&sources, None, &parse_recipient("id:sess-done").unwrap()).await;
        assert!(done.is_empty());

        // A capability query resolves via the executor-features snapshot.
        let by_cap =
            resolve_recipient(&sources, None, &parse_recipient("os=windows").unwrap()).await;
        assert_eq!(by_cap.len(), 1);
        assert!(matches!(
            &by_cap[0].target,
            ResolvedTarget::AgentSession { session_id, .. } if session_id == "exec-win"
        ));

        // A role resolves to its holder via org-context.
        let by_role =
            resolve_recipient(&sources, None, &parse_recipient("role:sre").unwrap()).await;
        assert_eq!(by_role.len(), 1);
        assert!(by_role[0].is_human());
        assert!(matches!(
            &by_role[0].target,
            ResolvedTarget::Human { ah_user_id, role, channel }
                if ah_user_id == "u-dana"
                    && role.as_deref() == Some("sre")
                    && channel.as_deref() == Some("slack")
        ));

        // A responsibility label resolves to the owning standing agent (marked
        // production, so it carries the higher-stakes flag).
        let by_resp =
            resolve_recipient(&sources, None, &parse_recipient("staging-deploy").unwrap()).await;
        assert_eq!(by_resp.len(), 1);
        assert!(matches!(
            &by_resp[0].target,
            ResolvedTarget::AgentSession { production, .. } if *production
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn org_members_projects_people_roles_and_channel() {
        let toml = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "sre"
grants = ["task.steer"]

[[roles]]
id = "founder"
grants = ["*"]

[[people]]
id = "dana"
name = "Dana"
roles = ["sre"]
ah_user_ids = ["u-dana"]
[people.chat]
slack = "@dana"

[[people]]
id = "ghost"
roles = ["sre"]
"#;
        let ctx = ah_org_context::parse(toml).expect("valid org.toml");
        let members = org_members_from_context(&ctx);
        assert_eq!(members.len(), 2);

        let dana = members.iter().find(|m| m.display_name == "Dana").unwrap();
        assert_eq!(dana.ah_user_id, "u-dana");
        assert_eq!(dana.roles, vec!["sre".to_string()]);
        assert_eq!(dana.channel.as_deref(), Some("slack"));
        assert!(dana.reachable, "a person with a bound channel is reachable");
        assert!(dana.responsibilities.is_empty());

        // A person with no chat binding and no AH account has no channel to be
        // reached on and is unreachable (absent from resolution).
        let ghost = members.iter().find(|m| m.ah_user_id == "ghost").unwrap();
        assert!(ghost.channel.is_none());
        assert!(!ghost.reachable);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_reachability_excludes_only_terminal_states() {
        for reachable in [
            SessionStatus::Queued,
            SessionStatus::Provisioning,
            SessionStatus::Running,
            SessionStatus::Paused,
            SessionStatus::Resuming,
            SessionStatus::Stopped,
        ] {
            assert!(
                session_reachable(&reachable),
                "{reachable:?} should be reachable"
            );
        }
        for terminal in [
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Cancelled,
        ] {
            assert!(
                !session_reachable(&terminal),
                "{terminal:?} should be unreachable"
            );
        }
    }
}
