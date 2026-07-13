// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah vm` recipe-driven subcommands (SC4).
//!
//! Implements the CLI surface defined by
//! [`specs/Public/Project-VM-Recipes.md §"CLI surface"`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Project-VM-Recipes.md):
//!
//! - `ah vm build` — execute a recipe, producing a Layer-3 image.
//! - `ah vm rebuild` — alias for `ah vm build --no-cache`.
//! - `ah vm shell` — boot an image, SSH in for debugging, shut down.
//! - `ah vm import` — sideload a prebuilt artifact.
//! - `ah vm gc` — apply the recipe's retention policy.
//! - `ah vm promote` — repoint a rolling alias.
//! - `ah vm inspect` — print provenance + cache key + base lineage.
//!
//! The handlers accept the orchestrator as a parameter (matching the
//! pattern in `vm::mod`), so unit tests can pass a `MockOrchestrator`.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArchitecture, StartingPointArtifactKind,
    StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
};
use ah_local_db::{
    Database, RecordLayer3ProjectImageArtifactParams,
    RecordLayer4BranchStartingPointArtifactParams, StartingPointRecord, StartingPointStore,
    TenantContext,
};
use ah_vm::{VmError, VmOrchestrator};
use ah_vm_recipe::{
    BaseKind, BuildOptions, BuildOutcome, BuildTarget, BuildVmCleanupWatchdogCommand, CacheInputs,
    CacheStageScope, ExprContext, HostFileCacheKeyMode, Recipe, RecipeDriver, Retention, Stage,
    StageEnv, StageGroup, StageHostFile, StageIdempotence, compute_cache_key_for_scope,
};
use anyhow::{Context as _, Result, bail};
use clap::Args;

const AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT: &str =
    "scripts/dev-vm/stages/agent-harbor-starting-point.sh";
const AGENT_HARBOR_PROJECT_COMMON_SCRIPT: &str =
    "scripts/dev-vm/stages/agent-harbor-project-common.sh";
const STARTING_POINT_BUNDLE_DIR: &str = "target/ah-vm-starting-point/git-bundles";
const STARTING_POINT_GENERATED_DIR: &str = "target/ah-vm-starting-point";
const STARTING_POINT_BUNDLE_MANIFEST_DEST: &str = "/tmp/ah-vm-build/git-bundles/manifest.tsv";
const STARTING_POINT_SUPERPROJECT_BUNDLE_DEST: &str =
    "/tmp/ah-vm-build/git-bundles/superproject.bundle";
const STARTING_POINT_DELTA_DIR: &str = "target/ah-vm-starting-point/workspace-deltas";
const STARTING_POINT_DELTA_DEST: &str = "/tmp/ah-vm-build/workspace-delta/dirty.json";
const STARTING_POINT_BUNDLE_LOCK_TIMEOUT: Duration = Duration::from_secs(120);
const STARTING_POINT_BUNDLE_LOCK_POLL: Duration = Duration::from_millis(100);
const VM_IMAGE_STORE_RESIDUE_STALE_AFTER: Duration = Duration::from_secs(60 * 60);
const STARTING_POINT_DB_URL_ENV: &str = "AH_STARTING_POINT_DB_URL";
const LOCAL_VM_TARGET_SSH_USER_METADATA_KEY: &str = "targetSshUser";

// ---------------------------------------------------------------------------
// Args
// ---------------------------------------------------------------------------

/// Arguments for `ah vm build`.
#[derive(Debug, Clone, Args)]
pub struct VmBuildArgs {
    /// Path to `.ah/vm-recipe.toml`. When unset, the CLI walks up from
    /// the current working directory to find one.
    #[arg(long)]
    pub recipe: Option<PathBuf>,

    /// Override the auto-selected backend (`tart`, `lima`, `qemu`, `docker`, `kubevirt`).
    #[arg(long)]
    pub backend: Option<String>,

    /// Override the tag for this build.
    #[arg(long)]
    pub tag: Option<String>,

    /// Seed the cache with another image's stage results.
    #[arg(long)]
    pub cache_from: Option<String>,

    /// Bypass the cache for the named stage and every stage after it.
    #[arg(long)]
    pub from_stage: Option<String>,

    /// Force every stage to re-run.
    #[arg(long)]
    pub no_cache: bool,

    /// Same as `--no-cache`. Convenience for `ah vm rebuild`.
    #[arg(long, hide = true)]
    pub rebuild: bool,

    /// Leave the build VM around for debugging.
    #[arg(long)]
    pub keep_on_failure: bool,

    /// Non-interactive: assume "yes" for all prompts.
    #[arg(long)]
    pub auto: bool,
}

/// Arguments for `ah vm rebuild [RECIPE]`.
#[derive(Debug, Clone, Args)]
pub struct VmRebuildArgs {
    /// Optional recipe path (same default as `ah vm build`).
    #[arg(value_name = "RECIPE")]
    pub recipe: Option<PathBuf>,

    /// Override the auto-selected backend.
    #[arg(long)]
    pub backend: Option<String>,

    /// Override the tag.
    #[arg(long)]
    pub tag: Option<String>,
}

/// Arguments for `ah vm shell`.
#[derive(Debug, Clone, Args)]
pub struct VmShellArgs {
    /// Image name (`<name>:<tag>` or `<name>`).
    pub image: String,

    /// User to SSH in as.
    #[arg(long)]
    pub user: Option<String>,

    /// Override the tag.
    #[arg(long)]
    pub tag: Option<String>,
}

/// Arguments for `ah vm import`.
#[derive(Debug, Clone, Args)]
pub struct VmImportArgs {
    /// Path to the artifact (qcow2, OVF, Tart bundle, KubeVirt export).
    pub path: PathBuf,

    /// The in-store name the import lands under.
    #[arg(long = "as", value_name = "NAME")]
    pub as_name: String,

    /// Optional: choose the backend whose store the import lands in.
    #[arg(long)]
    pub backend: Option<String>,
}

/// Arguments for `ah vm gc`.
#[derive(Debug, Clone, Args)]
pub struct VmGcArgs {
    /// Override the recipe's keep_count.
    #[arg(long)]
    pub keep: Option<usize>,

    /// Override the recipe's keep_for (e.g. `30d`, `2h`).
    #[arg(long)]
    pub older_than: Option<String>,

    /// Print what would be deleted, exit 0.
    #[arg(long)]
    pub dry_run: bool,

    /// Also remove stopped Agent Harbor devcontainer executor/helper containers.
    ///
    /// These ephemeral `ah-dc-*` executor containers and `ah-flatten-*`
    /// image-flattening helpers can pin old starting-point image layers after
    /// a crashed or interrupted session. Running containers and
    /// non-Agent-Harbor containers are never removed.
    #[arg(long)]
    pub prune_stopped_executors: bool,
}

/// Arguments for `ah vm promote`.
#[derive(Debug, Clone, Args)]
pub struct VmPromoteArgs {
    /// The image whose alias should be repointed.
    pub image: String,

    /// The new tag to make point at `image`.
    #[arg(long = "to", value_name = "TAG")]
    pub to: String,
}

/// Arguments for `ah vm inspect`.
#[derive(Debug, Clone, Args)]
pub struct VmInspectArgs {
    /// The image to inspect.
    pub image: String,

    /// Print only the recipe TOML embedded in the image.
    #[arg(long)]
    pub recipe: bool,

    /// Print only the cache key.
    #[arg(long)]
    pub cache_key: bool,
}

/// Arguments for `ah vm list --family`.
#[derive(Debug, Clone, Args, Default)]
pub struct VmListFamilyArgs {
    /// Optional filter: only images whose family matches.
    #[arg(long)]
    pub family: Option<String>,
}

/// Arguments for `ah vm starting-point` (SC11 Layer-4).
///
/// Materialises a per-commit image on top of a Layer-3 project image. See
/// `specs/Public/Session-Starting-Points.md §"Starting Point
/// Lifecycle"` for the model.
///
/// Two modes:
///   --clean (default): check out HEAD on top of the Layer-3 image
///                       and run the project's build command.
///   --dirty           : use a dirty state already materialized by
///                       the cross-environment ah-workspace-delta path.
///
/// The output image is tagged
/// `<recipe.name>-startingpoint-<short-sha>-<materialization-hash>` so
/// multiple per-commit starting points can co-exist locally without
/// collisions when the materialization recipe changes.
#[derive(Debug, Clone, Args)]
pub struct VmStartingPointArgs {
    /// Path to `.ah/devcontainer-recipe.toml` (or `.ah/vm-recipe.toml`
    /// for the macOS path). Auto-detected via `discover_recipe` when
    /// unset.
    #[arg(long = "from-recipe", value_name = "PATH")]
    pub from_recipe: Option<PathBuf>,

    /// Materialize from a clean checkout of the current HEAD (or
    /// `--ref REF`). Drops uncommitted changes inside the image.
    #[arg(long, conflicts_with = "dirty")]
    pub clean: bool,

    /// Materialize from a dirty state applied through ah-workspace-delta.
    /// Direct host-share copying is intentionally not supported.
    #[arg(long, conflicts_with = "clean")]
    pub dirty: bool,

    /// Commit ref to materialise in `--clean` mode (default: `HEAD`).
    #[arg(long, value_name = "REF")]
    pub r#ref: Option<String>,

    /// Override the auto-selected backend.
    #[arg(long)]
    pub backend: Option<String>,

    /// Ignore existing Layer-4 ancestors and derive from the Layer-3 project image.
    #[arg(long)]
    pub rebuild: bool,

    /// Print what would be done; do not actually invoke the build.
    #[arg(long)]
    pub dry_run: bool,
}

// ---------------------------------------------------------------------------
// Recipe discovery
// ---------------------------------------------------------------------------

/// Walk up from `start_dir` (or cwd) looking for `.ah/vm-recipe.toml`.
///
/// Stops at the first ancestor that contains `.git/`, `.hg/`, `.jj/`, or
/// `.ah/vm-recipe.toml` (per spec §"Recipe discovery rules").
///
/// SC11 extension: when an ancestor carries BOTH `.ah/vm-recipe.toml`
/// (Tart/macOS) and `.ah/devcontainer-recipe.toml` (Docker/Linux), the
/// dispatcher prefers the recipe whose substrate matches the host
/// platform — Tart on macOS, devcontainer on Linux. The user can always
/// override with `--recipe PATH`.
pub fn discover_recipe(start_dir: Option<&Path>) -> Result<PathBuf> {
    let mut cur: PathBuf = match start_dir {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().context("get cwd")?,
    };
    let prefer_devcontainer = cfg!(target_os = "linux");
    loop {
        let dc_candidate = cur.join(".ah").join("devcontainer-recipe.toml");
        let vm_candidate = cur.join(".ah").join("vm-recipe.toml");
        let dc_exists = dc_candidate.is_file();
        let vm_exists = vm_candidate.is_file();
        if dc_exists && vm_exists {
            return Ok(if prefer_devcontainer {
                dc_candidate
            } else {
                vm_candidate
            });
        }
        if dc_exists {
            return Ok(dc_candidate);
        }
        if vm_exists {
            return Ok(vm_candidate);
        }
        if cur.join(".git").exists() || cur.join(".hg").exists() || cur.join(".jj").exists() {
            bail!(
                "no .ah/vm-recipe.toml or .ah/devcontainer-recipe.toml found between cwd and the nearest VCS root ({})",
                cur.display()
            );
        }
        match cur.parent() {
            Some(p) => cur = p.to_path_buf(),
            None => bail!(
                "no .ah/vm-recipe.toml or .ah/devcontainer-recipe.toml found above {}",
                cur.display()
            ),
        }
    }
}

fn recipe_root_for_path(recipe_path: &Path) -> PathBuf {
    recipe_path
        .parent()
        .map(|parent| {
            if parent.file_name().and_then(|n| n.to_str()) == Some(".ah") {
                // Walk one more level up so `script = "scripts/..."`
                // resolves against the project root, not against `.ah/`.
                // Handle both `Some("")` (relative path) and `None`
                // (absolute path with no further parent) by falling
                // back to `.`.
                match parent.parent() {
                    Some(grand) if grand.as_os_str().is_empty() => PathBuf::from("."),
                    Some(grand) => grand.to_path_buf(),
                    None => PathBuf::from("."),
                }
            } else {
                parent.to_path_buf()
            }
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Auto-select a backend from a recipe's `base.family`.
pub fn auto_backend(family: &str) -> &'static str {
    if family.starts_with("macos-") {
        "tart"
    } else if family.starts_with("linux-") {
        if cfg!(target_os = "macos") {
            "lima"
        } else {
            "qemu"
        }
    } else {
        // Default fallback.
        "qemu"
    }
}

// ---------------------------------------------------------------------------
// ah --self-digest
// ---------------------------------------------------------------------------

/// Compute the SHA-256 of the running `ah` binary's content.
///
/// Returns `Ok("unknown")` if the binary path cannot be resolved on this
/// platform.
pub fn self_digest() -> Result<String> {
    use sha2::{Digest, Sha256};
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return Ok("unknown".to_string()),
    };
    let bytes = match std::fs::read(&exe) {
        Ok(b) => b,
        Err(_) => return Ok("unknown".to_string()),
    };
    let digest = Sha256::digest(&bytes);
    let mut s = String::with_capacity(64);
    for b in digest.iter() {
        s.push_str(&format!("{b:02x}"));
    }
    Ok(s)
}

fn vm_recipe_work_dir(name: &str) -> PathBuf {
    let mut root = if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home).join(".cache")
    } else {
        std::env::temp_dir()
    };
    root.push("agent-harbor");
    root.push("vm-work");
    root.push(name);
    root
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Implementation of `ah vm build`.
///
/// Accepts the orchestrator via Arc so tests can inject a mock. Returns
/// the rendered stdout payload (so callers — including tests — can assert
/// on the output without intercepting stdout).
pub fn run_vm_build<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmBuildArgs,
    start_dir: Option<&Path>,
    json: bool,
) -> Result<String> {
    let recipe_path = match &args.recipe {
        Some(p) => p.clone(),
        None => discover_recipe(start_dir)?,
    };
    // `recipe_root` is the directory that stage scripts, `host = "."`
    // shares, and `cache_key_inputs` globs are resolved against. Per
    // spec §"Recipe discovery rules" the canonical recipe location is
    // `<project_root>/.ah/vm-recipe.toml`; when that's where we found
    // the recipe, the relevant root is the `.ah/` parent — not `.ah/`
    // itself (otherwise `script = "scripts/..."` would resolve to
    // `.ah/scripts/...` which doesn't exist). For ad-hoc recipes
    // outside an `.ah/` directory we fall back to the recipe's
    // immediate parent.
    let recipe_root = recipe_root_for_path(&recipe_path);
    let recipe_bytes = std::fs::read(&recipe_path)
        .with_context(|| format!("read recipe {}", recipe_path.display()))?;
    let recipe =
        Recipe::from_str(std::str::from_utf8(&recipe_bytes).context("recipe is not UTF-8")?)
            .with_context(|| format!("parse recipe {}", recipe_path.display()))?;

    let work_dir = vm_recipe_work_dir("build");
    let _ = std::fs::create_dir_all(&work_dir);
    let cleanup_watchdog = vm_recipe_cleanup_watchdog_command(orch.id());
    let driver = RecipeDriver::new(orch, work_dir);

    let opts = BuildOptions {
        no_cache: args.no_cache || args.rebuild,
        from_stage: args.from_stage.clone(),
        keep_on_failure: args.keep_on_failure,
        tag_override: args.tag.clone(),
        verbose: false,
        cleanup_watchdog,
        target: BuildTarget::Layer3ProjectImage,
    };

    let ah_digest = self_digest().unwrap_or_else(|_| "unknown".to_string());

    let build_started = Instant::now();
    let outcome = driver.build(
        &recipe,
        &recipe_bytes,
        recipe_root.clone(),
        opts,
        &ah_digest,
    )?;
    let build_duration = build_started.elapsed();
    if let Err(error) = record_layer3_project_image_artifact_from_build(
        &recipe,
        &recipe_root,
        &outcome,
        build_duration,
    ) {
        tracing::warn!(
            image = %outcome.image_name,
            error = %error,
            "failed to record Layer-3 project image artifact"
        );
    }

    if json {
        let stages: Vec<_> = outcome
            .stages
            .iter()
            .map(|stage| {
                serde_json::json!({
                    "name": stage.name,
                    "skipped": stage.skipped,
                    "duration_ms": stage.duration_ms,
                    "exit_code": stage.exit_code,
                })
            })
            .collect();
        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "image": outcome.image_name,
            "cache_key": outcome.cache_key,
            "cache_hit": outcome.cache_hit,
            "image_size": image_size_json(&outcome),
            "status": if outcome.cache_hit { "cache-hit" } else { "built" },
            "stages": stages,
        }))? + "\n");
    }

    let mut out = String::new();
    if outcome.cache_hit {
        out.push_str(&format!(
            "cache hit: image {} (key {})\n",
            outcome.image_name, outcome.cache_key
        ));
        if let Some(size_line) = image_size_line(&outcome) {
            out.push_str(&format!("  image size: {size_line}\n"));
        }
    } else {
        out.push_str(&format!(
            "built image: {} (key {})\n",
            outcome.image_name, outcome.cache_key
        ));
        if let Some(size_line) = image_size_line(&outcome) {
            out.push_str(&format!("  image size: {size_line}\n"));
        }
        for stage in &outcome.stages {
            if stage.skipped {
                out.push_str(&format!(
                    "  stage {}: skipped (only_if=false)\n",
                    stage.name
                ));
            } else {
                out.push_str(&format!(
                    "  stage {}: exit {} in {} ms\n",
                    stage.name, stage.exit_code, stage.duration_ms
                ));
            }
        }
    }
    Ok(out)
}

fn image_size_json(outcome: &BuildOutcome) -> serde_json::Value {
    match outcome.image_size {
        Some(size) => serde_json::json!({
            "actual_bytes": size.actual_bytes,
            "logical_bytes": size.logical_bytes,
        }),
        None => serde_json::Value::Null,
    }
}

fn image_size_line(outcome: &BuildOutcome) -> Option<String> {
    let size = outcome.image_size?;
    match (size.actual_bytes, size.logical_bytes) {
        (Some(actual), Some(logical)) => Some(format!(
            "actual={} logical={}",
            human_bytes(actual),
            human_bytes(logical)
        )),
        (Some(actual), None) => Some(format!("actual={}", human_bytes(actual))),
        (None, Some(logical)) => Some(format!("logical={}", human_bytes(logical))),
        (None, None) => None,
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn record_layer3_project_image_artifact_from_build(
    recipe: &Recipe,
    recipe_root: &Path,
    outcome: &BuildOutcome,
    build_duration: Duration,
) -> Result<()> {
    if !layer3_artifact_recording_enabled() {
        return Ok(());
    }

    let size_bytes = outcome
        .image_size
        .and_then(|size| size.logical_bytes.or(size.actual_bytes))
        .unwrap_or(0);
    let artifact_kind = match recipe.base.kind {
        BaseKind::Devcontainer => StartingPointArtifactKind::OciImage,
        BaseKind::Vm => StartingPointArtifactKind::LocalVmImage,
    };
    let provider = match recipe.base.kind {
        BaseKind::Devcontainer => "oci".to_string(),
        BaseKind::Vm => outcome.backend.clone(),
    };
    let environment_kind = match recipe.base.kind {
        BaseKind::Devcontainer => StartingPointExecutionEnvironmentKind::Devcontainer,
        BaseKind::Vm => StartingPointExecutionEnvironmentKind::LocalVm,
    };
    let resolved_source_commit =
        resolve_git_commit(recipe_root, "HEAD").unwrap_or_else(|| "unknown".to_string());
    let source_ref = resolve_git_source_ref(recipe_root);
    let repo_url = starting_point_repo_url(recipe_root);
    let params = RecordLayer3ProjectImageArtifactParams {
        repo_url,
        resolved_source_commit,
        source_ref,
        recipe_cache_key: outcome.cache_key.clone(),
        recipe_name: recipe.recipe.name.clone(),
        parent_base_image: outcome.base_image.clone(),
        parent_base_image_digest: outcome.base_image_digest.clone(),
        artifact_kind,
        provider,
        provider_reference: outcome.image_name.clone(),
        execution_environment: StartingPointExecutionEnvironment {
            kind: environment_kind,
            name: outcome.backend.clone(),
        },
        architecture: StartingPointArchitecture {
            os: os_from_recipe_family(&recipe.base.family).to_string(),
            arch: outcome.arch.clone(),
            variant: None,
        },
        size_bytes,
        actual_size_bytes: outcome.image_size.and_then(|size| size.actual_bytes),
        logical_size_bytes: outcome.image_size.and_then(|size| size.logical_bytes),
        build_duration,
        created_at: chrono::Utc::now(),
    };

    record_layer3_project_image_artifact_blocking(params)
}

fn layer3_artifact_recording_enabled() -> bool {
    if std::env::var("AH_LAYER3_ARTIFACT_RECORDING")
        .map(|value| matches!(value.as_str(), "0" | "false" | "off"))
        .unwrap_or(false)
    {
        return false;
    }

    #[cfg(test)]
    {
        std::env::var_os("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING").is_some()
    }
    #[cfg(not(test))]
    {
        true
    }
}

async fn open_starting_point_database() -> Result<Database> {
    if let Ok(url) = std::env::var(STARTING_POINT_DB_URL_ENV) {
        return Database::open(&url, &Default::default()).await.with_context(|| {
            format!("open starting-point database from {STARTING_POINT_DB_URL_ENV}")
        });
    }
    Database::open_default().await.context("open local state database")
}

fn record_layer3_project_image_artifact_blocking(
    params: RecordLayer3ProjectImageArtifactParams,
) -> Result<()> {
    let handle = std::thread::Builder::new()
        .name("ah-layer3-artifact-recorder".to_string())
        .spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build Layer-3 artifact recorder runtime")?;
            runtime.block_on(async move {
                let db = open_starting_point_database().await?;
                let tenant = TenantContext::default();
                let store = StartingPointStore::new(db.pool(), &tenant);
                store
                    .record_layer3_project_image_artifact(&params)
                    .await
                    .context("record Layer-3 project image artifact")?;
                Ok(())
            })
        })
        .context("spawn Layer-3 artifact recorder thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Layer-3 artifact recorder thread panicked"))?
}

fn resolve_git_source_ref(workdir: &Path) -> Option<String> {
    git_stdout(workdir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map(|branch| format!("refs/heads/{branch}"))
        .or_else(|| git_stdout(workdir, &["rev-parse", "--symbolic-full-name", "HEAD"]))
        .filter(|value| value != "HEAD")
}

fn os_from_recipe_family(family: &str) -> &'static str {
    if family.starts_with("linux-") {
        "linux"
    } else if family.starts_with("macos-") {
        "macos"
    } else if family.starts_with("windows-") {
        "windows"
    } else {
        std::env::consts::OS
    }
}

fn artifact_kind_for_recipe(recipe: &Recipe) -> StartingPointArtifactKind {
    match recipe.base.kind {
        BaseKind::Devcontainer => StartingPointArtifactKind::OciImage,
        BaseKind::Vm => StartingPointArtifactKind::LocalVmImage,
    }
}

fn artifact_provider_for_recipe(recipe: &Recipe, backend: &str) -> String {
    match recipe.base.kind {
        BaseKind::Devcontainer => "oci".to_string(),
        BaseKind::Vm => backend.to_string(),
    }
}

fn layer4_provider_metadata(
    recipe: &Recipe,
    artifact_kind: StartingPointArtifactKind,
) -> BTreeMap<String, String> {
    if artifact_kind != StartingPointArtifactKind::LocalVmImage {
        return BTreeMap::new();
    }

    recipe
        .base
        .ssh_user
        .as_deref()
        .map(str::trim)
        .filter(|user| !user.is_empty())
        .map(|user| {
            BTreeMap::from([(
                LOCAL_VM_TARGET_SSH_USER_METADATA_KEY.to_string(),
                user.to_string(),
            )])
        })
        .unwrap_or_default()
}

fn execution_environment_for_recipe(
    recipe: &Recipe,
    backend: &str,
) -> StartingPointExecutionEnvironment {
    let kind = match recipe.base.kind {
        BaseKind::Devcontainer => StartingPointExecutionEnvironmentKind::Devcontainer,
        BaseKind::Vm => StartingPointExecutionEnvironmentKind::LocalVm,
    };
    StartingPointExecutionEnvironment {
        kind,
        name: backend.to_string(),
    }
}

fn architecture_for_recipe(recipe: &Recipe, arch: &str) -> StartingPointArchitecture {
    StartingPointArchitecture {
        os: os_from_recipe_family(&recipe.base.family).to_string(),
        arch: arch.to_string(),
        variant: None,
    }
}

fn starting_point_repo_url(recipe_root: &Path) -> String {
    git_stdout(recipe_root, &["config", "--get", "remote.origin.url"])
        .unwrap_or_else(|| starting_point_path_repo_url(recipe_root))
}

fn starting_point_path_repo_url(recipe_root: &Path) -> String {
    recipe_root
        .canonicalize()
        .unwrap_or_else(|_| recipe_root.to_path_buf())
        .display()
        .to_string()
}

fn push_unique_repo_alias(aliases: &mut Vec<String>, alias: String) {
    if alias.trim().is_empty() || aliases.iter().any(|existing| existing == &alias) {
        return;
    }
    aliases.push(alias);
}

fn starting_point_repo_url_aliases(recipe_root: &Path) -> Vec<String> {
    let mut aliases = Vec::new();
    push_unique_repo_alias(&mut aliases, starting_point_repo_url(recipe_root));
    push_unique_repo_alias(&mut aliases, starting_point_path_repo_url(recipe_root));
    push_unique_repo_alias(&mut aliases, recipe_root.display().to_string());
    push_unique_repo_alias(&mut aliases, ".".to_string());
    aliases
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layer4ParentCandidate {
    record_id: String,
    record_kind: String,
    artifact_identity: String,
    parent_artifact_identity: Option<String>,
    provider_reference: String,
    resolved_source_commit: String,
    recipe_cache_key: Option<String>,
    created_at: String,
}

fn select_best_layer4_ancestor<F>(
    target_commit: &str,
    candidates: &[Layer4ParentCandidate],
    mut ancestor_distance: F,
) -> Option<Layer4ParentCandidate>
where
    F: FnMut(&str, &str) -> Option<usize>,
{
    candidates
        .iter()
        .filter_map(|candidate| {
            ancestor_distance(&candidate.resolved_source_commit, target_commit)
                .map(|distance| (distance, candidate))
        })
        .min_by(|(left_distance, left), (right_distance, right)| {
            left_distance
                .cmp(right_distance)
                .then_with(|| right.created_at.cmp(&left.created_at))
                .then_with(|| left.artifact_identity.cmp(&right.artifact_identity))
        })
        .map(|(_, candidate)| candidate.clone())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer4ParentKind {
    Layer4Ancestor,
    Layer3ProjectImage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layer4ParentDecision {
    kind: Layer4ParentKind,
    record_id: Option<String>,
    artifact_identity: String,
    parent_artifact_identity: Option<String>,
    provider_reference: String,
    resolved_source_commit: String,
    recipe_cache_key: Option<String>,
    reason: String,
}

fn layer4_parent_kind_label(kind: Layer4ParentKind) -> &'static str {
    match kind {
        Layer4ParentKind::Layer4Ancestor => "layer4-ancestor",
        Layer4ParentKind::Layer3ProjectImage => "layer3-project-image",
    }
}

fn provider_parent_image_available<O: VmOrchestrator + ?Sized>(
    orch: &O,
    parent: &Layer4ParentDecision,
    label: &str,
) -> Result<bool> {
    match orch.image_digest(&parent.provider_reference) {
        Ok(_) => Ok(true),
        Err(VmError::NotFound(_)) => Ok(false),
        Err(VmError::NotAvailable(_)) => Ok(true),
        Err(error) => Err(anyhow::anyhow!(
            "probe {label} image '{}': {error}",
            parent.provider_reference,
        )),
    }
}

fn layer4_parent_provider_image_available<O: VmOrchestrator + ?Sized>(
    orch: &O,
    parent: &Layer4ParentDecision,
) -> Result<bool> {
    if parent.kind != Layer4ParentKind::Layer4Ancestor {
        return Ok(true);
    }
    provider_parent_image_available(orch, parent, "Layer-4 starting-point parent")
}

fn layer3_parent_provider_image_available<O: VmOrchestrator + ?Sized>(
    orch: &O,
    parent: &Layer4ParentDecision,
) -> Result<bool> {
    if parent.kind != Layer4ParentKind::Layer3ProjectImage {
        return Ok(true);
    }
    provider_parent_image_available(orch, parent, "Layer-3 project parent")
}

fn host_recipe_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "unknown"
    }
}

fn host_recipe_platform() -> &'static str {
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

