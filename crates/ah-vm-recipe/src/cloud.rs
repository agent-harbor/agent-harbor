// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-neutral execution plan for temporary cloud VM image builds.
//!
//! M58 does not materialize provider-specific images. This module records the
//! portable recipe graph and resource inputs a later cloud adapter can execute
//! inside a short-lived VM, using the same stage order as the local VM driver
//! and Dockerfile lowering path.

use std::collections::BTreeMap;

use crate::schema::{BaseFlavor, HostFileCacheKeyMode, Recipe, RecipeError};

/// Image layer associated with a planned recipe stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecipeLayer {
    /// Layer 3 project image.
    Layer3,
    /// Layer 4 session starting point.
    Layer4,
}

/// Resource request for a temporary cloud VM build worker.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CloudBuildResources {
    /// Requested vCPU count, if declared by the recipe.
    pub cpus: Option<u32>,
    /// Requested memory in MiB, if declared by the recipe.
    pub memory_mb: Option<u32>,
    /// Requested disk size in GiB, if declared by the recipe.
    pub disk_gb: Option<u32>,
    /// SSH/provisioning user to use inside the temporary VM, if declared.
    pub ssh_user: Option<String>,
}

/// A host share used by a planned stage.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlannedStageShare {
    /// Host-side source path from the recipe.
    pub host: String,
    /// Guest mount tag.
    pub tag: String,
    /// Access mode. Cross-OS plans reject `rw`.
    pub mode: String,
}

/// A secret reference used by a planned stage.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlannedStageSecret {
    /// Host environment variable that supplies the secret, when applicable.
    pub host_env: Option<String>,
    /// Host file path that supplies the secret, when applicable.
    pub host_file: Option<String>,
    /// Environment variable exposed to the stage inside the build VM.
    pub expose_as: String,
    /// Whether a missing source is accepted.
    pub optional: bool,
}

/// A host file carrier used by a planned stage.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlannedStageHostFile {
    /// Host source path from the recipe.
    pub source: String,
    /// Guest destination path.
    pub dest: String,
    /// chmod mode applied after transfer.
    pub mode: String,
    /// Whether the transferred blob should be stripped first.
    pub strip: bool,
    /// Cache-key mode for this host file carrier.
    pub cache_key: HostFileCacheKeyMode,
    /// Whether a missing source is accepted.
    pub optional: bool,
}

/// One stage in the provider-neutral cloud execution plan.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlannedRecipeStage {
    /// Layer this stage belongs to.
    pub layer: RecipeLayer,
    /// Stage name.
    pub name: String,
    /// Optional idempotence check script.
    pub check_script: Option<String>,
    /// Required repair/install script.
    pub repair_script: String,
    /// Optional idempotence verification script.
    pub verify_script: Option<String>,
    /// In-guest user to run the stage as, if the recipe declares one.
    pub user: Option<String>,
    /// Optional `only_if` expression copied from the recipe.
    pub only_if: Option<String>,
    /// Per-stage timeout in seconds.
    pub timeout_secs: u64,
    /// Stage environment variables.
    pub env: BTreeMap<String, String>,
    /// Secret references required by this stage. Values are not resolved into
    /// the plan.
    pub secrets: Vec<PlannedStageSecret>,
    /// Host-file carriers required by this stage.
    pub host_files: Vec<PlannedStageHostFile>,
    /// Whether the same stage is representable as Dockerfile/BuildKit steps.
    pub dockerfile_lowerable: bool,
    /// Host shares required by this stage.
    pub shares: Vec<PlannedStageShare>,
}

/// Provider-neutral plan for building a recipe in a temporary cloud VM.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CloudBuildExecutionPlan {
    /// Parent image reference from `[base].image`.
    pub base_image: String,
    /// Base OS family from `[base].family`.
    pub family: String,
    /// Effective Linux base-image flavor, when applicable.
    pub flavor: Option<BaseFlavor>,
    /// Temporary VM resource request.
    pub resources: CloudBuildResources,
    /// Ordered Layer-3 then Layer-4 stage graph.
    pub stages: Vec<PlannedRecipeStage>,
    /// Output tags requested by the recipe.
    pub output_tags: Vec<String>,
}

/// Build a cloud execution plan from a recipe.
///
/// This performs cross-OS portability validation up front: writable host
/// shares are rejected, while read-only source carriers and host-file/delta
/// inputs remain representable in the plan.
pub fn plan_cloud_vm_build(recipe: &Recipe) -> Result<CloudBuildExecutionPlan, RecipeError> {
    recipe.validate_cross_os_portability()?;

    let mut stages = Vec::new();
    stages.extend(
        recipe
            .layer3_stages()
            .iter()
            .map(|stage| planned_stage(RecipeLayer::Layer3, stage)),
    );
    stages.extend(
        recipe
            .layer4_stages()
            .iter()
            .map(|stage| planned_stage(RecipeLayer::Layer4, stage)),
    );

    Ok(CloudBuildExecutionPlan {
        base_image: recipe.base.image.clone(),
        family: recipe.base.family.clone(),
        flavor: recipe.base.effective_flavor(),
        resources: CloudBuildResources {
            cpus: recipe.base.cpus,
            memory_mb: recipe.base.memory_mb,
            disk_gb: recipe.base.disk_gb,
            ssh_user: recipe.base.ssh_user.clone(),
        },
        stages,
        output_tags: recipe.output.tags.clone(),
    })
}

