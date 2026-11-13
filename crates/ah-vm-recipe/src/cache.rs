// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cache-key composition + local cache index.
//!
//! Implements the algorithm in
//! [`specs/Project-VM-Recipes.md §"Cache key composition"`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Project-VM-Recipes.md).
//! In source order, the cache key is the sha256 of a deterministic byte
//! stream built from:
//!
//! 1. The content digest of the resolved base image.
//! 2. The verbatim recipe TOML bytes.
//! 3. For each surviving stage (post-`only_if` filtering): name, resolved
//!    user, stage script bytes, sorted `(path, blob-sha256)` list for the
//!    `cache_key_inputs` globs, host_file (dest, mode, blob-sha) tuples.
//! 4. The SHA-256 of the running `ah` binary's content.
//! 5. The host CPU architecture (`aarch64` / `x86_64`).
//! 6. The target backend identifier (`tart` / `lima` / `qemu` / `kubevirt`).
//!
//! Secret VALUES are never hashed — only the env-var NAME and the
//! recipe-author's choice of `host_env` / `host_file` SOURCE (which is
//! part of the recipe TOML at step 2).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};

use anyhow::Context as _;
use fs2::FileExt;
use sha2::{Digest, Sha256};

use crate::expr::{Context, Expr};
use crate::git_seed::{
    Layer3SourcePlan, capture_layer3_source_plan, tracked_dependency_inputs_for_globs,
};
use crate::host_file::resolve_host_file_source;
use crate::schema::{
    BaseFlavor, BaseKind, HostFileCacheKeyMode, Layer3SourceStrategy, Recipe, Stage,
};

const LAYER3_CACHE_IDENTITY_VERSION: &[u8] = b"ah-layer3-recipe-cache/v2\n";

/// Hex-encoded sha256 cache key.
pub type CacheKey = String;

/// Inputs to [`compute_cache_key`].
///
/// `base_image_digest`, `ah_self_digest`, `arch`, and `backend` are
/// driver-supplied. The `recipe_root` is the directory containing the
/// recipe TOML; stage scripts and `cache_key_inputs` globs are resolved
/// relative to it.
#[derive(Clone, Debug)]
pub struct CacheInputs<'a> {
    /// The recipe being keyed.
    pub recipe: &'a Recipe,

    /// The verbatim bytes of the recipe TOML file. Hashed as step 2.
    pub recipe_toml_bytes: &'a [u8],

    /// Content digest of the resolved base image (step 1).
    pub base_image_digest: &'a str,

    /// The directory the recipe TOML lives in. Stage `script` paths and
    /// `cache_key_inputs` globs are resolved relative to this directory.
    pub recipe_root: &'a Path,

    /// Sha256 of the running `ah` binary (step 4). Use the literal
    /// `"unknown"` fallback when self-digest is unavailable.
    pub ah_self_digest: &'a str,

    /// Host CPU architecture (step 5).
    pub arch: &'a str,

    /// Target backend identifier (step 6).
    pub backend: &'a str,

    /// The `only_if` evaluation context (used to filter stages before
    /// hashing per the spec's "stages that survive `only_if` resolution"
    /// rule).
    pub expr_context: &'a Context,
}

/// Stage subset to include when composing recipe cache keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheStageScope {
    /// Include only Layer-3 project-image stages.
    Layer3,
    /// Include Layer-3 followed by Layer-4.
    FullGraph,
}

/// SC22 C1e: compute the chain of per-stage cache keys for a recipe.
///
/// `keys[N]` is `sha256(recipe-meta-block || base-image-digest ||
/// hash_of_stages_0..=N)`. The "recipe-meta-block" mirrors the
/// non-stage parts of [`compute_cache_key`] (recipe TOML bytes, ah
/// self-digest, arch, backend) so a change in any of those still
/// invalidates every stage.
///
/// `keys` is in the same order as `recipe.execution_stages()` AFTER `only_if`
/// filtering — stages that don't survive are absent. Callers (the
/// driver) zip the returned `(stage_idx, key)` pairs with the recipe
/// stages and look the key up in the per-stage cache to decide
/// whether a stage can be reused.
///
/// Used by `--from-stage X`: stage X and everything after it get
/// fresh keys (because the cache check is intentionally skipped); for
/// earlier stages the driver still asks the per-stage cache, so a
/// `--from-stage` invocation only re-runs the targeted region.
pub fn compute_per_stage_cache_keys(
    inputs: &CacheInputs<'_>,
) -> anyhow::Result<Vec<(usize, CacheKey)>> {
    compute_per_stage_cache_keys_for_scope(inputs, CacheStageScope::FullGraph)
}

/// Compute per-stage cache keys for a selected recipe stage scope.
pub fn compute_per_stage_cache_keys_for_scope(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
) -> anyhow::Result<Vec<(usize, CacheKey)>> {
    if scope == CacheStageScope::FullGraph {
        reject_unfrozen_full_graph_scope(inputs, scope, None)?;
    }
    let source_plan = inputs
        .recipe
        .layer3_source
        .as_ref()
        .map(|_| capture_layer3_source_plan(inputs.recipe, inputs.recipe_root))
        .transpose()?;
    compute_per_stage_cache_keys_for_scope_with_source_plan(inputs, scope, source_plan.as_ref())
}

