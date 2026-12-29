// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `RecipeDriver` — orchestrates a build over an [`ah_vm::VmOrchestrator`].
//!
//! See [`specs/Project-VM-Recipes.md §"Build driver semantics"`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Project-VM-Recipes.md)
//! for the authoritative step sequence.
//!
//! This module is intentionally backend-agnostic: it talks to the
//! shared [`VmOrchestrator`] surface and invokes the SC4 extension
//! hooks (`finalize_as_image`, `image_digest`, `suspend_to_image`)
//! that backends supply default-`NotAvailable` implementations of.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_vm::{
    BootstrapCarrierPolicy, ExecOptions, ExecResult, SshEndpoint, VM_OWNED_CLEANUP_MARKER_FILE,
    VmCreateOptions, VmError, VmId, VmImageSize, VmInfo, VmMount, VmMountMode, VmOrchestrator,
    parse_vm_owned_cleanup_marker, vm_cleanup_watchdog_completion_marker,
    vm_cleanup_watchdog_retain_marker, vm_owned_cleanup_marker,
};
use anyhow::Context as _;

use crate::cache::{
    CacheInputs, CacheKey, CacheStageScope, ImageCache,
    compute_cache_key_for_scope_with_source_plan,
    compute_per_stage_cache_keys_for_scope_with_source_plan,
};
use crate::docker::{
    AGENT_HARBOR_CACHE_KEY_LABEL, DockerBuildOptions, DockerBuildScope,
    build_devcontainer_image_with_source_plan, find_devcontainer_image_by_cache_key,
    materialize_stage_share_context,
};
use crate::expr::{Context as ExprContext, Expr};
use crate::git_seed::{
    Layer3SourcePlan, capture_layer3_source_plan, materialize_layer3_dependency_context_from_plan,
};
use crate::host_file::resolve_host_file_source;
use crate::schema::{
    BaseFlavor, BaseKind, Layer3Source, Recipe, STAGE_DEFINITION_IDENTITY_ENV, Stage, StageShare,
    stage_definition_identity,
};

const LAYER3_DEPENDENCY_GUEST_CONTEXT: &str = "/tmp/ah-layer3-dependency-context";
const LAYER3_CHECKOUT_GUEST_CARRIER: &str = "/tmp/ah-layer3-checkout-carrier";
const LAYER3_CHECKOUT_HOST_CARRIER: &str = "_ah_internal_checkout_carrier";

/// Build-time options.
#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    /// Bypass the cache for every stage.
    pub no_cache: bool,

    /// Bypass the cache for the named stage and every stage after it.
    pub from_stage: Option<String>,

    /// Keep the build VM around on failure (named `*-build-failed-<ts>`).
    pub keep_on_failure: bool,

    /// Override the recipe's default tag(s) for this build.
    pub tag_override: Option<String>,

    /// Print extra progress information.
    pub verbose: bool,

    /// External process to arm after a build VM is created.
    ///
    /// The in-process cleanup guard still handles ordinary errors and
    /// panics. This command is a crash/SIGTERM backstop: it should wait for
    /// the current process to exit and then force-delete the VM if it still
    /// exists. The VM id is inserted between `args_before_vm_id` and
    /// `args_after_vm_id`.
    pub cleanup_watchdog: Option<BuildVmCleanupWatchdogCommand>,

    /// Which part of the recipe IR this build materializes.
    pub target: BuildTarget,
}

/// Recipe IR target materialized by a build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BuildTarget {
    /// Materialize only Layer 3 project-image stages. Legacy `[[stage]]`
    /// recipes are treated as Layer 3 by the schema.
    #[default]
    Layer3ProjectImage,

    /// Materialize the full stage graph. This remains available for tests and
    /// transitional callers that already derive a one-stage Layer-4 recipe.
    FullGraph,
}

/// Command template for a build-VM crash cleanup watchdog.
#[derive(Clone, Debug)]
pub struct BuildVmCleanupWatchdogCommand {
    /// Executable to spawn as the detached watchdog process.
    pub executable: PathBuf,
    /// Arguments passed before the concrete build VM id.
    pub args_before_vm_id: Vec<OsString>,
    /// Arguments passed after the concrete build VM id.
    pub args_after_vm_id: Vec<OsString>,
}

impl BuildVmCleanupWatchdogCommand {
    fn spawn_for_vm(
        &self,
        vm_id: &VmId,
        owned_context: Option<(&Path, &str)>,
        watchdog_root: &Path,
    ) -> anyhow::Result<SpawnedBuildVmCleanupWatchdog> {
        std::fs::create_dir_all(watchdog_root).with_context(|| {
            format!(
                "create build VM cleanup watchdog root {}",
                watchdog_root.display()
            )
        })?;
        let watchdog_token = match owned_context {
            Some((_, token)) => token.to_owned(),
            None => build_cleanup_token()?,
        };
        let retain_file = watchdog_root.join(format!("{}.retain", &watchdog_token[..32]));
        let completion_file = watchdog_root.join(format!("{}.complete", &watchdog_token[..32]));
        for (kind, path) in [("retain", &retain_file), ("completion", &completion_file)] {
            match std::fs::symlink_metadata(path) {
                Ok(_) => anyhow::bail!(
                    "build VM cleanup {kind} sentinel already exists: {}",
                    path.display()
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("inspect build VM {kind} sentinel {}", path.display())
                    });
                }
            }
        }
        let mut command = Command::new(&self.executable);
        command
            .args(&self.args_before_vm_id)
            .arg(vm_id)
            .args(&self.args_after_vm_id)
            .arg("--watchdog-token")
            .arg(&watchdog_token)
            .arg("--retain-file")
            .arg(&retain_file)
            .arg("--completion-file")
            .arg(&completion_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some((path, token)) = owned_context {
            command.arg("--owned-context").arg(path).arg("--owned-context-token").arg(token);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        // The watchdog is a backstop for a crash of this process, so it must be
        // able to outlive it: it is never killed or waited for here. It is
        // spawned into a `ReapOnDrop` that the returned guard keeps for the
        // whole build, so once the build writes the completion sentinel and
        // drops the guard it is reaped, not left a zombie of a long-lived
        // caller such as `ah agent start` (`specs/Auto-Daemonization.md` --
        // "Reaping what a long-lived process spawns").
        let process = ah_proc_contain::ReapOnDrop::spawn(&mut command).with_context(|| {
            format!(
                "spawn build VM cleanup watchdog '{}'",
                self.executable.display()
            )
        })?;
        Ok(SpawnedBuildVmCleanupWatchdog {
            process,
            vm_id: vm_id.clone(),
            watchdog_token,
            retain_file,
            completion_file,
            retained: false,
            completion_signaled: false,
            preserve_completed_vm: false,
        })
    }
}

struct SpawnedBuildVmCleanupWatchdog {
    /// The watchdog process. Its fields drop after [`Drop::drop`] below has
    /// written the completion sentinel, so the reaper thread the handle passes
    /// the child to only waits for the watchdog to see the sentinel and exit.
    /// Nothing else may wait for its pid.
    process: ah_proc_contain::ReapOnDrop,
    vm_id: VmId,
    watchdog_token: String,
    retain_file: PathBuf,
    completion_file: PathBuf,
    retained: bool,
    completion_signaled: bool,
    preserve_completed_vm: bool,
}

impl SpawnedBuildVmCleanupWatchdog {
    fn pid(&self) -> u32 {
        self.process.id()
    }

    fn retain_failed_vm(&mut self) -> anyhow::Result<()> {
        let mut sentinel = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&self.retain_file)
            .with_context(|| {
                format!(
                    "create retained build VM sentinel {}",
                    self.retain_file.display()
                )
            })?;
        sentinel
            .write_all(
                vm_cleanup_watchdog_retain_marker(&self.vm_id, &self.watchdog_token).as_bytes(),
            )
            .with_context(|| {
                format!(
                    "write retained build VM sentinel {}",
                    self.retain_file.display()
                )
            })?;
        sentinel.sync_all().with_context(|| {
            format!(
                "sync retained build VM sentinel {}",
                self.retain_file.display()
            )
        })?;
        self.retained = true;
        Ok(())
    }

    fn preserve_completed_vm(&mut self) {
        self.preserve_completed_vm = true;
    }

    fn signal_normal_completion(&mut self) -> anyhow::Result<()> {
        let mut sentinel = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&self.completion_file)
            .with_context(|| {
                format!(
                    "create completed build VM sentinel {}",
                    self.completion_file.display()
                )
            })?;
        sentinel
            .write_all(
                vm_cleanup_watchdog_completion_marker(
                    &self.vm_id,
                    &self.watchdog_token,
                    self.preserve_completed_vm,
                )
                .as_bytes(),
            )
            .with_context(|| {
                format!(
                    "write completed build VM sentinel {}",
                    self.completion_file.display()
                )
            })?;
        sentinel.sync_all().with_context(|| {
            format!(
                "sync completed build VM sentinel {}",
                self.completion_file.display()
            )
        })?;
        self.completion_signaled = true;
        Ok(())
    }
}

impl Drop for SpawnedBuildVmCleanupWatchdog {
    fn drop(&mut self) {
        if !self.retained && !self.completion_signaled {
            if let Err(error) = self.signal_normal_completion() {
                tracing::warn!(
                    vm_id = %self.vm_id,
                    path = %self.completion_file.display(),
                    error = %error,
                    "failed to signal normal build VM cleanup completion"
                );
            }
        }
    }
}

const IMAGE_CAPTURE_HYGIENE_SCRIPT: &str = r#"set -eu
if command -v cloud-init >/dev/null 2>&1; then
  cloud-init clean --logs
