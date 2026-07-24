// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The devcontainer resource provider — Task-Resource-Management M2.
//!
//! # Identity mechanism (R3)
//!
//! A devcontainer is a Docker/OCI container, so it uses native **labels**:
//! - **Owning branch (R3.1)** is the label `ah-branch=<branch>`.
//! - **`ah-owner` (R3.2)** is the label `ah-owner=<deployment>`.
//!
//! # Inventory source
//!
//! `docker ps --all --filter label=ah-owner=<deployment> --format '<tmpl>'`,
//! whose tab-separated rows are parsed by [`parse_docker_ps`]. `destroy` runs
//! `docker rm --force` and is idempotent when the container is already gone.

use std::sync::Arc;
use std::time::SystemTime;

use ah_fs_snapshots_traits::{Error, Result};

use super::{
    AH_BRANCH_KEY, AH_OWNER_KEY, CommandRunner, DestroyOutcome, DiscoveredResource, OwnerTags,
    ProviderHealth, ResourceHandle, ResourcePlan, ResourceProvider, ResourceProviderKind,
    SystemCommandRunner, is_absent_error, validate_embeddable_branch_id,
};

/// The container-name prefix for AH devcontainers.
pub const DEVCONTAINER_NAME_PREFIX: &str = "ah-devcontainer-";

/// The `--format` template inventory uses: `id\tname\tah-branch\tah-owner`.
pub const DOCKER_PS_FORMAT: &str =
    "{{.ID}}\t{{.Names}}\t{{.Label \"ah-branch\"}}\t{{.Label \"ah-owner\"}}";

/// A parsed `docker ps` row for an AH devcontainer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevcontainerRow {
    /// The container id.
    pub id: String,
    /// The container name.
    pub name: String,
    /// The `ah-branch` label (R3.1), when set.
    pub owning_branch_id: Option<String>,
    /// The `ah-owner` label (R3.2), when set.
    pub deployment_id: Option<String>,
}

fn label_value(field: Option<&str>) -> Option<String> {
    match field.map(str::trim) {
        Some("") | Some("<no value>") | None => None,
        Some(v) => Some(v.to_string()),
    }
}

/// Parse `docker ps --format '{{.ID}}\t{{.Names}}\t{{.Label "ah-branch"}}\t{{.Label "ah-owner"}}'`
/// output.
pub fn parse_docker_ps(output: &str) -> Vec<DevcontainerRow> {
    output
        .lines()
        .filter_map(|line| {
            if line.trim().is_empty() {
                return None;
            }
            let mut fields = line.split('\t');
            let id = fields.next()?.trim().to_string();
            let name = fields.next().unwrap_or("").trim().to_string();
            let owning_branch_id = label_value(fields.next());
            let deployment_id = label_value(fields.next());
            if id.is_empty() {
                return None;
            }
            Some(DevcontainerRow {
                id,
                name,
                owning_branch_id,
                deployment_id,
            })
        })
        .collect()
}

/// The devcontainer resource provider.
pub struct DevcontainerResourceProvider {
    runner: Arc<dyn CommandRunner>,
    /// The container runtime CLI (`docker` by default; `podman` also works).
    runtime: String,
}

