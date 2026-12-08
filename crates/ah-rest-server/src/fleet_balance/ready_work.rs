// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production Signal 3 (`specs/Fleet-Capacity.md` § Signal 3, decided
//! 2026-11-27): the ready work of the checkout the server hosts, read from
//! the daemon's in-memory index of its milestones and issues files
//! ([`crate::workspace_index`]; `specs/Agentic-Issue-Tracking.md` § The
//! Daemon's In-Memory Index).
//!
//! The checkout is found as `GET /api/v1/workspaces/{id}/index` finds it
//! (`handlers::workspace_index`): the server's configured `workspace_root`,
//! whose `.ah-workspace` identity is a catalog workspace of the organization,
//! accepted by [`hosted_workspace_root`]. A server holds at most one such root,
//! so the organization's ready work is that one checkout's. Unlike the REST
//! read, no team is checked: the snapshot is the organization-level view
//! (`gather`'s module docs, "Team scoping is out of scope").
//!
//! A server with no hosted checkout of the organization (a multi-tenant
//! deployment, no root configured, a root without an identity or with
//! another organization's) has no source of ready work: [`ReadyWorkProvider`]
//! returns `None` and the snapshot reports the backlog as unknown
//! (`specs/Fleet-Balance/Balance-Model.md` § Backlog supply `B`). A catalog
//! that cannot be read is reported the same way, with a warning: the backlog
//! is then not known, which is what the snapshot says.
//!
//! Known limits (Balance-Model.md § Backlog supply `B`, FBAL-M2), not solved
//! here:
//! - **no session-to-milestone link**: nothing records which milestone a live
//!   session works on, so a ready milestone that a session is implementing is
//!   counted as running work (the session) and as ready work (the milestone),
//!   and `B` can exceed the distinct work;
//! - **no initiatives**: initiatives whose plan is approved and has no
//!   `:manager:` are not counted;
//! - **no issue priority**: issue files carry none, so
//!   `fleet.balance.issue-priority-floor` cannot apply and every `open` issue
//!   counts;
//! - **every hosted plan is counted**: "the plans the fleet manager oversees"
//!   is read as every `milestones/**/*.milestones.org` of the hosted checkout.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ah_domain_types::executor_features::RequiredFeature;
use ah_fleet_balance::pools::RequirementClass;
use ah_local_db::WorkspaceCatalog;
use async_trait::async_trait;

use super::providers::{ReadyWork, ReadyWorkProvider};
use crate::handlers::workspace_template_apply::hosted_workspace_root;
use crate::state::AppState;
use crate::workspace_index::{CheckoutReadyWork, index_for};

/// The production [`ReadyWorkProvider`] (module docs).
#[derive(Debug, Clone, Copy, Default)]
pub struct HostedCheckoutReadyWork;

#[async_trait]
impl ReadyWorkProvider for HostedCheckoutReadyWork {
    async fn ready_work(&self, state: &AppState, org_id: &str) -> Option<ReadyWork> {
        // The identity the configured root claims, read off the runtime (a
        // canonicalize and a marker read). No root, no identity: no source.
        let configured = state.config.workspace_root.clone()?;
        let uid = tokio::task::spawn_blocking(move || claimed_identity(configured))
            .await
            .ok()
            .flatten()?;

        // The identity must be a workspace of this organization's catalog,
        // in the organization's signed transaction.
        match hosted_in_org(state, org_id, &uid).await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                tracing::warn!(
                    org_id,
                    workspace = %uid,
                    %error,
                    "fleet balance: could not read the workspace catalog; the backlog is unknown"
                );
                return None;
            }
        }

        // `hosted_workspace_root` repeats every check the REST read makes
        // (deployment mode, canonical directory, trustworthy marker naming
        // `uid`); then the index is refreshed and read, all off the runtime.
        let config = state.config.clone();
        let counted = tokio::task::spawn_blocking(move || {
            let root = hosted_workspace_root(&config, &uid).ok()?;
            let index = index_for(&root);
            let mut index = index.lock().unwrap_or_else(|e| e.into_inner());
            index.refresh();
            Some(index.ready_work())
        })
        .await;
        match counted {
            Ok(counted) => counted.map(|counted| into_ready_work(&counted)),
            Err(error) => {
                tracing::warn!(org_id, %error, "fleet balance: the ready-work task failed");
                None
            }
        }
    }
}

/// The workspace identity the checkout at `configured` carries, `None` when
/// there is none or it cannot be read (blocking).
fn claimed_identity(configured: PathBuf) -> Option<String> {
    let root = std::fs::canonicalize(configured).ok()?;
    ah_workspace_template::read_marker_identity(&root).ok().flatten()
}

/// Whether `uid` is a catalog workspace of `org_id`, of any team.
async fn hosted_in_org(state: &AppState, org_id: &str, uid: &str) -> anyhow::Result<bool> {
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), org_id, uid).await?;
    tx.commit().await?;
    Ok(workspace.is_some())
}

/// The model's view of one checkout's ready work: each `:requires:` list as a
/// [`RequirementClass`], the open issues in the pool `any`, and the issues
/// awaiting the operator.
pub(crate) fn into_ready_work(counted: &CheckoutReadyWork) -> ReadyWork {
    let mut ready: BTreeMap<RequirementClass, u32> = BTreeMap::new();
    for (requires, count) in &counted.milestones {
        match requirement_class(requires) {
            Ok(class) => *ready.entry(class).or_default() += count,
            Err(error) => tracing::warn!(
                ?requires,
                %error,
                "fleet balance: a ready milestone's :requires: is not a feature requirement; \
                 no executor can be asked for it, so it is not counted as ready work"
            ),
        }
    }
    if counted.open_issues > 0 {
        *ready.entry(RequirementClass::any()).or_default() += counted.open_issues;
    }
    ReadyWork {
        ready: ready.into_iter().collect(),
        waiting_issues: counted.waiting_issues,
    }
}

/// The requirement class of a milestone's `:requires:` entries.
///
/// Each entry is parsed exactly as it reaches placement when the milestone is
/// implemented: `ah implement` passes the entries to the loop driver
/// (`--milestone-requires`), which sends each as `{"feature": <entry>}` in the
/// SDK request's `requires` (`packages/loop-driver/src/strategies/planning.ts`),
/// where it deserializes as a [`RequiredFeature`] through its permissive wire
/// form (`ah_domain_types::executor_features`). An entry that form refuses
/// would be refused at launch too, so its milestone is not ready work for any
/// pool.
fn requirement_class(requires: &[String]) -> Result<RequirementClass, serde_json::Error> {
    let features = requires
        .iter()
        .map(|entry| {
            serde_json::from_value::<RequiredFeature>(serde_json::json!({ "feature": entry }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RequirementClass::new(features))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `:requires:` strings become the classes placement would match on,
    /// open issues join the pool `any`, a refused requirement is not counted,
    /// and the waiting issues pass through.
    #[test]
    fn checkout_counts_become_classes_and_waiting_issues() {
        let counted = CheckoutReadyWork {
            milestones: BTreeMap::from([
                (Vec::new(), 2),
                (vec!["os.macos".to_string()], 1),
                (vec!["not a feature".to_string()], 4),
            ]),
            open_issues: 3,
            waiting_issues: 2,
        };
        let macos = RequirementClass::new([serde_json::from_value::<RequiredFeature>(
            serde_json::json!({"feature": "os.macos"}),
        )
        .expect("os.macos")]);
        assert_eq!(
            into_ready_work(&counted),
            ReadyWork {
                ready: vec![(RequirementClass::any(), 5), (macos, 1)],
                waiting_issues: 2,
            }
        );
    }
}
