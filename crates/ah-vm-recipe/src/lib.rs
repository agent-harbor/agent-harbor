// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-vm-recipe` — Project VM Recipes (Layer-3 build pipeline driver).
//!
//! Implements the spec at
//! [`specs/Public/Project-VM-Recipes.md`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Project-VM-Recipes.md):
//!
//! - [`schema`] mirrors the recipe TOML format (`[recipe]`, `[base]`,
//!   `[[stage]]`, `[output]`, `[shutdown]`).
//! - [`expr`] implements the per-stage `only_if` DSL.
//! - [`cache`] computes the recipe cache key per the spec's
//!   "Cache key composition" section.
//!
//! The `driver` module (added in a subsequent commit) orchestrates a
//! build over the existing [`ah_vm::VmOrchestrator`] trait.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod cache;
pub mod expr;
pub mod schema;

pub use cache::{CacheInputs, CacheKey, ImageCache, compute_cache_key};
pub use expr::{Context as ExprContext, Expr};
pub use schema::{
    BaseRef, Output, Recipe, RecipeError, RecipeMeta, Retention, Shutdown, Stage, StageEnv,
    StageHostFile, StageSecret, StageShare,
};
