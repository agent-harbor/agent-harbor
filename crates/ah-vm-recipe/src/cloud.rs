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
    /// Ordered cache-key input declarations used by this stage.
    pub cache_key_inputs: Vec<String>,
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

/// One provider-neutral operation in the ordered cloud VM build contract.
///
/// This is a recipe ordering specification, not an executable frozen-source
/// transfer API. No in-repository cloud consumer owns a durable frozen bundle
/// yet; an adapter must not reread a live worktree and claim this plan froze
/// it. Host filesystem paths deliberately do not cross this API boundary.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case", tag = "operation")]
pub enum CloudBuildPhase {
    /// Materialize the provider-created bounded dependency context at the
    /// guest project destination before any Layer-3 stage executes.
    ProvisionBoundedDependencyContext {
        /// Recipe share tag used as the logical dependency-context source.
        share: String,
        /// Guest-local project destination.
        destination: String,
        /// Ordered, deduplicated dependency declarations from Layer-3 stages
        /// through the named warmup boundary.
        dependency_inputs: Vec<String>,
    },
    /// Execute one named recipe stage.
    RunStage {
        /// Layer containing the stage.
        layer: RecipeLayer,
        /// Name of the stage to execute.
        name: String,
    },
    /// Materialize the bounded checkout seed after the warmup boundary.
    MaterializeBoundedCheckoutSeed {
        /// Layer-3 warmup stage that must have completed successfully.
        after_stage: String,
        /// Guest-local project destination.
        destination: String,
    },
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
    /// Ordered provider-neutral operations an adapter must execute around the
    /// dependency/source boundary. This contains no host paths.
    pub phases: Vec<CloudBuildPhase>,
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
    let phases = cloud_build_phases(recipe);
    stages.extend(
        recipe
            .layer4_stages()
            .iter()
            .map(|stage| planned_stage(RecipeLayer::Layer4, stage)),
    );

    let plan = CloudBuildExecutionPlan {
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
        phases,
        output_tags: recipe.output.tags.clone(),
    };
    plan.validate_phases().map_err(RecipeError::Validation)?;
    Ok(plan)
}

impl CloudBuildExecutionPlan {
    /// Validate that the phase contract names every stage exactly once and
    /// places dependency-first operations at their required boundary.
    pub fn validate_phases(&self) -> Result<(), String> {
        let expected_stages = self
            .stages
            .iter()
            .map(|stage| (stage.layer, stage.name.as_str()))
            .collect::<Vec<_>>();
        let actual_stages = self
            .phases
            .iter()
            .filter_map(|phase| match phase {
                CloudBuildPhase::RunStage { layer, name } => Some((*layer, name.as_str())),
                _ => None,
            })
            .collect::<Vec<_>>();
        if actual_stages != expected_stages {
            return Err(
                "cloud phase contract does not execute the planned stages in order".to_string(),
            );
        }

        let dependency_contexts = self
            .phases
            .iter()
            .enumerate()
            .filter_map(|(index, phase)| match phase {
                CloudBuildPhase::ProvisionBoundedDependencyContext { .. } => Some(index),
                _ => None,
            })
            .collect::<Vec<_>>();
        let checkout_seeds = self
            .phases
            .iter()
            .enumerate()
            .filter_map(|(index, phase)| match phase {
                CloudBuildPhase::MaterializeBoundedCheckoutSeed { .. } => Some(index),
                _ => None,
            })
            .collect::<Vec<_>>();
        if dependency_contexts.is_empty() && checkout_seeds.is_empty() {
            return Ok(());
        }
        if dependency_contexts.len() != 1 || checkout_seeds.len() != 1 {
            return Err("cloud dependency-first phase contract must contain one context and one checkout seed operation".to_string());
        }
        let dependency_context = dependency_contexts[0];
        let checkout_seed = checkout_seeds[0];
        if dependency_context >= checkout_seed {
            return Err(
                "cloud dependency context must precede checkout seed materialization".to_string(),
            );
        }
        let CloudBuildPhase::MaterializeBoundedCheckoutSeed { after_stage, .. } =
            &self.phases[checkout_seed]
        else {
            unreachable!("checkout-seed index was selected from matching phases");
        };
        if !matches!(
            self.phases.get(checkout_seed.saturating_sub(1)),
            Some(CloudBuildPhase::RunStage {
                layer: RecipeLayer::Layer3,
                name,
            }) if name == after_stage
        ) {
            return Err(
                "cloud checkout seed must immediately follow its named Layer-3 warmup stage"
                    .to_string(),
            );
        }
        let CloudBuildPhase::ProvisionBoundedDependencyContext {
            share,
            destination,
            dependency_inputs,
        } = &self.phases[dependency_context]
        else {
            unreachable!("dependency-context index was selected from matching phases");
        };
        let warmup_stage = self
            .stages
            .iter()
            .position(|stage| stage.layer == RecipeLayer::Layer3 && stage.name == *after_stage)
            .ok_or_else(|| {
                "cloud checkout seed names a Layer-3 warmup stage absent from the plan".to_string()
            })?;
        if !self.stages[..=warmup_stage]
            .iter()
            .any(|stage| stage.shares.iter().any(|stage_share| stage_share.tag == *share))
        {
            return Err(
                "cloud dependency context share is absent from the Layer-3 warmup surface"
                    .to_string(),
            );
        }
        let expected_inputs = declared_dependency_inputs(&self.stages[..=warmup_stage]);
        if expected_inputs.is_empty() || dependency_inputs.is_empty() {
            return Err(
                "cloud dependency-first phase contract must declare non-empty dependency inputs"
                    .to_string(),
            );
        }
        if dependency_inputs != &expected_inputs {
            return Err(
                "cloud dependency inputs do not exactly match Layer-3 stages through the warmup boundary"
                    .to_string(),
            );
        }
        let CloudBuildPhase::MaterializeBoundedCheckoutSeed {
            destination: seed_destination,
            ..
        } = &self.phases[checkout_seed]
        else {
            unreachable!("checkout-seed index was selected from matching phases");
        };
        if destination != seed_destination {
            return Err(
                "cloud dependency context and checkout seed must use the same project destination"
                    .to_string(),
            );
        }
        if self.phases[..dependency_context].iter().any(|phase| {
            matches!(
                phase,
                CloudBuildPhase::RunStage {
                    layer: RecipeLayer::Layer3,
                    ..
                }
            )
        }) {
            return Err("cloud dependency context must precede every Layer-3 stage".to_string());
        }
        Ok(())
    }
}