impl Default for DevcontainerResourceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl DevcontainerResourceProvider {
    /// Create a provider over the real `docker` CLI.
    pub fn new() -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
            runtime: "docker".to_string(),
        }
    }

    /// Create a provider over an injected runner and runtime name (tests).
    pub fn with_runner(runtime: impl Into<String>, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            runtime: runtime.into(),
        }
    }

    /// Pure inventory core: `docker ps` output → discovered container resources
    /// owned by `deployment_id`.
    pub fn containers_from_ps(
        &self,
        ps_output: &str,
        deployment_id: &str,
    ) -> Vec<DiscoveredResource> {
        parse_docker_ps(ps_output)
            .into_iter()
            // The `--filter` already scopes to our deployment, but re-check so
            // the pure core is correct even when fed an unfiltered dump.
            .filter(|row| row.deployment_id.as_deref().map(|d| d == deployment_id).unwrap_or(false))
            .map(|row| DiscoveredResource {
                kind: ResourceProviderKind::Devcontainer,
                resource_kind: "container".to_string(),
                identity: row.id,
                owning_branch_id: row.owning_branch_id,
                deployment_id: row.deployment_id,
                lease_id: None,
                lease_expires_at: None,
                creation_time: None,
                teardown_rank: 0,
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl ResourceProvider for DevcontainerResourceProvider {
    fn kind(&self) -> ResourceProviderKind {
        ResourceProviderKind::Devcontainer
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: ResourceProviderKind::Devcontainer,
            resource_kind: "container".to_string(),
            planned_name: format!("{DEVCONTAINER_NAME_PREFIX}{branch_id}"),
            idempotency_token: format!("devcontainer:{branch_id}"),
        }
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        validate_embeddable_branch_id(&plan.branch_id)?;
        // Idempotent (R2): a container already labelled for this branch is
        // reused rather than re-created.
        if let Some(found) = self
            .inventory(&owner.deployment_id)
            .await?
            .into_iter()
            .find(|r| r.owning_branch_id.as_deref() == Some(plan.branch_id.as_str()))
        {
            return Ok(ResourceHandle {
                kind: ResourceProviderKind::Devcontainer,
                resource_kind: "container".to_string(),
                identity: found.identity,
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            });
        }

        // Create the container detached, stamping the R3 labels. The concrete
        // image/entrypoint is the devcontainer runtime's concern; the contract
        // guarantees the container carries its ownership labels.
        let owner_label = format!("{AH_OWNER_KEY}={}", owner.deployment_id);
        let branch_label = format!("{AH_BRANCH_KEY}={}", owner.branch_id);
        let out = self.runner.run(
            &self.runtime,
            &[
                "create",
                "--name",
                &plan.planned_name,
                "--label",
                &owner_label,
                "--label",
                &branch_label,
            ],
        );
        if !out.success {
            return Err(Error::provider(format!(
                "{} create {} failed: {}",
                self.runtime,
                plan.planned_name,
                out.stderr.trim()
            )));
        }
        let identity = out.stdout.trim();
        let identity = if identity.is_empty() {
            plan.planned_name.clone()
        } else {
            identity.to_string()
        };
        Ok(ResourceHandle {
            kind: ResourceProviderKind::Devcontainer,
            resource_kind: "container".to_string(),
            identity,
            token: plan.idempotency_token.clone(),
            owning_branch_id: owner.branch_id.clone(),
            deployment_id: owner.deployment_id.clone(),
        })
    }

    async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        let filter = format!("label={AH_OWNER_KEY}={deployment_id}");
        let out = self.runner.run(
            &self.runtime,
            &[
                "ps",
                "--all",
                "--no-trunc",
                "--filter",
                &filter,
                "--format",
                DOCKER_PS_FORMAT,
            ],
        );
        if !out.success {
            // No runtime available ⇒ nothing to reconcile here.
            return Ok(Vec::new());
        }
        Ok(self.containers_from_ps(&out.stdout, deployment_id))
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        let out = self.runner.run(
            &self.runtime,
            &["rm", "--force", "--volumes", &target.identity],
        );
        if out.success {
            Ok(DestroyOutcome::Destroyed)
        } else if is_absent_error(&out.stderr) {
            Ok(DestroyOutcome::AlreadyGone)
        } else {
            Err(Error::snapshot_cleanup(format!(
                "{} rm {} failed: {}",
                self.runtime,
                target.identity,
                out.stderr.trim()
            )))
        }
    }

    fn creation_time(&self, resource: &DiscoveredResource) -> Option<SystemTime> {
        resource.creation_time
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::super::CommandResult;
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn parses_docker_ps_labels_and_scopes_to_deployment() {
        let out = "abc123\tah-devcontainer-b1\tb1\tdep-A\n\
                   def456\tah-devcontainer-b2\tb2\tdep-B\n\
                   ghi789\tunlabelled\t<no value>\t<no value>\n";
        let rows = parse_docker_ps(out);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].owning_branch_id.as_deref(), Some("b1"));
        assert_eq!(rows[0].deployment_id.as_deref(), Some("dep-A"));
        assert_eq!(rows[2].owning_branch_id, None);

        let provider = DevcontainerResourceProvider::new();
        let ours = provider.containers_from_ps(out, "dep-A");
        assert_eq!(ours.len(), 1, "only dep-A containers are ours");
        assert_eq!(ours[0].identity, "abc123");
        assert_eq!(ours[0].owning_branch_id.as_deref(), Some("b1"));
        assert_eq!(ours[0].resource_kind, "container");
    }

    #[tokio::test]
    async fn destroy_is_idempotent_when_container_absent() {
        struct NoContainer(Mutex<Vec<Vec<String>>>);
        impl CommandRunner for NoContainer {
            fn run(&self, program: &str, args: &[&str]) -> CommandResult {
                self.0.lock().unwrap().push(
                    std::iter::once(program.to_string())
                        .chain(args.iter().map(|s| s.to_string()))
                        .collect(),
                );
                CommandResult::failure("Error: No such container: ah-devcontainer-b1")
            }
        }
        let provider = DevcontainerResourceProvider::with_runner(
            "docker",
            Arc::new(NoContainer(Mutex::new(Vec::new()))),
        );
        let target = DiscoveredResource {
            kind: ResourceProviderKind::Devcontainer,
            resource_kind: "container".to_string(),
            identity: "ah-devcontainer-b1".to_string(),
            owning_branch_id: Some("b1".to_string()),
            deployment_id: Some("dep-A".to_string()),
            lease_id: None,
            lease_expires_at: None,
            creation_time: None,
            teardown_rank: 0,
        };
        assert_eq!(
            provider.destroy(&target).await.expect("idempotent"),
            DestroyOutcome::AlreadyGone
        );
    }

    #[test]
    fn plan_name_carries_branch() {
        let provider = DevcontainerResourceProvider::new();
        let plan = provider.plan("b7");
        assert_eq!(plan.planned_name, "ah-devcontainer-b7");
        assert_eq!(plan.idempotency_token, "devcontainer:b7");
    }
}