/// Compute per-stage keys from a caller-owned frozen source plan. This is
/// crate-visible because build lowering must not recapture live inputs after
/// selecting its cache identity.
pub(crate) fn compute_per_stage_cache_keys_for_scope_with_source_plan(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<Vec<(usize, CacheKey)>> {
    inputs.recipe.validate().map_err(|e| anyhow::anyhow!("invalid recipe: {e}"))?;
    reject_unfrozen_full_graph_scope(inputs, scope, source_plan)?;

    // Recipe-meta prefix: feed once at the top, then per-stage we
    // extend it. `sha2::Sha256` is `Clone`, so we incrementally
    // extend a running hasher and snapshot it after each stage.
    let prefix = || -> anyhow::Result<Sha256> {
        let mut h = Sha256::new();
        h.update(b"base-image:");
        h.update(inputs.base_image_digest.as_bytes());
        h.update(b"\n");
        h.update(b"recipe-toml:");
        let mut len_buf = [0u8; 8];
        len_buf.copy_from_slice(&(inputs.recipe_toml_bytes.len() as u64).to_le_bytes());
        h.update(len_buf);
        h.update(inputs.recipe_toml_bytes);
        h.update(b"\n");
        h.update(b"ah-self-digest:");
        h.update(inputs.ah_self_digest.as_bytes());
        h.update(b"\n");
        h.update(b"arch:");
        h.update(inputs.arch.as_bytes());
        h.update(b"\n");
        h.update(b"backend:");
        h.update(inputs.backend.as_bytes());
        h.update(b"\n");
        Ok(h)
    };

    let mut running = match scope {
        CacheStageScope::Layer3 => layer3_semantic_prefix(inputs, source_plan)?,
        CacheStageScope::FullGraph => prefix()?,
    };
    let mut keys: Vec<(usize, CacheKey)> = Vec::new();
    let stages = scoped_stages(inputs.recipe, scope);
    let source_boundary = layer3_source_boundary(inputs, scope, source_plan)?;
    for (idx, stage) in stages.iter().enumerate() {
        if let Some(boundary) = source_boundary
            .as_ref()
            .filter(|boundary| idx == boundary.after_stage_index + 1)
        {
            hash_semantic_field(
                &mut running,
                b"checkout-seed-identity",
                boundary.identity.as_bytes(),
            );
        }
        if !stage_survives_only_if(stage, inputs.expr_context)? {
            continue;
        }
        match scope {
            CacheStageScope::Layer3 => hash_layer3_stage(
                &mut running,
                stage,
                inputs.recipe_root,
                source_boundary
                    .as_ref()
                    .is_some_and(|boundary| idx <= boundary.after_stage_index),
                source_plan,
            )?,
            CacheStageScope::FullGraph => hash_stage(&mut running, stage, inputs.recipe_root)?,
        }
        // Snapshot the running hasher and emit the key for this
        // cumulative stage chain. `clone()` is cheap (a single
        // sha2 state copy).
        let snapshot = running.clone().finalize();
        keys.push((idx, hex(&snapshot)));
    }
    Ok(keys)
}

/// Compute the cache key per the spec.
pub fn compute_cache_key(inputs: &CacheInputs<'_>) -> anyhow::Result<CacheKey> {
    compute_cache_key_for_scope(inputs, CacheStageScope::FullGraph)
}

/// Compute the cache key for a selected recipe stage scope.
pub fn compute_cache_key_for_scope(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
) -> anyhow::Result<CacheKey> {
    inputs.recipe.validate().map_err(|e| anyhow::anyhow!("invalid recipe: {e}"))?;

    if inputs.recipe.layer3_source.is_some() {
        if scope == CacheStageScope::FullGraph {
            reject_unfrozen_full_graph_scope(inputs, scope, None)?;
        }
        let source_plan = capture_layer3_source_plan(inputs.recipe, inputs.recipe_root)?;
        return compute_layer3_semantic_cache_key(inputs, Some(&source_plan));
    }
    if scope == CacheStageScope::Layer3 {
        return compute_layer3_semantic_cache_key(inputs, None);
    }

    let mut hasher = Sha256::new();

    // (1) base image digest
    hasher.update(b"base-image:");
    hasher.update(inputs.base_image_digest.as_bytes());
    hasher.update(b"\n");

    // (2) verbatim recipe TOML bytes
    hasher.update(b"recipe-toml:");
    let mut len_buf = [0u8; 8];
    len_buf.copy_from_slice(&(inputs.recipe_toml_bytes.len() as u64).to_le_bytes());
    hasher.update(len_buf);
    hasher.update(inputs.recipe_toml_bytes);
    hasher.update(b"\n");

    // (3) per-stage
    for stage in scoped_stages(inputs.recipe, scope) {
        if !stage_survives_only_if(stage, inputs.expr_context)? {
            continue;
        }
        hash_stage(&mut hasher, stage, inputs.recipe_root)?;
    }

    // (4) ah self digest
    hasher.update(b"ah-self-digest:");
    hasher.update(inputs.ah_self_digest.as_bytes());
    hasher.update(b"\n");

    // (5) host arch
    hasher.update(b"arch:");
    hasher.update(inputs.arch.as_bytes());
    hasher.update(b"\n");

    // (6) target backend
    hasher.update(b"backend:");
    hasher.update(inputs.backend.as_bytes());
    hasher.update(b"\n");

    let digest = hasher.finalize();
    Ok(hex(&digest))
}

/// Compute a dependency-first cache key from a coherently captured source
/// state. Selection paths use this rather than independently reading the
/// dependency context and checkout/dirty state from a live worktree.
pub fn compute_coherent_cache_key_for_scope(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
) -> anyhow::Result<CacheKey> {
    compute_cache_key_for_scope(inputs, scope)
}

/// Compute a cache key using a caller-owned immutable Layer-3 source plan.
pub(crate) fn compute_cache_key_for_scope_with_source_plan(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<CacheKey> {
    inputs.recipe.validate().map_err(|e| anyhow::anyhow!("invalid recipe: {e}"))?;
    reject_unfrozen_full_graph_scope(inputs, scope, source_plan)?;
    if scope == CacheStageScope::Layer3 {
        return compute_layer3_semantic_cache_key(inputs, source_plan);
    }
    compute_cache_key_for_scope(inputs, scope)
}

/// A dependency-first plan freezes the Layer-3 boundary only. FullGraph also
/// hashes post-boundary stages whose generic host inputs have no frozen-plan
/// representation, so accepting it would silently mix frozen and live state.
/// Keep this fail-closed until FullGraph gains a complete frozen input model.
fn reject_unfrozen_full_graph_scope(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<()> {
    if scope == CacheStageScope::FullGraph && inputs.recipe.layer3_source.is_some() {
        anyhow::bail!(
            "dependency-first FullGraph cache identity is unsupported: the frozen source plan only covers the Layer-3 boundary"
        );
    }
    if scope == CacheStageScope::Layer3
        && inputs.recipe.layer3_source.is_some()
        && source_plan.is_none()
    {
        anyhow::bail!(
            "dependency-first Layer3 cache identity requires one coherently frozen source plan"
        );
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct Layer3SourceBoundary {
    after_stage_index: usize,
    identity: String,
}

fn compute_layer3_semantic_cache_key(
    inputs: &CacheInputs<'_>,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<CacheKey> {
    let mut hasher = layer3_semantic_prefix(inputs, source_plan)?;
    let source_boundary = layer3_source_boundary(inputs, CacheStageScope::Layer3, source_plan)?;
    for (idx, stage) in inputs.recipe.layer3_stages().iter().enumerate() {
        if let Some(boundary) = &source_boundary {
            if idx == boundary.after_stage_index + 1 {
                hash_semantic_field(
                    &mut hasher,
                    b"checkout-seed-identity",
                    boundary.identity.as_bytes(),
                );
            }
        }
        if !stage_survives_only_if(stage, inputs.expr_context)? {
            continue;
        }
        hash_layer3_stage(
            &mut hasher,
            stage,
            inputs.recipe_root,
            source_boundary
                .as_ref()
                .is_some_and(|boundary| idx <= boundary.after_stage_index),
            source_plan,
        )?;
    }
    Ok(hex(&hasher.finalize()))
}

fn layer3_source_boundary(
    inputs: &CacheInputs<'_>,
    scope: CacheStageScope,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<Option<Layer3SourceBoundary>> {
    if scope != CacheStageScope::Layer3 || inputs.recipe.layer3_source.is_none() {
        return Ok(None);
    }
    let after_stage_index = inputs
        .recipe
        .layer3_source_warmup_index()
        .ok_or_else(|| anyhow::anyhow!("validated [layer3_source] warmup stage is missing"))?;
    let identity = source_plan
        .context("dependency-first Layer-3 cache boundary has no frozen source plan")?
        .checkout_seed()
        .source_identity()
        .to_string();
    Ok(Some(Layer3SourceBoundary {
        after_stage_index,
        identity,
    }))
}

fn layer3_semantic_prefix(
    inputs: &CacheInputs<'_>,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<Sha256> {
    let mut hasher = Sha256::new();
    hasher.update(LAYER3_CACHE_IDENTITY_VERSION);

    // Exhaustive destructuring is intentional. A schema field added later
    // must be classified here as material or transport-only before the crate
    // compiles, preventing silent Layer-3 cache aliasing.
    let Recipe {
        recipe,
        base,
        stages: _,
        layer3: _,
        layer4: _,
        layer3_source,
        output,
        shutdown,
    } = inputs.recipe;
    let crate::schema::RecipeMeta {
        name,
        description: _,
        output_image_pattern: _,
        maintainers: _,
    } = recipe;
    hash_semantic_field(&mut hasher, b"recipe-name", name.as_bytes());

    let crate::schema::BaseRef {
        kind,
        image,
        family,
        flavor,
        bootstrap_carrier_policy,
        ssh_user,
        cpus,
        memory_mb,
        disk_gb,
        min_ah_version,
    } = base;
    hash_semantic_field(
        &mut hasher,
        b"base-kind",
        match kind {
            BaseKind::Vm => b"vm",
            BaseKind::Devcontainer => b"devcontainer",
        },
    );
    hash_semantic_field(&mut hasher, b"base-image-reference", image.as_bytes());
    hash_semantic_field(
        &mut hasher,
        b"base-image-digest",
        inputs.base_image_digest.as_bytes(),
    );
    hash_semantic_field(&mut hasher, b"base-family", family.as_bytes());
    hash_optional_semantic_field(
        &mut hasher,
        b"base-flavor",
        flavor.map(|value| match value {
            BaseFlavor::Nixos => "nixos",
            BaseFlavor::Ubuntu => "ubuntu",
            BaseFlavor::Hybrid => "hybrid",
        }),
    );
    hash_semantic_field(
        &mut hasher,
        b"bootstrap-carrier-policy",
        match bootstrap_carrier_policy {
            crate::schema::BootstrapCarrierPolicy::Required => b"required",
            crate::schema::BootstrapCarrierPolicy::AllowMissingForLocalImageBuild => {
                b"allow-missing-for-local-image-build"
            }
        },
    );
    hash_optional_semantic_field(&mut hasher, b"base-ssh-user", ssh_user.as_deref());
    hash_optional_u64(&mut hasher, b"base-cpus", cpus.map(u64::from));
    hash_optional_u64(&mut hasher, b"base-memory-mb", memory_mb.map(u64::from));
    hash_optional_u64(&mut hasher, b"base-disk-gb", disk_gb.map(u64::from));
    hash_optional_semantic_field(
        &mut hasher,
        b"base-min-ah-version",
        min_ah_version.as_deref(),
    );

    match layer3_source {
        None => hash_semantic_field(&mut hasher, b"layer3-source", b"legacy-eager"),
        Some(source) => {
            let crate::schema::Layer3Source {
                strategy,
                share,
                destination,
                warmup_through,
            } = source;
            hash_semantic_field(
                &mut hasher,
                b"layer3-source-strategy",
                match strategy {
                    Layer3SourceStrategy::DependencyFirst => b"dependency-first",
                },
            );
            hash_semantic_field(&mut hasher, b"layer3-source-share", share.as_bytes());
            hash_semantic_field(
                &mut hasher,
                b"layer3-source-destination",
                destination.as_bytes(),
            );
            hash_semantic_field(
                &mut hasher,
                b"layer3-source-warmup-through",
                warmup_through.as_bytes(),
            );
        }
    }

    // `output.env` is applied to the generated OCI image and therefore changes
    // retained Layer-3 contents. Tags, publication, retention and running-image
    // policy consume an already-built image and remain transport-only.
    let crate::schema::Output {
        tags: _,
        env,
        retention: _,
        publish: _,
        produce_running_variant: _,
    } = output;
    hash_stage_env(&mut hasher, b"retained-output-env", env);
    // Graceful shutdown timing consumes an already-built image. A VM finalize
    // script, however, runs before image capture and is retained in Layer 3,
    // so both its frozen bytes and execution user are material identity.
    let crate::schema::Shutdown {
        graceful_timeout_secs: _,
        finalize_script,
        finalize_user,
    } = shutdown;
    if matches!(kind, BaseKind::Vm) {
        if let (Some(plan), Some(script)) = (source_plan, finalize_script.as_deref()) {
            hash_optional_script_bytes(
                &mut hasher,
                b"vm-finalize-script",
                script,
                plan.frozen_script_bytes(script)?,
            );
        } else {
            hash_optional_script(
                &mut hasher,
                b"vm-finalize-script",
                finalize_script.as_deref(),
                inputs.recipe_root,
            );
        }
        hash_optional_semantic_field(&mut hasher, b"vm-finalize-user", finalize_user.as_deref());
    }

    hash_semantic_field(
        &mut hasher,
        b"ah-self-digest",
        inputs.ah_self_digest.as_bytes(),
    );
    hash_semantic_field(&mut hasher, b"architecture", inputs.arch.as_bytes());
    hash_semantic_field(&mut hasher, b"backend", inputs.backend.as_bytes());
    Ok(hasher)
}

fn hash_layer3_stage(
    hasher: &mut Sha256,
    stage: &Stage,
    recipe_root: &Path,
    tracked_dependency_stage: bool,
    source_plan: Option<&Layer3SourcePlan>,
) -> anyhow::Result<()> {
    let Stage {
        name,
        script,
        idempotence,
        user,
        only_if,
        timeout_secs,
        cache_key_inputs,
        env,
        secrets,
        host_files,
        shares,
    } = stage;
    hash_semantic_field(hasher, b"stage-name", name.as_bytes());
    hash_semantic_field(hasher, b"stage-script-anchor", script.as_bytes());
    hash_optional_semantic_field(hasher, b"stage-user", user.as_deref());
    hash_optional_semantic_field(hasher, b"stage-only-if", only_if.as_deref());
    hash_semantic_field(hasher, b"stage-timeout-secs", &timeout_secs.to_le_bytes());
    hash_stage_env(hasher, b"stage-env", env);

    let crate::schema::StageIdempotence {
        check,
        repair,
        verify,
    } = idempotence;
    for (phase, action) in [
        (b"check".as_slice(), check),
        (b"repair", repair),
        (b"verify", verify),
    ] {
        let script = action.as_ref().map(|action| {
            let crate::schema::StageAction { script } = action;
            script.as_str()
        });
        if let (Some(plan), Some(script)) = (source_plan, script) {
            let bytes = if tracked_dependency_stage {
                plan.script_bytes(script)?
            } else {
                plan.frozen_script_bytes(script)?
            };
            hash_optional_script_bytes(hasher, phase, script, bytes);
        } else {
            hash_optional_script(hasher, phase, script, recipe_root);
        }
    }
    if idempotence.is_empty() {
        if let Some(plan) = source_plan {
            let bytes = if tracked_dependency_stage {
                plan.script_bytes(script)?
            } else {
                plan.frozen_script_bytes(script)?
            };
            hash_optional_script_bytes(hasher, b"legacy-stage-script", script, bytes);
        } else {
            hash_optional_script(hasher, b"legacy-stage-script", Some(script), recipe_root);
        }
    }

    let entries = if let Some(plan) = source_plan {
        plan.dependency_inputs_for_stage(name)?
            .iter()
            .map(|input| {
                (
                    input.relative_path.to_string_lossy().to_string(),
                    format!("{}:{}", input.git_mode, input.digest),
                )
            })
            .collect()
    } else if tracked_dependency_stage {
        tracked_dependency_inputs_for_globs(cache_key_inputs, recipe_root)?
            .into_iter()
            .map(|input| {
                (
                    input.relative_path.to_string_lossy().to_string(),
                    format!("{}:{}", input.git_mode, input.digest),
                )
            })
            .collect()
    } else {
        expand_cache_key_inputs(cache_key_inputs, recipe_root)?
    };
    for (path, digest) in entries {
        hash_semantic_field(hasher, b"cache-input-path", path.as_bytes());
        hash_semantic_field(hasher, b"cache-input-digest", digest.as_bytes());
    }

    for secret in secrets {
        let crate::schema::StageSecret {
            host_env,
            host_file,
            expose_as,
            optional,
        } = secret;
        hash_optional_semantic_field(hasher, b"secret-host-env", host_env.as_deref());
        hash_optional_semantic_field(hasher, b"secret-host-file", host_file.as_deref());
        hash_semantic_field(hasher, b"secret-expose-as", expose_as.as_bytes());
        hash_semantic_field(hasher, b"secret-optional", &[*optional as u8]);
    }

    for host_file in host_files {
        let crate::schema::StageHostFile {
            source,
            dest,
            mode,
            strip,
            cache_key,
            optional,
        } = host_file;
        hash_semantic_field(hasher, b"host-file-source", source.as_bytes());
        hash_semantic_field(hasher, b"host-file-dest", dest.as_bytes());
        hash_semantic_field(hasher, b"host-file-mode", mode.as_bytes());
        hash_semantic_field(hasher, b"host-file-strip", &[*strip as u8]);
        hash_semantic_field(hasher, b"host-file-optional", &[*optional as u8]);
        let identity = host_file_cache_identity(source, *cache_key, *optional, recipe_root, name)?;
        hash_semantic_field(
            hasher,
            b"host-file-cache-mode",
            match cache_key {
                HostFileCacheKeyMode::Content => b"content",
                HostFileCacheKeyMode::Metadata => b"metadata",
            },
        );
        hash_semantic_field(hasher, b"host-file-content", identity.as_bytes());
    }

    for share in shares {
        let crate::schema::StageShare { host, tag, mode } = share;
        hash_semantic_field(hasher, b"share-host", host.as_bytes());
        hash_semantic_field(hasher, b"share-tag", tag.as_bytes());
        hash_semantic_field(hasher, b"share-mode", mode.as_bytes());
    }
    Ok(())
}

fn hash_stage_env(hasher: &mut Sha256, label: &[u8], env: &crate::schema::StageEnv) {
    hash_semantic_field(hasher, label, b"begin");
    for (key, value) in &env.0 {
        hash_semantic_field(hasher, b"env-key", key.as_bytes());
        hash_semantic_field(hasher, b"env-value", value.as_bytes());
    }
}

fn hash_optional_script(
    hasher: &mut Sha256,
    label: &[u8],
    script: Option<&str>,
    recipe_root: &Path,
) {
    match script {
        None => hash_semantic_field(hasher, label, b"<none>"),
        Some(script) => {
            hash_semantic_field(hasher, label, script.as_bytes());
            let bytes =
                fs::read(recipe_root.join(script)).unwrap_or_else(|_| b"<missing>".to_vec());
            hash_semantic_field(hasher, b"script-bytes", &bytes);
        }
    }
}

fn hash_optional_script_bytes(hasher: &mut Sha256, label: &[u8], script: &str, bytes: Vec<u8>) {
    hash_semantic_field(hasher, label, script.as_bytes());
    hash_semantic_field(hasher, b"script-bytes", &bytes);
}

fn hash_optional_semantic_field(hasher: &mut Sha256, label: &[u8], value: Option<&str>) {
    hash_semantic_field(hasher, label, value.unwrap_or("<none>").as_bytes());
}

fn hash_optional_u64(hasher: &mut Sha256, label: &[u8], value: Option<u64>) {
    match value {
        Some(value) => hash_semantic_field(hasher, label, &value.to_le_bytes()),
        None => hash_semantic_field(hasher, label, b"<none>"),
    }
}

fn hash_semantic_field(hasher: &mut Sha256, label: &[u8], value: &[u8]) {
    hasher.update((label.len() as u64).to_le_bytes());
    hasher.update(label);
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

/// Compute a provider-neutral Layer-3 project-input fingerprint.
///
/// This key intentionally excludes base image identity, backend identity,
/// output tags, and substrate wrapper script names. It captures the project
/// dependency inputs and stage environment contract that determine whether two
/// Layer-3 builders are semantically warming the same project surface.
pub fn compute_layer3_project_input_key(inputs: &CacheInputs<'_>) -> anyhow::Result<CacheKey> {
    inputs.recipe.validate().map_err(|e| anyhow::anyhow!("invalid recipe: {e}"))?;

    let mut hasher = Sha256::new();
    hasher.update(b"ah-layer3-project-inputs/v1\n");
    for stage in inputs.recipe.layer3_stages() {
        if !stage_survives_only_if(stage, inputs.expr_context)? {
            continue;
        }

        hasher.update(b"stage-env:\n");
        for (key, value) in &stage.env.0 {
            hasher.update(key.as_bytes());
            hasher.update(b"=");
            hasher.update(value.as_bytes());
            hasher.update(b"\n");
        }

        hasher.update(b"idempotence:\n");
        hash_layer3_contract_action(
            &mut hasher,
            "check",
            stage.idempotence.check.as_ref().map(|action| action.script.as_str()),
            inputs.recipe_root,
        );
        hash_layer3_contract_action(
            &mut hasher,
            "repair",
            stage.idempotence.repair.as_ref().map(|action| action.script.as_str()),
            inputs.recipe_root,
        );
        hash_layer3_contract_action(
            &mut hasher,
            "verify",
            stage.idempotence.verify.as_ref().map(|action| action.script.as_str()),
            inputs.recipe_root,
        );

        hasher.update(b"cache_key_inputs:\n");
        for (rel_path, blob) in
            expand_cache_key_inputs(&stage.cache_key_inputs, inputs.recipe_root)?
        {
            hasher.update(rel_path.as_bytes());
            hasher.update(b"=");
            hasher.update(blob.as_bytes());
            hasher.update(b"\n");
        }

        hasher.update(b"host_files:\n");
        for host_file in &stage.host_files {
            hasher.update(host_file.dest.as_bytes());
            hasher.update(b"|");
            hasher.update(host_file.mode.as_bytes());
            hasher.update(b"|");
            hasher.update(if host_file.strip {
                b"strip".as_slice()
            } else {
                b"no-strip".as_slice()
            });
            hasher.update(b"|");
            hasher.update(match host_file.cache_key {
                HostFileCacheKeyMode::Content => b"content".as_slice(),
                HostFileCacheKeyMode::Metadata => b"metadata".as_slice(),
            });
            hasher.update(b"\n");
        }
    }

    Ok(hex(&hasher.finalize()))
}

fn hash_layer3_contract_action(
    hasher: &mut Sha256,
    phase: &str,
    script: Option<&str>,
    recipe_root: &Path,
) {
    hasher.update(phase.as_bytes());
    hasher.update(b"=");
    let Some(script) = script else {
        hasher.update(b"<missing-action>\n");
        return;
    };
    match fs::read(recipe_root.join(script)) {
        Ok(bytes) => {
            let blob = sha256_hex(&bytes);
            hasher.update(blob.as_bytes());
            hasher.update(b"\n");
        }
        Err(_) => {
            hasher.update(b"<missing-script>\n");
        }
    }
}

fn scoped_stages(recipe: &Recipe, scope: CacheStageScope) -> Vec<&Stage> {
    match scope {
        CacheStageScope::Layer3 => recipe.layer3_stages().iter().collect(),
        CacheStageScope::FullGraph => recipe.execution_stages(),
    }
}

fn stage_survives_only_if(stage: &Stage, ctx: &Context) -> anyhow::Result<bool> {
    match stage.only_if.as_deref() {
        None => Ok(true),
        Some(src) => {
            let expr = Expr::parse(src)
                .map_err(|e| anyhow::anyhow!("stage '{}': only_if parse error: {e}", stage.name))?;
            expr.evaluate(ctx)
                .map_err(|e| anyhow::anyhow!("stage '{}': only_if eval error: {e}", stage.name))
        }
    }
}

fn hash_stage(hasher: &mut Sha256, stage: &Stage, recipe_root: &Path) -> anyhow::Result<()> {
    hasher.update(b"stage:");
    hasher.update(stage.name.as_bytes());
    hasher.update(b"\n");

    // resolved user — apply spec default (we use the literal `user` field
    // when set; the platform-aware default is applied by the driver before
    // calling us, so absent `user` means "driver default").
    hasher.update(b"user:");
    hasher.update(stage.user.as_deref().unwrap_or("").as_bytes());
    hasher.update(b"\n");

    // stage script bytes. Legacy stages hash only `stage.script`. Stages with
    // an explicit idempotence contract hash each action script in execution
    // order, so check/repair/verify edits invalidate the right layer.
    hasher.update(b"scripts:\n");
    for script in stage.idempotence_script_paths() {
        hasher.update(script.as_bytes());
        hasher.update(b"=");
        let script_path = recipe_root.join(script);
        match fs::read(&script_path) {
            Ok(bytes) => {
                let blob = sha256_hex(&bytes);
                hasher.update(blob.as_bytes());
                hasher.update(b"\n");
            }
            Err(_) => {
                // Missing scripts are hashed as a sentinel rather than failing —
                // unit tests construct recipes whose scripts don't exist on disk,
                // and the driver itself surfaces a clearer error before getting
                // this far.
                hasher.update(b"<missing>\n");
            }
        }
    }

    // cache_key_inputs: sorted (path, blob-sha) tuples for the union of globs
    let entries = expand_cache_key_inputs(&stage.cache_key_inputs, recipe_root)?;
    hasher.update(b"cache_key_inputs:\n");
    for (rel_path, blob) in &entries {
        hasher.update(rel_path.as_bytes());
        hasher.update(b"=");
        hasher.update(blob.as_bytes());
        hasher.update(b"\n");
    }

    // host_files
    hasher.update(b"host_files:\n");
    for hf in &stage.host_files {
        // We hash (dest, mode, strip, cache-key mode, blob marker). Per the
        // spec, secret VALUES are not hashed; ordinary host-file BLOBS are.
        // Generated carrier files may opt into metadata-only hashing when
        // their semantic identity is already represented elsewhere.
        let blob = host_file_cache_identity(
            &hf.source,
            hf.cache_key,
            hf.optional,
            recipe_root,
            &stage.name,
        )?;
        hasher.update(hf.dest.as_bytes());
        hasher.update(b"|");
        hasher.update(hf.mode.as_bytes());
        hasher.update(b"|");
        hasher.update(if hf.strip {
            b"strip".as_slice()
        } else {
            b"no-strip".as_slice()
        });
        hasher.update(b"|");
        hasher.update(match hf.cache_key {
            HostFileCacheKeyMode::Content => b"content".as_slice(),
            HostFileCacheKeyMode::Metadata => b"metadata".as_slice(),
        });
        hasher.update(b"|");
        hasher.update(blob.as_bytes());
        hasher.update(b"\n");
    }

    Ok(())
}

fn host_file_cache_identity(
    source: &str,
    cache_key: HostFileCacheKeyMode,
    optional: bool,
    recipe_root: &Path,
    stage_name: &str,
) -> anyhow::Result<String> {
    let Some(path) =
        resolve_host_file_source(source, recipe_root, optional).with_context(|| {
            format!("stage '{stage_name}': resolve host_file source '{source}' for cache identity")
        })?
    else {
        return Ok("<optional-absent>".to_string());
    };
    match cache_key {
        HostFileCacheKeyMode::Content => fs::read(&path)
            .with_context(|| {
                format!(
                    "stage '{stage_name}': read host_file source '{}' for cache identity",
                    path.display()
                )
            })
            .map(|bytes| sha256_hex(&bytes)),
        HostFileCacheKeyMode::Metadata => Ok("<metadata-only-present>".to_string()),
    }
}

/// Expand a glob list against the recipe root, returning a sorted,
/// deduplicated `(relative-path, blob-sha256)` list.
fn expand_cache_key_inputs(
    globs: &[String],
    recipe_root: &Path,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for pattern in globs {
        let full_pattern = recipe_root.join(pattern);
        let pattern_str = full_pattern.to_string_lossy().to_string();
        let entries = match glob::glob(&pattern_str) {
            Ok(it) => it,
            Err(e) => {
                return Err(anyhow::anyhow!("invalid glob pattern '{pattern}': {e}"));
            }
        };
        for entry in entries {
            let path = match entry {
                Ok(p) => p,
                Err(_) => continue,
            };
            if !path.is_file() {
                continue;
            }
            let rel = path.strip_prefix(recipe_root).unwrap_or(&path).to_string_lossy().to_string();
            let bytes = match fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let blob = sha256_hex(&bytes);
            map.insert(rel, blob);
        }
    }
    Ok(map.into_iter().collect())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex(&digest)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ---------------------------------------------------------------------------
// Local cache index
// ---------------------------------------------------------------------------

/// Local cache index mapping cache key sha256 → image name.
///
/// Persisted under `${XDG_CACHE_HOME:-~/.cache}/agent-harbor/vm-images/index.json`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ImageCacheIndex {
    /// Cache key (hex sha256) → local image name produced for that key.
    pub entries: BTreeMap<String, String>,
}

/// Local image cache.
pub struct ImageCache {
    root: PathBuf,
}

/// Exclusive lock for one image-cache key.
///
/// The lock is both in-process and filesystem-backed. The in-process
/// side makes unit tests and multi-threaded callers deterministic; the
/// filesystem lock coordinates separate `ah` processes in normal use.
pub struct ImageCacheKeyLock {
    _inner: ImageCacheFileLock,
}

struct ImageCacheFileLock {
    file: Option<File>,
    _in_process: Option<InProcessCacheLock>,
}

impl Drop for ImageCacheFileLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
        let _ = self._in_process.take();
    }
}

struct InProcessCacheLock {
    lock_id: PathBuf,
}

struct InProcessCacheLockRegistry {
    held: Mutex<BTreeSet<PathBuf>>,
    available: Condvar,
}

static IN_PROCESS_CACHE_LOCKS: OnceLock<InProcessCacheLockRegistry> = OnceLock::new();

fn in_process_cache_lock_registry() -> &'static InProcessCacheLockRegistry {
    IN_PROCESS_CACHE_LOCKS.get_or_init(|| InProcessCacheLockRegistry {
        held: Mutex::new(BTreeSet::new()),
        available: Condvar::new(),
    })
}

fn acquire_in_process_cache_lock(lock_id: PathBuf) -> anyhow::Result<InProcessCacheLock> {
    let registry = in_process_cache_lock_registry();
    let mut held = registry.held.lock().map_err(|e| anyhow::anyhow!("cache lock poisoned: {e}"))?;
    loop {
        if held.insert(lock_id.clone()) {
            return Ok(InProcessCacheLock { lock_id });
        }
        held = registry
            .available
            .wait(held)
            .map_err(|e| anyhow::anyhow!("cache lock poisoned while waiting: {e}"))?;
    }
}

impl Drop for InProcessCacheLock {
    fn drop(&mut self) {
        let registry = in_process_cache_lock_registry();
        let mut held = registry.held.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        held.remove(&self.lock_id);
        registry.available.notify_all();
    }
}

impl ImageCache {
    /// Open (or initialize) the on-disk cache under the AH cache root.
    pub fn open_default() -> anyhow::Result<Self> {
        let root = default_cache_dir()?;
        fs::create_dir_all(&root).map_err(|e| anyhow::anyhow!("create cache dir {root:?}: {e}"))?;
        Ok(Self { root })
    }

    /// Open the cache at a specific directory (useful for tests).
    pub fn open_at(root: PathBuf) -> anyhow::Result<Self> {
        fs::create_dir_all(&root).map_err(|e| anyhow::anyhow!("create cache dir {root:?}: {e}"))?;
        Ok(Self { root })
    }

    /// Returns the root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to the JSON index file.
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn index_lock_path(&self) -> PathBuf {
        self.root.join("index.lock")
    }

    fn key_lock_path(&self, key: &str) -> PathBuf {
        self.root
            .join("locks")
            .join(format!("{}.lock", sanitize_cache_key_fragment(key)))
    }

    fn acquire_file_lock(
        &self,
        path: PathBuf,
        description: &str,
    ) -> anyhow::Result<ImageCacheFileLock> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| anyhow::anyhow!("create cache lock dir {parent:?}: {e}"))?;
        }
        let in_process = acquire_in_process_cache_lock(path.clone())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| anyhow::anyhow!("open {description} cache lock {path:?}: {e}"))?;
        file.lock_exclusive()
            .map_err(|e| anyhow::anyhow!("lock {description} cache lock {path:?}: {e}"))?;
        Ok(ImageCacheFileLock {
            file: Some(file),
            _in_process: Some(in_process),
        })
    }

    fn lock_index(&self) -> anyhow::Result<ImageCacheFileLock> {
        self.acquire_file_lock(self.index_lock_path(), "image index")
    }

    /// Acquire the build lock for a cache key.
    ///
    /// Callers hold this across the cache-miss build and final `put`.
    /// A waiter for the same key re-checks the index after acquiring
    /// the lock and should normally observe the image built by the
    /// first process.
    pub fn lock_key(&self, key: &str) -> anyhow::Result<ImageCacheKeyLock> {
        Ok(ImageCacheKeyLock {
            _inner: self.acquire_file_lock(self.key_lock_path(key), "image key")?,
        })
    }

    /// Load the index (returns an empty index if no file exists yet).
    pub fn load_index(&self) -> anyhow::Result<ImageCacheIndex> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(ImageCacheIndex::default());
        }
        let bytes = fs::read(&path).map_err(|e| anyhow::anyhow!("read {path:?}: {e}"))?;
        let idx: ImageCacheIndex =
            serde_json::from_slice(&bytes).map_err(|e| anyhow::anyhow!("parse {path:?}: {e}"))?;
        Ok(idx)
    }

    /// Save the index.
    pub fn save_index(&self, index: &ImageCacheIndex) -> anyhow::Result<()> {
        let path = self.index_path();
        let bytes = serde_json::to_vec_pretty(index)?;
        let tmp = path.with_extension(format!(
            "json.tmp-{}-{}",
            std::process::id(),
            timestamp_nanos()
        ));
        fs::write(&tmp, bytes).map_err(|e| anyhow::anyhow!("write {tmp:?}: {e}"))?;
        fs::rename(&tmp, &path).map_err(|e| anyhow::anyhow!("rename {tmp:?} to {path:?}: {e}"))?;
        Ok(())
    }

    /// Look up an image by its cache key.
    pub fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let _lock = self.lock_index()?;
        let idx = self.load_index()?;
        Ok(idx.entries.get(key).cloned())
    }

    /// Record an image's cache key (overwriting any prior entry).
    pub fn put(&self, key: &str, image_name: &str) -> anyhow::Result<()> {
        let _lock = self.lock_index()?;
        let mut idx = self.load_index()?;
        idx.entries.insert(key.to_string(), image_name.to_string());
        self.save_index(&idx)
    }
}