fn layer3_project_cache_key<O: VmOrchestrator + ?Sized>(
    orch: &O,
    recipe: &Recipe,
    recipe_bytes: &[u8],
    recipe_root: &Path,
    ah_digest: &str,
) -> Result<String> {
    let base_digest = if recipe.base.kind == BaseKind::Devcontainer {
        match ah_vm::backends::docker::DockerOrchestrator::detect() {
            Some(docker_orch) => docker_orch
                .image_digest(&recipe.base.image)
                .unwrap_or_else(|_| recipe.base.image.clone()),
            None => recipe.base.image.clone(),
        }
    } else {
        match orch.image_digest(&recipe.base.image) {
            Ok(digest) => digest,
            Err(VmError::NotAvailable(_)) => recipe.base.image.clone(),
            Err(error) => {
                return Err(anyhow::anyhow!(
                    "image_digest({}): {error}",
                    recipe.base.image
                ));
            }
        }
    };
    let arch = host_recipe_arch().to_string();
    let expr_context = ExprContext {
        platform: host_recipe_platform().to_string(),
        family: recipe.base.family.clone(),
        arch: arch.clone(),
        backend: orch.id().to_string(),
    };
    let cache_inputs = CacheInputs {
        recipe,
        recipe_toml_bytes: recipe_bytes,
        base_image_digest: &base_digest,
        recipe_root,
        ah_self_digest: ah_digest,
        arch: &arch,
        backend: orch.id(),
        expr_context: &expr_context,
    };
    compute_cache_key_for_scope(&cache_inputs, CacheStageScope::Layer3)
        .context("compute Layer-3 project image cache key")
}

fn starting_point_record_layer(record: &StartingPointRecord) -> Option<u8> {
    serde_json::from_str::<serde_json::Value>(&record.storage_json)
        .ok()
        .and_then(|value| value.get("layer").and_then(|layer| layer.as_u64()))
        .and_then(|layer| u8::try_from(layer).ok())
        .or_else(|| {
            record
                .provider_artifact_ref_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<ProviderNativeArtifactRef>(json).ok())
                .and_then(|artifact_ref| artifact_ref.metadata.get("layer").cloned())
                .and_then(|layer| layer.parse::<u8>().ok())
        })
}

fn provider_reference_from_record(record: &StartingPointRecord) -> Option<String> {
    record
        .provider_artifact_ref_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProviderNativeArtifactRef>(json).ok())
        .map(|artifact_ref| artifact_ref.reference)
        .or_else(|| {
            serde_json::from_str::<serde_json::Value>(&record.storage_json)
                .ok()
                .and_then(|value| {
                    value
                        .get("reference")
                        .and_then(|reference| reference.as_str())
                        .map(str::to_string)
                })
        })
}

fn record_matches_artifact_selectors(
    record: &StartingPointRecord,
    artifact_kind: StartingPointArtifactKind,
    environment: &StartingPointExecutionEnvironment,
    architecture: &StartingPointArchitecture,
) -> bool {
    if record.artifact_kind.as_deref() != Some(artifact_kind.as_str()) {
        return false;
    }
    let record_environment = record
        .execution_environment_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointExecutionEnvironment>(json).ok());
    if record_environment.as_ref() != Some(environment) {
        return false;
    }
    let record_architecture = record
        .architecture_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointArchitecture>(json).ok());
    record_architecture.as_ref() == Some(architecture)
}

fn layer4_candidate_from_record(
    record: &StartingPointRecord,
    artifact_kind: StartingPointArtifactKind,
    environment: &StartingPointExecutionEnvironment,
    architecture: &StartingPointArchitecture,
) -> Option<Layer4ParentCandidate> {
    if record.status != "active"
        || !matches!(record.kind.as_str(), "clean-build" | "dirty")
        || starting_point_record_layer(record) != Some(4)
        || !record_matches_artifact_selectors(record, artifact_kind, environment, architecture)
    {
        return None;
    }
    Some(Layer4ParentCandidate {
        record_id: record.id.clone(),
        record_kind: record.kind.clone(),
        artifact_identity: record.artifact_identity.clone()?,
        parent_artifact_identity: record.parent_artifact_identity.clone(),
        provider_reference: provider_reference_from_record(record)?,
        resolved_source_commit: record
            .resolved_source_commit
            .clone()
            .unwrap_or_else(|| record.base_commit.clone()),
        recipe_cache_key: record.recipe_cache_key.clone(),
        created_at: record.artifact_created_at.clone().unwrap_or_else(|| record.created_at.clone()),
    })
}

fn select_exact_layer4_materializations<F>(
    target_commit: &str,
    record_kind: &str,
    candidates: &[Layer4ParentCandidate],
    mut materialization_key_for_parent: F,
) -> Vec<Layer4ParentCandidate>
where
    F: FnMut(&str) -> String,
{
    let mut matches = candidates
        .iter()
        .filter(|candidate| candidate.record_kind == record_kind)
        .filter(|candidate| candidate.resolved_source_commit == target_commit)
        .filter(|candidate| {
            candidate
                .recipe_cache_key
                .as_deref()
                .zip(candidate.parent_artifact_identity.as_deref())
                .is_some_and(|(recorded_key, parent_artifact_identity)| {
                    materialization_key_for_parent(parent_artifact_identity) == recorded_key
                })
        })
        .cloned()
        .collect::<Vec<_>>();
    matches.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.artifact_identity.cmp(&right.artifact_identity))
    });
    matches
}

fn layer3_parent_decision_from_record(
    record: &StartingPointRecord,
) -> Option<Layer4ParentDecision> {
    if record.status != "active" || starting_point_record_layer(record) != Some(3) {
        return None;
    }
    Some(Layer4ParentDecision {
        kind: Layer4ParentKind::Layer3ProjectImage,
        record_id: Some(record.id.clone()),
        artifact_identity: record.artifact_identity.clone()?,
        parent_artifact_identity: record.parent_artifact_identity.clone(),
        provider_reference: provider_reference_from_record(record)?,
        resolved_source_commit: record
            .resolved_source_commit
            .clone()
            .unwrap_or_else(|| record.base_commit.clone()),
        recipe_cache_key: record.recipe_cache_key.clone(),
        reason: "no reusable Layer-4 ancestor selected".to_string(),
    })
}

fn git_ancestor_distance(workdir: &Path, ancestor: &str, descendant: &str) -> Option<usize> {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    git_stdout(
        workdir,
        &["rev-list", "--count", &format!("{ancestor}..{descendant}")],
    )
    .and_then(|value| value.parse::<usize>().ok())
}

fn layer4_artifact_store_enabled() -> bool {
    if std::env::var("AH_LAYER4_ARTIFACT_RECORDING")
        .map(|value| matches!(value.as_str(), "0" | "false" | "off"))
        .unwrap_or(false)
    {
        return false;
    }

    #[cfg(test)]
    {
        std::env::var_os("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING").is_some()
    }
    #[cfg(not(test))]
    {
        true
    }
}

fn find_layer4_candidates_blocking(
    repo_urls: Vec<String>,
    artifact_kind: StartingPointArtifactKind,
    environment: StartingPointExecutionEnvironment,
    architecture: StartingPointArchitecture,
) -> Result<Vec<Layer4ParentCandidate>> {
    let handle =
        std::thread::Builder::new()
            .name("ah-layer4-parent-selector".to_string())
            .spawn(move || -> Result<Vec<Layer4ParentCandidate>> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("build Layer-4 parent selector runtime")?;
                runtime.block_on(async move {
                    let db = open_starting_point_database().await?;
                    let tenant = TenantContext::default();
                    let store = StartingPointStore::new(db.pool(), &tenant);
                    let mut records = Vec::new();
                    let mut seen = BTreeSet::new();
                    for repo_url in repo_urls {
                        for record in store.list_by_repo(&repo_url).await.with_context(|| {
                            format!("list starting-point artifacts for {repo_url}")
                        })? {
                            if seen.insert(record.id.clone()) {
                                records.push(record);
                            }
                        }
                    }
                    Ok(records
                        .iter()
                        .filter_map(|record| {
                            layer4_candidate_from_record(
                                record,
                                artifact_kind,
                                &environment,
                                &architecture,
                            )
                        })
                        .collect::<Vec<_>>())
                })
            })
            .context("spawn Layer-4 parent selector thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Layer-4 parent selector thread panicked"))?
}

fn find_layer3_parent_blocking(
    repo_urls: Vec<String>,
    resolved_commit: String,
    recipe_cache_key: String,
    artifact_kind: StartingPointArtifactKind,
    environment: StartingPointExecutionEnvironment,
    architecture: StartingPointArchitecture,
) -> Result<Option<Layer4ParentDecision>> {
    let handle = std::thread::Builder::new()
        .name("ah-layer3-parent-selector".to_string())
        .spawn(move || -> Result<Option<Layer4ParentDecision>> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build Layer-3 parent selector runtime")?;
            runtime.block_on(async move {
                let db = open_starting_point_database().await?;
                let tenant = TenantContext::default();
                let store = StartingPointStore::new(db.pool(), &tenant);
                let mut records = Vec::new();
                let mut seen = BTreeSet::new();
                for repo_url in repo_urls {
                    for record in store
                        .find_by_commit(
                            &repo_url,
                            &resolved_commit,
                            &ah_local_db::StartingPointFilter {
                                kind: Some("clean-build".to_string()),
                                limit: Some(100),
                            },
                        )
                        .await
                        .with_context(|| {
                            format!("find Layer-3 project image artifacts for {repo_url} by commit")
                        })?
                    {
                        if seen.insert(record.id.clone()) {
                            records.push(record);
                        }
                    }
                }
                Ok(records.into_iter().find_map(|record| {
                    if record.recipe_cache_key.as_deref() != Some(recipe_cache_key.as_str())
                        || !record_matches_artifact_selectors(
                            &record,
                            artifact_kind,
                            &environment,
                            &architecture,
                        )
                    {
                        return None;
                    }
                    layer3_parent_decision_from_record(&record)
                }))
            })
        })
        .context("spawn Layer-3 parent selector thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Layer-3 parent selector thread panicked"))?
}

fn record_layer4_branch_starting_point_artifact_blocking(
    params: RecordLayer4BranchStartingPointArtifactParams,
) -> Result<StartingPointRecord> {
    let handle = std::thread::Builder::new()
        .name("ah-layer4-artifact-recorder".to_string())
        .spawn(move || -> Result<StartingPointRecord> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build Layer-4 artifact recorder runtime")?;
            runtime.block_on(async move {
                let db = open_starting_point_database().await?;
                let tenant = TenantContext::default();
                let store = StartingPointStore::new(db.pool(), &tenant);
                store
                    .record_layer4_branch_starting_point_artifact(&params)
                    .await
                    .context("record Layer-4 branch starting-point artifact")
            })
        })
        .context("spawn Layer-4 artifact recorder thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("Layer-4 artifact recorder thread panicked"))?
}

fn vm_recipe_cleanup_watchdog_command(
    orchestrator_id: &str,
) -> Option<BuildVmCleanupWatchdogCommand> {
    if orchestrator_id == "mock" {
        return None;
    }
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!(
                orchestrator_id,
                error = %error,
                "recipe VM cleanup watchdog disabled because the ah executable could not be resolved"
            );
            return None;
        }
    };
    Some(BuildVmCleanupWatchdogCommand {
        executable,
        args_before_vm_id: vec![
            OsString::from("vm"),
            OsString::from("--orchestrator"),
            OsString::from(orchestrator_id),
            OsString::from("cleanup-watchdog"),
        ],
        args_after_vm_id: vec![
            OsString::from("--parent-pid"),
            OsString::from(std::process::id().to_string()),
        ],
    })
}

/// Implementation of `ah vm rebuild`.
pub fn run_vm_rebuild<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmRebuildArgs,
    start_dir: Option<&Path>,
    json: bool,
) -> Result<String> {
    let build_args = VmBuildArgs {
        recipe: args.recipe.clone(),
        backend: args.backend.clone(),
        tag: args.tag.clone(),
        cache_from: None,
        from_stage: None,
        no_cache: true,
        rebuild: true,
        keep_on_failure: false,
        auto: false,
    };
    run_vm_build(orch, &build_args, start_dir, json)
}

/// Implementation of `ah vm list --family`.
pub fn run_vm_list_family(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmListFamilyArgs,
    json: bool,
) -> Result<String> {
    let mut images: Vec<(String, String)> = Vec::new();
    for orch in orchestrators {
        match orch.list_images() {
            Ok(list) => {
                for image in list {
                    if let Some(family_filter) = &args.family {
                        if !image.contains(family_filter) {
                            continue;
                        }
                    }
                    images.push((image, orch.id().to_string()));
                }
            }
            Err(e) => {
                tracing::debug!("list_images failed for {}: {e}", orch.id());
            }
        }
    }

    if json {
        let entries: Vec<_> = images
            .iter()
            .map(|(name, backend)| serde_json::json!({"image": name, "backend": backend}))
            .collect();
        Ok(serde_json::to_string_pretty(&serde_json::json!({
            "images": entries,
            "count": images.len(),
        }))? + "\n")
    } else if images.is_empty() {
        Ok("No images found.\n".to_string())
    } else {
        let mut out = String::new();
        for (name, backend) in &images {
            out.push_str(&format!("{name}\t{backend}\n"));
        }
        out.push_str(&format!("Total: {} image(s)\n", images.len()));
        Ok(out)
    }
}

/// Implementation of `ah vm gc`. Without a recipe, sweeps across all
/// locally-known `ah-*` images.
///
/// SC22 C1d: `--older-than <DUR>` (e.g. `7d`, `12h`, `30m`) is now
/// enforced via [`VmOrchestrator::image_created_at`]. Backends that
/// don't expose per-image creation timestamps return
/// [`VmError::NotAvailable`]; the GC sweep for those backends emits
/// a NOTE line and falls back to the
/// `--keep <N>` count-based heuristic, preserving the previous
/// behavior so the command stays useful across mixed-backend
/// workstations.
pub fn run_vm_gc(orchestrators: &[&dyn VmOrchestrator], args: &VmGcArgs) -> Result<String> {
    run_vm_gc_with_format(orchestrators, args, false)
}

pub fn run_vm_gc_with_format(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmGcArgs,
    json: bool,
) -> Result<String> {
    run_vm_gc_with_format_and_stale_after(
        orchestrators,
        args,
        json,
        VM_IMAGE_STORE_RESIDUE_STALE_AFTER,
    )
}

fn run_vm_gc_with_format_and_stale_after(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmGcArgs,
    json: bool,
    residue_stale_after: Duration,
) -> Result<String> {
    struct GcCandidate {
        image: String,
        label: String,
        created_at: Option<chrono::DateTime<chrono::Utc>>,
    }

    struct GcTarget<'a> {
        image: String,
        label: String,
        orch: &'a dyn VmOrchestrator,
    }

    struct StoppedExecutorTarget<'a> {
        vm_id: String,
        name: String,
        kind: &'static str,
        image: Option<String>,
        orch: &'a dyn VmOrchestrator,
    }

    struct StoppedExecutorFailure {
        vm_id: Option<String>,
        name: Option<String>,
        orchestrator: String,
        error: String,
    }

    struct ImageStoreResidue<'a> {
        path: PathBuf,
        orch: &'a dyn VmOrchestrator,
    }

    struct ImageStoreReconcileFailure {
        orchestrator: String,
        path: Option<PathBuf>,
        error: String,
    }

    let mut out = String::new();
    let mut to_delete: Vec<GcTarget<'_>> = Vec::new();
    let mut older_than_skipped_backends: Vec<&str> = Vec::new();
    let mut image_store_residue = Vec::new();
    let mut removed_image_store_residue = Vec::new();
    let mut image_store_reconcile_failures = Vec::new();

    // Validate every argument before invoking backend reconciliation because
    // non-dry-run reconciliation can remove crash residue immediately.
    let cutoff: Option<chrono::DateTime<chrono::Utc>> = match &args.older_than {
        Some(s) => Some(chrono::Utc::now() - parse_human_duration(s)?),
        None => None,
    };

    for orch in orchestrators {
        match orch.reconcile_image_store(ah_vm::VmImageStoreReconcileOptions {
            stale_after: residue_stale_after,
            dry_run: args.dry_run,
        }) {
            Ok(report) => {
                image_store_residue.extend(
                    report
                        .candidates
                        .into_iter()
                        .map(|path| ImageStoreResidue { path, orch: *orch }),
                );
                removed_image_store_residue.extend(
                    report.removed.into_iter().map(|path| ImageStoreResidue { path, orch: *orch }),
                );
                image_store_reconcile_failures.extend(report.failures.into_iter().map(|failure| {
                    ImageStoreReconcileFailure {
                        orchestrator: orch.id().to_string(),
                        path: Some(failure.path),
                        error: failure.error,
                    }
                }));
            }
            Err(error) => image_store_reconcile_failures.push(ImageStoreReconcileFailure {
                orchestrator: orch.id().to_string(),
                path: None,
                error: error.to_string(),
            }),
        }
    }

    for orch in orchestrators {
        let images = match orch.list_images() {
            Ok(images) => images,
            Err(_) => continue,
        };

        let mut candidates = Vec::new();
        for image in images {
            let label = image_gc_label(&image);
            if !image_gc_is_retention_candidate(&label) {
                continue;
            }

            let created_at = match orch.image_created_at(&image) {
                Ok(created_at) => Some(created_at),
                Err(ah_vm::VmError::NotAvailable(_)) => {
                    if cutoff.is_some() {
                        older_than_skipped_backends.push(orch.id());
                    }
                    None
                }
                Err(_) if cutoff.is_some() => {
                    // Treat unknown / lookup failures conservatively when
                    // an age cutoff is requested: skip the candidate rather
                    // than deleting on ambiguous metadata.
                    continue;
                }
                Err(_) => None,
            };

            if let Some(cutoff_ts) = cutoff {
                match created_at {
                    Some(created_at) if created_at <= cutoff_ts => {}
                    Some(_) => continue,
                    None if args.keep.is_some() => {}
                    None => continue,
                }
            }

            candidates.push(GcCandidate {
                image,
                label,
                created_at,
            });
        }

        candidates.sort_by(|a, b| match (a.created_at, b.created_at) {
            (Some(a_ts), Some(b_ts)) => a_ts.cmp(&b_ts).then_with(|| a.label.cmp(&b.label)),
            (Some(_), None) => std::cmp::Ordering::Greater,
            (None, Some(_)) => std::cmp::Ordering::Less,
            (None, None) => a.label.cmp(&b.label),
        });

        if let Some(keep) = args.keep {
            if candidates.len() > keep {
                let drop_count = candidates.len() - keep;
                for image in candidates.into_iter().take(drop_count) {
                    to_delete.push(GcTarget {
                        image: image.image,
                        label: image.label,
                        orch: *orch,
                    });
                }
            }
        } else if cutoff.is_some() {
            // --older-than without --keep: queue every age-filtered
            // candidate for deletion.
            for image in candidates {
                to_delete.push(GcTarget {
                    image: image.image,
                    label: image.label,
                    orch: *orch,
                });
            }
        }
    }

    let mut stopped_executor_targets: Vec<StoppedExecutorTarget<'_>> = Vec::new();
    let mut stopped_executor_failures = Vec::new();
    if args.prune_stopped_executors {
        for orch in orchestrators {
            let vms = match orch.list_vms() {
                Ok(vms) => vms,
                Err(e) => {
                    stopped_executor_failures.push(StoppedExecutorFailure {
                        vm_id: None,
                        name: None,
                        orchestrator: orch.id().to_string(),
                        error: e.to_string(),
                    });
                    continue;
                }
            };

            for vm in vms {
                if vm.state != ah_vm::VmState::Stopped {
                    continue;
                }
                let Some(kind) = prunable_stopped_devcontainer_resource_kind(&vm.name) else {
                    continue;
                };
                let image = match orch.vm_image(&vm.id) {
                    Ok(image) => image,
                    Err(e) => {
                        stopped_executor_failures.push(StoppedExecutorFailure {
                            vm_id: Some(vm.id.clone()),
                            name: Some(vm.name.clone()),
                            orchestrator: orch.id().to_string(),
                            error: e.to_string(),
                        });
                        None
                    }
                };
                stopped_executor_targets.push(StoppedExecutorTarget {
                    vm_id: vm.id,
                    name: vm.name,
                    kind,
                    image,
                    orch: *orch,
                });
            }
        }
    }

    if json {
        let mut candidates = to_delete
            .iter()
            .map(|target| {
                serde_json::json!({
                    "kind": "image",
                    "image": target.image.as_str(),
                    "label": target.label.as_str(),
                    "orchestrator": target.orch.id(),
                })
            })
            .collect::<Vec<_>>();
        let image_candidate_count = candidates.len();
        candidates.extend(image_store_residue.iter().map(|target| {
            serde_json::json!({
                "kind": "interrupted-image-operation",
                "path": target.path,
                "orchestrator": target.orch.id(),
            })
        }));
        let stopped_executor_candidates = stopped_executor_targets
            .iter()
            .map(|target| {
                serde_json::json!({
                    "vm_id": target.vm_id.as_str(),
                    "name": target.name.as_str(),
                    "kind": target.kind,
                    "image": target.image.as_deref(),
                    "orchestrator": target.orch.id(),
                })
            })
            .collect::<Vec<_>>();
        let mut deleted = removed_image_store_residue
            .iter()
            .map(|target| {
                serde_json::json!({
                    "kind": "interrupted-image-operation",
                    "path": target.path,
                    "orchestrator": target.orch.id(),
                })
            })
            .collect::<Vec<_>>();
        let mut failures = image_store_reconcile_failures
            .iter()
            .map(|failure| {
                serde_json::json!({
                    "kind": "image-store-reconciliation",
                    "orchestrator": failure.orchestrator,
                    "path": failure.path,
                    "error": failure.error,
                })
            })
            .collect::<Vec<_>>();
        let mut pruned_stopped_executors = Vec::new();
        let mut stopped_executor_failures_json = stopped_executor_failures
            .iter()
            .map(|failure| {
                serde_json::json!({
                    "vm_id": failure.vm_id.as_deref(),
                    "name": failure.name.as_deref(),
                    "orchestrator": failure.orchestrator.as_str(),
                    "error": failure.error.as_str(),
                })
            })
            .collect::<Vec<_>>();
        if !args.dry_run {
            for target in &stopped_executor_targets {
                match target.orch.delete_vm(&target.vm_id, true) {
                    Ok(()) => pruned_stopped_executors.push(serde_json::json!({
                        "vm_id": target.vm_id.as_str(),
                        "name": target.name.as_str(),
                        "kind": target.kind,
                        "image": target.image.as_deref(),
                        "orchestrator": target.orch.id(),
                    })),
                    Err(e) => stopped_executor_failures_json.push(serde_json::json!({
                        "vm_id": target.vm_id.as_str(),
                        "name": target.name.as_str(),
                        "kind": target.kind,
                        "image": target.image.as_deref(),
                        "orchestrator": target.orch.id(),
                        "error": e.to_string(),
                    })),
                }
            }
            for target in &to_delete {
                match target.orch.delete_image(&target.image) {
                    Ok(()) => deleted.push(serde_json::json!({
                        "image": target.image.as_str(),
                        "label": target.label.as_str(),
                        "orchestrator": target.orch.id(),
                    })),
                    Err(e) => failures.push(serde_json::json!({
                        "image": target.image.as_str(),
                        "label": target.label.as_str(),
                        "orchestrator": target.orch.id(),
                        "error": e.to_string(),
                    })),
                }
            }
        }
        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "command": "ah vm gc",
            "dry_run": args.dry_run,
            "keep": args.keep,
            "older_than": args.older_than,
            "prune_stopped_executors": args.prune_stopped_executors,
            "candidate_count": candidates.len(),
            "image_candidate_count": image_candidate_count,
            "image_store_residue_candidate_count": image_store_residue.len(),
            "candidates": candidates,
            "stopped_executor_candidate_count": stopped_executor_candidates.len(),
            "stopped_executor_candidates": stopped_executor_candidates,
            "pruned_stopped_executor_count": pruned_stopped_executors.len(),
            "pruned_stopped_executors": pruned_stopped_executors,
            "stopped_executor_failure_count": stopped_executor_failures_json.len(),
            "stopped_executor_failures": stopped_executor_failures_json,
            "deleted_count": deleted.len(),
            "image_store_residue_removed_count": removed_image_store_residue.len(),
            "deleted": deleted,
            "failure_count": failures.len(),
            "failures": failures,
            "timestamp_skipped_backends": older_than_skipped_backends,
        }))? + "\n");
    }

    let has_gc_work = !to_delete.is_empty()
        || !stopped_executor_targets.is_empty()
        || !stopped_executor_failures.is_empty()
        || !image_store_residue.is_empty()
        || !image_store_reconcile_failures.is_empty();
    if !has_gc_work {
        out.push_str("Nothing to GC.\n");
    } else if args.dry_run {
        out.push_str("Would delete:\n");
        for target in &to_delete {
            out.push_str(&format!("  {} ({})\n", target.label, target.orch.id()));
        }
        for target in &image_store_residue {
            out.push_str(&format!(
                "  interrupted image operation {} ({})\n",
                target.path.display(),
                target.orch.id()
            ));
        }
        for failure in &image_store_reconcile_failures {
            out.push_str(&format!(
                "  Failed to inspect image-store residue{} on {}: {}\n",
                failure
                    .path
                    .as_ref()
                    .map(|path| format!(" {}", path.display()))
                    .unwrap_or_default(),
                failure.orchestrator,
                failure.error
            ));
        }
        if args.prune_stopped_executors {
            for target in &stopped_executor_targets {
                let image = target.image.as_deref().unwrap_or("<unknown image>");
                out.push_str(&format!(
                    "  stopped {} {} ({}, {}, {})\n",
                    target.kind,
                    target.name,
                    target.vm_id,
                    image,
                    target.orch.id()
                ));
            }
            for failure in &stopped_executor_failures {
                out.push_str(&format!(
                    "  Failed to inspect stopped executor on {}: {}\n",
                    failure.orchestrator, failure.error
                ));
            }
        }
    } else {
        for target in &removed_image_store_residue {
            out.push_str(&format!(
                "Deleted interrupted image operation {} ({}).\n",
                target.path.display(),
                target.orch.id()
            ));
        }
        for failure in &image_store_reconcile_failures {
            out.push_str(&format!(
                "Failed to reconcile image-store residue{} on {}: {}\n",
                failure
                    .path
                    .as_ref()
                    .map(|path| format!(" {}", path.display()))
                    .unwrap_or_default(),
                failure.orchestrator,
                failure.error
            ));
        }
        for target in &stopped_executor_targets {
            match target.orch.delete_vm(&target.vm_id, true) {
                Ok(()) => out.push_str(&format!(
                    "Deleted stopped {} {} ({}, {}).\n",
                    target.kind,
                    target.name,
                    target.vm_id,
                    target.orch.id()
                )),
                Err(e) => out.push_str(&format!(
                    "Failed to delete stopped {} {} ({}, {}): {e}\n",
                    target.kind,
                    target.name,
                    target.vm_id,
                    target.orch.id()
                )),
            }
        }
        for failure in &stopped_executor_failures {
            out.push_str(&format!(
                "Failed to inspect stopped executor on {}: {}\n",
                failure.orchestrator, failure.error
            ));
        }
        for target in &to_delete {
            match target.orch.delete_image(&target.image) {
                Ok(()) => out.push_str(&format!(
                    "Deleted {} ({}).\n",
                    target.label,
                    target.orch.id()
                )),
                Err(e) => out.push_str(&format!(
                    "Failed to delete {} ({}): {e}\n",
                    target.label,
                    target.orch.id()
                )),
            }
        }
    }
    if !older_than_skipped_backends.is_empty() {
        out.push_str(&format!(
            "NOTE: --older-than ignored for backend(s) without image timestamps: {}\n",
            older_than_skipped_backends.join(", ")
        ));
    }
    Ok(out)
}

fn image_gc_label(image: &str) -> String {
    Path::new(image)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(image)
        .to_string()
}

fn image_gc_is_retention_candidate(label: &str) -> bool {
    if !label.starts_with("ah-") {
        return false;
    }
    let stem = Path::new(label).file_stem().and_then(|name| name.to_str()).unwrap_or(label);
    !stem.ends_with("-base")
}

fn prunable_stopped_devcontainer_resource_kind(name: &str) -> Option<&'static str> {
    if name.starts_with("ah-dc-") {
        Some("executor")
    } else if name.starts_with("ah-flatten-") {
        Some("image-flatten helper")
    } else {
        None
    }
}

