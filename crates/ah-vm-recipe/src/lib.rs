// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-vm-recipe` — Project VM Recipes (Layer-3 build pipeline driver).
//!
//! Implements the spec at
//! [`specs/Project-VM-Recipes.md`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Project-VM-Recipes.md):
//!
//! - [`schema`] mirrors the recipe TOML format (`[recipe]`, `[base]`,
//!   `[[stage]]`, `[output]`, `[shutdown]`).
//! - [`expr`] implements the per-stage `only_if` DSL.
//! - [`cache`] computes the recipe cache key per the spec's
//!   "Cache key composition" section.
//! - [`driver`] orchestrates a build over an [`ah_vm::VmOrchestrator`].
//!
//! The crate intentionally builds *on top of* the existing
//! `VmOrchestrator` trait rather than introducing a parallel backend
//! hierarchy (per the AH-Server-Consolidation plan, SC4, I7 resolution).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod cache;
pub mod cloud;
pub mod docker;
pub mod driver;
pub mod expr;
mod git_seed;
mod host_file;
pub mod outside;
pub mod schema;

pub use cache::{
    CacheInputs, CacheKey, CacheStageScope, ImageCache, compute_cache_key,
    compute_cache_key_for_scope, compute_coherent_cache_key_for_scope,
    compute_layer3_project_input_key, compute_per_stage_cache_keys_for_scope,
};
pub use cloud::{
    CloudBuildExecutionPlan, CloudBuildPhase, CloudBuildResources, PlannedRecipeStage,
    PlannedStageHostFile, PlannedStageSecret, PlannedStageShare, RecipeLayer, plan_cloud_vm_build,
};
pub use docker::{DockerBuildOptions, DockerBuildOutcome, build_devcontainer_image};
pub use driver::{
    BuildOptions, BuildOutcome, BuildTarget, BuildVmCleanupWatchdogCommand, MockOrchestrator,
    RecipeDriver, StageOutcome,
};
pub use expr::{Context as ExprContext, Expr};
pub use git_seed::materialize_layer3_dependency_context;
pub use schema::{
    BaseKind, BaseRef, BootstrapCarrierPolicy, HostFileCacheKeyMode, Layer3Source,
    Layer3SourceStrategy, Output, Recipe, RecipeError, RecipeMeta, Retention, Shutdown, Stage,
    StageAction, StageEnv, StageGroup, StageHostFile, StageIdempotence, StageSecret, StageShare,
};