fn sanitize_cache_key_fragment(key: &str) -> String {
    let sanitized: String = key
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "empty".to_string()
    } else {
        sanitized
    }
}

fn timestamp_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn default_cache_dir() -> anyhow::Result<PathBuf> {
    // This crate's unit tests build through `RecipeDriver::new`, which opens
    // the default cache and records every finalized image in its
    // `index.json`. Resolved from the environment, that is the developer's
    // real cache whenever the tests run outside the suite runner (and, on a
    // host with a user-wide `XDG_CACHE_HOME`, inside it too). A test that
    // needs a particular cache passes one to `RecipeDriver::with_cache`.
    #[cfg(test)]
    {
        Ok(test_default_cache_dir())
    }
    #[cfg(not(test))]
    {
        resolve_default_cache_dir()
    }
}

/// The default cache of this crate's unit-test process: one directory per
/// process under the temporary directory, shared by its tests as the real
/// default would be.
#[cfg(test)]
fn test_default_cache_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        std::env::temp_dir()
            .join(format!("ah-vm-recipe-test-cache-{}", std::process::id()))
            .join("agent-harbor")
            .join("vm-images")
    })
    .clone()
}

#[cfg(not(test))]
fn resolve_default_cache_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME") {
        let mut p = PathBuf::from(dir);
        p.push("agent-harbor");
        p.push("vm-images");
        return Ok(p);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let mut p = PathBuf::from(home);
        p.push(".cache");
        p.push("agent-harbor");
        p.push("vm-images");
        return Ok(p);
    }
    Err(anyhow::anyhow!(
        "cannot determine cache directory: neither XDG_CACHE_HOME nor HOME is set"
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use std::any::Any;
    use std::fs::File;
    use std::io::Write;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write(p: &Path, content: &str) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(p).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    fn ctx() -> Context {
        Context {
            platform: "macos".into(),
            family: "macos-tahoe".into(),
            arch: "aarch64".into(),
            backend: "tart".into(),
        }
    }

    const RECIPE_TOML: &str = r#"
[recipe]
name = "demo"
description = "d"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "s1"
script = "s1.sh"
cache_key_inputs = ["src/**/*.txt"]

[[stage]]
name = "s2"
script = "s2.sh"

[output]
tags = ["latest"]
"#;

    fn write_fixture(root: &Path) {
        write(&root.join("s1.sh"), "#!/bin/sh\necho s1\n");
        write(&root.join("s2.sh"), "#!/bin/sh\necho s2\n");
        write(&root.join("src/a.txt"), "alpha\n");
        write(&root.join("src/b.txt"), "beta\n");
    }

    #[test]
    fn test_layer3_vm_and_devcontainer_share_cache_key_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let log_path = root.join("test_layer3_vm_and_devcontainer_share_cache_key_inputs.log");
        write(&root.join("flake.nix"), "{ }\n");
        write(&root.join("flake.lock"), "{}\n");
        write(&root.join("package.json"), "{}\n");
        write(&root.join("yarn.lock"), "# yarn\n");
        write(
            &root.join("scripts/project-common.sh"),
            "#!/bin/sh\necho common\n",
        );
        write(&root.join("scripts/layer3-check.sh"), "#!/bin/sh\nexit 1\n");
        write(
            &root.join("scripts/layer3-repair.sh"),
            "#!/bin/sh\necho repair\n",
        );
        write(
            &root.join("scripts/layer3-verify.sh"),
            "#!/bin/sh\nexit 0\n",
        );
        write(&root.join("scripts/dc-check.sh"), "#!/bin/sh\nexit 1\n");
        write(
            &root.join("scripts/dc-repair.sh"),
            "#!/bin/sh\necho repair\n",
        );
        write(&root.join("scripts/dc-verify.sh"), "#!/bin/sh\nexit 0\n");

        let vm_toml = r#"
[recipe]
name = "demo"
description = "vm"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "vm-bootstrap"
script = "scripts/vm-wrapper.sh"
cache_key_inputs = ["flake.nix", "flake.lock", "package.json", "yarn.lock", "scripts/project-common.sh"]

[layer3.stage.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "always"
AH_STARTING_POINT_BUILD_COMMAND = "scripts/run-test-suite.sh cargo check --locked"
AH_STARTING_POINT_VERIFY_COMMAND = "scripts/run-test-suite.sh cargo check --quiet --locked"

[layer3.stage.idempotence.check]
script = "scripts/layer3-check.sh"

[layer3.stage.idempotence.repair]
script = "scripts/layer3-repair.sh"

[layer3.stage.idempotence.verify]
script = "scripts/layer3-verify.sh"

[output]
tags = ["latest"]
"#;
        let dc_toml = r#"
[recipe]
name = "demo"
description = "devcontainer"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-nixos:latest"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "devcontainer-bootstrap"
script = "scripts/devcontainer-wrapper.sh"
cache_key_inputs = ["flake.lock", "flake.nix", "yarn.lock", "package.json", "scripts/project-common.sh"]

[layer3.stage.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "always"
AH_STARTING_POINT_BUILD_COMMAND = "scripts/run-test-suite.sh cargo check --locked"
AH_STARTING_POINT_VERIFY_COMMAND = "scripts/run-test-suite.sh cargo check --quiet --locked"

[layer3.stage.idempotence.check]
script = "scripts/dc-check.sh"

[layer3.stage.idempotence.repair]
script = "scripts/dc-repair.sh"

[layer3.stage.idempotence.verify]
script = "scripts/dc-verify.sh"

[output]
tags = ["latest"]
"#;
        let vm_recipe = Recipe::from_str(vm_toml).expect("vm recipe parses");
        let dc_recipe = Recipe::from_str(dc_toml).expect("devcontainer recipe parses");
        let ctx = Context {
            platform: "linux".into(),
            family: "linux-nixos-24.11".into(),
            arch: "x86_64".into(),
            backend: "qemu".into(),
        };
        let vm_inputs = CacheInputs {
            recipe: &vm_recipe,
            recipe_toml_bytes: vm_toml.as_bytes(),
            base_image_digest: "sha256:vm-base",
            recipe_root: root,
            ah_self_digest: "sha256:ah",
            arch: "x86_64",
            backend: "qemu",
            expr_context: &ctx,
        };
        let dc_inputs = CacheInputs {
            recipe: &dc_recipe,
            recipe_toml_bytes: dc_toml.as_bytes(),
            base_image_digest: "sha256:dc-base",
            recipe_root: root,
            ah_self_digest: "sha256:ah",
            arch: "x86_64",
            backend: "docker",
            expr_context: &ctx,
        };

        let vm_project_key =
            compute_layer3_project_input_key(&vm_inputs).expect("vm project input key");
        let dc_project_key =
            compute_layer3_project_input_key(&dc_inputs).expect("devcontainer project input key");
        write(
            &log_path,
            &format!("vm={vm_project_key}\ndevcontainer={dc_project_key}\n"),
        );

        assert_eq!(
            vm_project_key,
            dc_project_key,
            "equivalent Layer-3 VM and devcontainer recipes must share project input keys; log={}",
            log_path.display()
        );

        write(&root.join("scripts/dc-verify.sh"), "#!/bin/sh\nexit 42\n");
        let divergent_dc_project_key = compute_layer3_project_input_key(&dc_inputs)
            .expect("devcontainer divergent project input key");
        assert_ne!(
            vm_project_key, divergent_dc_project_key,
            "changing the Layer-3 verification contract must change the project input key"
        );
    }

    #[test]
    fn cache_key_is_deterministic() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);

        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();
        let ctx = ctx();

        let inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };

        let k1 = compute_cache_key(&inputs).unwrap();
        let k2 = compute_cache_key(&inputs).unwrap();
        assert_eq!(k1, k2, "same inputs must produce same key");
        assert_eq!(k1.len(), 64, "key is a hex sha256");
    }

    #[test]
    fn layer3_cache_identity_distinguishes_bootstrap_carrier_policy() {
        let tmp = tempfile::tempdir().expect("create unique cache-policy test directory");
        let root = tmp.path();
        let log_path = root.join("layer3-bootstrap-carrier-policy-cache.log");
        write_fixture(root);

        let strict_recipe = Recipe::from_str(RECIPE_TOML).expect("parse strict recipe");
        let permissive_toml = RECIPE_TOML.replace(
            "family = \"macos-tahoe\"",
            "family = \"macos-tahoe\"\nbootstrap_carrier_policy = \"allow-missing-for-local-image-build\"",
        );
        let permissive_recipe =
            Recipe::from_str(&permissive_toml).expect("parse local image-build recipe");
        let context = ctx();
        let inputs = |recipe| CacheInputs {
            recipe,
            // Keep these bytes identical to prove the parsed semantic field,
            // rather than the verbatim TOML input, separates Layer 3.
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &context,
        };
        let strict_key =
            compute_cache_key_for_scope(&inputs(&strict_recipe), CacheStageScope::Layer3)
                .expect("strict Layer-3 key");
        let permissive_key =
            compute_cache_key_for_scope(&inputs(&permissive_recipe), CacheStageScope::Layer3)
                .expect("local image-build Layer-3 key");
        write(
            &log_path,
            &format!("strict={strict_key}\nlocal-image-build={permissive_key}\n"),
        );

        assert_ne!(
            strict_key,
            permissive_key,
            "strict and carrierless local image builds must never alias one Layer-3 artifact; log={}",
            log_path.display()
        );
    }

    #[test]
    fn cache_key_changes_when_recipe_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();
        let ctx = ctx();

        let mut inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };

        let k1 = compute_cache_key(&inputs).unwrap();

        let mutated_toml = RECIPE_TOML.replace(r#"name = "demo""#, r#"name = "demo-x""#);
        let mutated_recipe = Recipe::from_str(&mutated_toml).unwrap();
        inputs.recipe = &mutated_recipe;
        inputs.recipe_toml_bytes = mutated_toml.as_bytes();
        let k2 = compute_cache_key(&inputs).unwrap();
        assert_ne!(k1, k2, "mutating the recipe TOML must perturb the key");
    }

    #[test]
    fn cache_key_changes_when_base_digest_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();
        let ctx = ctx();

        let inputs1 = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };
        let inputs2 = CacheInputs {
            base_image_digest: "sha256:base-zzzz",
            ..inputs1.clone()
        };
        assert_ne!(
            compute_cache_key(&inputs1).unwrap(),
            compute_cache_key(&inputs2).unwrap(),
        );
    }

    #[test]
    fn cache_key_changes_when_script_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();
        let ctx = ctx();
        let inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };
        let k1 = compute_cache_key(&inputs).unwrap();
        // Mutate a stage script.
        write(&root.join("s1.sh"), "#!/bin/sh\necho changed\n");
        let k2 = compute_cache_key(&inputs).unwrap();
        assert_ne!(k1, k2);
    }

    #[test]
    fn cache_key_changes_when_self_digest_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();
        let ctx = ctx();

        let inputs1 = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-aaaaaa",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };
        let inputs2 = CacheInputs {
            ah_self_digest: "sha256:ah-bbbbbb",
            ..inputs1.clone()
        };
        assert_ne!(
            compute_cache_key(&inputs1).unwrap(),
            compute_cache_key(&inputs2).unwrap(),
        );
    }

    #[test]
    fn cache_key_changes_when_cache_input_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();
        let ctx = ctx();

        let inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };
        let k1 = compute_cache_key(&inputs).unwrap();
        write(&root.join("src/a.txt"), "alpha-mutated\n");
        let k2 = compute_cache_key(&inputs).unwrap();
        assert_ne!(k1, k2);
    }

    #[test]
    fn cache_key_changes_when_relative_host_file_source_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("s1.sh"), "#!/bin/sh\necho s1\n");
        write(
            &root.join("cache-test-host-files").join("unique-helper.sh"),
            "#!/bin/sh\necho before\n",
        );
        let recipe_toml = r#"