/// SC22 C1d: parse durations like `30m`, `12h`, `7d`, `2w`. The
/// recipe-driver retention spec accepts the same vocabulary for
/// `keep_for`, so the CLI parser mirrors it.
fn parse_human_duration(s: &str) -> Result<chrono::Duration> {
    let s = s.trim();
    if s.is_empty() {
        bail!("--older-than: empty duration");
    }
    let (num_part, unit_part) = match s.find(|c: char| c.is_alphabetic()) {
        Some(idx) => (&s[..idx], &s[idx..]),
        None => bail!("--older-than '{s}': missing unit (e.g. 7d, 12h, 30m)"),
    };
    let n: i64 = num_part
        .parse()
        .with_context(|| format!("--older-than '{s}': invalid number '{num_part}'"))?;
    if n < 0 {
        bail!("--older-than '{s}': duration must be non-negative");
    }
    match unit_part {
        "s" | "sec" | "seconds" => Ok(chrono::Duration::seconds(n)),
        "m" | "min" | "minutes" => Ok(chrono::Duration::minutes(n)),
        "h" | "hr" | "hours" => Ok(chrono::Duration::hours(n)),
        "d" | "day" | "days" => Ok(chrono::Duration::days(n)),
        "w" | "week" | "weeks" => Ok(chrono::Duration::weeks(n)),
        other => bail!("--older-than '{s}': unknown unit '{other}' (use s/m/h/d/w)"),
    }
}

/// Implementation of `ah vm promote`.
///
/// SC22 C1a: walks the available orchestrators and dispatches to the
/// first one that owns `args.image`, then calls
/// [`VmOrchestrator::tag_image`] to repoint the alias. Backends that
/// don't implement `tag_image` return [`VmError::NotAvailable`]; the
/// CLI surfaces that as a clear "backend does not support promote"
/// message so the operator knows to switch backends rather than
/// re-run with different flags.
pub fn run_vm_promote(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmPromoteArgs,
) -> Result<String> {
    let mut last_err: Option<String> = None;
    for orch in orchestrators {
        match orch.tag_image(&args.image, &args.to) {
            Ok(()) => {
                return Ok(format!(
                    "Promoted '{}' → '{}' on {} (backend: {})\n",
                    args.image,
                    args.to,
                    orch.name(),
                    orch.id()
                ));
            }
            Err(ah_vm::VmError::NotFound(_)) => {
                // Try the next orchestrator — the image may live in a
                // sibling backend's store.
                continue;
            }
            Err(ah_vm::VmError::NotAvailable(backend)) => {
                last_err = Some(format!(
                    "backend '{backend}' does not support `tag_image` (`ah vm promote`)"
                ));
                continue;
            }
            Err(other) => {
                bail!(
                    "tag_image on {} failed for '{}' → '{}': {}",
                    orch.id(),
                    args.image,
                    args.to,
                    other
                );
            }
        }
    }
    if let Some(msg) = last_err {
        bail!(
            "ah vm promote: image '{}' not found in any orchestrator that supports tagging ({})",
            args.image,
            msg
        );
    }
    bail!(
        "ah vm promote: image '{}' not found in any orchestrator's image store",
        args.image
    )
}

/// Implementation of `ah vm inspect`.
pub fn run_vm_inspect(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmInspectArgs,
) -> Result<String> {
    for orch in orchestrators {
        if let Ok(digest) = orch.image_digest(&args.image) {
            let mut out = String::new();
            out.push_str(&format!("image:  {}\n", args.image));
            out.push_str(&format!("backend: {}\n", orch.id()));
            out.push_str(&format!("digest: {digest}\n"));
            return Ok(out);
        }
    }
    Ok(format!(
        "image '{}' not found in any orchestrator's image store\n",
        args.image
    ))
}

/// Implementation of `ah vm shell`.
///
/// SC22 C1b: clone the image to an ephemeral name, boot it, drop the
/// operator into an SSH shell, then stop + delete the ephemeral VM
/// when the shell exits. The clone-vs-bare-`tart run` distinction
/// matters: a bare run mutates the source bundle (Tart's `tart run`
/// snapshots changes back into the image), which would silently
/// poison a Layer-3 base on disk.
///
/// The orchestrator surface already exposes the primitives we need:
/// `create_vm` (Tart: clones the OCI golden), `start_vm` (Tart:
/// `tart run` in background + wait for SSH), `ssh_endpoint`,
/// `stop_vm`, `delete_vm`. We assemble them here so the user-facing
/// CLI doesn't have to know the backend's idiom.
pub fn run_vm_shell<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmShellArgs,
) -> Result<String> {
    use std::process::Command;

    if orch.id() == "docker" {
        return run_container_image_shell(&args.image, args.user.as_deref());
    }

    let ephemeral_name = ephemeral_shell_name(&args.image);
    let opts = vm_shell_create_options(&args.image, &ephemeral_name, args.user.as_deref());

    let vm_id = orch.create_vm(&opts).with_context(|| {
        format!(
            "create ephemeral VM '{ephemeral_name}' from image '{}'",
            args.image
        )
    })?;

    // RAII-style cleanup: even on SSH failure (or panic in the SSH
    // child), make sure we tear the ephemeral down.
    let cleanup_orch = orch.clone();
    let cleanup_id = vm_id.clone();
    let _guard = scopeguard::guard((), move |()| {
        // Best-effort: log the failure but never let teardown panic.
        if let Err(e) = cleanup_orch.stop_vm(&cleanup_id, true) {
            tracing::warn!(vm = %cleanup_id, error = %e, "ah vm shell: stop_vm failed during teardown");
        }
        if let Err(e) = cleanup_orch.delete_vm(&cleanup_id, true) {
            tracing::warn!(vm = %cleanup_id, error = %e, "ah vm shell: delete_vm failed during teardown");
        }
    });

    orch.start_vm(&vm_id)
        .with_context(|| format!("start ephemeral VM '{ephemeral_name}'"))?;

    let endpoint = orch
        .ssh_endpoint(&vm_id)
        .with_context(|| format!("resolve SSH endpoint for '{ephemeral_name}'"))?;

    let mut ssh_cmd = Command::new("ssh");
    ssh_cmd
        .args(vm_shell_ssh_args(&endpoint, args.user.as_deref()))
        // Keep the operator's terminal interactive: inherit stdio.
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());

    let status = ssh_cmd
        .status()
        .with_context(|| format!("invoke ssh to {ephemeral_name}@{}", endpoint.host))?;
    // The guard above runs as we return.
    let exit_label = status
        .code()
        .map(|c| format!("exit {c}"))
        .unwrap_or_else(|| "signal-killed".to_string());
    Ok(format!(
        "ah vm shell {}: ephemeral '{ephemeral_name}' booted; ssh session {exit_label}; ephemeral torn down\n",
        args.image
    ))
}

fn vm_shell_create_options<'a>(
    image: &'a str,
    ephemeral_name: &'a str,
    ssh_user: Option<&'a str>,
) -> ah_vm::VmCreateOptions<'a> {
    ah_vm::VmCreateOptions {
        name: Some(ephemeral_name),
        image,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        ssh_user,
        cloud_init: None,
    }
}

fn vm_shell_ssh_args(endpoint: &ah_vm::SshEndpoint, user_override: Option<&str>) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-p"),
        OsString::from(endpoint.port.to_string()),
        OsString::from("-o"),
        OsString::from("StrictHostKeyChecking=no"),
        OsString::from("-o"),
        OsString::from("UserKnownHostsFile=/dev/null"),
        OsString::from("-o"),
        OsString::from("ConnectTimeout=10"),
    ];

    if let Some(key) = endpoint.identity_file.as_ref() {
        args.extend([
            OsString::from("-o"),
            OsString::from("BatchMode=yes"),
            OsString::from("-o"),
            OsString::from("IdentitiesOnly=yes"),
            OsString::from("-i"),
            key.as_os_str().to_os_string(),
        ]);
    }

    let user = user_override.unwrap_or(&endpoint.user);
    args.push(OsString::from(format!("{user}@{}", endpoint.host)));
    args
}

fn run_container_image_shell(image: &str, user: Option<&str>) -> Result<String> {
    let runtime = resolve_container_runtime_for_image(image)?;
    let ephemeral_name = ephemeral_shell_name(image);
    let create_args = container_runtime_create_args(&ephemeral_name, image);
    let create_output = std::process::Command::new(&runtime)
        .args(&create_args)
        .output()
        .with_context(|| format!("invoke {runtime} {}", create_args.join(" ")))?;
    if !create_output.status.success() {
        bail!(
            "{} {} failed: {}",
            runtime,
            create_args.join(" "),
            String::from_utf8_lossy(&create_output.stderr).trim()
        );
    }

    let vm_id = String::from_utf8_lossy(&create_output.stdout).trim().to_string();
    let vm_id = if vm_id.is_empty() {
        ephemeral_name.clone()
    } else {
        vm_id
    };

    let cleanup_runtime = runtime.clone();
    let cleanup_id = vm_id.clone();
    let _guard = scopeguard::guard((), move |()| {
        let status = std::process::Command::new(&cleanup_runtime)
            .args(["rm", "-f", cleanup_id.as_str()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if let Err(error) = status {
            tracing::warn!(
                container = %cleanup_id,
                error = %error,
                "ah vm shell: container cleanup failed to start"
            );
        }
    });

    let start_output = std::process::Command::new(&runtime)
        .args(["start", vm_id.as_str()])
        .output()
        .with_context(|| format!("invoke {runtime} start {vm_id}"))?;
    if !start_output.status.success() {
        bail!(
            "{} start {} failed with status {}: {}",
            runtime,
            vm_id,
            start_output.status,
            String::from_utf8_lossy(&start_output.stderr).trim()
        );
    }

    let status = run_container_runtime_shell(&runtime, &vm_id, user)
        .with_context(|| format!("open container shell for '{ephemeral_name}'"))?;
    let exit_label = status
        .code()
        .map(|c| format!("exit {c}"))
        .unwrap_or_else(|| "signal-killed".to_string());
    Ok(format!(
        "ah vm shell {image}: ephemeral '{ephemeral_name}' booted; container shell {exit_label}; ephemeral torn down\n"
    ))
}

fn run_container_runtime_shell(
    runtime: &str,
    vm_id: &str,
    user: Option<&str>,
) -> Result<std::process::ExitStatus> {
    use std::io::IsTerminal as _;
    use std::process::Command;

    let allocate_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let args = container_runtime_shell_args(vm_id, user, allocate_tty);
    Command::new(runtime)
        .args(&args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .with_context(|| format!("invoke {runtime} {}", args.join(" ")))
}

fn resolve_container_runtime_for_image(image: &str) -> Result<String> {
    if let Ok(runtime) = std::env::var("AH_VM_CONTAINER_RUNTIME") {
        let trimmed = runtime.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    for candidate in ["docker", "podman", "nerdctl"] {
        if std::process::Command::new(candidate)
            .args(["image", "inspect", image])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
        {
            return Ok(candidate.to_string());
        }
    }

    bail!("container runtime for image '{image}' not found; tried docker, podman, and nerdctl")
}

fn container_runtime_create_args(name: &str, image: &str) -> Vec<String> {
    vec![
        "create".to_string(),
        "--name".to_string(),
        name.to_string(),
        "--entrypoint".to_string(),
        "/bin/sh".to_string(),
        image.to_string(),
        "-lc".to_string(),
        "trap 'exit 0' TERM INT; while :; do sleep 3600; done".to_string(),
    ]
}

fn container_runtime_shell_args(
    vm_id: &str,
    user: Option<&str>,
    allocate_tty: bool,
) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    args.push(if allocate_tty { "-it" } else { "-i" }.to_string());
    if let Some(user) = user {
        args.push("--user".to_string());
        args.push(user.to_string());
    }
    args.push(vm_id.to_string());
    args.push("/bin/sh".to_string());
    args.push("-lc".to_string());
    args.push("exec \"${SHELL:-/bin/sh}\" -l".to_string());
    args
}

/// SC22 C1b: deterministic-but-unique ephemeral VM name. Includes the
/// process id + a wall-clock timestamp so two concurrent
/// `ah vm shell` invocations on the same image don't collide on the
/// VM registry.
fn ephemeral_shell_name(image: &str) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let stem = image.replace([':', '/', '@'], "-");
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let pid = std::process::id();
    format!("ah-shell-{stem}-{ts}-{pid}")
}

/// Implementation of `ah vm import`.
///
/// SC22 C1c: dispatch to the matching backend command:
///
/// - Tart: `tart import <path> <name>` (Tart's own loader).
/// - Other backends: call the backend import hook when implemented.
pub fn run_vm_import<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmImportArgs,
) -> Result<String> {
    use std::process::Command;

    if !args.path.exists() {
        bail!(
            "ah vm import: source artifact does not exist: {}",
            args.path.display()
        );
    }

    // Tart owns a native importer. Other backends use the trait hook
    // so the CLI stays decoupled from backend-specific image stores.
    match orch.id() {
        "tart" | "tart-macos" | "tart-linux-arm" => {
            let status = Command::new("tart")
                .arg("import")
                .arg(&args.path)
                .arg(&args.as_name)
                .status()
                .context("invoke `tart import`")?;
            if !status.success() {
                bail!(
                    "tart import {} {} exited with status {}",
                    args.path.display(),
                    args.as_name,
                    status
                );
            }
            Ok(format!(
                "Imported {} as '{}' (backend: tart)\n",
                args.path.display(),
                args.as_name
            ))
        }
        other => match orch.import_image(&args.path, &args.as_name) {
            Ok(alias) => Ok(format!(
                "Imported {} as '{}' (backend: {other})\n",
                args.path.display(),
                alias
            )),
            Err(ah_vm::VmError::NotAvailable(_)) => bail!(
                "ah vm import: backend '{other}' has no documented import primitive; \
                 load the artifact via the backend's native tool and then run \
                 `ah vm inspect <name>` to confirm registration"
            ),
            Err(err) => Err(err).context(format!(
                "import {} as '{}' via backend '{other}'",
                args.path.display(),
                args.as_name
            )),
        },
    }
}

/// Implementation of `ah vm starting-point` (SC11 Layer-4).
///
/// Drives the Layer-3 project recipe + materialises a Layer-4
/// per-commit image tagged
/// `<recipe.name>-startingpoint-<sha>-<materialization-hash>`. The substance mirrors
/// `scripts/dev-vm/stages/agent-harbor-starting-point.sh` for Linux
/// VM and devcontainer recipes.
///
/// The handler accepts the orchestrator via Arc (matching every other
/// `run_vm_*` function) so tests can inject a mock. The actual
/// invocation re-uses [`run_vm_build`] under the hood with an
/// overridden tag derived from the current commit SHA — this
/// guarantees the Layer-4 build inherits all the recipe-driver
/// machinery (cache-key, docker dispatch, build context skips) the
/// Layer-3 build already uses.
pub fn run_vm_starting_point<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmStartingPointArgs,
    start_dir: Option<&Path>,
    json: bool,
) -> Result<String> {
    // 1. Resolve recipe.
    let recipe_path = match &args.from_recipe {
        Some(p) => p.clone(),
        None => discover_recipe(start_dir)?,
    };

    // 2. Compute the per-commit / dirty tag suffix.
    let mode = match (args.clean, args.dirty) {
        (true, false) | (false, false) => "clean",
        (false, true) => "dirty",
        (true, true) => bail!("--clean and --dirty are mutually exclusive"),
    };
    let target_ref = args.r#ref.clone().unwrap_or_else(|| "HEAD".to_string());

    // Resolve commit SHA for the tag. For dirty mode, append a `dirty`
    // marker so two starting points at the same commit (one clean,
    // one dirty) don't collide.
    let workdir = start_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let resolved_commit = resolve_git_commit(&workdir, &target_ref);
    let materialized_ref = resolved_commit.as_deref().unwrap_or(target_ref.as_str());
    let sha_output = resolved_commit
        .as_deref()
        .and_then(|commit| short_git_commit(&workdir, commit))
        .unwrap_or_else(|| "unknown".to_string());

    let recipe_bytes = std::fs::read(&recipe_path)
        .with_context(|| format!("read recipe {}", recipe_path.display()))?;
    let recipe =
        Recipe::from_str(std::str::from_utf8(&recipe_bytes).context("recipe is not UTF-8")?)
            .with_context(|| format!("parse recipe {}", recipe_path.display()))?;
    let recipe_root = recipe_root_for_path(&recipe_path);
    let ah_digest = self_digest().unwrap_or_else(|_| "unknown".to_string());
    let dry_run_materialization_key =
        starting_point_materialization_key(StartingPointMaterializationKeyInput {
            recipe_bytes: &recipe_bytes,
            recipe: &recipe,
            recipe_root: &recipe_root,
            mode,
            target_ref: materialized_ref,
            sha_output: &sha_output,
            layer3_fingerprint: None,
            ah_digest: &ah_digest,
            additional_host_files: &[],
        });
    let dry_run_tag_suffix =
        starting_point_tag_suffix(mode, &sha_output, &dry_run_materialization_key);

    // 3. In dry-run mode, render the plan and exit.
    if args.dry_run {
        let kind = match recipe.base.kind {
            ah_vm_recipe::BaseKind::Devcontainer => "devcontainer",
            ah_vm_recipe::BaseKind::Vm => "vm",
        };
        if json {
            return Ok(serde_json::to_string_pretty(&serde_json::json!({
                "command": "ah vm starting-point",
                "dry_run": true,
                "recipe": recipe_path,
                "base": {
                    "image": recipe.base.image,
                    "kind": kind,
                },
                "mode": mode,
                "ref": target_ref,
                "resolved_ref": materialized_ref,
                "sha": sha_output,
                "tag": dry_run_tag_suffix,
                "rebuild": args.rebuild,
                "materialization_key": dry_run_materialization_key,
                "stage": AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT,
                "env": {
                    "AH_STARTING_POINT_MODE": "<mode>",
                    "AH_STARTING_POINT_REF": materialized_ref,
                    "AH_STARTING_POINT_BUILD_COMMAND": recipe_stage_env_value(&recipe, "AH_STARTING_POINT_BUILD_COMMAND")
                        .unwrap_or_else(|| "cargo check --workspace --all-targets --locked".to_string()),
                    "AH_STARTING_POINT_BUNDLE_MANIFEST": STARTING_POINT_BUNDLE_MANIFEST_DEST,
                    "AH_WORKSPACE_DELTA_FILE": STARTING_POINT_DELTA_DEST,
                    "AH_WORKSPACE_DELTA_APPLIED": "<optional dirty-mode override when the delta was already applied>",
                },
                "dirty_source_provisioning": "workspace-source ah-workspace-delta payload, including non-ignored untracked files, copied as a stage host_file and applied inside the target environment; direct host-share rsync is not supported",
            }))? + "\n");
        }

        let mut out = String::new();
        out.push_str(&format!(
            "ah vm starting-point (DRY RUN)\n  recipe: {}\n  base:   {} ({})\n  mode:   {}\n  ref:    {}\n  sha:    {}\n  tag:    {}\n",
            recipe_path.display(),
            recipe.base.image,
            kind,
            mode,
            target_ref,
            sha_output,
            dry_run_tag_suffix,
        ));
        out.push_str(
            "\nIn-guest stage that would be invoked: \
             scripts/dev-vm/stages/agent-harbor-starting-point.sh\n\
             with AH_STARTING_POINT_MODE=<mode> AH_STARTING_POINT_REF=<ref>.\n\
             Dirty mode copies a serialized workspace-source ah-workspace-delta \
             payload into the target environment and applies it there; direct \
             host-share rsync is not supported.\n",
        );
        return Ok(out);
    }

    if recipe.base.kind == BaseKind::Vm && !recipe.base.family.starts_with("linux-") {
        bail!(
            "VM recipe starting-point materialization is currently supported for \
             Linux VM recipes only; recipe family '{}' needs a substrate-specific \
             Layer-4 stage. Use a Linux VM/devcontainer recipe or --dry-run.",
            recipe.base.family
        );
    }
    let resolved_commit = resolved_commit.with_context(|| {
        format!(
            "resolve {mode} starting-point ref '{}' in {}",
            target_ref,
            workdir.display()
        )
    })?;
    let repo_url = starting_point_repo_url(&recipe_root);
    let repo_url_aliases = starting_point_repo_url_aliases(&recipe_root);
    let artifact_kind = artifact_kind_for_recipe(&recipe);
    let provider = artifact_provider_for_recipe(&recipe, orch.id());
    let execution_environment = execution_environment_for_recipe(&recipe, orch.id());
    let architecture = architecture_for_recipe(&recipe, std::env::consts::ARCH);

    let layer4_candidates = if args.rebuild || !layer4_artifact_store_enabled() {
        Vec::new()
    } else {
        match find_layer4_candidates_blocking(
            repo_url_aliases.clone(),
            artifact_kind,
            execution_environment.clone(),
            architecture.clone(),
        ) {
            Ok(candidates) => candidates,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "failed to query Layer-4 starting-point artifacts; falling back to Layer-3"
                );
                Vec::new()
            }
        }
    };

    let clean_preflight_candidate = (mode == "clean")
        .then(|| {
            let clean_candidates = layer4_candidates
                .iter()
                .filter(|candidate| candidate.record_kind == "clean-build")
                .cloned()
                .collect::<Vec<_>>();
            select_best_layer4_ancestor(
                &resolved_commit,
                &clean_candidates,
                |ancestor, descendant| git_ancestor_distance(&workdir, ancestor, descendant),
            )
        })
        .flatten();
    let mut known_available_layer4_artifacts = BTreeSet::new();
    let mut stale_layer4_artifacts = BTreeSet::new();
    let mut stale_same_commit_materialization = false;
    if let Some(candidate) = clean_preflight_candidate.as_ref() {
        let parent = Layer4ParentDecision {
            kind: Layer4ParentKind::Layer4Ancestor,
            record_id: Some(candidate.record_id.clone()),
            artifact_identity: candidate.artifact_identity.clone(),
            parent_artifact_identity: candidate.parent_artifact_identity.clone(),
            provider_reference: candidate.provider_reference.clone(),
            resolved_source_commit: candidate.resolved_source_commit.clone(),
            recipe_cache_key: candidate.recipe_cache_key.clone(),
            reason: "nearest reusable Layer-4 ancestor".to_string(),
        };
        if layer4_parent_provider_image_available(orch.as_ref(), &parent)? {
            known_available_layer4_artifacts.insert(candidate.artifact_identity.clone());
        } else {
            tracing::warn!(
                record_id = ?parent.record_id,
                image = %parent.provider_reference,
                "Layer-4 starting-point artifact record is stale in the selected backend; ignoring it"
            );
            stale_same_commit_materialization = candidate.resolved_source_commit == resolved_commit;
            stale_layer4_artifacts.insert(candidate.artifact_identity.clone());
        }
    }

    let mut starting_point_host_files =
        prepare_starting_point_git_bundles(&recipe_root, &resolved_commit, &sha_output)?;
    if mode == "dirty" {
        starting_point_host_files.extend(prepare_starting_point_dirty_delta(
            &recipe_root,
            &workdir,
            &resolved_commit,
        )?);
    }
    let requested_record_kind = if mode == "dirty" {
        "dirty"
    } else {
        "clean-build"
    };
    let exact_candidate_pool = if mode == "clean" {
        clean_preflight_candidate
            .iter()
            .filter(|candidate| {
                known_available_layer4_artifacts.contains(&candidate.artifact_identity)
            })
            .cloned()
            .collect::<Vec<_>>()
    } else {
        layer4_candidates.clone()
    };
    let exact_candidates = select_exact_layer4_materializations(
        &resolved_commit,
        requested_record_kind,
        &exact_candidate_pool,
        |parent_artifact_identity| {
            starting_point_materialization_key(StartingPointMaterializationKeyInput {
                recipe_bytes: &recipe_bytes,
                recipe: &recipe,
                recipe_root: &recipe_root,
                mode,
                target_ref: &resolved_commit,
                sha_output: &sha_output,
                layer3_fingerprint: Some(parent_artifact_identity),
                ah_digest: &ah_digest,
                additional_host_files: &starting_point_host_files,
            })
        },
    );
    let mut stale_exact_materialization = stale_same_commit_materialization;
    for exact_candidate in exact_candidates {
        let existing_layer4 = Layer4ParentDecision {
            kind: Layer4ParentKind::Layer4Ancestor,
            record_id: Some(exact_candidate.record_id),
            artifact_identity: exact_candidate.artifact_identity,
            parent_artifact_identity: exact_candidate.parent_artifact_identity,
            provider_reference: exact_candidate.provider_reference,
            resolved_source_commit: exact_candidate.resolved_source_commit,
            recipe_cache_key: exact_candidate.recipe_cache_key,
            reason: "exact Layer-4 materialization key match".to_string(),
        };
        if known_available_layer4_artifacts.contains(&existing_layer4.artifact_identity)
            || layer4_parent_provider_image_available(orch.as_ref(), &existing_layer4)?
        {
            let existing_cache_key = existing_layer4
                .recipe_cache_key
                .clone()
                .context("exact Layer-4 materialization is missing its cache key")?;
            let existing_tag_suffix =
                starting_point_tag_suffix(mode, &sha_output, &existing_cache_key);
            if json {
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "command": "ah vm starting-point",
                    "dry_run": false,
                    "mode": mode,
                    "ref": target_ref,
                    "resolved_ref": resolved_commit,
                    "sha": sha_output,
                    "tag": existing_tag_suffix,
                    "materialization_key": existing_cache_key.clone(),
                    "parent_layer": {
                        "kind": layer4_parent_kind_label(existing_layer4.kind),
                        "record_id": existing_layer4.record_id.clone(),
                        "artifact_identity": existing_layer4.artifact_identity.clone(),
                        "parent_artifact_identity": existing_layer4.parent_artifact_identity.clone(),
                        "image": existing_layer4.provider_reference.clone(),
                        "resolved_source_commit": existing_layer4.resolved_source_commit.clone(),
                        "recipe_cache_key": existing_layer4.recipe_cache_key.clone(),
                        "reason": "Layer-4 artifact already matches requested commit and materialization key",
                    },
                    "layer3": {
                        "status": "skipped",
                        "reason": "Layer-4 artifact already matches requested commit and materialization key",
                        "parent_artifact_identity": existing_layer4.parent_artifact_identity.clone(),
                    },
                    "build": {
                        "image": existing_layer4.provider_reference.clone(),
                        "cache_key": existing_cache_key.clone(),
                        "cache_hit": true,
                        "status": "cache-hit",
                        "stages": [],
                    },
                    "artifact": {
                        "id": existing_layer4.record_id.clone(),
                        "artifact_identity": existing_layer4.artifact_identity.clone(),
                        "parent_artifact_identity": existing_layer4.parent_artifact_identity.clone(),
                        "resolved_source_commit": existing_layer4.resolved_source_commit.clone(),
                        "recipe_cache_key": existing_layer4.recipe_cache_key.clone(),
                    },
                    "retention": {
                        "deleted_count": 0,
                        "deleted": [],
                        "failure_count": 0,
                        "failures": [],
                    },
                }))? + "\n");
            }
            return Ok(format!(
                "ah vm starting-point: mode={mode} ref={target_ref} sha={sha_output}\n\
                 cache hit: image {}\n",
                existing_layer4.provider_reference
            ));
        } else {
            tracing::warn!(
                record_id = ?existing_layer4.record_id,
                image = %existing_layer4.provider_reference,
                "exact Layer-4 starting-point artifact is stale in the selected backend; trying another exact artifact or rebuilding"
            );
            stale_exact_materialization = true;
            stale_layer4_artifacts.insert(existing_layer4.artifact_identity);
        }
    }

    let clean_layer4_candidates = layer4_candidates
        .iter()
        .filter(|candidate| candidate.record_kind == "clean-build")
        .filter(|candidate| !stale_layer4_artifacts.contains(&candidate.artifact_identity))
        .cloned()
        .collect::<Vec<_>>();
    let same_commit_clean_artifact_unusable = mode == "clean"
        && clean_preflight_candidate
            .as_ref()
            .is_some_and(|candidate| candidate.resolved_source_commit == resolved_commit);
    let mut layer4_parent = if same_commit_clean_artifact_unusable {
        None
    } else {
        select_best_layer4_ancestor(
            &resolved_commit,
            &clean_layer4_candidates,
            |ancestor, descendant| git_ancestor_distance(&workdir, ancestor, descendant),
        )
        .map(|candidate| Layer4ParentDecision {
            kind: Layer4ParentKind::Layer4Ancestor,
            record_id: Some(candidate.record_id),
            artifact_identity: candidate.artifact_identity,
            parent_artifact_identity: candidate.parent_artifact_identity,
            provider_reference: candidate.provider_reference,
            resolved_source_commit: candidate.resolved_source_commit,
            recipe_cache_key: candidate.recipe_cache_key,
            reason: "nearest reusable Layer-4 ancestor".to_string(),
        })
    };
    if let Some(parent) = layer4_parent.take() {
        if known_available_layer4_artifacts.contains(&parent.artifact_identity)
            || layer4_parent_provider_image_available(orch.as_ref(), &parent)?
        {
            layer4_parent = Some(parent);
        } else {
            tracing::warn!(
                record_id = ?parent.record_id,
                image = %parent.provider_reference,
                "Layer-4 starting-point artifact record is stale in the selected backend; ignoring it"
            );
        }
    }

    let reusable_layer3_parent = if layer4_parent.is_some()
        || args.rebuild
        || !layer4_artifact_store_enabled()
    {
        None
    } else {
        let layer3_cache_key = match layer3_project_cache_key(
            orch.as_ref(),
            &recipe,
            &recipe_bytes,
            &recipe_root,
            &ah_digest,
        ) {
            Ok(cache_key) => cache_key,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "failed to compute Layer-3 project image cache key; falling back to Layer-3 build"
                );
                String::new()
            }
        };
        if layer3_cache_key.is_empty() {
            None
        } else {
            match find_layer3_parent_blocking(
                repo_url_aliases.clone(),
                resolved_commit.clone(),
                layer3_cache_key,
                artifact_kind,
                execution_environment.clone(),
                architecture.clone(),
            ) {
                Ok(Some(mut parent)) => {
                    parent.reason = "reused existing Layer-3 project image artifact".to_string();
                    match layer3_parent_provider_image_available(orch.as_ref(), &parent) {
                        Ok(true) => Some(parent),
                        Ok(false) => {
                            tracing::warn!(
                                record_id = ?parent.record_id,
                                image = %parent.provider_reference,
                                "Layer-3 project image artifact record is stale in the selected backend; ignoring it"
                            );
                            None
                        }
                        Err(error) => {
                            tracing::warn!(
                                error = %error,
                                record_id = ?parent.record_id,
                                image = %parent.provider_reference,
                                "failed to probe Layer-3 project image artifact; falling back to Layer-3 build"
                            );
                            None
                        }
                    }
                }
                Ok(None) => None,
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "failed to query Layer-3 project image artifact; falling back to Layer-3 build"
                    );
                    None
                }
            }
        }
    };

    // 4. Select the parent image. Prefer the nearest reusable clean Layer-4
    // ancestor unless --rebuild forces the historical Layer-3 parent path.
    let (layer3_build, parent_layer) = match (layer4_parent, reusable_layer3_parent) {
        (Some(parent), _) => {
            let layer3_build = serde_json::json!({
                "status": "skipped",
                "reason": parent.reason.clone(),
                "parent_artifact_identity": parent.artifact_identity.clone(),
            });
            (layer3_build, parent)
        }
        (None, Some(parent)) => {
            let layer3_build = serde_json::json!({
                "status": "skipped",
                "reason": parent.reason.clone(),
                "image": parent.provider_reference.clone(),
                "cache_key": parent.recipe_cache_key.clone(),
                "artifact_identity": parent.artifact_identity.clone(),
            });
            (layer3_build, parent)
        }
        (None, None) => {
            let layer3_args = VmBuildArgs {
                recipe: Some(recipe_path.clone()),
                backend: args.backend.clone(),
                tag: None,
                cache_from: None,
                from_stage: None,
                no_cache: false,
                rebuild: false,
                keep_on_failure: false,
                auto: true,
            };
            let layer3_out = run_vm_build(orch.clone(), &layer3_args, start_dir, true)?;
            let layer3_build: serde_json::Value = serde_json::from_str(layer3_out.trim())
                .context("parse Layer-3 build JSON output")?;
            let layer3_image = layer3_build["image"]
                .as_str()
                .context("Layer-3 build JSON did not include image")?
                .to_string();
            let layer3_fingerprint = layer3_build["cache_key"]
                .as_str()
                .or_else(|| layer3_build["image"].as_str())
                .unwrap_or(&layer3_image)
                .to_string();
            let mut parent_layer = if layer4_artifact_store_enabled() {
                find_layer3_parent_blocking(
                    repo_url_aliases.clone(),
                    resolved_commit.clone(),
                    layer3_fingerprint.clone(),
                    artifact_kind,
                    execution_environment.clone(),
                    architecture.clone(),
                )
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        error = %error,
                        "failed to query Layer-3 project image artifact; using deterministic fallback parent identity"
                    );
                    None
                })
            } else {
                None
            }
            .unwrap_or_else(|| Layer4ParentDecision {
                kind: Layer4ParentKind::Layer3ProjectImage,
                record_id: None,
                artifact_identity: format!("sp-artifact-unrecorded-layer3-{layer3_fingerprint}"),
                parent_artifact_identity: None,
                provider_reference: layer3_image,
                resolved_source_commit: resolved_commit.clone(),
                recipe_cache_key: Some(layer3_fingerprint),
                reason: if args.rebuild {
                    "forced Layer-3 parent by --rebuild".to_string()
                } else {
                    "no reusable Layer-4 ancestor found".to_string()
                },
            });
            if args.rebuild {
                parent_layer.reason = "forced Layer-3 parent by --rebuild".to_string();
            }
            (layer3_build, parent_layer)
        }
    };
    let materialization_key =
        starting_point_materialization_key(StartingPointMaterializationKeyInput {
            recipe_bytes: &recipe_bytes,
            recipe: &recipe,
            recipe_root: &recipe_root,
            mode,
            target_ref: &resolved_commit,
            sha_output: &sha_output,
            layer3_fingerprint: Some(&parent_layer.artifact_identity),
            ah_digest: &ah_digest,
            additional_host_files: &starting_point_host_files,
        });
    let tag_suffix = starting_point_tag_suffix(mode, &sha_output, &materialization_key);

    // 5. Materialize Layer 4 by deriving a one-stage recipe from the
    // Layer-3 image. A tag override on the original recipe is not enough:
    // the starting-point stage must run on top of the already-primed
    // project image.
    let mut sp_recipe = recipe.clone();
    sp_recipe.base.image = parent_layer.provider_reference.clone();
    if sp_recipe.base.kind == BaseKind::Vm
        && !sp_recipe.recipe.output_image_pattern.contains("{tag}")
    {
        sp_recipe.recipe.output_image_pattern =
            format!("{}-{{tag}}", sp_recipe.recipe.output_image_pattern);
    }
    sp_recipe.output.tags = vec![tag_suffix.clone()];
    sp_recipe.output.produce_running_variant = false;
    sp_recipe.layer3 = StageGroup::default();
    sp_recipe.layer4 = StageGroup::default();
    sp_recipe.stages = vec![derived_starting_point_stage_with_host_files(
        &recipe,
        mode,
        &resolved_commit,
        starting_point_host_files,
    )];
    let sp_recipe_bytes = toml::to_string(&sp_recipe)
        .context("serialize derived starting-point recipe")?
        .into_bytes();
    let work_dir = vm_recipe_work_dir("starting-point");
    let _ = std::fs::create_dir_all(&work_dir);
    let cleanup_watchdog = vm_recipe_cleanup_watchdog_command(orch.id());
    let driver = RecipeDriver::new(orch.clone(), work_dir);
    let ah_digest = self_digest().unwrap_or_else(|_| "unknown".to_string());
    let sp_build_started = Instant::now();
    let sp_outcome = driver.build(
        &sp_recipe,
        &sp_recipe_bytes,
        recipe_root,
        BuildOptions {
            // A stale exact artifact can still have a local recipe-stage cache
            // entry. Bypass it so provider absence results in a real rebuild.
            no_cache: args.rebuild || stale_exact_materialization,
            from_stage: None,
            keep_on_failure: false,
            tag_override: Some(tag_suffix.clone()),
            verbose: false,
            cleanup_watchdog,
            target: BuildTarget::FullGraph,
        },
        &ah_digest,
    )?;
    let sp_build_duration = sp_build_started.elapsed();
    let sp_image = sp_outcome.image_name.clone();
    let sp_cache_key = sp_outcome.cache_key.clone();
    let layer4_record = if layer4_artifact_store_enabled() {
        let size_bytes = sp_outcome
            .image_size
            .and_then(|size| size.logical_bytes.or(size.actual_bytes))
            .unwrap_or(0);
        let source_ref = if args.r#ref.is_some() {
            Some(target_ref.clone())
        } else {
            resolve_git_source_ref(&workdir).or_else(|| Some("HEAD".to_string()))
        };
        let provider_metadata = layer4_provider_metadata(&recipe, artifact_kind);
        let params = RecordLayer4BranchStartingPointArtifactParams {
            repo_url: repo_url.clone(),
            resolved_source_commit: resolved_commit.clone(),
            source_ref,
            recipe_cache_key: materialization_key.clone(),
            recipe_name: recipe.recipe.name.clone(),
            mode: mode.to_string(),
            parent_artifact_identity: parent_layer.artifact_identity.clone(),
            artifact_kind,
            provider: provider.clone(),
            provider_reference: sp_image.clone(),
            provider_metadata,
            execution_environment: execution_environment.clone(),
            architecture: architecture.clone(),
            size_bytes,
            actual_size_bytes: sp_outcome.image_size.and_then(|size| size.actual_bytes),
            logical_size_bytes: sp_outcome.image_size.and_then(|size| size.logical_bytes),
            build_duration: sp_build_duration,
            created_at: chrono::Utc::now(),
        };
        Some(
            record_layer4_branch_starting_point_artifact_blocking(params).with_context(|| {
                format!("record Layer-4 artifact for finalized image {sp_image}")
            })?,
        )
    } else {
        None
    };
    let retention = apply_starting_point_retention(
        orch.as_ref(),
        &sp_image,
        &tag_suffix,
        recipe.output.retention.as_ref(),
    )?;
    let starting_point_build = serde_json::json!({
        "image": sp_image.clone(),
        "cache_key": sp_cache_key,
        "cache_hit": sp_outcome.cache_hit,
        "status": if sp_outcome.cache_hit { "cache-hit" } else { "built" },
        "stages": sp_outcome.stages.iter().map(|stage| serde_json::json!({
            "name": stage.name,
            "skipped": stage.skipped,
            "duration_ms": stage.duration_ms,
            "exit_code": stage.exit_code,
        })).collect::<Vec<_>>(),
    });

    if json {
        Ok(serde_json::to_string_pretty(&serde_json::json!({
            "command": "ah vm starting-point",
            "dry_run": false,
            "mode": mode,
            "ref": target_ref,
            "resolved_ref": resolved_commit,
            "sha": sha_output,
            "tag": tag_suffix,
            "materialization_key": materialization_key,
            "parent_layer": {
                "kind": layer4_parent_kind_label(parent_layer.kind),
                "record_id": parent_layer.record_id,
                "artifact_identity": parent_layer.artifact_identity,
                "parent_artifact_identity": parent_layer.parent_artifact_identity,
                "image": parent_layer.provider_reference,
                "resolved_source_commit": parent_layer.resolved_source_commit,
                "recipe_cache_key": parent_layer.recipe_cache_key,
                "reason": parent_layer.reason,
            },
            "layer3": layer3_build,
            "build": starting_point_build,
            "artifact": layer4_record.as_ref().map(|record| serde_json::json!({
                "id": record.id,
                "artifact_identity": record.artifact_identity,
                "parent_artifact_identity": record.parent_artifact_identity,
                "resolved_source_commit": record.resolved_source_commit,
                "recipe_cache_key": record.recipe_cache_key,
            })),
            "retention": {
                "deleted_count": retention.deleted.len(),
                "deleted": retention.deleted,
                "failure_count": retention.failures.len(),
                "failures": retention.failures,
            },
        }))? + "\n")
    } else {
        let retention_line = if retention.deleted.is_empty() && retention.failures.is_empty() {
            String::new()
        } else {
            format!(
                "retention: deleted {} old starting-point image(s), {} failure(s)\n",
                retention.deleted.len(),
                retention.failures.len()
            )
        };
        Ok(format!(
            "ah vm starting-point: mode={mode} ref={target_ref} sha={sha_output}\n\
             parent image: {}\n\
             starting-point image: {}\n\
             {}",
            parent_layer.provider_reference, sp_image, retention_line
        ))
    }
}