fn planned_stage(layer: RecipeLayer, stage: &crate::schema::Stage) -> PlannedRecipeStage {
    PlannedRecipeStage {
        layer,
        name: stage.name.clone(),
        check_script: stage.check_script().map(ToString::to_string),
        repair_script: stage.repair_script().to_string(),
        verify_script: stage.verify_script().map(ToString::to_string),
        user: stage.user.clone(),
        only_if: stage.only_if.clone(),
        timeout_secs: stage.timeout_secs,
        env: stage.env.0.clone(),
        secrets: stage
            .secrets
            .iter()
            .map(|secret| PlannedStageSecret {
                host_env: secret.host_env.clone(),
                host_file: secret.host_file.clone(),
                expose_as: secret.expose_as.clone(),
                optional: secret.optional,
            })
            .collect(),
        host_files: stage
            .host_files
            .iter()
            .map(|host_file| PlannedStageHostFile {
                source: host_file.source.clone(),
                dest: host_file.dest.clone(),
                mode: host_file.mode.clone(),
                strip: host_file.strip,
                cache_key: host_file.cache_key,
                optional: host_file.optional,
            })
            .collect(),
        dockerfile_lowerable: stage_is_dockerfile_lowerable(stage),
        shares: stage
            .shares
            .iter()
            .map(|share| PlannedStageShare {
                host: share.host.clone(),
                tag: share.tag.clone(),
                mode: share.mode.clone(),
            })
            .collect(),
    }
}

fn stage_is_dockerfile_lowerable(stage: &crate::schema::Stage) -> bool {
    stage.only_if.is_none()
        && stage.secrets.is_empty()
        && stage.shares.iter().all(|share| share.mode == "ro")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Recipe;

    #[test]
    fn cloud_plan_preserves_provider_neutral_stage_inputs() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "layered"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"
ssh_user = "agent"
cpus = 4
memory_mb = 8192
disk_gb = 160

[[layer3.stage]]
name = "project-image"
script = "stages/repair.sh"
user = "agent"
only_if = "platform == \"linux\""
timeout_secs = 120

[layer3.stage.idempotence.check]
script = "stages/check.sh"

[layer3.stage.idempotence.repair]
script = "stages/repair.sh"

[layer3.stage.idempotence.verify]
script = "stages/verify.sh"

[layer3.stage.env]
AH_PROJECT_BUILD_ROOT = "/home/agent/demo"

[[layer3.stage.secret]]
host_env = "TOKEN"
expose_as = "TOKEN"
optional = true

[[layer3.stage.host_file]]
source = "carriers/delta.patch"
dest = "/tmp/ah-vm-build/delta.patch"
mode = "0600"
cache_key = "metadata"
optional = true

[[layer3.stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[output]
tags = ["latest"]
"#,
        )
        .expect("recipe parses");

        let plan = plan_cloud_vm_build(&recipe).expect("read-only source carriers are portable");

        assert_eq!(plan.resources.ssh_user.as_deref(), Some("agent"));
        assert_eq!(plan.resources.cpus, Some(4));
        assert_eq!(plan.stages.len(), 1);
        let stage = &plan.stages[0];
        assert_eq!(stage.layer, RecipeLayer::Layer3);
        assert_eq!(stage.user.as_deref(), Some("agent"));
        assert_eq!(stage.only_if.as_deref(), Some("platform == \"linux\""));
        assert_eq!(stage.timeout_secs, 120);
        assert_eq!(
            stage.env.get("AH_PROJECT_BUILD_ROOT").map(String::as_str),
            Some("/home/agent/demo")
        );
        assert_eq!(stage.secrets.len(), 1);
        assert_eq!(stage.secrets[0].host_env.as_deref(), Some("TOKEN"));
        assert_eq!(stage.secrets[0].expose_as, "TOKEN");
        assert!(stage.secrets[0].optional);
        assert_eq!(stage.host_files.len(), 1);
        assert_eq!(stage.host_files[0].source, "carriers/delta.patch");
        assert_eq!(
            stage.host_files[0].cache_key,
            HostFileCacheKeyMode::Metadata
        );
        assert!(stage.host_files[0].optional);
        assert_eq!(stage.shares.len(), 1);
        assert_eq!(stage.shares[0].mode, "ro");
        assert!(
            !stage.dockerfile_lowerable,
            "dynamic only_if stages need a runtime executor, not static Dockerfile lowering"
        );
    }
}