[recipe]
name = "demo"
description = "d"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "s1"
script = "s1.sh"

[[stage.host_file]]
source = "cache-test-host-files/unique-helper.sh"
dest = "/tmp/unique-helper.sh"
mode = "0755"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(recipe_toml).unwrap();
        let ctx = ctx();

        let inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: recipe_toml.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };
        let k1 = compute_cache_key(&inputs).unwrap();
        write(
            &root.join("cache-test-host-files").join("unique-helper.sh"),
            "#!/bin/sh\necho after\n",
        );
        let k2 = compute_cache_key(&inputs).unwrap();
        assert_ne!(
            k1, k2,
            "relative host_file sources must be resolved against recipe_root"
        );
    }

    #[test]
    fn metadata_only_host_file_cache_key_ignores_carrier_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("s1.sh"), "#!/bin/sh\necho s1\n");
        write(
            &root.join("generated-carriers").join("commit.bundle"),
            "bundle bytes with nondeterministic header v1\n",
        );
        let recipe_toml = r#"
[recipe]
name = "demo"
description = "d"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "s1"
script = "s1.sh"

[[stage.host_file]]
source = "generated-carriers/commit.bundle"
dest = "/tmp/commit.bundle"
mode = "0644"
cache_key = "metadata"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(recipe_toml).unwrap();
        let ctx = ctx();

        let inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: recipe_toml.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx,
        };
        let k1 = compute_cache_key(&inputs).unwrap();
        write(
            &root.join("generated-carriers").join("commit.bundle"),
            "bundle bytes with nondeterministic header v2\n",
        );
        let k2 = compute_cache_key(&inputs).unwrap();
        assert_eq!(
            k1, k2,
            "metadata-only host files are generated carriers whose commit identity is already hashed elsewhere"
        );
    }

    const RECIPE_TOML_WITH_ONLY_IF: &str = r#"