#[derive(Default)]
struct StartingPointRetentionOutcome {
    deleted: Vec<String>,
    failures: Vec<String>,
}

#[derive(Clone)]
struct StartingPointRetentionEntry {
    image: String,
    label: String,
    created_at: Option<chrono::DateTime<chrono::Utc>>,
    is_current: bool,
}

fn apply_starting_point_retention<O: VmOrchestrator + ?Sized>(
    orch: &O,
    current_image: &str,
    tag_suffix: &str,
    retention: Option<&Retention>,
) -> Result<StartingPointRetentionOutcome> {
    let Some(retention) = retention else {
        return Ok(StartingPointRetentionOutcome::default());
    };
    if retention.keep_count.is_none() && retention.keep_for.is_none() {
        return Ok(StartingPointRetentionOutcome::default());
    }
    let Some(prefix) = starting_point_image_prefix(current_image, tag_suffix) else {
        return Ok(StartingPointRetentionOutcome::default());
    };
    let cutoff = match &retention.keep_for {
        Some(duration) => Some(chrono::Utc::now() - parse_human_duration(duration)?),
        None => None,
    };

    let mut outcome = StartingPointRetentionOutcome::default();
    let images = match orch.list_images() {
        Ok(images) => images,
        Err(error) => {
            outcome.failures.push(format!("list images on {}: {error}", orch.id()));
            return Ok(outcome);
        }
    };
    let mut entries = images
        .into_iter()
        .filter(|image| image_reference_starts_with(image, &prefix))
        .map(|image| {
            let label = image_gc_label(&image);
            let created_at = orch.image_created_at(&image).ok();
            let is_current = image_reference_equals(&image, current_image);
            StartingPointRetentionEntry {
                image,
                label,
                created_at,
                is_current,
            }
        })
        .collect::<Vec<_>>();

    entries.sort_by(|a, b| match (a.created_at, b.created_at) {
        (Some(a_ts), Some(b_ts)) => a_ts.cmp(&b_ts).then_with(|| a.label.cmp(&b.label)),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => a.label.cmp(&b.label),
    });

    let keep_start = retention.keep_count.map(|keep| entries.len().saturating_sub(keep));
    for (idx, entry) in entries.iter().enumerate() {
        if entry.is_current {
            continue;
        }
        let outside_count_retention = keep_start.map(|start| idx < start).unwrap_or(true);
        let outside_age_retention = match (cutoff, entry.created_at) {
            (Some(cutoff), Some(created_at)) => created_at <= cutoff,
            (Some(_), None) => false,
            (None, _) => true,
        };
        let should_delete = match (retention.keep_count, cutoff) {
            (Some(_), Some(_)) => outside_count_retention && outside_age_retention,
            (Some(_), None) => outside_count_retention,
            (None, Some(_)) => outside_age_retention,
            (None, None) => false,
        };
        if !should_delete {
            continue;
        }

        match orch.delete_image(&entry.image) {
            Ok(()) => outcome.deleted.push(entry.label.clone()),
            Err(error) => {
                outcome
                    .failures
                    .push(format!("delete {} on {}: {error}", entry.label, orch.id()))
            }
        }
    }

    Ok(outcome)
}

fn starting_point_image_prefix(current_image: &str, tag_suffix: &str) -> Option<String> {
    let base = current_image.strip_suffix(tag_suffix)?;
    Some(format!("{base}startingpoint-"))
}

fn image_reference_starts_with(image: &str, prefix: &str) -> bool {
    image_reference_variants(image)
        .into_iter()
        .any(|value| value.starts_with(prefix))
}

fn image_reference_equals(image: &str, target: &str) -> bool {
    image_reference_variants(image).into_iter().any(|value| value == target)
}

fn image_reference_variants(image: &str) -> Vec<String> {
    let label = image_gc_label(image);
    let stem = Path::new(&label).file_stem().and_then(|stem| stem.to_str()).map(str::to_string);
    let mut variants = vec![image.to_string(), label];
    if let Some(stem) = stem {
        variants.push(stem);
    }
    variants
}

fn starting_point_tag_suffix(mode: &str, sha_output: &str, materialization_key: &str) -> String {
    match mode {
        "clean" => format!("startingpoint-{sha_output}-{materialization_key}"),
        "dirty" => format!("startingpoint-{sha_output}-dirty-{materialization_key}"),
        _ => unreachable!(),
    }
}

fn resolve_git_commit(workdir: &Path, target_ref: &str) -> Option<String> {
    git_stdout(
        workdir,
        &["rev-parse", "--verify", &format!("{target_ref}^{{commit}}")],
    )
}

fn short_git_commit(workdir: &Path, commit: &str) -> Option<String> {
    git_stdout(workdir, &["rev-parse", "--short", commit])
}

fn git_stdout(workdir: &Path, args: &[&str]) -> Option<String> {
    std::process::Command::new("git")
        .args(args)
        .current_dir(workdir)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty())
}

fn prepare_starting_point_git_bundles(
    recipe_root: &Path,
    target_commit: &str,
    sha_output: &str,
) -> Result<Vec<StageHostFile>> {
    let recipe_root_abs = recipe_root
        .canonicalize()
        .with_context(|| format!("canonicalize recipe root {}", recipe_root.display()))?;
    let stable_bundle_component = sanitize_bundle_component(sha_output);
    let bundle_root_rel = PathBuf::from(STARTING_POINT_BUNDLE_DIR).join(&stable_bundle_component);
    let bundle_root = recipe_root_abs.join(&bundle_root_rel);

    let bundle_parent = bundle_root.parent().context("bundle root has parent")?;
    std::fs::create_dir_all(bundle_parent)
        .with_context(|| format!("create git bundle parent {}", bundle_parent.display()))?;
    let lock_path = bundle_parent.join(format!("{stable_bundle_component}.lock"));
    let _lock = BundleDirLock::acquire(&lock_path).with_context(|| {
        format!(
            "acquire clean starting-point bundle lock {}",
            lock_path.display()
        )
    })?;

    if starting_point_bundle_dir_is_complete(&bundle_root) {
        let manifest = std::fs::read_to_string(bundle_root.join("manifest.tsv"))
            .with_context(|| format!("read git bundle manifest in {}", bundle_root.display()))?;
        return Ok(starting_point_host_files_from_manifest(
            &bundle_root_rel,
            &manifest,
        ));
    }

    if bundle_root.exists() {
        std::fs::remove_dir_all(&bundle_root).with_context(|| {
            format!("remove incomplete git bundle dir {}", bundle_root.display())
        })?;
    }

    let tmp_component = format!(
        ".{stable_bundle_component}.{}.{}.tmp",
        std::process::id(),
        unix_epoch_nanos()
    );
    let tmp_bundle_root_rel = PathBuf::from(STARTING_POINT_BUNDLE_DIR).join(tmp_component);
    let tmp_bundle_root = recipe_root_abs.join(&tmp_bundle_root_rel);
    if tmp_bundle_root.exists() {
        std::fs::remove_dir_all(&tmp_bundle_root).with_context(|| {
            format!(
                "remove stale temporary git bundle dir {}",
                tmp_bundle_root.display()
            )
        })?;
    }
    std::fs::create_dir_all(&tmp_bundle_root)
        .with_context(|| format!("create git bundle dir {}", tmp_bundle_root.display()))?;

    let superproject_bundle = tmp_bundle_root.join("superproject.bundle");
    create_git_bundle(&recipe_root_abs, &superproject_bundle, target_commit).with_context(
        || format!("create superproject bundle for clean starting-point commit {target_commit}"),
    )?;

    let mut manifest = String::new();

    for submodule_path in submodule_paths_at_commit(&recipe_root_abs, target_commit)? {
        let Some(commit) = gitlink_commit_at_ref(&recipe_root_abs, target_commit, &submodule_path)?
        else {
            continue;
        };
        let submodule_root = recipe_root_abs.join(&submodule_path);
        if !git_commit_exists(&submodule_root, &commit)? {
            bail!(
                "clean starting-point commit {target_commit} references submodule '{}' at {}, \
                 but the local checkout at {} does not contain that commit; sync the submodule \
                 before materializing the VM/devcontainer starting point",
                submodule_path,
                commit,
                submodule_root.display()
            );
        }

        let bundle_name = format!(
            "submodule-{}.bundle",
            sanitize_bundle_component(&submodule_path)
        );
        let bundle_abs = tmp_bundle_root.join(&bundle_name);
        create_git_bundle(&submodule_root, &bundle_abs, &commit).with_context(|| {
            format!(
                "create submodule bundle for {} at {}",
                submodule_path, commit
            )
        })?;
        let dest = format!("/tmp/ah-vm-build/git-bundles/{bundle_name}");
        manifest.push_str(&format!("{submodule_path}\t{dest}\t{commit}\n"));
    }

    std::fs::write(tmp_bundle_root.join("manifest.tsv"), &manifest).with_context(|| {
        format!(
            "write git bundle manifest {}",
            tmp_bundle_root.join("manifest.tsv").display()
        )
    })?;
    std::fs::rename(&tmp_bundle_root, &bundle_root).with_context(|| {
        format!(
            "publish clean starting-point git bundle dir {} -> {}",
            tmp_bundle_root.display(),
            bundle_root.display()
        )
    })?;

    Ok(starting_point_host_files_from_manifest(
        &bundle_root_rel,
        &manifest,
    ))
}

fn starting_point_bundle_dir_is_complete(bundle_root: &Path) -> bool {
    bundle_root.join("superproject.bundle").is_file()
        && bundle_root.join("manifest.tsv").is_file()
        && std::fs::read_dir(bundle_root)
            .ok()
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .all(|entry| !entry.file_name().to_string_lossy().ends_with(".bundle.lock"))
            })
            .unwrap_or(false)
}

fn starting_point_host_files_from_manifest(
    bundle_root_rel: &Path,
    manifest: &str,
) -> Vec<StageHostFile> {
    let mut host_files = vec![StageHostFile {
        source: bundle_root_rel.join("superproject.bundle").display().to_string(),
        dest: STARTING_POINT_SUPERPROJECT_BUNDLE_DEST.to_string(),
        mode: "0644".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Metadata,
        optional: false,
    }];

    for line in manifest.lines() {
        let mut fields = line.split('\t');
        let Some(_submodule_path) = fields.next() else {
            continue;
        };
        let Some(dest) = fields.next() else {
            continue;
        };
        let Some(_commit) = fields.next() else {
            continue;
        };
        let Some(bundle_name) = Path::new(dest).file_name() else {
            continue;
        };
        host_files.push(StageHostFile {
            source: bundle_root_rel.join(bundle_name).display().to_string(),
            dest: dest.to_string(),
            mode: "0644".to_string(),
            strip: false,
            cache_key: HostFileCacheKeyMode::Metadata,
            optional: false,
        });
    }

    host_files.push(StageHostFile {
        source: bundle_root_rel.join("manifest.tsv").display().to_string(),
        dest: STARTING_POINT_BUNDLE_MANIFEST_DEST.to_string(),
        mode: "0644".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Metadata,
        optional: false,
    });
    host_files
}

fn prepare_starting_point_dirty_delta(
    recipe_root: &Path,
    workdir: &Path,
    ancestor_commit: &str,
) -> Result<Vec<StageHostFile>> {
    let repo = ah_repo::VcsRepo::new(workdir)
        .with_context(|| format!("open workspace repo {}", workdir.display()))?;
    let mut delta = ah_workspace_delta::compute_workspace_delta(
        &repo,
        ancestor_commit,
        &ah_workspace_delta::DeltaConfig {
            // A dirty starting point must reproduce every non-ignored source
            // file that contributed to its cache identity. Generated files
            // remain excluded through the repository's ignore rules.
            include_untracked: true,
            max_file_size: None,
        },
    )
    .with_context(|| {
        format!(
            "compute dirty starting-point workspace delta from {} in {}",
            ancestor_commit,
            workdir.display()
        )
    })?;
    // The carrier is generated inside the recipe root because both the VM and
    // Docker drivers resolve host files there. AH runtime/cache roots can also
    // be configured below the workspace. None of those generated files are
    // source inputs, even when a repository does not explicitly ignore them.
    let mut generated_roots = vec![PathBuf::from(STARTING_POINT_GENERATED_DIR)];
    let workdir_abs = workdir
        .canonicalize()
        .with_context(|| format!("canonicalize workspace root {}", workdir.display()))?;
    for variable in ["AH_HOME", "XDG_CACHE_HOME"] {
        let Some(configured) = std::env::var_os(variable).filter(|value| !value.is_empty()) else {
            continue;
        };
        let configured = PathBuf::from(configured);
        let configured_abs = if configured.is_absolute() {
            configured
        } else {
            workdir_abs.join(configured)
        };
        if let Ok(relative) = configured_abs.strip_prefix(&workdir_abs) {
            if !relative.as_os_str().is_empty() {
                generated_roots.push(relative.to_path_buf());
            }
        }
    }
    delta.untracked_files.retain(|file| {
        let path = Path::new(&file.path);
        !generated_roots.iter().any(|root| path.starts_with(root))
    });
    let delta_bytes =
        serde_json::to_vec_pretty(&delta).context("serialize dirty starting-point delta")?;

    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(&delta_bytes);
    let digest_hex = hex::encode(&digest[..6]);
    let ancestor_component: String = ancestor_commit.chars().take(12).collect();
    let delta_rel = PathBuf::from(STARTING_POINT_DELTA_DIR).join(format!(
        "{}-{}.json",
        sanitize_bundle_component(&ancestor_component),
        digest_hex
    ));
    let recipe_root_abs = recipe_root
        .canonicalize()
        .with_context(|| format!("canonicalize recipe root {}", recipe_root.display()))?;
    let delta_abs = recipe_root_abs.join(&delta_rel);
    if let Some(parent) = delta_abs.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create dirty delta dir {}", parent.display()))?;
    }
    std::fs::write(&delta_abs, &delta_bytes)
        .with_context(|| format!("write dirty starting-point delta {}", delta_abs.display()))?;

    Ok(vec![StageHostFile {
        source: delta_rel.display().to_string(),
        dest: STARTING_POINT_DELTA_DEST.to_string(),
        mode: "0644".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Content,
        optional: false,
    }])
}

struct BundleDirLock {
    path: PathBuf,
}

impl BundleDirLock {
    fn acquire(path: &Path) -> Result<Self> {
        let deadline = Instant::now() + STARTING_POINT_BUNDLE_LOCK_TIMEOUT;
        loop {
            match std::fs::create_dir(path) {
                Ok(()) => {
                    std::fs::write(path.join("owner"), format!("pid={}\n", std::process::id()))
                        .with_context(|| format!("write bundle lock owner {}", path.display()))?;
                    return Ok(Self {
                        path: path.to_path_buf(),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        bail!(
                            "timed out waiting for starting-point bundle lock {}",
                            path.display()
                        );
                    }
                    std::thread::sleep(STARTING_POINT_BUNDLE_LOCK_POLL);
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("create bundle lock dir {}", path.display()));
                }
            }
        }
    }
}

impl Drop for BundleDirLock {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            tracing::warn!(
                path = %self.path.display(),
                error = %error,
                "failed to remove starting-point bundle lock"
            );
        }
    }
}

fn unix_epoch_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn create_git_bundle(repo_root: &Path, bundle_path: &Path, commit: &str) -> Result<()> {
    let temp_ref = format!(
        "refs/ah-starting-points/{}",
        sanitize_bundle_component(commit)
    );
    run_git_status(repo_root, &["update-ref", &temp_ref, commit])
        .with_context(|| format!("create temporary bundle ref {temp_ref}"))?;
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("bundle")
        .arg("create")
        .arg(bundle_path)
        .arg(&temp_ref)
        .status()
        .with_context(|| format!("spawn git bundle in {}", repo_root.display()))?;
    let _ = run_git_status(repo_root, &["update-ref", "-d", &temp_ref]);
    if !status.success() {
        bail!(
            "git bundle create {} {} failed with status {}",
            bundle_path.display(),
            temp_ref,
            status
        );
    }
    Ok(())
}

fn run_git_status(repo_root: &Path, args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .status()
        .with_context(|| format!("spawn git {args:?} in {}", repo_root.display()))?;
    if !status.success() {
        bail!(
            "git {args:?} failed in {} with status {}",
            repo_root.display(),
            status
        );
    }
    Ok(())
}

fn submodule_paths_at_commit(repo_root: &Path, target_commit: &str) -> Result<Vec<String>> {
    let Some(gitmodules) = git_stdout(
        repo_root,
        &["show", &format!("{target_commit}:.gitmodules")],
    ) else {
        return Ok(Vec::new());
    };
    let paths = gitmodules
        .lines()
        .filter_map(|line| line.trim().strip_prefix("path").map(str::trim))
        .filter_map(|line| line.strip_prefix('=').map(str::trim))
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    Ok(paths)
}

fn gitlink_commit_at_ref(repo_root: &Path, target_ref: &str, path: &str) -> Result<Option<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-tree", target_ref, "--", path])
        .output()
        .with_context(|| format!("git ls-tree {target_ref} -- {path}"))?;
    if !output.status.success() {
        bail!(
            "git ls-tree {target_ref} -- {path} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut parts = stdout.split_whitespace();
    match (parts.next(), parts.next(), parts.next()) {
        (Some("160000"), Some("commit"), Some(commit)) => Ok(Some(commit.to_string())),
        _ => Ok(None),
    }
}

fn git_commit_exists(repo_root: &Path, commit: &str) -> Result<bool> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .output()
        .with_context(|| format!("git cat-file in {}", repo_root.display()))?;
    Ok(output.status.success())
}

fn sanitize_bundle_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