else
  rm -rf \
    /var/lib/cloud/instance \
    /var/lib/cloud/instances/* \
    /var/lib/cloud/data/instance-id \
    /var/lib/cloud/data/result.json \
    /var/lib/cloud/data/status.json \
    /run/cloud-init || true
fi

for home in /home/agent /home/ah /Users/admin /Users/agent; do
  if [ -d "$home/.ssh" ]; then
    : > "$home/.ssh/authorized_keys" 2>/dev/null || rm -f "$home/.ssh/authorized_keys"
    chmod 700 "$home/.ssh" 2>/dev/null || true
    if [ -e "$home/.ssh/authorized_keys" ]; then
      chmod 600 "$home/.ssh/authorized_keys" 2>/dev/null || true
    fi
  fi
done
"#;

/// Per-stage timing record.
#[derive(Clone, Debug)]
pub struct StageOutcome {
    /// Stage name.
    pub name: String,
    /// `true` when the stage was skipped via `only_if`.
    pub skipped: bool,
    /// Wall-clock duration of the stage script (zero when skipped).
    pub duration_ms: u64,
    /// Exit code of the stage script (zero when skipped or skipped via cache).
    pub exit_code: i32,
}

/// Overall outcome of a build invocation.
#[derive(Clone, Debug)]
pub struct BuildOutcome {
    /// The finalized image name.
    pub image_name: String,
    /// The recipe's cache key.
    pub cache_key: CacheKey,
    /// Backend identifier that produced or supplied the image.
    pub backend: String,
    /// Host CPU architecture used by the cache key.
    pub arch: String,
    /// Parent base image reference.
    pub base_image: String,
    /// Parent base image digest or alias fallback used by the cache key.
    pub base_image_digest: String,
    /// Provider-reported image size metadata, when available.
    pub image_size: Option<VmImageSize>,
    /// `true` when the cache contained an image for this key.
    pub cache_hit: bool,
    /// Per-stage outcomes.
    pub stages: Vec<StageOutcome>,
    /// SC22 C1e: the chain of per-stage cache keys, in the same order
    /// as `recipe.execution_stages()` after `only_if` filtering. `key[N]` =
    /// `sha256(recipe-meta || base-image-digest || hash(stages 0..=N))`.
    /// Surfaced so a future per-stage cache (and the
    /// `--from-stage X` selective-invalidation reporting) can pin
    /// the chain in `ah vm inspect` output without recomputing.
    pub stage_cache_keys: Vec<(usize, CacheKey)>,
}

struct DevcontainerCacheRecovery<'a> {
    recipe: &'a Recipe,
    opts: &'a BuildOptions,
    cache_key: &'a CacheKey,
    stage_cache_keys: Vec<(usize, CacheKey)>,
    base_image_digest: &'a str,
    full_tag: &'a str,
}

struct DevcontainerBuildRequest<'a> {
    recipe: &'a Recipe,
    recipe_root: PathBuf,
    opts: &'a BuildOptions,
    cache_key: CacheKey,
    stage_cache_keys: Vec<(usize, CacheKey)>,
    base_image_digest: String,
    source_plan: Option<&'a Layer3SourcePlan>,
}

#[derive(Clone, Debug, serde::Serialize)]
struct BuildReport {
    schema_version: u32,
    outcome: String,
    image_name: String,
    cache_key: String,
    cache_hit: bool,
    backend: String,
    arch: String,
    base_image: String,
    base_image_digest: String,
    image_actual_size_bytes: Option<u64>,
    image_logical_size_bytes: Option<u64>,
    failure: Option<String>,
    stages: Vec<StageReport>,
}

#[derive(Clone, Debug, serde::Serialize)]
struct StageReport {
    name: String,
    skipped: bool,
    duration_ms: u64,
    exit_code: i32,
    stdout_path: Option<String>,
    stderr_path: Option<String>,
}

/// Orchestrates a recipe build over a shared [`VmOrchestrator`].
pub struct RecipeDriver<O: VmOrchestrator + ?Sized> {
    orch: Arc<O>,
    work_dir: PathBuf,
    cache: Option<ImageCache>,
    backend_id: String,
    arch: String,
    platform: String,
}

impl<O: VmOrchestrator + ?Sized> RecipeDriver<O> {
    /// Build a new driver around the given orchestrator. `work_dir` is
    /// the on-host scratch directory the driver writes scripts +
    /// build-report JSON into.
    pub fn new(orch: Arc<O>, work_dir: PathBuf) -> Self {
        let backend_id = orch.id().to_string();
        let arch = host_arch().to_string();
        let platform = host_platform().to_string();
        Self {
            orch,
            work_dir,
            cache: ImageCache::open_default().ok(),
            backend_id,
            arch,
            platform,
        }
    }

    /// Inject a specific [`ImageCache`] (useful for tests).
    pub fn with_cache(mut self, cache: ImageCache) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Reconcile durable share-context ownership left by a host crash. Only
    /// this driver's orchestrator may decide that one of its VMs is absent;
    /// malformed, foreign-provider, and provider-uncertain entries are kept.
    fn reconcile_vm_share_contexts(&self) -> anyhow::Result<ShareContextReconcileStats> {
        let root = self.work_dir.join("vm-share-contexts");
        let root_metadata = match std::fs::symlink_metadata(&root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ShareContextReconcileStats::default());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect VM share context root {}", root.display()));
            }
        };
        if !root_metadata.file_type().is_dir() {
            anyhow::bail!(
                "refusing to reconcile non-directory VM share context root {}",
                root.display()
            );
        }
        let canonical_root = root
            .canonicalize()
            .with_context(|| format!("canonicalize VM share context root {}", root.display()))?;
        let mut paths = std::fs::read_dir(&root)
            .with_context(|| format!("read VM share context root {}", root.display()))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .with_context(|| format!("enumerate VM share context root {}", root.display()))?;
        paths.sort();

        let mut stats = ShareContextReconcileStats::default();
        for path in paths {
            let registration = match validated_share_context_registration(&canonical_root, &path) {
                Ok(registration) => registration,
                Err(error) => {
                    stats.preserved_invalid += 1;
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "preserving unvalidated recipe VM share context during reconciliation"
                    );
                    continue;
                }
            };
            if registration.orchestrator_id != self.backend_id {
                stats.preserved_foreign += 1;
                continue;
            }
            match self.orch.get_vm(&registration.vm_id) {
                Ok(vm) => {
                    if vm.name != registration.vm_name {
                        stats.preserved_invalid += 1;
                        tracing::warn!(
                            vm_id = %registration.vm_id,
                            marker_name = %registration.vm_name,
                            provider_name = %vm.name,
                            "preserving recipe VM share context with mismatched live VM name"
                        );
                    } else {
                        stats.preserved_active += 1;
                    }
                }
                Err(VmError::NotFound(_)) => {
                    let revalidated = validated_share_context_registration(&canonical_root, &path)
                        .with_context(|| {
                            format!(
                                "revalidate orphaned VM share context before removal {}",
                                path.display()
                            )
                        })?;
                    if revalidated != registration {
                        anyhow::bail!(
                            "VM share context ownership changed during reconciliation: {}",
                            path.display()
                        );
                    }
                    match self.orch.get_vm(&registration.vm_id) {
                        Err(VmError::NotFound(_)) => {
                            std::fs::remove_dir_all(&path).with_context(|| {
                                format!("remove orphaned VM share context {}", path.display())
                            })?;
                            stats.removed += 1;
                        }
                        Ok(vm) if vm.name == registration.vm_name => {
                            stats.preserved_active += 1;
                        }
                        Ok(vm) => {
                            stats.preserved_invalid += 1;
                            tracing::warn!(
                                vm_id = %registration.vm_id,
                                marker_name = %registration.vm_name,
                                provider_name = %vm.name,
                                "preserving recipe VM share context because its owner reappeared with a different name"
                            );
                        }
                        Err(error) => {
                            stats.preserved_uncertain += 1;
                            tracing::warn!(
                                vm_id = %registration.vm_id,
                                orchestrator = %self.backend_id,
                                error = %error,
                                "preserving recipe VM share context because the final VM absence probe is uncertain"
                            );
                        }
                    }
                }
                Err(error) => {
                    stats.preserved_uncertain += 1;
                    tracing::warn!(
                        vm_id = %registration.vm_id,
                        orchestrator = %self.backend_id,
                        error = %error,
                        "preserving recipe VM share context because VM presence is uncertain"
                    );
                }
            }
        }
        Ok(stats)
    }

    /// Execute the build per
    /// [`specs/Project-VM-Recipes.md §"Build driver semantics"`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Project-VM-Recipes.md).
    pub fn build(
        &self,
        recipe: &Recipe,
        recipe_toml_bytes: &[u8],
        recipe_root: PathBuf,
        opts: BuildOptions,
        ah_self_digest: &str,
    ) -> anyhow::Result<BuildOutcome> {
        recipe.validate().map_err(|e| anyhow::anyhow!("invalid recipe: {e}"))?;
        if recipe_crosses_host_os(&self.platform, &recipe.base.family) {
            recipe
                .validate_cross_os_portability()
                .map_err(|e| anyhow::anyhow!("invalid cross-OS recipe: {e}"))?;
        }
        self.reconcile_vm_share_contexts()?;

        // 1. Resolve base image alias → digest.  For devcontainer
        // recipes we historically used the image string verbatim
        // because the VmOrchestrator was VM-only.  SC25 C3 added
        // `DockerOrchestrator` which knows how to look up an OCI
        // image digest via `docker inspect --format='{{.Id}}'`; we
        // try that first and fall back to the literal string when
        // either the orchestrator isn't a Docker one or the image
        // isn't materialised locally yet.
        let base_digest = if recipe.base.kind == BaseKind::Devcontainer {
            match ah_vm::backends::docker::DockerOrchestrator::detect() {
                Some(docker_orch) => match docker_orch.image_digest(&recipe.base.image) {
                    Ok(d) => d,
                    Err(_) => recipe.base.image.clone(),
                },
                None => recipe.base.image.clone(),
            }
        } else {
            match self.orch.image_digest(&recipe.base.image) {
                Ok(d) => d,
                Err(VmError::NotAvailable(_)) => {
                    // Fall back to the alias string itself for backends that
                    // don't expose a content digest (Lima, KubeVirt stub).
                    recipe.base.image.clone()
                }
                Err(e) => {
                    return Err(anyhow::anyhow!("image_digest({}): {e}", recipe.base.image));
                }
            }
        };

        let expr_context = ExprContext {
            platform: self.platform.clone(),
            family: recipe.base.family.clone(),
            arch: self.arch.clone(),
            backend: self.backend_id.clone(),
        };

        // Freeze both the dependency bytes and checkout/dirty carrier before
        // cache identity is observed. Later provider materialization reads the
        // frozen snapshot, never the live worktree.
        let source_plan = recipe
            .layer3_source
            .as_ref()
            .map(|_| capture_layer3_source_plan(recipe, &recipe_root))
            .transpose()
            .context("freeze dependency-first Layer-3 source plan")?;

        // 2. Compute cache key.
        let cache_inputs = CacheInputs {
            recipe,
            recipe_toml_bytes,
            base_image_digest: &base_digest,
            recipe_root: &recipe_root,
            ah_self_digest,
            arch: &self.arch,
            backend: &self.backend_id,
            expr_context: &expr_context,
        };
        let cache_scope = cache_scope_for_build_target(opts.target);
        let cache_key = compute_cache_key_for_scope_with_source_plan(
            &cache_inputs,
            cache_scope,
            source_plan.as_ref(),
        )?;
        // SC22 C1e: per-stage cache key chain. Cheap (sha256 of the
        // recipe metadata + cumulative per-stage hash); always
        // computed so it can flow through `BuildOutcome` even on
        // cache-hit fast paths.
        let stage_cache_keys = compute_per_stage_cache_keys_for_scope_with_source_plan(
            &cache_inputs,
            cache_scope,
            source_plan.as_ref(),
        )?;

        let immutable_layer3 = immutable_layer3_reference(recipe, opts.target);
        let allow_top_level_cache =
            immutable_layer3 || (!opts.no_cache && opts.from_stage.is_none());
        let cache_key_lock = if allow_top_level_cache {
            self.cache.as_ref().map(|cache| cache.lock_key(&cache_key)).transpose()?
        } else {
            None
        };

        // 3. Cache lookup.
        //
        // SC22 C1e: `--from-stage X` and `--no-cache` normally skip the
        // top-level image cache check. Dependency-only Layer-3 references are
        // the exception: their full cache key is the immutable provider name,
        // so reusing an existing record is mandatory to avoid overwriting it.
        if allow_top_level_cache {
            if let Some(cache) = &self.cache {
                if let Some(image_name) = cache.get(&cache_key)? {
                    let provider_artifact_exists = if immutable_layer3 {
                        match self.orch.image_exists(&image_name) {
                            Ok(true) => true,
                            Ok(false) => {
                                tracing::warn!(
                                    cache_key = %cache_key,
                                    image = %image_name,
                                    "ignoring stale dependency-only Layer-3 cache record because the provider artifact is absent"
                                );
                                // The key lock remains held while the canonical
                                // reference is rebuilt and the index is repaired.
                                false
                            }
                            Err(error) => {
                                return Err(anyhow::anyhow!(
                                    "probe cached immutable dependency-only Layer-3 provider reference '{}': {error}",
                                    image_name
                                ));
                            }
                        }
                    } else {
                        true
                    };
                    if provider_artifact_exists {
                        let image_size = self.image_size_for(&image_name);
                        self.write_cache_hit_report(
                            &cache_key,
                            &BuildReport {
                                schema_version: 1,
                                outcome: "cache-hit".to_string(),
                                image_name: image_name.clone(),
                                cache_key: cache_key.clone(),
                                cache_hit: true,
                                backend: self.backend_id.clone(),
                                arch: self.arch.clone(),
                                base_image: recipe.base.image.clone(),
                                base_image_digest: base_digest.clone(),
                                image_actual_size_bytes: image_size
                                    .and_then(|size| size.actual_bytes),
                                image_logical_size_bytes: image_size
                                    .and_then(|size| size.logical_bytes),
                                failure: None,
                                stages: Vec::new(),
                            },
                        );
                        return Ok(BuildOutcome {
                            image_name,
                            cache_key,
                            backend: self.backend_id.clone(),
                            arch: self.arch.clone(),
                            base_image: recipe.base.image.clone(),
                            base_image_digest: base_digest,
                            image_size,
                            cache_hit: true,
                            stages: Vec::new(),
                            stage_cache_keys,
                        });
                    }
                }
            }
        }
        let _cache_key_lock = cache_key_lock;

        // 3.5 SC11 — devcontainer recipes (`[base] kind = "devcontainer"`)
        // dispatch through the Docker build pipeline. This bypasses the
        // VmOrchestrator surface entirely: a devcontainer build is just
        // `docker build -t <output> <ctx>` against a generated Dockerfile
        // (or the recipe's sibling hand-authored Dockerfile when present).
        // See crates/ah-vm-recipe/src/docker.rs for the dispatch.
        if recipe.base.kind == BaseKind::Devcontainer {
            return self.build_devcontainer(DevcontainerBuildRequest {
                recipe,
                recipe_root,
                opts: &opts,
                cache_key,
                stage_cache_keys,
                base_image_digest: base_digest,
                source_plan: source_plan.as_ref(),
            });
        }

        // 4. Resolve image_pattern → working VM name.
        let requested_tag = opts
            .tag_override
            .clone()
            .or_else(|| recipe.output.tags.first().cloned())
            .unwrap_or_else(|| "latest".to_string());
        let tag = immutable_output_tag(recipe, opts.target, &requested_tag, &cache_key);
        let mut final_image_name = render_output_pattern(
            &recipe.recipe.output_image_pattern,
            &recipe.recipe.name,
            &recipe.base.family,
            &tag,
            &self.arch,
            recipe.base.flavor,
        );
        if opts.target == BuildTarget::Layer3ProjectImage
            && recipe.has_explicit_stage_groups()
            && !recipe.recipe.output_image_pattern.contains("{tag}")
        {
            final_image_name.push('-');
            final_image_name.push_str(&tag);
        }
        self.ensure_immutable_layer3_reference_available(recipe, opts.target, &final_image_name)?;
        let timestamp = chrono_like_timestamp();
        let working_vm_name = if recipe.recipe.output_image_pattern.contains("{tag}") {
            format!("{final_image_name}-build-{timestamp}")
        } else {
            format!(
                "{}-{}-build-{}",
                final_image_name,
                sanitize_name_component(&tag),
                timestamp,
            )
        };

        // Build the per-stage share specification by taking the union of
        // every `[[stage.share]]` (Lima requirement; harmless for Tart).
        // The mounted source is a materialized, VCS-bounded context rather
        // than the raw host checkout. This keeps VM/container recipes isolated
        // from host build artifacts and makes symlinked Git metadata portable
        // across host/guest OS boundaries.
        let execution_stages = selected_stages_for_build_target(recipe, opts.target);
        let share_context_root = self.work_dir.join("vm-share-contexts").join(&working_vm_name);
        let mut share_context_guard = execution_stages
            .iter()
            .any(|stage| !stage.shares.is_empty())
            .then(|| BuildShareContextCleanupGuard::claim(share_context_root.clone()))
            .transpose()?;
        let mut mounts: Vec<OwnedMount> = Vec::new();
        let mut seen_shares: std::collections::BTreeMap<String, (String, VmMountMode)> =
            std::collections::BTreeMap::new();
        let mut dependency_context_host = None;
        for stage in &execution_stages {
            for share in &stage.shares {
                let mode = vm_mount_mode_for_stage_share(&stage.name, share)?;
                if let Some((existing_host, existing_mode)) = seen_shares.get(&share.tag) {
                    if existing_host != &share.host || *existing_mode != mode {
                        return Err(anyhow::anyhow!(
                            "stage '{}': [[stage.share]] tag '{}' conflicts with an earlier \
                             share using host='{}' mode={:?}",
                            stage.name,
                            share.tag,
                            existing_host,
                            existing_mode
                        ));
                    }
                    continue;
                }
                let host = share_context_root.join(&share.tag);
                if recipe.layer3_source.as_ref().is_some_and(|source| source.share == share.tag) {
                    let plan = source_plan.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "validated dependency-first recipe has no frozen source plan"
                        )
                    })?;
                    materialize_layer3_dependency_context_from_plan(plan, &host).with_context(
                        || {
                            format!(
                                "stage '{}': materialize bounded dependency share '{}' from '{}'",
                                stage.name, share.tag, share.host
                            )
                        },
                    )?;
                    dependency_context_host = Some(host.clone());
                } else {
                    materialize_stage_share_context(recipe, &recipe_root, share, &host).map_err(
                        |error| {
                            anyhow::anyhow!(
                                "stage '{}': materialize share '{}' from '{}': {error}",
                                stage.name,
                                share.tag,
                                share.host
                            )
                        },
                    )?;
                }
                seen_shares.insert(share.tag.clone(), (share.host.clone(), mode));
                mounts.push(OwnedMount {
                    name: share.tag.clone(),
                    host_path: host,
                    guest_path: format!("/mnt/{}", share.tag),
                    mode,
                });
            }
        }

        // Plan and publish the bounded carrier before starting the VM so a
        // source mutation cannot race a long dependency warmup. The carrier
        // lives beside, not inside, the mounted dependency context and is
        // transferred to the guest only after the declared boundary.
        let checkout_seed_host = if build_materializes_checkout(recipe, opts.target) {
            let dependency_context_host = dependency_context_host.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "validated dependency-first recipe did not materialize its source share"
                )
            })?;
            let carrier = share_context_root.join(LAYER3_CHECKOUT_HOST_CARRIER);
            if carrier == *dependency_context_host {
                return Err(anyhow::anyhow!(
                    "[layer3_source].share conflicts with reserved internal carrier name '{}'",
                    LAYER3_CHECKOUT_HOST_CARRIER
                ));
            }
            let plan = source_plan.as_ref().ok_or_else(|| {
                anyhow::anyhow!("validated dependency-first recipe has no frozen source plan")
            })?;
            plan.materialize_frozen_checkout_carrier(&carrier)
                .context("materialize bounded Layer-3 checkout carrier for VM build")?;
            Some(carrier)
        } else {
            None
        };

        let mount_refs: Vec<VmMount> = mounts
            .iter()
            .map(|m| VmMount {
                name: m.name.as_str(),
                host_path: &m.host_path,
                guest_path: m.guest_path.as_str(),
                mode: m.mode,
            })
            .collect();

        let create_opts = VmCreateOptions {
            name: Some(working_vm_name.as_str()),
            image: recipe.base.image.as_str(),
            cpus: recipe.base.cpus,
            memory_mb: recipe.base.memory_mb,
            disk_gb: recipe.base.disk_gb,
            mounts: mount_refs,
            ssh_user: recipe.base.ssh_user.as_deref(),
            cloud_init: None,
        };

        // 5. Clone + boot the build VM.
        let vm_id = self
            .orch
            .create_vm_with_bootstrap_carrier_policy(
                &create_opts,
                recipe.base.bootstrap_carrier_policy,
            )
            .map_err(|e| anyhow::anyhow!("create_vm: {e}"))?;
        // Arm in-process VM cleanup immediately after creation. In particular,
        // a start failure must not strand either the VM or its mounted host
        // context.
        let mut cleanup_guard = BuildVmCleanupGuard::new(self.orch.as_ref(), vm_id.clone());
        let mut owned_context_registration = None;
        if let Some(context_guard) = share_context_guard.as_mut() {
            let ownership_token = context_guard.bind_to_vm(&self.backend_id, &vm_id)?;
            owned_context_registration =
                Some((context_guard.root().to_path_buf(), ownership_token));
            match self.orch.register_vm_owned_cleanup_path(
                &vm_id,
                context_guard.root(),
                &owned_context_registration.as_ref().expect("just set").1,
            ) {
                Ok(()) => context_guard.disarm(),
                Err(VmError::NotAvailable(_)) => {
                    tracing::debug!(
                        vm_id = %vm_id,
                        path = %context_guard.root().display(),
                        "VM provider does not persist owned host cleanup paths; retaining in-process cleanup"
                    );
                }
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "register VM-owned share context {}: {error}",
                        context_guard.root().display()
                    ));
                }
            }
        }
        let cleanup_watchdog = opts
            .cleanup_watchdog
            .as_ref()
            .map(|watchdog| {
                watchdog.spawn_for_vm(
                    &vm_id,
                    owned_context_registration
                        .as_ref()
                        .map(|(path, token)| (path.as_path(), token.as_str())),
                    &self.work_dir.join("cleanup-watchdogs"),
                )
            })
            .transpose()?;
        cleanup_guard.set_cleanup_watchdog(cleanup_watchdog);
        if let Some(watchdog) = cleanup_guard.cleanup_watchdog() {
            tracing::info!(
                vm_id = %vm_id,
                watchdog_pid = watchdog.pid(),
                "spawned build VM cleanup watchdog"
            );
        }
        self.orch.start_vm(&vm_id).map_err(|e| anyhow::anyhow!("start_vm: {e}"))?;

        if let (Some(source), Some(dependency_context)) = (
            recipe.layer3_source.as_ref(),
            dependency_context_host.as_ref(),
        ) {
            let warmup_stage = recipe
                .layer3_stages()
                .get(
                    recipe
                        .layer3_source_warmup_index()
                        .expect("validated dependency-first warmup stage"),
                )
                .expect("validated dependency-first warmup index");
            let source_user = warmup_stage
                .user
                .as_deref()
                .unwrap_or_else(|| platform_default_user(&self.platform));
            provision_vm_dependency_context(
                self.orch.as_ref(),
                &vm_id,
                dependency_context,
                source,
                source_user,
            )?;
        }

        // 6. Run stages.
        let host_copies = HostCopies::new(&self.work_dir)?;
        let mut stage_outcomes: Vec<StageOutcome> = Vec::new();
        let mut stage_reports: Vec<StageReport> = Vec::new();
        let from_stage_idx = opts
            .from_stage
            .as_ref()
            .and_then(|n| execution_stages.iter().position(|s| &s.name == n));

        let mut build_failed = false;
        for (idx, stage) in execution_stages.iter().enumerate() {
            // only_if gate
            let survives = match stage.only_if.as_deref() {
                None => true,
                Some(src) => Expr::parse(src)
                    .map_err(|e| anyhow::anyhow!("stage '{}': only_if: {e}", stage.name))?
                    .evaluate(&expr_context)
                    .map_err(|e| anyhow::anyhow!("stage '{}': only_if: {e}", stage.name))?,
            };
            if !survives {
                stage_outcomes.push(StageOutcome {
                    name: stage.name.clone(),
                    skipped: true,
                    duration_ms: 0,
                    exit_code: 0,
                });
                stage_reports.push(StageReport {
                    name: stage.name.clone(),
                    skipped: true,
                    duration_ms: 0,
                    exit_code: 0,
                    stdout_path: None,
                    stderr_path: None,
                });
                continue;
            }

            // Materialize host_file blobs (scp into per-stage tempdir).
            let tempdir = format!("/tmp/ah-vm-build-{}", stage.name);
            let mkdir = self
                .orch
                .exec(
                    &vm_id,
                    &["mkdir", "-p", tempdir.as_str()],
                    &ExecOptions::default(),
                )
                .map_err(|e| anyhow::anyhow!("stage '{}': mkdir tempdir: {e}", stage.name))?;
            if mkdir.exit_code != 0 {
                return Err(anyhow::anyhow!(
                    "stage '{}': mkdir tempdir failed: exit {}",
                    stage.name,
                    mkdir.exit_code
                ));
            }

            for hf in &stage.host_files {
                let Some(src) = resolve_host_file_source(&hf.source, &recipe_root, hf.optional)
                    .with_context(|| {
                        format!(
                            "stage '{}': resolve host_file source '{}'",
                            stage.name, hf.source
                        )
                    })?
                else {
                    continue;
                };
                let src = host_copies.copy(&recipe_root, &src).with_context(|| {
                    format!("stage '{}': host_file '{}'", stage.name, hf.source)
                })?;
                self.orch.copy_to_vm(&vm_id, &src, &hf.dest).map_err(|e| {
                    anyhow::anyhow!(
                        "stage '{}': copy host_file '{}' to '{}': {e}",
                        stage.name,
                        src.display(),
                        hf.dest
                    )
                })?;
                let chmod = self
                    .orch
                    .exec(
                        &vm_id,
                        &["chmod", hf.mode.as_str(), hf.dest.as_str()],
                        &ExecOptions::default(),
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "stage '{}': chmod host_file '{}' to mode '{}': {e}",
                            stage.name,
                            hf.dest,
                            hf.mode
                        )
                    })?;
                if chmod.exit_code != 0 {
                    return Err(anyhow::anyhow!(
                        "stage '{}': chmod host_file '{}' to mode '{}' failed: exit {}: {}",
                        stage.name,
                        hf.dest,
                        hf.mode,
                        chmod.exit_code,
                        String::from_utf8_lossy(&chmod.stderr).trim()
                    ));
                }
            }

            // Resolve secrets on the host. Build the env map.
            let mut env: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
            for (k, v) in &stage.env.0 {
                env.insert(k.as_str(), v.clone());
            }
            env.insert(
                STAGE_DEFINITION_IDENTITY_ENV,
                stage_definition_identity(stage),
            );
            for secret in &stage.secrets {
                let value = match (&secret.host_env, &secret.host_file) {
                    (Some(name), None) => match std::env::var(name) {
                        Ok(v) => Some(v),
                        Err(_) if secret.optional => None,
                        Err(_) => {
                            return Err(anyhow::anyhow!(
                                "stage '{}': secret {}: env ${name} unset",
                                stage.name,
                                secret.expose_as
                            ));
                        }
                    },
                    (None, Some(file)) => {
                        let path = resolve_env_path(file).ok_or_else(|| {
                            anyhow::anyhow!(
                                "stage '{}': secret {}: unresolved env in host_file '{}'",
                                stage.name,
                                secret.expose_as,
                                file
                            )
                        })?;
                        // Beneath the checkout and through no link; a relative
                        // path is taken from the recipe root.
                        let read = crate::outside::open_beneath(&recipe_root, &path).and_then(
                            |mut file| {
                                let mut text = String::new();
                                file.read_to_string(&mut text).map(|_| text)
                            },
                        );
                        match read {
                            Ok(v) => Some(v.trim_end().to_string()),
                            Err(_) if secret.optional => None,
                            Err(e) => {
                                return Err(anyhow::anyhow!(
                                    "stage '{}': secret {}: read {:?}: {e}",
                                    stage.name,
                                    secret.expose_as,
                                    path
                                ));
                            }
                        }
                    }
                    _ => {
                        return Err(anyhow::anyhow!(
                            "stage '{}': secret {} must specify exactly one source",
                            stage.name,
                            secret.expose_as
                        ));
                    }
                };
                if let Some(v) = value {
                    env.insert(secret.expose_as.as_str(), v);
                }
            }

            // Scp the stage action scripts + execute the effective
            // idempotence contract. Legacy stages keep the historical
            // `/tmp/.../script.sh` path so existing diagnostics and tests
            // remain stable.
            let stage_script_source = match source_plan.as_ref() {
                Some(plan)
                    if recipe.layer3_source_warmup_index().is_some_and(|last| {
                        recipe.layer3_stages()[..=last]
                            .iter()
                            .any(|candidate| candidate.name == stage.name)
                    }) =>
                {
                    StageScriptSource::FrozenDependency(plan)
                }
                Some(plan) => StageScriptSource::FrozenCheckout(plan),
                None => StageScriptSource::Live(&recipe_root, &host_copies),
            };
            let stage_scripts = materialize_stage_action_scripts(
                self.orch.as_ref(),
                &vm_id,
                stage,
                &tempdir,
                stage_script_source,
            )?;

            let user = stage
                .user
                .clone()
                .unwrap_or_else(|| platform_default_user(&self.platform).to_string());

            let env_borrowed: std::collections::HashMap<&str, &str> =
                env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let cwd = format!("/tmp/ah-vm-build-{}", stage.name);
            let exec_opts = ExecOptions {
                cwd: Some(cwd.as_str()),
                env: env_borrowed,
                user: Some(user.as_str()),
                timeout: stage_exec_timeout(stage.timeout_secs),
            };

            // SC22 C1e: per-stage cache invalidation marker. The
            // driver still re-runs every stage in sequence because the
            // VM is stateful — a stage cannot resume mid-way through a
            // boot — but `cache_invalidated` is now surfaced in stage
            // tracing so an operator running with `--verbose` can see
            // exactly which stages were invalidated by their
            // `--from-stage` boundary and which would have hit the
            // per-stage cache (once it lands). The matching key is in
            // `stage_cache_keys[idx]`.
            let cache_invalidated = match (&from_stage_idx, &opts.no_cache) {
                (_, true) => true,
                (Some(start), false) => idx >= *start,
                (None, false) => false,
            };
            if opts.verbose {
                let key_for_stage = stage_cache_keys
                    .iter()
                    .find(|(i, _)| *i == idx)
                    .map(|(_, k)| k.as_str())
                    .unwrap_or("<skipped-by-only_if>");
                tracing::info!(
                    stage = %stage.name,
                    cache_invalidated,
                    stage_cache_key = %key_for_stage,
                    "SC22 C1e: per-stage cache invalidation decision"
                );
            }

            let started = Instant::now();
            let outcome = run_stage_idempotence_contract(
                self.orch.as_ref(),
                &vm_id,
                stage,
                &stage_scripts,
                &exec_opts,
            )
            .map_err(|e| anyhow::anyhow!("stage '{}': exec: {e}", stage.name))?;
            let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

            // Surface stage stdout/stderr — both on failure (always
            // useful for debugging) and on success when verbose.
            // Without this, stage scripts are black boxes from the
            // operator's POV.
            let stdout = String::from_utf8_lossy(&outcome.stdout);
            let stderr = String::from_utf8_lossy(&outcome.stderr);
            if outcome.exit_code != 0 || opts.verbose {
                if !stdout.is_empty() {
                    tracing::info!(stage = %stage.name, stdout = %stdout, "stage stdout");
                }
                if !stderr.is_empty() {
                    tracing::info!(stage = %stage.name, stderr = %stderr, "stage stderr");
                }
            }
            let (stdout_path, stderr_path) =
                self.write_stage_streams(&cache_key, &stage.name, &outcome.stdout, &outcome.stderr);

            // Clean up host_file blobs + tempdir UNLESS we're keeping
            // the build VM around for post-mortem (so the operator
            // can re-run the materialized script + inspect blobs).
            if !(opts.keep_on_failure && outcome.exit_code != 0) {
                let _ = self.orch.exec(
                    &vm_id,
                    &["rm", "-rf", tempdir.as_str()],
                    &ExecOptions::default(),
                );
            }

            stage_outcomes.push(StageOutcome {
                name: stage.name.clone(),
                skipped: false,
                duration_ms,
                exit_code: outcome.exit_code,
            });
            stage_reports.push(StageReport {
                name: stage.name.clone(),
                skipped: false,
                duration_ms,
                exit_code: outcome.exit_code,
                stdout_path,
                stderr_path,
            });

            if outcome.exit_code == 0
                && recipe
                    .layer3_source
                    .as_ref()
                    .is_some_and(|source| source.warmup_through == stage.name)
            {
                let source = recipe.layer3_source.as_ref().expect("source boundary checked above");
                if let Some(carrier) = checkout_seed_host.as_ref() {
                    let source_user = stage
                        .user
                        .as_deref()
                        .unwrap_or_else(|| platform_default_user(&self.platform));
                    provision_vm_checkout_seed(
                        self.orch.as_ref(),
                        &vm_id,
                        carrier,
                        source,
                        source_user,
                    )?;
                }
            }

            if outcome.exit_code != 0 {
                build_failed = true;
                break;
            }
        }

        // 7. Optional finalize script.
        if !build_failed {
            if let Some(finalize_script) = &recipe.shutdown.finalize_script {
                let script_path = match source_plan.as_ref() {
                    Some(plan) => plan.frozen_checkout_file_path(Path::new(finalize_script))?,
                    None => {
                        let live = recipe_root.join(finalize_script);
                        // A missing script keeps the old skip; one that is
                        // there is copied through no link.
                        if std::fs::symlink_metadata(&live).is_ok() {
                            host_copies.copy(&recipe_root, &live)?
                        } else {
                            live
                        }
                    }
                };
                let dest_script = "/tmp/ah-vm-finalize.sh";
                if self.orch.copy_to_vm(&vm_id, &script_path, dest_script).is_ok() {
                    let user = recipe
                        .shutdown
                        .finalize_user
                        .clone()
                        .or_else(|| execution_stages.iter().rev().find_map(|s| s.user.clone()))
                        .unwrap_or_else(|| platform_default_user(&self.platform).to_string());
                    let env_map: std::collections::HashMap<&str, &str> =
                        std::collections::HashMap::new();
                    let _ = self.orch.exec(
                        &vm_id,
                        &[dest_script],
                        &ExecOptions {
                            cwd: None,
                            env: env_map,
                            user: Some(user.as_str()),
                            timeout: None,
                        },
                    );
                }
            }
        }

        if !build_failed {
            run_image_capture_hygiene(self.orch.as_ref(), &vm_id)?;
        }

        // 8. Shutdown + finalize.
        let shutdown_timeout = Duration::from_secs(recipe.shutdown.graceful_timeout_secs);
        let shutdown = stop_vm_for_recipe_shutdown(self.orch.as_ref(), &vm_id, shutdown_timeout)?;
        if matches!(shutdown, RecipeShutdown::ForcedAfterTimeout) && !build_failed {
            let failure =
                "graceful VM shutdown timed out; forced stop completed, refusing image capture"
                    .to_string();
            if !opts.keep_on_failure {
                if self.orch.delete_vm(&vm_id, true).is_ok() {
                    cleanup_guard.disarm();
                }
            } else {
                if let Some(watchdog) = cleanup_guard.cleanup_watchdog_mut() {
                    watchdog.retain_failed_vm().with_context(|| {
                        format!("{failure}; failed to retain build VM '{vm_id}'")
                    })?;
                }
                cleanup_guard.disarm();
                if let Some(context_guard) = share_context_guard.as_mut() {
                    context_guard.disarm();
                }
            }
            self.write_build_report(
                &cache_key,
                &BuildReport {
                    schema_version: 1,
                    outcome: "failed".to_string(),
                    image_name: final_image_name.clone(),
                    cache_key: cache_key.clone(),
                    cache_hit: false,
                    backend: self.backend_id.clone(),
                    arch: self.arch.clone(),
                    base_image: recipe.base.image.clone(),
                    base_image_digest: base_digest.clone(),
                    image_actual_size_bytes: None,
                    image_logical_size_bytes: None,
                    failure: Some(failure.clone()),
                    stages: stage_reports.clone(),
                },
            );
            return Err(anyhow::anyhow!(failure));
        }

        if build_failed {
            if !opts.keep_on_failure {
                if self.orch.delete_vm(&vm_id, true).is_ok() {
                    cleanup_guard.disarm();
                }
            } else {
                if let Some(watchdog) = cleanup_guard.cleanup_watchdog_mut() {
                    watchdog.retain_failed_vm().context(
                        "build failed; failed to create retained build VM watchdog sentinel",
                    )?;
                }
                cleanup_guard.disarm();
                if let Some(context_guard) = share_context_guard.as_mut() {
                    context_guard.disarm();
                }
            }
            self.write_build_report(
                &cache_key,
                &BuildReport {
                    schema_version: 1,
                    outcome: "failed".to_string(),
                    image_name: final_image_name.clone(),
                    cache_key: cache_key.clone(),
                    cache_hit: false,
                    backend: self.backend_id.clone(),
                    arch: self.arch.clone(),
                    base_image: recipe.base.image.clone(),
                    base_image_digest: base_digest.clone(),
                    image_actual_size_bytes: None,
                    image_logical_size_bytes: None,
                    failure: Some(
                        "build failed: see stage outcomes (last stage exit code != 0)".to_string(),
                    ),
                    stages: stage_reports,
                },
            );
            return Err(anyhow::anyhow!(
                "build failed: see stage outcomes (last stage exit code != 0)"
            ));
        }

        // Tag the stopped VM as the output image. Use the SC4 extension
        // method; backends that don't implement it return NotAvailable
        // and we fall back to leaving the VM under its working name.
        let (image_name, finalized_as_image) =
            match self.orch.finalize_as_image(&vm_id, &final_image_name) {
                Ok(name) => (name, true),
                Err(VmError::NotAvailable(_)) => (final_image_name.clone(), false),
                Err(e) => return Err(anyhow::anyhow!("finalize_as_image: {e}")),
            };

        // 9. Optionally produce a -running variant.
        if recipe.output.produce_running_variant {
            let suspended = format!("{}-running", image_name);
            let _ = self.orch.suspend_to_image(&image_name, &suspended);
        }

        if finalized_as_image {
            self.orch
                .delete_vm(&vm_id, true)
                .map_err(|error| anyhow::anyhow!("delete finalized build VM '{vm_id}': {error}"))?;
            cleanup_guard.disarm();
        } else {
            cleanup_guard.disarm();
            if let Some(context_guard) = share_context_guard.as_mut() {
                context_guard.disarm();
            }
            if let Some(watchdog) = cleanup_guard.cleanup_watchdog_mut() {
                watchdog.preserve_completed_vm();
            }
        }

        if let Some(context_guard) = share_context_guard.as_mut() {
            context_guard.cleanup().with_context(|| {
                format!(
                    "remove completed build share context {}",
                    context_guard.root().display()
                )
            })?;
        }

        // 10. Record in cache.
        if let Some(cache) = &self.cache {
            let _ = cache.put(&cache_key, &image_name);
        }

        let image_size = self.image_size_for(&image_name);
        self.write_build_report(
            &cache_key,
            &BuildReport {
                schema_version: 1,
                outcome: "built".to_string(),
                image_name: image_name.clone(),
                cache_key: cache_key.clone(),
                cache_hit: false,
                backend: self.backend_id.clone(),
                arch: self.arch.clone(),
                base_image: recipe.base.image.clone(),
                base_image_digest: base_digest.clone(),
                image_actual_size_bytes: image_size.and_then(|size| size.actual_bytes),
                image_logical_size_bytes: image_size.and_then(|size| size.logical_bytes),
                failure: None,
                stages: stage_reports,
            },
        );
        cleanup_guard.signal_normal_completion()?;
        Ok(BuildOutcome {
            image_name,
            cache_key,
            backend: self.backend_id.clone(),
            arch: self.arch.clone(),
            base_image: recipe.base.image.clone(),
            base_image_digest: base_digest,
            image_size,
            cache_hit: false,
            stages: stage_outcomes,
            stage_cache_keys,
        })
    }
}

impl<O: VmOrchestrator + ?Sized> RecipeDriver<O> {
    fn report_dir(&self, cache_key: &str) -> PathBuf {
        self.work_dir.join("build-reports").join(cache_key)
    }

    fn write_stage_streams(
        &self,
        cache_key: &str,
        stage_name: &str,
        stdout: &[u8],
        stderr: &[u8],
    ) -> (Option<String>, Option<String>) {
        let dir = self.report_dir(cache_key).join("stage-output");
        if let Err(error) = std::fs::create_dir_all(&dir) {
            tracing::warn!(
                path = %dir.display(),
                error = %error,
                "failed to create VM recipe stage-output report directory"
            );
            return (None, None);
        }
        let stage = sanitize_name_component(stage_name);
        let stdout_path = dir.join(format!("{stage}.stdout"));
        let stderr_path = dir.join(format!("{stage}.stderr"));
        let stdout_written = write_report_file(&stdout_path, stdout);
        let stderr_written = write_report_file(&stderr_path, stderr);
        (
            stdout_written.then(|| stdout_path.display().to_string()),
            stderr_written.then(|| stderr_path.display().to_string()),
        )
    }

    fn write_build_report(&self, cache_key: &str, report: &BuildReport) {
        let dir = self.report_dir(cache_key);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            tracing::warn!(
                path = %dir.display(),
                error = %error,
                "failed to create VM recipe build report directory"
            );
            return;
        }
        let bytes = match serde_json::to_vec_pretty(report) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(error = %error, "failed to serialize VM recipe build report");
                return;
            }
        };
        let report_path = dir.join("build-report.json");
        if !write_report_file(&report_path, &bytes) {
            return;
        }
        let latest_path = self.work_dir.join("build-report.json");
        let _ = write_report_file(&latest_path, &bytes);
    }

    fn write_cache_hit_report(&self, cache_key: &str, report: &BuildReport) {
        let bytes = match serde_json::to_vec_pretty(report) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(error = %error, "failed to serialize VM recipe cache-hit report");
                return;
            }
        };

        let report_path = self.report_dir(cache_key).join("build-report.json");
        if !report_path.exists() {
            if let Some(dir) = report_path.parent() {
                if let Err(error) = std::fs::create_dir_all(dir) {
                    tracing::warn!(
                        path = %dir.display(),
                        error = %error,
                        "failed to create VM recipe cache-hit report directory"
                    );
                    return;
                }
            }
            if !write_report_file(&report_path, &bytes) {
                return;
            }
        }

        let latest_path = self.work_dir.join("build-report.json");
        let _ = write_report_file(&latest_path, &bytes);
    }

    fn image_size_for(&self, image_name: &str) -> Option<VmImageSize> {
        match self.orch.image_size(image_name) {
            Ok(size) if !size.is_empty() => Some(size),
            Ok(_) | Err(VmError::NotAvailable(_)) | Err(VmError::NotFound(_)) => None,
            Err(error) => {
                tracing::debug!(
                    image = image_name,
                    error = %error,
                    "image size lookup failed"
                );
                None
            }
        }
    }
}

fn write_report_file(path: &Path, bytes: &[u8]) -> bool {
    match std::fs::write(path, bytes) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "failed to write VM recipe build report file"
            );
            false
        }
    }
}

impl<O: VmOrchestrator + ?Sized> RecipeDriver<O> {
    /// SC11 devcontainer build path. Generates a Dockerfile from the
    /// recipe (or reuses a sibling hand-authored Dockerfile) and
    /// shells out to `docker build`. Returns a [`BuildOutcome`]
    /// shaped identically to the VM path so callers can treat both
    /// the same way.
    ///
    /// When the host has no container runtime on PATH, the build is
    /// rendered (build context + Dockerfile materialised on disk)
    /// and reported as a single skipped stage — same disposition as
    /// the VmOrchestrator `NotAvailable` extension hooks. The image
    /// name carries the rendered tag so downstream tooling can still
    /// surface "what would have been built".
    fn build_devcontainer(
        &self,
        request: DevcontainerBuildRequest<'_>,
    ) -> anyhow::Result<BuildOutcome> {
        let DevcontainerBuildRequest {
            recipe,
            recipe_root,
            opts,
            cache_key,
            stage_cache_keys,
            base_image_digest,
            source_plan,
        } = request;
        let requested_tag = opts
            .tag_override
            .clone()
            .or_else(|| recipe.output.tags.first().cloned())
            .unwrap_or_else(|| "latest".to_string());
        let tag = immutable_output_tag(recipe, opts.target, &requested_tag, &cache_key);
        let image_name_base = render_output_pattern(
            &recipe.recipe.output_image_pattern,
            &recipe.recipe.name,
            &recipe.base.family,
            &tag,
            &self.arch,
            recipe.base.flavor,
        );
        let full_tag = format!("{image_name_base}:{tag}");
        let runtime_bin = ah_vm::backends::docker::DockerOrchestrator::detect()
            .map(|orch| orch.runtime_bin().to_string())
            .unwrap_or_else(|| "docker".to_string());

        if let Some(outcome) = self.recover_devcontainer_cache_hit_from_image_label(
            DevcontainerCacheRecovery {
                recipe,
                opts,
                cache_key: &cache_key,
                stage_cache_keys: stage_cache_keys.clone(),
                base_image_digest: &base_image_digest,
                full_tag: &full_tag,
            },
            |key, preferred_tag| {
                find_devcontainer_image_by_cache_key(&runtime_bin, key, preferred_tag)
            },
            |image_name| devcontainer_image_size_with_runtime(&runtime_bin, image_name),
        ) {
            return Ok(outcome);
        }

        self.ensure_immutable_layer3_reference_available(recipe, opts.target, &full_tag)?;

        let dc_opts = DockerBuildOptions {
            build_context_dir: Some(self.work_dir.join(format!("{}-ctx", recipe.recipe.name))),
            runtime_bin: Some(runtime_bin.clone()),
            render_only: false,
            build_args: std::collections::HashMap::new(),
            labels: std::collections::BTreeMap::from([(
                AGENT_HARBOR_CACHE_KEY_LABEL.to_string(),
                cache_key.clone(),
            )]),
            no_cache: opts.no_cache,
            build_log_path: None,
        };

        let scope = match opts.target {
            BuildTarget::Layer3ProjectImage => DockerBuildScope::Layer3,
            BuildTarget::FullGraph => DockerBuildScope::FullGraph,
        };
        let started = Instant::now();
        let outcome = build_devcontainer_image_with_source_plan(
            recipe,
            &recipe_root,
            &full_tag,
            &dc_opts,
            source_plan,
            scope,
        )
        .map_err(|e| anyhow::anyhow!("devcontainer build: {e}"))?;
        let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

        // Always surface the build_context path so the operator can
        // `docker build` it manually when the daemon isn't reachable
        // (failure mode documented in the SC11 task spec).
        if outcome.build_skipped {
            tracing::warn!(
                image = %full_tag,
                build_context = %outcome.build_context.display(),
                stderr = %outcome.build_stderr,
                "devcontainer build skipped (runtime unavailable); context materialised \
                 — run `docker build -t {} {}` to materialise the image manually",
                full_tag,
                outcome.build_context.display(),
            );
        } else {
            tracing::info!(
                image = %full_tag,
                build_context = %outcome.build_context.display(),
                "devcontainer build complete",
            );
        }
        if opts.verbose {
            tracing::info!(
                image = %full_tag,
                dockerfile = %outcome.dockerfile,
                "rendered devcontainer Dockerfile",
            );
        }

        let stages = vec![StageOutcome {
            name: if outcome.build_skipped {
                "docker-build-skipped"
            } else {
                "docker-build"
            }
            .to_string(),
            skipped: outcome.build_skipped,
            duration_ms,
            exit_code: 0,
        }];

        // Cache record (whether or not the build was actually executed
        // — the cache-key already factors in the recipe + base digest).
        if !outcome.build_skipped {
            if let Some(cache) = &self.cache {
                let _ = cache.put(&cache_key, &full_tag);
            }
        }

        let image_size = if outcome.build_skipped {
            None
        } else {
            devcontainer_image_size_with_runtime(&runtime_bin, &full_tag)
        };
        Ok(BuildOutcome {
            image_name: full_tag,
            cache_key,
            backend: "docker".to_string(),
            arch: self.arch.clone(),
            base_image: recipe.base.image.clone(),
            base_image_digest,
            image_size,
            cache_hit: false,
            stages,
            stage_cache_keys,
        })
    }

    fn recover_devcontainer_cache_hit_from_image_label<F, G>(
        &self,
        context: DevcontainerCacheRecovery<'_>,
        lookup: F,
        image_size_lookup: G,
    ) -> Option<BuildOutcome>
    where
        F: FnOnce(&str, Option<&str>) -> Option<String>,
        G: FnOnce(&str) -> Option<VmImageSize>,
    {
        if (context.opts.no_cache || context.opts.from_stage.is_some())
            && !immutable_layer3_reference(context.recipe, context.opts.target)
        {
            return None;
        }
        let image_name = lookup(context.cache_key, Some(context.full_tag))?;
        if immutable_layer3_reference(context.recipe, context.opts.target)
            && image_name != context.full_tag
        {
            tracing::warn!(
                cache_key = %context.cache_key,
                expected_image = %context.full_tag,
                observed_image = %image_name,
                "ignoring non-canonical dependency-only Layer-3 image with a matching cache label"
            );
            return None;
        }
        if let Some(cache) = &self.cache {
            if let Err(error) = cache.put(context.cache_key, &image_name) {
                tracing::warn!(
                    cache_key = %context.cache_key,
                    image = %image_name,
                    error = %error,
                    "failed to repair devcontainer cache index from OCI image label"
                );
            }
        }
        let image_size = image_size_lookup(&image_name);
        self.write_cache_hit_report(
            context.cache_key,
            &BuildReport {
                schema_version: 1,
                outcome: "cache-hit".to_string(),
                image_name: image_name.clone(),
                cache_key: context.cache_key.clone(),
                cache_hit: true,
                backend: "docker".to_string(),
                arch: self.arch.clone(),
                base_image: context.recipe.base.image.clone(),
                base_image_digest: context.base_image_digest.to_string(),
                image_actual_size_bytes: image_size.and_then(|size| size.actual_bytes),
                image_logical_size_bytes: image_size.and_then(|size| size.logical_bytes),
                failure: None,
                stages: Vec::new(),
            },
        );
        Some(BuildOutcome {
            image_name,
            cache_key: context.cache_key.clone(),
            backend: "docker".to_string(),
            arch: self.arch.clone(),
            base_image: context.recipe.base.image.clone(),
            base_image_digest: context.base_image_digest.to_string(),
            image_size,
            cache_hit: true,
            stages: Vec::new(),
            stage_cache_keys: context.stage_cache_keys,
        })
    }

    fn ensure_immutable_layer3_reference_available(
        &self,
        recipe: &Recipe,
        target: BuildTarget,
        image_name: &str,
    ) -> anyhow::Result<()> {
        if !immutable_layer3_reference(recipe, target) {
            return Ok(());
        }
        match self.orch.image_exists(image_name) {
            Ok(false) => Ok(()),
            Ok(true) => Err(anyhow::anyhow!(
                "immutable dependency-only Layer-3 provider reference '{}' already exists without a matching cache record; refusing to overwrite it",
                image_name
            )),
            Err(error) => Err(anyhow::anyhow!(
                "probe immutable dependency-only Layer-3 provider reference '{}': {error}",
                image_name
            )),
        }
    }
}

fn cache_scope_for_build_target(target: BuildTarget) -> CacheStageScope {
    match target {
        BuildTarget::Layer3ProjectImage => CacheStageScope::Layer3,
        BuildTarget::FullGraph => CacheStageScope::FullGraph,
    }
}

fn build_materializes_checkout(recipe: &Recipe, target: BuildTarget) -> bool {
    recipe.layer3_source.is_some()
        && (target == BuildTarget::FullGraph || !recipe.has_dependency_only_layer3())
}

fn immutable_layer3_reference(recipe: &Recipe, target: BuildTarget) -> bool {
    target == BuildTarget::Layer3ProjectImage && recipe.has_dependency_only_layer3()
}

fn immutable_output_tag(
    recipe: &Recipe,
    target: BuildTarget,
    requested_tag: &str,
    cache_key: &str,
) -> String {
    if !immutable_layer3_reference(recipe, target) {
        return requested_tag.to_string();
    }

    format!("layer3-{cache_key}")
}

fn selected_stages_for_build_target(recipe: &Recipe, target: BuildTarget) -> Vec<&Stage> {
    match target {
        BuildTarget::Layer3ProjectImage => recipe.layer3_stages().iter().collect(),
        BuildTarget::FullGraph => recipe.execution_stages(),
    }
}

fn devcontainer_image_size_with_runtime(
    runtime_bin: &str,
    image_name: &str,
) -> Option<VmImageSize> {
    let docker = ah_vm::backends::docker::DockerOrchestrator::with_runtime(runtime_bin);
    match docker.image_size(image_name) {
        Ok(size) if !size.is_empty() => Some(size),
        _ => None,
    }
}

fn render_output_pattern(
    pattern: &str,
    project: &str,
    family: &str,
    tag: &str,
    arch: &str,
    flavor: Option<BaseFlavor>,
) -> String {
    pattern
        .replace("{project}", project)
        .replace("{family}", family)
        .replace("{tag}", tag)
        .replace("{arch}", arch)
        .replace("{flavor}", flavor.map(base_flavor_tag).unwrap_or("unknown"))
}

fn base_flavor_tag(flavor: BaseFlavor) -> &'static str {
    match flavor {
        BaseFlavor::Nixos => "nixos",
        BaseFlavor::Ubuntu => "ubuntu",
        BaseFlavor::Hybrid => "hybrid",
    }
}

fn chrono_like_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{now}")
}

fn sanitize_name_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "untagged".to_string()
    } else {
        trimmed.to_string()
    }
}

fn platform_default_user(platform: &str) -> &'static str {
    match platform {
        "macos" => "admin",
        _ => "agent",
    }
}

fn stage_exec_timeout(timeout_secs: u64) -> Option<Duration> {
    match timeout_secs {
        0 => None,
        secs => Some(Duration::from_secs(secs)),
    }
}

fn provision_vm_dependency_context<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    host_context: &Path,
    source: &Layer3Source,
    user: &str,
) -> anyhow::Result<()> {
    run_source_provisioning_command(
        orch,
        vm_id,
        &["rm", "-rf", LAYER3_DEPENDENCY_GUEST_CONTEXT],
        None,
        "remove stale guest dependency context",
    )?;
    orch.copy_to_vm(vm_id, host_context, LAYER3_DEPENDENCY_GUEST_CONTEXT)
        .map_err(|error| anyhow::anyhow!("copy bounded dependency context to VM: {error}"))?;

    let result = (|| {
        run_source_provisioning_command(
            orch,
            vm_id,
            &["rm", "-rf", source.destination.as_str()],
            Some(user),
            "remove stale project destination before dependency provisioning",
        )?;
        run_source_provisioning_command(
            orch,
            vm_id,
            &["mkdir", "-p", source.destination.as_str()],
            Some(user),
            "create project destination for dependency provisioning",
        )?;
        let context_contents = format!("{LAYER3_DEPENDENCY_GUEST_CONTEXT}/.");
        run_source_provisioning_command(
            orch,
            vm_id,
            &[
                "cp",
                "-R",
                context_contents.as_str(),
                source.destination.as_str(),
            ],
            Some(user),
            "copy bounded dependency context into project destination",
        )
    })();

    let cleanup = run_source_provisioning_command(
        orch,
        vm_id,
        &["rm", "-rf", LAYER3_DEPENDENCY_GUEST_CONTEXT],
        None,
        "remove transferred guest dependency context",
    );
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(cleanup)) => Err(cleanup),
        (Err(error), Err(cleanup)) => Err(error.context(format!(
            "guest dependency-context cleanup also failed: {cleanup:#}"
        ))),
    }
}

fn provision_vm_checkout_seed<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    host_carrier: &Path,
    source: &Layer3Source,
    user: &str,
) -> anyhow::Result<()> {
    run_source_provisioning_command(
        orch,
        vm_id,
        &["rm", "-rf", LAYER3_CHECKOUT_GUEST_CARRIER],
        None,
        "remove stale guest checkout carrier",
    )?;
    orch.copy_to_vm(vm_id, host_carrier, LAYER3_CHECKOUT_GUEST_CARRIER)
        .map_err(|error| anyhow::anyhow!("copy bounded checkout carrier to VM: {error}"))?;

    let materializer = format!("{LAYER3_CHECKOUT_GUEST_CARRIER}/materialize.sh");
    let result = run_source_provisioning_command(
        orch,
        vm_id,
        &[
            "/bin/sh",
            materializer.as_str(),
            LAYER3_CHECKOUT_GUEST_CARRIER,
            source.destination.as_str(),
        ],
        Some(user),
        "materialize bounded checkout seed after dependency warmup",
    );
    let cleanup = run_source_provisioning_command(
        orch,
        vm_id,
        &["rm", "-rf", LAYER3_CHECKOUT_GUEST_CARRIER],
        None,
        "remove transferred guest checkout carrier",
    );
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(cleanup)) => Err(cleanup),
        (Err(error), Err(cleanup)) => Err(error.context(format!(
            "guest checkout-carrier cleanup also failed: {cleanup:#}"
        ))),
    }
}

fn run_source_provisioning_command<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    command: &[&str],
    user: Option<&str>,
    operation: &str,
) -> anyhow::Result<()> {
    let outcome = orch
        .exec(
            vm_id,
            command,
            &ExecOptions {
                cwd: None,
                env: std::collections::HashMap::new(),
                user,
                timeout: None,
            },
        )
        .map_err(|error| anyhow::anyhow!("{operation}: {error}"))?;
    if outcome.exit_code != 0 {
        return Err(anyhow::anyhow!(
            "{operation} failed with exit code {} (stdout: {}; stderr: {})",
            outcome.exit_code,
            String::from_utf8_lossy(&outcome.stdout).trim(),
            String::from_utf8_lossy(&outcome.stderr).trim(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecipeShutdown {
    Graceful,
    ForcedAfterTimeout,
}

fn stop_vm_for_recipe_shutdown<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    graceful_timeout: Duration,
) -> anyhow::Result<RecipeShutdown> {
    match orch.stop_vm_with_timeout(vm_id, false, Some(graceful_timeout)) {
        Ok(()) => Ok(RecipeShutdown::Graceful),
        Err(VmError::Timeout) => {
            tracing::warn!(
                vm_id = %vm_id,
                "graceful VM shutdown timed out; force-stopping and refusing image capture"
            );
            orch.stop_vm(vm_id, true).map_err(|error| {
                anyhow::anyhow!("force stop_vm after graceful timeout: {error}")
            })?;
            Ok(RecipeShutdown::ForcedAfterTimeout)
        }
        Err(error) => Err(anyhow::anyhow!("stop_vm: {error}")),
    }
}

fn run_image_capture_hygiene<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
) -> anyhow::Result<()> {
    let outcome = orch
        .exec(
            vm_id,
            &["/bin/sh", "-c", IMAGE_CAPTURE_HYGIENE_SCRIPT],
            &ExecOptions {
                cwd: None,
                env: std::collections::HashMap::new(),
                user: Some("root"),
                timeout: None,
            },
        )
        .map_err(|error| anyhow::anyhow!("image capture hygiene exec: {error}"))?;

    if outcome.exit_code != 0 {
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        let stderr = String::from_utf8_lossy(&outcome.stderr);
        return Err(anyhow::anyhow!(
            "image capture hygiene failed with exit code {} (stdout: {}; stderr: {})",
            outcome.exit_code,
            stdout.trim(),
            stderr.trim()
        ));
    }

    Ok(())
}

#[derive(Clone, Debug)]
struct MaterializedStageScripts {
    check: Option<String>,
    repair: String,
    verify: Option<String>,
}

#[derive(Clone, Copy)]
enum StageScriptSource<'a> {
    Live(&'a Path, &'a HostCopies),
    FrozenDependency(&'a Layer3SourcePlan),
    FrozenCheckout(&'a Layer3SourcePlan),
}

/// Private copies of the recipe-named host files and scripts, each taken
/// through a descriptor opened beneath the checkout without following links
/// ([`crate::outside::copy_beneath`]). `copy_to_vm` is handed these, never the
/// live path: a transport opens its path again, so a program of an earlier
/// stage that swaps a checkout path for a link could otherwise redirect a
/// later copy (`specs/Project-VM-Recipes.md` § "Secret + host-file hygiene").
/// The folder is private (0700) and removed with the build.
struct HostCopies {
    dir: tempfile::TempDir,
    next: std::sync::atomic::AtomicUsize,
}

impl HostCopies {
    fn new(work_dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(work_dir)
            .with_context(|| format!("create {}", work_dir.display()))?;
        let dir = tempfile::Builder::new()
            .prefix("host-copies-")
            .tempdir_in(work_dir)
            .with_context(|| format!("create a private folder in {}", work_dir.display()))?;
        Ok(Self {
            dir,
            next: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn copy(&self, recipe_root: &Path, source: &Path) -> anyhow::Result<PathBuf> {
        let index = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = source.file_name().unwrap_or(std::ffi::OsStr::new("blob"));
        let dest = self.dir.path().join(index.to_string()).join(name);
        crate::outside::copy_beneath(recipe_root, source, &dest)
            .with_context(|| format!("copy {}", source.display()))?;
        Ok(dest)
    }
}

fn materialize_stage_action_scripts<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    stage: &Stage,
    tempdir: &str,
    source: StageScriptSource<'_>,
) -> anyhow::Result<MaterializedStageScripts> {
    if !stage.has_explicit_idempotence() {
        let dest_script = format!("{tempdir}/script.sh");
        copy_stage_action_script(orch, vm_id, &stage.script, &dest_script, source)
            .map_err(|e| anyhow::anyhow!("stage '{}': scp script: {e}", stage.name))?;
        return Ok(MaterializedStageScripts {
            check: None,
            repair: dest_script,
            verify: None,
        });
    }

    let check = stage.check_script().map(|script| {
        let dest = format!("{tempdir}/check.sh");
        copy_stage_action_script(orch, vm_id, script, &dest, source)
            .map(|()| dest)
            .map_err(|e| anyhow::anyhow!("stage '{}': scp check script: {e}", stage.name))
    });
    let repair = {
        let dest = format!("{tempdir}/repair.sh");
        copy_stage_action_script(orch, vm_id, stage.repair_script(), &dest, source)
            .map(|()| dest)
            .map_err(|e| anyhow::anyhow!("stage '{}': scp repair script: {e}", stage.name))?
    };
    let verify = stage.verify_script().map(|script| {
        let dest = format!("{tempdir}/verify.sh");
        copy_stage_action_script(orch, vm_id, script, &dest, source)
            .map(|()| dest)
            .map_err(|e| anyhow::anyhow!("stage '{}': scp verify script: {e}", stage.name))
    });

    Ok(MaterializedStageScripts {
        check: check.transpose()?,
        repair,
        verify: verify.transpose()?,
    })
}

fn copy_stage_action_script<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    script: &str,
    dest_script: &str,
    source: StageScriptSource<'_>,
) -> anyhow::Result<()> {
    let script_path = match source {
        StageScriptSource::Live(recipe_root, copies) => {
            copies.copy(recipe_root, &recipe_root.join(script))?
        }
        StageScriptSource::FrozenDependency(plan) => {
            plan.frozen_dependency_file_path(std::path::Path::new(script))?
        }
        StageScriptSource::FrozenCheckout(plan) => {
            plan.frozen_checkout_file_path(std::path::Path::new(script))?
        }
    };
    orch.copy_to_vm(vm_id, &script_path, dest_script)?;
    let _ = orch.exec(
        vm_id,
        &["chmod", "+x", dest_script],
        &ExecOptions::default(),
    );
    Ok(())
}

fn run_stage_idempotence_contract<O: VmOrchestrator + ?Sized>(
    orch: &O,
    vm_id: &VmId,
    stage: &Stage,
    scripts: &MaterializedStageScripts,
    exec_opts: &ExecOptions<'_>,
) -> Result<ExecResult, VmError> {
    if !stage.has_explicit_idempotence() {
        return orch.exec(vm_id, &[scripts.repair.as_str()], exec_opts);
    }

    let mut combined = ExecResult {
        exit_code: 0,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };

    let mut needs_repair = true;
    if let Some(check) = &scripts.check {
        let check_result = orch.exec(vm_id, &[check.as_str()], exec_opts)?;
        needs_repair = check_result.exit_code != 0;
        append_exec_result(&mut combined, check_result);
    }

    if needs_repair {
        let repair_result = orch.exec(vm_id, &[scripts.repair.as_str()], exec_opts)?;
        let repair_exit = repair_result.exit_code;
        append_exec_result(&mut combined, repair_result);
        if repair_exit != 0 {
            combined.exit_code = repair_exit;
            return Ok(combined);
        }
    }

    if let Some(verify) = &scripts.verify {
        let verify_result = orch.exec(vm_id, &[verify.as_str()], exec_opts)?;
        let verify_exit = verify_result.exit_code;
        append_exec_result(&mut combined, verify_result);
        combined.exit_code = verify_exit;
    }

    Ok(combined)
}

fn append_exec_result(combined: &mut ExecResult, result: ExecResult) {
    combined.stdout.extend(result.stdout);
    combined.stderr.extend(result.stderr);
}

fn vm_mount_mode_for_stage_share(
    stage_name: &str,
    share: &StageShare,
) -> anyhow::Result<VmMountMode> {
    match share.mode.as_str() {
        "ro" => Ok(VmMountMode::ReadOnly),
        "rw" => Ok(VmMountMode::ReadWrite),
        other => Err(anyhow::anyhow!(
            "stage '{stage_name}': share mode '{other}' must be 'ro' or 'rw'"
        )),
    }
}

fn host_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "unknown"
    }
}

fn host_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "unknown"
    }
}

fn recipe_crosses_host_os(host_platform: &str, base_family: &str) -> bool {
    let guest_platform = if base_family.starts_with("macos-") {
        Some("macos")
    } else if base_family.starts_with("linux-") {
        Some("linux")
    } else if base_family.starts_with("windows-") {
        Some("windows")
    } else {
        None
    };
    guest_platform.is_some_and(|guest| guest != host_platform)
}

fn resolve_env_path(src: &str) -> Option<PathBuf> {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(end_rel) = src[i + 2..].find('}') {
                let var = &src[i + 2..i + 2 + end_rel];
                let val = std::env::var(var).ok()?;
                out.push_str(&val);
                i = i + 2 + end_rel + 1;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    if let Some(stripped) = out.strip_prefix('~') {
        if let Some(home) = std::env::var_os("HOME") {
            let mut buf = PathBuf::from(home);
            if let Some(rest) = stripped.strip_prefix('/') {
                buf.push(rest);
            }
            return Some(buf);
        }
    }
    Some(PathBuf::from(out))
}

fn build_cleanup_token() -> anyhow::Result<String> {
    use rand_core::{OsRng, RngCore};

    let mut bytes = [0_u8; 32];
    OsRng.try_fill_bytes(&mut bytes).map_err(|error| {
        anyhow::anyhow!("obtain OS randomness for VM cleanup ownership: {error}")
    })?;
    Ok(hex::encode(bytes))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ShareContextReconcileStats {
    removed: usize,
    preserved_active: usize,
    preserved_foreign: usize,
    preserved_invalid: usize,
    preserved_uncertain: usize,
}

fn validated_share_context_registration(
    canonical_root: &Path,
    path: &Path,
) -> anyhow::Result<ah_vm::VmOwnedCleanupRegistration> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspect VM share context {}", path.display()))?;
    if !metadata.file_type().is_dir() {
        anyhow::bail!(
            "VM share context is not a no-follow directory: {}",
            path.display()
        );
    }
    let canonical_path = path
        .canonicalize()
        .with_context(|| format!("canonicalize VM share context {}", path.display()))?;
    if canonical_path.parent() != Some(canonical_root) {
        anyhow::bail!(
            "VM share context is not a direct child of its exact root: {}",
            canonical_path.display()
        );
    }
    let basename = canonical_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("VM share context basename is not UTF-8")?;
    let marker_path = canonical_path.join(VM_OWNED_CLEANUP_MARKER_FILE);
    let marker = read_regular_file_no_follow(&marker_path)
        .with_context(|| format!("read VM share context marker {}", marker_path.display()))?;
    let registration = parse_vm_owned_cleanup_marker(&marker)
        .with_context(|| format!("parse VM share context marker {}", marker_path.display()))?;
    if registration.vm_name != basename {
        anyhow::bail!(
            "VM share context marker name '{}' does not match basename '{}': {}",
            registration.vm_name,
            basename,
            canonical_path.display()
        );
    }
    Ok(registration)
}

fn read_regular_file_no_follow(path: &Path) -> std::io::Result<String> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(std::io::Error::other("path is not a regular file"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("opened path is not a regular file"));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

struct BuildShareContextCleanupGuard {
    root: PathBuf,
    armed: bool,
}

impl BuildShareContextCleanupGuard {
    fn claim(root: PathBuf) -> anyhow::Result<Self> {
        let parent = root.parent().ok_or_else(|| {
            anyhow::anyhow!("VM share context root has no parent: {}", root.display())
        })?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create VM share context parent {}", parent.display()))?;
        std::fs::create_dir(&root).with_context(|| {
            format!("claim unique VM share context directory {}", root.display())
        })?;
        Ok(Self { root, armed: true })
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn bind_to_vm(&self, orchestrator_id: &str, vm_id: &str) -> anyhow::Result<String> {
        let ownership_token = build_cleanup_token()?;
        let marker_path = self.root.join(VM_OWNED_CLEANUP_MARKER_FILE);
        let mut marker = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&marker_path)
            .with_context(|| format!("create VM share context marker {}", marker_path.display()))?;
        let vm_name = self.root.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
            anyhow::anyhow!(
                "VM share context root has no UTF-8 build name: {}",
                self.root.display()
            )
        })?;
        marker
            .write_all(
                vm_owned_cleanup_marker(orchestrator_id, vm_id, vm_name, &ownership_token)
                    .as_bytes(),
            )
            .with_context(|| format!("write VM share context marker {}", marker_path.display()))?;
        marker
            .sync_all()
            .with_context(|| format!("sync VM share context marker {}", marker_path.display()))?;
        Ok(ownership_token)
    }

    fn cleanup(&mut self) -> std::io::Result<()> {
        if !self.armed {
            return Ok(());
        }
        match std::fs::symlink_metadata(&self.root) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                std::fs::remove_dir_all(&self.root)?;
            }
            Ok(_) => {
                return Err(std::io::Error::other(format!(
                    "refusing to recursively remove non-directory VM share context {}",
                    self.root.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.armed = false;
        Ok(())
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for BuildShareContextCleanupGuard {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            tracing::warn!(
                path = %self.root.display(),
                error = %error,
                "failed to remove VM share context during build unwind"
            );
        }
    }
}

#[derive(Clone, Debug)]
struct OwnedMount {
    name: String,
    host_path: PathBuf,
    guest_path: String,
    mode: VmMountMode,
}

struct BuildVmCleanupGuard<'a, O: VmOrchestrator + ?Sized> {
    orch: &'a O,
    vm_id: VmId,
    armed: bool,
    cleanup_watchdog: Option<SpawnedBuildVmCleanupWatchdog>,
}

impl<'a, O: VmOrchestrator + ?Sized> BuildVmCleanupGuard<'a, O> {
    fn new(orch: &'a O, vm_id: VmId) -> Self {
        Self {
            orch,
            vm_id,
            armed: true,
            cleanup_watchdog: None,
        }
    }

    fn set_cleanup_watchdog(&mut self, watchdog: Option<SpawnedBuildVmCleanupWatchdog>) {
        self.cleanup_watchdog = watchdog;
    }

    fn cleanup_watchdog(&self) -> Option<&SpawnedBuildVmCleanupWatchdog> {
        self.cleanup_watchdog.as_ref()
    }

    fn cleanup_watchdog_mut(&mut self) -> Option<&mut SpawnedBuildVmCleanupWatchdog> {
        self.cleanup_watchdog.as_mut()
    }

    fn signal_normal_completion(&mut self) -> anyhow::Result<()> {
        self.cleanup_watchdog
            .as_mut()
            .map(SpawnedBuildVmCleanupWatchdog::signal_normal_completion)
            .transpose()
            .map(|_| ())
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl<O: VmOrchestrator + ?Sized> Drop for BuildVmCleanupGuard<'_, O> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.orch.delete_vm(&self.vm_id, true);
        }
        // Struct fields are dropped after this method returns. The watchdog's
        // normal-completion marker is therefore published only after this
        // in-process deletion attempt has completed.
    }
}

// ---------------------------------------------------------------------------
// MockOrchestrator — records call sequence for driver smoke tests
// ---------------------------------------------------------------------------

/// Records the exact call sequence the driver issued against a
/// [`VmOrchestrator`]. Used by `tests/driver_dryrun.rs` and by
/// `crates/ah-cli/tests/vm_build_invokes_driver.rs`.
///
/// Unlike [`ah_vm::mock::MockVmOrchestrator`] (which is general-purpose), this
/// wrapper is laser-focused on the assertions SC4 needs: ordered method-name
/// sequence and "finalize_as_image was called once with the expected name".
pub struct MockOrchestrator {
    inner: ah_vm::mock::MockVmOrchestrator,
    extra_calls: Mutex<Vec<String>>,
    next_image_digest: Mutex<Option<String>>,
    missing_images: Mutex<BTreeSet<String>>,
    published_images: Mutex<BTreeSet<String>>,
    graceful_stop_timeouts_remaining: Mutex<usize>,
    graceful_stop_timeout_secs: Mutex<Vec<Option<u64>>>,
    stage_exec_timeout_secs: Mutex<Vec<Option<u64>>>,
    image_capture_hygiene_users: Mutex<Vec<String>>,
    materialized_mounts_at_create: Mutex<Vec<(PathBuf, bool, bool, bool)>>,
    bootstrap_carrier_policies: Mutex<Vec<BootstrapCarrierPolicy>>,
    create_vm_delay: Mutex<Option<Duration>>,
    transient_missing_vms: Mutex<BTreeSet<VmId>>,
    finalize_as_image_available: Mutex<bool>,
    exec_hook: Mutex<Option<MockExecHook>>,
    copied_host_file_bytes: Mutex<Vec<(String, Option<Vec<u8>>)>>,
}

/// A test's stand-in for a program running inside the VM: the mock calls it
/// with each command it executes, before recording it.
pub type MockExecHook = Box<dyn Fn(&[&str]) + Send + Sync>;

impl Default for MockOrchestrator {
    fn default() -> Self {
        Self::new()
    }
}

impl MockOrchestrator {
    /// Construct a fresh mock.
    pub fn new() -> Self {
        Self {
            inner: ah_vm::mock::MockVmOrchestrator::new(),
            extra_calls: Mutex::new(Vec::new()),
            next_image_digest: Mutex::new(Some("sha256:mock-base-image".to_string())),
            missing_images: Mutex::new(BTreeSet::new()),
            published_images: Mutex::new(BTreeSet::new()),
            graceful_stop_timeouts_remaining: Mutex::new(0),
            graceful_stop_timeout_secs: Mutex::new(Vec::new()),
            stage_exec_timeout_secs: Mutex::new(Vec::new()),
            image_capture_hygiene_users: Mutex::new(Vec::new()),
            materialized_mounts_at_create: Mutex::new(Vec::new()),
            bootstrap_carrier_policies: Mutex::new(Vec::new()),
            create_vm_delay: Mutex::new(None),
            transient_missing_vms: Mutex::new(BTreeSet::new()),
            finalize_as_image_available: Mutex::new(true),
            exec_hook: Mutex::new(None),
            copied_host_file_bytes: Mutex::new(Vec::new()),
        }
    }

    /// Run `hook` for every command the driver executes in a VM, as a program
    /// in an earlier stage would run: it may change the host while the build
    /// is under way.
    pub fn set_exec_hook(&self, hook: MockExecHook) {
        *self.exec_hook.lock().unwrap() = Some(hook);
    }

    /// The bytes each `copy_to_vm` delivered, read from the host path at the
    /// moment of the copy as a real transport would read it (`None` when the
    /// path could not be read), with the guest destination.
    pub fn copied_host_file_bytes(&self) -> Vec<(String, Option<Vec<u8>>)> {
        self.copied_host_file_bytes.lock().unwrap().clone()
    }

    fn is_dependency_addressed_layer3_reference(image: &str) -> bool {
        image.rsplit_once("layer3-").is_some_and(|(_, cache_key)| {
            cache_key.len() == 64
                && cache_key
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
    }

    /// Set the digest returned by `image_digest`.
    pub fn set_image_digest(&self, digest: &str) {
        *self.next_image_digest.lock().unwrap() = Some(digest.to_string());
    }

    /// Make `image_digest` report a missing provider image for `image`.
    pub fn mark_image_missing(&self, image: &str) {
        self.missing_images.lock().unwrap().insert(image.to_string());
    }

    /// Make an immutable provider image visible to `image_exists`.
    pub fn mark_image_available(&self, image: &str) {
        self.missing_images.lock().unwrap().remove(image);
        self.published_images.lock().unwrap().insert(image.to_string());
    }

    /// Make the next N graceful stop calls return [`VmError::Timeout`].
    pub fn timeout_next_graceful_stops(&self, count: usize) {
        *self.graceful_stop_timeouts_remaining.lock().unwrap() = count;
    }

    /// Return graceful stop timeout budgets passed by the recipe driver.
    pub fn graceful_stop_timeout_secs(&self) -> Vec<Option<u64>> {
        self.graceful_stop_timeout_secs.lock().unwrap().clone()
    }

    /// Return timeout budgets passed to actual stage-script exec calls.
    pub fn stage_exec_timeout_secs(&self) -> Vec<Option<u64>> {
        self.stage_exec_timeout_secs.lock().unwrap().clone()
    }

    /// Delay VM creation in tests that need concurrent cache misses to overlap.
    pub fn delay_create_vm(&self, delay: Duration) {
        *self.create_vm_delay.lock().unwrap() = Some(delay);
    }

    /// Return bootstrap-carrier policies selected for VM creation.
    pub fn bootstrap_carrier_policies(&self) -> Vec<BootstrapCarrierPolicy> {
        self.bootstrap_carrier_policies.lock().unwrap().clone()
    }

    /// Make the next provider lookup for `vm` report `NotFound`, then resume
    /// normal visibility. This exercises reconciliation's final absence probe.
    pub fn report_vm_missing_once(&self, vm: &VmId) {
        self.transient_missing_vms.lock().unwrap().insert(vm.clone());
    }

    /// Make image finalization report unsupported, leaving the build VM as output.
    pub fn disable_finalize_as_image(&self) {
        *self.finalize_as_image_available.lock().unwrap() = false;
    }

    /// Return the ordered list of method invocations (inner + SC4 extensions).
    pub fn calls(&self) -> Vec<String> {
        let mut out: Vec<String> = self.inner.calls().into_iter().map(|c| c.method).collect();
        out.extend(self.extra_calls.lock().unwrap().iter().cloned());
        out
    }

    /// Return host and guest paths from all `copy_to_vm` calls.
    ///
    /// This is a deterministic test-observation surface for consumers that
    /// need to verify recipe host-file lowering through the public driver.
    pub fn copied_host_files(&self) -> Vec<(PathBuf, String)> {
        self.inner
            .calls_for("copy_to_vm")
            .into_iter()
            .filter_map(|call| {
                Some((
                    PathBuf::from(call.args.get(1)?),
                    call.args.get(2)?.to_string(),
                ))
            })
            .collect()
    }

    /// Ordered call sequence in event order across both the inner mock and the
    /// SC4 extensions (`image_digest`, `finalize_as_image`, `suspend_to_image`).
    pub fn ordered_calls(&self) -> Vec<String> {
        // For driver tests we mostly care that finalize_as_image was the LAST
        // call after the inner sequence. Inner calls are already chronological;
        // we append SC4 extension calls (also chronological among themselves)
        // at the end. If a future test needs strict interleaving, we can
        // change this; for now SC4 extension calls only happen at the
        // beginning (image_digest) and end (finalize_as_image) of a build.
        self.calls()
    }
}

impl VmOrchestrator for MockOrchestrator {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        self.inner.supported_platforms()
    }
    fn is_available(&self) -> bool {
        self.inner.is_available()
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        self.inner.list_images()
    }
    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        self.inner.delete_image(image)
    }
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        if let Some(delay) = *self.create_vm_delay.lock().unwrap() {
            std::thread::sleep(delay);
        }
        self.materialized_mounts_at_create
            .lock()
            .unwrap()
            .extend(opts.mounts.iter().map(|mount| {
                (
                    mount.host_path.to_path_buf(),
                    mount.host_path.join("tracked.txt").is_file(),
                    mount.host_path.join(".git").exists(),
                    mount.host_path.join("source.txt").exists(),
                )
            }));
        self.inner.create_vm(opts)
    }
    fn create_vm_with_bootstrap_carrier_policy(
        &self,
        opts: &VmCreateOptions,
        policy: BootstrapCarrierPolicy,
    ) -> Result<VmId, VmError> {
        self.bootstrap_carrier_policies.lock().unwrap().push(policy);
        self.create_vm(opts)
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.inner.start_vm(vm)
    }
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let result = self.inner.stop_vm(vm, force);
        if !force {
            let mut remaining = self.graceful_stop_timeouts_remaining.lock().unwrap();
            if *remaining > 0 {
                *remaining -= 1;
                result?;
                return Err(VmError::Timeout);
            }
        }
        result
    }
    fn stop_vm_with_timeout(
        &self,
        vm: &VmId,
        force: bool,
        graceful_timeout: Option<Duration>,
    ) -> Result<(), VmError> {
        if !force {
            self.graceful_stop_timeout_secs
                .lock()
                .unwrap()
                .push(graceful_timeout.map(|value| value.as_secs()));
        }
        self.stop_vm(vm, force)
    }
    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.inner.delete_vm(vm, force)
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        if self.transient_missing_vms.lock().unwrap().remove(vm) {
            return Err(VmError::NotFound(vm.clone()));
        }
        self.inner.get_vm(vm)
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.inner.list_vms()
    }
    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        if let Some(hook) = self.exec_hook.lock().unwrap().as_ref() {
            hook(cmd);
        }
        let result = self.inner.exec(vm, cmd, opts);
        if result.is_ok() && cmd.len() == 1 && cmd[0].ends_with("/script.sh") {
            self.stage_exec_timeout_secs
                .lock()
                .unwrap()
                .push(opts.timeout.map(|value| value.as_secs()));
        }
        if result.is_ok()
            && cmd.len() == 3
            && cmd[0] == "/bin/sh"
            && cmd[1] == "-c"
            && cmd[2].contains("cloud-init clean --logs")
        {
            self.image_capture_hygiene_users
                .lock()
                .unwrap()
                .push(opts.user.unwrap_or("<default>").to_string());
        }
        result
    }
    fn copy_to_vm(
        &self,
        vm: &VmId,
        host_path: &std::path::Path,
        guest_path: &str,
    ) -> Result<(), VmError> {
        self.copied_host_file_bytes
            .lock()
            .unwrap()
            .push((guest_path.to_string(), std::fs::read(host_path).ok()));
        self.inner.copy_to_vm(vm, host_path, guest_path)
    }
    fn copy_from_vm(
        &self,
        vm: &VmId,
        guest_path: &str,
        host_path: &std::path::Path,
    ) -> Result<(), VmError> {
        self.inner.copy_from_vm(vm, guest_path, host_path)
    }
    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        self.inner.ssh_endpoint(vm)
    }
    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        self.inner.snapshot(vm, name)
    }
    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        self.inner.restore_snapshot(vm, snapshot)
    }
    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        self.inner.list_snapshots(vm)
    }
    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        self.extra_calls
            .lock()
            .unwrap()
            .push(format!("finalize_as_image:{vm}:{image_name}"));
        if !*self.finalize_as_image_available.lock().unwrap() {
            return Err(VmError::NotAvailable("mock image finalization"));
        }
        self.published_images.lock().unwrap().insert(image_name.to_string());
        Ok(image_name.to_string())
    }
    fn suspend_to_image(&self, base_image: &str, suspended_image: &str) -> Result<String, VmError> {
        self.extra_calls
            .lock()
            .unwrap()
            .push(format!("suspend_to_image:{base_image}:{suspended_image}"));
        Ok(suspended_image.to_string())
    }
    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        self.extra_calls.lock().unwrap().push(format!("image_digest:{image}"));
        if self.missing_images.lock().unwrap().contains(image) {
            return Err(VmError::NotFound(image.to_string()));
        }
        Ok(self
            .next_image_digest
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "sha256:mock-image".to_string()))
    }
    fn image_exists(&self, image: &str) -> Result<bool, VmError> {
        self.extra_calls.lock().unwrap().push(format!("image_exists:{image}"));
        if Self::is_dependency_addressed_layer3_reference(image) {
            return Ok(!self.missing_images.lock().unwrap().contains(image)
                && self.published_images.lock().unwrap().contains(image));
        }

        match self.image_digest(image) {
            Ok(_) => Ok(true),
            Err(VmError::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }
    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        self.extra_calls.lock().unwrap().push(format!("tag_image:{image}:{tag}"));
        self.inner.tag_image(image, tag)
    }
    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        self.inner.image_created_at(image)
    }
    fn image_size(&self, image: &str) -> Result<VmImageSize, VmError> {
        self.extra_calls.lock().unwrap().push(format!("image_size:{image}"));
        Ok(VmImageSize {
            actual_bytes: Some(4096),
            logical_bytes: Some(8192),
        })
    }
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

    fn write(p: &std::path::Path, content: &str) {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    fn test_log_path(label: &str) -> PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        std::env::temp_dir()
            .join("ah-vm-recipe-test-logs")
            .join(format!("{label}-{}-{now}.log", std::process::id()))
    }

    fn run_logged_driver_test(name: &str, test: impl FnOnce(&mut File) -> anyhow::Result<()>) {
        let log_path = test_log_path(name);
        let parent = log_path.parent().expect("test log has parent");
        std::fs::create_dir_all(parent).expect("create driver test log directory");
        let mut log = File::create(&log_path).expect("create driver test log");
        writeln!(log, "test={name}").expect("write driver test log header");
        match catch_unwind(AssertUnwindSafe(|| test(&mut log))) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                writeln!(log, "error={error:#}").ok();
                log.flush().ok();
                let bytes =
                    std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
                panic!(
                    "{error:#}; full test log: {} ({bytes} bytes)",
                    log_path.display()
                );
            }
            Err(payload) => {
                let message = driver_panic_message(payload.as_ref()).to_string();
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

    fn driver_panic_message(payload: &(dyn Any + Send)) -> &str {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload")
    }

    fn init_dependency_first_fixture(log: &mut File, root: &Path) -> anyhow::Result<Recipe> {
        write(&root.join("warmup.sh"), "#!/bin/sh\nexit 0\n");
        write(&root.join("finalize.sh"), "#!/bin/sh\nexit 0\n");
        write(&root.join("deps.lock"), "dependency-v1\n");
        write(&root.join("source.txt"), "must-not-enter-warmup\n");
        write(
            &root.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
            "# fixture dependency helper\n",
        );
        let init = Command::new("git").arg("init").arg(root).reliable_output()?;
        writeln!(
            log,
            "git init status={} stderr={}",
            init.status,
            String::from_utf8_lossy(&init.stderr)
        )?;
        anyhow::ensure!(
            init.status.success(),
            "initialize dependency-first fixture Git repository"
        );
        let add = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "add",
                "warmup.sh",
                "finalize.sh",
                "deps.lock",
                "source.txt",
                "scripts/dev-vm/stages/agent-harbor-project-common.sh",
            ])
            .reliable_output()?;
        anyhow::ensure!(add.status.success(), "stage dependency-first fixture files");
        let commit = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=AH test",
                "-c",
                "user.email=ah-test@example.invalid",
                "commit",
                "-m",
                "dependency fixture",
            ])
            .reliable_output()?;
        writeln!(
            log,
            "git commit status={} stderr={}",
            commit.status,
            String::from_utf8_lossy(&commit.stderr)
        )?;
        anyhow::ensure!(
            commit.status.success(),
            "commit dependency-first fixture files"
        );
        write(&root.join("target/debug/ah"), "host-ah-carrier\n");
        Recipe::from_str(
            r#"
[recipe]
name = "dependency-driver"
description = "dependency-first VM driver fixture"
output_image_pattern = "ah-{project}"

[base]
image = "ah-linux-ubuntu-base"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "warmup.sh"
user = "agent"
cache_key_inputs = [
  "deps.lock",
  "scripts/dev-vm/stages/agent-harbor-project-common.sh",
]

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[stage]]
name = "checkout-finalize"
script = "finalize.sh"
user = "agent"

[[stage.host_file]]
source = "target/debug/ah"
dest = "/tmp/ah-vm-build/host-ah"
mode = "0755"

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/home/agent/project"
warmup_through = "dependency-warmup"

[output]
tags = ["latest"]
"#,
        )
        .map_err(Into::into)
    }

    const TWO_STAGE_RECIPE: &str = r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "first"
script = "first.sh"
user = "admin"

[[stage]]
name = "second"
script = "second.sh"
user = "admin"

[output]
tags = ["latest"]
"#;

    const DEVCONTAINER_RECIPE: &str = r#"
[recipe]
name = "demo-dc"
description = "demo devcontainer"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "agent-harbor-nixos-devcontainer-base:latest"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "root"

[output]
tags = ["latest"]
"#;

    #[test]
    fn output_pattern_supports_base_flavor_placeholder() {
        let rendered = render_output_pattern(
            "agent-harbor-agents-base-{flavor}-{arch}",
            "agents",
            "linux-nixos-24.11",
            "latest",
            "x86_64",
            Some(BaseFlavor::Nixos),
        );
        assert_eq!(rendered, "agent-harbor-agents-base-nixos-x86_64");
    }

    #[test]
    fn dependency_first_vm_driver_transfers_only_bounded_context_before_warmup() {
        run_logged_driver_test("dependency-first-vm-order", |log| {
            let source = tempfile::tempdir()?;
            let root = source.path();
            let recipe = init_dependency_first_fixture(log, root)?;
            let mock = Arc::new(MockOrchestrator::new());
            let work_dir = tempfile::tempdir()?;
            let cache_dir = tempfile::tempdir()?;
            let driver: RecipeDriver<MockOrchestrator> =
                RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                    .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf())?);
            driver.build(
                &recipe,
                b"dependency-first driver fixture",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )?;

            let calls = mock.inner.calls();
            writeln!(log, "calls={calls:#?}")?;
            let position = |predicate: &dyn Fn(&ah_vm::mock::MethodCall) -> bool| {
                calls.iter().position(predicate).context("expected VM call is missing")
            };
            let dependency_copy = position(&|call| {
                call.method == "copy_to_vm"
                    && call.args.get(2).is_some_and(|path| path == LAYER3_DEPENDENCY_GUEST_CONTEXT)
            })?;
            let warmup = position(&|call| {
                call.method == "exec"
                    && call.args.get(1).is_some_and(|path| {
                        path.contains("dependency-warmup") && path.ends_with("/script.sh")
                    })
            })?;
            let carrier_copy = position(&|call| {
                call.method == "copy_to_vm"
                    && call.args.get(2).is_some_and(|path| path == LAYER3_CHECKOUT_GUEST_CARRIER)
            })?;
            let carrier_materialize = position(&|call| {
                call.method == "exec"
                    && call.args.get(1).is_some_and(|program| program == "/bin/sh")
                    && call.args.iter().any(|arg| arg.ends_with("/materialize.sh"))
            })?;
            let host_ah_copy = position(&|call| {
                call.method == "copy_to_vm"
                    && call.args.get(2).is_some_and(|path| path == "/tmp/ah-vm-build/host-ah")
            })?;
            anyhow::ensure!(
                dependency_copy < warmup
                    && warmup < carrier_copy
                    && carrier_copy < carrier_materialize
                    && carrier_materialize < host_ah_copy,
                "dependency-first VM command order is invalid"
            );
            for call in calls.iter().take(warmup) {
                if call.method == "copy_to_vm" {
                    anyhow::ensure!(
                        !call.args.iter().any(|arg| {
                            arg == &root.display().to_string()
                                || arg.ends_with("/source.txt")
                                || arg.ends_with("/target/debug/ah")
                                // The VM gets a private copy of the host
                                // file, so its destination identifies it.
                                || arg == "/tmp/ah-vm-build/host-ah"
                        }),
                        "full source or host ah entered pre-warmup context: {call:?}"
                    );
                }
            }
            let mounts = mock.materialized_mounts_at_create.lock().unwrap().clone();
            anyhow::ensure!(
                mounts.len() == 1,
                "expected one bounded dependency mount: {mounts:?}"
            );
            anyhow::ensure!(
                !mounts[0].2 && !mounts[0].3,
                "pre-warmup mount exposed Git metadata or undeclared source: {mounts:?}"
            );
            let contexts = work_dir.path().join("vm-share-contexts");
            let remaining =
                std::fs::read_dir(&contexts).map(|entries| entries.count()).unwrap_or(0);
            anyhow::ensure!(
                remaining == 0,
                "successful build left share contexts behind: {remaining}"
            );
            Ok(())
        });
    }

    #[test]
    fn dependency_only_layer3_vm_build_excludes_checkout_and_layer4() {
        run_logged_driver_test("dependency-only-layer3-vm-boundary", |log| {
            let source = tempfile::tempdir()?;
            let root = source.path();
            let mut recipe = init_dependency_first_fixture(log, root)?;
            let mut stages = std::mem::take(&mut recipe.stages);
            anyhow::ensure!(stages.len() == 2, "fixture stage count changed");
            for stage in &mut stages {
                let script = stage.script.clone();
                let action = || crate::schema::StageAction {
                    script: script.clone(),
                };
                stage.idempotence = crate::schema::StageIdempotence {
                    check: Some(action()),
                    repair: Some(action()),
                    verify: Some(action()),
                };
            }
            recipe.layer3.stages.push(stages.remove(0));
            recipe.layer4.stages = stages;
            recipe.validate().map_err(|error| anyhow::anyhow!(error))?;

            let mock = Arc::new(MockOrchestrator::new());
            let work_dir = tempfile::tempdir()?;
            let cache_dir = tempfile::tempdir()?;
            let driver: RecipeDriver<MockOrchestrator> =
                RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                    .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf())?);
            let outcome = driver.build(
                &recipe,
                b"explicit dependency-only driver fixture",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )?;

            let calls = mock.inner.calls();
            writeln!(log, "outcome={outcome:#?}\ncalls={calls:#?}")?;
            anyhow::ensure!(
                outcome.image_name.contains(&format!("layer3-{}", outcome.cache_key)),
                "Layer-3 image name was not content-addressed: {}",
                outcome.image_name
            );
            anyhow::ensure!(
                !calls.iter().any(|call| {
                    call.method == "copy_to_vm"
                        && call.args.get(2).is_some_and(|path| {
                            path == LAYER3_CHECKOUT_GUEST_CARRIER
                                || path == "/tmp/ah-vm-build/host-ah"
                        })
                }),
                "dependency-only Layer-3 build transferred checkout or Layer-4 host carrier"
            );
            anyhow::ensure!(
                !calls.iter().any(|call| {
                    call.method == "exec"
                        && call.args.iter().any(|arg| arg.contains("checkout-finalize"))
                }),
                "dependency-only Layer-3 build executed a Layer-4 stage"
            );

            std::fs::write(root.join("source.txt"), b"ordinary-source-v2\n")?;
            let source_only = driver.build(
                &recipe,
                b"explicit dependency-only driver fixture",
                root.to_path_buf(),
                BuildOptions {
                    no_cache: true,
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )?;
            let calls_after_source_only = mock.inner.calls();
            let provider_calls_after_source_only = mock.calls();
            writeln!(
                log,
                "source_only={source_only:#?}\ncalls_after_source_only={calls_after_source_only:#?}\nprovider_calls_after_source_only={provider_calls_after_source_only:#?}"
            )?;
            anyhow::ensure!(
                source_only.cache_hit
                    && source_only.cache_key == outcome.cache_key
                    && source_only.image_name == outcome.image_name,
                "source-only rebuild did not reuse the immutable dependency artifact"
            );
            anyhow::ensure!(
                provider_calls_after_source_only
                    .iter()
                    .filter(|call| call.as_str() == "create_vm")
                    .count()
                    == 1
                    && provider_calls_after_source_only
                        .iter()
                        .filter(|call| call.starts_with("finalize_as_image:"))
                        .count()
                        == 1,
                "source-only rebuild attempted to overwrite the immutable provider reference"
            );

            mock.mark_image_missing(&outcome.image_name);
            let rebuilt = driver.build(
                &recipe,
                b"explicit dependency-only driver fixture",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )?;
            let provider_calls_after_stale_cache = mock.calls();
            writeln!(
                log,
                "rebuilt={rebuilt:#?}\nprovider_calls_after_stale_cache={provider_calls_after_stale_cache:#?}"
            )?;
            anyhow::ensure!(
                !rebuilt.cache_hit
                    && rebuilt.cache_key == outcome.cache_key
                    && rebuilt.image_name == outcome.image_name,
                "a stale immutable cache record was not rebuilt at its canonical reference"
            );
            anyhow::ensure!(
                provider_calls_after_stale_cache
                    .iter()
                    .filter(|call| call.as_str() == "create_vm")
                    .count()
                    == 2
                    && provider_calls_after_stale_cache
                        .iter()
                        .filter(|call| call.starts_with("finalize_as_image:"))
                        .count()
                        == 2,
                "missing immutable provider artifact did not trigger exactly one rebuild"
            );

            mock.mark_image_available(&outcome.image_name);
            std::fs::remove_file(cache_dir.path().join("index.json"))?;
            let unindexed = driver
                .build(
                    &recipe,
                    b"explicit dependency-only driver fixture",
                    root.to_path_buf(),
                    BuildOptions::default(),
                    "sha256:test-ah",
                )
                .expect_err("an unindexed immutable provider reference must fail closed");
            writeln!(log, "unindexed_error={unindexed:#}")?;
            anyhow::ensure!(
                unindexed.to_string().contains("already exists without a matching cache record"),
                "cache-loss error did not identify the immutable provider conflict: {unindexed:#}"
            );
            let provider_calls_after_cache_loss = mock.calls();
            anyhow::ensure!(
                provider_calls_after_cache_loss
                    .iter()
                    .filter(|call| call.as_str() == "create_vm")
                    .count()
                    == 2
                    && provider_calls_after_cache_loss
                        .iter()
                        .filter(|call| call.starts_with("finalize_as_image:"))
                        .count()
                        == 2,
                "cache loss attempted to overwrite the immutable provider reference"
            );
            Ok(())
        });
    }

    #[test]
    fn dependency_first_vm_driver_cleans_context_and_skips_checkout_on_warmup_failure() {
        run_logged_driver_test("dependency-first-vm-warmup-failure", |log| {
            let source = tempfile::tempdir()?;
            let root = source.path();
            let recipe = init_dependency_first_fixture(log, root)?;
            let mock = Arc::new(MockOrchestrator::new());
            for _ in 0..7 {
                mock.inner.push_exec_response(ExecResult {
                    exit_code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
            mock.inner.push_exec_response(ExecResult {
                exit_code: 42,
                stdout: Vec::new(),
                stderr: b"warmup failed\n".to_vec(),
            });
            let work_dir = tempfile::tempdir()?;
            let cache_dir = tempfile::tempdir()?;
            let driver: RecipeDriver<MockOrchestrator> =
                RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                    .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf())?);
            let error = driver
                .build(
                    &recipe,
                    b"dependency-first driver failure fixture",
                    root.to_path_buf(),
                    BuildOptions::default(),
                    "sha256:test-ah",
                )
                .expect_err("injected dependency warmup failure must fail the build");
            let calls = mock.inner.calls();
            writeln!(log, "error={error:#}\ncalls={calls:#?}")?;
            let dependency_copy = calls
                .iter()
                .position(|call| {
                    call.method == "copy_to_vm"
                        && call
                            .args
                            .get(2)
                            .is_some_and(|path| path == LAYER3_DEPENDENCY_GUEST_CONTEXT)
                })
                .context("dependency context was not copied before warmup")?;
            let dependency_cleanup = calls
                .iter()
                .rposition(|call| {
                    call.method == "exec"
                        && call.args.get(1).is_some_and(|program| program == "rm")
                        && call
                            .args
                            .get(3)
                            .is_some_and(|path| path == LAYER3_DEPENDENCY_GUEST_CONTEXT)
                })
                .context("dependency context cleanup command is missing")?;
            anyhow::ensure!(
                dependency_copy < dependency_cleanup,
                "guest dependency context was not cleaned after transfer"
            );
            anyhow::ensure!(
                !calls.iter().any(|call| {
                    call.method == "copy_to_vm"
                        && call.args.get(2).is_some_and(|path| {
                            path == LAYER3_CHECKOUT_GUEST_CARRIER
                                || path == "/tmp/ah-vm-build/host-ah"
                        })
                }),
                "checkout carrier or host ah crossed the failed warmup boundary"
            );
            anyhow::ensure!(
                calls.iter().filter(|call| call.method == "delete_vm").count() == 1,
                "failed warmup must delete its temporary VM"
            );
            let contexts = work_dir.path().join("vm-share-contexts");
            let remaining =
                std::fs::read_dir(&contexts).map(|entries| entries.count()).unwrap_or(0);
            anyhow::ensure!(
                remaining == 0,
                "failed warmup left share contexts behind: {remaining}"
            );
            Ok(())
        });
    }

    #[test]
    fn driver_calls_orchestrator_in_spec_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        write(&root.join("second.sh"), "#!/bin/sh\necho second\n");

        let mock = Arc::new(MockOrchestrator::new());
        let cache_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf()).unwrap());

        let recipe = Recipe::from_str(TWO_STAGE_RECIPE).unwrap();
        let outcome = driver
            .build(
                &recipe,
                TWO_STAGE_RECIPE.as_bytes(),
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build");

        // Each stage runs, neither skipped.
        assert_eq!(outcome.stages.len(), 2);
        assert!(!outcome.stages[0].skipped);
        assert!(!outcome.stages[1].skipped);
        assert_eq!(outcome.stages[0].exit_code, 0);
        assert_eq!(outcome.stages[1].exit_code, 0);
        assert!(!outcome.cache_hit);
        assert!(!outcome.image_name.is_empty());
        assert_eq!(outcome.cache_key.len(), 64);

        // Sanity-check call ordering.
        let calls = mock.calls();
        let pos_image_digest = calls.iter().position(|c| c.starts_with("image_digest"));
        let pos_create = calls.iter().position(|c| c == "create_vm");
        let pos_start = calls.iter().position(|c| c == "start_vm");
        let pos_stop = calls.iter().position(|c| c == "stop_vm");
        let pos_finalize = calls.iter().position(|c| c.starts_with("finalize_as_image"));
        assert!(pos_image_digest.is_some(), "image_digest must be called");
        assert!(pos_create < pos_start, "create_vm < start_vm");
        assert!(pos_start < pos_stop, "start_vm < stop_vm");
        assert!(pos_stop < pos_finalize, "stop_vm < finalize_as_image");

        // Count execs where the only command word is the script path
        // (i.e. the actual stage-script invocation, not the chmod that
        // runs against the same path).
        let exec_calls = mock
            .inner
            .calls_for("exec")
            .into_iter()
            .filter(|c| {
                // c.args[0] is the VmId; the rest is the command + argv.
                c.args.len() == 2 && c.args[1].ends_with("/script.sh")
            })
            .count();
        assert_eq!(exec_calls, 2, "two stage script execs expected");

        let inner_calls = mock.inner.calls();
        let hygiene_pos = inner_calls.iter().position(|call| {
            call.method == "exec"
                && call.args.get(1).is_some_and(|arg| arg == "/bin/sh")
                && call.args.get(2).is_some_and(|arg| arg == "-c")
                && call.args.get(3).is_some_and(|arg| arg.contains("cloud-init clean --logs"))
        });
        let stop_pos = inner_calls.iter().position(|call| call.method == "stop_vm");
        assert!(
            hygiene_pos.is_some(),
            "successful VM builds must scrub cloud-init state before image capture: {inner_calls:?}"
        );
        assert!(
            hygiene_pos < stop_pos,
            "image hygiene must run before shutdown/finalize: {inner_calls:?}"
        );
        let hygiene_users = mock.image_capture_hygiene_users.lock().unwrap().clone();
        assert_eq!(
            hygiene_users,
            vec!["root".to_string()],
            "image hygiene needs root privileges to remove cloud-init state and per-boot SSH keys"
        );

        let delete_calls = mock.inner.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "successful builds must delete the transient build VM after finalizing the image"
        );
        assert!(
            delete_calls[0].args.iter().any(|arg| arg == "force=true"),
            "successful build VM cleanup should be forced because the image was already finalized: {delete_calls:?}"
        );
    }

    // The assertion compares the argument passed to `copy_to_vm` against a
    // path built with `PathBuf::join`, which yields OS-native separators.
    // The recipe TOML supplies the relative source as `scripts/dev-vm/...`
    // with forward slashes; on Linux/macOS that literal survives the join
    // and matches the expected form, but Windows PathBuf preserves whatever
    // separator style each component came in with, producing a mixed
    // `<tmp>\scripts/dev-vm/...` that trips the string equality check even
    // though the underlying file resolves correctly. Gate to the platforms
    // where the assertion is authoritative; the resolver itself continues
    // to run on Windows.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn driver_resolves_relative_stage_host_files_from_recipe_root() {
        let log_path = test_log_path("stage-host-files-recipe-root");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        let helper_rel = Path::new("scripts")
            .join("dev-vm")
            .join("stages")
            .join("agent-harbor-project-common.sh");
        let helper_abs = root.join(&helper_rel);
        write(&helper_abs, "#!/bin/sh\n");

        let recipe_toml = r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[[stage.host_file]]
source = "scripts/dev-vm/stages/agent-harbor-project-common.sh"
dest = "/tmp/ah-vm-build/helpers/project-common.sh"
mode = "0644"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(recipe_toml).unwrap();
        let mock = Arc::new(MockOrchestrator::new());
        let cache_dir = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf()).unwrap());

        driver
            .build(
                &recipe,
                recipe_toml.as_bytes(),
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build");

        let copy_calls = mock.inner.calls_for("copy_to_vm");
        write(
            &log_path,
            &format!(
                "recipe_root={}\nhelper_abs={}\ncopy_calls={copy_calls:#?}\n",
                root.display(),
                helper_abs.display()
            ),
        );
        let host_file_copy = copy_calls
            .iter()
            .find(|call| {
                call.args.get(2).is_some_and(|guest_path| {
                    guest_path == "/tmp/ah-vm-build/helpers/project-common.sh"
                })
            })
            .expect("host_file copy_to_vm call");
        assert_eq!(
            host_file_copy.args.get(1).map(String::as_str),
            Some(helper_abs.to_string_lossy().as_ref()),
            "relative stage.host_file sources must be copied from recipe_root, not the process cwd; diagnostic log: {}",
            log_path.display()
        );
        assert!(
            Path::new(&host_file_copy.args[1]).is_absolute(),
            "copy_to_vm should receive an absolute recipe-root path for relative host_file sources; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn driver_rejects_failed_host_file_chmod_before_executing_stage() {
        run_logged_driver_test("host-file-chmod-fails-closed", |log| {
            let source = tempfile::tempdir()?;
            let root = source.path();
            write(&root.join("stages/bootstrap.sh"), "#!/bin/sh\nexit 0\n");
            write(&root.join("private-carrier"), "private\n");
            let recipe_toml = r#"
[recipe]
name = "host-file-chmod"
description = "host file chmod regression fixture"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[[stage.host_file]]
source = "private-carrier"
dest = "/tmp/ah-vm-build/private-carrier"
mode = "0600"

[output]
tags = ["latest"]
"#;
            let recipe = Recipe::from_str(recipe_toml)?;
            let mock = Arc::new(MockOrchestrator::new());
            mock.inner.push_exec_response(ExecResult {
                exit_code: 0,
                stdout: Vec::new(),
                stderr: Vec::new(),
            });
            mock.inner.push_exec_response(ExecResult {
                exit_code: 73,
                stdout: Vec::new(),
                stderr: b"synthetic chmod denial\n".to_vec(),
            });
            let work_dir = tempfile::tempdir()?;
            let cache_dir = tempfile::tempdir()?;
            let driver: RecipeDriver<MockOrchestrator> =
                RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                    .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf())?);

            let error = driver
                .build(
                    &recipe,
                    recipe_toml.as_bytes(),
                    root.to_path_buf(),
                    BuildOptions::default(),
                    "sha256:test-ah",
                )
                .expect_err("a failed host-file chmod must abort the build");
            let calls = mock.inner.calls();
            writeln!(log, "error={error:#}\ncalls={calls:#?}")?;

            let message = format!("{error:#}");
            anyhow::ensure!(
                message.contains(
                    "stage 'bootstrap': chmod host_file '/tmp/ah-vm-build/private-carrier' to mode '0600' failed: exit 73: synthetic chmod denial"
                ),
                "driver did not preserve the chmod failure diagnostics: {message}"
            );
            anyhow::ensure!(
                calls.iter().any(|call| {
                    call.method == "exec"
                        && call.args.get(1).is_some_and(|arg| arg == "chmod")
                        && call.args.get(2).is_some_and(|arg| arg == "0600")
                        && call
                            .args
                            .get(3)
                            .is_some_and(|arg| arg == "/tmp/ah-vm-build/private-carrier")
                }),
                "driver did not attempt the required host-file chmod"
            );
            anyhow::ensure!(
                !calls.iter().any(|call| {
                    call.method == "copy_to_vm"
                        && call.args.get(2).is_some_and(|path| path.ends_with("/script.sh"))
                }),
                "driver copied the stage action after the host-file chmod failed"
            );
            anyhow::ensure!(
                !calls.iter().any(|call| {
                    call.method == "exec"
                        && call.args.len() == 2
                        && call.args[1].ends_with("/script.sh")
                }),
                "driver executed the stage after the host-file chmod failed"
            );
            Ok(())
        });
    }

    #[test]
    fn driver_executes_explicit_layer_stage_graph_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for script in [
            "l3-check.sh",
            "l3-repair.sh",
            "l3-verify.sh",
            "l4-check.sh",
            "l4-repair.sh",
            "l4-verify.sh",
        ] {
            write(&root.join("stages").join(script), "#!/bin/sh\nexit 0\n");
        }

        let recipe_toml = r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "project-image"
script = "stages/l3-repair.sh"
user = "agent"

[layer3.stage.idempotence.check]
script = "stages/l3-check.sh"

[layer3.stage.idempotence.repair]
script = "stages/l3-repair.sh"

[layer3.stage.idempotence.verify]
script = "stages/l3-verify.sh"

[[layer4.stage]]
name = "starting-point"
script = "stages/l4-repair.sh"
user = "agent"

[layer4.stage.idempotence.check]
script = "stages/l4-check.sh"

[layer4.stage.idempotence.repair]
script = "stages/l4-repair.sh"

[layer4.stage.idempotence.verify]
script = "stages/l4-verify.sh"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(recipe_toml).unwrap();
        let mock = Arc::new(MockOrchestrator::new());
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );

        let outcome = driver
            .build(
                &recipe,
                recipe_toml.as_bytes(),
                root.to_path_buf(),
                BuildOptions {
                    target: BuildTarget::FullGraph,
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect("build");
        assert_eq!(
            outcome.stages.iter().map(|stage| stage.name.as_str()).collect::<Vec<_>>(),
            vec!["project-image", "starting-point"]
        );

        let stage_execs = mock
            .inner
            .calls_for("exec")
            .into_iter()
            .filter_map(|call| call.args.get(1).cloned())
            .filter(|arg| {
                arg.ends_with("/check.sh")
                    || arg.ends_with("/repair.sh")
                    || arg.ends_with("/verify.sh")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            stage_execs,
            vec![
                "/tmp/ah-vm-build-project-image/check.sh",
                "/tmp/ah-vm-build-project-image/verify.sh",
                "/tmp/ah-vm-build-starting-point/check.sh",
                "/tmp/ah-vm-build-starting-point/verify.sh",
            ],
            "successful check should skip repair while preserving Layer-3 then Layer-4 order"
        );
    }

    #[test]
    fn idempotence_contract_repairs_after_failed_check_and_then_verifies() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "project-image"
script = "stages/repair.sh"
user = "agent"

[layer3.stage.idempotence.check]
script = "stages/check.sh"

[layer3.stage.idempotence.repair]
script = "stages/repair.sh"

[layer3.stage.idempotence.verify]
script = "stages/verify.sh"

[output]
tags = ["latest"]
"#,
        )
        .expect("recipe parses");
        let stage = recipe.layer3_stages().first().expect("stage").clone();

        let mock = MockOrchestrator::new();
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some("idempotence-test"),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create vm");
        mock.start_vm(&vm_id).expect("start vm");
        mock.inner.clear_calls();
        mock.inner.push_exec_response(ExecResult {
            exit_code: 1,
            stdout: b"check\n".to_vec(),
            stderr: Vec::new(),
        });
        mock.inner.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: b"repair\n".to_vec(),
            stderr: Vec::new(),
        });
        mock.inner.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: b"verify\n".to_vec(),
            stderr: Vec::new(),
        });

        let scripts = MaterializedStageScripts {
            check: Some("/tmp/ah-vm-build-project-image/check.sh".to_string()),
            repair: "/tmp/ah-vm-build-project-image/repair.sh".to_string(),
            verify: Some("/tmp/ah-vm-build-project-image/verify.sh".to_string()),
        };

        let result = run_stage_idempotence_contract(
            &mock,
            &vm_id,
            &stage,
            &scripts,
            &ExecOptions::default(),
        )
        .expect("run idempotence contract");

        assert_eq!(result.exit_code, 0);
        assert_eq!(
            String::from_utf8(result.stdout).unwrap(),
            "check\nrepair\nverify\n"
        );
        let stage_execs = mock
            .inner
            .calls_for("exec")
            .into_iter()
            .map(|call| call.args[1].clone())
            .collect::<Vec<_>>();
        assert_eq!(
            stage_execs,
            vec![
                "/tmp/ah-vm-build-project-image/check.sh",
                "/tmp/ah-vm-build-project-image/repair.sh",
                "/tmp/ah-vm-build-project-image/verify.sh",
            ],
            "failed check must run repair before verify"
        );
    }

    // The watchdog fixture is a shell script (`#!/bin/sh`) that the driver
    // invokes directly to record its VM id. Windows cannot execute a shell
    // script without a bundled interpreter (no chmod +x, no shebang
    // dispatch), so the recorder never writes its args file and the
    // assertion times out on an empty read. Gate to platforms where the
    // fixture can execute; the watchdog product code itself is
    // OS-agnostic and covered on those platforms.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn driver_arms_external_cleanup_watchdog_for_build_vm() {
        let log_path = test_log_path("build-vm-cleanup-watchdog");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        write(&root.join("second.sh"), "#!/bin/sh\necho second\n");

        let recorder = root.join("record-watchdog.sh");
        write(
            &recorder,
            "#!/bin/sh\nout=\"$1\"\nshift\nprintf '%s\\n' \"$@\" > \"$out.tmp\" && mv \"$out.tmp\" \"$out\"\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&recorder).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&recorder, perms).unwrap();
        }
        let args_file = root.join("watchdog-args.txt");

        let mock = Arc::new(MockOrchestrator::new());
        let cache_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf()).unwrap());
        let recipe = Recipe::from_str(TWO_STAGE_RECIPE).unwrap();
        let outcome = driver
            .build(
                &recipe,
                TWO_STAGE_RECIPE.as_bytes(),
                root.to_path_buf(),
                BuildOptions {
                    no_cache: true,
                    cleanup_watchdog: Some(BuildVmCleanupWatchdogCommand {
                        executable: recorder.clone(),
                        args_before_vm_id: vec![args_file.as_os_str().to_os_string()],
                        args_after_vm_id: vec![
                            OsString::from("--parent-pid"),
                            OsString::from("12345"),
                        ],
                    }),
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect("build");
        assert!(
            !outcome.cache_hit,
            "the watchdog regression needs a real VM build, not a cache hit"
        );

        let mut recorded = String::new();
        for _ in 0..250 {
            if let Ok(contents) = std::fs::read_to_string(&args_file) {
                if !contents.is_empty() {
                    recorded = contents;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let start_vm_id = mock.inner.calls_for("start_vm")[0].args[0].clone();
        write(
            &log_path,
            &format!("start_vm_id={start_vm_id}\nrecorded={recorded}\n"),
        );
        assert!(
            recorded.lines().any(|line| line == start_vm_id),
            "cleanup watchdog must be armed with the concrete build VM id; diagnostic log: {}",
            log_path.display()
        );
        assert!(
            recorded.lines().any(|line| line == "--parent-pid")
                && recorded.lines().any(|line| line == "12345"),
            "cleanup watchdog suffix args were not forwarded; diagnostic log: {}",
            log_path.display()
        );
        let args = recorded.lines().collect::<Vec<_>>();
        let retain_index = args
            .iter()
            .position(|arg| *arg == "--retain-file")
            .expect("watchdog must receive a retain sentinel path");
        assert!(
            !Path::new(args[retain_index + 1]).exists(),
            "successful builds must not create a retained-failure sentinel"
        );
        let token_index = args
            .iter()
            .position(|arg| *arg == "--watchdog-token")
            .expect("watchdog must receive an ownership token");
        let completion_index = args
            .iter()
            .position(|arg| *arg == "--completion-file")
            .expect("watchdog must receive a completion sentinel path");
        assert_eq!(
            std::fs::read_to_string(args[completion_index + 1])
                .expect("successful build completion sentinel"),
            vm_cleanup_watchdog_completion_marker(
                start_vm_id.as_str(),
                args[token_index + 1],
                false
            ),
            "successful finalized builds must authenticate normal watchdog completion"
        );

        let retained_mock = Arc::new(MockOrchestrator::new());
        retained_mock.disable_finalize_as_image();
        let retained_work_dir = tempfile::tempdir().unwrap();
        let retained_driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            retained_mock.clone(),
            retained_work_dir.path().to_path_buf(),
        );
        retained_driver
            .build(
                &recipe,
                TWO_STAGE_RECIPE.as_bytes(),
                root.to_path_buf(),
                BuildOptions {
                    no_cache: true,
                    cleanup_watchdog: Some(BuildVmCleanupWatchdogCommand {
                        executable: PathBuf::from("true"),
                        args_before_vm_id: Vec::new(),
                        args_after_vm_id: Vec::new(),
                    }),
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect("build with retained output VM");
        let retained_calls = retained_mock.calls();
        let output_vm = retained_mock
            .inner
            .list_vms()
            .expect("list output VMs")
            .into_iter()
            .next()
            .unwrap_or_else(|| {
                panic!(
                    "non-finalizing provider must retain its output VM; calls={retained_calls:?}"
                )
            });
        let completion_files =
            std::fs::read_dir(retained_work_dir.path().join("cleanup-watchdogs"))
                .expect("list retained-output completion markers")
                .map(|entry| entry.expect("completion marker entry").path())
                .filter(|path| path.extension().is_some_and(|extension| extension == "complete"))
                .collect::<Vec<_>>();
        assert_eq!(
            completion_files.len(),
            1,
            "a successful build must publish exactly one completion marker"
        );
        let completion = std::fs::read_to_string(&completion_files[0])
            .expect("retained-output completion sentinel");
        let token = completion
            .lines()
            .find_map(|line| line.strip_prefix("token="))
            .expect("completion marker ownership token");
        assert_eq!(
            completion,
            vm_cleanup_watchdog_completion_marker(&output_vm.id, token, true),
            "successful non-finalizing builds must stop the watchdog without deleting their output VM"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn keep_on_failure_arms_watchdog_then_writes_authenticated_retain_sentinel() {
        let log_path = test_log_path("build-vm-cleanup-watchdog-retain");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\nexit 23\n");
        let recorder = root.join("record-watchdog.sh");
        write(
            &recorder,
            "#!/bin/sh\nout=\"$1\"\nshift\nprintf '%s\\n' \"$@\" > \"$out.tmp\" && mv \"$out.tmp\" \"$out\"\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&recorder).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&recorder, perms).unwrap();
        }
        let args_file = root.join("watchdog-args.txt");
        let mock = Arc::new(MockOrchestrator::new());
        mock.inner.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
        mock.inner.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
        mock.inner.push_exec_response(ExecResult {
            exit_code: 23,
            stdout: Vec::new(),
            stderr: b"injected failure\n".to_vec(),
        });
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf()).with_cache(
                ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
            );
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();
        let error = driver
            .build(
                &recipe,
                b"keep failure recipe",
                root.to_path_buf(),
                BuildOptions {
                    keep_on_failure: true,
                    cleanup_watchdog: Some(BuildVmCleanupWatchdogCommand {
                        executable: recorder,
                        args_before_vm_id: vec![args_file.as_os_str().to_os_string()],
                        args_after_vm_id: vec![
                            OsString::from("--parent-pid"),
                            OsString::from("12345"),
                        ],
                    }),
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect_err("injected stage failure");
        // Pin WHICH failure this is. Without it, a build that died before
        // reaching `spawn_for_vm` -- including a watchdog spawn error, which
        // `build` propagates -- sails past here and then fails below with
        // "watchdog arguments were not recorded", i.e. a spawn defect
        // masquerading as a slow spawn. The two need different fixes, so the
        // test has to tell them apart.
        // This is the literal `RecipeDriver::build` produces once a stage has
        // run and reported a non-zero exit; every earlier failure -- including
        // `spawn_for_vm`'s "spawn build VM cleanup watchdog ..." -- carries a
        // different message.
        let error_text = format!("{error:#}");
        assert!(
            error_text.contains("build failed: see stage outcomes (last stage exit code != 0)"),
            "build must fail on the injected stage exit, not before arming the watchdog: {error_text}"
        );
        // The watchdog is a detached child that records its argv by writing a
        // file; nothing in production waits for it, so the test must. Its two
        // siblings in this file -- `driver_arms_external_cleanup_watchdog_for_build_vm`
        // and `cleanup_watchdog_spawns_outside_parent_process_group` -- already
        // poll this same contract for 5 s, having been raised from 1 s in
        // `36dc244c1` and `3075742a2` because one second was not enough for a
        // saturated runner to schedule the recorder. This third instance of the
        // pattern was left behind at 1 s, and the aarch64-darwin lane duly
        // failed here on 2026-09-20 after passing the same unchanged code on
        // 2026-09-19 -- the run burned its whole 1 s budget (FAIL [1.505s] for
        // a test whose only wait is this loop). The contract is "the watchdog
        // was armed with these arguments", never "within one second", so match
        // the siblings' window.
        const RECORD_POLL_INTERVAL: Duration = Duration::from_millis(20);
        const RECORD_POLL_ATTEMPTS: u32 = 250; // 5 s
        let mut recorded = String::new();
        for _ in 0..RECORD_POLL_ATTEMPTS {
            if let Ok(contents) = std::fs::read_to_string(&args_file) {
                if !contents.is_empty() {
                    recorded = contents;
                    break;
                }
            }
            std::thread::sleep(RECORD_POLL_INTERVAL);
        }
        assert!(
            !recorded.is_empty(),
            "watchdog arguments were not recorded in {} after {:?} (file present: {})",
            args_file.display(),
            RECORD_POLL_INTERVAL * RECORD_POLL_ATTEMPTS,
            args_file.exists()
        );
        let args = recorded.lines().collect::<Vec<_>>();
        let token_index = args.iter().position(|arg| *arg == "--watchdog-token").unwrap();
        let retain_index = args.iter().position(|arg| *arg == "--retain-file").unwrap();
        let completion_index = args.iter().position(|arg| *arg == "--completion-file").unwrap();
        let vm_id = mock.inner.list_vms().expect("list retained VMs")[0].id.clone();
        let token = args[token_index + 1];
        let retain_file = Path::new(args[retain_index + 1]);
        write(
            &log_path,
            &format!(
                "error={error:#}\nvm_id={vm_id}\ntoken={token}\nretain={}\n",
                retain_file.display()
            ),
        );
        assert_eq!(token.len(), 64);
        assert_eq!(
            std::fs::read_to_string(retain_file).expect("retain sentinel"),
            vm_cleanup_watchdog_retain_marker(&vm_id, token)
        );
        assert!(
            mock.get_vm(&vm_id).is_ok(),
            "intentional failure must retain VM"
        );
        assert!(
            !Path::new(args[completion_index + 1]).exists(),
            "retained failures must not publish normal completion"
        );
    }

    #[test]
    fn share_context_guard_removes_owned_root_during_panic_unwind() {
        let log_path = test_log_path("share-context-panic-cleanup");
        let temp = tempfile::tempdir().expect("temp work dir");
        let context = temp.path().join("vm-share-contexts").join("panic-build");
        let result = std::panic::catch_unwind({
            let context = context.clone();
            move || {
                let _guard = BuildShareContextCleanupGuard::claim(context.clone())
                    .expect("claim panic context");
                write(&context.join("workspaces/tracked.txt"), "tracked\n");
                panic!("injected build panic");
            }
        });
        write(
            &log_path,
            &format!(
                "panicked={}\ncontext={}\n",
                result.is_err(),
                context.display()
            ),
        );
        assert!(result.is_err(), "fixture must unwind");
        assert!(
            !context.exists(),
            "Drop must remove context during panic unwind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_watchdog_spawns_outside_parent_process_group() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let pgid_file = root.join("watchdog-pgid.txt");

        // `sh` + `ps` rather than a Perl one-liner: the test already needs
        // `ps` below, while Perl is absent from the dev shell and from the
        // persistent NixOS runners' PATH. `$$` is the watchdog process itself
        // (sh is its executable); the VM id arrives as `$2` and is ignored.
        let command = BuildVmCleanupWatchdogCommand {
            executable: PathBuf::from("sh"),
            args_before_vm_id: vec![
                OsString::from("-c"),
                OsString::from(r#"ps -o pgid= -p $$ > "$1.tmp" && mv "$1.tmp" "$1""#),
                OsString::from("watchdog-fixture"),
                pgid_file.as_os_str().to_os_string(),
            ],
            args_after_vm_id: Vec::new(),
        };
        let vm_id = "temporary-build-vm".to_string();
        let watchdog_root = root.join("watchdogs");
        let watchdog = command
            .spawn_for_vm(&vm_id, None, &watchdog_root)
            .expect("watchdog should spawn");

        let mut child_pgid = String::new();
        // A cold ephemeral runner may still be scheduling the fixture shell
        // after one second while the workspace suite is saturated. The
        // watchdog contract is about process-group isolation, not sub-second
        // startup, so allow the same five-second window used by other
        // process-tree regressions.
        for _ in 0..250 {
            if let Ok(contents) = std::fs::read_to_string(&pgid_file) {
                if !contents.trim().is_empty() {
                    child_pgid = contents;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !child_pgid.trim().is_empty(),
            "watchdog pid {} did not record its process group in {}",
            watchdog.pid(),
            pgid_file.display()
        );
        let parent_pgid_output = Command::new("ps")
            .args(["-o", "pgid=", "-p", &std::process::id().to_string()])
            .reliable_output()
            .expect("query parent process group");
        assert!(
            parent_pgid_output.status.success(),
            "ps failed while querying parent pgid"
        );
        let parent_pgid =
            String::from_utf8(parent_pgid_output.stdout).expect("parent pgid is utf8");

        assert_ne!(
            child_pgid.trim(),
            parent_pgid.trim(),
            "watchdog must not inherit the reviewer's process group; otherwise reviewer cancellation kills the cleanup backstop before it can delete temporary VMs"
        );
    }

    /// A build leaves no zombie of its build-VM cleanup watchdog.
    ///
    /// The watchdog is a separate process that runs through the build and
    /// exits once the build writes its completion file. The driver used to
    /// keep only its pid, so a long-lived caller (`ah agent start`
    /// materializing a starting point in-process) kept one zombie per build VM
    /// (`specs/Auto-Daemonization.md` -- "Reaping what a long-lived process
    /// spawns"). The stand-in behaves like the real watchdog: it runs until
    /// the completion file it was given exists. Nothing here waits for it;
    /// `ah_test_process_tree::children` reads `/proc` without `waitpid`.
    #[cfg(target_os = "linux")]
    #[test]
    fn build_reaps_its_cleanup_watchdog_after_signalling_completion() {
        use ah_test_process_tree::children::assert_reaped_within_budget;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        write(&root.join("second.sh"), "#!/bin/sh\necho second\n");
        let pid_file = root.join("watchdog-pid");
        let stand_in = root.join("watchdog-stand-in");
        ah_test_process_tree::write_executable(
            &stand_in,
            format!(
                "#!/bin/sh\necho $$ > '{pid}.tmp' && mv '{pid}.tmp' '{pid}'\n\
                 completion=\n\
                 while [ $# -gt 0 ]; do\n\
                 if [ \"$1\" = --completion-file ]; then completion=\"$2\"; fi\n\
                 shift\n\
                 done\n\
                 [ -n \"$completion\" ] || exit 2\n\
                 while [ ! -e \"$completion\" ]; do sleep 0.02; done\n\
                 exit 0\n",
                pid = pid_file.display()
            ),
        )
        .expect("write watchdog stand-in");

        let mock = Arc::new(MockOrchestrator::new());
        let work_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf()).unwrap());
        let recipe = Recipe::from_str(TWO_STAGE_RECIPE).unwrap();
        let outcome = driver
            .build(
                &recipe,
                TWO_STAGE_RECIPE.as_bytes(),
                root.to_path_buf(),
                BuildOptions {
                    no_cache: true,
                    cleanup_watchdog: Some(BuildVmCleanupWatchdogCommand {
                        executable: stand_in,
                        args_before_vm_id: Vec::new(),
                        args_after_vm_id: Vec::new(),
                    }),
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect("build");
        assert!(
            !outcome.cache_hit,
            "the watchdog regression needs a real VM build, not a cache hit"
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            let recorded = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if let Ok(pid) = recorded.trim().parse::<u32>() {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "the watchdog stand-in never started; dir {}",
                root.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let completion = std::fs::read_dir(work_dir.path().join("cleanup-watchdogs"))
            .expect("watchdog root")
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|ext| ext == "complete"));
        let log_path = test_log_path("build-vm-cleanup-watchdog-reaping");
        write(
            &log_path,
            &format!("watchdog_pid={pid}\nfixture_dir={}\n", root.display()),
        );
        assert!(
            completion,
            "a successful build must write the watchdog's completion file"
        );

        assert_reaped_within_budget(
            &[pid],
            &format!(
                "the build VM cleanup watchdog after the build (diagnostic log: {})",
                log_path.display()
            ),
        );
    }

    #[test]
    fn driver_passes_recipe_shutdown_timeout_to_orchestrator() {
        let log_path = test_log_path("recipe-shutdown-timeout");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );
        let recipe_toml = r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]

[shutdown]
graceful_timeout_secs = 137
"#;

        driver
            .build(
                &Recipe::from_str(recipe_toml).unwrap(),
                recipe_toml.as_bytes(),
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build");

        let observed = mock.graceful_stop_timeout_secs();
        write(
            &log_path,
            &format!("observed graceful stop timeouts: {observed:?}\n"),
        );
        assert_eq!(
            observed,
            vec![Some(137)],
            "recipe [shutdown].graceful_timeout_secs must reach the VM backend; diagnostic log: {}",
            log_path.display()
        );
    }

    fn assert_stage_exec_timeout(timeout_secs: Option<u64>, expected: Option<u64>, log_name: &str) {
        let log_path = test_log_path(log_name);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );
        let timeout_toml =
            timeout_secs.map_or_else(String::new, |secs| format!("timeout_secs = {secs}\n"));
        let recipe_toml = format!(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{{family}}-{{project}}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"
{timeout_toml}

[output]
tags = ["latest"]
"#
        );

        driver
            .build(
                &Recipe::from_str(&recipe_toml).unwrap(),
                recipe_toml.as_bytes(),
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build");

        let observed = mock.stage_exec_timeout_secs();
        write(
            &log_path,
            &format!("observed stage exec timeouts: {observed:?}\n"),
        );
        assert_eq!(
            observed,
            vec![expected],
            "recipe [[stage]].timeout_secs must reach the VM backend for lifecycle cleanup enforcement; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn driver_passes_default_stage_timeout_to_stage_exec() {
        assert_stage_exec_timeout(None, Some(1800), "recipe-stage-timeout-default");
    }

    #[test]
    fn driver_passes_nonzero_stage_timeout_to_stage_exec() {
        assert_stage_exec_timeout(Some(23), Some(23), "recipe-stage-timeout-nonzero");
    }

    #[test]
    fn driver_maps_zero_stage_timeout_to_unbounded_stage_exec() {
        assert_stage_exec_timeout(Some(0), None, "recipe-stage-timeout-zero");
    }

    #[test]
    fn image_capture_hygiene_failure_blocks_image_capture() {
        let log_path = test_log_path("image-capture-hygiene-failure");
        let mock = MockOrchestrator::new();
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some("hygiene-vm"),
                image: "ubuntu:22.04",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: Some("agent"),
                cloud_init: None,
            })
            .expect("mock VM should be created");
        mock.start_vm(&vm_id).expect("mock VM should start");
        mock.inner.push_exec_response(ExecResult {
            exit_code: 13,
            stdout: b"cleanup stdout\n".to_vec(),
            stderr: b"permission denied\n".to_vec(),
        });

        let error =
            run_image_capture_hygiene(&mock, &vm_id).expect_err("hygiene failure must block");
        write(
            &log_path,
            &format!(
                "error:\n{error:#}\n\ncalls:\n{:#?}\n",
                mock.inner.calls_for("exec")
            ),
        );
        let message = error.to_string();
        assert!(
            message.contains("image capture hygiene failed with exit code 13"),
            "unexpected error: {message}; diagnostic log: {}",
            log_path.display()
        );
        assert!(
            message.contains("permission denied"),
            "stderr should be included in diagnostics; error={message}; diagnostic log: {}",
            log_path.display()
        );
        let hygiene_users = mock.image_capture_hygiene_users.lock().unwrap().clone();
        assert_eq!(
            hygiene_users,
            vec!["root".to_string()],
            "hygiene must still run as root on failure; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn base_ssh_user_is_forwarded_to_vm_creation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );

        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"
ssh_user = "agent"
cpus = 6
memory_mb = 12288
disk_gb = 96

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();

        let outcome = driver
            .build(
                &recipe,
                b"recipe",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build with base ssh user");
        assert!(!outcome.cache_hit);

        let create = mock.inner.calls_for("create_vm").into_iter().next().expect("create_vm call");
        assert!(
            create.args.iter().any(|arg| arg == "ssh_user=agent"),
            "recipe [base].ssh_user must reach VmCreateOptions: {:?}",
            create.args
        );
        assert!(
            create.args.iter().any(|arg| arg == "cpus=6"),
            "recipe [base].cpus must reach VmCreateOptions: {:?}",
            create.args
        );
        assert!(
            create.args.iter().any(|arg| arg == "memory_mb=12288"),
            "recipe [base].memory_mb must reach VmCreateOptions: {:?}",
            create.args
        );
        assert!(
            create.args.iter().any(|arg| arg == "disk_gb=96"),
            "recipe [base].disk_gb must reach VmCreateOptions: {:?}",
            create.args
        );
    }

    #[test]
    fn driver_requires_bootstrap_carriers_unless_recipe_explicitly_selects_local_build_mode() {
        run_logged_driver_test("bootstrap-carrier-policy", |log| {
            let root = tempfile::tempdir()?;
            let mock = Arc::new(MockOrchestrator::new());

            for (name, policy_line) in [
                ("strict", ""),
                (
                    "local-build",
                    "bootstrap_carrier_policy = \"allow-missing-for-local-image-build\"",
                ),
            ] {
                let recipe_toml = format!(
                    r#"
[recipe]
name = "{name}"
description = "bootstrap policy wiring"
output_image_pattern = "ah-{{family}}-{{project}}-{{tag}}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"
{policy_line}

[output]
tags = ["{name}"]
"#
                );
                let recipe = Recipe::from_str(&recipe_toml)?;
                let work_dir = tempfile::tempdir()?;
                let cache_dir = tempfile::tempdir()?;
                let driver = RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                    .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf())?);
                driver.build(
                    &recipe,
                    recipe_toml.as_bytes(),
                    root.path().to_path_buf(),
                    BuildOptions::default(),
                    "sha256:test-ah",
                )?;
            }

            let observed = mock.bootstrap_carrier_policies();
            writeln!(log, "observed policies: {observed:?}")?;
            assert_eq!(
                observed,
                vec![
                    BootstrapCarrierPolicy::Required,
                    BootstrapCarrierPolicy::AllowMissingForLocalImageBuild,
                ],
                "default recipe VM creation must stay production-strict and only an explicit local image-build recipe may tolerate an absent carrier"
            );
            Ok(())
        });
    }

    #[test]
    fn graceful_shutdown_timeout_force_stops_without_finalizing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        mock.timeout_next_graceful_stops(1);
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf()).with_cache(
                ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
            );

        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();

        let error = driver
            .build(
                &recipe,
                b"recipe",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect_err("build must fail after forced shutdown to avoid dirty image capture");
        assert!(
            error.to_string().contains("refusing image capture"),
            "error should explain why image finalization was blocked: {error:#}"
        );

        let stop_calls = mock.inner.calls_for("stop_vm");
        assert_eq!(
            stop_calls.len(),
            2,
            "driver must retry shutdown with force=true after timeout: {stop_calls:?}"
        );
        assert!(
            stop_calls[0].args.iter().any(|arg| arg == "force=false"),
            "first stop should be graceful: {stop_calls:?}"
        );
        assert!(
            stop_calls[1].args.iter().any(|arg| arg == "force=true"),
            "second stop should be forced: {stop_calls:?}"
        );
        assert!(
            !mock
                .extra_calls
                .lock()
                .unwrap()
                .iter()
                .any(|call| call.starts_with("finalize_as_image:")),
            "forced shutdown must not be finalized as a reusable image"
        );
        let delete_calls = mock.inner.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "transient VM should still be cleaned up after forced shutdown: {delete_calls:?}"
        );

        let report_raw = std::fs::read_to_string(work_dir.path().join("build-report.json"))
            .expect("failed shutdown should write a build report");
        let report: serde_json::Value =
            serde_json::from_str(&report_raw).expect("build report should be valid JSON");
        assert_eq!(
            report["outcome"], "failed",
            "failed shutdown should be visible in the build report: {report_raw}"
        );
        let failure = report["failure"]
            .as_str()
            .expect("failed shutdown report should include a failure message");
        assert!(
            failure.contains("refusing image capture"),
            "build report should explain the dirty-image prevention: {report_raw}"
        );
    }

    #[test]
    fn driver_cleans_build_vm_when_stage_setup_fails() {
        let log_path = test_log_path("stage-setup-cleanup");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        std::process::Command::new("git")
            .arg("init")
            .arg(root)
            .reliable_output()
            .expect("git init");
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["add", "first.sh"])
            .reliable_output()
            .expect("git add");
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=AH Test",
                "-c",
                "user.email=ah-test@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "fixture",
            ])
            .reliable_output()
            .expect("git commit");

        let mock = Arc::new(MockOrchestrator::new());
        mock.inner.push_exec_response(ExecResult {
            exit_code: 12,
            stdout: b"mkdir stdout\n".to_vec(),
            stderr: b"mkdir failed\n".to_vec(),
        });
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf()).with_cache(
                ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
            );
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[[stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();

        let error = driver
            .build(
                &recipe,
                b"recipe",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect_err("stage setup failure should fail the build");
        write(
            &log_path,
            &format!("error:\n{error:#}\n\ncalls:\n{:#?}\n", mock.inner.calls()),
        );
        assert!(
            error.to_string().contains("mkdir tempdir failed"),
            "unexpected error: {error:#}; diagnostic log: {}",
            log_path.display()
        );

        let delete_calls = mock.inner.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "transient build VM must be cleaned up on early setup failure; diagnostic log: {}",
            log_path.display()
        );
        assert!(
            delete_calls[0].args.iter().any(|arg| arg == "force=true"),
            "cleanup must force-delete the already-started build VM: {delete_calls:?}; diagnostic log: {}",
            log_path.display()
        );
        let contexts = work_dir.path().join("vm-share-contexts");
        let remaining = std::fs::read_dir(&contexts).map(|entries| entries.count()).unwrap_or(0);
        assert_eq!(
            remaining,
            0,
            "failed builds must remove their per-build share context; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn driver_writes_build_report_on_stage_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        mock.inner.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
        mock.inner.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
        mock.inner.push_exec_response(ExecResult {
            exit_code: 23,
            stdout: b"stage stdout\n".to_vec(),
            stderr: b"stage stderr\n".to_vec(),
        });

        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf()).with_cache(
                ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
            );
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();

        let err = driver
            .build(
                &recipe,
                b"recipe",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect_err("stage failure should fail the build");
        assert!(
            err.to_string().contains("build failed"),
            "unexpected error: {err:#}"
        );

        let latest_report = work_dir.path().join("build-report.json");
        let report_bytes = std::fs::read(&latest_report)
            .unwrap_or_else(|error| panic!("read {}: {error}", latest_report.display()));
        let report: serde_json::Value =
            serde_json::from_slice(&report_bytes).expect("build report JSON");
        assert_eq!(report["outcome"], "failed");
        assert_eq!(report["cache_hit"], false);
        assert_eq!(report["stages"][0]["name"], "first");
        assert_eq!(report["stages"][0]["exit_code"], 23);

        let stdout_path = report["stages"][0]["stdout_path"].as_str().expect("stdout path");
        let stderr_path = report["stages"][0]["stderr_path"].as_str().expect("stderr path");
        assert_eq!(std::fs::read(stdout_path).unwrap(), b"stage stdout\n");
        assert_eq!(std::fs::read(stderr_path).unwrap(), b"stage stderr\n");

        let cache_key = report["cache_key"].as_str().expect("cache key");
        let keyed_report =
            work_dir.path().join("build-reports").join(cache_key).join("build-report.json");
        assert!(
            keyed_report.is_file(),
            "keyed build report should exist at {}",
            keyed_report.display()
        );
    }

    #[test]
    fn durable_share_context_reconciliation_preserves_active_and_collects_absent_owners() {
        let log_path = test_log_path("durable-share-context-reconciliation");
        let tmp = tempfile::tempdir().unwrap();
        let work_dir = tmp.path().join("work");
        let context_root = work_dir.join("vm-share-contexts");
        std::fs::create_dir_all(&context_root).unwrap();
        let mock = Arc::new(MockOrchestrator::new());
        let active_name = "retained-active-build";
        let active_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(active_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .unwrap();
        let create_context = |name: &str, orchestrator: &str, vm_id: &str, token_byte: char| {
            let path = context_root.join(name);
            std::fs::create_dir_all(path.join("workspaces")).unwrap();
            let token = token_byte.to_string().repeat(64);
            write(
                &path.join(VM_OWNED_CLEANUP_MARKER_FILE),
                &vm_owned_cleanup_marker(orchestrator, vm_id, name, &token),
            );
            path
        };
        let active = create_context(active_name, "mock", &active_id, 'a');
        let orphan = create_context("orphaned-build", "mock", "missing-vm", 'b');
        let foreign = create_context("foreign-build", "qemu", "missing-qemu-vm", 'c');
        let legacy = context_root.join("legacy-unmarked-build");
        std::fs::create_dir_all(legacy.join("workspaces")).unwrap();
        let reappeared_name = "reappeared-build";
        let reappeared_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(reappeared_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .unwrap();
        let reappeared = create_context(reappeared_name, "mock", &reappeared_id, 'e');
        mock.report_vm_missing_once(&reappeared_id);

        #[cfg(unix)]
        let forged = {
            use std::os::unix::fs::symlink;

            let path = context_root.join("forged-marker-build");
            std::fs::create_dir_all(path.join("workspaces")).unwrap();
            let outside_marker = tmp.path().join("outside-marker");
            write(
                &outside_marker,
                &vm_owned_cleanup_marker(
                    "mock",
                    "missing-forged-vm",
                    "forged-marker-build",
                    &"d".repeat(64),
                ),
            );
            symlink(&outside_marker, path.join(VM_OWNED_CLEANUP_MARKER_FILE)).unwrap();
            path
        };

        let driver = RecipeDriver::new(Arc::clone(&mock), work_dir);
        let first = driver.reconcile_vm_share_contexts().unwrap();
        assert_eq!(
            first.removed, 1,
            "only the valid absent owner is collectible"
        );
        assert_eq!(
            first.preserved_active, 2,
            "retained and concurrently reappeared VMs must preserve their contexts"
        );
        assert_eq!(
            first.preserved_foreign, 1,
            "another backend owns its context"
        );
        #[cfg(unix)]
        assert_eq!(
            first.preserved_invalid, 2,
            "legacy unmarked and symlink-marker contexts must be reported and preserved"
        );
        #[cfg(not(unix))]
        assert_eq!(
            first.preserved_invalid, 1,
            "legacy unmarked context must be reported and preserved"
        );
        assert!(active.is_dir());
        assert!(
            reappeared.is_dir(),
            "second presence probe must close the removal race"
        );
        assert!(!orphan.exists());
        assert!(foreign.is_dir());
        assert!(
            legacy.is_dir(),
            "legacy unmarked context must not be claimed or removed"
        );
        #[cfg(unix)]
        assert!(forged.is_dir());

        mock.delete_vm(&active_id, true).unwrap();
        let second = driver.reconcile_vm_share_contexts().unwrap();
        assert_eq!(
            second.removed, 1,
            "later VM deletion must make retained context collectible"
        );
        assert!(!active.exists());
        assert!(
            reappeared.is_dir(),
            "still-live reappeared VM context must remain"
        );
        assert!(
            foreign.is_dir(),
            "foreign-provider context must remain untouched"
        );
        #[cfg(unix)]
        assert!(
            forged.is_dir(),
            "invalid marker context must remain untouched"
        );
        write(
            &log_path,
            &format!(
                "active_vm={active_id}\nreappeared_vm={reappeared_id}\nfirst={first:?}\nsecond={second:?}\nforeign={}\nlegacy={}\n",
                foreign.display(),
                legacy.display()
            ),
        );
    }

    #[test]
    fn vm_stage_share_context_exists_during_create_and_is_removed_after_success() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("stage.sh"), "#!/bin/sh\necho stage\n");
        write(&root.join("tracked.txt"), "tracked\n");

        std::process::Command::new("git")
            .arg("init")
            .arg(root)
            .reliable_output()
            .expect("git init");
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["add", "stage.sh", "tracked.txt"])
            .reliable_output()
            .expect("git add");
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=AH Test",
                "-c",
                "user.email=ah-test@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "fixture",
            ])
            .reliable_output()
            .expect("git commit");

        let mock = Arc::new(MockOrchestrator::new());
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf()).with_cache(
                ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
            );

        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "stage"
script = "stage.sh"
user = "agent"

[[stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();

        let outcome = driver
            .build(
                &recipe,
                b"recipe",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build with materialized share");
        assert!(!outcome.cache_hit);

        let create = mock.inner.calls_for("create_vm").into_iter().next().expect("create_vm call");
        let mount = create
            .args
            .iter()
            .find_map(|arg| arg.strip_prefix("mount=workspaces:"))
            .expect("workspaces mount should be recorded");
        let (host_path, rest) = mount
            .split_once(":/mnt/workspaces:")
            .expect("mount record should include guest path");
        assert!(
            rest.ends_with("ReadOnly"),
            "share mode should remain read-only: {mount}"
        );
        assert_ne!(
            std::path::Path::new(host_path),
            root,
            "VM share must mount a materialized context, not the raw recipe root"
        );
        let observations = mock.materialized_mounts_at_create.lock().unwrap().clone();
        assert_eq!(
            observations.len(),
            1,
            "one share must be observed during create_vm"
        );
        assert_eq!(observations[0].0, std::path::Path::new(host_path));
        assert!(
            observations[0].1,
            "tracked files must exist while create_vm uses the share"
        );
        assert!(
            observations[0].2,
            "portable git metadata must exist while create_vm uses the share"
        );
        assert!(
            !std::path::Path::new(host_path).exists(),
            "successful builds must remove their per-build share context"
        );
    }

    #[test]
    fn second_build_hits_cache() {
        let log_path = test_log_path("second-build-cache-report");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        write(&root.join("second.sh"), "#!/bin/sh\necho second\n");

        let mock = Arc::new(MockOrchestrator::new());
        let cache_dir = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf()).unwrap());
        let recipe = Recipe::from_str(TWO_STAGE_RECIPE).unwrap();

        let first = driver
            .build(
                &recipe,
                TWO_STAGE_RECIPE.as_bytes(),
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .unwrap();
        assert!(!first.cache_hit);

        let second = driver
            .build(
                &recipe,
                TWO_STAGE_RECIPE.as_bytes(),
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .unwrap();
        assert!(second.cache_hit, "second invocation must hit the cache");
        assert_eq!(first.cache_key, second.cache_key);

        let keyed_report_path = work_dir
            .path()
            .join("build-reports")
            .join(&first.cache_key)
            .join("build-report.json");
        let latest_report_path = work_dir.path().join("build-report.json");
        let keyed_report_raw =
            std::fs::read_to_string(&keyed_report_path).expect("keyed report should exist");
        let latest_report_raw =
            std::fs::read_to_string(&latest_report_path).expect("latest report should exist");
        write(
            &log_path,
            &format!(
                "keyed_report_path={}\nlatest_report_path={}\nkeyed_report={}\nlatest_report={}\n",
                keyed_report_path.display(),
                latest_report_path.display(),
                keyed_report_raw,
                latest_report_raw
            ),
        );
        let keyed_report: serde_json::Value =
            serde_json::from_str(&keyed_report_raw).expect("keyed report JSON");
        let latest_report: serde_json::Value =
            serde_json::from_str(&latest_report_raw).expect("latest report JSON");
        assert_eq!(
            keyed_report["outcome"],
            "built",
            "cache-hit run must not overwrite canonical build provenance; diagnostic log: {}",
            log_path.display()
        );
        assert_eq!(
            latest_report["outcome"],
            "cache-hit",
            "latest report should describe the most recent invocation; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn devcontainer_label_recovery_repairs_cache_index_and_reports_hit() {
        let log_path = test_log_path("devcontainer-label-cache-recovery");
        let recipe = Recipe::from_str(DEVCONTAINER_RECIPE).unwrap();
        let mock = Arc::new(MockOrchestrator::new());
        let cache_dir = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let driver: RecipeDriver<MockOrchestrator> =
            RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf()).unwrap());
        let cache_key = "cache-key-123".to_string();
        let recovered_image = "demo-dc:startingpoint-abc123";

        let outcome = driver.recover_devcontainer_cache_hit_from_image_label(
            DevcontainerCacheRecovery {
                recipe: &recipe,
                opts: &BuildOptions::default(),
                cache_key: &cache_key,
                stage_cache_keys: vec![(0, "stage-key-123".to_string())],
                base_image_digest: "sha256:test-base",
                full_tag: recovered_image,
            },
            |observed_key, preferred_tag| {
                assert_eq!(observed_key, "cache-key-123");
                assert_eq!(preferred_tag, Some(recovered_image));
                Some(recovered_image.to_string())
            },
            |_| {
                Some(VmImageSize {
                    actual_bytes: Some(4096),
                    logical_bytes: Some(8192),
                })
            },
        );
        let repaired_cache = ImageCache::open_at(cache_dir.path().to_path_buf())
            .unwrap()
            .get(&cache_key)
            .unwrap();
        let latest_report_path = work_dir.path().join("build-report.json");
        let latest_report_raw = std::fs::read_to_string(&latest_report_path).unwrap_or_default();
        write(
            &log_path,
            &format!(
                "outcome={outcome:?}\nrepaired_cache={repaired_cache:?}\nlatest_report={latest_report_raw}\nmock_calls={:?}\n",
                mock.calls()
            ),
        );

        let outcome = outcome.unwrap_or_else(|| {
            panic!(
                "labeled devcontainer image should be recovered as a cache hit; diagnostic log: {}",
                log_path.display()
            )
        });
        assert!(outcome.cache_hit, "diagnostic log: {}", log_path.display());
        assert_eq!(outcome.image_name, recovered_image);
        assert_eq!(outcome.stages.len(), 0);
        assert_eq!(
            repaired_cache.as_deref(),
            Some(recovered_image),
            "recovered image must repair the JSON cache index; diagnostic log: {}",
            log_path.display()
        );
        let latest_report: serde_json::Value =
            serde_json::from_str(&latest_report_raw).expect("latest build report JSON");
        assert_eq!(latest_report["outcome"], "cache-hit");
        assert_eq!(latest_report["image_name"], recovered_image);
        assert!(
            !mock.calls().iter().any(|call| call.starts_with("create_vm")),
            "recovery must not allocate a build VM/container; diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn dependency_only_devcontainer_requires_canonical_unoccupied_reference() {
        run_logged_driver_test("dependency-only-devcontainer-immutable-reference", |log| {
            let source = tempfile::tempdir()?;
            let mut recipe = init_dependency_first_fixture(log, source.path())?;
            let mut stages = std::mem::take(&mut recipe.stages);
            anyhow::ensure!(stages.len() == 2, "fixture stage count changed");
            for stage in &mut stages {
                let script = stage.script.clone();
                let action = || crate::schema::StageAction {
                    script: script.clone(),
                };
                stage.idempotence = crate::schema::StageIdempotence {
                    check: Some(action()),
                    repair: Some(action()),
                    verify: Some(action()),
                };
            }
            recipe.layer3.stages.push(stages.remove(0));
            recipe.layer4.stages = stages;
            recipe.base.kind = BaseKind::Devcontainer;
            recipe.validate().map_err(|error| anyhow::anyhow!(error))?;

            let cache_dir = tempfile::tempdir()?;
            let work_dir = tempfile::tempdir()?;
            let mock = Arc::new(MockOrchestrator::new());
            let driver: RecipeDriver<MockOrchestrator> =
                RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
                    .with_cache(ImageCache::open_at(cache_dir.path().to_path_buf())?);
            let cache_key =
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
            let canonical = format!("demo:layer3-{cache_key}");
            let noncanonical = format!("demo:old-layer3-{cache_key}");
            let opts = BuildOptions {
                target: BuildTarget::Layer3ProjectImage,
                ..BuildOptions::default()
            };

            let recovered = driver.recover_devcontainer_cache_hit_from_image_label(
                DevcontainerCacheRecovery {
                    recipe: &recipe,
                    opts: &opts,
                    cache_key: &cache_key,
                    stage_cache_keys: Vec::new(),
                    base_image_digest: "sha256:test-base",
                    full_tag: &canonical,
                },
                |observed_key, preferred_tag| {
                    assert_eq!(
                        observed_key,
                        cache_key.as_str(),
                        "unexpected cache-key lookup"
                    );
                    assert_eq!(
                        preferred_tag,
                        Some(canonical.as_str()),
                        "canonical tag was not preferred"
                    );
                    Some(noncanonical.clone())
                },
                |_| None,
            );
            anyhow::ensure!(
                recovered.is_none(),
                "a non-canonical image with the same label was accepted"
            );
            anyhow::ensure!(
                ImageCache::open_at(cache_dir.path().to_path_buf())?.get(&cache_key)?.is_none(),
                "rejected non-canonical image polluted the cache index"
            );

            driver.ensure_immutable_layer3_reference_available(
                &recipe,
                BuildTarget::Layer3ProjectImage,
                &canonical,
            )?;
            mock.mark_image_available(&canonical);
            let collision = driver
                .ensure_immutable_layer3_reference_available(
                    &recipe,
                    BuildTarget::Layer3ProjectImage,
                    &canonical,
                )
                .expect_err("occupied immutable tag must fail closed");
            writeln!(
                log,
                "canonical={canonical}\nnoncanonical={noncanonical}\ncollision={collision:#}"
            )?;
            anyhow::ensure!(
                collision.to_string().contains("already exists without a matching cache record"),
                "collision diagnostic does not identify the immutable-reference conflict"
            );
            Ok(())
        });
    }

    #[test]
    fn concurrent_builds_for_same_cache_key_coalesce() {
        let log_path = test_log_path("concurrent-build-cache-lock");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        write(&root.join("second.sh"), "#!/bin/sh\necho second\n");

        let mock = Arc::new(MockOrchestrator::new());
        mock.delay_create_vm(Duration::from_millis(200));
        let cache_dir = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let recipe = Recipe::from_str(TWO_STAGE_RECIPE).unwrap();
        let start = Arc::new(std::sync::Barrier::new(2));

        let spawn_build = |worker: &'static str| {
            let mock = mock.clone();
            let cache_root = cache_dir.path().to_path_buf();
            let work_root = work_dir.path().join(worker);
            let recipe = recipe.clone();
            let recipe_root = root.to_path_buf();
            let start = start.clone();
            std::thread::spawn(move || {
                let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(mock, work_root)
                    .with_cache(ImageCache::open_at(cache_root).unwrap());
                start.wait();
                driver
                    .build(
                        &recipe,
                        TWO_STAGE_RECIPE.as_bytes(),
                        recipe_root,
                        BuildOptions::default(),
                        "sha256:test-ah",
                    )
                    .unwrap()
            })
        };

        let first = spawn_build("first");
        let second = spawn_build("second");
        let outcomes = vec![
            first.join().expect("first build thread should not panic"),
            second.join().expect("second build thread should not panic"),
        ];
        let cache_hits = outcomes.iter().filter(|outcome| outcome.cache_hit).count();
        let builds = outcomes.iter().filter(|outcome| !outcome.cache_hit).count();
        let create_calls = mock.inner.calls_for("create_vm");
        write(
            &log_path,
            &format!("outcomes={outcomes:?}\ncreate_calls={create_calls:?}\n"),
        );

        assert_eq!(
            builds,
            1,
            "exactly one concurrent caller should perform the build; diagnostic log: {}",
            log_path.display()
        );
        assert_eq!(
            cache_hits,
            1,
            "the other concurrent caller should observe the populated cache; diagnostic log: {}",
            log_path.display()
        );
        assert_eq!(
            create_calls.len(),
            1,
            "concurrent cache misses for the same key must not allocate duplicate build VMs; \
             diagnostic log: {}",
            log_path.display()
        );
    }

    #[test]
    fn vm_working_names_include_tag_to_avoid_layer4_collisions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();

        let driver_a: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );
        let first = driver_a
            .build(
                &recipe,
                b"recipe-a",
                root.to_path_buf(),
                BuildOptions::default(),
                "sha256:test-ah",
            )
            .expect("build latest");
        assert!(!first.cache_hit);

        let driver_b: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );
        let second = driver_b
            .build(
                &recipe,
                b"recipe-b",
                root.to_path_buf(),
                BuildOptions {
                    tag_override: Some("startingpoint-abc123-deadbeef".to_string()),
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect("build starting point");
        assert!(!second.cache_hit);

        let create_names: Vec<String> = mock
            .inner
            .calls_for("create_vm")
            .into_iter()
            .filter_map(|call| {
                call.args
                    .into_iter()
                    .find_map(|arg| arg.strip_prefix("name=").map(str::to_string))
            })
            .collect();
        assert_eq!(create_names.len(), 2, "expected two VM builds");
        assert_ne!(
            create_names[0], create_names[1],
            "Layer-3 and Layer-4 builds must not collide on their temporary VM names"
        );
        assert!(
            create_names[0].contains("-latest-build-"),
            "latest build name should include tag: {create_names:?}"
        );
        assert!(
            create_names[1].contains("-startingpoint-abc123-deadbeef-build-"),
            "starting-point build name should include sanitized tag: {create_names:?}"
        );
    }

    #[test]
    fn vm_working_name_does_not_duplicate_tag_when_output_pattern_already_contains_tag() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}-{tag}"

[base]
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "first"
script = "first.sh"
user = "agent"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();
        let tag = "startingpoint-abc123-deadbeef";
        let driver: RecipeDriver<MockOrchestrator> = RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )
        .with_cache(
            ImageCache::open_at(tempfile::tempdir().unwrap().path().to_path_buf()).unwrap(),
        );

        let outcome = driver
            .build(
                &recipe,
                b"recipe-with-tag",
                root.to_path_buf(),
                BuildOptions {
                    tag_override: Some(tag.to_string()),
                    ..BuildOptions::default()
                },
                "sha256:test-ah",
            )
            .expect("build starting point");
        assert!(!outcome.cache_hit);

        let create_names: Vec<String> = mock
            .inner
            .calls_for("create_vm")
            .into_iter()
            .filter_map(|call| {
                call.args
                    .into_iter()
                    .find_map(|arg| arg.strip_prefix("name=").map(str::to_string))
            })
            .collect();
        assert_eq!(create_names.len(), 1, "expected one VM build");
        assert_eq!(
            create_names[0].matches(tag).count(),
            1,
            "temporary VM name must not duplicate a tag already rendered by output_image_pattern: {create_names:?}"
        );
        assert!(
            create_names[0].contains(&format!("{tag}-build-")),
            "temporary VM name should keep the tag before the build suffix: {create_names:?}"
        );
    }
}