[recipe]
name = "demo2"
description = "d"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "linux-only"
script = "linux.sh"
only_if = "platform == \"linux\""
cache_key_inputs = ["linux-only.txt"]

[[stage]]
name = "always"
script = "always.sh"

[output]
tags = ["latest"]
"#;

    #[test]
    fn only_if_skipped_stage_contributes_nothing_to_cache_key() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("linux.sh"), "linux\n");
        write(&root.join("always.sh"), "always\n");
        write(&root.join("linux-only.txt"), "linux input\n");

        let recipe = Recipe::from_str(RECIPE_TOML_WITH_ONLY_IF).unwrap();

        let macos_ctx = Context {
            platform: "macos".into(),
            family: "macos-tahoe".into(),
            arch: "aarch64".into(),
            backend: "tart".into(),
        };
        let linux_ctx = Context {
            platform: "linux".into(),
            family: "linux-ubuntu-24.04".into(),
            arch: "x86_64".into(),
            backend: "qemu".into(),
        };

        let mac_inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML_WITH_ONLY_IF.as_bytes(),
            base_image_digest: "sha256:base-aaaa",
            recipe_root: root,
            ah_self_digest: "sha256:ah-binary-bbbb",
            arch: "aarch64",
            backend: "tart",
            expr_context: &macos_ctx,
        };
        let linux_inputs = CacheInputs {
            arch: "x86_64",
            backend: "qemu",
            expr_context: &linux_ctx,
            ..mac_inputs.clone()
        };

        let mac_key = compute_cache_key(&mac_inputs).unwrap();
        let linux_key = compute_cache_key(&linux_inputs).unwrap();
        assert_ne!(mac_key, linux_key);

        // On macOS, mutating the linux-only stage's input must NOT change
        // the key, because the stage is gated out.
        let mac_before = compute_cache_key(&mac_inputs).unwrap();
        write(&root.join("linux-only.txt"), "linux input mutated\n");
        let mac_after = compute_cache_key(&mac_inputs).unwrap();
        assert_eq!(
            mac_before, mac_after,
            "gated-out stage's cache_key_inputs must not contribute to the key"
        );

        // On Linux, the same mutation DOES change the key.
        let linux_after = compute_cache_key(&linux_inputs).unwrap();
        assert_ne!(linux_key, linux_after);
    }

    #[test]
    fn image_cache_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = ImageCache::open_at(tmp.path().to_path_buf()).unwrap();
        assert!(cache.get("abc").unwrap().is_none());
        cache.put("abc", "ah-demo:abc").unwrap();
        assert_eq!(cache.get("abc").unwrap().as_deref(), Some("ah-demo:abc"));
        // Reopen.
        let cache2 = ImageCache::open_at(tmp.path().to_path_buf()).unwrap();
        assert_eq!(cache2.get("abc").unwrap().as_deref(), Some("ah-demo:abc"));
    }

    /// SC22 C1e: per-stage cache keys form a deterministic chain — one
    /// entry per surviving stage, in declaration order — and each
    /// entry's hash is sensitive to every prior stage's script.
    #[test]
    fn per_stage_cache_keys_chain_is_deterministic() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_fixture(root);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();

        let inputs = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:abc",
            recipe_root: root,
            ah_self_digest: "abc",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx(),
        };
        let keys_a = compute_per_stage_cache_keys(&inputs).unwrap();
        let keys_b = compute_per_stage_cache_keys(&inputs).unwrap();
        assert_eq!(keys_a, keys_b, "must be deterministic across runs");
        assert!(!keys_a.is_empty(), "fixture has at least one stage");
        // Each key is a 64-char hex sha256.
        for (_, k) in &keys_a {
            assert_eq!(k.len(), 64, "got: {k}");
            assert!(k.chars().all(|c| c.is_ascii_hexdigit()), "got: {k}");
        }
    }

    /// SC22 C1e: changing the SECOND stage's script keeps the FIRST
    /// stage's key stable (it chains over stages 0..=0) but flips the
    /// SECOND-stage key (it chains over stages 0..=1).
    ///
    /// This is the load-bearing property for `--from-stage X`: stages
    /// before X must still hit the cache.
    #[test]
    fn per_stage_cache_key_changes_only_from_modified_stage_forward() {
        let tmp_a = tempfile::tempdir().unwrap();
        let root_a = tmp_a.path();
        write_fixture(root_a);
        let recipe = Recipe::from_str(RECIPE_TOML).unwrap();

        let inputs_a = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:abc",
            recipe_root: root_a,
            ah_self_digest: "abc",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx(),
        };
        let keys_a = compute_per_stage_cache_keys(&inputs_a).unwrap();
        assert!(
            keys_a.len() >= 2,
            "fixture must contain at least two stages for this test, got {}",
            keys_a.len()
        );

        // Now mutate ONLY the second stage's script and recompute.
        let tmp_b = tempfile::tempdir().unwrap();
        let root_b = tmp_b.path();
        write_fixture(root_b);
        write(&root_b.join("s2.sh"), "#!/bin/sh\necho s2-MODIFIED\n");
        let inputs_b = CacheInputs {
            recipe: &recipe,
            recipe_toml_bytes: RECIPE_TOML.as_bytes(),
            base_image_digest: "sha256:abc",
            recipe_root: root_b,
            ah_self_digest: "abc",
            arch: "aarch64",
            backend: "tart",
            expr_context: &ctx(),
        };
        let keys_b = compute_per_stage_cache_keys(&inputs_b).unwrap();
        assert_eq!(keys_a.len(), keys_b.len());

        // First stage key MUST be the same (its chain doesn't see the
        // second stage's script).
        assert_eq!(
            keys_a[0].1, keys_b[0].1,
            "stage 0 key must be stable across stage-1 mutation"
        );
        // Second stage key MUST flip (chain now sees the new script).
        assert_ne!(
            keys_a[1].1, keys_b[1].1,
            "stage 1 key must change after its script changes"
        );
    }

    const M68_RECIPE_TOML: &str = r#"