struct StartingPointMaterializationKeyInput<'a> {
    recipe_bytes: &'a [u8],
    recipe: &'a Recipe,
    recipe_root: &'a Path,
    mode: &'a str,
    target_ref: &'a str,
    sha_output: &'a str,
    layer3_fingerprint: Option<&'a str>,
    ah_digest: &'a str,
    additional_host_files: &'a [StageHostFile],
}

fn starting_point_materialization_key(input: StartingPointMaterializationKeyInput<'_>) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"ah-starting-point-v2\n");
    hasher.update(b"mode=");
    hasher.update(input.mode.as_bytes());
    hasher.update(b"\nref=");
    hasher.update(input.target_ref.as_bytes());
    hasher.update(b"\nsha=");
    hasher.update(input.sha_output.as_bytes());
    hasher.update(b"\nah=");
    hasher.update(input.ah_digest.as_bytes());
    hasher.update(b"\nlayer3=");
    hasher.update(input.layer3_fingerprint.unwrap_or("<dry-run>").as_bytes());
    hasher.update(b"\nrecipe=\n");
    hasher.update(input.recipe_bytes);

    let mut derived_stage = derived_starting_point_stage_with_host_files(
        input.recipe,
        input.mode,
        input.target_ref,
        input.additional_host_files.to_vec(),
    );
    let host_files = std::mem::take(&mut derived_stage.host_files);
    if let Ok(stage_toml) = toml::to_string(&derived_stage) {
        hasher.update(b"\nderived-stage=\n");
        hasher.update(stage_toml.as_bytes());
    }

    // Match the recipe driver's cache identity: host paths and mtimes are
    // transport details. The logical destination and transfer semantics are
    // stable, while content-mode carriers additionally contribute their bytes.
    hasher.update(b"\nhost-files=\n");
    for host_file in host_files {
        for field in [
            host_file.dest.as_bytes(),
            host_file.mode.as_bytes(),
            if host_file.strip {
                b"strip"
            } else {
                b"no-strip"
            },
            if host_file.optional {
                b"optional"
            } else {
                b"required"
            },
            match host_file.cache_key {
                HostFileCacheKeyMode::Content => b"content",
                HostFileCacheKeyMode::Metadata => b"metadata",
            },
        ] {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field);
        }
        match host_file.cache_key {
            HostFileCacheKeyMode::Content => {
                let source = Path::new(&host_file.source);
                let resolved = if source.is_absolute() {
                    source.to_path_buf()
                } else {
                    input.recipe_root.join(source)
                };
                match std::fs::read(resolved) {
                    Ok(bytes) => {
                        hasher.update((bytes.len() as u64).to_le_bytes());
                        hasher.update(bytes);
                    }
                    Err(_) => hasher.update(b"<unreadable>"),
                }
            }
            HostFileCacheKeyMode::Metadata => hasher.update(b"<metadata-only>"),
        }
        hasher.update(b"\n");
    }

    for rel in [
        AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT,
        AGENT_HARBOR_PROJECT_COMMON_SCRIPT,
    ] {
        hasher.update(b"\nfile:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\n");
        match std::fs::read(input.recipe_root.join(rel)) {
            Ok(bytes) => hasher.update(bytes),
            Err(error) => hasher.update(format!("<missing:{error}>").as_bytes()),
        }
    }

    let digest = hasher.finalize();
    let mut out = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn derived_starting_point_stage_with_host_files(
    recipe: &Recipe,
    mode: &str,
    target_ref: &str,
    additional_host_files: Vec<StageHostFile>,
) -> Stage {
    let env = derived_starting_point_stage_env(recipe, mode, target_ref);
    let mut host_files = vec![StageHostFile {
        source: AGENT_HARBOR_PROJECT_COMMON_SCRIPT.to_string(),
        dest: "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh".to_string(),
        mode: "0755".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Content,
        optional: false,
    }];
    host_files.extend(additional_host_files);

    Stage {
        name: "agent-harbor-starting-point".to_string(),
        script: AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT.to_string(),
        user: Some("agent".to_string()),
        idempotence: StageIdempotence::default(),
        only_if: None,
        timeout_secs: 3600,
        cache_key_inputs: vec![
            "flake.lock".to_string(),
            "flake.nix".to_string(),
            AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT.to_string(),
            AGENT_HARBOR_PROJECT_COMMON_SCRIPT.to_string(),
        ],
        env: StageEnv(env),
        secrets: Vec::new(),
        host_files,
        shares: Vec::new(),
    }
}

fn recipe_stage_env_value(recipe: &Recipe, key: &str) -> Option<String> {
    recipe
        .execution_stages()
        .into_iter()
        .find_map(|stage| stage.env.0.get(key))
        .cloned()
}

fn derived_starting_point_stage_env(
    recipe: &Recipe,
    mode: &str,
    target_ref: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in [
        "AH_PROJECT_BUILD_ROOT",
        "AH_NIX_DEVSHELL",
        "AH_STARTING_POINT_BUILD_COMMAND",
        "AH_STARTING_POINT_VERIFY_COMMAND",
        "AH_STARTING_POINT_CARGO_INCREMENTAL",
    ] {
        if let Some(value) = recipe_stage_env_value(recipe, key) {
            env.insert(key.to_string(), value);
        }
    }
    env.insert("AH_STARTING_POINT_MODE".to_string(), mode.to_string());
    env.insert("AH_STARTING_POINT_REF".to_string(), target_ref.to_string());
    env.insert(
        "AH_STARTING_POINT_BUNDLE_MANIFEST".to_string(),
        STARTING_POINT_BUNDLE_MANIFEST_DEST.to_string(),
    );
    if mode == "dirty" {
        env.insert(
            "AH_WORKSPACE_DELTA_FILE".to_string(),
            STARTING_POINT_DELTA_DEST.to_string(),
        );
    }
    env
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// The tests below drive Linux-VM orchestration through QEMU/KVM, docker,
// and libvirt backends; they require system binaries that don't ship on
// Windows and produce panic-only failures there (mostly the mock
// orchestrator asserting on unix-style path shapes). Gate to
// linux+macos until a Windows-appropriate mock lands.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
    use ah_vm::{ExecOptions, VmCreateOptions, VmError, VmOrchestrator};
    use ah_vm_recipe::MockOrchestrator;
    use std::ffi::OsString;
    use std::io::Write;
    use std::time::Duration;

    const LIVE_QEMU_IMAGE_ENV: &str = "AH_TEST_LOCAL_VM_IMAGE";
    const LEGACY_LIVE_QEMU_IMAGE_ENV: &str = "AH_TEST_QEMU_IMAGE";

    fn write_file(p: &Path, content: &str) {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    fn run_git_for_test(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("spawn git {args:?} in {}: {error}", root.display()));
        assert!(
            output.status.success(),
            "git {args:?} failed in {}; stdout={:?}; stderr={:?}",
            root.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    const SIMPLE_RECIPE: &str = r#"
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

[output]
tags = ["latest"]
"#;

    const LINUX_VM_RECIPE: &str = r#"
[recipe]
name = "demo"
description = "demo linux vm"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"
ssh_user = "agent"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[stage.env]
AH_PROJECT_BUILD_ROOT = "/home/agent/demo"
AH_STARTING_POINT_BUILD_COMMAND = "true"
AH_STARTING_POINT_VERIFY_COMMAND = "true"

[output]
tags = ["latest"]
"#;

    const LINUX_DEVCONTAINER_RECIPE: &str = r#"
[recipe]
name = "demo"
description = "demo linux devcontainer"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "alpine:latest"
family = "linux-alpine"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "root"

[stage.env]
AH_PROJECT_BUILD_ROOT = "/workspaces/demo"
AH_STARTING_POINT_BUILD_COMMAND = "true"
AH_STARTING_POINT_VERIFY_COMMAND = "true"

[output]
tags = ["latest"]
"#;

    struct EnvVarGuard {
        key: &'static str,
        old: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set_str(key: &'static str, value: &str) -> Self {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, old }
        }

        fn set_path(key: &'static str, value: &Path) -> Self {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, old }
        }

        fn remove(key: &'static str) -> Self {
            let old = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, old }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn write_m66_log(name: &str, body: impl AsRef<str>) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-cli-vm-recipe");
        std::fs::create_dir_all(&dir).expect("create M66 recipe test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        std::fs::write(&path, body.as_ref()).expect("write M66 recipe test log");
        path
    }

    fn append_m66_log(log_path: &Path, line: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(log_path)
            .unwrap_or_else(|error| panic!("open {} for append: {error}", log_path.display()));
        writeln!(file, "{}", line.as_ref())
            .unwrap_or_else(|error| panic!("append {}: {error}", log_path.display()));
    }

    fn m66_log_context(log_path: &Path) -> String {
        let bytes = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({bytes} bytes)", log_path.display())
    }

    struct DockerTestImageGuard {
        runtime_bin: String,
        repository_marker: String,
        log_path: PathBuf,
    }

    impl Drop for DockerTestImageGuard {
        fn drop(&mut self) {
            let output = std::process::Command::new(&self.runtime_bin)
                .args(["image", "ls", "--format", "{{.Repository}}:{{.Tag}}"])
                .output();
            let Ok(output) = output else {
                append_m66_log(
                    &self.log_path,
                    format!("image_cleanup=failed-to-run-{}", self.runtime_bin),
                );
                return;
            };
            let refs = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|image| image.contains(&self.repository_marker))
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>();
            if refs.is_empty() {
                append_m66_log(&self.log_path, "image_cleanup=no-matching-images");
                return;
            }
            let status = std::process::Command::new(&self.runtime_bin)
                .args(["image", "rm", "--force"])
                .args(&refs)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            append_m66_log(
                &self.log_path,
                format!("image_cleanup_refs={refs:?} status={status:?}"),
            );
        }
    }

    const LIVE_QEMU_IMAGE_SKIP_REASON: &str = "live Linux QEMU starting-point validation requires \
         AH_TEST_LOCAL_VM_IMAGE or AH_TEST_QEMU_IMAGE to point at a cloud-init-capable QCOW2 image";

    fn live_qemu_image_path(log_path: &Path) -> Result<Option<PathBuf>> {
        let image_env = std::env::var_os(LIVE_QEMU_IMAGE_ENV)
            .map(|value| (LIVE_QEMU_IMAGE_ENV, value))
            .or_else(|| {
                std::env::var_os(LEGACY_LIVE_QEMU_IMAGE_ENV)
                    .map(|value| (LEGACY_LIVE_QEMU_IMAGE_ENV, value))
            });
        let Some((env_name, raw)) = image_env else {
            append_m66_log(
                log_path,
                format!(
                    "SKIP: {LIVE_QEMU_IMAGE_SKIP_REASON}; {}",
                    m66_log_context(log_path)
                ),
            );
            return Ok(None);
        };
        let path = PathBuf::from(raw);
        if !path.is_file() {
            bail!(
                "{env_name} must point at an existing QCOW2 image file, got {}; {}",
                path.display(),
                m66_log_context(log_path)
            );
        }
        let canonical = path.canonicalize().with_context(|| {
            format!(
                "canonicalize {env_name}={}; {}",
                path.display(),
                m66_log_context(log_path)
            )
        })?;
        append_m66_log(log_path, format!("{env_name}={}", canonical.display()));
        Ok(Some(canonical))
    }

    struct ScopedQemuState {
        orchestrator: Arc<QemuKvmOrchestrator>,
        _temp_root: tempfile::TempDir,
        log_path: PathBuf,
    }

    impl ScopedQemuState {
        fn new(log_path: &Path) -> Result<Self> {
            let temp_root = tempfile::Builder::new()
                .prefix("ah-cli-live-qemu-starting-points-")
                .tempdir()
                .with_context(|| {
                    format!("create scoped QEMU root; {}", m66_log_context(log_path))
                })?;
            let qemu_base_dir = temp_root.path().join("qemu-state");
            let orchestrator = Arc::new(
                QemuKvmOrchestrator::with_base_dir(qemu_base_dir.clone()).with_context(|| {
                    format!(
                        "construct scoped QEMU/KVM orchestrator at {}; {}",
                        qemu_base_dir.display(),
                        m66_log_context(log_path)
                    )
                })?,
            );
            if !orchestrator.is_available() {
                bail!(
                    "live Linux QEMU starting-point validation requires working QEMU/KVM \
                     with /dev/kvm access; {}",
                    m66_log_context(log_path)
                );
            }
            append_m66_log(
                log_path,
                format!("qemu_base_dir={}", qemu_base_dir.display()),
            );
            Ok(Self {
                orchestrator,
                _temp_root: temp_root,
                log_path: log_path.to_path_buf(),
            })
        }

        fn assert_no_vms(&self, label: &str) -> Result<()> {
            let vms = self
                .orchestrator
                .list_vms()
                .with_context(|| format!("list scoped QEMU VMs at {label}"))?;
            append_m66_log(&self.log_path, format!("{label}_vms={vms:?}"));
            assert!(
                vms.is_empty(),
                "scoped QEMU VMs should be empty at {label}, got {vms:?}; {}",
                m66_log_context(&self.log_path)
            );
            Ok(())
        }
    }

    impl Drop for ScopedQemuState {
        fn drop(&mut self) {
            if let Ok(vms) = self.orchestrator.list_vms() {
                for vm in vms {
                    let _ = self.orchestrator.delete_vm(&vm.id, true);
                }
            }
        }
    }

    fn prepare_image_backed_starting_point_project(
        root: &Path,
        recipe_relative_path: &str,
        recipe: &str,
    ) -> String {
        write_file(&root.join(recipe_relative_path), recipe);
        let bootstrap = if recipe.contains("kind = \"devcontainer\"") {
            "#!/bin/sh\n\
             addgroup -S agent 2>/dev/null || true\n\
             adduser -S -D -h /home/agent -G agent agent 2>/dev/null || true\n\
             mkdir -p /home/agent /workspaces/demo\n\
             chown -R agent:agent /home/agent /workspaces\n"
        } else {
            "#!/bin/sh\necho bootstrap\n"
        };
        write_file(&root.join("bootstrap.sh"), bootstrap);
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/bin/sh\necho starting-point\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/bin/sh\n",
        );
        write_file(&root.join("README.md"), "demo\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["config", "commit.gpgSign", "false"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "init"]);
        run_git_for_test(root, &["rev-parse", "HEAD"])
    }

    fn prepare_live_qemu_starting_point_project(root: &Path, base_image: &Path) -> String {
        let recipe = format!(
            r#"
[recipe]
name = "m66-live-qemu"
description = "M66 live Linux QEMU starting-point validation fixture"
output_image_pattern = "ah-{{family}}-{{project}}-{{tag}}"

[base]
kind = "vm"
image = "{}"
family = "linux-nixos-24.11"
ssh_user = "agent"
cpus = 2
memory_mb = 2048

[[stage]]
name = "bootstrap"
script = "scripts/live-qemu/bootstrap.sh"
user = "agent"
timeout_secs = 300

[stage.env]
AH_PROJECT_SOURCE_ROOT = "/mnt/workspaces"
AH_PROJECT_BUILD_ROOT = "/home/agent/m66-live-qemu"
AH_STARTING_POINT_BUILD_COMMAND = ""
AH_STARTING_POINT_VERIFY_COMMAND = ""

[[stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[output]
tags = ["latest"]
retention = {{ keep_count = 1 }}

[shutdown]
graceful_timeout_secs = 120
"#,
            base_image.display()
        );
        write_file(&root.join(".ah").join("vm-recipe-linux.toml"), &recipe);
        write_file(
            &root.join("scripts").join("live-qemu").join("bootstrap.sh"),
            r#"#!/bin/sh
set -eu

source_root="${AH_PROJECT_SOURCE_ROOT:-/mnt/workspaces}"
build_root="${AH_PROJECT_BUILD_ROOT:-$HOME/m66-live-qemu}"

rm -rf "$build_root"
mkdir -p "$(dirname "$build_root")"
mkdir -p "$build_root"
cp -a "$source_root"/. "$build_root"/
git -C "$build_root" config --global --add safe.directory "$build_root" 2>/dev/null || true
printf 'layer3=%s\n' "$(git -C "$build_root" rev-parse HEAD)" > "$build_root/.m66-layer3-bootstrap"
"#,
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            include_str!("../../../../scripts/dev-vm/stages/agent-harbor-starting-point.sh"),
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            include_str!("../../../../scripts/dev-vm/stages/agent-harbor-project-common.sh"),
        );
        write_file(&root.join("README.md"), "parent\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["config", "commit.gpgSign", "false"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "parent"]);
        run_git_for_test(root, &["rev-parse", "HEAD"])
    }

    fn commit_live_qemu_child(root: &Path) -> String {
        write_file(&root.join("README.md"), "child\n");
        write_file(
            &root.join("src").join("child.txt"),
            "child materialization\n",
        );
        run_git_for_test(root, &["add", "README.md", "src/child.txt"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "child"]);
        run_git_for_test(root, &["rev-parse", "HEAD"])
    }

    fn image_digest_must_exist(
        orchestrator: &QemuKvmOrchestrator,
        image: &str,
        log_path: &Path,
    ) -> Result<String> {
        let digest = orchestrator.image_digest(image).with_context(|| {
            format!("image {image} should exist; {}", m66_log_context(log_path))
        })?;
        append_m66_log(log_path, format!("image_digest {image} {digest}"));
        Ok(digest)
    }

    fn assert_image_missing(orchestrator: &QemuKvmOrchestrator, image: &str, log_path: &Path) {
        match orchestrator.image_digest(image) {
            Err(VmError::NotFound(_)) => {
                append_m66_log(log_path, format!("image_missing {image}"));
            }
            Ok(digest) => panic!(
                "image {image} should have been removed by retention, but still exists with digest {digest}; {}",
                m66_log_context(log_path)
            ),
            Err(error) => panic!(
                "image {image} should report NotFound after retention, got {error}; {}",
                m66_log_context(log_path)
            ),
        }
    }

    fn launch_qemu_image_and_assert_checkout(
        orchestrator: &QemuKvmOrchestrator,
        image: &str,
        expected_commit: &str,
        expected_readme: &str,
        log_path: &Path,
    ) -> Result<()> {
        let vm_name = format!("ah-m66-live-qemu-launch-{}", uuid::Uuid::new_v4().simple());
        let vm_id = orchestrator
            .create_vm(&VmCreateOptions {
                name: Some(vm_name.as_str()),
                image,
                cpus: Some(2),
                memory_mb: Some(2048),
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: Some("agent"),
                cloud_init: None,
            })
            .with_context(|| {
                format!(
                    "create verification VM from image {image}; {}",
                    m66_log_context(log_path)
                )
            })?;
        append_m66_log(log_path, format!("launch_vm_id={vm_id} image={image}"));
        let cleanup = scopeguard::guard(vm_id.clone(), |vm_id| {
            let _ = orchestrator.delete_vm(&vm_id, true);
        });

        orchestrator.start_vm(&vm_id).with_context(|| {
            format!(
                "start verification VM {vm_id}; {}",
                m66_log_context(log_path)
            )
        })?;
        let check = format!(
            "set -eu; \
             test \"$(git -C /home/agent/m66-live-qemu rev-parse HEAD)\" = \"{expected_commit}\"; \
             test \"$(cat /home/agent/m66-live-qemu/README.md)\" = \"{expected_readme}\""
        );
        let result = orchestrator
            .exec(
                &vm_id,
                &["/bin/sh", "-lc", check.as_str()],
                &ExecOptions {
                    cwd: None,
                    env: std::collections::HashMap::new(),
                    user: Some("agent"),
                    timeout: Some(Duration::from_secs(60)),
                },
            )
            .with_context(|| {
                format!(
                    "verify checkout in launched image {image}; {}",
                    m66_log_context(log_path)
                )
            })?;
        append_m66_log(
            log_path,
            format!(
                "launch_verify_exit={} stdout={} stderr={}",
                result.exit_code,
                String::from_utf8_lossy(&result.stdout).trim(),
                String::from_utf8_lossy(&result.stderr).trim()
            ),
        );
        assert_eq!(
            result.exit_code,
            0,
            "launched image checkout verification failed; {}",
            m66_log_context(log_path)
        );
        orchestrator
            .stop_vm(&vm_id, false)
            .or_else(|_| orchestrator.stop_vm(&vm_id, true))
            .with_context(|| {
                format!(
                    "stop verification VM {vm_id} from image {image}; {}",
                    m66_log_context(log_path)
                )
            })?;
        orchestrator.delete_vm(&vm_id, true).with_context(|| {
            format!(
                "delete verification VM {vm_id} from image {image}; {}",
                m66_log_context(log_path)
            )
        })?;
        scopeguard::ScopeGuard::into_inner(cleanup);
        Ok(())
    }

    #[test]
    fn discover_recipe_finds_local_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        write_file(&dir.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        let found = discover_recipe(Some(dir)).unwrap();
        assert_eq!(found, dir.join(".ah").join("vm-recipe.toml"));
    }

    #[test]
    fn discover_recipe_walks_up_to_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        // Create a deep subdir.
        let sub = root.join("a").join("b").join("c");
        std::fs::create_dir_all(&sub).unwrap();
        let found = discover_recipe(Some(&sub)).unwrap();
        assert_eq!(found, root.join(".ah").join("vm-recipe.toml"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn open_starting_point_database_uses_explicit_db_url() {
        let tmp = tempfile::tempdir().unwrap();
        let ah_home = tempfile::tempdir().unwrap();
        let explicit_db_path = tmp.path().join("rest-bridge.sqlite");
        let explicit_db_url = format!("sqlite:{}", explicit_db_path.display());
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _db_url = EnvVarGuard::set_str(STARTING_POINT_DB_URL_ENV, &explicit_db_url);

        let db = open_starting_point_database()
            .await
            .expect("open explicit starting-point database");
        drop(db);

        assert!(
            explicit_db_path.exists(),
            "explicit starting-point DB should be opened at {}",
            explicit_db_path.display()
        );
        assert!(
            !ah_home.path().join("state.db").exists(),
            "explicit DB URL must not fall back to AH_HOME/state.db"
        );
    }

    #[test]
    #[serial_test::serial(vm_recipe_cache_env)]
    fn run_vm_build_against_mock_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        write_file(&root.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        // With the canonical `.ah/vm-recipe.toml` layout, `script =
        // "first.sh"` resolves against the project root (the parent
        // of `.ah/`), not against `.ah/` itself.
        write_file(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let args = VmBuildArgs {
            recipe: Some(root.join(".ah").join("vm-recipe.toml")),
            backend: None,
            tag: None,
            cache_from: None,
            from_stage: None,
            // This test asserts the build path. Force a rebuild so concurrent
            // full-workspace runs cannot satisfy it from another test's cache.
            no_cache: true,
            rebuild: false,
            keep_on_failure: false,
            auto: true,
        };
        let out = run_vm_build(mock, &args, Some(root), false).expect("build");
        assert!(out.contains("built image:"), "got: {out}");
        assert!(out.contains("stage first: exit 0"));
    }

    #[test]
    #[serial_test::serial(vm_recipe_cache_env)]
    fn run_vm_build_json_reports_image_cache_key_and_stages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        write_file(&root.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        write_file(&root.join("first.sh"), "#!/bin/sh\necho first\n");

        let mock = Arc::new(MockOrchestrator::new());
        let args = VmBuildArgs {
            recipe: Some(root.join(".ah").join("vm-recipe.toml")),
            backend: None,
            tag: None,
            cache_from: None,
            from_stage: None,
            no_cache: true,
            rebuild: false,
            keep_on_failure: false,
            auto: true,
        };

        let out = run_vm_build(mock, &args, Some(root), true).expect("build");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["status"], "built");
        assert_eq!(parsed["cache_hit"], false);
        assert!(parsed["image"].as_str().unwrap().contains("demo"));
        assert!(parsed["cache_key"].as_str().unwrap().len() >= 32);
        assert_eq!(parsed["image_size"]["actual_bytes"], 4096);
        assert_eq!(parsed["image_size"]["logical_bytes"], 8192);
        assert_eq!(parsed["stages"][0]["name"], "first");
        assert_eq!(parsed["stages"][0]["exit_code"], 0);
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_build_records_layer3_artifact_in_starting_point_store() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let log_path =
            root.join("run_vm_build_records_layer3_artifact_in_starting_point_store.log");
        write_file(&root.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        write_file(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        write_file(
            &log_path,
            &format!("ah_home={}\n", ah_home.path().display()),
        );

        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _recording = EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");

        let mock = Arc::new(MockOrchestrator::new());
        let args = VmBuildArgs {
            recipe: Some(root.join(".ah").join("vm-recipe.toml")),
            backend: None,
            tag: None,
            cache_from: None,
            from_stage: None,
            no_cache: true,
            rebuild: false,
            keep_on_failure: false,
            auto: true,
        };
        let out = run_vm_build(mock, &args, Some(root), false).expect("build");
        assert!(
            out.contains("built image:"),
            "got: {out}; log={}",
            log_path.display()
        );

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let records = store
            .find_by_commit(
                &root.display().to_string(),
                "unknown",
                &ah_local_db::StartingPointFilter {
                    kind: Some("clean-build".to_string()),
                    limit: Some(10),
                },
            )
            .await
            .expect("find recorded Layer-3 artifact");

        assert_eq!(records.len(), 1, "log={}", log_path.display());
        let record = &records[0];
        assert_eq!(record.artifact_kind.as_deref(), Some("local-vm-image"));
        assert!(
            record.recipe_cache_key.as_deref().is_some_and(|key| key.len() >= 32),
            "recorded artifact must carry the recipe cache key; log={}",
            log_path.display()
        );
        assert_eq!(record.artifact_size_bytes, Some(8192));
        let artifact_json: serde_json::Value =
            serde_json::from_str(record.artifact_json.as_deref().expect("artifact JSON"))
                .expect("artifact JSON parses");
        let expected_recipe = Recipe::from_str(SIMPLE_RECIPE).expect("recipe fixture parses");
        assert_eq!(artifact_json["actual_size_bytes"], 4096);
        assert_eq!(artifact_json["logical_size_bytes"], 8192);
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"]["parent_base_image"],
            expected_recipe.base.image.as_str()
        );
    }

    #[test]
    fn run_vm_starting_point_dry_run_json_is_structured() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join(".ah").join("devcontainer-recipe.toml"),
            SIMPLE_RECIPE,
        );

        let git_init = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root)
            .status()
            .expect("git init");
        assert!(git_init.success());
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "ah-test@example.invalid"])
            .current_dir(root)
            .status();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "ah-test"])
            .current_dir(root)
            .status();
        write_file(&root.join("README.md"), "init\n");
        let _ = std::process::Command::new("git")
            .args(["add", "README.md"])
            .current_dir(root)
            .status();
        let commit = std::process::Command::new("git")
            .args(["commit", "--quiet", "-m", "init"])
            .current_dir(root)
            .status()
            .expect("git commit");
        assert!(commit.success());

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("devcontainer-recipe.toml")),
            clean: false,
            dirty: true,
            r#ref: None,
            backend: Some("docker".to_string()),
            rebuild: false,
            dry_run: true,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let out = run_vm_starting_point(mock, &args, Some(root), true).expect("dry run");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["command"], "ah vm starting-point");
        assert_eq!(parsed["dry_run"], true);
        assert_eq!(parsed["mode"], "dirty");
        assert_eq!(parsed["base"]["kind"], "vm");
        assert_eq!(
            parsed["materialization_key"].as_str().expect("materialization key").len(),
            12
        );
        assert!(
            parsed["tag"]
                .as_str()
                .expect("tag")
                .contains(parsed["materialization_key"].as_str().unwrap()),
            "starting-point tag must include materialization key"
        );
        assert_eq!(
            parsed["stage"],
            "scripts/dev-vm/stages/agent-harbor-starting-point.sh"
        );
        assert_eq!(
            parsed["env"]["AH_WORKSPACE_DELTA_FILE"],
            STARTING_POINT_DELTA_DEST
        );
        assert!(
            parsed["env"]["AH_WORKSPACE_DELTA_APPLIED"]
                .as_str()
                .unwrap()
                .contains("already applied")
        );
        assert_eq!(
            parsed["env"]["AH_STARTING_POINT_BUILD_COMMAND"],
            "cargo check --workspace --all-targets --locked"
        );
        assert!(
            parsed["dirty_source_provisioning"]
                .as_str()
                .unwrap()
                .contains("ah-workspace-delta")
        );
    }

    #[test]
    fn starting_point_materialization_key_changes_with_stage_helper_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/usr/bin/env bash\necho stage-v1\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/usr/bin/env bash\necho common-v1\n",
        );
        let recipe = Recipe::from_str(SIMPLE_RECIPE).expect("recipe parses");

        let before = starting_point_materialization_key(StartingPointMaterializationKeyInput {
            recipe_bytes: SIMPLE_RECIPE.as_bytes(),
            recipe: &recipe,
            recipe_root: root,
            mode: "clean",
            target_ref: "HEAD",
            sha_output: "abc1234",
            layer3_fingerprint: Some("layer3-cache-key"),
            ah_digest: "ah-digest",
            additional_host_files: &[],
        });
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/usr/bin/env bash\necho common-v2\n",
        );
        let after = starting_point_materialization_key(StartingPointMaterializationKeyInput {
            recipe_bytes: SIMPLE_RECIPE.as_bytes(),
            recipe: &recipe,
            recipe_root: root,
            mode: "clean",
            target_ref: "HEAD",
            sha_output: "abc1234",
            layer3_fingerprint: Some("layer3-cache-key"),
            ah_digest: "ah-digest",
            additional_host_files: &[],
        });

        assert_ne!(
            before, after,
            "starting-point image identity must change when helper content changes"
        );
        assert_eq!(before.len(), 12);
        assert_eq!(after.len(), 12);
    }

    #[test]
    fn starting_point_git_bundle_advances_cached_checkout_to_resolved_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run_git_for_test(&root, &["init", "--quiet"]);
        run_git_for_test(&root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(&root, &["config", "user.name", "ah-test"]);

        write_file(&root.join("tracked.txt"), "old\n");
        run_git_for_test(&root, &["add", "tracked.txt"]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "old"]);
        let old_commit = run_git_for_test(&root, &["rev-parse", "HEAD"]);

        write_file(&root.join("tracked.txt"), "new\n");
        run_git_for_test(&root, &["add", "tracked.txt"]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "new"]);
        let new_commit = run_git_for_test(&root, &["rev-parse", "HEAD"]);

        let host_files =
            prepare_starting_point_git_bundles(&root, &new_commit, "newcommit").unwrap();
        let superproject_bundle = host_files
            .iter()
            .find(|host_file| host_file.dest == STARTING_POINT_SUPERPROJECT_BUNDLE_DEST)
            .expect("superproject bundle host file");
        assert!(
            !Path::new(&superproject_bundle.source).is_absolute(),
            "bundle source must remain recipe-relative so cache keys are stable"
        );
        assert_eq!(
            superproject_bundle.cache_key,
            HostFileCacheKeyMode::Metadata,
            "generated Git bundles are nondeterministic carrier files; the resolved commit is the cache identity"
        );
        assert!(
            host_files.iter().any(|host_file| host_file.dest
                == STARTING_POINT_BUNDLE_MANIFEST_DEST
                && host_file.cache_key == HostFileCacheKeyMode::Metadata),
            "bundle manifest must be copied into the starting-point stage"
        );

        let stale_checkout = tmp.path().join("stale-checkout");
        let clone_status = std::process::Command::new("git")
            .arg("clone")
            .arg("--quiet")
            .arg(&root)
            .arg(&stale_checkout)
            .status()
            .expect("clone stale checkout");
        assert!(clone_status.success());
        run_git_for_test(&stale_checkout, &["checkout", "--quiet", &old_commit]);
        assert_eq!(
            run_git_for_test(&stale_checkout, &["rev-parse", "HEAD"]),
            old_commit
        );

        let bundle_abs = root.join(&superproject_bundle.source);
        let bundle_arg = bundle_abs.to_string_lossy().to_string();
        run_git_for_test(
            &stale_checkout,
            &["fetch", "--no-tags", &bundle_arg, &new_commit],
        );
        run_git_for_test(&stale_checkout, &["reset", "--hard", "FETCH_HEAD"]);

        assert_eq!(
            run_git_for_test(&stale_checkout, &["rev-parse", "HEAD"]),
            new_commit,
            "clean Layer-4 materialization must advance a cached checkout to the requested host commit"
        );
        assert_eq!(
            std::fs::read_to_string(stale_checkout.join("tracked.txt")).unwrap(),
            "new\n"
        );
    }

    #[test]
    fn starting_point_git_bundle_preparation_is_concurrent_safe() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run_git_for_test(&root, &["init", "--quiet"]);
        run_git_for_test(&root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(&root, &["config", "user.name", "ah-test"]);

        for index in 0..200 {
            write_file(
                &root.join(format!("tracked-{index:03}.txt")),
                &format!("payload {index}\n"),
            );
        }
        run_git_for_test(&root, &["add", "."]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "bundle-race"]);
        let commit = run_git_for_test(&root, &["rev-parse", "HEAD"]);

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let root = root.clone();
            let commit = commit.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                prepare_starting_point_git_bundles(&root, &commit, "racecommit")
                    .map(|host_files| {
                        host_files.into_iter().map(|host_file| host_file.source).collect::<Vec<_>>()
                    })
                    .map_err(|error| format!("{error:#}"))
            }));
        }

        let mut sources = Vec::new();
        for handle in handles {
            sources.push(
                handle
                    .join()
                    .expect("bundle preparation thread should not panic")
                    .expect("concurrent bundle preparation should succeed"),
            );
        }

        assert_eq!(
            sources[0], sources[1],
            "concurrent callers must publish and reuse the same stable carrier paths"
        );
        assert!(
            root.join(STARTING_POINT_BUNDLE_DIR)
                .join("racecommit")
                .join("superproject.bundle")
                .is_file(),
            "stable bundle directory should be published atomically"
        );
        assert!(
            !root.join(STARTING_POINT_BUNDLE_DIR).join("racecommit.lock").exists(),
            "bundle lock directory should be released"
        );
    }

    #[test]
    fn derived_starting_point_stage_env_propagates_project_build_command() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "demo:latest"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"