fn cloud_build_phases(recipe: &Recipe) -> Vec<CloudBuildPhase> {
    let mut phases = Vec::new();
    let source = recipe.layer3_source.as_ref();
    if let Some(source) = source {
        let warmup_index = recipe
            .layer3_source_warmup_index()
            .expect("validated dependency-first warmup stage");
        phases.push(CloudBuildPhase::ProvisionBoundedDependencyContext {
            share: source.share.clone(),
            destination: source.destination.clone(),
            dependency_inputs: declared_dependency_inputs(
                &recipe.layer3_stages()[..=warmup_index]
                    .iter()
                    .map(|stage| planned_stage(RecipeLayer::Layer3, stage))
                    .collect::<Vec<_>>(),
            ),
        });
    }
    for stage in recipe.layer3_stages() {
        phases.push(CloudBuildPhase::RunStage {
            layer: RecipeLayer::Layer3,
            name: stage.name.clone(),
        });
        if source.is_some_and(|source| source.warmup_through == stage.name) {
            phases.push(CloudBuildPhase::MaterializeBoundedCheckoutSeed {
                after_stage: stage.name.clone(),
                destination: source.expect("source was checked").destination.clone(),
            });
        }
    }
    for stage in recipe.layer4_stages() {
        phases.push(CloudBuildPhase::RunStage {
            layer: RecipeLayer::Layer4,
            name: stage.name.clone(),
        });
    }
    phases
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
        cache_key_inputs: stage.cache_key_inputs.clone(),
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

fn declared_dependency_inputs(stages: &[PlannedRecipeStage]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    stages
        .iter()
        .flat_map(|stage| stage.cache_key_inputs.iter())
        .filter(|input| seen.insert((*input).clone()))
        .cloned()
        .collect()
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
    use anyhow::Context as _;
    use std::any::Any;
    use std::fs::File;
    use std::io::Write as _;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn run_logged_cloud_test(name: &str, test: impl FnOnce(&mut File) -> anyhow::Result<()>) {
        let log_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-vm-recipe/cloud");
        std::fs::create_dir_all(&log_root).expect("create M68 cloud test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let log_path = log_root.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let mut log = File::create(&log_path).expect("create M68 cloud test log");
        match catch_unwind(AssertUnwindSafe(|| test(&mut log))) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                writeln!(log, "failure={error:#}").ok();
                log.flush().ok();
                let bytes =
                    std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{error:#}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
            Err(payload) => {
                let message = cloud_panic_message(payload.as_ref()).to_string();
                writeln!(log, "panic={message}").ok();
                log.flush().ok();
                let bytes =
                    std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{message}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
        }
    }

    fn cloud_panic_message(payload: &(dyn Any + Send)) -> &str {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload")
    }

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
        assert_eq!(
            plan.phases,
            vec![CloudBuildPhase::RunStage {
                layer: RecipeLayer::Layer3,
                name: "project-image".to_string(),
            }]
        );
        plan.validate_phases().expect("ordinary cloud plan phases are valid");
    }

    #[test]
    fn cloud_plan_preserves_dependency_first_source_boundary() {
        run_logged_cloud_test("dependency-first-cloud-plan", |log| {
            let recipe = Recipe::from_str(
                r#"
[recipe]
name = "cloud-source-boundary"
description = "portable source boundary"
output_image_pattern = "ah-{project}"

[base]
kind = "vm"
image = "ah-linux-ubuntu-base"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "warmup.sh"
cache_key_inputs = ["deps.lock", "shared.lock", "deps.lock"]

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[stage]]
name = "checkout-finalize"
script = "finalize.sh"

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/home/agent/project"
warmup_through = "dependency-warmup"

[output]
tags = ["latest"]
"#,
            )?;
            let mut plan = plan_cloud_vm_build(&recipe)?;
            writeln!(log, "plan={}", serde_json::to_string_pretty(&plan)?)?;
            anyhow::ensure!(
                plan.phases
                    == vec![
                        CloudBuildPhase::ProvisionBoundedDependencyContext {
                            share: "workspace".to_string(),
                            destination: "/home/agent/project".to_string(),
                            dependency_inputs: vec![
                                "deps.lock".to_string(),
                                "shared.lock".to_string(),
                            ],
                        },
                        CloudBuildPhase::RunStage {
                            layer: RecipeLayer::Layer3,
                            name: "dependency-warmup".to_string(),
                        },
                        CloudBuildPhase::MaterializeBoundedCheckoutSeed {
                            after_stage: "dependency-warmup".to_string(),
                            destination: "/home/agent/project".to_string(),
                        },
                        CloudBuildPhase::RunStage {
                            layer: RecipeLayer::Layer3,
                            name: "checkout-finalize".to_string(),
                        },
                    ],
                "cloud plan did not publish the dependency-first phase ordering metadata"
            );
            anyhow::ensure!(
                plan.stages[0].cache_key_inputs
                    == vec![
                        "deps.lock".to_string(),
                        "shared.lock".to_string(),
                        "deps.lock".to_string(),
                    ],
                "cloud stage plan dropped the declared cache-key inputs"
            );
            plan.validate_phases()
                .map_err(anyhow::Error::msg)
                .context("generated cloud phase contract must validate")?;
            let phase_json = serde_json::to_string(&plan.phases)?;
            anyhow::ensure!(
                !phase_json.contains("host"),
                "cloud dependency-first phase contract leaked a host path: {phase_json}"
            );
            if let CloudBuildPhase::ProvisionBoundedDependencyContext {
                dependency_inputs, ..
            } = &mut plan.phases[0]
            {
                dependency_inputs.clear();
            } else {
                anyhow::bail!("expected dependency context provisioning phase");
            }
            let validation = plan
                .validate_phases()
                .expect_err("empty dependency declarations must invalidate cloud phase contract");
            anyhow::ensure!(
                validation.contains("non-empty dependency inputs"),
                "unexpected dependency-input validation failure: {validation}"
            );

            plan = plan_cloud_vm_build(&recipe)?;
            if let CloudBuildPhase::ProvisionBoundedDependencyContext {
                dependency_inputs, ..
            } = &mut plan.phases[0]
            {
                dependency_inputs.reverse();
            } else {
                anyhow::bail!("expected dependency context provisioning phase");
            }
            let validation = plan.validate_phases().expect_err(
                "reordered dependency declarations must invalidate cloud phase contract",
            );
            anyhow::ensure!(
                validation.contains("do not exactly match"),
                "unexpected dependency declaration validation failure: {validation}"
            );

            plan = plan_cloud_vm_build(&recipe)?;
            plan.phases.swap(1, 2);
            let validation = plan
                .validate_phases()
                .expect_err("reordered checkout seed must invalidate cloud phase contract");
            anyhow::ensure!(
                validation.contains("immediately follow"),
                "unexpected phase validation failure: {validation}"
            );
            Ok(())
        });
    }
}