[recipe]
name = "m68-cache"
description = "semantic Layer-3 cache fixture"
output_image_pattern = "example/{project}:{tag}"
maintainers = ["cache@example.invalid"]

[base]
kind = "devcontainer"
image = "alpine:3.22"
family = "linux-ubuntu-24.04"
flavor = "ubuntu"

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/workspaces/m68"
warmup_through = "dependency-warmup"

[[layer3.stage]]
name = "dependency-warmup"
script = "scripts/warmup-repair.sh"
user = "root"
timeout_secs = 120
cache_key_inputs = ["deps.lock"]

[layer3.stage.idempotence.check]
script = "scripts/warmup-check.sh"
[layer3.stage.idempotence.repair]
script = "scripts/warmup-repair.sh"
[layer3.stage.idempotence.verify]
script = "scripts/warmup-verify.sh"

[layer3.stage.env]
WARMUP_MODE = "full"

[[layer3.stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[layer3.stage]]
name = "checkout-verify"
script = "scripts/checkout-repair.sh"
user = "root"
timeout_secs = 60

[layer3.stage.idempotence.check]
script = "scripts/checkout-check.sh"
[layer3.stage.idempotence.repair]
script = "scripts/checkout-repair.sh"
[layer3.stage.idempotence.verify]
script = "scripts/checkout-verify.sh"

[[layer3.stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[layer3.stage]]
name = "image-finalize"
script = "scripts/final-repair.sh"
user = "root"

[layer3.stage.idempotence.check]
script = "scripts/final-check.sh"
[layer3.stage.idempotence.repair]
script = "scripts/final-repair.sh"
[layer3.stage.idempotence.verify]
script = "scripts/final-verify.sh"

[[layer4.stage]]
name = "session-materialize"
script = "scripts/layer4-repair.sh"
user = "root"

[layer4.stage.idempotence.check]
script = "scripts/layer4-check.sh"
[layer4.stage.idempotence.repair]
script = "scripts/layer4-repair.sh"
[layer4.stage.idempotence.verify]
script = "scripts/layer4-verify.sh"

[output]
tags = ["latest"]
env = { RETAINED_OUTPUT_VALUE = "one" }
retention = { keep_count = 2, keep_for = "7d" }
produce_running_variant = false

[[output.publish]]
destination = "registry.example.invalid/m68"
channel = "test"
arch = "x86_64"

[shutdown]
graceful_timeout_secs = 30
finalize_script = "scripts/shutdown.sh"
finalize_user = "root"
"#;

    fn run_m68_logged_test(name: &str, test: impl FnOnce(&mut File) -> anyhow::Result<()>) {
        let log_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-vm-recipe/cache");
        fs::create_dir_all(&log_root).expect("create M68 cache test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let log_path = log_root.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let mut log = File::create(&log_path).expect("create M68 cache test log");
        writeln!(log, "test={name}").expect("write M68 cache test log");
        match catch_unwind(AssertUnwindSafe(|| test(&mut log))) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                writeln!(log, "error={error:#}").ok();
                log.flush().ok();
                let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{error:#}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
            Err(payload) => {
                let message = panic_payload(payload.as_ref()).to_string();
                writeln!(log, "panic={message}").ok();
                log.flush().ok();
                let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{message}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
        }
    }

    fn panic_payload(payload: &(dyn Any + Send)) -> &str {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload")
    }

    #[derive(Clone, Copy)]
    struct M68CacheIdentity<'a> {
        base_digest: &'a str,
        ah_digest: &'a str,
        arch: &'a str,
        backend: &'a str,
    }

    fn m68_default_cache_identity() -> M68CacheIdentity<'static> {
        M68CacheIdentity {
            base_digest: "sha256:base-v1",
            ah_digest: "sha256:ah-v1",
            arch: "x86_64",
            backend: "docker",
        }
    }

    fn m68_git(log: &mut File, root: &Path, args: &[&str]) -> anyhow::Result<String> {
        writeln!(log, "cwd={} git {:?}", root.display(), args)?;
        let output = Command::new("git").arg("-C").arg(root).args(args).reliable_output()?;
        writeln!(log, "status={}", output.status)?;
        writeln!(log, "stdout:\n{}", String::from_utf8_lossy(&output.stdout))?;
        writeln!(log, "stderr:\n{}", String::from_utf8_lossy(&output.stderr))?;
        anyhow::ensure!(
            output.status.success(),
            "git {args:?} failed with {}",
            output.status
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    fn m68_cache_fixture(log: &mut File) -> anyhow::Result<tempfile::TempDir> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for script in [
            "warmup-check",
            "warmup-repair",
            "warmup-verify",
            "checkout-check",
            "checkout-repair",
            "checkout-verify",
            "final-check",
            "final-repair",
            "final-verify",
            "layer4-check",
            "layer4-repair",
            "layer4-verify",
            "shutdown",
            "alternate",
        ] {
            write(
                &root.join(format!("scripts/{script}.sh")),
                &format!("#!/bin/sh\necho {script}\n"),
            );
        }
        write(&root.join("deps.lock"), "dependency-v1\n");
        write(&root.join("other.dep"), "other-dependency\n");
        write(&root.join("source.txt"), "source-v1\n");
        write(&root.join("host.bin"), "host-carrier-v1\n");
        m68_git(log, root, &["init", "--quiet", "--initial-branch=main"])?;
        m68_git(log, root, &["config", "user.name", "M68 Cache Test"])?;
        m68_git(
            log,
            root,
            &["config", "user.email", "m68-cache@example.invalid"],
        )?;
        m68_git(log, root, &["add", "-A"])?;
        m68_git(log, root, &["commit", "--quiet", "-m", "fixture"])?;
        Ok(temp)
    }

    fn m68_context() -> Context {
        Context {
            platform: "linux".to_string(),
            family: "linux-ubuntu-24.04".to_string(),
            arch: "x86_64".to_string(),
            backend: "docker".to_string(),
        }
    }

    fn m68_layer3_key(
        recipe: &Recipe,
        recipe_bytes: &[u8],
        root: &Path,
        context: &Context,
        identity: M68CacheIdentity<'_>,
    ) -> anyhow::Result<CacheKey> {
        compute_cache_key_for_scope(
            &CacheInputs {
                recipe,
                recipe_toml_bytes: recipe_bytes,
                base_image_digest: identity.base_digest,
                recipe_root: root,
                ah_self_digest: identity.ah_digest,
                arch: identity.arch,
                backend: identity.backend,
                expr_context: context,
            },
            CacheStageScope::Layer3,
        )
    }

    fn m68_stage_keys(
        recipe: &Recipe,
        recipe_bytes: &[u8],
        root: &Path,
        context: &Context,
    ) -> anyhow::Result<Vec<(usize, CacheKey)>> {
        compute_per_stage_cache_keys_for_scope(
            &CacheInputs {
                recipe,
                recipe_toml_bytes: recipe_bytes,
                base_image_digest: "sha256:base-v1",
                recipe_root: root,
                ah_self_digest: "sha256:ah-v1",
                arch: "x86_64",
                backend: "docker",
                expr_context: context,
            },
            CacheStageScope::Layer3,
        )
    }

    #[test]
    fn layer3_semantic_identity_excludes_transport_and_covers_material_inputs() {
        run_m68_logged_test("layer3-semantic-identity", |log| -> anyhow::Result<()> {
            let temp = m68_cache_fixture(log)?;
            let root = temp.path();
            let context = m68_context();
            let recipe = Recipe::from_str(M68_RECIPE_TOML)?;
            let baseline = m68_layer3_key(
                &recipe,
                M68_RECIPE_TOML.as_bytes(),
                root,
                &context,
                m68_default_cache_identity(),
            )?;
            let baseline_stages =
                m68_stage_keys(&recipe, M68_RECIPE_TOML.as_bytes(), root, &context)?;
            writeln!(
                log,
                "baseline={baseline}\nbaseline_stages={baseline_stages:?}"
            )?;

            let mut transport = recipe.clone();
            transport.recipe.description = "different documentation".to_string();
            transport.recipe.output_image_pattern = "elsewhere/{project}:{arch}".to_string();
            transport.recipe.maintainers = vec!["other@example.invalid".to_string()];
            transport.output.tags = vec!["nightly".to_string(), "candidate".to_string()];
            transport.output.retention = Some(crate::schema::Retention {
                keep_count: Some(99),
                keep_for: Some("365d".to_string()),
            });
            transport.output.publish = vec![crate::schema::OutputPublish {
                destination: "other.invalid/m68".to_string(),
                channel: "stable".to_string(),
                arch: Some("aarch64".to_string()),
            }];
            transport.output.produce_running_variant = true;
            transport.shutdown.graceful_timeout_secs = 999;
            transport.shutdown.finalize_script = Some("scripts/alternate.sh".to_string());
            transport.shutdown.finalize_user = Some("nobody".to_string());
            transport.layer4.stages[0].name = "different-layer4".to_string();
            transport.layer4.stages[0].script = "scripts/alternate.sh".to_string();
            transport.layer4.stages[0]
                .env
                .0
                .insert("LAYER4_ONLY".to_string(), "changed".to_string());

            let transport_bytes = b"transport-only recipe bytes deliberately differ";
            let transport_key = m68_layer3_key(
                &transport,
                transport_bytes,
                root,
                &context,
                m68_default_cache_identity(),
            )?;
            let transport_stages = m68_stage_keys(&transport, transport_bytes, root, &context)?;
            anyhow::ensure!(
                transport_key == baseline && transport_stages == baseline_stages,
                "Layer-4/output/Docker shutdown transport changes invalidated Layer 3"
            );

            let mut vm_recipe = recipe.clone();
            vm_recipe.base.kind = BaseKind::Vm;
            let mut vm_context = context.clone();
            vm_context.backend = "qemu".to_string();
            let vm_identity = M68CacheIdentity {
                backend: "qemu",
                ..m68_default_cache_identity()
            };
            let vm_baseline = m68_layer3_key(
                &vm_recipe,
                M68_RECIPE_TOML.as_bytes(),
                root,
                &vm_context,
                vm_identity,
            )?;
            vm_recipe.shutdown.finalize_script = Some("scripts/alternate.sh".to_string());
            vm_recipe.shutdown.finalize_user = Some("nobody".to_string());
            let changed_vm_finalizer = m68_layer3_key(
                &vm_recipe,
                M68_RECIPE_TOML.as_bytes(),
                root,
                &vm_context,
                vm_identity,
            )?;
            anyhow::ensure!(
                changed_vm_finalizer != vm_baseline,
                "VM finalizer script/user did not invalidate retained Layer-3 identity"
            );

            let full_graph_error = compute_cache_key_for_scope(
                &CacheInputs {
                    recipe: &recipe,
                    recipe_toml_bytes: M68_RECIPE_TOML.as_bytes(),
                    base_image_digest: "sha256:base-v1",
                    recipe_root: root,
                    ah_self_digest: "sha256:ah-v1",
                    arch: "x86_64",
                    backend: "docker",
                    expr_context: &context,
                },
                CacheStageScope::FullGraph,
            )
            .expect_err("dependency-first public FullGraph cache key must fail closed");
            anyhow::ensure!(
                format!("{full_graph_error:#}").contains("FullGraph cache identity is unsupported"),
                "unexpected public FullGraph rejection: {full_graph_error:#}"
            );

            macro_rules! recipe_change {
                ($label:literal, $mutation:expr) => {{
                    let mut changed = recipe.clone();
                    ($mutation)(&mut changed);
                    let key = m68_layer3_key(
                        &changed,
                        M68_RECIPE_TOML.as_bytes(),
                        root,
                        &context,
                        m68_default_cache_identity(),
                    )?;
                    writeln!(log, "{}={key}", $label)?;
                    anyhow::ensure!(
                        key != baseline,
                        "material Layer-3 input '{}' did not change identity",
                        $label
                    );
                }};
            }

            recipe_change!("recipe-name", |changed: &mut Recipe| changed.recipe.name =
                "m68-cache-renamed".to_string());
            recipe_change!("base-kind", |changed: &mut Recipe| {
                changed.base.kind = BaseKind::Vm;
                changed.base.image = "ah-linux-ubuntu-base".to_string();
            });
            recipe_change!("base-image", |changed: &mut Recipe| changed.base.image =
                "ubuntu:24.04".to_string());
            recipe_change!("base-family", |changed: &mut Recipe| changed.base.family =
                "linux-debian-12".to_string());
            recipe_change!("base-flavor", |changed: &mut Recipe| changed.base.flavor =
                None);
            recipe_change!("base-ssh-user", |changed: &mut Recipe| changed
                .base
                .ssh_user =
                Some("agent".to_string()));
            recipe_change!("base-cpus", |changed: &mut Recipe| changed.base.cpus =
                Some(8));
            recipe_change!("base-memory", |changed: &mut Recipe| changed
                .base
                .memory_mb =
                Some(16384));
            recipe_change!("base-disk", |changed: &mut Recipe| changed.base.disk_gb =
                Some(100));
            recipe_change!("base-min-ah", |changed: &mut Recipe| changed
                .base
                .min_ah_version =
                Some("9.9.9".to_string()));
            recipe_change!("source-destination", |changed: &mut Recipe| changed
                .layer3_source
                .as_mut()
                .unwrap()
                .destination =
                "/workspaces/other".to_string());
            recipe_change!("source-share", |changed: &mut Recipe| {
                changed.layer3_source.as_mut().unwrap().share = "other-workspace".to_string();
                for stage in &mut changed.layer3.stages {
                    for share in &mut stage.shares {
                        if share.tag == "workspace" {
                            share.tag = "other-workspace".to_string();
                        }
                    }
                }
            });
            recipe_change!("source-boundary", |changed: &mut Recipe| changed
                .layer3_source
                .as_mut()
                .unwrap()
                .warmup_through =
                "checkout-verify".to_string());
            recipe_change!("stage-name", |changed: &mut Recipe| changed.layer3.stages
                [2]
            .name =
                "image-finalize-renamed".to_string());
            recipe_change!("stage-script-anchor", |changed: &mut Recipe| changed
                .layer3
                .stages[2]
                .script =
                "scripts/alternate.sh".to_string());
            recipe_change!("stage-action", |changed: &mut Recipe| changed
                .layer3
                .stages[2]
                .idempotence
                .repair
                .as_mut()
                .unwrap()
                .script =
                "scripts/alternate.sh".to_string());
            recipe_change!("stage-user", |changed: &mut Recipe| changed.layer3.stages
                [2]
            .user =
                Some("nobody".to_string()));
            recipe_change!("stage-only-if", |changed: &mut Recipe| changed
                .layer3
                .stages[2]
                .only_if =
                Some("platform == \"linux\"".to_string()));
            recipe_change!("stage-timeout", |changed: &mut Recipe| changed
                .layer3
                .stages[2]
                .timeout_secs =
                42);
            recipe_change!("stage-env", |changed: &mut Recipe| {
                changed.layer3.stages[2].env.0.insert("MATERIAL".to_string(), "yes".to_string());
            });
            recipe_change!("stage-cache-input-declaration", |changed: &mut Recipe| {
                changed.layer3.stages[0].cache_key_inputs.push("other.dep".to_string())
            });
            recipe_change!("stage-secret-contract", |changed: &mut Recipe| changed
                .layer3
                .stages[2]
                .secrets
                .push(crate::schema::StageSecret {
                    host_env: Some("M68_TOKEN".to_string()),
                    host_file: None,
                    expose_as: "M68_TOKEN".to_string(),
                    optional: true,
                }));
            recipe_change!("stage-host-file", |changed: &mut Recipe| changed
                .layer3
                .stages[2]
                .host_files
                .push(crate::schema::StageHostFile {
                    source: "host.bin".to_string(),
                    dest: "/tmp/m68-host.bin".to_string(),
                    mode: "0600".to_string(),
                    strip: false,
                    cache_key: HostFileCacheKeyMode::Content,
                    optional: false,
                }));
            recipe_change!("stage-share", |changed: &mut Recipe| changed.layer3.stages
                [2]
            .shares
            .push(crate::schema::StageShare {
                host: ".".to_string(),
                tag: "secondary".to_string(),
                mode: "ro".to_string(),
            }));
            recipe_change!("retained-output-env", |changed: &mut Recipe| {
                changed
                    .output
                    .env
                    .0
                    .insert("RETAINED_OUTPUT_VALUE".to_string(), "two".to_string());
            });

            for (label, base_digest, ah_digest, arch, backend) in [
                (
                    "resolved-base",
                    "sha256:base-v2",
                    "sha256:ah-v1",
                    "x86_64",
                    "docker",
                ),
                (
                    "ah-identity",
                    "sha256:base-v1",
                    "sha256:ah-v2",
                    "x86_64",
                    "docker",
                ),
                (
                    "architecture",
                    "sha256:base-v1",
                    "sha256:ah-v1",
                    "aarch64",
                    "docker",
                ),
                (
                    "backend",
                    "sha256:base-v1",
                    "sha256:ah-v1",
                    "x86_64",
                    "podman",
                ),
            ] {
                let key = m68_layer3_key(
                    &recipe,
                    M68_RECIPE_TOML.as_bytes(),
                    root,
                    &context,
                    M68CacheIdentity {
                        base_digest,
                        ah_digest,
                        arch,
                        backend,
                    },
                )?;
                writeln!(log, "{label}={key}")?;
                anyhow::ensure!(
                    key != baseline,
                    "material Layer-3 input '{label}' did not change identity"
                );
            }
            Ok(())
        });
    }

    #[test]
    fn dependency_boundary_separates_source_and_warmup_invalidation() {
        run_m68_logged_test(
            "layer3-dependency-cache-boundary",
            |log| -> anyhow::Result<()> {
                let temp = m68_cache_fixture(log)?;
                let root = temp.path();
                let context = m68_context();
                let recipe = Recipe::from_str(M68_RECIPE_TOML)?;
                let baseline = m68_stage_keys(&recipe, M68_RECIPE_TOML.as_bytes(), root, &context)?;
                anyhow::ensure!(
                    baseline.len() == 3,
                    "fixture expected 3 Layer-3 stage keys, got {}",
                    baseline.len()
                );
                let baseline_whole = m68_layer3_key(
                    &recipe,
                    M68_RECIPE_TOML.as_bytes(),
                    root,
                    &context,
                    m68_default_cache_identity(),
                )?;

                write(&root.join("source.txt"), "source-only-change\n");
                let source_changed =
                    m68_stage_keys(&recipe, M68_RECIPE_TOML.as_bytes(), root, &context)?;
                let source_whole = m68_layer3_key(
                    &recipe,
                    M68_RECIPE_TOML.as_bytes(),
                    root,
                    &context,
                    m68_default_cache_identity(),
                )?;
                writeln!(
                    log,
                    "baseline={baseline:?}\nsource_changed={source_changed:?}"
                )?;
                anyhow::ensure!(
                    baseline[0].1 == source_changed[0].1,
                    "ordinary source edit invalidated dependency warmup stage"
                );
                anyhow::ensure!(
                    baseline[1].1 != source_changed[1].1 && baseline[2].1 != source_changed[2].1,
                    "ordinary source edit did not invalidate post-warmup materialization keys"
                );
                anyhow::ensure!(
                    baseline_whole != source_whole,
                    "ordinary source edit did not change final Layer-3 identity"
                );

                write(&root.join("source.txt"), "source-v1\n");
                write(&root.join("deps.lock"), "dependency-v2\n");
                let dependency_changed =
                    m68_stage_keys(&recipe, M68_RECIPE_TOML.as_bytes(), root, &context)?;
                writeln!(log, "dependency_changed={dependency_changed:?}")?;
                anyhow::ensure!(
                    baseline[0].1 != dependency_changed[0].1,
                    "declared dependency edit did not invalidate dependency warmup stage"
                );
                anyhow::ensure!(
                    baseline[1].1 != dependency_changed[1].1
                        && baseline[2].1 != dependency_changed[2].1,
                    "declared dependency edit did not invalidate cumulative post-warmup keys"
                );
                Ok(())
            },
        );
    }

    #[test]
    fn dependency_only_layer3_identity_excludes_ordinary_source() {
        run_m68_logged_test(
            "dependency-only-layer3-source-independence",
            |log| -> anyhow::Result<()> {
                let temp = m68_cache_fixture(log)?;
                let root = temp.path();
                let context = m68_context();
                let mut recipe = Recipe::from_str(M68_RECIPE_TOML)?;
                let finalization = recipe.layer3.stages.split_off(1);
                recipe.layer4.stages.splice(0..0, finalization);
                recipe.validate().map_err(|error| anyhow::anyhow!(error))?;
                anyhow::ensure!(
                    recipe.has_dependency_only_layer3(),
                    "fixture did not declare a dependency-only Layer 3"
                );

                let baseline = m68_layer3_key(
                    &recipe,
                    M68_RECIPE_TOML.as_bytes(),
                    root,
                    &context,
                    m68_default_cache_identity(),
                )?;
                write(&root.join("source.txt"), "source-only-change\n");
                let source_changed = m68_layer3_key(
                    &recipe,
                    M68_RECIPE_TOML.as_bytes(),
                    root,
                    &context,
                    m68_default_cache_identity(),
                )?;
                anyhow::ensure!(
                    source_changed == baseline,
                    "ordinary source edit invalidated dependency-only Layer 3"
                );

                write(&root.join("deps.lock"), "dependency-v2\n");
                let dependency_changed = m68_layer3_key(
                    &recipe,
                    M68_RECIPE_TOML.as_bytes(),
                    root,
                    &context,
                    m68_default_cache_identity(),
                )?;
                writeln!(
                    log,
                    "baseline={baseline}\nsource_changed={source_changed}\ndependency_changed={dependency_changed}"
                )?;
                anyhow::ensure!(
                    dependency_changed != baseline,
                    "declared dependency edit did not invalidate dependency-only Layer 3"
                );
                Ok(())
            },
        );
    }

    #[test]
    fn frozen_source_plan_cache_key_ignores_live_mutation_and_fails_closed() {
        run_m68_logged_test(
            "frozen-source-plan-cache-key",
            |log| -> anyhow::Result<()> {
                let temp = m68_cache_fixture(log)?;
                let root = temp.path();
                let mut recipe = Recipe::from_str(M68_RECIPE_TOML)?;
                recipe.base.kind = BaseKind::Vm;
                let mut context = m68_context();
                context.backend = "qemu".to_string();
                let cache_inputs = CacheInputs {
                    recipe: &recipe,
                    recipe_toml_bytes: M68_RECIPE_TOML.as_bytes(),
                    base_image_digest: "sha256:base-v1",
                    recipe_root: root,
                    ah_self_digest: "sha256:ah-v1",
                    arch: "x86_64",
                    backend: "qemu",
                    expr_context: &context,
                };
                let plan = capture_layer3_source_plan(&recipe, root)?;
                let normal_key =
                    compute_cache_key_for_scope(&cache_inputs, CacheStageScope::Layer3)?;
                let frozen_key = compute_cache_key_for_scope_with_source_plan(
                    &cache_inputs,
                    CacheStageScope::Layer3,
                    Some(&plan),
                )?;
                anyhow::ensure!(
                    normal_key == frozen_key,
                    "plan-aware cache key differs from the normal key for an unchanged source state"
                );
                let normal_stage_keys =
                    compute_per_stage_cache_keys_for_scope(&cache_inputs, CacheStageScope::Layer3)?;
                let frozen_stage_keys = compute_per_stage_cache_keys_for_scope_with_source_plan(
                    &cache_inputs,
                    CacheStageScope::Layer3,
                    Some(&plan),
                )?;
                anyhow::ensure!(
                    normal_stage_keys == frozen_stage_keys,
                    "plan-aware per-stage keys differ from normal keys for unchanged source"
                );
                let full_graph_error = compute_cache_key_for_scope_with_source_plan(
                    &cache_inputs,
                    CacheStageScope::FullGraph,
                    Some(&plan),
                )
                .expect_err("dependency-first FullGraph key must fail closed");
                anyhow::ensure!(
                    format!("{full_graph_error:#}")
                        .contains("FullGraph cache identity is unsupported"),
                    "unexpected FullGraph frozen-plan rejection: {full_graph_error:#}"
                );
                for full_graph_error in [
                    compute_per_stage_cache_keys(&cache_inputs).expect_err(
                        "public dependency-first FullGraph stage keys must fail closed",
                    ),
                    compute_per_stage_cache_keys_for_scope_with_source_plan(
                        &cache_inputs,
                        CacheStageScope::FullGraph,
                        Some(&plan),
                    )
                    .expect_err("frozen dependency-first FullGraph stage keys must fail closed"),
                ] {
                    anyhow::ensure!(
                        format!("{full_graph_error:#}")
                            .contains("FullGraph cache identity is unsupported"),
                        "unexpected FullGraph per-stage rejection: {full_graph_error:#}"
                    );
                }
                write(&root.join("deps.lock"), "dependency-raced\n");
                write(&root.join("source.txt"), "source-raced\n");
                write(
                    &root.join("scripts/shutdown.sh"),
                    "#!/bin/sh\necho shutdown-raced\n",
                );
                let key_after_live_mutation = compute_cache_key_for_scope_with_source_plan(
                    &cache_inputs,
                    CacheStageScope::Layer3,
                    Some(&plan),
                )?;
                anyhow::ensure!(
                    frozen_key == key_after_live_mutation,
                    "live worktree mutation altered a key derived from the frozen source plan"
                );
                let recaptured_key =
                    compute_cache_key_for_scope(&cache_inputs, CacheStageScope::Layer3)?;
                anyhow::ensure!(
                    recaptured_key != frozen_key,
                    "a fresh source capture did not invalidate after dependency/source mutation"
                );
                Ok(())
            },
        );
    }
}