[stage.env]
AH_PROJECT_BUILD_ROOT = "/workspace/demo"
AH_NIX_DEVSHELL = "lean"
AH_STARTING_POINT_BUILD_COMMAND = "just warm-starting-point"
AH_STARTING_POINT_VERIFY_COMMAND = "just verify-starting-point"

[output]
tags = ["latest"]
"#,
        )
        .expect("recipe parses");

        let env = derived_starting_point_stage_env(&recipe, "clean", "HEAD");

        assert_eq!(
            env.get("AH_STARTING_POINT_BUILD_COMMAND").map(String::as_str),
            Some("just warm-starting-point")
        );
        assert_eq!(
            env.get("AH_STARTING_POINT_VERIFY_COMMAND").map(String::as_str),
            Some("just verify-starting-point")
        );
        assert_eq!(
            env.get("AH_PROJECT_BUILD_ROOT").map(String::as_str),
            Some("/workspace/demo")
        );
        assert_eq!(
            env.get("AH_STARTING_POINT_MODE").map(String::as_str),
            Some("clean")
        );
        assert_eq!(
            env.get("AH_STARTING_POINT_BUNDLE_MANIFEST").map(String::as_str),
            Some(STARTING_POINT_BUNDLE_MANIFEST_DEST)
        );
    }

    #[test]
    fn derived_starting_point_stage_uses_recipe_relative_host_files() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo"
description = "demo"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "demo:latest"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"

[output]
tags = ["latest"]
"#,
        )
        .expect("recipe parses");

        let stage =
            derived_starting_point_stage_with_host_files(&recipe, "clean", "HEAD", Vec::new());

        assert_eq!(stage.script, AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT);
        assert!(stage.cache_key_inputs.contains(&AGENT_HARBOR_PROJECT_COMMON_SCRIPT.to_string()));
        assert_eq!(stage.host_files.len(), 1);
        assert_eq!(
            stage.host_files[0].source,
            AGENT_HARBOR_PROJECT_COMMON_SCRIPT
        );
        assert_eq!(stage.host_files[0].cache_key, HostFileCacheKeyMode::Content);
        assert!(
            !Path::new(&stage.host_files[0].source).is_absolute(),
            "derived starting-point recipes must not bake absolute source paths into cache-keyed TOML"
        );
    }

    #[test]
    #[serial_test::serial(vm_recipe_cache_env)]
    fn run_vm_starting_point_dirty_linux_vm_recipe_runs_delta_stage() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        write_file(
            &root.join(".ah").join("vm-recipe-linux.toml"),
            LINUX_VM_RECIPE,
        );
        write_file(&root.join("bootstrap.sh"), "#!/bin/sh\necho bootstrap\n");
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/bin/sh\necho starting-point\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/bin/sh\n",
        );
        write_file(&root.join("README.md"), "clean\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "init"]);
        write_file(&root.join("README.md"), "dirty tracked change\n");

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: false,
            dirty: true,
            r#ref: None,
            backend: None,
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("dirty Linux VM starting point");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["mode"], "dirty");
        assert!(
            parsed["tag"].as_str().unwrap().contains("-dirty-"),
            "dirty starting-point tag must include the mode: {parsed}"
        );
        assert_eq!(
            parsed["build"]["stages"][0]["name"],
            "agent-harbor-starting-point"
        );
        let delta_dir = root
            .join(STARTING_POINT_DELTA_DIR)
            .read_dir()
            .expect("dirty delta dir should exist")
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("read dirty delta entries");
        assert_eq!(delta_dir.len(), 1, "expected one dirty delta payload");
        let delta_payload =
            std::fs::read_to_string(delta_dir[0].path()).expect("read dirty delta payload");
        assert!(
            delta_payload.contains("dirty tracked change"),
            "dirty delta payload should contain tracked workspace changes: {delta_payload}"
        );
    }

    #[test]
    fn starting_point_dirty_payload_content_keys_exact_cache_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        prepare_image_backed_starting_point_project(
            root,
            ".ah/devcontainer-recipe.toml",
            LINUX_DEVCONTAINER_RECIPE,
        );
        write_file(&root.join("deleted.txt"), "delete me\n");
        std::fs::write(root.join("binary.dat"), [0_u8, 1, 2, 0, 255]).unwrap();
        write_file(&root.join("executable.sh"), "#!/bin/sh\nexit 0\n");
        write_file(&root.join(".gitignore"), "ignored-generated/\n");
        write_file(
            &root.join("ignored-generated").join("compiler-output"),
            "ignored baseline\n",
        );
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "add delta fixtures"]);
        let commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let log_path = write_m66_log(
            "starting_point_dirty_payload_content_keys_exact_cache_identity",
            format!("root={}\ncommit={commit}\n", root.display()),
        );
        let recipe_path = root.join(".ah").join("devcontainer-recipe.toml");
        let recipe_bytes = std::fs::read(&recipe_path).expect("read recipe");
        let recipe = Recipe::from_str(std::str::from_utf8(&recipe_bytes).unwrap()).unwrap();
        let key_for_current_delta = || {
            let mut host_files =
                prepare_starting_point_git_bundles(root, &commit, &commit[..7]).unwrap();
            host_files.extend(prepare_starting_point_dirty_delta(root, root, &commit).unwrap());
            starting_point_materialization_key(StartingPointMaterializationKeyInput {
                recipe_bytes: &recipe_bytes,
                recipe: &recipe,
                recipe_root: root,
                mode: "dirty",
                target_ref: &commit,
                sha_output: &commit[..7],
                layer3_fingerprint: Some("stable-layer3-identity"),
                ah_digest: "stable-ah-digest",
                additional_host_files: &host_files,
            })
        };
        let clean_delta_key = key_for_current_delta();
        let clean_delta_tag = starting_point_tag_suffix("dirty", &commit[..7], &clean_delta_key);
        let repeated_key = key_for_current_delta();
        let repeated_tag = starting_point_tag_suffix("dirty", &commit[..7], &repeated_key);
        assert_eq!(
            repeated_key,
            clean_delta_key,
            "identical dirty payloads must reuse one cache identity; log={}",
            log_path.display()
        );
        assert_eq!(
            repeated_tag,
            clean_delta_tag,
            "identical dirty payloads must reuse one image tag; log={}",
            log_path.display()
        );

        write_file(
            &root.join("ignored-generated").join("compiler-output"),
            "ignored changed output\n",
        );
        let ignored_change_key = key_for_current_delta();
        assert_eq!(
            ignored_change_key,
            clean_delta_key,
            "ignored generated output must not affect dirty source identity; log={}",
            log_path.display()
        );

        let mut relocated_host_files =
            prepare_starting_point_git_bundles(root, &commit, &commit[..7]).unwrap();
        relocated_host_files
            .extend(prepare_starting_point_dirty_delta(root, root, &commit).unwrap());
        let delta_host_file = relocated_host_files.last_mut().expect("dirty delta host file");
        let original_source = root.join(&delta_host_file.source);
        let relocated_source =
            root.join(STARTING_POINT_GENERATED_DIR).join("relocated-identical-delta.json");
        std::fs::copy(&original_source, &relocated_source)
            .expect("relocate identical delta carrier");
        delta_host_file.source = relocated_source
            .strip_prefix(root)
            .expect("relocated carrier below recipe root")
            .display()
            .to_string();
        let relocated_carrier_key =
            starting_point_materialization_key(StartingPointMaterializationKeyInput {
                recipe_bytes: &recipe_bytes,
                recipe: &recipe,
                recipe_root: root,
                mode: "dirty",
                target_ref: &commit,
                sha_output: &commit[..7],
                layer3_fingerprint: Some("stable-layer3-identity"),
                ah_digest: "stable-ah-digest",
                additional_host_files: &relocated_host_files,
            });
        assert_eq!(
            relocated_carrier_key,
            clean_delta_key,
            "carrier host path must not affect logical materialization identity; log={}",
            log_path.display()
        );

        let assert_tracked_change_changes_identity = |case: &str, changed_key: &str| {
            assert_ne!(
                changed_key,
                clean_delta_key,
                "{case} must change the complete dirty materialization key; log={}",
                log_path.display()
            );
            assert_ne!(
                starting_point_tag_suffix("dirty", &commit[..7], changed_key),
                clean_delta_tag,
                "{case} must change the exact-cache image tag; log={}",
                log_path.display()
            );
        };

        write_file(&root.join("README.md"), "unstaged tracked payload\n");
        let unstaged_key = key_for_current_delta();
        assert_tracked_change_changes_identity("unstaged tracked content", &unstaged_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        write_file(&root.join("README.md"), "staged tracked payload\n");
        run_git_for_test(root, &["add", "README.md"]);
        let staged_key = key_for_current_delta();
        assert_tracked_change_changes_identity("staged tracked content", &staged_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        std::fs::remove_file(root.join("deleted.txt")).unwrap();
        let deleted_key = key_for_current_delta();
        assert_tracked_change_changes_identity("tracked deletion", &deleted_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        std::fs::write(root.join("binary.dat"), [0_u8, 9, 8, 0, 255]).unwrap();
        let binary_key = key_for_current_delta();
        assert_tracked_change_changes_identity("tracked binary content", &binary_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        run_git_for_test(root, &["update-index", "--chmod=+x", "executable.sh"]);
        let executable_key = key_for_current_delta();
        assert_tracked_change_changes_identity("tracked executable bit", &executable_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        write_file(&root.join("untracked.txt"), "first untracked payload\n");
        let untracked_key = key_for_current_delta();
        assert_tracked_change_changes_identity("untracked file content", &untracked_key);
        write_file(&root.join("untracked.txt"), "second untracked payload\n");
        let changed_untracked_key = key_for_current_delta();
        assert_ne!(
            changed_untracked_key,
            untracked_key,
            "different untracked payloads must not alias; log={}",
            log_path.display()
        );
        std::fs::remove_file(root.join("untracked.txt")).unwrap();

        let symlink_blob = run_git_for_test(root, &["hash-object", "-w", "README.md"]);
        let symlink_cacheinfo = format!("120000,{symlink_blob},tracked-link");
        run_git_for_test(
            root,
            &["update-index", "--add", "--cacheinfo", &symlink_cacheinfo],
        );
        let symlink_key = key_for_current_delta();
        assert_tracked_change_changes_identity("tracked symlink payload", &symlink_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        let gitlink_cacheinfo = format!("160000,{commit},vendor/submodule");
        run_git_for_test(
            root,
            &["update-index", "--add", "--cacheinfo", &gitlink_cacheinfo],
        );
        let submodule_key = key_for_current_delta();
        assert_tracked_change_changes_identity("staged submodule gitlink", &submodule_key);
        run_git_for_test(root, &["reset", "--hard", "HEAD"]);

        append_m66_log(
            &log_path,
            format!(
                "clean={clean_delta_key}\nunstaged={unstaged_key}\nstaged={staged_key}\n\
                 deleted={deleted_key}\nbinary={binary_key}\nexecutable={executable_key}\n\
                 untracked={untracked_key}\nchanged_untracked={changed_untracked_key}\n\
                 ignored_change={ignored_change_key}\nrelocated_carrier={relocated_carrier_key}\n\
                 symlink={symlink_key}\nsubmodule={submodule_key}"
            ),
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn e2e_dirty_starting_point_reuses_only_identical_materialization() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/vm-recipe-linux.toml",
            LINUX_VM_RECIPE,
        );
        let log_path = write_m66_log(
            "e2e_dirty_starting_point_reuses_only_identical_materialization",
            format!(
                "root={}\nah_home={}\ncommit={commit}\n",
                root.display(),
                ah_home.path().display()
            ),
        );
        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: false,
            dirty: true,
            r#ref: None,
            backend: None,
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        write_file(&root.join("README.md"), "first dirty state\n");
        let first = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("first dirty starting point");
        append_m66_log(&log_path, format!("first_json={first}"));
        append_m66_log(
            &log_path,
            format!(
                "untracked_after_first={:?}",
                git_stdout(root, &["ls-files", "--others", "--exclude-standard"])
            ),
        );
        let first: serde_json::Value = serde_json::from_str(&first).expect("valid first JSON");
        assert_eq!(first["mode"], "dirty", "{}", m66_log_context(&log_path));
        assert_eq!(
            first["build"]["status"],
            "built",
            "{}",
            m66_log_context(&log_path)
        );
        let first_key = first["materialization_key"]
            .as_str()
            .expect("first materialization key")
            .to_string();
        let first_artifact = first["artifact"]["artifact_identity"]
            .as_str()
            .expect("first artifact identity")
            .to_string();

        let repeated = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("identical dirty starting point");
        append_m66_log(&log_path, format!("repeated_json={repeated}"));
        let repeated: serde_json::Value =
            serde_json::from_str(&repeated).expect("valid repeated JSON");
        assert_eq!(
            repeated["build"]["status"],
            "cache-hit",
            "identical dirty materialization must use the recorded exact-key artifact; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(repeated["materialization_key"], first_key);
        assert_eq!(repeated["artifact"]["artifact_identity"], first_artifact);
        assert!(
            repeated["build"]["stages"].as_array().expect("cache-hit stages").is_empty(),
            "an exact dirty cache hit must execute no build stage; {}",
            m66_log_context(&log_path)
        );

        write_file(&root.join("README.md"), "second dirty state\n");
        let changed = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("changed dirty starting point");
        append_m66_log(&log_path, format!("changed_json={changed}"));
        let changed: serde_json::Value =
            serde_json::from_str(&changed).expect("valid changed JSON");
        assert_eq!(
            changed["build"]["status"],
            "built",
            "a changed tracked delta must not reuse the prior dirty artifact; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(changed["materialization_key"], first_key);
        assert_ne!(changed["artifact"]["artifact_identity"], first_artifact);
        let changed_key = changed["materialization_key"]
            .as_str()
            .expect("changed materialization key")
            .to_string();
        let changed_artifact = changed["artifact"]["artifact_identity"]
            .as_str()
            .expect("changed artifact identity")
            .to_string();

        let changed_repeated = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("repeated changed dirty starting point");
        append_m66_log(
            &log_path,
            format!("changed_repeated_json={changed_repeated}"),
        );
        let changed_repeated: serde_json::Value =
            serde_json::from_str(&changed_repeated).expect("valid changed repeat JSON");
        assert_eq!(changed_repeated["build"]["status"], "cache-hit");
        assert_eq!(changed_repeated["materialization_key"], changed_key);
        assert_eq!(
            changed_repeated["artifact"]["artifact_identity"],
            changed_artifact
        );

        let changed_image = changed_repeated["build"]["image"]
            .as_str()
            .expect("changed exact-cache image")
            .to_string();
        mock.mark_image_missing(&changed_image);
        let create_count_before_stale =
            mock.calls().iter().filter(|call| call.as_str() == "create_vm").count();
        let stale_rebuilt = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("stale exact dirty starting point should rebuild");
        append_m66_log(&log_path, format!("stale_rebuilt_json={stale_rebuilt}"));
        let stale_rebuilt: serde_json::Value =
            serde_json::from_str(&stale_rebuilt).expect("valid stale rebuild JSON");
        assert_eq!(
            stale_rebuilt["build"]["status"],
            "built",
            "a missing provider image must not be returned as an exact dirty cache hit; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            stale_rebuilt["parent_layer"]["kind"],
            "layer3-project-image",
            "dirty artifacts are exact-cache candidates, never incremental rebuild parents; {}",
            m66_log_context(&log_path)
        );
        assert!(
            stale_rebuilt["build"]["stages"]
                .as_array()
                .is_some_and(|stages| !stages.is_empty()),
            "stale exact dirty artifacts must execute the Layer-4 build stage; {}",
            m66_log_context(&log_path)
        );
        let calls_after_stale = mock.calls();
        assert!(
            calls_after_stale
                .iter()
                .any(|call| call == &format!("image_digest:{changed_image}")),
            "exact dirty provider availability must be probed; calls={calls_after_stale:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls_after_stale.iter().filter(|call| call.as_str() == "create_vm").count(),
            create_count_before_stale + 1,
            "a stale exact dirty artifact must build one replacement Layer-4 image; calls={calls_after_stale:?}; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(
            &log_path,
            format!(
                "first_key={first_key}\nfirst_artifact={first_artifact}\n\
                 changed_key={changed_key}\nchanged_artifact={changed_artifact}"
            ),
        );
    }

    #[test]
    #[serial_test::serial(vm_recipe_cache_env)]
    fn run_vm_starting_point_clean_linux_vm_recipe_runs_derived_stage() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        write_file(
            &root.join(".ah").join("vm-recipe-linux.toml"),
            LINUX_VM_RECIPE,
        );
        write_file(&root.join("bootstrap.sh"), "#!/bin/sh\necho bootstrap\n");
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/bin/sh\necho starting-point\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/bin/sh\n",
        );
        write_file(&root.join("README.md"), "demo\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "init"]);

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: None,
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("clean Linux VM starting point");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["command"], "ah vm starting-point");
        assert_eq!(parsed["mode"], "clean");
        assert!(
            parsed["tag"].as_str().unwrap().contains("startingpoint-"),
            "starting-point tag must include the Layer-4 marker: {parsed}"
        );
        let layer3_image = parsed["layer3"]["image"].as_str().expect("layer3 image");
        let starting_point_image = parsed["build"]["image"].as_str().expect("starting-point image");
        let tag = parsed["tag"].as_str().expect("starting-point tag");
        assert_ne!(
            starting_point_image, layer3_image,
            "Layer-4 starting-point image must not overwrite the Layer-3 project image"
        );
        assert!(
            starting_point_image.contains(tag),
            "VM starting-point image name must include the materialized tag; image={starting_point_image}, tag={tag}"
        );
        assert_eq!(parsed["layer3"]["stages"][0]["name"], "bootstrap");
        assert_eq!(
            parsed["build"]["stages"][0]["name"],
            "agent-harbor-starting-point"
        );
        let repeated = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("same clean Linux VM starting point should hit cache");
        let repeated: serde_json::Value = serde_json::from_str(&repeated).expect("valid JSON");
        assert_eq!(
            repeated["layer3"]["cache_hit"], true,
            "Layer-3 project image should be cached on same-input repeat: {repeated}"
        );
        assert_eq!(
            repeated["build"]["cache_hit"], true,
            "Layer-4 starting-point image should be cached on same-input repeat: {repeated}"
        );
        let calls = mock.calls();
        let create_count = calls.iter().filter(|call| call.as_str() == "create_vm").count();
        let finalize_count =
            calls.iter().filter(|call| call.starts_with("finalize_as_image:")).count();
        assert_eq!(
            create_count, 2,
            "Layer-3 and Layer-4 VM builds should each create a VM; calls={calls:?}"
        );
        assert_eq!(
            finalize_count, 2,
            "Layer-3 and Layer-4 VM builds should both finalize images; calls={calls:?}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn e2e_image_backed_starting_points_qemu() {
        use ah_domain_types::starting_point::{
            StartingPointArtifactKind, StartingPointExecutionEnvironment,
            StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/vm-recipe-linux.toml",
            LINUX_VM_RECIPE,
        );
        let log_path = write_m66_log(
            "e2e_image_backed_starting_points_qemu",
            format!(
                "root={}\nah_home={}\ncommit={commit}\n",
                root.display(),
                ah_home.path().display()
            ),
        );

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("qemu".to_string()),
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let first = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("first QEMU-style Layer-4 starting point");
        append_m66_log(&log_path, format!("first_json={first}"));
        let first: serde_json::Value = serde_json::from_str(&first).expect("valid first JSON");
        assert_eq!(first["mode"], "clean", "log={}", log_path.display());
        assert_eq!(
            first["layer3"]["status"],
            "built",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            first["build"]["status"],
            "built",
            "log={}",
            log_path.display()
        );
        assert_eq!(first["parent_layer"]["kind"], "layer3-project-image");
        assert_eq!(first["resolved_ref"], commit);
        let first_artifact_identity = first["artifact"]["artifact_identity"]
            .as_str()
            .expect("first artifact identity")
            .to_string();
        let first_image =
            first["build"]["image"].as_str().expect("first provider image").to_string();

        let calls_after_first = mock.calls();
        assert_eq!(
            calls_after_first.iter().filter(|call| call.as_str() == "create_vm").count(),
            2,
            "first run should build Layer-3 and Layer-4 exactly once; calls={calls_after_first:?}; log={}",
            log_path.display()
        );

        let repeated = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("repeat QEMU-style Layer-4 starting point");
        append_m66_log(&log_path, format!("repeated_json={repeated}"));
        let repeated: serde_json::Value =
            serde_json::from_str(&repeated).expect("valid repeated JSON");
        assert_eq!(repeated["build"]["status"], "cache-hit");
        assert_eq!(repeated["build"]["cache_hit"], true);
        assert_eq!(
            repeated["layer3"]["status"],
            "skipped",
            "exact Layer-4 cache hit must avoid rebuilding the Layer-3 parent; log={}",
            log_path.display()
        );
        assert_eq!(
            repeated["artifact"]["artifact_identity"],
            first_artifact_identity
        );
        assert_eq!(
            repeated["retention"]["deleted_count"],
            0,
            "no-work cache hit should not run retention deletion; log={}",
            log_path.display()
        );
        let calls_after_repeat = mock.calls();
        assert_eq!(
            calls_after_repeat.iter().filter(|call| call.as_str() == "create_vm").count(),
            2,
            "repeat launch must reuse the exact Layer-4 artifact without creating another VM; calls={calls_after_repeat:?}; log={}",
            log_path.display()
        );

        mock.mark_image_missing(&first_image);
        let stale_rebuilt = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("missing clean provider image should rebuild Layer 4");
        append_m66_log(&log_path, format!("stale_rebuilt_json={stale_rebuilt}"));
        let stale_rebuilt: serde_json::Value =
            serde_json::from_str(&stale_rebuilt).expect("valid stale clean rebuild JSON");
        assert_eq!(
            stale_rebuilt["build"]["status"],
            "built",
            "a missing clean provider image must bypass exact and recipe-stage caches; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            stale_rebuilt["parent_layer"]["kind"],
            "layer3-project-image"
        );
        assert!(
            stale_rebuilt["build"]["stages"]
                .as_array()
                .is_some_and(|stages| !stages.is_empty()),
            "missing clean provider image must execute the Layer-4 stage; {}",
            m66_log_context(&log_path)
        );
        let calls_after_stale = mock.calls();
        assert!(
            calls_after_stale
                .iter()
                .any(|call| call == &format!("image_digest:{first_image}")),
            "clean exact-provider availability must be probed; calls={calls_after_stale:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls_after_stale.iter().filter(|call| call.as_str() == "create_vm").count(),
            3,
            "stale clean exact reuse must create one replacement Layer-4 VM; calls={calls_after_stale:?}; {}",
            m66_log_context(&log_path)
        );

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let records = store
            .find_by_commit(
                &root.display().to_string(),
                &commit,
                &ah_local_db::StartingPointFilter {
                    kind: Some("clean-build".to_string()),
                    limit: Some(20),
                },
            )
            .await
            .expect("find QEMU image-backed artifacts");
        let layer4 = records
            .iter()
            .find(|record| starting_point_record_layer(record) == Some(4))
            .expect("Layer-4 record should be persisted");
        assert_eq!(
            layer4.artifact_kind.as_deref(),
            Some(StartingPointArtifactKind::LocalVmImage.as_str()),
            "QEMU-style recipe must persist a local VM image artifact; log={}",
            log_path.display()
        );
        let environment: StartingPointExecutionEnvironment = serde_json::from_str(
            layer4
                .execution_environment_json
                .as_deref()
                .expect("execution environment JSON"),
        )
        .expect("parse execution environment");
        assert_eq!(
            environment.kind,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "QEMU-style recipe must be visible as a local VM artifact; log={}",
            log_path.display()
        );
        assert_eq!(environment.name, "mock");
        let provider_ref: ProviderNativeArtifactRef = serde_json::from_str(
            layer4.provider_artifact_ref_json.as_deref().expect("provider ref JSON"),
        )
        .expect("parse provider ref");
        assert_eq!(provider_ref.provider, "mock");
        assert_eq!(
            provider_ref
                .metadata
                .get(LOCAL_VM_TARGET_SSH_USER_METADATA_KEY)
                .map(String::as_str),
            Some("agent"),
            "QEMU-style recipe must persist the recipe SSH user for live local-VM bootstrap; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn live_qemu_layer3_layer4_build_reuse_launch_and_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir().expect("create live QEMU starting-point fixture dir");
        let root = tmp.path();
        let ah_home = tempfile::tempdir().expect("create isolated AH_HOME");
        let log_path = write_m66_log(
            "live_qemu_layer3_layer4_build_reuse_launch_and_cleanup",
            format!(
                "root={}\nah_home={}\n",
                root.display(),
                ah_home.path().display()
            ),
        );
        let Some(base_image) = live_qemu_image_path(&log_path)? else {
            ci_skip_tracker::skip!(LIVE_QEMU_IMAGE_SKIP_REASON);
        };
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let qemu = ScopedQemuState::new(&log_path)?;

        let parent_commit = prepare_live_qemu_starting_point_project(root, &base_image);
        append_m66_log(&log_path, format!("parent_commit={parent_commit}"));
        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("qemu".to_string()),
            rebuild: false,
            dry_run: false,
        };

        let first = run_vm_starting_point(qemu.orchestrator.clone(), &args, Some(root), true)
            .with_context(|| {
                format!(
                    "first live QEMU Layer-4 build; {}",
                    m66_log_context(&log_path)
                )
            })?;
        append_m66_log(&log_path, format!("first_json={first}"));
        let first: serde_json::Value = serde_json::from_str(&first)
            .with_context(|| format!("parse first JSON; {}", m66_log_context(&log_path)))?;
        assert_eq!(first["mode"], "clean", "{}", m66_log_context(&log_path));
        assert_eq!(
            first["resolved_ref"],
            parent_commit,
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            first["parent_layer"]["kind"],
            "layer3-project-image",
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            first["layer3"]["status"],
            "built",
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            first["build"]["status"],
            "built",
            "{}",
            m66_log_context(&log_path)
        );
        let layer3_image = first["layer3"]["image"].as_str().expect("Layer-3 image").to_string();
        let first_image =
            first["build"]["image"].as_str().expect("first Layer-4 image").to_string();
        let first_artifact_identity = first["artifact"]["artifact_identity"]
            .as_str()
            .expect("first artifact identity")
            .to_string();
        image_digest_must_exist(&qemu.orchestrator, &layer3_image, &log_path)?;
        image_digest_must_exist(&qemu.orchestrator, &first_image, &log_path)?;
        qemu.assert_no_vms("after_first_layer4_build")?;

        let repeated = run_vm_starting_point(qemu.orchestrator.clone(), &args, Some(root), true)
            .with_context(|| {
                format!(
                    "repeat live QEMU Layer-4 exact-cache query; {}",
                    m66_log_context(&log_path)
                )
            })?;
        append_m66_log(&log_path, format!("repeated_json={repeated}"));
        let repeated: serde_json::Value = serde_json::from_str(&repeated)
            .with_context(|| format!("parse repeated JSON; {}", m66_log_context(&log_path)))?;
        assert_eq!(
            repeated["build"]["status"],
            "cache-hit",
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            repeated["layer3"]["status"],
            "skipped",
            "exact Layer-4 reuse must not rebuild Layer-3; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            repeated["artifact"]["artifact_identity"],
            first_artifact_identity,
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            repeated["retention"]["deleted_count"],
            0,
            "exact cache reuse must not run retention deletion; {}",
            m66_log_context(&log_path)
        );
        qemu.assert_no_vms("after_exact_layer4_reuse")?;

        let child_commit = commit_live_qemu_child(root);
        append_m66_log(&log_path, format!("child_commit={child_commit}"));
        let child = run_vm_starting_point(qemu.orchestrator.clone(), &args, Some(root), true)
            .with_context(|| {
                format!(
                    "child live QEMU Layer-4 incremental build; {}",
                    m66_log_context(&log_path)
                )
            })?;
        append_m66_log(&log_path, format!("child_json={child}"));
        let child: serde_json::Value = serde_json::from_str(&child)
            .with_context(|| format!("parse child JSON; {}", m66_log_context(&log_path)))?;
        assert_eq!(
            child["resolved_ref"],
            child_commit,
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            child["parent_layer"]["kind"],
            "layer4-ancestor",
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            child["parent_layer"]["image"],
            first_image,
            "child build must reuse the previous Layer-4 image as parent; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            child["layer3"]["status"],
            "skipped",
            "child build from Layer-4 ancestor must not rebuild Layer-3; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            child["build"]["status"],
            "built",
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            child["artifact"]["parent_artifact_identity"],
            first_artifact_identity,
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            child["retention"]["deleted_count"],
            1,
            "keep_count=1 must remove the previous Layer-4 image after child build; {}",
            m66_log_context(&log_path)
        );
        let child_image =
            child["build"]["image"].as_str().expect("child Layer-4 image").to_string();
        assert_image_missing(&qemu.orchestrator, &first_image, &log_path);
        image_digest_must_exist(&qemu.orchestrator, &layer3_image, &log_path)?;
        image_digest_must_exist(&qemu.orchestrator, &child_image, &log_path)?;
        qemu.assert_no_vms("after_child_layer4_build")?;

        launch_qemu_image_and_assert_checkout(
            &qemu.orchestrator,
            &child_image,
            &child_commit,
            "child",
            &log_path,
        )?;
        qemu.assert_no_vms("after_child_image_launch_cleanup")?;

        qemu.orchestrator.delete_image(&child_image).with_context(|| {
            format!("delete child Layer-4 image; {}", m66_log_context(&log_path))
        })?;
        qemu.orchestrator
            .delete_image(&layer3_image)
            .with_context(|| format!("delete Layer-3 image; {}", m66_log_context(&log_path)))?;
        let remaining_images = qemu.orchestrator.list_images().with_context(|| {
            format!(
                "list images after explicit cleanup; {}",
                m66_log_context(&log_path)
            )
        })?;
        append_m66_log(&log_path, format!("remaining_images={remaining_images:?}"));
        assert!(
            remaining_images.is_empty(),
            "explicit image cleanup should leave the scoped QEMU image store empty, got {remaining_images:?}; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(&log_path, "PASSED");
        Ok(())
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_same_commit_stale_layer4_key_rebuilds() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/vm-recipe-linux.toml",
            LINUX_VM_RECIPE,
        );
        let log_path = write_m66_log(
            "run_vm_starting_point_same_commit_stale_layer4_key_rebuilds",
            format!(
                "root={}\nah_home={}\ncommit={commit}\n",
                root.display(),
                ah_home.path().display()
            ),
        );
        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("qemu".to_string()),
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let first = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("first Layer-4 starting point");
        let first: serde_json::Value = serde_json::from_str(&first).expect("valid first JSON");
        let first_materialization_key = first["materialization_key"]
            .as_str()
            .expect("first materialization key")
            .to_string();
        let first_artifact_identity = first["artifact"]["artifact_identity"]
            .as_str()
            .expect("first artifact identity")
            .to_string();
        let first_image = first["build"]["image"].as_str().expect("first image").to_string();
        let first_create_count =
            mock.calls().iter().filter(|call| call.as_str() == "create_vm").count();
        assert_eq!(first_create_count, 2, "log={}", log_path.display());

        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/bin/sh\necho updated starting-point materialization\n",
        );

        let second = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("same-commit stale Layer-4 starting point should rebuild");
        let second: serde_json::Value = serde_json::from_str(&second).expect("valid second JSON");
        assert_eq!(second["resolved_ref"], commit);
        assert_ne!(
            second["materialization_key"],
            first_materialization_key,
            "helper changes at the same commit must change the materialization key; log={}",
            log_path.display()
        );
        assert_eq!(
            second["parent_layer"]["kind"],
            "layer3-project-image",
            "a stale same-commit Layer-4 image must not become the rebuild parent; log={}",
            log_path.display()
        );
        assert_ne!(
            second["parent_layer"]["image"],
            first_image,
            "stale same-commit Layer-4 image must not become the derived recipe base; log={}",
            log_path.display()
        );
        assert_eq!(
            second["build"]["status"],
            "built",
            "same-commit stale Layer-4 record must not be returned as a no-work cache hit; log={}",
            log_path.display()
        );
        assert_eq!(second["build"]["cache_hit"], false);
        assert_ne!(
            second["artifact"]["artifact_identity"],
            first_artifact_identity,
            "rebuild must record a fresh Layer-4 artifact; log={}",
            log_path.display()
        );
        assert_eq!(
            second["artifact"]["parent_artifact_identity"],
            second["parent_layer"]["artifact_identity"],
            "rebuilt Layer-4 artifact must point at the selected Layer-3 parent; log={}",
            log_path.display()
        );

        let calls_after_second = mock.calls();
        assert!(
            calls_after_second.iter().filter(|call| call.as_str() == "create_vm").count()
                > first_create_count,
            "stale same-commit record must invoke the builder again; calls={calls_after_second:?}; log={}",
            log_path.display()
        );
        assert!(
            calls_after_second
                .iter()
                .any(|call| call == &format!("image_digest:{first_image}")),
            "stale same-commit Layer-4 image availability should be probed before rejecting it; calls={calls_after_second:?}; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_reuses_existing_layer3_project_image_before_building() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/vm-recipe-linux.toml",
            LINUX_VM_RECIPE,
        );
        let log_path = write_m66_log(
            "run_vm_starting_point_reuses_existing_layer3_project_image_before_building",
            format!(
                "root={}\nah_home={}\ncommit={commit}\n",
                root.display(),
                ah_home.path().display()
            ),
        );
        let recipe_path = root.join(".ah").join("vm-recipe-linux.toml");
        let recipe_bytes = std::fs::read(&recipe_path).expect("read fixture recipe");
        let recipe = Recipe::from_str(std::str::from_utf8(&recipe_bytes).unwrap())
            .expect("parse fixture recipe");
        let mock = Arc::new(MockOrchestrator::new());
        let ah_digest = self_digest().unwrap_or_else(|_| "unknown".to_string());
        let layer3_cache_key =
            layer3_project_cache_key(mock.as_ref(), &recipe, &recipe_bytes, root, &ah_digest)
                .expect("compute fixture Layer-3 cache key");

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let layer3_record = store
            .record_layer3_project_image_artifact(
                &ah_local_db::RecordLayer3ProjectImageArtifactParams {
                    repo_url: starting_point_repo_url(root),
                    resolved_source_commit: commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: layer3_cache_key.clone(),
                    recipe_name: "demo".to_string(),
                    parent_base_image: recipe.base.image.clone(),
                    parent_base_image_digest: "sha256:mock-base-image".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "seeded-layer3-project-image".to_string(),
                    execution_environment: StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::LocalVm,
                        name: "mock".to_string(),
                    },
                    architecture: StartingPointArchitecture {
                        os: "linux".to_string(),
                        arch: std::env::consts::ARCH.to_string(),
                        variant: None,
                    },
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed reusable Layer-3 artifact");
        append_m66_log(
            &log_path,
            format!(
                "layer3_record={}\nlayer3_identity={:?}\nlayer3_cache_key={layer3_cache_key}",
                layer3_record.id, layer3_record.artifact_identity
            ),
        );

        let args = VmStartingPointArgs {
            from_recipe: Some(recipe_path),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("qemu".to_string()),
            rebuild: false,
            dry_run: false,
        };

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("starting point should reuse recorded Layer-3 project image");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["resolved_ref"], commit);
        assert_eq!(parsed["parent_layer"]["kind"], "layer3-project-image");
        assert_eq!(
            parsed["parent_layer"]["image"],
            "seeded-layer3-project-image",
            "recorded Layer-3 provider image should become the Layer-4 base; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            parsed["parent_layer"]["artifact_identity"],
            layer3_record.artifact_identity.as_deref().unwrap(),
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(parsed["layer3"]["status"], "skipped");
        assert_eq!(
            parsed["layer3"]["reason"],
            "reused existing Layer-3 project image artifact"
        );
        assert_eq!(parsed["build"]["status"], "built");
        assert_eq!(
            parsed["artifact"]["parent_artifact_identity"],
            layer3_record.artifact_identity.as_deref().unwrap(),
            "Layer-4 artifact must point at the reused Layer-3 artifact; {}",
            m66_log_context(&log_path)
        );

        let calls = mock.calls();
        assert!(
            calls.iter().any(|call| call == "image_digest:seeded-layer3-project-image"),
            "reused Layer-3 artifact availability must be probed; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls.iter().filter(|call| call.as_str() == "create_vm").count(),
            1,
            "only the derived Layer-4 image should be built; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls.iter().filter(|call| call.starts_with("finalize_as_image:")).count(),
            1,
            "Layer-3 should not be finalized again when a reusable artifact exists; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_stale_layer4_ancestor_falls_back_to_layer3() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let parent_commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/vm-recipe-linux.toml",
            LINUX_VM_RECIPE,
        );
        let log_path = write_m66_log(
            "run_vm_starting_point_stale_layer4_ancestor_falls_back_to_layer3",
            format!(
                "root={}\nah_home={}\nparent_commit={parent_commit}\n",
                root.display(),
                ah_home.path().display()
            ),
        );

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let stale_record = store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: root.canonicalize().unwrap().display().to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "stale-parent-cache-key".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: "sp-artifact-sha256-layer3-stale".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "stale-layer4-ancestor-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::LocalVm,
                        name: "mock".to_string(),
                    },
                    architecture: StartingPointArchitecture {
                        os: "linux".to_string(),
                        arch: std::env::consts::ARCH.to_string(),
                        variant: None,
                    },
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed stale Layer-4 ancestor artifact");

        write_file(&root.join("README.md"), "child\n");
        run_git_for_test(root, &["add", "README.md"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "child"]);
        let child_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        append_m66_log(&log_path, format!("child_commit={child_commit}"));

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("qemu".to_string()),
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());
        mock.mark_image_missing("stale-layer4-ancestor-image");

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("stale Layer-4 ancestor should be ignored");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["resolved_ref"], child_commit);
        assert_eq!(
            parsed["parent_layer"]["kind"],
            "layer3-project-image",
            "missing Layer-4 ancestors must not be used as build parents; record={:?}; {}",
            stale_record.id,
            m66_log_context(&log_path)
        );
        assert_ne!(
            parsed["parent_layer"]["image"],
            "stale-layer4-ancestor-image",
            "stale provider image must not become the derived recipe base; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(parsed["layer3"]["status"], "built");
        assert_eq!(parsed["build"]["status"], "built");

        let calls = mock.calls();
        assert!(
            calls.iter().any(|call| call == "image_digest:stale-layer4-ancestor-image"),
            "stale ancestor availability must be probed; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls.iter().filter(|call| call.as_str() == "create_vm").count(),
            2,
            "fallback should build Layer-3 and Layer-4 instead of deriving from the stale ancestor; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_prefers_canonical_repo_artifact_over_legacy_dot_alias() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let parent_commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/vm-recipe-linux.toml",
            LINUX_VM_RECIPE,
        );
        let canonical_repo = root.canonicalize().unwrap().display().to_string();
        let log_path = write_m66_log(
            "run_vm_starting_point_prefers_canonical_repo_artifact_over_legacy_dot_alias",
            format!(
                "root={}\nah_home={}\nparent_commit={parent_commit}\ncanonical_repo={canonical_repo}\n",
                root.display(),
                ah_home.path().display()
            ),
        );

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let environment = StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "mock".to_string(),
        };
        let architecture = StartingPointArchitecture {
            os: "linux".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            variant: None,
        };
        store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: ".".to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "legacy-dot-parent".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: "sp-artifact-sha256-layer3-legacy".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "legacy-dot-layer4-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: environment.clone(),
                    architecture: architecture.clone(),
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now() - chrono::Duration::minutes(5),
                },
            )
            .await
            .expect("seed legacy dot Layer-4 artifact");
        let canonical_record = store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: canonical_repo,
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "canonical-parent".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: "sp-artifact-sha256-layer3-canonical".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "canonical-layer4-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: environment,
                    architecture,
                    size_bytes: 16384,
                    actual_size_bytes: Some(8192),
                    logical_size_bytes: Some(16384),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed canonical Layer-4 artifact");

        write_file(&root.join("README.md"), "child\n");
        run_git_for_test(root, &["add", "README.md"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "child"]);
        let child_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        append_m66_log(&log_path, format!("child_commit={child_commit}"));

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("qemu".to_string()),
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("child Layer-4 starting point should reuse canonical parent");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(
            parsed["parent_layer"]["image"],
            "canonical-layer4-image",
            "canonical repo artifact must be selected over legacy dot alias; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            parsed["parent_layer"]["artifact_identity"],
            canonical_record.artifact_identity.as_deref().unwrap(),
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(parsed["resolved_ref"], child_commit);

        let calls = mock.calls();
        assert!(
            calls.iter().any(|call| call == "image_digest:canonical-layer4-image"),
            "derived build must start from canonical parent image; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
        assert!(
            !calls.iter().any(|call| call == "image_digest:legacy-dot-layer4-image"),
            "legacy dot alias must not win over the canonical artifact; calls={calls:?}; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn e2e_image_backed_starting_points_devcontainer() {
        use ah_domain_types::starting_point::{
            ProviderNativeArtifactRef, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let unique_recipe_name = format!(
            "demo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time before epoch")
                .as_nanos()
        );
        let recipe = LINUX_DEVCONTAINER_RECIPE.replacen(
            "name = \"demo\"",
            &format!("name = \"{unique_recipe_name}\""),
            1,
        );
        let commit = prepare_image_backed_starting_point_project(
            root,
            ".ah/devcontainer-recipe.toml",
            &recipe,
        );
        let log_path = write_m66_log(
            "e2e_image_backed_starting_points_devcontainer",
            format!(
                "root={}\nah_home={}\ncommit={commit}\nrecipe_name={unique_recipe_name}\n",
                root.display(),
                ah_home.path().display()
            ),
        );
        // OCI image labels are a deliberate cross-process cache. Give this
        // first-build assertion a unique cache identity and remove every tag
        // produced by the test so repeated suite runs remain independent.
        let _image_guard = DockerTestImageGuard {
            runtime_bin: ah_vm::backends::docker::DockerOrchestrator::detect()
                .map(|orchestrator| orchestrator.runtime_bin().to_string())
                .unwrap_or_else(|| "docker".to_string()),
            repository_marker: unique_recipe_name,
            log_path: log_path.clone(),
        };

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("devcontainer-recipe.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: Some("docker".to_string()),
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let first = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("first devcontainer Layer-4 starting point");
        let first: serde_json::Value = serde_json::from_str(&first).expect("valid first JSON");
        assert_eq!(first["mode"], "clean", "log={}", log_path.display());
        assert_eq!(
            first["layer3"]["status"],
            "built",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            first["build"]["status"],
            "built",
            "log={}",
            log_path.display()
        );
        assert_eq!(first["parent_layer"]["kind"], "layer3-project-image");
        assert_eq!(first["resolved_ref"], commit);
        let first_artifact_identity = first["artifact"]["artifact_identity"]
            .as_str()
            .expect("first artifact identity")
            .to_string();
        let first_artifact_id =
            first["artifact"]["id"].as_str().expect("first artifact id").to_string();
        let first_materialization_key = first["materialization_key"]
            .as_str()
            .expect("first materialization key")
            .to_string();

        let repeated = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("repeat devcontainer Layer-4 starting point");
        let repeated: serde_json::Value =
            serde_json::from_str(&repeated).expect("valid repeated JSON");
        assert_eq!(repeated["build"]["status"], "cache-hit");
        assert_eq!(repeated["build"]["cache_hit"], true);
        assert_eq!(repeated["layer3"]["status"], "skipped");
        assert_eq!(
            repeated["artifact"]["artifact_identity"],
            first_artifact_identity
        );
        assert_eq!(
            repeated["artifact"]["id"],
            first_artifact_id,
            "repeat devcontainer launch must reuse the exact Layer-4 artifact record; log={}",
            log_path.display()
        );
        assert_eq!(
            repeated["materialization_key"],
            first_materialization_key,
            "exact devcontainer cache hit must report the original materialization key; log={}",
            log_path.display()
        );
        assert!(
            repeated["build"]["stages"].as_array().expect("cache-hit stages").is_empty(),
            "exact devcontainer cache hit must not execute Docker build stages; log={}",
            log_path.display()
        );
        assert_eq!(
            repeated["parent_layer"]["reason"],
            "Layer-4 artifact already matches requested commit and materialization key",
            "repeat devcontainer launch must use the exact Layer-4 no-work path; log={}",
            log_path.display()
        );

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let records = store
            .find_by_commit(
                &root.display().to_string(),
                &commit,
                &ah_local_db::StartingPointFilter {
                    kind: Some("clean-build".to_string()),
                    limit: Some(20),
                },
            )
            .await
            .expect("find devcontainer image-backed artifacts");
        let layer4 = records
            .iter()
            .find(|record| starting_point_record_layer(record) == Some(4))
            .expect("Layer-4 devcontainer record should be persisted");
        assert_eq!(
            layer4.artifact_kind.as_deref(),
            Some(StartingPointArtifactKind::OciImage.as_str()),
            "devcontainer recipe must persist an OCI image artifact; log={}",
            log_path.display()
        );
        let environment: StartingPointExecutionEnvironment = serde_json::from_str(
            layer4
                .execution_environment_json
                .as_deref()
                .expect("execution environment JSON"),
        )
        .expect("parse execution environment");
        assert_eq!(
            environment.kind,
            StartingPointExecutionEnvironmentKind::Devcontainer,
            "devcontainer recipe must be visible as a devcontainer artifact; log={}",
            log_path.display()
        );
        assert_eq!(environment.name, "mock");
        let provider_ref: ProviderNativeArtifactRef = serde_json::from_str(
            layer4.provider_artifact_ref_json.as_deref().expect("provider ref JSON"),
        )
        .expect("parse provider ref");
        assert_eq!(provider_ref.provider, "oci");
        assert_eq!(
            provider_ref.metadata.get("layer").map(String::as_str),
            Some("4")
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_layer4_builder_uses_existing_ancestor_for_incremental_build() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let log_path =
            root.join("test_layer4_builder_uses_existing_ancestor_for_incremental_build.log");

        write_file(
            &root.join(".ah").join("vm-recipe-linux.toml"),
            LINUX_VM_RECIPE,
        );
        write_file(&root.join("bootstrap.sh"), "#!/bin/sh\necho bootstrap\n");
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/bin/sh\necho starting-point\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/bin/sh\n",
        );
        write_file(&root.join("README.md"), "parent\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "parent"]);
        let parent_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let parent_record = store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: root.display().to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "parent-layer4-materialization".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "ah-parent-layer4-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::LocalVm,
                        name: "mock".to_string(),
                    },
                    architecture: StartingPointArchitecture {
                        os: "linux".to_string(),
                        arch: std::env::consts::ARCH.to_string(),
                        variant: None,
                    },
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed parent Layer-4 artifact");

        write_file(&root.join("README.md"), "child\n");
        run_git_for_test(root, &["add", "README.md"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "child"]);
        let child_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        std::fs::write(
            &log_path,
            format!(
                "parent_commit={parent_commit}\nchild_commit={child_commit}\nparent_artifact={:?}\n",
                parent_record.artifact_identity
            ),
        )
        .unwrap();

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: None,
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("incremental Layer-4 starting point");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["parent_layer"]["kind"], "layer4-ancestor");
        assert_eq!(parsed["parent_layer"]["image"], "ah-parent-layer4-image");
        assert_eq!(
            parsed["parent_layer"]["artifact_identity"],
            parent_record.artifact_identity.as_deref().unwrap()
        );
        assert_eq!(parsed["layer3"]["status"], "skipped");
        assert_eq!(parsed["resolved_ref"], child_commit);
        assert_eq!(
            parsed["artifact"]["parent_artifact_identity"],
            parent_record.artifact_identity.as_deref().unwrap(),
            "new Layer-4 artifact must point at the selected parent; log={}",
            log_path.display()
        );

        let calls = mock.calls();
        let create_count = calls.iter().filter(|call| call.as_str() == "create_vm").count();
        assert_eq!(
            create_count,
            1,
            "incremental build should materialize only the child Layer-4 image; calls={calls:?}; log={}",
            log_path.display()
        );
        assert!(
            calls.iter().any(|call| call == "image_digest:ah-parent-layer4-image"),
            "derived build must start from the cached Layer-4 ancestor; calls={calls:?}; log={}",
            log_path.display()
        );
        assert!(
            !calls.iter().any(|call| call == "image_digest:ah-linux-nixos-base"),
            "Layer-3 base image should not be rebuilt when a Layer-4 ancestor is reusable; calls={calls:?}; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_layer4_builder_rebuild_forces_layer3_parent_selection() {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _cache_env = EnvVarGuard::set_path("XDG_CACHE_HOME", &root.join("cache"));
        let _layer3_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER3_ARTIFACT_RECORDING", "1");
        let _layer4_recording =
            EnvVarGuard::set_str("AH_TEST_ENABLE_LAYER4_ARTIFACT_RECORDING", "1");
        let _layer3_recording_enabled = EnvVarGuard::remove("AH_LAYER3_ARTIFACT_RECORDING");
        let _layer4_recording_enabled = EnvVarGuard::remove("AH_LAYER4_ARTIFACT_RECORDING");
        let log_path = root.join("test_layer4_builder_rebuild_forces_layer3_parent_selection.log");

        write_file(
            &root.join(".ah").join("vm-recipe-linux.toml"),
            LINUX_VM_RECIPE,
        );
        write_file(&root.join("bootstrap.sh"), "#!/bin/sh\necho bootstrap\n");
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/bin/sh\necho starting-point\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/bin/sh\n",
        );
        write_file(&root.join("README.md"), "rebuild parent\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "rebuild-parent"]);
        let commit = run_git_for_test(root, &["rev-parse", "HEAD"]);

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let ignored_layer4 = store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: root.display().to_string(),
                    resolved_source_commit: commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "ignored-layer4-materialization".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "ah-ignored-layer4-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: StartingPointExecutionEnvironment {
                        kind: StartingPointExecutionEnvironmentKind::LocalVm,
                        name: "mock".to_string(),
                    },
                    architecture: StartingPointArchitecture {
                        os: "linux".to_string(),
                        arch: std::env::consts::ARCH.to_string(),
                        variant: None,
                    },
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed ignored Layer-4 artifact");
        std::fs::write(
            &log_path,
            format!(
                "commit={commit}\nignored_layer4_artifact={:?}\n",
                ignored_layer4.artifact_identity
            ),
        )
        .unwrap();

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe-linux.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: None,
            rebuild: true,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let out = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("rebuild Layer-4 starting point");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(parsed["parent_layer"]["kind"], "layer3-project-image");
        assert_eq!(
            parsed["parent_layer"]["reason"],
            "forced Layer-3 parent by --rebuild"
        );
        let selected_parent = parsed["parent_layer"]["artifact_identity"]
            .as_str()
            .expect("selected parent artifact identity");
        assert_ne!(
            selected_parent,
            ignored_layer4.artifact_identity.as_deref().unwrap(),
            "--rebuild must ignore reusable Layer-4 ancestors; log={}",
            log_path.display()
        );
        assert_eq!(parsed["layer3"]["status"], "built");
        assert_eq!(parsed["resolved_ref"], commit);
        assert_eq!(
            parsed["artifact"]["parent_artifact_identity"],
            selected_parent,
            "new Layer-4 artifact must point at the forced Layer-3 parent; log={}",
            log_path.display()
        );

        let calls = mock.calls();
        let create_count = calls.iter().filter(|call| call.as_str() == "create_vm").count();
        assert_eq!(
            create_count,
            2,
            "--rebuild should build both Layer-3 and Layer-4 images; calls={calls:?}; log={}",
            log_path.display()
        );
        assert!(
            calls.iter().any(|call| call == "image_digest:ah-linux-nixos-base"),
            "--rebuild should derive Layer-3 from the recipe base image; calls={calls:?}; log={}",
            log_path.display()
        );
        assert!(
            !calls.iter().any(|call| call == "image_digest:ah-ignored-layer4-image"),
            "--rebuild must not derive from the cached Layer-4 image; calls={calls:?}; log={}",
            log_path.display()
        );
    }

    #[test]
    fn run_vm_starting_point_clean_macos_vm_recipe_still_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);

        let args = VmStartingPointArgs {
            from_recipe: Some(root.join(".ah").join("vm-recipe.toml")),
            clean: true,
            dirty: false,
            r#ref: None,
            backend: None,
            rebuild: false,
            dry_run: false,
        };
        let mock = Arc::new(MockOrchestrator::new());

        let err = run_vm_starting_point(mock, &args, Some(root), false)
            .expect_err("macOS VM starting points still need a substrate-specific stage");
        let msg = err.to_string();
        assert!(
            msg.contains("supported for Linux VM recipes only"),
            "got: {msg}"
        );
    }

    #[test]
    fn auto_backend_dispatches_by_family() {
        assert_eq!(auto_backend("macos-tahoe"), "tart");
        // Linux backend depends on host
        let linux_backend = auto_backend("linux-ubuntu-24.04");
        assert!(linux_backend == "lima" || linux_backend == "qemu");
    }

    #[test]
    fn self_digest_returns_hex_or_unknown() {
        let digest = self_digest().unwrap();
        assert!(
            digest == "unknown"
                || (digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit())),
            "got: {digest}"
        );
    }

    #[test]
    #[serial_test::serial(vm_recipe_cache_env)]
    fn vm_recipe_work_dir_uses_xdg_cache_home() {
        let tmp = tempfile::tempdir().unwrap();
        let xdg = tmp.path().join("xdg-cache");
        let _xdg = EnvVarGuard::set_path("XDG_CACHE_HOME", &xdg);

        assert_eq!(
            vm_recipe_work_dir("starting-point"),
            xdg.join("agent-harbor").join("vm-work").join("starting-point"),
            "VM recipe scratch should use the user cache root instead of /tmp"
        );
    }

    #[test]
    #[serial_test::serial(vm_recipe_cache_env)]
    fn vm_recipe_work_dir_falls_back_to_home_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let _xdg = EnvVarGuard::remove("XDG_CACHE_HOME");
        let _home = EnvVarGuard::set_path("HOME", &home);

        assert_eq!(
            vm_recipe_work_dir("build"),
            home.join(".cache").join("agent-harbor").join("vm-work").join("build"),
            "VM recipe scratch should fall back to the user's home cache"
        );
    }

    // -----------------------------------------------------------------
    // SC22 C1a: ah vm promote
    // -----------------------------------------------------------------

    /// `ah vm promote <image> --to <tag>` calls the orchestrator's
    /// `tag_image` and surfaces a success line referencing both names.
    #[test]
    fn run_vm_promote_calls_tag_image_on_matching_orchestrator() {
        use ah_vm::mock::MockVmOrchestrator;
        let mock = MockVmOrchestrator::new().with_image("ah-demo:build-1");
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmPromoteArgs {
            image: "ah-demo:build-1".to_string(),
            to: "ah-demo:latest".to_string(),
        };
        let out = run_vm_promote(&orchs, &args).expect("promote");
        assert!(out.contains("Promoted"), "got: {out}");
        assert!(out.contains("ah-demo:build-1"));
        assert!(out.contains("ah-demo:latest"));
        // The mock should now expose both names.
        assert!(mock.list_images().unwrap().contains(&"ah-demo:latest".to_string()));
    }

    /// `ah vm promote` against a missing image bails with NotFound.
    #[test]
    fn run_vm_promote_errors_on_missing_image() {
        use ah_vm::mock::MockVmOrchestrator;
        let mock = MockVmOrchestrator::new();
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmPromoteArgs {
            image: "nope".to_string(),
            to: "anything".to_string(),
        };
        let err = run_vm_promote(&orchs, &args).expect_err("should fail");
        assert!(err.to_string().contains("not found"), "got: {err}");
    }

    // -----------------------------------------------------------------
    // SC22 C1b: ephemeral name shape
    // -----------------------------------------------------------------

    #[test]
    fn ephemeral_shell_name_normalises_image_ref() {
        let name = ephemeral_shell_name("ghcr.io/example/ah:tagged@sha256:abc");
        assert!(name.starts_with("ah-shell-"), "got: {name}");
        // No URL-unsafe chars in the resulting VM name.
        assert!(
            !name.contains(':') && !name.contains('/') && !name.contains('@'),
            "got: {name}"
        );
    }

    #[test]
    fn vm_shell_create_options_provision_requested_user() {
        let opts = vm_shell_create_options(
            "ah-linux-nixos-project-startingpoint",
            "ah-shell-project",
            Some("agent"),
        );

        assert_eq!(opts.name, Some("ah-shell-project"));
        assert_eq!(opts.image, "ah-linux-nixos-project-startingpoint");
        assert_eq!(
            opts.ssh_user,
            Some("agent"),
            "ah vm shell --user must authorize the generated key for the same user it attaches as"
        );
    }

    #[test]
    fn vm_shell_ssh_args_use_ephemeral_identity() {
        let endpoint = ah_vm::SshEndpoint {
            host: "127.0.0.1".to_string(),
            port: 44065,
            user: "agent".to_string(),
            identity_file: Some(PathBuf::from("/tmp/ah-ephemeral-key")),
        };

        let args = vm_shell_ssh_args(&endpoint, Some("reviewer"));
        let rendered: Vec<String> =
            args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();

        assert_eq!(
            rendered.last().map(String::as_str),
            Some("reviewer@127.0.0.1"),
            "ssh destination must stay after all options: {rendered:?}"
        );
        assert!(
            rendered.windows(2).any(|pair| pair[0] == "-p" && pair[1] == "44065"),
            "port option missing from ssh args: {rendered:?}"
        );
        assert!(
            rendered.windows(2).any(|pair| pair[0] == "-o" && pair[1] == "BatchMode=yes"),
            "BatchMode option missing from ssh args: {rendered:?}"
        );
        assert!(
            rendered
                .windows(2)
                .any(|pair| pair[0] == "-o" && pair[1] == "IdentitiesOnly=yes"),
            "IdentitiesOnly option missing from ssh args: {rendered:?}"
        );
        assert!(
            rendered
                .windows(2)
                .any(|pair| pair[0] == "-i" && pair[1] == "/tmp/ah-ephemeral-key"),
            "identity file option missing from ssh args: {rendered:?}"
        );
    }

    #[test]
    fn run_vm_shell_uses_container_exec_for_docker_backend() {
        use ah_vm::{
            ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo,
            VmOrchestrator, VmState,
        };

        struct EnvGuard {
            key: &'static str,
            previous: Option<std::ffi::OsString>,
        }

        impl EnvGuard {
            fn set(key: &'static str, value: &Path) -> Self {
                let previous = std::env::var_os(key);
                std::env::set_var(key, value);
                Self { key, previous }
            }
        }

        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.previous.as_ref() {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }

        struct DockerShellOrchestrator;

        impl VmOrchestrator for DockerShellOrchestrator {
            fn id(&self) -> &'static str {
                "docker"
            }

            fn name(&self) -> &'static str {
                "Docker"
            }

            fn supported_platforms(&self) -> &'static [&'static str] {
                &["linux"]
            }

            fn is_available(&self) -> bool {
                true
            }

            fn list_images(&self) -> Result<Vec<String>, VmError> {
                Ok(vec!["image:latest".to_string()])
            }

            fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
                panic!("docker vm shell must not call create_vm for {}", opts.image);
            }

            fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
                panic!("docker vm shell must not call start_vm for {vm}");
            }

            fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
                panic!("docker vm shell must not call stop_vm for {vm}:{force}");
            }

            fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
                panic!("docker vm shell must not call delete_vm for {vm}:{force}");
            }

            fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
                Ok(VmInfo {
                    id: vm.clone(),
                    name: vm.clone(),
                    state: VmState::Running,
                    arch: None,
                    os: Some("linux".to_string()),
                    ssh_endpoint: None,
                })
            }

            fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
                Ok(Vec::new())
            }

            fn exec(
                &self,
                _vm: &VmId,
                _cmd: &[&str],
                _opts: &ExecOptions,
            ) -> Result<ExecResult, VmError> {
                unreachable!("ah vm shell should attach an interactive container exec")
            }

            fn copy_to_vm(
                &self,
                _vm: &VmId,
                _host_path: &Path,
                _guest_path: &str,
            ) -> Result<(), VmError> {
                Ok(())
            }

            fn copy_from_vm(
                &self,
                _vm: &VmId,
                _guest_path: &str,
                _host_path: &Path,
            ) -> Result<(), VmError> {
                Ok(())
            }

            fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
                panic!("Docker-backed vm shell must not request ssh_endpoint");
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join(format!(
            "ah-test-vm-shell-docker-{}.log",
            std::process::id()
        ));
        let runtime_path = tmp.path().join("fake-container-runtime.sh");
        write_file(
            &runtime_path,
            &format!(
                "#!/bin/sh\nprintf 'CALL:' >> '{}'\nprintf '%s ' \"$@\" >> '{}'\nprintf '\\n' >> '{}'\ncase \"$1\" in\n  create) echo fake-container ;;\n  start|exec|rm) exit 0 ;;\n  *) exit 64 ;;\nesac\n",
                log_path.display(),
                log_path.display(),
                log_path.display()
            ),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&runtime_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&runtime_path, perms).unwrap();
        }
        let _guard = EnvGuard::set("AH_VM_CONTAINER_RUNTIME", &runtime_path);

        let orch = Arc::new(DockerShellOrchestrator);
        let args = VmShellArgs {
            image: "image:latest".to_string(),
            user: Some("agent".to_string()),
            tag: None,
        };
        let out = run_vm_shell(orch.clone(), &args).expect("docker shell path should run");
        let runtime_log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);

        assert!(
            out.contains("container shell exit 0"),
            "unexpected output: {out}; log={} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            runtime_log.contains("CALL:create --name ah-shell-image-latest-")
                && runtime_log.contains("--entrypoint /bin/sh image:latest -lc")
                && runtime_log.contains("CALL:start fake-container")
                && runtime_log.contains("CALL:exec -i --user agent fake-container /bin/sh -lc")
                && runtime_log.contains("CALL:rm -f fake-container"),
            "runtime args did not use docker exec shape; log={} ({} bytes):\n{}",
            log_path.display(),
            log_size,
            runtime_log
        );
    }

    // -----------------------------------------------------------------
    // SC22 C1c: ah vm import rejects missing artifacts up front
    // -----------------------------------------------------------------

    #[test]
    fn run_vm_import_rejects_missing_artifact() {
        use ah_vm::mock::MockVmOrchestrator;
        let mock = Arc::new(MockVmOrchestrator::new());
        let args = VmImportArgs {
            path: PathBuf::from("/nonexistent/does-not-exist.tart"),
            as_name: "ignored".to_string(),
            backend: None,
        };
        let err = run_vm_import(mock, &args).expect_err("should bail");
        assert!(err.to_string().contains("does not exist"), "got: {err}");
    }

    #[test]
    fn run_vm_import_uses_backend_import_hook() {
        use ah_vm::mock::MockVmOrchestrator;
        let temp = tempfile::tempdir().expect("temp import artifact");
        let artifact = temp.path().join("base.qcow2");
        std::fs::write(&artifact, b"fake qcow2").expect("write import artifact");
        let mock = Arc::new(MockVmOrchestrator::new());
        let args = VmImportArgs {
            path: artifact.clone(),
            as_name: "ah-linux-nixos-base".to_string(),
            backend: None,
        };

        let out = run_vm_import(mock.clone(), &args).expect("import via mock backend");

        assert!(
            out.contains("Imported") && out.contains("ah-linux-nixos-base"),
            "unexpected output: {out}"
        );
        assert!(
            mock.list_images().unwrap().contains(&"ah-linux-nixos-base".to_string()),
            "backend import hook should register the requested alias"
        );
        let calls = mock.calls_for("import_image");
        assert_eq!(calls.len(), 1, "import hook should be called once");
        assert!(
            calls[0].args.iter().any(|arg| arg == "alias=ah-linux-nixos-base")
                && calls[0].args.iter().any(|arg| arg == &format!("source={}", artifact.display())),
            "unexpected import hook args: {:?}",
            calls[0].args
        );
    }

    // -----------------------------------------------------------------
    // SC22 C1d: ah vm gc --older-than
    // -----------------------------------------------------------------

    #[test]
    fn parse_human_duration_supports_common_units() {
        use chrono::Duration;
        assert_eq!(parse_human_duration("30s").unwrap(), Duration::seconds(30));
        assert_eq!(parse_human_duration("5m").unwrap(), Duration::minutes(5));
        assert_eq!(parse_human_duration("3h").unwrap(), Duration::hours(3));
        assert_eq!(parse_human_duration("7d").unwrap(), Duration::days(7));
        assert_eq!(parse_human_duration("2w").unwrap(), Duration::weeks(2));
        assert!(parse_human_duration("7x").is_err(), "bad unit must error");
        assert!(
            parse_human_duration("d").is_err(),
            "missing number must error"
        );
    }

    /// `--older-than` with a backend that exposes timestamps prunes
    /// only images older than the cutoff. Mock images use
    /// `with_image_at` so the test is deterministic.
    #[test]
    fn run_vm_gc_older_than_filters_by_age() {
        use ah_vm::mock::MockVmOrchestrator;
        let old_ts = chrono::Utc::now() - chrono::Duration::days(10);
        let new_ts = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at("ah-old", old_ts)
            .with_image_at("ah-new", new_ts);
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmGcArgs {
            keep: None,
            older_than: Some("7d".to_string()),
            dry_run: true,
            prune_stopped_executors: false,
        };
        let out = run_vm_gc(&orchs, &args).expect("gc");
        assert!(
            out.contains("ah-old"),
            "the >7d image should be queued for deletion: {out}"
        );
        assert!(
            !out.contains("ah-new"),
            "the <7d image must be preserved: {out}"
        );
    }

    #[test]
    fn run_vm_gc_dry_run_json_is_structured() {
        use ah_vm::mock::MockVmOrchestrator;
        let old_ts = chrono::Utc::now() - chrono::Duration::days(10);
        let new_ts = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at("ah-old", old_ts)
            .with_image_at("ah-new", new_ts);
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmGcArgs {
            keep: None,
            older_than: Some("7d".to_string()),
            dry_run: true,
            prune_stopped_executors: false,
        };

        let out = run_vm_gc_with_format(&orchs, &args, true).expect("gc json");
        let parsed: serde_json::Value =
            serde_json::from_str(&out).expect("gc dry-run output must be JSON");

        assert_eq!(parsed["command"], "ah vm gc");
        assert_eq!(parsed["dry_run"], true);
        assert_eq!(parsed["older_than"], "7d");
        assert_eq!(parsed["prune_stopped_executors"], false);
        assert_eq!(parsed["candidate_count"], 1);
        assert_eq!(parsed["stopped_executor_candidate_count"], 0);
        assert_eq!(parsed["pruned_stopped_executor_count"], 0);
        assert_eq!(parsed["stopped_executor_failure_count"], 0);
        assert_eq!(parsed["deleted_count"], 0);
        assert_eq!(parsed["failure_count"], 0);
        assert_eq!(parsed["candidates"][0]["image"], "ah-old");
        assert_eq!(parsed["candidates"][0]["label"], "ah-old");
        assert_eq!(parsed["candidates"][0]["orchestrator"], "mock");
        assert_eq!(
            mock.calls_for("delete_image").len(),
            0,
            "dry-run JSON must not delete images"
        );
    }

    #[test]
    fn run_vm_gc_reconciles_backend_owned_image_store_residue() {
        use ah_vm::mock::MockVmOrchestrator;

        let residue =
            PathBuf::from("/managed/images/.ah-startingpoint.qcow2.tmp-finalize-123-456-0");
        let inaccessible =
            PathBuf::from("/managed/images/.ah-inaccessible.qcow2.tmp-import-123-457-1");
        let mock = MockVmOrchestrator::new()
            .with_image_store_residue(residue.clone())
            .with_image_store_reconcile_failure(
                inaccessible.clone(),
                "destination lock is inaccessible",
            );
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let mut args = VmGcArgs {
            keep: None,
            older_than: None,
            dry_run: true,
            prune_stopped_executors: false,
        };

        let dry_output = run_vm_gc_with_format_and_stale_after(&orchs, &args, true, Duration::ZERO)
            .expect("dry-run image-store reconciliation");
        args.dry_run = false;
        let apply_output =
            run_vm_gc_with_format_and_stale_after(&orchs, &args, true, Duration::ZERO)
                .expect("apply image-store reconciliation");
        args.dry_run = true;
        let after_output =
            run_vm_gc_with_format_and_stale_after(&orchs, &args, true, Duration::ZERO)
                .expect("post-cleanup image-store reconciliation");
        let log_path = write_m66_log(
            "run_vm_gc_reconciles_backend_owned_image_store_residue",
            format!(
                "dry_run={dry_output}\napply={apply_output}\nafter={after_output}\ncalls={:#?}\n",
                mock.calls_for("reconcile_image_store")
            ),
        );
        let dry: serde_json::Value = serde_json::from_str(&dry_output).unwrap_or_else(|error| {
            panic!("parse dry-run JSON: {error}; log={}", log_path.display())
        });
        let apply: serde_json::Value =
            serde_json::from_str(&apply_output).unwrap_or_else(|error| {
                panic!("parse apply JSON: {error}; log={}", log_path.display())
            });
        let after: serde_json::Value =
            serde_json::from_str(&after_output).unwrap_or_else(|error| {
                panic!(
                    "parse post-cleanup JSON: {error}; log={}",
                    log_path.display()
                )
            });

        assert_eq!(dry["candidate_count"], 1, "log={}", log_path.display());
        assert_eq!(
            dry["image_candidate_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            dry["image_store_residue_candidate_count"],
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            dry["candidates"][0]["kind"],
            "interrupted-image-operation",
            "log={}",
            log_path.display()
        );
        assert_eq!(
            dry["candidates"][0]["path"],
            residue.to_string_lossy().as_ref(),
            "log={}",
            log_path.display()
        );
        assert_eq!(dry["deleted_count"], 0, "log={}", log_path.display());
        assert_eq!(dry["failure_count"], 1, "log={}", log_path.display());
        assert_eq!(
            dry["failures"][0]["path"],
            inaccessible.to_string_lossy().as_ref(),
            "per-artifact failures must retain their path; log={}",
            log_path.display()
        );

        assert_eq!(apply["candidate_count"], 1, "log={}", log_path.display());
        assert_eq!(apply["deleted_count"], 1, "log={}", log_path.display());
        assert_eq!(
            apply["image_store_residue_removed_count"],
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            apply["deleted"][0]["path"],
            residue.to_string_lossy().as_ref(),
            "log={}",
            log_path.display()
        );
        assert_eq!(after["candidate_count"], 0, "log={}", log_path.display());
        assert_eq!(
            mock.calls_for("reconcile_image_store").len(),
            3,
            "every GC invocation must reconcile backend residue; log={}",
            log_path.display()
        );
    }

    #[test]
    fn run_vm_gc_rejects_invalid_age_before_reconciling_image_store() {
        use ah_vm::mock::MockVmOrchestrator;

        let residue =
            PathBuf::from("/managed/images/.ah-startingpoint.qcow2.tmp-finalize-123-456-0");
        let mock = MockVmOrchestrator::new().with_image_store_residue(residue.clone());
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let invalid_args = VmGcArgs {
            keep: None,
            older_than: Some("not-a-duration".to_owned()),
            dry_run: false,
            prune_stopped_executors: false,
        };

        let error =
            run_vm_gc_with_format_and_stale_after(&orchs, &invalid_args, true, Duration::ZERO)
                .expect_err("invalid age must reject the GC request");
        let valid_dry_run = run_vm_gc_with_format_and_stale_after(
            &orchs,
            &VmGcArgs {
                keep: None,
                older_than: None,
                dry_run: true,
                prune_stopped_executors: false,
            },
            true,
            Duration::ZERO,
        )
        .expect("dry-run after rejected request");
        let error_chain = format!("{error:#}");
        let log_path = write_m66_log(
            "run_vm_gc_rejects_invalid_age_before_reconciling_image_store",
            format!(
                "error={error_chain}\nvalid_dry_run={valid_dry_run}\ncalls={:#?}\n",
                mock.calls_for("reconcile_image_store")
            ),
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&valid_dry_run).unwrap_or_else(|parse_error| {
                panic!(
                    "parse valid dry-run JSON: {parse_error}; log={}",
                    log_path.display()
                )
            });

        assert!(
            error_chain.contains("--older-than 'not-a-duration'")
                && error_chain.contains("cannot parse integer"),
            "unexpected validation error; log={}",
            log_path.display()
        );
        assert_eq!(
            mock.calls_for("reconcile_image_store").len(),
            1,
            "only the valid follow-up may reconcile; log={}",
            log_path.display()
        );
        assert_eq!(parsed["candidate_count"], 1, "log={}", log_path.display());
        assert_eq!(
            parsed["candidates"][0]["path"],
            residue.to_string_lossy().as_ref(),
            "the rejected apply must leave residue intact; log={}",
            log_path.display()
        );
    }

    #[test]
    fn run_vm_gc_deletes_images_not_vms() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;
        let old_ts = chrono::Utc::now() - chrono::Duration::days(3);
        let mid_ts = chrono::Utc::now() - chrono::Duration::days(2);
        let new_ts = chrono::Utc::now() - chrono::Duration::days(1);
        let mock = MockVmOrchestrator::new()
            .with_image_at("ah-old", old_ts)
            .with_image_at("ah-mid", mid_ts)
            .with_image_at("ah-new", new_ts)
            .with_image_at("ah-linux-nixos-base", old_ts)
            .with_image_at("other-tool-image", old_ts);
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmGcArgs {
            keep: Some(1),
            older_than: None,
            dry_run: false,
            prune_stopped_executors: false,
        };

        let out = run_vm_gc(&orchs, &args).expect("gc");

        assert!(
            out.contains("Deleted ah-old") && out.contains("Deleted ah-mid"),
            "old AH images should be deleted: {out}"
        );
        assert!(
            !out.contains("ah-new")
                && !out.contains("ah-linux-nixos-base")
                && !out.contains("other-tool-image"),
            "newest AH image, AH base images, and non-AH images must be preserved: {out}"
        );
        let images = mock.list_images().expect("list images after gc");
        assert_eq!(
            images,
            vec![
                "ah-new".to_string(),
                "ah-linux-nixos-base".to_string(),
                "other-tool-image".to_string()
            ],
            "GC must remove images from the image store only"
        );
        assert_eq!(
            mock.calls_for("delete_image").len(),
            2,
            "GC must call the image deletion primitive"
        );
        assert!(
            mock.calls_for("delete_vm").is_empty(),
            "GC must not delete VMs when applying image retention"
        );
    }

    #[test]
    fn starting_point_image_prefix_handles_vm_filenames_and_oci_tags() {
        assert_eq!(
            starting_point_image_prefix(
                "ah-linux-nixos-24.11-agent-harbor-startingpoint-abc123-deadbeef",
                "startingpoint-abc123-deadbeef"
            )
            .as_deref(),
            Some("ah-linux-nixos-24.11-agent-harbor-startingpoint-")
        );
        assert_eq!(
            starting_point_image_prefix(
                "ah-linux-nixos-agent-harbor:startingpoint-abc123-deadbeef",
                "startingpoint-abc123-deadbeef"
            )
            .as_deref(),
            Some("ah-linux-nixos-agent-harbor:startingpoint-")
        );
    }

    #[test]
    fn starting_point_retention_prunes_only_old_layer4_images_for_current_recipe() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let prefix = "/store/ah-linux-nixos-24.11-agent-harbor-startingpoint-";
        let old_ts = chrono::Utc::now() - chrono::Duration::days(5);
        let mid_ts = chrono::Utc::now() - chrono::Duration::days(4);
        let recent_ts = chrono::Utc::now() - chrono::Duration::days(1);
        let current_ts = chrono::Utc::now();
        let current_image = "ah-linux-nixos-24.11-agent-harbor-startingpoint-current";
        let mock = MockVmOrchestrator::new()
            .with_image_at("/store/ah-linux-nixos-24.11-agent-harbor.qcow2", old_ts)
            .with_image_at("/store/ah-linux-nixos-base.qcow2", old_ts)
            .with_image_at("/store/ah-other-project-startingpoint-old.qcow2", old_ts)
            .with_image_at(&format!("{prefix}old.qcow2"), old_ts)
            .with_image_at(&format!("{prefix}mid.qcow2"), mid_ts)
            .with_image_at(&format!("{prefix}recent.qcow2"), recent_ts)
            .with_image_at(&format!("/store/{current_image}.qcow2"), current_ts);
        let retention = Retention {
            keep_count: Some(2),
            keep_for: None,
        };

        let outcome = apply_starting_point_retention(
            &mock,
            current_image,
            "startingpoint-current",
            Some(&retention),
        )
        .expect("starting-point retention should run");

        assert_eq!(
            outcome.deleted,
            vec![
                "ah-linux-nixos-24.11-agent-harbor-startingpoint-old.qcow2".to_string(),
                "ah-linux-nixos-24.11-agent-harbor-startingpoint-mid.qcow2".to_string()
            ],
            "only old Layer-4 images for this recipe should be pruned"
        );
        assert!(
            outcome.failures.is_empty(),
            "unexpected failures: {:?}",
            outcome.failures
        );
        let images = mock.list_images().expect("list images after retention");
        assert!(
            images.contains(&"/store/ah-linux-nixos-24.11-agent-harbor.qcow2".to_string()),
            "Layer-3 project image must not be matched by Layer-4 retention"
        );
        assert!(
            images.contains(&"/store/ah-linux-nixos-base.qcow2".to_string()),
            "base image must not be matched by Layer-4 retention"
        );
        assert!(
            images.contains(&"/store/ah-other-project-startingpoint-old.qcow2".to_string()),
            "other recipes' starting-point images must not be pruned"
        );
        assert!(
            images.contains(&format!("/store/{current_image}.qcow2")),
            "the just-built starting-point image must always be preserved"
        );
        assert_eq!(
            mock.calls_for("delete_image").len(),
            2,
            "retention should delete exactly the two old matching images"
        );
    }

    #[test]
    fn run_vm_gc_prunes_only_stopped_devcontainer_executors_when_requested() {
        use ah_vm::mock::MockVmOrchestrator;
        use ah_vm::{VmCreateOptions, VmOrchestrator as _};

        let old_ts = chrono::Utc::now() - chrono::Duration::days(10);
        let mock = MockVmOrchestrator::new().with_image_at("ah-old", old_ts);
        let stale_executor = mock
            .create_vm(&VmCreateOptions {
                name: Some("ah-dc-old-executor"),
                image: "ah-old",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create stale devcontainer executor");
        let stale_flatten_helper = mock
            .create_vm(&VmCreateOptions {
                name: Some("ah-flatten-stale-helper"),
                image: "ah-old",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create stale image flatten helper");
        let running_executor = mock
            .create_vm(&VmCreateOptions {
                name: Some("ah-dc-running-executor"),
                image: "ah-old",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create running devcontainer executor");
        mock.start_vm(&running_executor).expect("start running executor");
        let running_flatten_helper = mock
            .create_vm(&VmCreateOptions {
                name: Some("ah-flatten-running-helper"),
                image: "ah-old",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create running image flatten helper");
        mock.start_vm(&running_flatten_helper)
            .expect("start running image flatten helper");
        let user_vm = mock
            .create_vm(&VmCreateOptions {
                name: Some("user-container"),
                image: "ah-old",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create non-AH container");
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmGcArgs {
            keep: None,
            older_than: Some("7d".to_string()),
            dry_run: false,
            prune_stopped_executors: true,
        };

        let out = run_vm_gc(&orchs, &args).expect("gc");

        assert!(
            out.contains("Deleted stopped executor ah-dc-old-executor"),
            "stopped AH devcontainer executor should be pruned first: {out}"
        );
        assert!(
            out.contains("Deleted stopped image-flatten helper ah-flatten-stale-helper"),
            "stale AH image flatten helper should be pruned: {out}"
        );
        assert!(
            !out.contains("ah-dc-running-executor")
                && !out.contains("ah-flatten-running-helper")
                && !out.contains("user-container"),
            "running AH helpers, running executors, and non-AH containers must not be pruned: {out}"
        );
        assert!(
            matches!(
                mock.get_vm(&stale_executor),
                Err(ah_vm::VmError::NotFound(_))
            ),
            "stopped AH devcontainer executor should be deleted"
        );
        assert!(
            matches!(
                mock.get_vm(&stale_flatten_helper),
                Err(ah_vm::VmError::NotFound(_))
            ),
            "stopped AH image flatten helper should be deleted"
        );
        assert!(
            mock.get_vm(&running_executor).is_ok(),
            "running AH devcontainer executor must be preserved"
        );
        assert!(
            mock.get_vm(&running_flatten_helper).is_ok(),
            "running AH image flatten helper must be preserved"
        );
        assert!(
            mock.get_vm(&user_vm).is_ok(),
            "non-AH container must be preserved"
        );
        let delete_calls = mock.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            2,
            "only stopped AH devcontainer resources are removed"
        );
        let mut actual_delete_calls: Vec<_> = delete_calls
            .iter()
            .map(|call| (call.args[0].clone(), call.args[1].clone()))
            .collect();
        actual_delete_calls.sort();
        let mut expected_delete_calls = vec![
            (stale_executor.clone(), "force=true".to_string()),
            (stale_flatten_helper.clone(), "force=true".to_string()),
        ];
        expected_delete_calls.sort();
        assert_eq!(
            actual_delete_calls, expected_delete_calls,
            "only stopped AH devcontainer executors/helpers should be force-deleted"
        );
    }
}
