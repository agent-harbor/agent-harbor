// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah vm` recipe-driven subcommands (SC4).
//!
//! Implements the CLI surface defined by
//! [`specs/Project-VM-Recipes.md §"CLI surface"`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Project-VM-Recipes.md):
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

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArchitecture, StartingPointArtifact,
    StartingPointArtifactIdentityInput, StartingPointArtifactKind,
    StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
    StartingPointSourceMaterialization,
};
use ah_local_db::{
    Database, MAX_PERSISTED_RECIPE_TOML_BYTES, PersistedStartingPointBacking,
    RecordLayer3ProjectImageArtifactParams, RecordLayer4BranchStartingPointArtifactParams,
    SessionStore, StartingPointRecord, StartingPointStore, TenantContext,
};
use ah_vm::{VmError, VmOrchestrator};
use ah_vm_recipe::{
    BaseKind, BuildOptions, BuildOutcome, BuildTarget, BuildVmCleanupWatchdogCommand, CacheInputs,
    CacheStageScope, ExprContext, HostFileCacheKeyMode, Recipe, RecipeDriver, Retention, Stage,
    StageEnv, StageGroup, StageHostFile, StageIdempotence, compute_coherent_cache_key_for_scope,
};
use anyhow::{Context as _, Result, bail};
use clap::Args;
use fs2::FileExt;

const AGENT_HARBOR_STARTING_POINT_STAGE_SCRIPT: &str =
    "scripts/dev-vm/stages/agent-harbor-starting-point.sh";
const AGENT_HARBOR_PROJECT_COMMON_SCRIPT: &str =
    "scripts/dev-vm/stages/agent-harbor-project-common.sh";
const STARTING_POINT_PROJECT_COMMON_DEST: &str =
    "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh";
const STARTING_POINT_BUNDLE_DIR: &str = "target/ah-vm-starting-point/git-bundles";
const STARTING_POINT_GENERATED_DIR: &str = "target/ah-vm-starting-point";
const STARTING_POINT_BUNDLE_MANIFEST_DEST: &str = "/tmp/ah-vm-build/git-bundles/manifest.tsv";
const STARTING_POINT_SUPERPROJECT_BUNDLE_DEST: &str =
    "/tmp/ah-vm-build/git-bundles/superproject.bundle";
const STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST: &str =
    "/tmp/ah-vm-build/git-bundles/checkout-materialized.marker";
const STARTING_POINT_CHECKOUT_MARKER_FILE: &str = "checkout-materialized.marker";
const STARTING_POINT_CHECKOUT_MARKER_PROJECT_PATH: &str = ".ah-layer3-checkout-materialized";
const STARTING_POINT_CHECKOUT_MARKER_VERSION: &str = "ah-layer3-checkout-materialized/v1";
const STARTING_POINT_DELTA_DIR: &str = "target/ah-vm-starting-point/workspace-deltas";
const STARTING_POINT_DELTA_DEST: &str = "/tmp/ah-vm-build/workspace-delta/dirty.json";
const STARTING_POINT_BUNDLE_LOCK_TIMEOUT: Duration = Duration::from_secs(120);
const STARTING_POINT_BUNDLE_LOCK_POLL: Duration = Duration::from_millis(100);
const VM_IMAGE_STORE_RESIDUE_STALE_AFTER: Duration = Duration::from_secs(60 * 60);
pub(crate) const STARTING_POINT_DB_URL_ENV: &str = "AH_STARTING_POINT_DB_URL";
const LOCAL_VM_TARGET_SSH_USER_METADATA_KEY: &str = "targetSshUser";
const RECIPE_TOML_METADATA_KEY: &str = "recipe_toml";
const MAX_INSPECT_SELECTOR_BYTES: usize = 16 * 1024;

trait VmGcArtifactRegistry {
    fn list_active(&self) -> Result<Vec<StartingPointRecord>>;
    fn is_in_use(&self, record_id: &str, artifact_identity: &str) -> Result<bool>;
    fn claim_if_not_in_use(
        &self,
        record_id: &str,
        artifact_identity: &str,
    ) -> Result<Option<String>>;
    fn restore_claim(&self, record_id: &str, claim_token: &str) -> Result<bool>;
    fn finalize_claim(&self, record_id: &str, claim_token: &str) -> Result<bool>;
}

#[derive(Clone)]
struct PersistentVmGcArtifactRegistry {
    database: Database,
    tenant: TenantContext,
    /// On a hub whose state is in PostgreSQL, the hub's daemon: the in-use
    /// check asks it, and a claim is checked, made and checked again
    /// (`crate::gc::claim_on_hub`).
    hub: Option<crate::gc::HubStartingPointUse>,
}

impl PersistentVmGcArtifactRegistry {
    #[cfg(not(test))]
    fn open() -> Result<Self> {
        let database =
            run_vm_gc_database_operation("ah-vm-gc-database-open", None, |database, _| async {
                Ok(database)
            })?;
        Ok(Self {
            database,
            tenant: TenantContext::default(),
            hub: ah_local_db::Database::default_daemon_path()
                .ok()
                .as_deref()
                .and_then(crate::gc::HubStartingPointUse::for_host),
        })
    }

    // Only used from the linux+macos-gated tests module below; gate to
    // match so Windows clippy does not flag it dead. Same reason as
    // `prepare_starting_point_git_bundles` above.
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn new(database: Database, tenant: TenantContext) -> Self {
        Self {
            database,
            tenant,
            hub: None,
        }
    }

    /// [`Self::new`] on a hub, asking `hub` (tests).
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    fn on_hub(
        database: Database,
        tenant: TenantContext,
        hub: crate::gc::HubStartingPointUse,
    ) -> Self {
        Self {
            database,
            tenant,
            hub: Some(hub),
        }
    }

    fn run<T, F, Fut>(&self, name: &str, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Database, TenantContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        run_vm_gc_database_operation(
            name,
            Some((self.database.clone(), self.tenant.clone())),
            operation,
        )
    }
}

fn run_vm_gc_database_operation<T, F, Fut>(
    name: &str,
    context: Option<(Database, TenantContext)>,
    operation: F,
) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(Database, TenantContext) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T>> + Send + 'static,
{
    let thread_name = name.to_string();
    let handle = std::thread::Builder::new()
        .name(thread_name.clone())
        .spawn(move || -> Result<T> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .with_context(|| format!("build {thread_name} runtime"))?;
            runtime.block_on(async move {
                let (database, tenant) = match context {
                    Some(context) => context,
                    None => {
                        let database = open_starting_point_database().await?;
                        (database, TenantContext::default())
                    }
                };
                operation(database, tenant).await
            })
        })
        .with_context(|| format!("spawn {name} thread"))?;
    handle.join().map_err(|_| anyhow::anyhow!("{name} thread panicked"))?
}

impl VmGcArtifactRegistry for PersistentVmGcArtifactRegistry {
    fn list_active(&self) -> Result<Vec<StartingPointRecord>> {
        self.run("ah-vm-gc-list-artifacts", |database, tenant| async move {
            StartingPointStore::new(database.pool(), &tenant)
                .list_all()
                .await
                .context("list active image-artifact records for VM GC")
        })
    }

    fn is_in_use(&self, record_id: &str, artifact_identity: &str) -> Result<bool> {
        let record_id = record_id.to_string();
        let artifact_identity = artifact_identity.to_string();
        if let Some(hub) = self.hub.clone() {
            return self.run("ah-vm-gc-check-artifact-use-on-hub", move |_, _| async move {
                Ok(hub.in_use(&record_id, Some(&artifact_identity)).await)
            });
        }
        self.run(
            "ah-vm-gc-check-artifact-use",
            move |database, tenant| async move {
                let sessions = SessionStore::new(database.pool(), &tenant);
                let by_record = sessions
                    .starting_point_in_use(&record_id)
                    .await
                    .with_context(|| format!("check active sessions for record {record_id}"))?;
                let by_artifact = sessions
                    .starting_point_artifact_in_use(&artifact_identity)
                    .await
                    .with_context(|| {
                        format!("check active sessions for artifact {artifact_identity}")
                    })?;
                Ok(by_record || by_artifact)
            },
        )
    }

    fn claim_if_not_in_use(
        &self,
        record_id: &str,
        artifact_identity: &str,
    ) -> Result<Option<String>> {
        let record_id = record_id.to_string();
        let artifact_identity = artifact_identity.to_string();
        if let Some(hub) = self.hub.clone() {
            return self.run(
                "ah-vm-gc-claim-artifact-on-hub",
                move |database, tenant| async move {
                    crate::gc::claim_on_hub(
                        &StartingPointStore::new(database.pool(), &tenant),
                        &record_id,
                        Some(&artifact_identity),
                        &hub,
                    )
                    .await
                    .with_context(|| format!("claim image-artifact record {record_id} for VM GC"))
                },
            );
        }
        self.run(
            "ah-vm-gc-claim-artifact",
            move |database, tenant| async move {
                StartingPointStore::new(database.pool(), &tenant)
                    .claim_for_gc_if_not_in_use(&record_id, Some(&artifact_identity))
                    .await
                    .with_context(|| format!("claim image-artifact record {record_id} for VM GC"))
            },
        )
    }

    fn restore_claim(&self, record_id: &str, claim_token: &str) -> Result<bool> {
        let record_id = record_id.to_string();
        let claim_token = claim_token.to_string();
        self.run(
            "ah-vm-gc-restore-artifact",
            move |database, tenant| async move {
                StartingPointStore::new(database.pool(), &tenant)
                    .restore_gc_claim(&record_id, &claim_token)
                    .await
                    .with_context(|| {
                        format!("restore image-artifact record {record_id} after VM GC")
                    })
            },
        )
    }

    fn finalize_claim(&self, record_id: &str, claim_token: &str) -> Result<bool> {
        let record_id = record_id.to_string();
        let claim_token = claim_token.to_string();
        self.run(
            "ah-vm-gc-finalize-artifact",
            move |database, tenant| async move {
                StartingPointStore::new(database.pool(), &tenant)
                    .delete_gc_claim(&record_id, &claim_token)
                    .await
                    .with_context(|| {
                        format!("finalize image-artifact GC claim for record {record_id}")
                    })
            },
        )
    }
}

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

    /// Atomically replace the named image if it already exists.
    ///
    /// Without this destructive opt-in, imports refuse to overwrite an
    /// existing alias. Only backends with atomic replacement support accept
    /// this option.
    #[arg(long)]
    pub replace: bool,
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

    /// Print only the recipe TOML from immutable image provenance.
    #[arg(long, conflicts_with = "cache_key")]
    pub recipe: bool,

    /// Print only the cache key from immutable image provenance.
    #[arg(long, conflicts_with = "recipe")]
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
/// `specs/Session-Starting-Points.md §"Starting Point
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

/// Return a deterministic identity for the code that implements recipe builds.
///
/// The public `--self-digest` remains a raw executable digest, but using that
/// digest in a Layer-3 cache key made identity depend on linker layout, debug
/// metadata, and incremental build state. Recipe identity instead covers the
/// behavior-bearing sources, dependency resolution, and compile-time features
/// embedded in the build. This deliberately excludes the generated executable
/// bytes and commit metadata, so rebuilding identical inputs is stable.
fn ah_recipe_cache_identity() -> String {
    let recipe_source = include_bytes!("recipe.rs");
    let vm_cli_source = include_bytes!("mod.rs");
    let driver_source = include_bytes!("../../../ah-vm-recipe/src/driver.rs");
    let manifests = [
        (
            "Cargo.toml",
            include_bytes!("../../../../Cargo.toml").as_slice(),
        ),
        (
            "Cargo.lock",
            include_bytes!("../../../../Cargo.lock").as_slice(),
        ),
        (
            "crates/ah-cli/Cargo.toml",
            include_bytes!("../../Cargo.toml").as_slice(),
        ),
        (
            "crates/ah-vm/Cargo.toml",
            include_bytes!("../../../ah-vm/Cargo.toml").as_slice(),
        ),
        (
            "crates/ah-vm-recipe/Cargo.toml",
            include_bytes!("../../../ah-vm-recipe/Cargo.toml").as_slice(),
        ),
    ];
    let sources = [
        (
            "ah-cli/src/vm/mod.rs",
            ah_rust_production_source(vm_cli_source),
        ),
        (
            "ah-cli/src/vm/recipe.rs",
            ah_rust_production_source(recipe_source),
        ),
        (
            "ah-vm-recipe/src/cache.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm-recipe/src/cache.rs")),
        ),
        (
            "ah-vm-recipe/src/cloud.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm-recipe/src/cloud.rs")),
        ),
        (
            "ah-vm-recipe/src/docker.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm-recipe/src/docker.rs")),
        ),
        (
            "ah-vm-recipe/src/driver.rs",
            ah_rust_production_source(driver_source),
        ),
        (
            "ah-vm-recipe/src/expr.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm-recipe/src/expr.rs")),
        ),
        (
            "ah-vm-recipe/src/lib.rs",
            include_bytes!("../../../ah-vm-recipe/src/lib.rs").as_slice(),
        ),
        (
            "ah-vm-recipe/src/schema.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm-recipe/src/schema.rs")),
        ),
        (
            "ah-vm/src/images.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/images.rs")),
        ),
        (
            "ah-vm/src/lib.rs",
            include_bytes!("../../../ah-vm/src/lib.rs").as_slice(),
        ),
        (
            "ah-vm/src/orchestrator.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/orchestrator.rs")),
        ),
        (
            "ah-vm/src/provision.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/provision.rs")),
        ),
        (
            "ah-vm/src/backends/mod.rs",
            include_bytes!("../../../ah-vm/src/backends/mod.rs").as_slice(),
        ),
        (
            "ah-vm/src/backends/docker.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/docker.rs")),
        ),
        (
            "ah-vm/src/backends/hyperv.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/hyperv.rs")),
        ),
        (
            "ah-vm/src/backends/lima.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/lima.rs")),
        ),
        (
            "ah-vm/src/backends/qemu_kvm.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/qemu_kvm.rs")),
        ),
        (
            "ah-vm/src/backends/tart.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/tart.rs")),
        ),
        (
            "ah-vm/src/backends/utm.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/utm.rs")),
        ),
        (
            "ah-vm/src/backends/wsl.rs",
            ah_rust_production_source(include_bytes!("../../../ah-vm/src/backends/wsl.rs")),
        ),
        (
            "ah-vm/src/backends/guest_scripts/posix.sh",
            include_bytes!("../../../ah-vm/src/backends/guest_scripts/posix.sh").as_slice(),
        ),
        (
            "ah-vm/src/backends/guest_scripts/windows.ps1",
            include_bytes!("../../../ah-vm/src/backends/guest_scripts/windows.ps1").as_slice(),
        ),
    ];
    let enabled_features = ah_recipe_enabled_features();

    ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
        package_version: env!("CARGO_PKG_VERSION"),
        target_os: std::env::consts::OS,
        target_arch: std::env::consts::ARCH,
        enabled_features: &enabled_features,
        manifests: &manifests,
        sources: &sources,
    })
}

#[derive(Clone, Copy)]
struct AhRecipeCacheIdentityInputs<'a> {
    package_version: &'a str,
    target_os: &'a str,
    target_arch: &'a str,
    enabled_features: &'a [&'a str],
    manifests: &'a [(&'a str, &'a [u8])],
    sources: &'a [(&'a str, &'a [u8])],
}

fn ah_recipe_cache_identity_from_inputs(inputs: AhRecipeCacheIdentityInputs<'_>) -> String {
    use sha2::{Digest as _, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"ah-recipe-engine-source/v2\n");
    hash_identity_field(&mut hasher, inputs.package_version.as_bytes());
    hash_identity_field(&mut hasher, inputs.target_os.as_bytes());
    hash_identity_field(&mut hasher, inputs.target_arch.as_bytes());

    let mut enabled_features = inputs.enabled_features.to_vec();
    enabled_features.sort_unstable();
    enabled_features.dedup();
    for feature in enabled_features {
        hash_identity_field(&mut hasher, feature.as_bytes());
    }
    hash_identity_entries(&mut hasher, inputs.manifests);
    hash_identity_entries(&mut hasher, inputs.sources);
    format!("source-sha256:{}", hex::encode(hasher.finalize()))
}

fn hash_identity_entries(hasher: &mut sha2::Sha256, entries: &[(&str, &[u8])]) {
    let mut entries = entries.to_vec();
    entries.sort_unstable_by_key(|(path, _)| *path);
    for (path, content) in entries {
        hash_identity_field(hasher, path.as_bytes());
        hash_identity_field(hasher, content);
    }
}

fn ah_recipe_enabled_features() -> Vec<&'static str> {
    let features = [
        ("default", cfg!(feature = "default")),
        ("zfs", cfg!(feature = "zfs")),
        ("btrfs", cfg!(feature = "btrfs")),
        ("embeddings", cfg!(feature = "embeddings")),
        (
            "agentharborfs-import-fuse",
            cfg!(feature = "agentharborfs-import-fuse"),
        ),
        ("test-support", cfg!(feature = "test-support")),
        ("local-whisper", cfg!(feature = "local-whisper")),
        ("cloud-whisper", cfg!(feature = "cloud-whisper")),
        ("neural-vad-onnx", cfg!(feature = "neural-vad-onnx")),
        ("voice", cfg!(feature = "voice")),
        // Reports whether a native OS keystore is linked, not just the Cargo
        // feature: macOS and Windows link one unconditionally (see ah-vault's
        // `native_keystore` cfg), so the feature alone undercounts it.
        ("vault-os-keychain", ah_vault::NATIVE_KEYSTORE_LINKED),
        ("vault-tpm", cfg!(feature = "vault-tpm")),
        ("test-mock", cfg!(feature = "test-mock")),
    ];
    features
        .into_iter()
        .filter_map(|(name, enabled)| enabled.then_some(name))
        .collect()
}

fn ah_rust_production_source(source: &[u8]) -> &[u8] {
    // Candidate discovery remains intentionally narrow. The parser check then
    // proves that the candidate starts at a syntax boundary and that the whole
    // suffix is one module which cannot compile when `test` is false. Any
    // ambiguity keeps the complete source in the production identity.
    let mut offset = 0;
    let mut attribute_run_boundary = None;
    let mut test_cfg_boundary = None;
    for raw_line in source.split_inclusive(|byte| *byte == b'\n') {
        let line = raw_line.trim_ascii();
        if line.starts_with(b"#[") {
            let run_boundary = *attribute_run_boundary.get_or_insert(offset);
            if line.starts_with(b"#[cfg(")
                && line.ends_with(b")]")
                && line.windows(b"test".len()).any(|window| window == b"test")
            {
                test_cfg_boundary = Some(run_boundary);
            }
        } else if line.starts_with(b"mod tests {") || line == b"mod tests;" {
            if let Some(boundary) = test_cfg_boundary {
                if ah_rust_terminal_test_module(source, boundary) {
                    return &source[..boundary];
                }
            }
            attribute_run_boundary = None;
            test_cfg_boundary = None;
        } else {
            attribute_run_boundary = None;
            test_cfg_boundary = None;
        }
        offset += raw_line.len();
    }
    source
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProductionCfgValue {
    Enabled,
    Disabled,
    Conditional,
}

fn ah_rust_terminal_test_module(source: &[u8], boundary: usize) -> bool {
    let Ok(prefix) = std::str::from_utf8(&source[..boundary]) else {
        return false;
    };
    let Ok(tail) = std::str::from_utf8(&source[boundary..]) else {
        return false;
    };
    if syn::parse_file(prefix).is_err() {
        return false;
    }
    let Ok(file) = syn::parse_file(tail) else {
        return false;
    };
    let [syn::Item::Mod(module)] = file.items.as_slice() else {
        return false;
    };
    module.ident == "tests"
        && module.attrs.iter().any(|attribute| {
            attribute.path().is_ident("cfg")
                && attribute.parse_args::<syn::Meta>().is_ok_and(|predicate| {
                    ah_rust_cfg_for_production(&predicate) == ProductionCfgValue::Disabled
                })
        })
}

fn ah_rust_cfg_for_production(predicate: &syn::Meta) -> ProductionCfgValue {
    use syn::parse::Parser as _;

    match predicate {
        syn::Meta::Path(path) if path.is_ident("test") => ProductionCfgValue::Disabled,
        syn::Meta::Path(_) | syn::Meta::NameValue(_) => ProductionCfgValue::Conditional,
        syn::Meta::List(list) => {
            let Ok(children) =
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
                    .parse2(list.tokens.clone())
            else {
                return ProductionCfgValue::Conditional;
            };
            let values = children.iter().map(ah_rust_cfg_for_production).collect::<Vec<_>>();
            if list.path.is_ident("all") {
                if values.contains(&ProductionCfgValue::Disabled) {
                    ProductionCfgValue::Disabled
                } else if values.iter().all(|value| *value == ProductionCfgValue::Enabled) {
                    ProductionCfgValue::Enabled
                } else {
                    ProductionCfgValue::Conditional
                }
            } else if list.path.is_ident("any") {
                if values.contains(&ProductionCfgValue::Enabled) {
                    ProductionCfgValue::Enabled
                } else if values.iter().all(|value| *value == ProductionCfgValue::Disabled) {
                    ProductionCfgValue::Disabled
                } else {
                    ProductionCfgValue::Conditional
                }
            } else if list.path.is_ident("not") && values.len() == 1 {
                match values[0] {
                    ProductionCfgValue::Enabled => ProductionCfgValue::Disabled,
                    ProductionCfgValue::Disabled => ProductionCfgValue::Enabled,
                    ProductionCfgValue::Conditional => ProductionCfgValue::Conditional,
                }
            } else {
                ProductionCfgValue::Conditional
            }
        }
    }
}

pub(super) fn vm_recipe_work_dir(name: &str) -> PathBuf {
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
    let recipe_bytes = read_validated_recipe_bytes(&recipe_path)?;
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

    let ah_digest = ah_recipe_cache_identity();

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
        std::str::from_utf8(&recipe_bytes).expect("recipe bytes were validated as UTF-8"),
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

fn validate_recipe_provenance_size(recipe_bytes: &[u8], recipe_path: &Path) -> Result<()> {
    if recipe_bytes.len() > MAX_PERSISTED_RECIPE_TOML_BYTES {
        bail!(
            "recipe {} is {} bytes; immutable recipe provenance is limited to {} bytes",
            recipe_path.display(),
            recipe_bytes.len(),
            MAX_PERSISTED_RECIPE_TOML_BYTES
        );
    }
    Ok(())
}

fn read_validated_recipe_bytes(recipe_path: &Path) -> Result<Vec<u8>> {
    let metadata = std::fs::metadata(recipe_path)
        .with_context(|| format!("stat recipe {}", recipe_path.display()))?;
    if !metadata.is_file() {
        bail!("recipe {} is not a regular file", recipe_path.display());
    }
    if metadata.len() > MAX_PERSISTED_RECIPE_TOML_BYTES as u64 {
        bail!(
            "recipe {} is {} bytes; immutable recipe provenance is limited to {} bytes",
            recipe_path.display(),
            metadata.len(),
            MAX_PERSISTED_RECIPE_TOML_BYTES
        );
    }

    // The file can grow between stat and open. Limit the read to one byte past
    // the accepted size so a racing writer cannot turn validation into an
    // unbounded allocation.
    let file = std::fs::File::open(recipe_path)
        .with_context(|| format!("open recipe {}", recipe_path.display()))?;
    let mut recipe_bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_PERSISTED_RECIPE_TOML_BYTES as u64 + 1)
        .read_to_end(&mut recipe_bytes)
        .with_context(|| format!("read recipe {}", recipe_path.display()))?;
    validate_recipe_provenance_size(&recipe_bytes, recipe_path)?;
    Ok(recipe_bytes)
}

fn record_layer3_project_image_artifact_from_build(
    recipe: &Recipe,
    recipe_toml: &str,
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
    let resolved_source_commit = resolve_git_commit(recipe_root, "HEAD")
        .context("resolve the Git commit from which Layer-3 inputs were captured")?;
    let source_ref = resolve_git_source_ref(recipe_root);
    let source_materialization = if recipe.has_dependency_only_layer3() {
        StartingPointSourceMaterialization::DependencyInputsOnly
    } else {
        StartingPointSourceMaterialization::FullCheckout
    };
    let repo_url = starting_point_repo_url(recipe_root);
    let params = RecordLayer3ProjectImageArtifactParams {
        repo_url,
        resolved_source_commit,
        source_ref,
        recipe_cache_key: outcome.cache_key.clone(),
        recipe_name: recipe.recipe.name.clone(),
        recipe_toml: recipe_toml.to_string(),
        source_materialization,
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

pub(crate) async fn open_starting_point_database() -> Result<Database> {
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
    recipe_toml: &str,
) -> BTreeMap<String, String> {
    let mut metadata = BTreeMap::from([(
        RECIPE_TOML_METADATA_KEY.to_string(),
        recipe_toml.to_string(),
    )]);
    if artifact_kind == StartingPointArtifactKind::LocalVmImage {
        if let Some(user) =
            recipe.base.ssh_user.as_deref().map(str::trim).filter(|user| !user.is_empty())
        {
            metadata.insert(
                LOCAL_VM_TARGET_SSH_USER_METADATA_KEY.to_string(),
                user.to_string(),
            );
        }
    }
    metadata
}

fn execution_environment_for_recipe(
    recipe: &Recipe,
    backend: &str,
) -> StartingPointExecutionEnvironment {
    let (kind, name) = match recipe.base.kind {
        // RecipeDriver dispatches devcontainers through Docker independently
        // of the VM orchestrator injected into the caller. Match the Layer-3
        // artifact metadata so lineage cannot cross execution environments.
        BaseKind::Devcontainer => (
            StartingPointExecutionEnvironmentKind::Devcontainer,
            "docker".to_string(),
        ),
        BaseKind::Vm => (
            StartingPointExecutionEnvironmentKind::LocalVm,
            backend.to_string(),
        ),
    };
    StartingPointExecutionEnvironment { kind, name }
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
    layer3_lineage_identity: Option<Layer3LineageIdentity>,
    created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layer3LineageIdentity {
    recipe_cache_key: String,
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
    match orch.image_exists(&parent.provider_reference) {
        Ok(available) => Ok(available),
        Err(VmError::NotFound(_)) => Ok(false),
        Err(VmError::NotAvailable(_)) => Ok(false),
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
    layer3_project_cache_key_with_base_digest(
        recipe,
        recipe_bytes,
        recipe_root,
        ah_digest,
        orch.id(),
        &base_digest,
    )
}

fn layer3_project_cache_key_with_base_digest(
    recipe: &Recipe,
    recipe_bytes: &[u8],
    recipe_root: &Path,
    ah_digest: &str,
    backend: &str,
    base_digest: &str,
) -> Result<String> {
    let arch = host_recipe_arch().to_string();
    let expr_context = ExprContext {
        platform: host_recipe_platform().to_string(),
        family: recipe.base.family.clone(),
        arch: arch.clone(),
        backend: backend.to_string(),
    };
    let cache_inputs = CacheInputs {
        recipe,
        recipe_toml_bytes: recipe_bytes,
        base_image_digest: base_digest,
        recipe_root,
        ah_self_digest: ah_digest,
        arch: &arch,
        backend,
        expr_context: &expr_context,
    };
    compute_coherent_cache_key_for_scope(&cache_inputs, CacheStageScope::Layer3)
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
        layer3_lineage_identity: None,
        created_at: record.artifact_created_at.clone().unwrap_or_else(|| record.created_at.clone()),
    })
}

fn layer3_lineage_identity(
    candidate: &Layer4ParentCandidate,
    records_by_artifact: &BTreeMap<String, &StartingPointRecord>,
    artifact_kind: StartingPointArtifactKind,
    environment: &StartingPointExecutionEnvironment,
    architecture: &StartingPointArchitecture,
    dependency_only: bool,
) -> Option<Layer3LineageIdentity> {
    let mut next = candidate.parent_artifact_identity.as_deref()?;
    let mut seen = BTreeSet::new();

    while seen.insert(next.to_string()) {
        let record = records_by_artifact.get(next)?;
        if record.status != "active"
            || record.artifact_identity.as_deref() != Some(next)
            || !record_matches_artifact_selectors(record, artifact_kind, environment, architecture)
        {
            return None;
        }
        match starting_point_record_layer(record) {
            Some(3) => {
                let recipe_cache_key = record.recipe_cache_key.clone()?;
                if dependency_only
                    && layer3_parent_decision_from_record(record, Some(&recipe_cache_key)).is_none()
                {
                    return None;
                }
                return Some(Layer3LineageIdentity { recipe_cache_key });
            }
            Some(4) => next = record.parent_artifact_identity.as_deref()?,
            _ => return None,
        }
    }

    None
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
    dependency_cache_key: Option<&str>,
) -> Option<Layer4ParentDecision> {
    if record.status != "active" || starting_point_record_layer(record) != Some(3) {
        return None;
    }
    if let Some(dependency_cache_key) = dependency_cache_key {
        let artifact = match record.parse_persisted_backing().ok()? {
            PersistedStartingPointBacking::ImageArtifact { artifact } => artifact,
            PersistedStartingPointBacking::Filesystem(_) => return None,
        };
        let metadata = &artifact.provider_native_artifact_ref.metadata;
        let valid_commit = matches!(artifact.resolved_source_commit.len(), 40 | 64)
            && artifact
                .resolved_source_commit
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
        if artifact.source_materialization
            != StartingPointSourceMaterialization::DependencyInputsOnly
            || artifact.recipe_cache_key.as_deref() != Some(dependency_cache_key)
            || metadata.get("source_materialization").map(String::as_str)
                != Some("dependency-inputs-only")
            || metadata.get("dependency_cache_key").map(String::as_str)
                != Some(dependency_cache_key)
            || metadata.get("immutable_reference").map(String::as_str)
                != Some("content-addressed-v1")
            || !artifact
                .provider_native_artifact_ref
                .reference
                .ends_with(&format!("layer3-{dependency_cache_key}"))
            || !valid_commit
        {
            return None;
        }
        return Some(Layer4ParentDecision {
            kind: Layer4ParentKind::Layer3ProjectImage,
            record_id: Some(record.id.clone()),
            artifact_identity: artifact.id.as_str().to_string(),
            parent_artifact_identity: artifact
                .parent_layer
                .as_ref()
                .map(|identity| identity.as_str().to_string()),
            provider_reference: artifact.provider_native_artifact_ref.reference.clone(),
            resolved_source_commit: artifact.resolved_source_commit.clone(),
            recipe_cache_key: artifact.recipe_cache_key.clone(),
            reason: "no reusable Layer-4 ancestor selected".to_string(),
        });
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
    dependency_only: bool,
) -> Result<Vec<Layer4ParentCandidate>> {
    let handle = std::thread::Builder::new()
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
                    for record in store
                        .list_by_repo(&repo_url)
                        .await
                        .with_context(|| format!("list starting-point artifacts for {repo_url}"))?
                    {
                        if seen.insert(record.id.clone()) {
                            records.push(record);
                        }
                    }
                }
                let records_by_artifact = records
                    .iter()
                    .filter_map(|record| {
                        record.artifact_identity.as_ref().map(|identity| (identity.clone(), record))
                    })
                    .collect::<BTreeMap<_, _>>();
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
                    .map(|mut candidate| {
                        candidate.layer3_lineage_identity = layer3_lineage_identity(
                            &candidate,
                            &records_by_artifact,
                            artifact_kind,
                            &environment,
                            &architecture,
                            dependency_only,
                        );
                        candidate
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
    dependency_only: bool,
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
                    let matches = if dependency_only {
                        store
                            .find_by_recipe_cache_key(&repo_url, &recipe_cache_key, 100)
                            .await
                            .with_context(|| {
                                format!(
                                    "find dependency-addressed Layer-3 project images for {repo_url}"
                                )
                            })?
                    } else {
                        store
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
                                format!(
                                    "find source-bearing Layer-3 project images for {repo_url}"
                                )
                            })?
                    };
                    if dependency_only && matches.len() == 100 {
                        bail!(
                            "dependency-addressed Layer-3 lookup for repository {} reached its bounded limit; refusing selection because ambiguity cannot be excluded",
                            repo_url
                        );
                    }
                    for record in matches {
                        if seen.insert(record.id.clone()) {
                            records.push(record);
                        }
                    }
                }
                let mut candidates = records
                    .into_iter()
                    .filter_map(|record| {
                        if record.recipe_cache_key.as_deref() != Some(recipe_cache_key.as_str())
                            || !record_matches_artifact_selectors(
                            &record,
                            artifact_kind,
                            &environment,
                            &architecture,
                        ) {
                            return None;
                        }
                        layer3_parent_decision_from_record(
                            &record,
                            dependency_only.then_some(recipe_cache_key.as_str()),
                        )
                    })
                    .collect::<Vec<_>>();
                if !dependency_only {
                    return Ok(candidates.into_iter().next());
                }
                candidates.sort_by(|left, right| {
                    left.artifact_identity
                        .cmp(&right.artifact_identity)
                        .then_with(|| left.provider_reference.cmp(&right.provider_reference))
                });
                candidates.dedup_by(|left, right| {
                    left.artifact_identity == right.artifact_identity
                        && left.provider_reference == right.provider_reference
                });
                if candidates.len() > 1 {
                    bail!(
                        "ambiguous Layer-3 artifact selection for dependency cache key {}: {} distinct immutable records",
                        recipe_cache_key,
                        candidates.len()
                    );
                }
                Ok(candidates.pop())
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
    #[cfg(test)]
    let registry: Option<PersistentVmGcArtifactRegistry> = None;
    #[cfg(not(test))]
    let registry = Some(PersistentVmGcArtifactRegistry::open()?);
    run_vm_gc_with_format_and_stale_after_and_registry(
        orchestrators,
        args,
        json,
        VM_IMAGE_STORE_RESIDUE_STALE_AFTER,
        registry.as_ref().map(|registry| registry as &dyn VmGcArtifactRegistry),
    )
}

// Only used from the linux+macos-gated tests module below; gate to match
// so Windows clippy does not flag it dead.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
fn run_vm_gc_with_format_and_stale_after(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmGcArgs,
    json: bool,
    residue_stale_after: Duration,
) -> Result<String> {
    run_vm_gc_with_format_and_stale_after_and_registry(
        orchestrators,
        args,
        json,
        residue_stale_after,
        None,
    )
}

fn run_vm_gc_with_format_and_stale_after_and_registry(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmGcArgs,
    json: bool,
    residue_stale_after: Duration,
    registry: Option<&dyn VmGcArtifactRegistry>,
) -> Result<String> {
    #[derive(Clone)]
    struct MetadataArtifact {
        record_id: String,
        artifact_identity: String,
        provider: String,
        reference: String,
    }

    struct GcCandidate {
        image: String,
        label: String,
        created_at: Option<chrono::DateTime<chrono::Utc>>,
    }

    struct GcTarget<'a> {
        image: String,
        label: String,
        orch: &'a dyn VmOrchestrator,
        artifacts: Vec<MetadataArtifact>,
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

    #[derive(Clone)]
    struct MetadataFailure {
        record_id: Option<String>,
        artifact_identity: Option<String>,
        provider_reference: Option<String>,
        orchestrator: String,
        operation: &'static str,
        error: String,
    }

    fn metadata_artifact_json(
        kind: &'static str,
        artifact: &MetadataArtifact,
        orchestrator: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "kind": kind,
            "record_id": artifact.record_id,
            "artifact_identity": artifact.artifact_identity,
            "provider": artifact.provider,
            "provider_reference": artifact.reference,
            "orchestrator": orchestrator,
        })
    }

    fn restore_claims(
        registry: &dyn VmGcArtifactRegistry,
        claims: &[(MetadataArtifact, String)],
        orchestrator: &str,
        failures: &mut Vec<MetadataFailure>,
    ) {
        for (artifact, claim_token) in claims {
            match registry.restore_claim(&artifact.record_id, claim_token) {
                Ok(true) => {}
                Ok(false) => failures.push(MetadataFailure {
                    record_id: Some(artifact.record_id.clone()),
                    artifact_identity: Some(artifact.artifact_identity.clone()),
                    provider_reference: Some(artifact.reference.clone()),
                    orchestrator: orchestrator.to_string(),
                    operation: "restore-metadata-claim",
                    error: "the exact GC claim could not be restored".to_string(),
                }),
                Err(error) => failures.push(MetadataFailure {
                    record_id: Some(artifact.record_id.clone()),
                    artifact_identity: Some(artifact.artifact_identity.clone()),
                    provider_reference: Some(artifact.reference.clone()),
                    orchestrator: orchestrator.to_string(),
                    operation: "restore-metadata-claim",
                    error: format!("{error:#}"),
                }),
            }
        }
    }

    fn finalize_claims(
        registry: &dyn VmGcArtifactRegistry,
        claims: &[(MetadataArtifact, String)],
        orchestrator: &str,
        operation: &'static str,
        failures: &mut Vec<MetadataFailure>,
    ) -> Vec<MetadataArtifact> {
        let mut finalized = Vec::new();
        for (artifact, claim_token) in claims {
            match registry.finalize_claim(&artifact.record_id, claim_token) {
                Ok(true) => finalized.push(artifact.clone()),
                Ok(false) => failures.push(MetadataFailure {
                    record_id: Some(artifact.record_id.clone()),
                    artifact_identity: Some(artifact.artifact_identity.clone()),
                    provider_reference: Some(artifact.reference.clone()),
                    orchestrator: orchestrator.to_string(),
                    operation,
                    error: "the exact GC claim changed before finalization".to_string(),
                }),
                Err(error) => failures.push(MetadataFailure {
                    record_id: Some(artifact.record_id.clone()),
                    artifact_identity: Some(artifact.artifact_identity.clone()),
                    provider_reference: Some(artifact.reference.clone()),
                    orchestrator: orchestrator.to_string(),
                    operation,
                    error: format!("{error:#}"),
                }),
            }
        }
        finalized
    }

    let mut out = String::new();
    let mut to_delete: Vec<GcTarget<'_>> = Vec::new();
    let mut older_than_skipped_backends: Vec<&str> = Vec::new();
    let mut image_store_residue = Vec::new();
    let mut removed_image_store_residue = Vec::new();
    let mut image_store_reconcile_failures = Vec::new();
    let mut metadata_failures = Vec::new();
    let mut metadata_residue = Vec::new();
    let mut metadata_residue_removed = Vec::new();
    let mut metadata_records_removed = Vec::new();

    // Validate every argument before invoking backend reconciliation because
    // non-dry-run reconciliation can remove crash residue immediately.
    let cutoff: Option<chrono::DateTime<chrono::Utc>> = match &args.older_than {
        Some(s) => Some(chrono::Utc::now() - parse_human_duration(s)?),
        None => None,
    };

    let records = registry.map(VmGcArtifactRegistry::list_active).transpose()?;
    let selected_backend_ids = orchestrators.iter().map(|orch| orch.id()).collect::<BTreeSet<_>>();
    let mut artifacts_by_orchestrator: BTreeMap<&'static str, Vec<MetadataArtifact>> =
        BTreeMap::new();
    let mut catalog_validation_failed_backends = BTreeSet::new();
    if let Some(records) = records.as_ref() {
        for record in records {
            let scoped_backends = vm_gc_selected_backend_hints(record, &selected_backend_ids);
            if scoped_backends.is_empty() {
                continue;
            }
            let (layer, artifact) = match validated_image_artifact(record) {
                Ok(validated) => validated,
                Err(error) => {
                    for backend in scoped_backends {
                        catalog_validation_failed_backends.insert(backend);
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(record.id.clone()),
                            artifact_identity: record.artifact_identity.clone(),
                            provider_reference: None,
                            orchestrator: backend.to_string(),
                            operation: "validate-metadata",
                            error: format!("{error:#}"),
                        });
                    }
                    continue;
                }
            };
            if !matches!(layer, 3 | 4) {
                for backend in scoped_backends {
                    catalog_validation_failed_backends.insert(backend);
                    metadata_failures.push(MetadataFailure {
                        record_id: Some(record.id.clone()),
                        artifact_identity: Some(artifact.id.as_str().to_string()),
                        provider_reference: Some(
                            artifact.provider_native_artifact_ref.reference.clone(),
                        ),
                        orchestrator: backend.to_string(),
                        operation: "validate-metadata",
                        error: format!("unsupported persisted image layer {layer}"),
                    });
                }
                continue;
            }

            let provider = artifact.provider_native_artifact_ref.provider.as_str();
            let environment = &artifact.execution_environment;
            let selected = orchestrators.iter().copied().find(|orch| match artifact.kind {
                StartingPointArtifactKind::LocalVmImage => {
                    environment.kind == StartingPointExecutionEnvironmentKind::LocalVm
                        && environment.name == orch.id()
                        && provider == orch.id()
                }
                StartingPointArtifactKind::OciImage => {
                    environment.kind == StartingPointExecutionEnvironmentKind::Devcontainer
                        && environment.name == "docker"
                        && provider == "oci"
                        && orch.id() == "docker"
                }
                _ => false,
            });
            let Some(orch) = selected else {
                for backend in scoped_backends {
                    catalog_validation_failed_backends.insert(backend);
                    metadata_failures.push(MetadataFailure {
                        record_id: Some(record.id.clone()),
                        artifact_identity: Some(artifact.id.as_str().to_string()),
                        provider_reference: Some(
                            artifact.provider_native_artifact_ref.reference.clone(),
                        ),
                        orchestrator: backend.to_string(),
                        operation: "validate-metadata-scope",
                        error: "validated image ownership does not match the selected backend"
                            .to_string(),
                    });
                }
                continue;
            };
            artifacts_by_orchestrator.entry(orch.id()).or_default().push(MetadataArtifact {
                record_id: record.id.clone(),
                artifact_identity: artifact.id.as_str().to_string(),
                provider: artifact.provider_native_artifact_ref.provider.clone(),
                reference: artifact.provider_native_artifact_ref.reference.clone(),
            });
        }
    }

    let mut protected_records = BTreeSet::new();
    let mut uncertain_records = BTreeSet::new();
    if let Some(registry) = registry {
        for artifacts in artifacts_by_orchestrator.values() {
            for artifact in artifacts {
                match registry.is_in_use(&artifact.record_id, &artifact.artifact_identity) {
                    Ok(true) => {
                        protected_records.insert(artifact.record_id.clone());
                    }
                    Ok(false) => {}
                    Err(error) => {
                        uncertain_records.insert(artifact.record_id.clone());
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(artifact.record_id.clone()),
                            artifact_identity: Some(artifact.artifact_identity.clone()),
                            provider_reference: Some(artifact.reference.clone()),
                            orchestrator: "registry".to_string(),
                            operation: "check-active-use",
                            error: format!("{error:#}"),
                        });
                    }
                }
            }
        }
    }

    let mut inventories: BTreeMap<&'static str, Option<Vec<String>>> = BTreeMap::new();
    for orch in orchestrators {
        match orch.list_images() {
            Ok(images) => {
                inventories.insert(orch.id(), Some(images));
            }
            Err(error) => {
                inventories.insert(orch.id(), None);
                metadata_failures.push(MetadataFailure {
                    record_id: None,
                    artifact_identity: None,
                    provider_reference: None,
                    orchestrator: orch.id().to_string(),
                    operation: "inventory-images",
                    error: error.to_string(),
                });
            }
        }
    }

    let mut absent_records = BTreeSet::new();
    if registry.is_some() {
        for orch in orchestrators {
            if inventories.get(orch.id()).and_then(Option::as_ref).is_none() {
                continue;
            }
            for artifact in artifacts_by_orchestrator.get(orch.id()).into_iter().flatten() {
                if protected_records.contains(&artifact.record_id)
                    || uncertain_records.contains(&artifact.record_id)
                {
                    continue;
                }
                match orch.image_exists(&artifact.reference) {
                    Ok(true) => {}
                    Ok(false) | Err(VmError::NotFound(_)) => {
                        absent_records.insert(artifact.record_id.clone());
                        metadata_residue.push((artifact.clone(), *orch));
                    }
                    Err(error) => {
                        uncertain_records.insert(artifact.record_id.clone());
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(artifact.record_id.clone()),
                            artifact_identity: Some(artifact.artifact_identity.clone()),
                            provider_reference: Some(artifact.reference.clone()),
                            orchestrator: orch.id().to_string(),
                            operation: "probe-provider-reference",
                            error: error.to_string(),
                        });
                    }
                }
            }
        }
    }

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
        let Some(images) = inventories.get(orch.id()).and_then(Option::as_ref) else {
            continue;
        };

        let mut candidates = Vec::new();
        for image in images {
            let label = image_gc_label(image);
            if !image_gc_is_retention_candidate(&label) {
                continue;
            }

            let created_at = match orch.image_created_at(image) {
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
                image: image.clone(),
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

        let selected_candidates = if let Some(keep) = args.keep {
            let drop_count = candidates.len().saturating_sub(keep);
            candidates.into_iter().take(drop_count).collect::<Vec<_>>()
        } else if cutoff.is_some() {
            // --older-than without --keep: queue every age-filtered candidate.
            candidates
        } else {
            Vec::new()
        };
        for image in selected_candidates {
            let mut associated = Vec::new();
            let mut uncertain_match = catalog_validation_failed_backends.contains(orch.id());
            for artifact in artifacts_by_orchestrator.get(orch.id()).into_iter().flatten() {
                match orch.image_references_equivalent(&artifact.reference, &image.image) {
                    Ok(true) => associated.push(artifact.clone()),
                    Ok(false) | Err(VmError::NotFound(_)) => {}
                    Err(error) => {
                        uncertain_match = true;
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(artifact.record_id.clone()),
                            artifact_identity: Some(artifact.artifact_identity.clone()),
                            provider_reference: Some(artifact.reference.clone()),
                            orchestrator: orch.id().to_string(),
                            operation: "match-native-reference",
                            error: error.to_string(),
                        });
                    }
                }
            }
            let protected = associated.iter().any(|artifact| {
                protected_records.contains(&artifact.record_id)
                    || uncertain_records.contains(&artifact.record_id)
                    || absent_records.contains(&artifact.record_id)
            });
            if !uncertain_match && !protected {
                to_delete.push(GcTarget {
                    image: image.image,
                    label: image.label,
                    orch: *orch,
                    artifacts: associated,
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

    let mut pruned_stopped_executors = Vec::new();
    if !args.dry_run {
        for target in &stopped_executor_targets {
            match target.orch.delete_vm(&target.vm_id, true) {
                Ok(()) => pruned_stopped_executors.push((
                    target.vm_id.clone(),
                    target.name.clone(),
                    target.kind,
                    target.image.clone(),
                    target.orch.id().to_string(),
                )),
                Err(error) => stopped_executor_failures.push(StoppedExecutorFailure {
                    vm_id: Some(target.vm_id.clone()),
                    name: Some(target.name.clone()),
                    orchestrator: target.orch.id().to_string(),
                    error: error.to_string(),
                }),
            }
        }
    }

    if !args.dry_run {
        if let Some(registry) = registry {
            for (artifact, orch) in &metadata_residue {
                let claim_token = match registry
                    .claim_if_not_in_use(&artifact.record_id, &artifact.artifact_identity)
                {
                    Ok(Some(token)) => token,
                    Ok(None) => {
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(artifact.record_id.clone()),
                            artifact_identity: Some(artifact.artifact_identity.clone()),
                            provider_reference: Some(artifact.reference.clone()),
                            orchestrator: orch.id().to_string(),
                            operation: "claim-metadata-residue",
                            error: "record became in use or changed before deletion".to_string(),
                        });
                        continue;
                    }
                    Err(error) => {
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(artifact.record_id.clone()),
                            artifact_identity: Some(artifact.artifact_identity.clone()),
                            provider_reference: Some(artifact.reference.clone()),
                            orchestrator: orch.id().to_string(),
                            operation: "claim-metadata-residue",
                            error: format!("{error:#}"),
                        });
                        continue;
                    }
                };
                match orch.image_exists(&artifact.reference) {
                    Ok(true) => {
                        restore_claims(
                            registry,
                            &[(artifact.clone(), claim_token)],
                            orch.id(),
                            &mut metadata_failures,
                        );
                    }
                    Ok(false) | Err(VmError::NotFound(_)) => {
                        let claim = [(artifact.clone(), claim_token)];
                        for finalized in finalize_claims(
                            registry,
                            &claim,
                            orch.id(),
                            "finalize-metadata-residue",
                            &mut metadata_failures,
                        ) {
                            metadata_residue_removed.push((finalized, orch.id().to_string()));
                        }
                    }
                    Err(error) => {
                        restore_claims(
                            registry,
                            &[(artifact.clone(), claim_token)],
                            orch.id(),
                            &mut metadata_failures,
                        );
                        metadata_failures.push(MetadataFailure {
                            record_id: Some(artifact.record_id.clone()),
                            artifact_identity: Some(artifact.artifact_identity.clone()),
                            provider_reference: Some(artifact.reference.clone()),
                            orchestrator: orch.id().to_string(),
                            operation: "confirm-provider-absence",
                            error: error.to_string(),
                        });
                    }
                }
            }
        }
    }

    let mut deleted_images = Vec::new();
    let mut native_delete_failures = Vec::new();
    if !args.dry_run {
        for target in &to_delete {
            let mut claims = Vec::new();
            let mut claim_failed = false;
            if let Some(registry) = registry {
                for artifact in &target.artifacts {
                    match registry
                        .claim_if_not_in_use(&artifact.record_id, &artifact.artifact_identity)
                    {
                        Ok(Some(token)) => claims.push((artifact.clone(), token)),
                        Ok(None) => {
                            claim_failed = true;
                            metadata_failures.push(MetadataFailure {
                                record_id: Some(artifact.record_id.clone()),
                                artifact_identity: Some(artifact.artifact_identity.clone()),
                                provider_reference: Some(artifact.reference.clone()),
                                orchestrator: target.orch.id().to_string(),
                                operation: "claim-before-native-delete",
                                error: "record became in use or changed before native deletion"
                                    .to_string(),
                            });
                            break;
                        }
                        Err(error) => {
                            claim_failed = true;
                            metadata_failures.push(MetadataFailure {
                                record_id: Some(artifact.record_id.clone()),
                                artifact_identity: Some(artifact.artifact_identity.clone()),
                                provider_reference: Some(artifact.reference.clone()),
                                orchestrator: target.orch.id().to_string(),
                                operation: "claim-before-native-delete",
                                error: format!("{error:#}"),
                            });
                            break;
                        }
                    }
                }
                if claim_failed {
                    restore_claims(registry, &claims, target.orch.id(), &mut metadata_failures);
                    continue;
                }
            }

            match target.orch.image_exists(&target.image) {
                Ok(true) => {}
                Ok(false) | Err(VmError::NotFound(_)) => {
                    if let Some(registry) = registry {
                        for artifact in finalize_claims(
                            registry,
                            &claims,
                            target.orch.id(),
                            "finalize-native-image-absence",
                            &mut metadata_failures,
                        ) {
                            metadata_residue_removed.push((artifact, target.orch.id().to_string()));
                        }
                    }
                    continue;
                }
                Err(error) => {
                    if let Some(registry) = registry {
                        restore_claims(registry, &claims, target.orch.id(), &mut metadata_failures);
                    }
                    metadata_failures.push(MetadataFailure {
                        record_id: None,
                        artifact_identity: None,
                        provider_reference: Some(target.image.clone()),
                        orchestrator: target.orch.id().to_string(),
                        operation: "confirm-native-image-before-delete",
                        error: error.to_string(),
                    });
                    continue;
                }
            }

            match target.orch.delete_image(&target.image) {
                Ok(()) => {
                    deleted_images.push((
                        target.image.clone(),
                        target.label.clone(),
                        target.orch.id().to_string(),
                    ));
                    if let Some(registry) = registry {
                        for artifact in finalize_claims(
                            registry,
                            &claims,
                            target.orch.id(),
                            "finalize-metadata-after-native-delete",
                            &mut metadata_failures,
                        ) {
                            metadata_records_removed.push((artifact, target.orch.id().to_string()));
                        }
                    }
                }
                Err(error) => {
                    if let Some(registry) = registry {
                        restore_claims(registry, &claims, target.orch.id(), &mut metadata_failures);
                    }
                    native_delete_failures.push((
                        target.image.clone(),
                        target.label.clone(),
                        target.orch.id().to_string(),
                        error.to_string(),
                    ));
                }
            }
        }
    }

    if json {
        let mut candidates = to_delete
            .iter()
            .map(|target| {
                let metadata_records = target
                    .artifacts
                    .iter()
                    .map(|artifact| {
                        metadata_artifact_json("native-image", artifact, target.orch.id())
                    })
                    .collect::<Vec<_>>();
                serde_json::json!({
                    "kind": "image",
                    "image": target.image.as_str(),
                    "label": target.label.as_str(),
                    "orchestrator": target.orch.id(),
                    "metadata_records": metadata_records,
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
        candidates.extend(metadata_residue.iter().map(|(artifact, orch)| {
            metadata_artifact_json("metadata-residue", artifact, orch.id())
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
        deleted.extend(deleted_images.iter().map(|(image, label, orchestrator)| {
            serde_json::json!({
                "kind": "image",
                "image": image,
                "label": label,
                "orchestrator": orchestrator,
            })
        }));
        deleted.extend(
            metadata_residue_removed.iter().map(|(artifact, orchestrator)| {
                metadata_artifact_json("metadata-residue", artifact, orchestrator)
            }),
        );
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
        failures.extend(native_delete_failures.iter().map(
            |(image, label, orchestrator, error)| {
                serde_json::json!({
                    "kind": "image",
                    "image": image,
                    "label": label,
                    "orchestrator": orchestrator,
                    "error": error,
                })
            },
        ));
        let metadata_failures_json = metadata_failures
            .iter()
            .map(|failure| {
                serde_json::json!({
                    "kind": "metadata-residue",
                    "record_id": failure.record_id,
                    "artifact_identity": failure.artifact_identity,
                    "provider_reference": failure.provider_reference,
                    "orchestrator": failure.orchestrator,
                    "operation": failure.operation,
                    "error": failure.error,
                })
            })
            .collect::<Vec<_>>();
        failures.extend(metadata_failures_json.iter().cloned());
        let pruned_stopped_executors_json = pruned_stopped_executors
            .iter()
            .map(|(vm_id, name, kind, image, orchestrator)| {
                serde_json::json!({
                    "vm_id": vm_id,
                    "name": name,
                    "kind": kind,
                    "image": image,
                    "orchestrator": orchestrator,
                })
            })
            .collect::<Vec<_>>();
        let stopped_executor_failures_json = stopped_executor_failures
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
        let metadata_residue_removed_json = metadata_residue_removed
            .iter()
            .map(|(artifact, orchestrator)| {
                metadata_artifact_json("metadata-residue", artifact, orchestrator)
            })
            .collect::<Vec<_>>();
        let metadata_records_removed_json = metadata_records_removed
            .iter()
            .map(|(artifact, orchestrator)| {
                metadata_artifact_json("native-image", artifact, orchestrator)
            })
            .collect::<Vec<_>>();
        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "command": "ah vm gc",
            "dry_run": args.dry_run,
            "keep": args.keep,
            "older_than": args.older_than,
            "prune_stopped_executors": args.prune_stopped_executors,
            "candidate_count": candidates.len(),
            "image_candidate_count": image_candidate_count,
            "image_store_residue_candidate_count": image_store_residue.len(),
            "metadata_residue_candidate_count": metadata_residue.len(),
            "candidates": candidates,
            "stopped_executor_candidate_count": stopped_executor_candidates.len(),
            "stopped_executor_candidates": stopped_executor_candidates,
            "pruned_stopped_executor_count": pruned_stopped_executors_json.len(),
            "pruned_stopped_executors": pruned_stopped_executors_json,
            "stopped_executor_failure_count": stopped_executor_failures_json.len(),
            "stopped_executor_failures": stopped_executor_failures_json,
            "deleted_count": deleted.len(),
            "image_store_residue_removed_count": removed_image_store_residue.len(),
            "metadata_residue_removed_count": metadata_residue_removed_json.len(),
            "metadata_residue_removed": metadata_residue_removed_json,
            "metadata_record_removed_count": metadata_records_removed_json.len(),
            "metadata_records_removed": metadata_records_removed_json,
            "deleted": deleted,
            "failure_count": failures.len(),
            "failures": failures,
            "metadata_residue_failure_count": metadata_failures_json.len(),
            "metadata_residue_failures": metadata_failures_json,
            "timestamp_skipped_backends": older_than_skipped_backends,
        }))? + "\n");
    }

    let has_gc_work = !to_delete.is_empty()
        || !stopped_executor_targets.is_empty()
        || !stopped_executor_failures.is_empty()
        || !image_store_residue.is_empty()
        || !image_store_reconcile_failures.is_empty()
        || !metadata_residue.is_empty()
        || !metadata_failures.is_empty();
    if !has_gc_work {
        out.push_str("Nothing to GC.\n");
    } else if args.dry_run {
        out.push_str("Would delete:\n");
        for target in &to_delete {
            out.push_str(&format!("  {} ({})\n", target.label, target.orch.id()));
            for artifact in &target.artifacts {
                out.push_str(&format!(
                    "    metadata {} ({}, {})\n",
                    artifact.record_id, artifact.artifact_identity, artifact.reference
                ));
            }
        }
        for target in &image_store_residue {
            out.push_str(&format!(
                "  interrupted image operation {} ({})\n",
                target.path.display(),
                target.orch.id()
            ));
        }
        for (artifact, orch) in &metadata_residue {
            out.push_str(&format!(
                "  metadata residue {} ({}, {}, {})\n",
                artifact.record_id,
                artifact.artifact_identity,
                artifact.reference,
                orch.id()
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
        for failure in &metadata_failures {
            out.push_str(&format!(
                "  Failed to inspect metadata residue {} on {}: {}\n",
                failure.record_id.as_deref().unwrap_or("<inventory>"),
                failure.orchestrator,
                failure.error
            ));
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
        for (artifact, orchestrator) in &metadata_residue_removed {
            out.push_str(&format!(
                "Removed metadata residue {} ({}, {}, {}).\n",
                artifact.record_id, artifact.artifact_identity, artifact.reference, orchestrator
            ));
        }
        for (vm_id, name, kind, _, orchestrator) in &pruned_stopped_executors {
            out.push_str(&format!(
                "Deleted stopped {kind} {name} ({vm_id}, {orchestrator}).\n"
            ));
        }
        for failure in &stopped_executor_failures {
            out.push_str(&format!(
                "Failed to inspect stopped executor on {}: {}\n",
                failure.orchestrator, failure.error
            ));
        }
        for (_, label, orchestrator) in &deleted_images {
            out.push_str(&format!("Deleted {label} ({orchestrator}).\n"));
        }
        for (artifact, orchestrator) in &metadata_records_removed {
            out.push_str(&format!(
                "Removed native-image metadata {} ({}, {}, {}).\n",
                artifact.record_id, artifact.artifact_identity, artifact.reference, orchestrator
            ));
        }
        for (_, label, orchestrator, error) in &native_delete_failures {
            out.push_str(&format!(
                "Failed to delete {label} ({orchestrator}): {error}\n"
            ));
        }
        for failure in &metadata_failures {
            out.push_str(&format!(
                "Failed metadata operation {} for {} on {}: {}\n",
                failure.operation,
                failure.record_id.as_deref().unwrap_or("<inventory>"),
                failure.orchestrator,
                failure.error
            ));
        }
    }
    if has_gc_work {
        out.push_str(&format!(
            "Summary: image candidates={}, metadata residue candidates={}, images deleted={}, metadata residue removed={}, native-image metadata removed={}, failures={}.\n",
            to_delete.len(),
            metadata_residue.len(),
            deleted_images.len(),
            metadata_residue_removed.len(),
            metadata_records_removed.len(),
            image_store_reconcile_failures.len()
                + stopped_executor_failures.len()
                + native_delete_failures.len()
                + metadata_failures.len(),
        ));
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

#[derive(Clone, Debug, serde::Serialize)]
struct VmInspectLineageEntry {
    layer: u8,
    artifact_identity: String,
    provider: String,
    reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_source_commit: Option<String>,
}

#[derive(Clone, Debug)]
struct VmInspectCatalogMetadata {
    catalog_record_id: String,
    layer: u8,
    artifact: StartingPointArtifact,
    recipe_name: Option<String>,
    recipe_toml: Option<String>,
    base_lineage: Vec<VmInspectLineageEntry>,
}

fn active_starting_point_records_blocking() -> Result<Vec<StartingPointRecord>> {
    let handle = std::thread::Builder::new()
        .name("ah-vm-inspect-catalog".to_string())
        .spawn(|| -> Result<Vec<StartingPointRecord>> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build VM inspect catalog runtime")?;
            runtime.block_on(async {
                let db = open_starting_point_database().await?;
                let tenant = TenantContext::default();
                StartingPointStore::new(db.pool(), &tenant)
                    .list_all()
                    .await
                    .context("list active starting-point artifacts for VM inspection")
            })
        })
        .context("spawn VM inspect catalog thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("VM inspect catalog thread panicked"))?
}

fn record_mentions_image(record: &StartingPointRecord, image: &str) -> bool {
    let indexed_reference = record
        .provider_artifact_ref_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProviderNativeArtifactRef>(json).ok())
        .map(|provider_ref| provider_ref.reference);
    let storage_reference = serde_json::from_str::<serde_json::Value>(&record.storage_json)
        .ok()
        .and_then(|storage| {
            storage
                .get("reference")
                .and_then(|reference| reference.as_str())
                .map(str::to_string)
        });
    let artifact_reference = record
        .artifact_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointArtifact>(json).ok())
        .map(|artifact| artifact.provider_native_artifact_ref.reference);
    indexed_reference.as_deref() == Some(image)
        || storage_reference.as_deref() == Some(image)
        || artifact_reference.as_deref() == Some(image)
}

fn record_mentions_artifact_identity(
    record: &StartingPointRecord,
    artifact_identity: &str,
) -> bool {
    let storage_identity = serde_json::from_str::<serde_json::Value>(&record.storage_json)
        .ok()
        .and_then(|storage| {
            storage
                .get("artifact_identity")
                .and_then(|identity| identity.as_str())
                .map(str::to_string)
        });
    let artifact_identity_from_json = record
        .artifact_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointArtifact>(json).ok())
        .map(|artifact| artifact.id.as_str().to_string());
    record.artifact_identity.as_deref() == Some(artifact_identity)
        || storage_identity.as_deref() == Some(artifact_identity)
        || artifact_identity_from_json.as_deref() == Some(artifact_identity)
}

fn provider_matches_orchestrator(provider: &str, orchestrator: &str) -> bool {
    provider == orchestrator || (provider == "oci" && orchestrator == "docker")
}

fn validated_image_artifact(record: &StartingPointRecord) -> Result<(u8, StartingPointArtifact)> {
    let layer = starting_point_record_layer(record).with_context(|| {
        format!(
            "starting-point record {} has no valid image layer",
            record.id
        )
    })?;
    let backing = record
        .parse_persisted_backing()
        .with_context(|| format!("validate starting-point record {}", record.id))?;
    let PersistedStartingPointBacking::ImageArtifact { artifact } = backing else {
        bail!("starting-point record {} is not image-backed", record.id);
    };
    validate_image_artifact_layer(record, layer, &artifact)?;
    Ok((layer, *artifact))
}

fn vm_gc_selected_backend_hints(
    record: &StartingPointRecord,
    selected_backend_ids: &BTreeSet<&'static str>,
) -> Vec<&'static str> {
    let artifact = record
        .artifact_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointArtifact>(json).ok());
    let indexed_kind = match record.artifact_kind.as_deref() {
        Some("filesystem-snapshot") => Some(StartingPointArtifactKind::FilesystemSnapshot),
        Some("cloud-vm-image") => Some(StartingPointArtifactKind::CloudVmImage),
        Some("oci-image") => Some(StartingPointArtifactKind::OciImage),
        Some("local-vm-image") => Some(StartingPointArtifactKind::LocalVmImage),
        _ => None,
    };
    let storage = serde_json::from_str::<serde_json::Value>(&record.storage_json).ok();
    let storage_declares_image = storage.as_ref().is_some_and(|value| {
        value.get("type").and_then(serde_json::Value::as_str) == Some("image-artifact")
    });
    let kinds = artifact.as_ref().map(|artifact| artifact.kind).into_iter().chain(indexed_kind);
    let mut has_local_image_kind = false;
    let mut has_oci_image_kind = false;
    let mut has_nonlocal_kind = false;
    for kind in kinds {
        match kind {
            StartingPointArtifactKind::LocalVmImage => has_local_image_kind = true,
            StartingPointArtifactKind::OciImage => has_oci_image_kind = true,
            StartingPointArtifactKind::FilesystemSnapshot
            | StartingPointArtifactKind::CloudVmImage => has_nonlocal_kind = true,
        }
    }
    let indexed_provider = record
        .provider_artifact_ref_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProviderNativeArtifactRef>(json).ok())
        .map(|reference| reference.provider);
    let storage_provider = storage
        .as_ref()
        .filter(|_| storage_declares_image)
        .and_then(|value| value.get("provider").and_then(serde_json::Value::as_str))
        .map(str::to_owned);
    let indexed_environment = record
        .execution_environment_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointExecutionEnvironment>(json).ok());

    // Validation failures must fence every selected backend identified by any
    // persisted ownership projection. Do not classify the record as a
    // non-image before collecting these projections: its kind and storage may
    // be the corrupt fields while an indexed provider still names its owner.
    let providers = artifact
        .as_ref()
        .map(|artifact| artifact.provider_native_artifact_ref.provider.as_str())
        .into_iter()
        .chain(indexed_provider.as_deref())
        .chain(storage_provider.as_deref())
        .filter(|provider| !provider.is_empty())
        .collect::<BTreeSet<_>>();
    let environments = artifact
        .as_ref()
        .map(|artifact| &artifact.execution_environment)
        .into_iter()
        .chain(indexed_environment.as_ref())
        .collect::<Vec<_>>();
    let mut backends = BTreeSet::new();
    if has_oci_image_kind || providers.contains("oci") {
        backends.extend(selected_backend_ids.get("docker").copied());
    }
    for provider in &providers {
        if let Some(selected) = selected_backend_ids.get(*provider) {
            backends.insert(*selected);
        }
    }
    for environment in &environments {
        match environment.kind {
            StartingPointExecutionEnvironmentKind::LocalVm => {
                if let Some(selected) = selected_backend_ids.get(environment.name.as_str()) {
                    backends.insert(*selected);
                }
            }
            StartingPointExecutionEnvironmentKind::Devcontainer if environment.name == "docker" => {
                backends.extend(selected_backend_ids.get("docker").copied());
            }
            _ => {}
        }
    }
    let has_named_environment = environments.iter().any(|environment| !environment.name.is_empty());
    if has_local_image_kind && providers.is_empty() && !has_named_environment {
        backends
            .extend(selected_backend_ids.iter().copied().filter(|backend| *backend != "docker"));
    }
    if backends.is_empty()
        && storage_declares_image
        && !has_nonlocal_kind
        && providers.is_empty()
        && !has_named_environment
    {
        backends.extend(selected_backend_ids.iter().copied());
    }
    backends.into_iter().collect()
}

fn required_unpadded_metadata<'a>(
    artifact: &'a StartingPointArtifact,
    key: &str,
) -> Result<&'a str> {
    let value = artifact
        .provider_native_artifact_ref
        .metadata
        .get(key)
        .with_context(|| format!("artifact {} has no {key:?} metadata", artifact.id))?;
    validate_inspect_selector(artifact, key, value)?;
    Ok(value)
}

fn validate_inspect_selector(
    artifact: &StartingPointArtifact,
    field: &str,
    value: &str,
) -> Result<()> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > MAX_INSPECT_SELECTOR_BYTES
        || value.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        bail!(
            "artifact {} has invalid {field:?}: values must be non-empty, unpadded, single-line, and at most {} bytes",
            artifact.id,
            MAX_INSPECT_SELECTOR_BYTES
        );
    }
    Ok(())
}

fn validate_image_artifact_layer(
    record: &StartingPointRecord,
    layer: u8,
    artifact: &StartingPointArtifact,
) -> Result<()> {
    for (field, value) in [
        (
            "provider",
            artifact.provider_native_artifact_ref.provider.as_str(),
        ),
        (
            "provider reference",
            artifact.provider_native_artifact_ref.reference.as_str(),
        ),
        (
            "resolved source commit",
            artifact.resolved_source_commit.as_str(),
        ),
        (
            "execution environment name",
            artifact.execution_environment.name.as_str(),
        ),
        ("architecture OS", artifact.architecture.os.as_str()),
        ("architecture", artifact.architecture.arch.as_str()),
    ] {
        validate_inspect_selector(artifact, field, value)?;
    }
    if let Some(source_ref) = artifact.source_ref.as_deref() {
        validate_inspect_selector(artifact, "source ref", source_ref)?;
    }
    if let Some(variant) = artifact.architecture.variant.as_deref() {
        validate_inspect_selector(artifact, "architecture variant", variant)?;
    }
    if let Some(cache_key) = artifact.recipe_cache_key.as_deref() {
        validate_inspect_selector(artifact, "recipe cache key", cache_key)?;
    } else {
        bail!("image artifact {} has no recipe cache key", artifact.id);
    }

    let declared_layer = required_unpadded_metadata(artifact, "layer")?;
    if declared_layer != layer.to_string() {
        bail!(
            "starting-point record {} stores Layer-{layer} ownership but artifact {} declares layer {declared_layer:?}",
            record.id,
            artifact.id
        );
    }

    let expected_kind = match artifact.execution_environment.kind {
        StartingPointExecutionEnvironmentKind::Devcontainer => StartingPointArtifactKind::OciImage,
        StartingPointExecutionEnvironmentKind::LocalVm => StartingPointArtifactKind::LocalVmImage,
        StartingPointExecutionEnvironmentKind::CloudVm => StartingPointArtifactKind::CloudVmImage,
        other => bail!(
            "image artifact {} uses incompatible execution environment kind {other:?}",
            artifact.id
        ),
    };
    if artifact.kind != expected_kind {
        bail!(
            "image artifact {} kind {:?} conflicts with execution environment kind {:?}",
            artifact.id,
            artifact.kind,
            artifact.execution_environment.kind
        );
    }
    match layer {
        3 => {
            let parent_identity = artifact.parent_layer.as_ref().with_context(|| {
                format!(
                    "Layer-3 artifact {} has no Layer-2 parent identity",
                    artifact.id
                )
            })?;
            let parent_reference = required_unpadded_metadata(artifact, "parent_base_image")?;
            let parent_digest = required_unpadded_metadata(artifact, "parent_base_image_digest")?;
            let parent_ref = ProviderNativeArtifactRef {
                provider: artifact.provider_native_artifact_ref.provider.clone(),
                reference: parent_reference.to_string(),
                metadata: BTreeMap::from([
                    ("digest".to_string(), parent_digest.to_string()),
                    ("layer".to_string(), "2".to_string()),
                ]),
            };
            let expected_parent =
                StartingPointArtifact::compute_identity(StartingPointArtifactIdentityInput {
                    kind: artifact.kind,
                    parent_layer: None,
                    recipe_cache_key: None,
                    source_materialization: StartingPointSourceMaterialization::FullCheckout,
                    resolved_source_commit: parent_digest,
                    source_ref: None,
                    execution_environment: &artifact.execution_environment,
                    architecture: &artifact.architecture,
                    provider_native_artifact_ref: &parent_ref,
                });
            if parent_identity != &expected_parent {
                bail!(
                    "Layer-3 artifact {} names Layer-2 parent {}, but its base reference and digest derive {}",
                    artifact.id,
                    parent_identity,
                    expected_parent
                );
            }
        }
        4 => {
            let parent_identity = artifact.parent_layer.as_ref().with_context(|| {
                format!("Layer-4 artifact {} has no parent identity", artifact.id)
            })?;
            let metadata_parent = required_unpadded_metadata(artifact, "parent_artifact_identity")?;
            if metadata_parent != parent_identity.as_str() {
                bail!(
                    "Layer-4 artifact {} has inconsistent parent metadata {metadata_parent:?}",
                    artifact.id
                );
            }
            let mode = required_unpadded_metadata(artifact, "mode")?;
            let expected_record_kind = match mode {
                "clean" => "clean-build",
                "dirty" => "dirty",
                other => bail!(
                    "Layer-4 artifact {} has invalid mode {other:?}",
                    artifact.id
                ),
            };
            if record.kind != expected_record_kind {
                bail!(
                    "Layer-4 artifact {} mode {mode:?} conflicts with record kind {:?}",
                    artifact.id,
                    record.kind
                );
            }
        }
        other => bail!(
            "image artifact {} has unsupported layer {other}",
            artifact.id
        ),
    }
    Ok(())
}

fn recipe_provenance(artifact: &StartingPointArtifact) -> Result<(Option<String>, Option<String>)> {
    let metadata = &artifact.provider_native_artifact_ref.metadata;
    let mut recipe_name = metadata.get("recipe_name").cloned();
    if let Some(recipe_name) = recipe_name.as_deref() {
        validate_inspect_selector(artifact, "recipe name", recipe_name)?;
    }
    let recipe_toml = metadata.get(RECIPE_TOML_METADATA_KEY).cloned();
    if let Some(recipe_toml) = recipe_toml.as_deref() {
        if recipe_toml.len() > MAX_PERSISTED_RECIPE_TOML_BYTES {
            bail!(
                "persisted recipe provenance is {} bytes; limit is {} bytes",
                recipe_toml.len(),
                MAX_PERSISTED_RECIPE_TOML_BYTES
            );
        }
        let parsed = Recipe::from_str(recipe_toml).context("parse persisted recipe provenance")?;
        if let Some(recipe_name) = recipe_name.as_deref() {
            if parsed.recipe.name != recipe_name {
                bail!(
                    "persisted recipe provenance names recipe {:?}, but its TOML declares {:?}",
                    recipe_name,
                    parsed.recipe.name
                );
            }
        } else {
            validate_inspect_selector(artifact, "recipe name", &parsed.recipe.name)?;
            recipe_name = Some(parsed.recipe.name);
        }
    }
    Ok((recipe_name, recipe_toml))
}

fn validate_and_inherit_recipe_provenance(
    artifact: &StartingPointArtifact,
    recipe_name: &mut Option<String>,
    recipe_toml: &mut Option<String>,
) -> Result<()> {
    let (candidate_name, candidate_toml) = recipe_provenance(artifact)?;
    match (recipe_name.as_deref(), candidate_name.as_deref()) {
        (Some(current), Some(candidate)) if current != candidate => {
            bail!(
                "artifact lineage has conflicting recipe-name provenance at ancestor {}",
                artifact.id
            );
        }
        (None, Some(_)) => *recipe_name = candidate_name,
        _ => {}
    }
    match (recipe_toml.as_deref(), candidate_toml.as_deref()) {
        (Some(current), Some(candidate)) if current != candidate => {
            bail!(
                "artifact lineage has conflicting recipe-TOML provenance at ancestor {}",
                artifact.id
            );
        }
        (None, Some(_)) => *recipe_toml = candidate_toml,
        _ => {}
    }
    Ok(())
}

fn validate_parent_artifact_continuity(
    child: &StartingPointArtifact,
    parent_layer: u8,
    parent: &StartingPointArtifact,
) -> Result<()> {
    if !matches!(parent_layer, 3 | 4) {
        bail!(
            "Layer-4 artifact {} points to unsupported Layer-{parent_layer} parent {}",
            child.id,
            parent.id
        );
    }
    if child.kind != parent.kind {
        bail!(
            "artifact lineage changes kind from {:?} to {:?} between {} and {}",
            child.kind,
            parent.kind,
            child.id,
            parent.id
        );
    }
    if child.execution_environment != parent.execution_environment {
        bail!(
            "artifact lineage changes execution environment between {} and {}",
            child.id,
            parent.id
        );
    }
    if child.architecture != parent.architecture {
        bail!(
            "artifact lineage changes architecture between {} and {}",
            child.id,
            parent.id
        );
    }
    if child.provider_native_artifact_ref.provider != parent.provider_native_artifact_ref.provider {
        bail!(
            "artifact lineage changes provider from {:?} to {:?} between {} and {}",
            child.provider_native_artifact_ref.provider,
            parent.provider_native_artifact_ref.provider,
            child.id,
            parent.id
        );
    }
    Ok(())
}

fn inspect_lineage_entry(layer: u8, artifact: &StartingPointArtifact) -> VmInspectLineageEntry {
    VmInspectLineageEntry {
        layer,
        artifact_identity: artifact.id.as_str().to_string(),
        provider: artifact.provider_native_artifact_ref.provider.clone(),
        reference: artifact.provider_native_artifact_ref.reference.clone(),
        digest: None,
        cache_key: artifact.recipe_cache_key.clone(),
        resolved_source_commit: Some(artifact.resolved_source_commit.clone()),
    }
}

fn inspect_catalog_metadata(
    records: &[StartingPointRecord],
    image: &str,
    orchestrator: &str,
) -> Result<Option<VmInspectCatalogMetadata>> {
    let mut matches = Vec::new();
    for record in records.iter().filter(|record| record_mentions_image(record, image)) {
        let (layer, artifact) = validated_image_artifact(record)?;
        let provider_ref = &artifact.provider_native_artifact_ref;
        if provider_ref.reference == image
            && provider_matches_orchestrator(&provider_ref.provider, orchestrator)
        {
            matches.push((record, layer, artifact));
        }
    }

    if matches.is_empty() {
        return Ok(None);
    }
    if matches.len() != 1 {
        bail!(
            "image {image:?} has {} active provenance records for backend {orchestrator:?}; exactly one is required even when records repeat an artifact identity",
            matches.len()
        );
    }

    let (record, mut layer, mut artifact) = matches.remove(0);
    let catalog_record_id = record.id.clone();
    let selected_layer = layer;
    let selected_artifact = artifact.clone();
    if selected_artifact.execution_environment.name != orchestrator {
        bail!(
            "image {image:?} belongs to backend {orchestrator:?}, but catalog artifact {} targets execution environment {:?}",
            selected_artifact.id,
            selected_artifact.execution_environment.name
        );
    }
    let (recipe_name, recipe_toml) = recipe_provenance(&artifact)?;
    // Ancestor provenance is validated and compared for ambiguity, but it is
    // never substituted for metadata missing from the selected image.
    let mut lineage_recipe_name = recipe_name.clone();
    let mut lineage_recipe_toml = recipe_toml.clone();
    let mut base_lineage = Vec::new();
    let mut seen = BTreeSet::from([artifact.id.as_str().to_string()]);

    loop {
        match layer {
            4 => {
                let parent_identity = artifact.parent_layer.as_ref().with_context(|| {
                    format!("Layer-4 artifact {} has no parent identity", artifact.id)
                })?;
                if !seen.insert(parent_identity.as_str().to_string()) {
                    bail!("artifact lineage contains a cycle at {parent_identity}");
                }
                let parent_records = records
                    .iter()
                    .filter(|candidate| {
                        record_mentions_artifact_identity(candidate, parent_identity.as_str())
                    })
                    .collect::<Vec<_>>();
                if parent_records.len() != 1 {
                    bail!(
                        "artifact {} requires exactly one active parent record {}, found {}",
                        artifact.id,
                        parent_identity,
                        parent_records.len()
                    );
                }
                let (parent_layer, parent_artifact) = validated_image_artifact(parent_records[0])?;
                if !provider_matches_orchestrator(
                    &parent_artifact.provider_native_artifact_ref.provider,
                    orchestrator,
                ) {
                    bail!(
                        "artifact {} crosses from backend {orchestrator:?} into incompatible parent provider {:?}",
                        artifact.id,
                        parent_artifact.provider_native_artifact_ref.provider
                    );
                }
                validate_parent_artifact_continuity(&artifact, parent_layer, &parent_artifact)?;
                validate_and_inherit_recipe_provenance(
                    &parent_artifact,
                    &mut lineage_recipe_name,
                    &mut lineage_recipe_toml,
                )?;
                base_lineage.push(inspect_lineage_entry(parent_layer, &parent_artifact));
                layer = parent_layer;
                artifact = parent_artifact;
            }
            3 => {
                let parent_identity = artifact.parent_layer.as_ref().with_context(|| {
                    format!(
                        "Layer-3 artifact {} has no Layer-2 parent identity",
                        artifact.id
                    )
                })?;
                let metadata = &artifact.provider_native_artifact_ref.metadata;
                let reference = metadata.get("parent_base_image").cloned().with_context(|| {
                    format!("Layer-3 artifact {} has no parent base image", artifact.id)
                })?;
                let digest =
                    metadata.get("parent_base_image_digest").cloned().with_context(|| {
                        format!("Layer-3 artifact {} has no parent base digest", artifact.id)
                    })?;
                base_lineage.push(VmInspectLineageEntry {
                    layer: 2,
                    artifact_identity: parent_identity.as_str().to_string(),
                    provider: artifact.provider_native_artifact_ref.provider.clone(),
                    reference,
                    digest: Some(digest),
                    cache_key: None,
                    resolved_source_commit: None,
                });
                break;
            }
            other => bail!(
                "image artifact {} has unsupported layer {other}",
                artifact.id
            ),
        }
    }

    Ok(Some(VmInspectCatalogMetadata {
        catalog_record_id,
        layer: selected_layer,
        artifact: selected_artifact,
        recipe_name,
        recipe_toml,
        base_lineage,
    }))
}

fn execution_environment_kind_json(kind: StartingPointExecutionEnvironmentKind) -> Result<String> {
    let value = serde_json::to_value(kind)?;
    value
        .as_str()
        .map(str::to_string)
        .context("execution environment kind did not serialize as a string")
}

/// Implementation of `ah vm inspect`.
pub fn run_vm_inspect(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmInspectArgs,
    json: bool,
) -> Result<String> {
    let mut found = None;
    for orch in orchestrators {
        match orch.image_digest(&args.image) {
            Ok(digest) => {
                found = Some((*orch, digest));
                break;
            }
            Err(VmError::NotFound(_)) => continue,
            Err(VmError::NotAvailable(_)) => {
                let image_exists = orch
                    .list_images()
                    .with_context(|| format!("list images through backend {}", orch.id()))?
                    .iter()
                    .any(|image| image == &args.image);
                if image_exists {
                    bail!(
                        "backend {} owns image {:?} but cannot provide the integrity digest required by `ah vm inspect`",
                        orch.id(),
                        args.image
                    );
                }
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "inspect image {:?} through backend {}",
                        args.image,
                        orch.id()
                    )
                });
            }
        }
    }

    let Some((orchestrator, digest)) = found else {
        if args.recipe || args.cache_key {
            bail!(
                "image {:?} not found in any orchestrator's image store",
                args.image
            );
        }
        if json {
            return Ok(serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": 1,
                "found": false,
                "image": args.image,
                "backend": serde_json::Value::Null,
                "digest": serde_json::Value::Null,
                "metadata_source": serde_json::Value::Null,
                "artifact": serde_json::Value::Null,
                "base_lineage": [],
            }))? + "\n");
        }
        return Ok(format!(
            "image '{}' not found in any orchestrator's image store\n",
            args.image
        ));
    };

    let records = active_starting_point_records_blocking()?;
    let metadata = inspect_catalog_metadata(&records, &args.image, orchestrator.id())?;

    if args.recipe {
        let recipe_toml = metadata
            .as_ref()
            .and_then(|metadata| metadata.recipe_toml.as_deref())
            .with_context(|| {
                format!(
                    "image {:?} has no persisted recipe TOML provenance; rebuild or re-import it with a current Agent Harbor release",
                    args.image
                )
            })?;
        if json {
            return Ok(serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": 1,
                "found": true,
                "image": args.image,
                "backend": orchestrator.id(),
                "projection": "recipe",
                "recipe_toml": recipe_toml,
            }))? + "\n");
        }
        return Ok(recipe_toml.to_string());
    }

    if args.cache_key {
        let cache_key = metadata
            .as_ref()
            .and_then(|metadata| metadata.artifact.recipe_cache_key.as_deref())
            .with_context(|| format!("image {:?} has no persisted recipe cache key", args.image))?;
        if json {
            return Ok(serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": 1,
                "found": true,
                "image": args.image,
                "backend": orchestrator.id(),
                "projection": "cache-key",
                "cache_key": cache_key,
            }))? + "\n");
        }
        return Ok(format!("{cache_key}\n"));
    }

    if json {
        let artifact = metadata.as_ref().map(|metadata| {
            serde_json::json!({
                "catalog_record_id": &metadata.catalog_record_id,
                "artifact_identity": metadata.artifact.id.as_str(),
                "layer": metadata.layer,
                "kind": metadata.artifact.kind.as_str(),
                "recipe_name": metadata.recipe_name.as_deref(),
                "cache_key": metadata.artifact.recipe_cache_key.as_deref(),
                "resolved_source_commit": &metadata.artifact.resolved_source_commit,
                "source_ref": metadata.artifact.source_ref.as_deref(),
                "execution_environment": &metadata.artifact.execution_environment,
                "architecture": &metadata.artifact.architecture,
                "provider": &metadata.artifact.provider_native_artifact_ref.provider,
                "provider_reference": &metadata.artifact.provider_native_artifact_ref.reference,
            })
        });
        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "found": true,
            "image": args.image,
            "backend": orchestrator.id(),
            "digest": digest,
            "metadata_source": metadata.as_ref().map(|_| "local-cache-index"),
            "artifact": artifact,
            "base_lineage": metadata
                .as_ref()
                .map(|metadata| metadata.base_lineage.as_slice())
                .unwrap_or_default(),
        }))? + "\n");
    }

    let mut out = String::new();
    out.push_str(&format!("image:    {}\n", args.image));
    out.push_str(&format!("backend:  {}\n", orchestrator.id()));
    out.push_str(&format!("digest:   {digest}\n"));
    let Some(metadata) = metadata else {
        out.push_str("metadata: unavailable (image is not in the local starting-point catalog)\n");
        return Ok(out);
    };
    let environment_kind =
        execution_environment_kind_json(metadata.artifact.execution_environment.kind)?;
    out.push_str("metadata: local-cache-index\n");
    out.push_str(&format!("artifact: {}\n", metadata.artifact.id));
    out.push_str(&format!("layer:    {}\n", metadata.layer));
    out.push_str(&format!("kind:     {}\n", metadata.artifact.kind.as_str()));
    if let Some(recipe_name) = metadata.recipe_name.as_deref() {
        out.push_str(&format!("recipe:   {recipe_name}\n"));
    }
    if let Some(cache_key) = metadata.artifact.recipe_cache_key.as_deref() {
        out.push_str(&format!("cache:    {cache_key}\n"));
    }
    out.push_str(&format!(
        "source:   {}{}\n",
        metadata.artifact.resolved_source_commit,
        metadata
            .artifact
            .source_ref
            .as_deref()
            .map(|source_ref| format!(" ({source_ref})"))
            .unwrap_or_default()
    ));
    out.push_str(&format!(
        "target:   {environment_kind}/{} {}/{}\n",
        metadata.artifact.execution_environment.name,
        metadata.artifact.architecture.os,
        metadata.artifact.architecture.arch
    ));
    out.push_str("base lineage:\n");
    for entry in &metadata.base_lineage {
        out.push_str(&format!(
            "  layer {}: {} ({})\n",
            entry.layer, entry.reference, entry.artifact_identity
        ));
        if let Some(digest) = entry.digest.as_deref() {
            out.push_str(&format!("    digest: {digest}\n"));
        }
        if let Some(cache_key) = entry.cache_key.as_deref() {
            out.push_str(&format!("    cache:  {cache_key}\n"));
        }
    }
    Ok(out)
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
        .reliable_output()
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
        .reliable_output()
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
    run_vm_import_with_format(orch, args, false)
}

/// Implementation of `ah vm import` with explicit output formatting.
pub fn run_vm_import_with_format<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmImportArgs,
    json: bool,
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
            if args.replace {
                bail!(
                    "ah vm import: backend '{}' cannot atomically replace an existing image; \
                     import under a unique name without `--replace`, then run \
                     `ah vm promote <unique-name> --to {}`",
                    orch.id(),
                    args.as_name
                );
            }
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
            format_vm_import_output(&args.path, &args.as_name, orch.id(), false, json)
        }
        other => match if args.replace {
            orch.import_image_replacing(&args.path, &args.as_name)
        } else {
            orch.import_image(&args.path, &args.as_name)
        } {
            Ok(alias) => format_vm_import_output(&args.path, &alias, other, args.replace, json),
            Err(error) if error.as_publication_durability_unknown().is_some() => bail!(
                "ah vm import: backend '{other}' atomically published a complete image as alias \
                 '{}', but crash durability is indeterminate; do not assume the previous alias \
                 remains or retry blindly: {error}",
                args.as_name
            ),
            Err(ah_vm::VmError::AlreadyExists(_)) => bail!(
                "ah vm import: image alias '{}' already exists in backend '{other}'; \
                 rerun with `--replace` to replace it atomically",
                args.as_name
            ),
            Err(ah_vm::VmError::NotAvailable(_)) if args.replace => bail!(
                "ah vm import: backend '{other}' does not support atomic image replacement; \
                 import the artifact under a unique name without `--replace`"
            ),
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

fn format_vm_import_output(
    source: &Path,
    alias: &str,
    backend: &str,
    replace: bool,
    json: bool,
) -> Result<String> {
    if json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&serde_json::json!({
                "action": "vm_import",
                "alias": alias,
                "backend": backend,
                "replace": replace,
                "source": source,
            }))?
        ));
    }

    let replacement_note = if replace {
        ", existing alias replaced atomically if present"
    } else {
        ""
    };
    Ok(format!(
        "Imported {} as '{}' (backend: {backend}{replacement_note})\n",
        source.display(),
        alias
    ))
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

    let recipe_bytes = read_validated_recipe_bytes(&recipe_path)?;
    let recipe =
        Recipe::from_str(std::str::from_utf8(&recipe_bytes).context("recipe is not UTF-8")?)
            .with_context(|| format!("parse recipe {}", recipe_path.display()))?;
    let recipe_root = recipe_root_for_path(&recipe_path);
    let ah_digest = ah_recipe_cache_identity();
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
            checkout_marker: None,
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
                    "AH_STARTING_POINT_CHECKOUT_MARKER_CARRIER": STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST,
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
    let artifact_store_enabled = layer4_artifact_store_enabled();

    let layer4_candidates = if args.rebuild || !artifact_store_enabled {
        Vec::new()
    } else {
        find_layer4_candidates_blocking(
            repo_url_aliases.clone(),
            artifact_kind,
            execution_environment.clone(),
            architecture.clone(),
            recipe.has_dependency_only_layer3(),
        )
        .context("query Layer-4 starting-point artifacts before cache selection")?
    };
    // A Layer-4 image inherits every Layer-3 input from its recorded ancestry.
    // Qualify that ancestry before selecting either an exact image or an
    // incremental parent; otherwise the derived image is stale at creation.
    let current_layer3_cache_key = if mode == "clean" && artifact_store_enabled && !args.rebuild {
        Some(
            layer3_project_cache_key(
                orch.as_ref(),
                &recipe,
                &recipe_bytes,
                &recipe_root,
                &ah_digest,
            )
            .context("compute current Layer-3 project image cache key before cache selection")?,
        )
    } else {
        None
    };
    let reusable_clean_layer4_candidates = layer4_candidates
        .iter()
        .filter(|candidate| candidate.record_kind == "clean-build")
        .filter(|candidate| {
            mode != "clean"
                || candidate
                    .layer3_lineage_identity
                    .as_ref()
                    .zip(current_layer3_cache_key.as_ref())
                    .is_some_and(|(lineage, current)| {
                        lineage.recipe_cache_key.as_str() == current.as_str()
                    })
        })
        .cloned()
        .collect::<Vec<_>>();
    let same_commit_clean_artifact_exists = mode == "clean"
        && layer4_candidates.iter().any(|candidate| {
            candidate.record_kind == "clean-build"
                && candidate.resolved_source_commit == resolved_commit
        });

    let clean_preflight_candidate = (mode == "clean")
        .then(|| {
            select_best_layer4_ancestor(
                &resolved_commit,
                &reusable_clean_layer4_candidates,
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

    // The Layer-4 key depends on the logical carrier destinations and the exact
    // Git source identity, not on nondeterministic bundle bytes. Plan those
    // carriers from the commit tree first so an exact clean hit never has to
    // enumerate or compress repository objects.
    let git_bundle_plan = plan_starting_point_git_bundles(&recipe_root, &resolved_commit)?;
    let mut starting_point_host_files = if mode == "clean" {
        git_bundle_plan.host_files()
    } else {
        materialize_starting_point_git_bundles(&git_bundle_plan)?
    };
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
            .filter(|candidate| {
                candidate
                    .layer3_lineage_identity
                    .as_ref()
                    .zip(current_layer3_cache_key.as_ref())
                    .is_some_and(|(lineage, current)| {
                        lineage.recipe_cache_key.as_str() == current.as_str()
                    })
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
                checkout_marker: Some(&git_bundle_plan.checkout_marker),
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

    if mode == "clean" {
        starting_point_host_files = materialize_starting_point_git_bundles(&git_bundle_plan)?;
    }

    let clean_layer4_candidates = reusable_clean_layer4_candidates
        .iter()
        .filter(|candidate| !stale_layer4_artifacts.contains(&candidate.artifact_identity))
        .cloned()
        .collect::<Vec<_>>();
    let same_commit_clean_artifact_unusable = same_commit_clean_artifact_exists;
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
        || !artifact_store_enabled
    {
        None
    } else {
        let layer3_cache_key = current_layer3_cache_key.clone().map(Ok).unwrap_or_else(|| {
            layer3_project_cache_key(
                orch.as_ref(),
                &recipe,
                &recipe_bytes,
                &recipe_root,
                &ah_digest,
            )
            .context("compute current Layer-3 project image cache key before cache selection")
        })?;
        match find_layer3_parent_blocking(
            repo_url_aliases.clone(),
            resolved_commit.clone(),
            layer3_cache_key,
            recipe.has_dependency_only_layer3(),
            artifact_kind,
            execution_environment.clone(),
            architecture.clone(),
        )
        .context("query Layer-3 project image artifacts before cache selection")?
        {
            Some(mut parent) => {
                parent.reason = "reused existing Layer-3 project image artifact".to_string();
                if layer3_parent_provider_image_available(orch.as_ref(), &parent).with_context(
                    || {
                        format!(
                            "probe Layer-3 project image artifact {} in {}",
                            parent.provider_reference,
                            orch.id()
                        )
                    },
                )? {
                    Some(parent)
                } else {
                    tracing::warn!(
                        record_id = ?parent.record_id,
                        image = %parent.provider_reference,
                        "Layer-3 project image artifact record is stale in the selected backend; ignoring it"
                    );
                    None
                }
            }
            None => None,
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
            let recorded_parent = if artifact_store_enabled {
                find_layer3_parent_blocking(
                    repo_url_aliases.clone(),
                    resolved_commit.clone(),
                    layer3_fingerprint.clone(),
                    recipe.has_dependency_only_layer3(),
                    artifact_kind,
                    execution_environment.clone(),
                    architecture.clone(),
                )
                .context("query the recorded Layer-3 project image artifact after build")?
            } else {
                None
            };
            let mut parent_layer = recorded_parent.unwrap_or_else(|| Layer4ParentDecision {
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
            checkout_marker: Some(&git_bundle_plan.checkout_marker),
        });
    let tag_suffix = starting_point_tag_suffix(mode, &sha_output, &materialization_key);

    // 5. Materialize Layer 4 by deriving a one-stage recipe from the
    // Layer-3 image. A tag override on the original recipe is not enough:
    // the starting-point stage must run on top of the already-primed
    // project image.
    let sp_recipe = derived_starting_point_recipe(
        &recipe,
        &parent_layer.provider_reference,
        &tag_suffix,
        mode,
        &resolved_commit,
        starting_point_host_files,
    )?;
    let sp_recipe_bytes = toml::to_string(&sp_recipe)
        .context("serialize derived starting-point recipe")?
        .into_bytes();
    let work_dir = vm_recipe_work_dir("starting-point");
    let _ = std::fs::create_dir_all(&work_dir);
    let cleanup_watchdog = vm_recipe_cleanup_watchdog_command(orch.id());
    let driver = RecipeDriver::new(orch.clone(), work_dir);
    let ah_digest = ah_recipe_cache_identity();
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
    let layer4_record = if artifact_store_enabled {
        let size_bytes = sp_outcome
            .image_size
            .and_then(|size| size.logical_bytes.or(size.actual_bytes))
            .unwrap_or(0);
        let source_ref = if args.r#ref.is_some() {
            Some(target_ref.clone())
        } else {
            resolve_git_source_ref(&workdir).or_else(|| Some("HEAD".to_string()))
        };
        let provider_metadata = layer4_provider_metadata(
            &recipe,
            artifact_kind,
            std::str::from_utf8(&recipe_bytes).expect("recipe bytes were validated as UTF-8"),
        );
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

struct StartingPointRetentionResource {
    vm_id: String,
    name: String,
    image: String,
    kind: &'static str,
}

fn apply_starting_point_retention<O: VmOrchestrator + ?Sized>(
    orch: &O,
    current_image: &str,
    tag_suffix: &str,
    retention: Option<&Retention>,
) -> Result<StartingPointRetentionOutcome> {
    // Only Docker-family images can be pinned by stopped devcontainer
    // resources. Hypervisor backends keep image and VM retention independent.
    apply_starting_point_retention_with_resource_reconciliation(
        orch,
        current_image,
        tag_suffix,
        retention,
        orch.id() == "docker",
    )
}

fn apply_starting_point_retention_with_resource_reconciliation<O: VmOrchestrator + ?Sized>(
    orch: &O,
    current_image: &str,
    tag_suffix: &str,
    retention: Option<&Retention>,
    reconcile_stopped_devcontainer_resources: bool,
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
    let mut unique_images = BTreeSet::new();
    entries.retain(|entry| unique_images.insert(entry.image.clone()));

    // The just-built revision is a safety invariant, but it still consumes one
    // keep_count slot. Its backend inventory representation can be absent or
    // appear under multiple equivalent references, so rank only non-current
    // entries after reserving exactly one slot for the known current revision.
    let non_current_count = entries.iter().filter(|entry| !entry.is_current).count();
    let non_current_keep_start = retention.keep_count.map(|keep| {
        let non_current_to_keep = keep.saturating_sub(1);
        non_current_count.saturating_sub(non_current_to_keep)
    });
    let mut entries_to_delete = Vec::new();
    let mut non_current_idx = 0;
    for entry in &entries {
        if entry.is_current {
            continue;
        }
        let outside_count_retention =
            non_current_keep_start.map(|start| non_current_idx < start).unwrap_or(true);
        non_current_idx += 1;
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

        entries_to_delete.push(entry);
    }

    let stopped_resources =
        if entries_to_delete.is_empty() || !reconcile_stopped_devcontainer_resources {
            Vec::new()
        } else {
            stopped_devcontainer_resources_for_starting_point_retention(orch, &mut outcome)
        };
    let mut attempted_resource_deletions = BTreeSet::new();
    for entry in entries_to_delete {
        // Docker preserves the exact image reference supplied at container
        // creation. Basename-based aliases are unsafe because registry paths
        // can contain identical repository names and tags.
        for resource in stopped_resources.iter().filter(|resource| resource.image == entry.image) {
            if !attempted_resource_deletions.insert(resource.vm_id.clone()) {
                continue;
            }
            // The discovery state can race with another process starting the
            // container. A non-forced delete lets the backend preserve it if
            // it is no longer stopped by the time deletion executes.
            if let Err(error) = orch.delete_vm(&resource.vm_id, false) {
                outcome.failures.push(format!(
                    "delete stopped {} {} ({}) on {} before deleting {}: {error}",
                    resource.kind,
                    resource.name,
                    resource.vm_id,
                    orch.id(),
                    entry.label
                ));
            }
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

fn stopped_devcontainer_resources_for_starting_point_retention<O: VmOrchestrator + ?Sized>(
    orch: &O,
    outcome: &mut StartingPointRetentionOutcome,
) -> Vec<StartingPointRetentionResource> {
    let vms = match orch.list_vms() {
        Ok(vms) => vms,
        Err(error) => {
            outcome.failures.push(format!(
                "list stopped devcontainer resources on {}: {error}",
                orch.id()
            ));
            return Vec::new();
        }
    };

    vms.into_iter()
        .filter_map(|vm| {
            if vm.state != ah_vm::VmState::Stopped {
                return None;
            }
            let kind = prunable_stopped_devcontainer_resource_kind(&vm.name)?;
            match orch.vm_image(&vm.id) {
                Ok(Some(image)) => Some(StartingPointRetentionResource {
                    vm_id: vm.id,
                    name: vm.name,
                    image,
                    kind,
                }),
                Ok(None) => None,
                Err(error) => {
                    outcome.failures.push(format!(
                        "inspect stopped {kind} {} ({}) on {}: {error}",
                        vm.name,
                        vm.id,
                        orch.id()
                    ));
                    None
                }
            }
        })
        .collect()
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
        .reliable_output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StartingPointSubmoduleBundle {
    path: String,
    relative_path: PathBuf,
    commit: String,
    bundle_name: String,
    dest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StartingPointGitBundlePlan {
    recipe_root: PathBuf,
    target_commit: String,
    source_identity: String,
    bundle_root_rel: PathBuf,
    manifest: String,
    identity_json: Vec<u8>,
    checkout_marker: Vec<u8>,
    submodules: Vec<StartingPointSubmoduleBundle>,
}

impl StartingPointGitBundlePlan {
    fn bundle_root(&self) -> PathBuf {
        self.recipe_root.join(&self.bundle_root_rel)
    }

    fn host_files(&self) -> Vec<StageHostFile> {
        starting_point_host_files_for_plan(self)
    }
}

fn plan_starting_point_git_bundles(
    recipe_root: &Path,
    target_commit: &str,
) -> Result<StartingPointGitBundlePlan> {
    let recipe_root = recipe_root
        .canonicalize()
        .with_context(|| format!("canonicalize recipe root {}", recipe_root.display()))?;
    ensure_starting_point_provider_path_available(
        &recipe_root,
        target_commit,
        STARTING_POINT_CHECKOUT_MARKER_PROJECT_PATH,
    )?;
    let gitlinks = gitlinks_at_commit(&recipe_root, target_commit)?;
    let source_identity = starting_point_git_source_identity(target_commit, &gitlinks);
    let bundle_root_rel = PathBuf::from(STARTING_POINT_BUNDLE_DIR).join(&source_identity);
    let mut manifest = String::new();
    let mut bundle_names = BTreeSet::new();
    let mut submodules = Vec::with_capacity(gitlinks.len());

    for (path, commit) in &gitlinks {
        let relative_path = validate_starting_point_submodule_path(&recipe_root, path)
            .with_context(|| format!("validate submodule path in commit {target_commit}"))?;
        let bundle_name = starting_point_submodule_bundle_name(path);
        if !bundle_names.insert(bundle_name.clone()) {
            bail!(
                "submodule paths in clean starting-point commit {target_commit} have the same \
                 hashed bundle carrier name '{bundle_name}'"
            );
        }
        let dest = format!("/tmp/ah-vm-build/git-bundles/{bundle_name}");
        manifest.push_str(&format!("{path}\t{dest}\t{commit}\n"));
        submodules.push(StartingPointSubmoduleBundle {
            path: path.clone(),
            relative_path,
            commit: commit.clone(),
            bundle_name,
            dest,
        });
    }

    let identity_json = serde_json::to_vec_pretty(&serde_json::json!({
        "schema": "ah-starting-point-git-source/v1",
        "source_identity": source_identity,
        "superproject_commit": target_commit,
        "submodule_gitlinks": gitlinks
            .iter()
            .map(|(path, commit)| serde_json::json!({ "path": path, "commit": commit }))
            .collect::<Vec<_>>(),
    }))
    .context("serialize clean starting-point Git source identity")?;
    let checkout_marker =
        format!("{STARTING_POINT_CHECKOUT_MARKER_VERSION}\n{source_identity}\n").into_bytes();

    Ok(StartingPointGitBundlePlan {
        recipe_root,
        target_commit: target_commit.to_string(),
        source_identity,
        bundle_root_rel,
        manifest,
        identity_json,
        checkout_marker,
        submodules,
    })
}

/// Validate a Git tree path before it is ever joined to a host path.
///
/// `git mktree` accepts root entries named `.` and `..`, even though normal
/// worktree checkout rejects them. The starting-point carrier planner consumes
/// arbitrary commit trees, so it must enforce the worktree-safe subset itself.
fn validate_starting_point_submodule_path(recipe_root: &Path, path: &str) -> Result<PathBuf> {
    let first_component = path.split('/').next().unwrap_or_default().as_bytes();
    let has_windows_drive_prefix = first_component.len() == 2
        && first_component[0].is_ascii_alphabetic()
        && first_component[1] == b':';
    if path.is_empty()
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || has_windows_drive_prefix
        || path
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        bail!("unsafe submodule path {path:?}: expected non-empty relative path components");
    }

    let relative = PathBuf::from(path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!("unsafe submodule path {path:?}: expected only relative normal components");
    }
    if path.starts_with('-') {
        bail!("unsafe submodule path {path:?}: option-like root component is not supported");
    }
    if relative.components().any(|component| {
        matches!(component, Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case(".git"))
    }) {
        bail!("unsafe submodule path {path:?}: .git components are not supported");
    }

    let joined = recipe_root.join(&relative);
    joined.strip_prefix(recipe_root).with_context(|| {
        format!(
            "prove submodule path {} remains beneath canonical recipe root {}",
            joined.display(),
            recipe_root.display()
        )
    })?;
    Ok(relative)
}

fn starting_point_git_source_identity(
    target_commit: &str,
    gitlinks: &[(String, String)],
) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"ah-starting-point-git-source/v1\n");
    hash_identity_field(&mut hasher, target_commit.as_bytes());
    for (path, commit) in gitlinks {
        hash_identity_field(&mut hasher, path.as_bytes());
        hash_identity_field(&mut hasher, commit.as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn starting_point_submodule_bundle_name(path: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"ah-starting-point-submodule-carrier/v1\n");
    hash_identity_field(&mut hasher, path.as_bytes());
    format!("submodule-{}.bundle", hex::encode(hasher.finalize()))
}

fn hash_identity_field(hasher: &mut sha2::Sha256, value: &[u8]) {
    use sha2::Digest;

    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

// Only used from the `#[cfg(all(test, any(target_os = "linux", target_os =
// "macos")))]` tests module below; gate to match so Windows clippy does not
// flag it dead.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
fn prepare_starting_point_git_bundles(
    recipe_root: &Path,
    target_commit: &str,
    _sha_output: &str,
) -> Result<Vec<StageHostFile>> {
    let plan = plan_starting_point_git_bundles(recipe_root, target_commit)?;
    materialize_starting_point_git_bundles(&plan)
}

fn materialize_starting_point_git_bundles(
    plan: &StartingPointGitBundlePlan,
) -> Result<Vec<StageHostFile>> {
    let bundle_root = plan.bundle_root();
    let bundle_parent = ensure_starting_point_bundle_parent(plan)?;
    let lock_path = bundle_parent.join(format!("{}.lock", plan.source_identity));
    let _lock = BundleFileLock::acquire(&lock_path).with_context(|| {
        format!(
            "acquire clean starting-point bundle lock {}",
            lock_path.display()
        )
    })?;

    remove_stale_bundle_temp_entries(&bundle_parent, &plan.source_identity)?;
    match validate_starting_point_git_bundles(plan, &bundle_root) {
        Ok(()) => {
            return Ok(plan.host_files());
        }
        Err(error) if std::fs::symlink_metadata(&bundle_root).is_ok() => {
            tracing::warn!(
                path = %bundle_root.display(),
                error = %error,
                "rebuilding invalid clean starting-point Git bundle cache"
            );
            remove_bundle_cache_entry(&bundle_root).with_context(|| {
                format!("remove invalid git bundle dir {}", bundle_root.display())
            })?;
        }
        Err(_) => {}
    }

    let tmp_component = format!(
        ".{}.{}.{}.tmp",
        plan.source_identity,
        std::process::id(),
        unix_epoch_nanos()
    );
    let tmp_bundle_root = bundle_parent.join(tmp_component);
    std::fs::create_dir(&tmp_bundle_root)
        .with_context(|| format!("create git bundle dir {}", tmp_bundle_root.display()))?;

    let mut published = false;
    let build_result = (|| -> Result<()> {
        create_git_bundle(
            &plan.recipe_root,
            &tmp_bundle_root.join("superproject.bundle"),
            &plan.target_commit,
        )
        .with_context(|| {
            format!(
                "create superproject bundle for clean starting-point commit {}",
                plan.target_commit
            )
        })?;

        for submodule in &plan.submodules {
            let submodule_root = plan.recipe_root.join(&submodule.relative_path);
            let submodule_root = submodule_root.canonicalize().with_context(|| {
                format!(
                    "canonicalize clean starting-point submodule checkout {}",
                    submodule_root.display()
                )
            })?;
            if !submodule_root.starts_with(&plan.recipe_root) {
                bail!(
                    "clean starting-point submodule '{}' resolves outside recipe root {}: {}",
                    submodule.path,
                    plan.recipe_root.display(),
                    submodule_root.display()
                );
            }
            if !git_commit_exists(&submodule_root, &submodule.commit)? {
                bail!(
                    "clean starting-point commit {} references submodule '{}' at {}, but the \
                     local checkout at {} does not contain that commit; sync the submodule \
                     before materializing the VM/devcontainer starting point",
                    plan.target_commit,
                    submodule.path,
                    submodule.commit,
                    submodule_root.display()
                );
            }
            create_git_bundle(
                &submodule_root,
                &tmp_bundle_root.join(&submodule.bundle_name),
                &submodule.commit,
            )
            .with_context(|| {
                format!(
                    "create submodule bundle for {} at {}",
                    submodule.path, submodule.commit
                )
            })?;
        }

        std::fs::write(tmp_bundle_root.join("manifest.tsv"), &plan.manifest).with_context(
            || {
                format!(
                    "write git bundle manifest {}",
                    tmp_bundle_root.join("manifest.tsv").display()
                )
            },
        )?;
        std::fs::write(
            tmp_bundle_root.join("source-identity.json"),
            &plan.identity_json,
        )
        .with_context(|| {
            format!(
                "write git bundle source identity {}",
                tmp_bundle_root.join("source-identity.json").display()
            )
        })?;
        let checkout_marker = tmp_bundle_root.join(STARTING_POINT_CHECKOUT_MARKER_FILE);
        write_private_regular_file(&checkout_marker, &plan.checkout_marker).with_context(|| {
            format!(
                "write private checkout marker carrier {}",
                checkout_marker.display()
            )
        })?;
        validate_starting_point_git_bundles(plan, &tmp_bundle_root)
            .context("validate newly generated clean starting-point Git bundles")?;
        std::fs::rename(&tmp_bundle_root, &bundle_root).with_context(|| {
            format!(
                "publish clean starting-point git bundle dir {} -> {}",
                tmp_bundle_root.display(),
                bundle_root.display()
            )
        })?;
        published = true;
        validate_starting_point_git_bundles(plan, &bundle_root)
            .context("validate published clean starting-point Git bundles")?;
        Ok(())
    })();

    if let Err(error) = build_result {
        let _ = remove_bundle_cache_entry(&tmp_bundle_root);
        if published {
            let _ = remove_bundle_cache_entry(&bundle_root);
        }
        return Err(error);
    }

    Ok(plan.host_files())
}

fn validate_starting_point_git_bundles(
    plan: &StartingPointGitBundlePlan,
    bundle_root: &Path,
) -> Result<()> {
    let root_metadata = std::fs::symlink_metadata(bundle_root)
        .with_context(|| format!("inspect bundle root {}", bundle_root.display()))?;
    if !root_metadata.file_type().is_dir() {
        bail!(
            "bundle root {} is not a real directory",
            bundle_root.display()
        );
    }

    let manifest = read_regular_file_no_follow(&bundle_root.join("manifest.tsv"))
        .with_context(|| format!("read bundle manifest in {}", bundle_root.display()))?;
    if manifest != plan.manifest.as_bytes() {
        bail!("bundle manifest does not match the canonical Git source plan");
    }
    let identity = read_regular_file_no_follow(&bundle_root.join("source-identity.json"))
        .with_context(|| format!("read bundle source identity in {}", bundle_root.display()))?;
    if identity != plan.identity_json {
        bail!("bundle source identity does not match the canonical Git source plan");
    }
    let checkout_marker = bundle_root.join(STARTING_POINT_CHECKOUT_MARKER_FILE);
    let marker = read_private_regular_file_no_follow(&checkout_marker).with_context(|| {
        format!(
            "read private checkout marker carrier in {}",
            bundle_root.display()
        )
    })?;
    if marker != plan.checkout_marker {
        bail!("checkout marker carrier does not match the canonical Git source plan");
    }

    verify_git_bundle_contains_commit(
        &bundle_root.join("superproject.bundle"),
        &plan.target_commit,
    )?;
    for submodule in &plan.submodules {
        verify_git_bundle_contains_commit(
            &bundle_root.join(&submodule.bundle_name),
            &submodule.commit,
        )?;
    }
    Ok(())
}

fn verify_git_bundle_contains_commit(bundle_path: &Path, expected_commit: &str) -> Result<()> {
    ensure_regular_file_no_symlink(bundle_path)?;
    let object_format = git_object_format_for_oid(expected_commit)?;
    let empty_repo = tempfile::tempdir().context("create empty Git bundle verification repo")?;
    let init = std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(format!("--object-format={object_format}"))
        .arg(empty_repo.path())
        .reliable_output()
        .context("initialize empty Git bundle verification repo")?;
    if !init.status.success() {
        bail!(
            "initialize empty Git bundle verification repo failed: {}",
            String::from_utf8_lossy(&init.stderr).trim()
        );
    }
    let verify = std::process::Command::new("git")
        .arg("-C")
        .arg(empty_repo.path())
        .args(["bundle", "verify"])
        .arg(bundle_path)
        .reliable_output()
        .with_context(|| format!("verify Git bundle {}", bundle_path.display()))?;
    if !verify.status.success() {
        bail!(
            "git bundle verify failed for {}: {}",
            bundle_path.display(),
            String::from_utf8_lossy(&verify.stderr).trim()
        );
    }

    let heads = std::process::Command::new("git")
        .args(["bundle", "list-heads"])
        .arg(bundle_path)
        .reliable_output()
        .with_context(|| format!("list Git bundle heads in {}", bundle_path.display()))?;
    if !heads.status.success() {
        bail!(
            "git bundle list-heads failed for {}: {}",
            bundle_path.display(),
            String::from_utf8_lossy(&heads.stderr).trim()
        );
    }
    let contains_expected = String::from_utf8_lossy(&heads.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .any(|commit| commit == expected_commit);
    if !contains_expected {
        bail!(
            "Git bundle {} does not advertise expected commit {expected_commit}",
            bundle_path.display()
        );
    }
    Ok(())
}

fn git_object_format_for_oid(oid: &str) -> Result<&'static str> {
    if !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("Git object ID {oid:?} contains non-hexadecimal characters");
    }
    match oid.len() {
        40 => Ok("sha1"),
        64 => Ok("sha256"),
        length => bail!("unsupported Git object ID length {length} for {oid:?}"),
    }
}

fn ensure_starting_point_bundle_parent(plan: &StartingPointGitBundlePlan) -> Result<PathBuf> {
    let relative_parent =
        plan.bundle_root_rel.parent().context("bundle root has a relative parent")?;
    let mut current = plan.recipe_root.clone();
    for component in relative_parent.components() {
        let Component::Normal(component) = component else {
            bail!(
                "bundle cache parent {} contains a non-normal component",
                relative_parent.display()
            );
        };
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => bail!(
                "bundle cache directory {} is not a real directory",
                current.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let metadata = std::fs::symlink_metadata(&current).with_context(|| {
                            format!(
                                "inspect concurrently created bundle cache dir {}",
                                current.display()
                            )
                        })?;
                        if !metadata.file_type().is_dir() {
                            bail!(
                                "bundle cache directory {} is not a real directory",
                                current.display()
                            );
                        }
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("create bundle cache dir {}", current.display())
                        });
                    }
                }
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect bundle cache dir {}", current.display()));
            }
        }
    }

    let canonical = current
        .canonicalize()
        .with_context(|| format!("canonicalize bundle cache dir {}", current.display()))?;
    if !canonical.starts_with(&plan.recipe_root) {
        bail!(
            "bundle cache directory {} resolves outside recipe root {}",
            canonical.display(),
            plan.recipe_root.display()
        );
    }
    Ok(current)
}

fn ensure_regular_file_no_symlink(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspect regular file {}", path.display()))?;
    if !metadata.file_type().is_file() {
        bail!("{} is not a regular non-symlink file", path.display());
    }
    Ok(())
}

fn read_regular_file_no_follow(path: &Path) -> Result<Vec<u8>> {
    let mut file = open_regular_file_no_follow(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("read regular file {}", path.display()))?;
    Ok(bytes)
}

fn open_regular_file_no_follow(path: &Path) -> Result<std::fs::File> {
    ensure_regular_file_no_symlink(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let file = options.open(path).with_context(|| {
        format!(
            "open regular file without following symlinks {}",
            path.display()
        )
    })?;
    if !file
        .metadata()
        .with_context(|| format!("inspect opened file {}", path.display()))?
        .is_file()
    {
        bail!(
            "opened cache carrier {} is not a regular file",
            path.display()
        );
    }
    Ok(file)
}

fn read_private_regular_file_no_follow(path: &Path) -> Result<Vec<u8>> {
    let mut file = open_regular_file_no_follow(path)?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect opened private file {}", path.display()))?;
    validate_private_regular_file_metadata(path, &metadata)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("read private regular file {}", path.display()))?;
    Ok(bytes)
}

fn write_private_regular_file(path: &Path, contents: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        // The creation mode is never broader than 0600, even before the
        // exact mode is restored below in case the process umask removed bits.
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("create private regular file {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", path.display()))?;
    }
    file.write_all(contents)
        .with_context(|| format!("write private regular file {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect created private file {}", path.display()))?;
    validate_private_regular_file_metadata(path, &metadata)
}

fn validate_private_regular_file_metadata(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    if !metadata.file_type().is_file() {
        bail!(
            "{} is not a private regular non-symlink file",
            path.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        // SAFETY: geteuid is a thread-safe process identity query.
        let current_uid = unsafe { libc::geteuid() };
        if metadata.permissions().mode() & 0o7777 != 0o600
            || metadata.nlink() != 1
            || metadata.uid() != current_uid
        {
            bail!(
                "{} has unsafe owner, mode, or link count (owner={}, mode={:o}, links={})",
                path.display(),
                metadata.uid(),
                metadata.permissions().mode() & 0o7777,
                metadata.nlink()
            );
        }
    }
    Ok(())
}

fn remove_bundle_cache_entry(path: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect cache entry {}", path.display()));
        }
    };
    if metadata.file_type().is_dir() {
        std::fs::remove_dir_all(path)
            .with_context(|| format!("remove cache directory {}", path.display()))
    } else {
        std::fs::remove_file(path).with_context(|| format!("remove cache entry {}", path.display()))
    }
}

fn remove_stale_bundle_temp_entries(bundle_parent: &Path, source_identity: &str) -> Result<()> {
    let prefix = format!(".{source_identity}.");
    for entry in std::fs::read_dir(bundle_parent)
        .with_context(|| format!("read git bundle cache dir {}", bundle_parent.display()))?
    {
        let entry = entry.with_context(|| {
            format!("read git bundle cache entry in {}", bundle_parent.display())
        })?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".tmp") {
            remove_bundle_cache_entry(&entry.path()).with_context(|| {
                format!(
                    "remove stale temporary git bundle entry {}",
                    entry.path().display()
                )
            })?;
        }
    }
    Ok(())
}

fn starting_point_host_files_for_plan(plan: &StartingPointGitBundlePlan) -> Vec<StageHostFile> {
    let mut host_files = vec![StageHostFile {
        source: plan.bundle_root_rel.join("superproject.bundle").display().to_string(),
        dest: STARTING_POINT_SUPERPROJECT_BUNDLE_DEST.to_string(),
        mode: "0644".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Metadata,
        optional: false,
    }];

    for submodule in &plan.submodules {
        host_files.push(StageHostFile {
            source: plan.bundle_root_rel.join(&submodule.bundle_name).display().to_string(),
            dest: submodule.dest.clone(),
            mode: "0644".to_string(),
            strip: false,
            cache_key: HostFileCacheKeyMode::Metadata,
            optional: false,
        });
    }

    host_files.push(StageHostFile {
        source: plan.bundle_root_rel.join("manifest.tsv").display().to_string(),
        dest: STARTING_POINT_BUNDLE_MANIFEST_DEST.to_string(),
        mode: "0644".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Metadata,
        optional: false,
    });
    host_files.push(StageHostFile {
        source: plan
            .bundle_root_rel
            .join(STARTING_POINT_CHECKOUT_MARKER_FILE)
            .display()
            .to_string(),
        dest: STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST.to_string(),
        mode: "0600".to_string(),
        strip: false,
        cache_key: HostFileCacheKeyMode::Content,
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

struct BundleFileLock {
    file: std::fs::File,
}

/// Does `error` mean "another process already holds the bundle cache lock"
/// rather than a hard failure that must abort the cache operation?
///
/// [`fs2::FileExt::try_lock_exclusive`] reports contention with the platform's
/// own error code, and only the unix code has a matching
/// [`std::io::ErrorKind`]:
///
/// * unix — `flock(LOCK_EX | LOCK_NB)` fails with `EWOULDBLOCK`, which `std`
///   decodes to [`std::io::ErrorKind::WouldBlock`].
/// * Windows — `LockFileEx` with `LOCKFILE_FAIL_IMMEDIATELY` fails with
///   `ERROR_LOCK_VIOLATION` (33), which is absent from `std`'s Windows error
///   decoding and therefore arrives as the unstable `Uncategorized` kind.
///   `ERROR_SHARING_VIOLATION` (32) can surface for the same reason on
///   filesystems that report a conflicting open instead.
///
/// Matching only `WouldBlock` turns the *first* contended acquisition on
/// Windows into a hard error, so concurrent starting-point preparations stop
/// serializing on the bundle cache and one of them fails outright instead of
/// waiting for the other to finish publishing the bundle.
///
/// Deliberately narrow: a genuine failure (`ERROR_ACCESS_DENIED`,
/// `ERROR_INVALID_HANDLE`, a full disk) must still abort immediately rather
/// than be retried for [`STARTING_POINT_BUNDLE_LOCK_TIMEOUT`] and then reported
/// as a misleading timeout that discards the real cause.
///
/// The same predicate is duplicated in `ah-credentials/src/storage.rs`,
/// `ah-server/src/client.rs`,
/// `ah-agents/src/session_watchers/recorder_ingest.rs` and
/// `cargo-test-catalog/src/execution/concurrency.rs`. No crate in the workspace
/// is shared by all of those (`cargo-test-catalog` has no internal dependencies
/// at all), so consolidating them needs its own change rather than a new
/// dependency edge here.
fn is_lock_contention(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    let contended = fs2::lock_contended_error();
    if error.raw_os_error().is_some() && error.raw_os_error() == contended.raw_os_error() {
        return true;
    }
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
            return true;
        }
    }
    false
}

impl BundleFileLock {
    fn acquire(path: &Path) -> Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        }
        let file = options
            .open(path)
            .with_context(|| format!("open bundle lock file {}", path.display()))?;
        let opened_metadata = file
            .metadata()
            .with_context(|| format!("inspect opened bundle lock file {}", path.display()))?;
        let path_metadata = std::fs::symlink_metadata(path)
            .with_context(|| format!("inspect bundle lock path {}", path.display()))?;
        if !opened_metadata.is_file() || !path_metadata.file_type().is_file() {
            bail!("bundle lock path {} is not a regular file", path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if opened_metadata.dev() != path_metadata.dev()
                || opened_metadata.ino() != path_metadata.ino()
            {
                bail!(
                    "bundle lock path {} changed while it was opened",
                    path.display()
                );
            }
        }
        let deadline = Instant::now() + STARTING_POINT_BUNDLE_LOCK_TIMEOUT;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => {
                    let locked_path_metadata =
                        std::fs::symlink_metadata(path).with_context(|| {
                            format!("reinspect locked bundle lock path {}", path.display())
                        })?;
                    if !locked_path_metadata.file_type().is_file() {
                        bail!("bundle lock path {} changed while locking", path.display());
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt as _;
                        if opened_metadata.dev() != locked_path_metadata.dev()
                            || opened_metadata.ino() != locked_path_metadata.ino()
                        {
                            bail!("bundle lock path {} changed while locking", path.display());
                        }
                    }
                    return Ok(Self { file });
                }
                Err(error) if is_lock_contention(&error) => {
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
                        .with_context(|| format!("lock bundle cache file {}", path.display()));
                }
            }
        }
    }
}

impl Drop for BundleFileLock {
    fn drop(&mut self) {
        if let Err(error) = FileExt::unlock(&self.file) {
            tracing::warn!(
                error = %error,
                "failed to unlock starting-point bundle cache"
            );
        }
    }
}

// Deliberately its own module rather than a test in this file's terminal
// `mod tests`: that module is gated to `target_os = "linux"`/`"macos"` because
// it drives QEMU/docker/libvirt, and the defect `is_lock_contention` fixes is
// Windows-only — a test placed there would be compiled out on the one platform
// that exhibits it. The name must not be `tests`, because
// `ah_rust_production_source` treats `mod tests {` after a `cfg(test)` attribute
// run as the terminal test boundary for the recipe-cache identity hash.
#[cfg(test)]
// Allowed rather than relocated. Moving this module after the terminal `mod tests`
// would satisfy the lint and break the recipe-cache identity boundary described
// above: an independent measurement showed the production prefix then stops
// truncating and the ~9000-line test module joins the identity hash, so every
// test-only edit would invalidate starting-point recipe caches. Same allow as
// `ah-cli/src/acp.rs` and `ah-cli/src/task.rs`.
#[allow(clippy::items_after_test_module)]
mod bundle_lock_contention_tests {
    use super::is_lock_contention;
    use fs2::FileExt;

    /// A real contended `try_lock_exclusive` must be classified as contention on
    /// every platform, and a genuine failure must not be.
    ///
    /// This pins the platform difference `is_lock_contention` exists for: on
    /// Windows the contention error is `ERROR_LOCK_VIOLATION`, which `std`
    /// decodes to `Uncategorized`, so a `WouldBlock`-only guard makes the first
    /// contended bundle-cache acquisition a hard error instead of a retry.
    #[test]
    #[serial_test::parallel(env)]
    fn contended_bundle_lock_is_classified_as_contention_not_failure() {
        let directory = tempfile::tempdir().expect("create bundle lock directory");
        let lock_path = directory.path().join("starting-point-bundle.lock");

        let open_lock = || {
            std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
                .expect("open bundle lock file")
        };
        let holder = open_lock();
        let contender = open_lock();

        holder.try_lock_exclusive().expect("uncontended lock must be granted");
        let error = contender
            .try_lock_exclusive()
            .expect_err("a second exclusive lock on a held file must fail");
        assert!(
            is_lock_contention(&error),
            "contended bundle cache lock reported kind {:?} / os error {:?}, which the retry \
             loop would treat as a hard failure and abandon the wait entirely",
            error.kind(),
            error.raw_os_error()
        );

        // The predicate must stay narrow. Pin *real* raw OS codes, not just a
        // synthetic `io::Error::from(ErrorKind::...)` — a synthetic error has no
        // `raw_os_error()`, so a predicate broadened to "any OS-level error is
        // contention" would still satisfy it. Misclassifying one of these would
        // spin for STARTING_POINT_BUNDLE_LOCK_TIMEOUT and then report a timeout,
        // discarding the genuine cause.
        #[cfg(windows)]
        let hard_failures: &[(i32, &str)] = &[
            (5, "ERROR_ACCESS_DENIED"),
            (2, "ERROR_FILE_NOT_FOUND"),
            (6, "ERROR_INVALID_HANDLE"),
            (112, "ERROR_DISK_FULL"),
            (123, "ERROR_INVALID_NAME"),
            (1224, "ERROR_USER_MAPPED_FILE"),
        ];
        #[cfg(unix)]
        let hard_failures: &[(i32, &str)] = &[
            (libc::EACCES, "EACCES"),
            (libc::ENOENT, "ENOENT"),
            (libc::EBADF, "EBADF"),
            (libc::ENOSPC, "ENOSPC"),
            (libc::EROFS, "EROFS"),
        ];
        for (raw, name) in hard_failures {
            let hard = std::io::Error::from_raw_os_error(*raw);
            assert!(
                !is_lock_contention(&hard),
                "{name} ({raw}) was classified as lock contention, so a genuine failure would \
                 be retried until the bundle lock timeout and then reported as a timeout \
                 instead of as {hard}"
            );
        }
        assert!(
            !is_lock_contention(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            "a permission failure must not be retried as contention"
        );

        FileExt::unlock(&holder).expect("release the holder lock");
        contender.try_lock_exclusive().expect("lock must be grantable once released");
        FileExt::unlock(&contender).expect("release the contender lock");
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
        "refs/ah-starting-points/{}-{}-{}",
        std::process::id(),
        unix_epoch_nanos(),
        sanitize_bundle_component(commit)
    );
    run_git_status(repo_root, &["update-ref", &temp_ref, commit])
        .with_context(|| format!("create temporary bundle ref {temp_ref}"))?;
    let bundle_result = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("bundle")
        .arg("create")
        .arg(bundle_path)
        .arg(&temp_ref)
        .status()
        .with_context(|| format!("spawn git bundle in {}", repo_root.display()));
    let cleanup_result = run_git_status(repo_root, &["update-ref", "-d", &temp_ref, commit])
        .with_context(|| format!("delete temporary bundle ref {temp_ref}"));
    let status = bundle_result?;
    cleanup_result?;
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

fn gitlinks_at_commit(repo_root: &Path, target_ref: &str) -> Result<Vec<(String, String)>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-tree", "-r", "-z", target_ref])
        .reliable_output()
        .with_context(|| format!("git ls-tree -r -z {target_ref}"))?;
    if !output.status.success() {
        bail!(
            "git ls-tree -r -z {target_ref} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let mut gitlinks = Vec::new();
    for entry in output.stdout.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            bail!("malformed git ls-tree entry without path separator");
        };
        let metadata =
            std::str::from_utf8(&entry[..tab]).context("git ls-tree metadata is not UTF-8")?;
        let mut fields = metadata.split_whitespace();
        let (Some(mode), Some(kind), Some(commit), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            bail!("malformed git ls-tree metadata {metadata:?}");
        };
        if mode == "160000" && kind == "commit" {
            let path = std::str::from_utf8(&entry[tab + 1..])
                .context("submodule path in git tree is not UTF-8")?;
            gitlinks.push((path.to_string(), commit.to_string()));
        }
    }
    Ok(gitlinks)
}

fn ensure_starting_point_provider_path_available(
    repo_root: &Path,
    target_ref: &str,
    reserved_path: &str,
) -> Result<()> {
    for (label, args) in [
        (
            "commit",
            vec![
                "ls-tree",
                "-r",
                "-z",
                "--name-only",
                target_ref,
                "--",
                reserved_path,
            ],
        ),
        ("index", vec!["ls-files", "-z", "--", reserved_path]),
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(&args)
            .reliable_output()
            .with_context(|| format!("inspect {label} for reserved path {reserved_path}"))?;
        if !output.status.success() {
            bail!(
                "git {args:?} failed while inspecting reserved provider path '{reserved_path}': {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        if !output.stdout.is_empty() {
            bail!(
                "tracked source path '{reserved_path}' in the {label} conflicts with reserved provider metadata"
            );
        }
    }
    Ok(())
}

fn git_commit_exists(repo_root: &Path, commit: &str) -> Result<bool> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .reliable_output()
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
    checkout_marker: Option<&'a [u8]>,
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

    let explicit_layer4 = input.recipe.has_explicit_stage_groups();
    let mut derived_stages = if explicit_layer4 {
        let mut stages = input.recipe.layer4.stages.clone();
        if let Some(first) = stages.first_mut() {
            configure_starting_point_stage(
                first,
                input.recipe,
                input.mode,
                input.target_ref,
                input.additional_host_files.to_vec(),
            );
        }
        stages
    } else {
        vec![derived_starting_point_stage_with_host_files(
            input.recipe,
            input.mode,
            input.target_ref,
            input.additional_host_files.to_vec(),
        )]
    };

    for stage in &mut derived_stages {
        let host_files = std::mem::take(&mut stage.host_files);
        if let Ok(stage_toml) = toml::to_string(&stage) {
            hasher.update(b"\nderived-stage=\n");
            hasher.update(stage_toml.as_bytes());
        }

        // Match the recipe driver's cache identity: host paths and mtimes are
        // transport details. Logical destinations and transfer semantics are
        // stable, while content-mode carriers additionally contribute bytes.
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
                    if host_file.dest == STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST {
                        if let Some(marker) = input.checkout_marker {
                            hasher.update((marker.len() as u64).to_le_bytes());
                            hasher.update(marker);
                            hasher.update(b"\n");
                            continue;
                        }
                    }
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

        for script in stage.idempotence_script_paths() {
            hasher.update(b"\nfile:");
            hasher.update(script.as_bytes());
            hasher.update(b"\n");
            match std::fs::read(input.recipe_root.join(script)) {
                Ok(bytes) => hasher.update(bytes),
                Err(error) => hasher.update(format!("<missing:{error}>").as_bytes()),
            }
        }
    }

    // Preserve the legacy synthetic stage's shared-helper identity. Explicit
    // recipes declare every helper as a normal stage input instead.
    if !explicit_layer4 {
        hasher.update(b"\nfile:");
        hasher.update(AGENT_HARBOR_PROJECT_COMMON_SCRIPT.as_bytes());
        hasher.update(b"\n");
        match std::fs::read(input.recipe_root.join(AGENT_HARBOR_PROJECT_COMMON_SCRIPT)) {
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

fn derived_starting_point_recipe(
    recipe: &Recipe,
    parent_image: &str,
    tag: &str,
    mode: &str,
    target_ref: &str,
    additional_host_files: Vec<StageHostFile>,
) -> Result<Recipe> {
    let mut derived = recipe.clone();
    derived.base.image = parent_image.to_string();
    if derived.base.kind == BaseKind::Vm && !derived.recipe.output_image_pattern.contains("{tag}") {
        derived.recipe.output_image_pattern =
            format!("{}-{{tag}}", derived.recipe.output_image_pattern);
    }
    derived.output.tags = vec![tag.to_string()];
    derived.output.produce_running_variant = false;
    let stages = if recipe.has_explicit_stage_groups() {
        let mut stages = recipe.layer4.stages.clone();
        let starting_point_stage = stages
            .first_mut()
            .context(
                "explicit Layer-4 recipe must declare at least one stage for `ah vm starting-point` materialization",
            )?;
        configure_starting_point_stage(
            starting_point_stage,
            recipe,
            mode,
            target_ref,
            additional_host_files,
        );
        stages
    } else {
        vec![derived_starting_point_stage_with_host_files(
            recipe,
            mode,
            target_ref,
            additional_host_files,
        )]
    };
    derived.layer3 = StageGroup::default();
    derived.layer4 = StageGroup::default();
    derived.layer3_source = None;
    derived.stages = stages;
    Ok(derived)
}

fn configure_starting_point_stage(
    stage: &mut Stage,
    recipe: &Recipe,
    mode: &str,
    target_ref: &str,
    additional_host_files: Vec<StageHostFile>,
) {
    stage.env.0.extend(derived_starting_point_stage_env(recipe, mode, target_ref));
    if additional_host_files
        .iter()
        .any(|host_file| host_file.dest == STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST)
    {
        stage.env.0.insert(
            "AH_STARTING_POINT_CHECKOUT_MARKER_CARRIER".to_string(),
            STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST.to_string(),
        );
    }
    stage.host_files.extend(additional_host_files);
}

fn derived_starting_point_stage_with_host_files(
    recipe: &Recipe,
    mode: &str,
    target_ref: &str,
    additional_host_files: Vec<StageHostFile>,
) -> Stage {
    let mut env = derived_starting_point_stage_env(recipe, mode, target_ref);
    if additional_host_files
        .iter()
        .any(|host_file| host_file.dest == STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST)
    {
        env.insert(
            "AH_STARTING_POINT_CHECKOUT_MARKER_CARRIER".to_string(),
            STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST.to_string(),
        );
    }
    let mut host_files = vec![StageHostFile {
        source: AGENT_HARBOR_PROJECT_COMMON_SCRIPT.to_string(),
        dest: STARTING_POINT_PROJECT_COMMON_DEST.to_string(),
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
    use ah_process_output::ReliableOutput;
    use ah_process_output::ReliableWaitWithOutput;
    use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
    use ah_vm::{ExecOptions, VmCreateOptions, VmError, VmOrchestrator};
    use ah_vm_recipe::MockOrchestrator;
    use dockerfile_parser::{Dockerfile, Instruction, StageParent};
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
            .reliable_output()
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

    fn generated_dockerfile_stage_filesystem_layers(dockerfile: &str) -> anyhow::Result<Vec<u64>> {
        let parsed = Dockerfile::parse(dockerfile)
            .map_err(|error| anyhow::anyhow!("parse generated Dockerfile: {error}"))?;
        let mut stage_depths = Vec::<u64>::new();
        for stage in parsed.iter_stages() {
            let inherited_depth = match &stage.parent {
                StageParent::Stage(index) => *stage_depths.get(*index).ok_or_else(|| {
                    anyhow::anyhow!(
                        "Dockerfile stage {} references missing parent {index}",
                        stage.index
                    )
                })?,
                StageParent::Image(_) | StageParent::Scratch => 0,
            };
            let local_layers = stage
                .instructions
                .iter()
                .filter(|instruction| match instruction {
                    Instruction::Run(_) | Instruction::Copy(_) => true,
                    // dockerfile-parser 0.9 predates BuildKit RUN --mount and
                    // reports it as Misc. Count by the parsed token so valid
                    // BuildKit syntax cannot disappear from the depth budget.
                    Instruction::Misc(misc) => ["RUN", "COPY", "ADD", "WORKDIR"]
                        .iter()
                        .any(|name| misc.instruction.content.eq_ignore_ascii_case(name)),
                    _ => false,
                })
                .count() as u64;
            stage_depths.push(inherited_depth + local_layers);
        }
        anyhow::ensure!(
            !stage_depths.is_empty(),
            "generated Dockerfile has no build stages"
        );
        Ok(stage_depths)
    }

    fn generated_dockerfile_final_stage_filesystem_layers(dockerfile: &str) -> anyhow::Result<u64> {
        generated_dockerfile_stage_filesystem_layers(dockerfile)?
            .last()
            .copied()
            .ok_or_else(|| anyhow::anyhow!("generated Dockerfile has no build stages"))
    }

    fn m66_log_context(log_path: &Path) -> String {
        let bytes = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({bytes} bytes)", log_path.display())
    }

    struct VmGcTestLog {
        path: PathBuf,
    }

    impl VmGcTestLog {
        fn new(name: &str) -> Self {
            Self {
                path: write_m66_log(name, "test started\n"),
            }
        }

        fn record(&self, body: impl AsRef<str>) {
            append_m66_log(&self.path, body);
        }

        fn context(&self) -> String {
            m66_log_context(&self.path)
        }
    }

    impl Drop for VmGcTestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!("VM GC test failure; {}", self.context());
            }
        }
    }

    fn expect_m66_result<T, E: std::fmt::Display>(
        result: std::result::Result<T, E>,
        action: &str,
        log_path: &Path,
    ) -> T {
        result.unwrap_or_else(|error| panic!("{action}: {error}; {}", m66_log_context(log_path)))
    }

    fn lineage_test_record(
        artifact_identity: &str,
        layer: u8,
        parent_artifact_identity: Option<&str>,
        recipe_cache_key: Option<&str>,
        artifact_kind: StartingPointArtifactKind,
        environment: &StartingPointExecutionEnvironment,
        architecture: &StartingPointArchitecture,
    ) -> StartingPointRecord {
        let provider_ref = ProviderNativeArtifactRef {
            provider: "qemu".to_string(),
            reference: format!("image-{artifact_identity}"),
            metadata: BTreeMap::from([("layer".to_string(), layer.to_string())]),
        };
        StartingPointRecord {
            id: format!("record-{artifact_identity}"),
            kind: "clean-build".to_string(),
            repo_url: "https://example.invalid/repo.git".to_string(),
            base_commit: "1111111111111111111111111111111111111111".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({"layer": layer}).to_string(),
            created_at: "2026-07-13T00:00:00Z".to_string(),
            disk_usage_bytes: 1,
            creation_duration_ms: 1,
            status: "active".to_string(),
            tombstoned_at: None,
            updated_at: "2026-07-13T00:00:00Z".to_string(),
            last_used_at: None,
            use_count: 0,
            artifact_json: None,
            artifact_kind: Some(artifact_kind.as_str().to_string()),
            artifact_identity: Some(artifact_identity.to_string()),
            parent_artifact_identity: parent_artifact_identity.map(str::to_string),
            recipe_cache_key: recipe_cache_key.map(str::to_string),
            resolved_source_commit: Some("1111111111111111111111111111111111111111".to_string()),
            source_ref: Some("refs/heads/main".to_string()),
            execution_environment_json: Some(serde_json::to_string(environment).unwrap()),
            architecture_json: Some(serde_json::to_string(architecture).unwrap()),
            provider_artifact_ref_json: Some(serde_json::to_string(&provider_ref).unwrap()),
            artifact_size_bytes: Some(1),
            artifact_build_duration_ms: Some(1),
            artifact_created_at: Some("2026-07-13T00:00:00Z".to_string()),
            artifact_last_used_at: None,
            artifact_use_count: Some(0),
            retention_class: Some("cache".to_string()),
        }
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
                .reliable_output();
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
bootstrap_carrier_policy = "allow-missing-for-local-image-build"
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
policy_dropin=/run/systemd/system/ah-bootstrap-from-carrier.service.d/10-local-image-build.conf
policy_wrapper=/run/agent-harbor/local-image-build-bootstrap/bootstrap-from-carrier

systemctl is-active --quiet ah-bootstrap-from-carrier.service
test "$(systemctl show ah-bootstrap-from-carrier.service --property=Result --value)" = success
test "$(systemctl show ah-bootstrap-from-carrier.service --property=ExecMainStatus --value)" = 0
test -f "$policy_dropin"
test -x "$policy_wrapper"
grep -Fqx 'ExecStart=/run/agent-harbor/local-image-build-bootstrap/bootstrap-from-carrier' "$policy_dropin"
grep -Fq -- '--allow-missing-carrier' "$policy_wrapper"
test ! -e /etc/systemd/system/ah-bootstrap-from-carrier.service.d/10-local-image-build.conf
printf 'bootstrap_service=active result=success status=0 policy_dropin=%s policy_wrapper=%s\n' \
  "$policy_dropin" "$policy_wrapper"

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
    #[serial_test::parallel(env)]
    fn discover_recipe_finds_local_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        write_file(&dir.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        let found = discover_recipe(Some(dir)).unwrap();
        assert_eq!(found, dir.join(".ah").join("vm-recipe.toml"));
    }

    #[test]
    #[serial_test::parallel(env)]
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
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn run_vm_build_against_mock_succeeds() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn run_vm_build_json_reports_image_cache_key_and_stages() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let _env = crate::test_env::EnvSnapshot::take();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ah_home = tempfile::tempdir().unwrap();
        let log_path =
            root.join("run_vm_build_records_layer3_artifact_in_starting_point_store.log");
        write_file(&root.join(".ah").join("vm-recipe.toml"), SIMPLE_RECIPE);
        write_file(&root.join("first.sh"), "#!/bin/sh\necho first\n");
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        run_git_for_test(root, &["config", "commit.gpgSign", "false"]);
        run_git_for_test(root, &["add", "."]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "init"]);
        let resolved_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        write_file(
            &log_path,
            &format!(
                "ah_home={}\nresolved_commit={resolved_commit}\n",
                ah_home.path().display()
            ),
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
                &resolved_commit,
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
        assert_eq!(
            artifact_json["provider_native_artifact_ref"]["metadata"][RECIPE_TOML_METADATA_KEY],
            SIMPLE_RECIPE,
            "Layer-3 provenance must retain the exact validated recipe bytes; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
            checkout_marker: None,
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
            checkout_marker: None,
        });

        assert_ne!(
            before, after,
            "starting-point image identity must change when helper content changes"
        );
        assert_eq!(before.len(), 12);
        assert_eq!(after.len(), 12);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_materialization_key_hashes_planned_marker_without_cache_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        write_file(
            &root
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-project-common.sh"),
            "#!/usr/bin/env bash\n",
        );
        let recipe = Recipe::from_str(LINUX_VM_RECIPE).expect("recipe parses");
        let nonexistent_source = PathBuf::from(STARTING_POINT_BUNDLE_DIR)
            .join("not-materialized")
            .join(STARTING_POINT_CHECKOUT_MARKER_FILE);
        let carrier = StageHostFile {
            source: nonexistent_source.display().to_string(),
            dest: STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST.to_string(),
            mode: "0600".to_string(),
            strip: false,
            cache_key: HostFileCacheKeyMode::Content,
            optional: false,
        };
        let marker_a = format!(
            "{STARTING_POINT_CHECKOUT_MARKER_VERSION}\n{}\n",
            "a".repeat(64)
        )
        .into_bytes();
        let marker_b = format!(
            "{STARTING_POINT_CHECKOUT_MARKER_VERSION}\n{}\n",
            "b".repeat(64)
        )
        .into_bytes();
        let log_path = write_m66_log(
            "starting_point_materialization_key_hashes_planned_marker_without_cache_file",
            format!(
                "root={}\nnonexistent_source={}\n",
                root.display(),
                root.join(&nonexistent_source).display()
            ),
        );
        let key_for = |marker: &[u8]| {
            starting_point_materialization_key(StartingPointMaterializationKeyInput {
                recipe_bytes: LINUX_VM_RECIPE.as_bytes(),
                recipe: &recipe,
                recipe_root: root,
                mode: "clean",
                target_ref: "1111111111111111111111111111111111111111",
                sha_output: "1111111",
                layer3_fingerprint: Some("layer3-cache-key"),
                ah_digest: "ah-digest",
                additional_host_files: std::slice::from_ref(&carrier),
                checkout_marker: Some(marker),
            })
        };

        assert!(
            !root.join(&nonexistent_source).exists(),
            "fixture must not materialize the transient cache carrier; {}",
            m66_log_context(&log_path)
        );
        let key_a = key_for(&marker_a);
        let key_b = key_for(&marker_b);
        append_m66_log(&log_path, format!("key_a={key_a}\nkey_b={key_b}"));
        assert_ne!(
            key_a,
            key_b,
            "planned marker bytes must participate in exact materialization identity without a cache file; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
        let marker_carrier = host_files
            .iter()
            .find(|host_file| host_file.dest == STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST)
            .expect("provider checkout marker carrier host file");
        assert_eq!(marker_carrier.mode, "0600");
        assert_eq!(marker_carrier.cache_key, HostFileCacheKeyMode::Content);
        assert!(!marker_carrier.optional);
        assert_eq!(
            std::fs::read(root.join(&marker_carrier.source)).unwrap(),
            format!(
                "{STARTING_POINT_CHECKOUT_MARKER_VERSION}\n{}\n",
                starting_point_git_source_identity(&new_commit, &[])
            )
            .as_bytes()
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
    #[serial_test::parallel(env)]
    fn production_derived_starting_point_recipe_carries_checkout_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "source\n");
        run_git_for_test(root, &["add", "tracked.txt"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "source"]);
        let commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let plan = plan_starting_point_git_bundles(root, &commit).unwrap();
        let host_files = materialize_starting_point_git_bundles(&plan).unwrap();
        let source_recipe = Recipe::from_str(LINUX_VM_RECIPE).expect("production-shaped recipe");
        let derived = derived_starting_point_recipe(
            &source_recipe,
            "ah-layer3-parent:immutable",
            "startingpoint-test",
            "clean",
            &commit,
            host_files,
        )
        .expect("derive starting-point recipe");
        let log_path = write_m66_log(
            "production_derived_starting_point_recipe_carries_checkout_marker",
            format!(
                "root={}\ncommit={commit}\nsource_identity={}\nderived={derived:#?}\n",
                root.display(),
                plan.source_identity
            ),
        );

        assert!(
            derived.layer3_source.is_none(),
            "derived Layer 4 must clear layer3_source; {}",
            m66_log_context(&log_path)
        );
        let stage = derived.stages.first().expect("derived starting-point stage");
        assert_eq!(
            stage.env.0.get("AH_STARTING_POINT_CHECKOUT_MARKER_CARRIER").map(String::as_str),
            Some(STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST),
            "{}",
            m66_log_context(&log_path)
        );
        let carrier = stage
            .host_files
            .iter()
            .find(|host_file| host_file.dest == STARTING_POINT_CHECKOUT_MARKER_CARRIER_DEST)
            .expect("derived stage marker carrier");
        assert_eq!(carrier.mode, "0600", "{}", m66_log_context(&log_path));
        assert_eq!(
            carrier.cache_key,
            HostFileCacheKeyMode::Content,
            "{}",
            m66_log_context(&log_path)
        );
        assert!(!carrier.optional, "{}", m66_log_context(&log_path));
        assert_eq!(
            std::fs::read(root.join(&carrier.source)).unwrap(),
            format!(
                "{STARTING_POINT_CHECKOUT_MARKER_VERSION}\n{}\n",
                plan.source_identity
            )
            .as_bytes(),
            "{}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_git_source_identity_separates_commits_and_gitlinks() {
        let log_path = write_m66_log(
            "starting_point_git_source_identity_separates_commits_and_gitlinks",
            "validating canonical Git source identities\n",
        );
        let first = starting_point_git_source_identity(
            "1111111111111111111111111111111111111111",
            &[(
                "platform".to_string(),
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            )],
        );
        let different_commit = starting_point_git_source_identity(
            "2222222222222222222222222222222222222222",
            &[(
                "platform".to_string(),
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            )],
        );
        let different_gitlink = starting_point_git_source_identity(
            "1111111111111111111111111111111111111111",
            &[(
                "platform".to_string(),
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            )],
        );
        append_m66_log(
            &log_path,
            format!(
                "first={first}\ndifferent_commit={different_commit}\n\
                 different_gitlink={different_gitlink}"
            ),
        );

        assert_eq!(first.len(), 64, "{}", m66_log_context(&log_path));
        assert_ne!(first, different_commit, "{}", m66_log_context(&log_path));
        assert_ne!(first, different_gitlink, "{}", m66_log_context(&log_path));
        assert_ne!(
            different_commit,
            different_gitlink,
            "{}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_git_bundle_plan_rejects_reserved_marker_in_index_or_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "source\n");
        run_git_for_test(root, &["add", "tracked.txt"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "source"]);
        let clean_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let log_path = write_m66_log(
            "starting_point_git_bundle_plan_rejects_reserved_marker_in_index_or_commit",
            format!("root={}\nclean_commit={clean_commit}\n", root.display()),
        );

        write_file(
            &root.join(STARTING_POINT_CHECKOUT_MARKER_PROJECT_PATH),
            "checkout-controlled collision\n",
        );
        run_git_for_test(root, &["add", STARTING_POINT_CHECKOUT_MARKER_PROJECT_PATH]);
        let index_error = plan_starting_point_git_bundles(root, &clean_commit)
            .expect_err("indexed reserved provider marker must be rejected");
        append_m66_log(&log_path, format!("index_error={index_error:#}"));
        assert!(
            format!("{index_error:#}").contains("in the index"),
            "unexpected indexed collision error: {index_error:#}; {}",
            m66_log_context(&log_path)
        );

        run_git_for_test(root, &["commit", "--quiet", "-m", "reserved collision"]);
        let colliding_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let commit_error = plan_starting_point_git_bundles(root, &colliding_commit)
            .expect_err("committed reserved provider marker must be rejected");
        append_m66_log(
            &log_path,
            format!("colliding_commit={colliding_commit}\ncommit_error={commit_error:#}"),
        );
        assert!(
            format!("{commit_error:#}").contains("in the commit"),
            "unexpected committed collision error: {commit_error:#}; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn layer3_lineage_identity_rejects_missing_records_cycles_and_selector_mismatches() {
        let artifact_kind = StartingPointArtifactKind::LocalVmImage;
        let environment = StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "qemu".to_string(),
        };
        let architecture = StartingPointArchitecture {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            variant: None,
        };
        let log_path = write_m66_log(
            "layer3_lineage_identity_rejects_missing_records_cycles_and_selector_mismatches",
            "checking fail-closed Layer-3 lineage traversal\n",
        );
        let candidate = Layer4ParentCandidate {
            record_id: "candidate".to_string(),
            record_kind: "clean-build".to_string(),
            artifact_identity: "layer4-candidate".to_string(),
            parent_artifact_identity: Some("layer3-valid".to_string()),
            provider_reference: "layer4-image".to_string(),
            resolved_source_commit: "1111111111111111111111111111111111111111".to_string(),
            recipe_cache_key: Some("layer4-key".to_string()),
            layer3_lineage_identity: None,
            created_at: "2026-07-13T00:00:00Z".to_string(),
        };
        let valid_layer3 = lineage_test_record(
            "layer3-valid",
            3,
            None,
            Some("layer3-key"),
            artifact_kind,
            &environment,
            &architecture,
        );
        let valid_records = BTreeMap::from([("layer3-valid".to_string(), &valid_layer3)]);
        assert_eq!(
            layer3_lineage_identity(
                &candidate,
                &valid_records,
                artifact_kind,
                &environment,
                &architecture,
                false,
            )
            .map(|identity| identity.recipe_cache_key),
            Some("layer3-key".to_string()),
            "{}",
            m66_log_context(&log_path)
        );

        assert_eq!(
            layer3_lineage_identity(
                &candidate,
                &BTreeMap::new(),
                artifact_kind,
                &environment,
                &architecture,
                false,
            ),
            None,
            "missing parent record must fail closed; {}",
            m66_log_context(&log_path)
        );

        let layer4_a = lineage_test_record(
            "layer4-a",
            4,
            Some("layer4-b"),
            Some("a-key"),
            artifact_kind,
            &environment,
            &architecture,
        );
        let layer4_b = lineage_test_record(
            "layer4-b",
            4,
            Some("layer4-a"),
            Some("b-key"),
            artifact_kind,
            &environment,
            &architecture,
        );
        let cyclic_records = BTreeMap::from([
            ("layer4-a".to_string(), &layer4_a),
            ("layer4-b".to_string(), &layer4_b),
        ]);
        let cyclic_candidate = Layer4ParentCandidate {
            parent_artifact_identity: Some("layer4-a".to_string()),
            ..candidate.clone()
        };
        assert_eq!(
            layer3_lineage_identity(
                &cyclic_candidate,
                &cyclic_records,
                artifact_kind,
                &environment,
                &architecture,
                false,
            ),
            None,
            "cyclic lineage must fail closed; {}",
            m66_log_context(&log_path)
        );

        let wrong_architecture = StartingPointArchitecture {
            arch: "aarch64".to_string(),
            ..architecture.clone()
        };
        let wrong_selector_layer3 = lineage_test_record(
            "layer3-valid",
            3,
            None,
            Some("layer3-key"),
            artifact_kind,
            &environment,
            &wrong_architecture,
        );
        let wrong_selector_records =
            BTreeMap::from([("layer3-valid".to_string(), &wrong_selector_layer3)]);
        assert_eq!(
            layer3_lineage_identity(
                &candidate,
                &wrong_selector_records,
                artifact_kind,
                &environment,
                &architecture,
                false,
            ),
            None,
            "cross-architecture lineage must fail closed; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(
            &log_path,
            "valid=true\nmissing=false\ncycle=false\nselector=false",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_git_bundle_plan_hashes_colliding_sanitized_submodule_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "root\n");
        run_git_for_test(root, &["add", "tracked.txt"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "root"]);
        let submodule_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let log_path = write_m66_log(
            "starting_point_git_bundle_plan_hashes_colliding_sanitized_submodule_names",
            format!(
                "root={}\nsubmodule_commit={submodule_commit}\n",
                root.display()
            ),
        );

        let nested_cacheinfo = format!("160000,{submodule_commit},platform/a");
        run_git_for_test(
            root,
            &["update-index", "--add", "--cacheinfo", &nested_cacheinfo],
        );
        run_git_for_test(root, &["commit", "--quiet", "-m", "nested gitlink"]);
        let nested_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let nested_plan =
            plan_starting_point_git_bundles(root, &nested_commit).unwrap_or_else(|error| {
                panic!("nested submodule path must remain supported: {error:#}")
            });
        assert_eq!(
            nested_plan.submodules[0].relative_path,
            PathBuf::from("platform/a"),
            "{}",
            m66_log_context(&log_path)
        );

        let colliding_cacheinfo = format!("160000,{submodule_commit},platform-a");
        run_git_for_test(
            root,
            &["update-index", "--add", "--cacheinfo", &colliding_cacheinfo],
        );
        run_git_for_test(root, &["commit", "--quiet", "-m", "colliding gitlinks"]);
        let colliding_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let colliding_plan = plan_starting_point_git_bundles(root, &colliding_commit)
            .unwrap_or_else(|error| {
                panic!("both valid submodule paths must be accepted: {error:#}")
            });
        let carriers = colliding_plan
            .submodules
            .iter()
            .map(|submodule| {
                assert!(
                    submodule.bundle_name.len() <= 96,
                    "hashed carrier name must remain well below NAME_MAX: {}; {}",
                    submodule.bundle_name,
                    m66_log_context(&log_path)
                );
                (submodule.path.as_str(), submodule.bundle_name.as_str())
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(carriers.len(), 2, "{}", m66_log_context(&log_path));
        assert_ne!(
            carriers.get("platform/a"),
            carriers.get("platform-a"),
            "length-delimited raw paths must have distinct carrier names; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(
            &log_path,
            format!(
                "nested_commit={nested_commit}\ncolliding_commit={colliding_commit}\ncarriers={carriers:?}"
            ),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_git_bundle_plan_rejects_plumbing_created_path_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        run_git_for_test(root, &["init", "--quiet"]);
        run_git_for_test(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "root\n");
        run_git_for_test(root, &["add", "tracked.txt"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "root"]);
        let gitlink_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        let log_path = write_m66_log(
            "starting_point_git_bundle_plan_rejects_plumbing_created_path_escape",
            format!("root={}\ngitlink_commit={gitlink_commit}\n", root.display()),
        );

        for malicious_path in [".", ".."] {
            let mut child = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["mktree", "-z", "--missing"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn git mktree path-escape fixture");
            child
                .stdin
                .as_mut()
                .expect("mktree stdin")
                .write_all(format!("160000 commit {gitlink_commit}\t{malicious_path}\0").as_bytes())
                .expect("write malicious mktree entry");
            let output = child.reliable_wait_with_output().expect("wait for git mktree");
            assert!(
                output.status.success(),
                "fixture must prove git mktree accepts {malicious_path:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let tree = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let commit = run_git_for_test(
                root,
                &["commit-tree", &tree, "-m", "malicious gitlink tree"],
            );
            let error = plan_starting_point_git_bundles(root, &commit)
                .expect_err("plumbing-created path escape must be rejected before host join");
            append_m66_log(
                &log_path,
                format!("path={malicious_path:?} tree={tree} commit={commit} error={error:#}"),
            );
            assert!(
                format!("{error:#}").contains("unsafe submodule path"),
                "unexpected path validation error: {error:#}; {}",
                m66_log_context(&log_path)
            );
        }

        for ambiguous_path in [
            "nested/./module",
            "nested/../module",
            "nested\\module",
            "C:/module",
        ] {
            let error = validate_starting_point_submodule_path(root, ambiguous_path)
                .expect_err("ambiguous cross-platform path must be rejected");
            append_m66_log(
                &log_path,
                format!("path={ambiguous_path:?} error={error:#}"),
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_git_bundle_cache_rebuilds_corrupt_and_missing_carriers() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let submodule = root.join("platform");
        std::fs::create_dir_all(&submodule).unwrap();
        run_git_for_test(&submodule, &["init", "--quiet"]);
        run_git_for_test(
            &submodule,
            &["config", "user.email", "ah-test@example.invalid"],
        );
        run_git_for_test(&submodule, &["config", "user.name", "ah-test"]);
        write_file(&submodule.join("platform.txt"), "platform\n");
        run_git_for_test(&submodule, &["add", "platform.txt"]);
        run_git_for_test(&submodule, &["commit", "--quiet", "-m", "platform"]);
        let submodule_commit = run_git_for_test(&submodule, &["rev-parse", "HEAD"]);

        run_git_for_test(&root, &["init", "--quiet"]);
        run_git_for_test(&root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(&root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "parent\n");
        run_git_for_test(&root, &["add", "tracked.txt"]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "parent"]);
        write_file(
            &root.join(".gitmodules"),
            "[submodule \"platform\"]\n\tpath = platform\n\turl = ./platform\n",
        );
        run_git_for_test(&root, &["add", ".gitmodules"]);
        let cacheinfo = format!("160000,{submodule_commit},platform");
        run_git_for_test(&root, &["update-index", "--add", "--cacheinfo", &cacheinfo]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "root"]);
        let commit = run_git_for_test(&root, &["rev-parse", "HEAD"]);
        let plan = plan_starting_point_git_bundles(&root, &commit).unwrap();
        let log_path = write_m66_log(
            "starting_point_git_bundle_cache_rebuilds_corrupt_and_missing_carriers",
            format!(
                "root={}\ncommit={commit}\nsubmodule_commit={submodule_commit}\n\
                 source_identity={}\n",
                root.display(),
                plan.source_identity
            ),
        );

        materialize_starting_point_git_bundles(&plan).unwrap();
        let bundle_root = plan.bundle_root();
        let submodule_bundle = bundle_root.join(&plan.submodules[0].bundle_name);
        write_file(&bundle_root.join("superproject.bundle"), "corrupt bundle\n");
        std::fs::remove_file(&submodule_bundle).unwrap();
        append_m66_log(
            &log_path,
            "corrupted=superproject.bundle\nremoved=submodule bundle",
        );

        materialize_starting_point_git_bundles(&plan).unwrap();
        validate_starting_point_git_bundles(&plan, &bundle_root).unwrap_or_else(|error| {
            panic!(
                "rebuilt carriers must validate: {error:#}; {}",
                m66_log_context(&log_path)
            )
        });
        assert!(submodule_bundle.is_file(), "{}", m66_log_context(&log_path));
        assert_ne!(
            std::fs::read(bundle_root.join("superproject.bundle")).unwrap(),
            b"corrupt bundle\n",
            "{}",
            m66_log_context(&log_path)
        );
        append_m66_log(&log_path, "rebuilt_and_verified=true");

        let parent_commit = run_git_for_test(&root, &["rev-parse", &format!("{commit}^")]);
        let thin_bundle = tmp.path().join("thin-superproject.bundle");
        let excluded_parent = format!("^{parent_commit}");
        run_git_for_test(
            &root,
            &[
                "bundle",
                "create",
                thin_bundle.to_str().unwrap(),
                "HEAD",
                &excluded_parent,
            ],
        );
        std::fs::copy(&thin_bundle, bundle_root.join("superproject.bundle")).unwrap();
        let thin_error = validate_starting_point_git_bundles(&plan, &bundle_root)
            .expect_err("thin carrier with host-only prerequisites must be rejected");
        append_m66_log(&log_path, format!("thin_bundle_error={thin_error:#}"));
        materialize_starting_point_git_bundles(&plan).unwrap();
        validate_starting_point_git_bundles(&plan, &bundle_root).unwrap_or_else(|error| {
            panic!(
                "thin carrier must be rebuilt as self-contained: {error:#}; {}",
                m66_log_context(&log_path)
            )
        });
        append_m66_log(&log_path, "thin_bundle_rebuilt_and_verified=true");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_git_bundle_verification_is_host_independent_for_sha256() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sha256-repo");
        std::fs::create_dir_all(&root).unwrap();
        run_git_for_test(&root, &["init", "--quiet", "--object-format=sha256"]);
        run_git_for_test(&root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(&root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "sha256 carrier\n");
        run_git_for_test(&root, &["add", "tracked.txt"]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "sha256 carrier"]);
        let commit = run_git_for_test(&root, &["rev-parse", "HEAD"]);
        let plan = plan_starting_point_git_bundles(&root, &commit).unwrap();
        let log_path = write_m66_log(
            "starting_point_git_bundle_verification_is_host_independent_for_sha256",
            format!(
                "root={}\ncommit={commit}\nsource_identity={}\n",
                root.display(),
                plan.source_identity
            ),
        );

        assert_eq!(
            git_object_format_for_oid(&commit).unwrap(),
            "sha256",
            "{}",
            m66_log_context(&log_path)
        );
        materialize_starting_point_git_bundles(&plan).unwrap();
        std::fs::remove_dir_all(root.join(".git")).unwrap();
        validate_starting_point_git_bundles(&plan, &plan.bundle_root()).unwrap_or_else(|error| {
            panic!(
                "self-contained SHA-256 carriers must verify without host objects: {error:#}; {}",
                m66_log_context(&log_path)
            )
        });
        assert!(
            git_object_format_for_oid("not-an-object-id").is_err(),
            "malformed object IDs must fail closed; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(&log_path, "host_repository_removed=true\nvalidated=true");
    }

    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn starting_point_git_bundle_cache_rejects_symlink_and_file_type_attacks() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        run_git_for_test(&root, &["init", "--quiet"]);
        run_git_for_test(&root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git_for_test(&root, &["config", "user.name", "ah-test"]);
        write_file(&root.join("tracked.txt"), "root\n");
        run_git_for_test(&root, &["add", "tracked.txt"]);
        run_git_for_test(&root, &["commit", "--quiet", "-m", "root"]);
        let commit = run_git_for_test(&root, &["rev-parse", "HEAD"]);
        let plan = plan_starting_point_git_bundles(&root, &commit).unwrap();
        let log_path = write_m66_log(
            "starting_point_git_bundle_cache_rejects_symlink_and_file_type_attacks",
            format!(
                "root={}\ncommit={commit}\nsource_identity={}\n",
                root.display(),
                plan.source_identity
            ),
        );

        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        let bundle_root = plan.bundle_root();
        let external_bundle_root = tmp.path().join("external-valid-cache");
        std::fs::rename(&bundle_root, &external_bundle_root).unwrap();
        symlink(&external_bundle_root, &bundle_root).unwrap();
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert!(
            std::fs::symlink_metadata(&bundle_root).unwrap().file_type().is_dir(),
            "stable cache root symlink must be replaced with a real directory; {}",
            m66_log_context(&log_path)
        );
        assert!(
            external_bundle_root.join("superproject.bundle").is_file(),
            "removing a poisoned cache symlink must not traverse into its target; {}",
            m66_log_context(&log_path)
        );

        let external_manifest = tmp.path().join("external-manifest.tsv");
        std::fs::write(&external_manifest, plan.manifest.as_bytes()).unwrap();
        std::fs::remove_file(bundle_root.join("manifest.tsv")).unwrap();
        symlink(&external_manifest, bundle_root.join("manifest.tsv")).unwrap();
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert!(
            std::fs::symlink_metadata(bundle_root.join("manifest.tsv"))
                .unwrap()
                .file_type()
                .is_file(),
            "manifest symlink must be rejected even when its target has expected bytes; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            std::fs::read(&external_manifest).unwrap(),
            plan.manifest.as_bytes(),
            "cache repair must not modify an external symlink target; {}",
            m66_log_context(&log_path)
        );

        let marker_path = bundle_root.join(STARTING_POINT_CHECKOUT_MARKER_FILE);
        std::fs::write(
            &marker_path,
            format!(
                "{STARTING_POINT_CHECKOUT_MARKER_VERSION}\n{}\n",
                "f".repeat(64)
            ),
        )
        .unwrap();
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert_eq!(
            std::fs::read(&marker_path).unwrap(),
            plan.checkout_marker,
            "tampered marker bytes must force a cache rebuild; {}",
            m66_log_context(&log_path)
        );

        let external_marker = tmp.path().join("external-checkout-marker");
        std::fs::write(&external_marker, &plan.checkout_marker).unwrap();
        std::fs::set_permissions(&external_marker, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&marker_path).unwrap();
        symlink(&external_marker, &marker_path).unwrap();
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert!(
            std::fs::symlink_metadata(&marker_path).unwrap().file_type().is_file(),
            "marker symlink must be rebuilt as a real file; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            std::fs::read(&external_marker).unwrap(),
            plan.checkout_marker,
            "marker repair must not modify a symlink target; {}",
            m66_log_context(&log_path)
        );

        std::fs::set_permissions(&marker_path, std::fs::Permissions::from_mode(0o4600)).unwrap();
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert_eq!(
            std::fs::symlink_metadata(&marker_path).unwrap().permissions().mode() & 0o7777,
            0o600,
            "marker cache mode including special bits must force a rebuild; {}",
            m66_log_context(&log_path)
        );

        std::fs::remove_file(&marker_path).unwrap();
        std::fs::hard_link(&external_marker, &marker_path).unwrap();
        assert_eq!(std::fs::metadata(&marker_path).unwrap().nlink(), 2);
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert_eq!(
            std::fs::symlink_metadata(&marker_path).unwrap().nlink(),
            1,
            "hard-linked marker cache must be rebuilt as a private single-link file; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            std::fs::symlink_metadata(&marker_path).unwrap().uid(),
            // SAFETY: geteuid is a thread-safe process identity query.
            unsafe { libc::geteuid() },
            "rebuilt marker cache must belong to the current user; {}",
            m66_log_context(&log_path)
        );

        let external_temp_target = tmp.path().join("external-temp-target");
        std::fs::create_dir(&external_temp_target).unwrap();
        let stale_temp = bundle_root
            .parent()
            .unwrap()
            .join(format!(".{}.attacker.tmp", plan.source_identity));
        symlink(&external_temp_target, &stale_temp).unwrap();
        drop(materialize_starting_point_git_bundles(&plan).unwrap());
        assert!(
            std::fs::symlink_metadata(&stale_temp).is_err(),
            "stale temporary symlink must be removed; {}",
            m66_log_context(&log_path)
        );
        assert!(
            external_temp_target.is_dir(),
            "stale cleanup must not traverse a symlink target; {}",
            m66_log_context(&log_path)
        );

        let lock_path =
            bundle_root.parent().unwrap().join(format!("{}.lock", plan.source_identity));
        let lock_before = std::fs::metadata(&lock_path).unwrap();
        let first_host_files = materialize_starting_point_git_bundles(&plan).unwrap();
        let second_started = Instant::now();
        let second_host_files = materialize_starting_point_git_bundles(&plan).unwrap();
        let second_elapsed = second_started.elapsed();
        let carrier_paths = |host_files: &[StageHostFile]| {
            host_files
                .iter()
                .map(|host_file| (host_file.source.clone(), host_file.dest.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            carrier_paths(&first_host_files),
            carrier_paths(&second_host_files),
            "same-identity callers must reuse the published carrier paths; {}",
            m66_log_context(&log_path)
        );
        assert!(
            second_elapsed < Duration::from_secs(2),
            "a completed materialization result must not retain the cache lock; elapsed={second_elapsed:?}; {}",
            m66_log_context(&log_path)
        );
        let contender =
            std::fs::OpenOptions::new().read(true).write(true).open(&lock_path).unwrap();
        contender.try_lock_exclusive().unwrap_or_else(|error| {
            panic!(
                "carrier lock must release before the caller consumes host files: {error}; {}",
                m66_log_context(&log_path)
            )
        });
        FileExt::unlock(&contender).unwrap();
        let lock_after = std::fs::metadata(&lock_path).unwrap();
        assert_eq!(
            (lock_before.dev(), lock_before.ino()),
            (lock_after.dev(), lock_after.ino()),
            "advisory lock inode must persist across cache operations; {}",
            m66_log_context(&log_path)
        );

        std::fs::remove_file(&lock_path).unwrap();
        let lock_victim = tmp.path().join("lock-victim");
        std::fs::write(&lock_victim, b"must remain untouched\n").unwrap();
        symlink(&lock_victim, &lock_path).unwrap();
        let error = match materialize_starting_point_git_bundles(&plan) {
            Ok(_) => panic!(
                "bundle lock symlink must be rejected; {}",
                m66_log_context(&log_path)
            ),
            Err(error) => error,
        };
        assert_eq!(
            std::fs::read(&lock_victim).unwrap(),
            b"must remain untouched\n",
            "opening a lock must not follow an attacker-controlled symlink; {}",
            m66_log_context(&log_path)
        );

        let parent_attack_repo = tmp.path().join("parent-attack-repo");
        std::fs::create_dir(&parent_attack_repo).unwrap();
        run_git_for_test(&parent_attack_repo, &["init", "--quiet"]);
        run_git_for_test(
            &parent_attack_repo,
            &["config", "user.email", "ah-test@example.invalid"],
        );
        run_git_for_test(&parent_attack_repo, &["config", "user.name", "ah-test"]);
        write_file(&parent_attack_repo.join("tracked.txt"), "root\n");
        run_git_for_test(&parent_attack_repo, &["add", "tracked.txt"]);
        run_git_for_test(&parent_attack_repo, &["commit", "--quiet", "-m", "root"]);
        let parent_attack_commit = run_git_for_test(&parent_attack_repo, &["rev-parse", "HEAD"]);
        let external_parent = tmp.path().join("external-cache-parent");
        std::fs::create_dir(&external_parent).unwrap();
        symlink(&external_parent, parent_attack_repo.join("target")).unwrap();
        let parent_attack_plan =
            plan_starting_point_git_bundles(&parent_attack_repo, &parent_attack_commit).unwrap();
        let parent_error = materialize_starting_point_git_bundles(&parent_attack_plan)
            .expect_err("symlinked bundle-cache parent must be rejected");
        assert_eq!(
            std::fs::read_dir(&external_parent).unwrap().count(),
            0,
            "bundle cache setup must not write through a symlinked parent; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(&log_path, format!("lock_symlink_error={error:#}\nPASSED"));
        append_m66_log(&log_path, format!("parent_symlink_error={parent_error:#}"));
    }

    #[test]
    #[serial_test::serial(env, starting_point_bundle_cache)]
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
        let plan = plan_starting_point_git_bundles(&root, &commit).unwrap();
        let log_path = write_m66_log(
            "starting_point_git_bundle_preparation_is_concurrent_safe",
            format!(
                "root={}\ncommit={commit}\nsource_identity={}\n",
                root.display(),
                plan.source_identity
            ),
        );
        std::fs::create_dir_all(plan.bundle_root()).unwrap();
        write_file(
            &plan.bundle_root().join("superproject.bundle"),
            "partial bundle must never be consumed\n",
        );

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let root = root.clone();
            let commit = commit.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let plan = plan_starting_point_git_bundles(&root, &commit)?;
                let host_files = materialize_starting_point_git_bundles(&plan)?;
                validate_starting_point_git_bundles(&plan, &plan.bundle_root())?;
                Ok::<_, anyhow::Error>(
                    host_files.iter().map(|host_file| host_file.source.clone()).collect::<Vec<_>>(),
                )
            }));
        }

        let mut sources = Vec::new();
        for handle in handles {
            sources.push(
                handle
                    .join()
                    .expect("bundle preparation thread should not panic")
                    .unwrap_or_else(|error| {
                        panic!(
                            "concurrent bundle preparation should succeed: {error:#}; {}",
                            m66_log_context(&log_path)
                        )
                    }),
            );
        }

        assert_eq!(
            sources[0], sources[1],
            "concurrent callers must publish and reuse the same stable carrier paths"
        );
        assert!(
            plan.bundle_root().join("superproject.bundle").is_file(),
            "stable bundle directory should be published atomically; {}",
            m66_log_context(&log_path)
        );
        let lock_path = plan
            .bundle_root()
            .parent()
            .unwrap()
            .join(format!("{}.lock", plan.source_identity));
        let lock_file =
            std::fs::OpenOptions::new().read(true).write(true).open(&lock_path).unwrap();
        lock_file.try_lock_exclusive().unwrap_or_else(|error| {
            panic!(
                "bundle advisory lock must be released: {error}; {}",
                m66_log_context(&log_path)
            )
        });
        FileExt::unlock(&lock_file).unwrap();
        assert!(
            std::fs::read_dir(plan.bundle_root().parent().unwrap())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp")),
            "atomic publication must leave no partial carrier directories; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(&log_path, format!("sources={sources:?}\nvalidated=true"));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn derived_explicit_layer4_uses_recipe_stage_without_project_specific_name() {
        let log_path = write_m66_log(
            "derived_explicit_layer4_uses_recipe_stage_without_project_specific_name",
            "validating generic explicit Layer-4 derivation\n",
        );
        let recipe_toml = r#"
[recipe]
name = "portable-project"
description = "portable project"
output_image_pattern = "portable-{family}-{project}"

[base]
image = "portable-base:latest"
family = "linux-nixos-24.11"

[[layer3.stage]]
name = "dependencies"
script = "stages/dependencies.sh"

[layer3.stage.idempotence.check]
script = "stages/dependencies-check.sh"
[layer3.stage.idempotence.repair]
script = "stages/dependencies.sh"
[layer3.stage.idempotence.verify]
script = "stages/dependencies-verify.sh"

[[layer4.stage]]
name = "checkout-and-build"
script = "stages/checkout-and-build.sh"

[layer4.stage.idempotence.check]
script = "stages/checkout-check.sh"
[layer4.stage.idempotence.repair]
script = "stages/checkout-and-build.sh"
[layer4.stage.idempotence.verify]
script = "stages/checkout-verify.sh"

[[layer4.stage]]
name = "post-build"
script = "stages/post-build.sh"

[layer4.stage.idempotence.check]
script = "stages/post-build-check.sh"
[layer4.stage.idempotence.repair]
script = "stages/post-build.sh"
[layer4.stage.idempotence.verify]
script = "stages/post-build-verify.sh"

[[layer4.stage.host_file]]
source = "carriers/post-build-tool"
dest = "/tmp/portable/post-build-tool"
mode = "0755"
strip = false
cache_key = "content"
optional = false

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(recipe_toml).expect("generic explicit recipe parses");
        let recipe_root = tempfile::tempdir().expect("create generic recipe root");
        for script in [
            "dependencies.sh",
            "dependencies-check.sh",
            "dependencies-verify.sh",
            "checkout-and-build.sh",
            "checkout-check.sh",
            "checkout-verify.sh",
            "post-build.sh",
            "post-build-check.sh",
            "post-build-verify.sh",
        ] {
            write_file(
                &recipe_root.path().join("stages").join(script),
                &format!("#!/bin/sh\necho {script}\n"),
            );
        }
        write_file(
            &recipe_root.path().join("carriers/post-build-tool"),
            "post-build-tool-v1\n",
        );
        let carrier = StageHostFile {
            source: "target/generated/source.bundle".to_string(),
            dest: "/tmp/portable/source.bundle".to_string(),
            mode: "0644".to_string(),
            strip: false,
            cache_key: HostFileCacheKeyMode::Metadata,
            optional: false,
        };

        let derived = derived_starting_point_recipe(
            &recipe,
            "portable-layer3:immutable",
            "startingpoint-deadbee",
            "clean",
            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            vec![carrier.clone()],
        )
        .expect("derive generic Layer-4 recipe");
        append_m66_log(&log_path, format!("derived={derived:#?}\n"));

        assert_eq!(derived.stages.len(), 2, "{}", m66_log_context(&log_path));
        let stage = &derived.stages[0];
        assert_eq!(
            stage.name,
            "checkout-and-build",
            "generic derivation must not require an Agent Harbor-specific stage name; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            stage.env.0.get("AH_STARTING_POINT_REF").map(String::as_str),
            Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"),
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(stage.host_files.len(), 1, "{}", m66_log_context(&log_path));
        let derived_carrier = &stage.host_files[0];
        assert_eq!(derived_carrier.source, carrier.source);
        assert_eq!(derived_carrier.dest, carrier.dest);
        assert_eq!(derived_carrier.mode, carrier.mode);
        assert_eq!(derived_carrier.strip, carrier.strip);
        assert_eq!(derived_carrier.cache_key, carrier.cache_key);
        assert_eq!(derived_carrier.optional, carrier.optional);
        assert!(
            stage
                .host_files
                .iter()
                .all(|host_file| !host_file.source.contains("agent-harbor")),
            "generic derivation injected an Agent Harbor-specific helper; {}",
            m66_log_context(&log_path)
        );
        let post_build = &derived.stages[1];
        assert_eq!(
            post_build.name,
            "post-build",
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            post_build.host_files.len(),
            1,
            "later Layer-4 stages must retain their declared carriers; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(post_build.host_files[0].source, "carriers/post-build-tool");

        let materialization_key = || {
            starting_point_materialization_key(StartingPointMaterializationKeyInput {
                recipe_bytes: recipe_toml.as_bytes(),
                recipe: &recipe,
                recipe_root: recipe_root.path(),
                mode: "clean",
                target_ref: "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
                sha_output: "deadbee",
                layer3_fingerprint: Some("layer3-cache-key"),
                ah_digest: "sha256:portable-ah",
                additional_host_files: std::slice::from_ref(&carrier),
                checkout_marker: None,
            })
        };
        let before = materialization_key();
        write_file(
            &recipe_root.path().join("stages/post-build-verify.sh"),
            "#!/bin/sh\necho post-build-verify-v2\n",
        );
        let after_action = materialization_key();
        append_m66_log(
            &log_path,
            format!(
                "materialization_key_before={before}\n\
                 materialization_key_after_later_action={after_action}\n"
            ),
        );
        assert_ne!(
            before,
            after_action,
            "a later generic Layer-4 action must participate in materialization identity; {}",
            m66_log_context(&log_path)
        );

        write_file(
            &recipe_root.path().join("stages/post-build-verify.sh"),
            "#!/bin/sh\necho post-build-verify.sh\n",
        );
        assert_eq!(
            materialization_key(),
            before,
            "restoring the later action must restore the materialization identity; {}",
            m66_log_context(&log_path)
        );
        write_file(
            &recipe_root.path().join("carriers/post-build-tool"),
            "post-build-tool-v2\n",
        );
        let after_carrier = materialization_key();
        append_m66_log(
            &log_path,
            format!("materialization_key_after_later_carrier={after_carrier}\n"),
        );
        assert_ne!(
            before,
            after_carrier,
            "a later generic Layer-4 content carrier must participate in materialization identity; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn production_derived_layer4_dockerfile_obeys_starting_point_layer_budget() {
        const EXPECTED_LAYER2_MAX_LAYERS: u64 = 48;
        const EXPECTED_DOWNSTREAM_RESERVE: u64 = 77;
        const EXPECTED_SUPPORTED_IMAGE_LAYERS: u64 = 125;
        const EXPECTED_OVERLAY2_MAX_DEPTH: u64 = 128;
        const EXPECTED_LAYER2_5_FILESYSTEM_LAYERS: u64 = 17;
        const EXPECTED_LAYER3_FILESYSTEM_LAYERS: u64 = 6;
        // Depth of the Layer-4 stages once only their MANDATORY host-file
        // carriers are rendered. This part of the measurement is identical on
        // every host, so it is the half that can act as a drift sentinel.
        const EXPECTED_LAYER4_MANDATORY_FILESYSTEM_LAYERS: u64 = 26;
        // `.ah/devcontainer-recipe.toml` declares exactly one `optional = true`
        // carrier -- the locally built `ah` binary at
        // `${CARGO_TARGET_DIR:-target}/debug/ah`. Pin the count so a new
        // optional carrier cannot enter the image without its worst-case COPY
        // budget being reviewed.
        const EXPECTED_LAYER4_OPTIONAL_HOST_FILES: u64 = 1;
        // `append_stage_host_files` in crates/ah-vm-recipe/src/docker.rs emits
        // exactly `RUN mkdir -p`, `COPY` and `RUN chmod` for every carrier that
        // materializes, and all three are counted as filesystem layers. This is
        // not taken on trust: because the optional carrier is deliberately never
        // rendered below, the measurement alone would keep passing if the
        // renderer's per-carrier cost changed, so the calibration render pins
        // this constant against the real renderer (see
        // `measured_layers_per_host_file`).
        const LAYERS_PER_MATERIALIZED_HOST_FILE: u64 = 3;
        // The budget must bound the WORST case, i.e. the checkout marker
        // carrier's private mkdir/COPY/chmod sequence plus every optional
        // carrier present, while retaining 25 layers of future image-depth
        // headroom.
        const EXPECTED_LAYER4_FILESYSTEM_LAYERS: u64 = 29;
        const _: () = assert!(
            EXPECTED_LAYER4_FILESYSTEM_LAYERS
                == EXPECTED_LAYER4_MANDATORY_FILESYSTEM_LAYERS
                    + LAYERS_PER_MATERIALIZED_HOST_FILE * EXPECTED_LAYER4_OPTIONAL_HOST_FILES,
            "the reviewed worst-case Layer-4 depth must equal the mandatory depth plus its optional carriers"
        );
        const EXPECTED_LAYER4_HOST_FILES: usize = 6;
        const MINIMUM_FUTURE_HEADROOM: u64 = 24;

        struct MeasuredBudget {
            layer2_max: u64,
            downstream_reserve: u64,
            supported_image_layers: u64,
            overlay2_max_depth: u64,
            layer2_5: u64,
            layer3: u64,
            layer4: u64,
            layer4_mandatory: u64,
            layer4_optional_host_files: u64,
            layers_per_materialized_host_file: u64,
            layer4_host_files: usize,
            known_chain_depth: u64,
            future_headroom: u64,
        }

        let mut evidence = String::new();
        let result = (|| -> anyhow::Result<MeasuredBudget> {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .canonicalize()
                .context("canonicalize Agent Harbor workspace root")?;
            let system = match std::env::consts::ARCH {
                "x86_64" => "x86_64-linux",
                "aarch64" => "aarch64-linux",
                architecture => {
                    anyhow::bail!("unsupported production Layer-2 architecture: {architecture}")
                }
            };
            let nix_expression = format!(
                r#"
let
  system = "{system}";
  flake = builtins.getFlake ("git+file://" + toString ./.);
  upstreamPkgs = import flake.inputs.nixpkgs {{ inherit system; }};
  pkgs = upstreamPkgs // {{
    dockerTools = upstreamPkgs.dockerTools // {{
      buildLayeredImage = args: args;
    }};
  }};
  module = import ./nix/sc28-devcontainer-images.nix {{ lib = upstreamPkgs.lib; }};
  image = (module.perSystem {{
    inherit pkgs;
    config = {{
      legacyPackages = flake.legacyPackages.${{system}};
      devShells = flake.devShells.${{system}};
    }};
  }}).packages.ah-devcontainer-nixos-base;
in
{{
  maxLayers = image.maxLayers or null;
  labels = image.config.Labels or {{}};
}}
"#
            );
            // The expression reads the flake (`builtins.getFlake`) through
            // `nix eval`: enable both features here rather than depend on the
            // host's `nix.conf` having them on.
            let nix_output = std::process::Command::new("nix")
                .args([
                    "--extra-experimental-features",
                    "nix-command flakes",
                    "eval",
                    "--json",
                    "--impure",
                    "--expr",
                    &nix_expression,
                ])
                .current_dir(&root)
                .reliable_output()
                .context("evaluate production Layer-2 budget")?;
            evidence.push_str(&format!(
                "nix-status={}\nnix-stdout={}\nnix-stderr={}\n",
                nix_output.status,
                String::from_utf8_lossy(&nix_output.stdout),
                String::from_utf8_lossy(&nix_output.stderr)
            ));
            anyhow::ensure!(nix_output.status.success(), "Nix Layer-2 evaluation failed");
            let layer2: serde_json::Value = serde_json::from_slice(&nix_output.stdout)
                .context("parse production Layer-2 budget JSON")?;
            let layer2_max = layer2["maxLayers"]
                .as_u64()
                .context("production Layer-2 maxLayers was not an unsigned integer")?;
            let labels = layer2["labels"]
                .as_object()
                .context("production Layer-2 labels were not an object")?;
            let label_u64 = |name: &str| -> anyhow::Result<u64> {
                labels
                    .get(name)
                    .and_then(serde_json::Value::as_str)
                    .with_context(|| format!("production Layer-2 label {name} was absent"))?
                    .parse::<u64>()
                    .with_context(|| format!("production Layer-2 label {name} was not numeric"))
            };
            let downstream_reserve =
                label_u64("com.agent-harbor.layer-budget.downstream-reserved-layers")?;
            let supported_image_layers =
                label_u64("com.agent-harbor.layer-budget.supported-image-max-layers")?;
            let overlay2_max_depth = label_u64("com.agent-harbor.layer-budget.overlay2-max-depth")?;

            let mut render_recipe_layers = |label: &str,
                                            recipe_path: &Path,
                                            recipe_root: &Path,
                                            stage_index: Option<usize>|
             -> anyhow::Result<u64> {
                let recipe_text = std::fs::read_to_string(recipe_path)
                    .with_context(|| format!("read {}", recipe_path.display()))?;
                let recipe = Recipe::from_str(&recipe_text)
                    .with_context(|| format!("parse {}", recipe_path.display()))?;
                let context = tempfile::tempdir()
                    .with_context(|| format!("create {label} render context"))?;
                let outcome = ah_vm_recipe::build_devcontainer_image(
                    &recipe,
                    recipe_root,
                    &format!("ah-{label}-budget-test:latest"),
                    &ah_vm_recipe::DockerBuildOptions {
                        build_context_dir: Some(context.path().join("context")),
                        render_only: true,
                        ..ah_vm_recipe::DockerBuildOptions::default()
                    },
                )
                .with_context(|| format!("render production {label} Dockerfile"))?;
                let stage_depths =
                    generated_dockerfile_stage_filesystem_layers(&outcome.dockerfile)?;
                let layers = match stage_index {
                    Some(index) => *stage_depths.get(index).with_context(|| {
                        format!("production {label} Dockerfile has no stage at index {index}")
                    })?,
                    None => {
                        *stage_depths.last().context("generated Dockerfile has no build stages")?
                    }
                };
                evidence.push_str(&format!(
                        "\n{label}-filesystem-layers={layers}\n{label}-stage-depths={stage_depths:?}\n{label}-dockerfile:\n{}\n",
                        outcome.dockerfile
                    ));
                Ok(layers)
            };
            let agents_root = root.join("packaging/devcontainers/agents-base");
            let layer2_5 = render_recipe_layers(
                "layer2-5",
                &agents_root.join("vm-recipe.toml"),
                &agents_root,
                None,
            )?;
            let recipe_path = root.join(".ah/devcontainer-recipe.toml");
            let recipe_text = std::fs::read_to_string(&recipe_path)
                .with_context(|| format!("read {}", recipe_path.display()))?;
            let recipe = Recipe::from_str(&recipe_text)
                .with_context(|| format!("parse {}", recipe_path.display()))?;
            anyhow::ensure!(
                recipe.base.kind == BaseKind::Devcontainer,
                "production project recipe must remain a devcontainer recipe"
            );
            // A full-graph render also contains the source carrier and Layer 4.
            // The first generated stage is the separately published dependency
            // image and therefore is the only depth charged to Layer 3.
            let layer3 = render_recipe_layers("layer3", &recipe_path, &root, Some(0))?;

            let git_output = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["rev-parse", "--verify", "HEAD^{commit}"])
                .reliable_output()
                .context("resolve production starting-point commit")?;
            evidence.push_str(&format!(
                "git-status={}\ngit-stdout={}git-stderr={}\n",
                git_output.status,
                String::from_utf8_lossy(&git_output.stdout),
                String::from_utf8_lossy(&git_output.stderr)
            ));
            anyhow::ensure!(git_output.status.success(), "git rev-parse failed");
            let commit = String::from_utf8(git_output.stdout)?.trim().to_string();
            anyhow::ensure!(commit.len() >= 12, "resolved commit is unexpectedly short");

            let additional_host_files =
                prepare_starting_point_git_bundles(&root, &commit, &commit[..12])?;
            let layer4_recipe = derived_starting_point_recipe(
                &recipe,
                "ah-layer3-budget-parent:latest",
                "layer4-budget-test",
                "clean",
                &commit,
                additional_host_files,
            )?;
            let host_file_count = layer4_recipe.stages[0].host_files.len();

            // `.ah/devcontainer-recipe.toml` declares the locally built `ah`
            // binary as an `optional = true` carrier, and
            // `materialize_stage_host_files` silently skips an optional carrier
            // whose source is absent. Rendering the recipe exactly as declared
            // would therefore measure a depth that depends on whether this
            // workspace happens to have built `ah`: the `just test-rust*`
            // recipes build it through their `build-rust-test-binaries`
            // prerequisite, while the CI `test-rust-unit-shard` recipe
            // deliberately does not, "because library-unit tests must not
            // depend on it". A `--lib` unit test must not silently depend on it
            // either, so render only the mandatory carriers -- identical on
            // every host -- and account for the optional carriers explicitly
            // against the reviewed worst case.
            // Walk exactly the stage set the renderer walks.
            // `materialize_stage_host_files` iterates
            // `docker_execution_stages(recipe, FullGraph)`, i.e.
            // `Recipe::execution_stages`; `derived_starting_point_recipe`
            // clears both explicit stage groups and moves the derived stages
            // into `recipe.stages`, so `execution_stages()` is `stages` here.
            // Using the renderer's own accessor keeps the two in step if that
            // ever stops being true, instead of charging three layers for an
            // optional carrier that is never rendered.
            let optional_host_files = layer4_recipe
                .execution_stages()
                .into_iter()
                .flat_map(|stage| stage.host_files.iter())
                .filter(|host_file| host_file.optional)
                .count() as u64;
            let mut mandatory_recipe = layer4_recipe.clone();
            for stage in &mut mandatory_recipe.stages {
                stage.host_files.retain(|host_file| !host_file.optional);
            }

            let context = tempfile::tempdir().context("create Layer-4 render context")?;
            let outcome = ah_vm_recipe::build_devcontainer_image(
                &mandatory_recipe,
                &root,
                "ah-layer4-budget-test:latest",
                &ah_vm_recipe::DockerBuildOptions {
                    build_context_dir: Some(context.path().join("context")),
                    render_only: true,
                    ..ah_vm_recipe::DockerBuildOptions::default()
                },
            )
            .context("render production-derived Layer-4 Dockerfile")?;
            let mandatory_filesystem_layers =
                generated_dockerfile_final_stage_filesystem_layers(&outcome.dockerfile)?;

            // Calibrate `LAYERS_PER_MATERIALIZED_HOST_FILE` against the real
            // renderer. The optional carrier is skipped in every environment
            // this test exercises, so the arithmetic below would silently
            // diverge from reality if `append_stage_host_files` ever stopped
            // emitting exactly `RUN mkdir -p` / `COPY` / `RUN chmod` per
            // materialized carrier. Render the mandatory recipe once more with
            // one extra MANDATORY carrier -- a synthetic probe whose source is
            // guaranteed to exist, appended to the same final stage that
            // carries the real optional entry -- and measure the depth delta.
            // The probe lives in its own recipe clone, its own build context
            // and its own temporary directory, so it cannot perturb the
            // measurement above or leak into the production render.
            let calibration_context = tempfile::tempdir()
                .context("create Layer-4 host-file calibration render context")?;
            let calibration_source = calibration_context.path().join("layer4-carrier-probe");
            std::fs::write(&calibration_source, b"layer4-carrier-probe\n")
                .context("write Layer-4 host-file calibration probe")?;
            let mut calibration_recipe = mandatory_recipe.clone();
            calibration_recipe
                .stages
                .last_mut()
                .context("derived Layer-4 recipe declares no stages to calibrate against")?
                .host_files
                .push(StageHostFile {
                    // Same shape as the real optional carrier (an executable
                    // blob under the build root), minus `strip`, which changes
                    // the copied bytes but never the instruction count.
                    source: calibration_source.to_string_lossy().into_owned(),
                    dest: "/tmp/ah-vm-build/layer4-carrier-probe".to_string(),
                    mode: "0755".to_string(),
                    strip: false,
                    cache_key: HostFileCacheKeyMode::Content,
                    optional: false,
                });
            let calibration_outcome = ah_vm_recipe::build_devcontainer_image(
                &calibration_recipe,
                &root,
                "ah-layer4-carrier-calibration-test:latest",
                &ah_vm_recipe::DockerBuildOptions {
                    build_context_dir: Some(calibration_context.path().join("context")),
                    render_only: true,
                    ..ah_vm_recipe::DockerBuildOptions::default()
                },
            )
            .context("render Layer-4 host-file calibration Dockerfile")?;
            let calibration_filesystem_layers = generated_dockerfile_final_stage_filesystem_layers(
                &calibration_outcome.dockerfile,
            )?;
            let measured_layers_per_host_file = calibration_filesystem_layers
                .checked_sub(mandatory_filesystem_layers)
                .with_context(|| {
                    format!(
                        "adding one mandatory Layer-4 carrier reduced the rendered final-stage depth from {mandatory_filesystem_layers} to {calibration_filesystem_layers}"
                    )
                })?;

            let filesystem_layers = mandatory_filesystem_layers
                + LAYERS_PER_MATERIALIZED_HOST_FILE * optional_host_files;
            evidence.push_str(&format!(
                "workspace={}\ncommit={commit}\nhost-file-count={host_file_count}\noptional-host-file-count={optional_host_files}\nmandatory-filesystem-layer-count={mandatory_filesystem_layers}\ncalibration-filesystem-layer-count={calibration_filesystem_layers}\nmeasured-layers-per-materialized-host-file={measured_layers_per_host_file}\nworst-case-filesystem-layer-count={filesystem_layers}\n\ngenerated-dockerfile:\n{}\n\ncalibration-dockerfile:\n{}",
                root.display(),
                outcome.dockerfile,
                calibration_outcome.dockerfile
            ));
            let known_downstream_depth = layer2_5 + layer3 + filesystem_layers;
            let known_chain_depth = layer2_max + known_downstream_depth;
            let future_headroom = supported_image_layers
                .checked_sub(known_chain_depth)
                .with_context(|| {
                    format!(
                        "rendered production chain depth {known_chain_depth} exceeds supported image depth {supported_image_layers}"
                    )
                })?;
            evidence.push_str(&format!(
                "\nmeasured-budget: layer2={layer2_max} layer2.5={layer2_5} layer3={layer3} layer4={filesystem_layers} downstream-reserve={downstream_reserve} known-chain={known_chain_depth} supported={supported_image_layers} overlay2-max={overlay2_max_depth} future-headroom={future_headroom}\n"
            ));
            Ok(MeasuredBudget {
                layer2_max,
                downstream_reserve,
                supported_image_layers,
                overlay2_max_depth,
                layer2_5,
                layer3,
                layer4: filesystem_layers,
                layer4_mandatory: mandatory_filesystem_layers,
                layer4_optional_host_files: optional_host_files,
                layers_per_materialized_host_file: measured_layers_per_host_file,
                layer4_host_files: host_file_count,
                known_chain_depth,
                future_headroom,
            })
        })();

        if let Err(error) = &result {
            evidence.push_str(&format!("error={error:#}\n"));
        }
        let log_path = write_m66_log("production-derived-layer4-dockerfile-budget", evidence);
        let measured = result.unwrap_or_else(|error| {
            panic!(
                "failed to measure the complete production starting-point layer budget: {error:#}; {}",
                m66_log_context(&log_path)
            )
        });
        assert_eq!(
            measured.layer2_max,
            EXPECTED_LAYER2_MAX_LAYERS,
            "the production Layer-2 cap drifted; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.downstream_reserve,
            EXPECTED_DOWNSTREAM_RESERVE,
            "the production downstream reserve drifted; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.supported_image_layers,
            EXPECTED_SUPPORTED_IMAGE_LAYERS,
            "the production supported image depth drifted; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.overlay2_max_depth,
            EXPECTED_OVERLAY2_MAX_DEPTH,
            "the production overlay2 maximum depth drifted; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.overlay2_max_depth - measured.supported_image_layers,
            3,
            "the production runnable-image ceiling must retain overlay2's three-directory reserve; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer2_5,
            EXPECTED_LAYER2_5_FILESYSTEM_LAYERS,
            "the production Layer-2.5 Dockerfile changed; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer3,
            EXPECTED_LAYER3_FILESYSTEM_LAYERS,
            "the production Layer-3 Dockerfile changed; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer4_host_files,
            EXPECTED_LAYER4_HOST_FILES,
            "the production Layer-4 host-file plan changed and its COPY budget must be reviewed; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layers_per_materialized_host_file,
            LAYERS_PER_MATERIALIZED_HOST_FILE,
            "the renderer no longer emits {LAYERS_PER_MATERIALIZED_HOST_FILE} filesystem layers per materialized host file, so the Layer-4 worst-case arithmetic no longer describes the production image; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer4_optional_host_files,
            EXPECTED_LAYER4_OPTIONAL_HOST_FILES,
            "the production Layer-4 optional-carrier plan changed and its worst-case COPY budget must be reviewed; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer4_mandatory,
            EXPECTED_LAYER4_MANDATORY_FILESYSTEM_LAYERS,
            "the mandatory production-derived Layer-4 Dockerfile changed from its reviewed drift sentinel; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer4,
            EXPECTED_LAYER4_FILESYSTEM_LAYERS,
            "the production-derived Layer-4 Dockerfile changed from its reviewed drift sentinel; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.layer2_max + measured.downstream_reserve,
            measured.supported_image_layers,
            "the Layer-2 cap and downstream reserve must consume the declared supported image depth exactly; {}",
            m66_log_context(&log_path)
        );
        assert!(
            measured.layer2_5 + measured.layer3 + measured.layer4 <= measured.downstream_reserve,
            "the rendered downstream production stages exceed their declared reserve; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            measured.known_chain_depth,
            EXPECTED_LAYER2_MAX_LAYERS
                + EXPECTED_LAYER2_5_FILESYSTEM_LAYERS
                + EXPECTED_LAYER3_FILESYSTEM_LAYERS
                + EXPECTED_LAYER4_FILESYSTEM_LAYERS,
            "the measured complete production chain depth drifted; {}",
            m66_log_context(&log_path)
        );
        assert!(
            measured.future_headroom >= MINIMUM_FUTURE_HEADROOM,
            "the measured complete production chain leaves only {} layers of future headroom, below the required {MINIMUM_FUTURE_HEADROOM}; {}",
            measured.future_headroom,
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn run_vm_starting_point_dirty_linux_vm_recipe_runs_delta_stage() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::parallel(env)]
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
                checkout_marker: None,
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
                checkout_marker: None,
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
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn run_vm_starting_point_clean_linux_vm_recipe_runs_derived_stage() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let _env = crate::test_env::EnvSnapshot::take();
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

        let carrier_plan = plan_starting_point_git_bundles(root, &commit)
            .expect("plan exact-hit carrier identity");
        std::fs::remove_dir_all(carrier_plan.bundle_root())
            .expect("remove generated carriers before exact-hit regression");
        assert!(
            !carrier_plan.bundle_root().exists(),
            "regression precondition requires a missing carrier cache; {}",
            m66_log_context(&log_path)
        );
        append_m66_log(
            &log_path,
            format!(
                "removed_carrier_cache_before_exact_hit={}",
                carrier_plan.bundle_root().display()
            ),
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
        assert!(
            !carrier_plan.bundle_root().exists(),
            "an exact clean Layer-4 hit must not regenerate or validate VCS bundle carriers; {}",
            m66_log_context(&log_path)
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
        assert!(
            carrier_plan.bundle_root().exists(),
            "a missing provider image must leave the no-work path and regenerate verified carriers; {}",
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
        assert_eq!(
            provider_ref.metadata.get(RECIPE_TOML_METADATA_KEY).map(String::as_str),
            Some(LINUX_VM_RECIPE),
            "QEMU-style Layer-4 provenance must retain the exact validated recipe bytes; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn live_qemu_layer3_layer4_build_reuse_launch_and_cleanup() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let _env = crate::test_env::EnvSnapshot::take();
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
    async fn run_vm_starting_point_descendant_rebuilds_changed_layer3_before_layer4_and_exact_hits()
    {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let recipe = LINUX_VM_RECIPE.replace(
            "[output]",
            r#"[[stage.host_file]]
source = "layer3-tool"
dest = "/tmp/ah-vm-build/layer3-tool"
mode = "0755"
strip = false
optional = false

[output]"#,
        );
        write_file(&root.join("layer3-tool"), "tool-v1\n");
        let parent_commit =
            prepare_image_backed_starting_point_project(root, ".ah/vm-recipe-linux.toml", &recipe);
        let log_path = write_m66_log(
            "run_vm_starting_point_descendant_rebuilds_changed_layer3_before_layer4_and_exact_hits",
            format!(
                "root={}\nah_home={}\nparent_commit={parent_commit}\n",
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
            .expect("first host-file-keyed starting point");
        append_m66_log(&log_path, format!("first_json={first}"));
        let first: serde_json::Value = serde_json::from_str(&first).expect("valid first JSON");
        assert_eq!(first["resolved_ref"], parent_commit);
        let first_artifact = first["artifact"]["artifact_identity"]
            .as_str()
            .expect("first Layer-4 artifact identity")
            .to_string();
        let first_layer3_artifact = first["parent_layer"]["artifact_identity"]
            .as_str()
            .expect("first Layer-3 artifact identity")
            .to_string();
        let first_create_count =
            mock.calls().iter().filter(|call| call.as_str() == "create_vm").count();
        assert_eq!(first_create_count, 2, "{}", m66_log_context(&log_path));

        write_file(&root.join("layer3-tool"), "tool-v2\n");
        write_file(&root.join("README.md"), "descendant\n");
        run_git_for_test(root, &["add", "layer3-tool", "README.md"]);
        run_git_for_test(root, &["commit", "--quiet", "-m", "change Layer-3 input"]);
        let descendant_commit = run_git_for_test(root, &["rev-parse", "HEAD"]);
        append_m66_log(&log_path, format!("descendant_commit={descendant_commit}"));

        let changed = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("descendant with changed Layer-3 host file must rebuild from Layer 3");
        append_m66_log(&log_path, format!("changed_json={changed}"));
        let changed: serde_json::Value =
            serde_json::from_str(&changed).expect("valid changed JSON");
        assert_eq!(changed["resolved_ref"], descendant_commit);
        assert_eq!(
            changed["build"]["status"],
            "built",
            "changed Layer-3 host-file content must reject exact Layer-4 reuse; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            changed["layer3"]["cache_hit"],
            false,
            "changed Layer-3 host-file content must rebuild Layer 3; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            changed["parent_layer"]["kind"],
            "layer3-project-image",
            "a stale-lineage Layer-4 ancestor must not become the descendant build parent; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            changed["parent_layer"]["artifact_identity"],
            first_layer3_artifact,
            "the descendant must use a newly keyed Layer-3 artifact; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            changed["artifact"]["artifact_identity"],
            first_artifact,
            "the descendant must record a fresh Layer-4 artifact; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            changed["artifact"]["parent_artifact_identity"],
            changed["parent_layer"]["artifact_identity"],
            "the descendant Layer-4 artifact must record its current Layer-3 lineage; {}",
            m66_log_context(&log_path)
        );
        let calls_after_descendant = mock.calls();
        assert_eq!(
            calls_after_descendant
                .iter()
                .filter(|call| call.as_str() == "create_vm")
                .count(),
            first_create_count + 2,
            "changed Layer-3 host file must execute Layer-3 and Layer-4 builds; calls={:?}; {}",
            calls_after_descendant,
            m66_log_context(&log_path)
        );

        let descendant_artifact = changed["artifact"]["artifact_identity"]
            .as_str()
            .expect("descendant Layer-4 artifact identity")
            .to_string();
        let descendant_materialization_key = changed["materialization_key"]
            .as_str()
            .expect("descendant materialization key")
            .to_string();
        let carrier_plan = plan_starting_point_git_bundles(root, &descendant_commit)
            .expect("plan descendant carrier identity");
        std::fs::remove_dir_all(carrier_plan.bundle_root())
            .expect("remove descendant carriers before exact-hit assertion");
        let create_count_before_repeat = calls_after_descendant
            .iter()
            .filter(|call| call.as_str() == "create_vm")
            .count();
        let exec_count_before_repeat =
            calls_after_descendant.iter().filter(|call| call.as_str() == "exec").count();
        let finalize_count_before_repeat = calls_after_descendant
            .iter()
            .filter(|call| call.starts_with("finalize_as_image:"))
            .count();

        let repeated = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("immediate descendant repeat must exact-hit");
        append_m66_log(&log_path, format!("repeated_json={repeated}"));
        let repeated: serde_json::Value =
            serde_json::from_str(&repeated).expect("valid repeated JSON");
        assert_eq!(repeated["build"]["status"], "cache-hit");
        assert_eq!(repeated["build"]["cache_hit"], true);
        assert_eq!(repeated["layer3"]["status"], "skipped");
        assert_eq!(
            repeated["artifact"]["artifact_identity"],
            descendant_artifact
        );
        assert_eq!(
            repeated["materialization_key"],
            descendant_materialization_key
        );
        assert!(
            repeated["build"]["stages"].as_array().expect("cache-hit stages").is_empty(),
            "an exact descendant hit must execute no stages; {}",
            m66_log_context(&log_path)
        );
        assert!(
            !carrier_plan.bundle_root().exists(),
            "an exact descendant hit must not materialize or validate carriers; {}",
            m66_log_context(&log_path)
        );
        let calls_after_repeat = mock.calls();
        assert_eq!(
            calls_after_repeat.iter().filter(|call| call.as_str() == "create_vm").count(),
            create_count_before_repeat,
            "an exact descendant hit must create no VM; calls={calls_after_repeat:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls_after_repeat.iter().filter(|call| call.as_str() == "exec").count(),
            exec_count_before_repeat,
            "an exact descendant hit must execute no provider command; calls={calls_after_repeat:?}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls_after_repeat
                .iter()
                .filter(|call| call.starts_with("finalize_as_image:"))
                .count(),
            finalize_count_before_repeat,
            "an exact descendant hit must finalize no image; calls={calls_after_repeat:?}; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_exact_clean_hit_rejects_changed_base_image_digest() {
        let _env = crate::test_env::EnvSnapshot::take();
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
            "run_vm_starting_point_exact_clean_hit_rejects_changed_base_image_digest",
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

        mock.set_image_digest("sha256:base-v1");
        let first = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("first base-keyed starting point");
        append_m66_log(&log_path, format!("first_json={first}"));
        let first: serde_json::Value = serde_json::from_str(&first).expect("valid first JSON");
        let first_artifact = first["artifact"]["artifact_identity"].as_str().unwrap().to_string();
        let first_create_count =
            mock.calls().iter().filter(|call| call.as_str() == "create_vm").count();
        assert_eq!(first_create_count, 2, "{}", m66_log_context(&log_path));

        mock.set_image_digest("sha256:base-v2-security-update");
        let changed = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect("changed base image digest must rebuild");
        append_m66_log(&log_path, format!("changed_json={changed}"));
        let changed: serde_json::Value =
            serde_json::from_str(&changed).expect("valid changed JSON");
        assert_eq!(
            changed["build"]["status"],
            "built",
            "a mutable base alias replacement must reject exact Layer-4 reuse; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            changed["layer3"]["cache_hit"],
            false,
            "changed current base digest must rebuild Layer 3; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            changed["artifact"]["artifact_identity"],
            first_artifact,
            "changed base lineage must produce a distinct Layer-4 artifact; {}",
            m66_log_context(&log_path)
        );
        assert!(
            mock.calls().iter().filter(|call| call.as_str() == "create_vm").count()
                >= first_create_count + 2,
            "changed base digest must execute Layer-3 and Layer-4 builds; calls={:?}; {}",
            mock.calls(),
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_artifact_store_query_failure_fails_closed() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let blocked_parent = root.join("not-a-database-directory");
        write_file(
            &blocked_parent,
            "regular file blocks database directory creation\n",
        );
        let invalid_db_url = format!("sqlite:{}/state.db", blocked_parent.display());
        let _db_url = EnvVarGuard::set_str(STARTING_POINT_DB_URL_ENV, &invalid_db_url);
        let log_path = write_m66_log(
            "run_vm_starting_point_artifact_store_query_failure_fails_closed",
            format!(
                "root={}\nah_home={}\ncommit={commit}\ndb_url={invalid_db_url}\n",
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

        let error = run_vm_starting_point(mock.clone(), &args, Some(root), true)
            .expect_err("artifact-store query failure must fail closed");
        let error = format!("{error:#}");
        append_m66_log(&log_path, format!("error={error}"));
        assert!(
            error.contains("query Layer-4 starting-point artifacts before cache selection")
                && error.contains("open starting-point database"),
            "query error must preserve the cache-selection and database-open context: {error}; {}",
            m66_log_context(&log_path)
        );
        assert!(
            !mock.calls().iter().any(|call| call == "create_vm"),
            "an unknown artifact-store state must not authorize a VM build; calls={:?}; {}",
            mock.calls(),
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_reuses_existing_layer3_project_image_before_building() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let ah_digest = ah_recipe_cache_identity();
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
                    recipe_toml: "[recipe]\nname = \"demo\"\n".to_string(),
                    source_materialization: StartingPointSourceMaterialization::FullCheckout,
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
    async fn dependency_layer3_selection_rejects_historical_mutable_records() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        let ah_home = tempfile::tempdir().unwrap();
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let log_path = write_m66_log(
            "dependency_layer3_selection_rejects_historical_mutable_records",
            format!("ah_home={}\n", ah_home.path().display()),
        );
        let key = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let environment = StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "mock".to_string(),
        };
        let architecture = StartingPointArchitecture {
            os: "linux".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            variant: None,
        };
        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let historical = store
            .record_layer3_project_image_artifact(
                &ah_local_db::RecordLayer3ProjectImageArtifactParams {
                    repo_url: "https://example.invalid/dependency-selection.git".to_string(),
                    resolved_source_commit: "1111111111111111111111111111111111111111".to_string(),
                    source_ref: Some("refs/heads/main".to_string()),
                    recipe_cache_key: key.to_string(),
                    recipe_name: "dependency-selection".to_string(),
                    recipe_toml: "[recipe]\nname = \"dependency-selection\"\n".to_string(),
                    source_materialization: StartingPointSourceMaterialization::FullCheckout,
                    parent_base_image: "base:latest".to_string(),
                    parent_base_image_digest: "sha256:base".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "dependency-selection:latest".to_string(),
                    execution_environment: environment.clone(),
                    architecture: architecture.clone(),
                    size_bytes: 4096,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(4096),
                    build_duration: Duration::from_millis(10),
                    created_at: chrono::Utc::now() - chrono::Duration::minutes(1),
                },
            )
            .await
            .expect("seed historical mutable Layer-3 record");
        assert!(
            layer3_parent_decision_from_record(&historical, Some(key)).is_none(),
            "a historical mutable provider reference must not be upgraded by inference; {}",
            m66_log_context(&log_path)
        );

        let immutable_reference = format!("dependency-selection:layer3-{key}");
        let immutable = store
            .record_layer3_project_image_artifact(
                &ah_local_db::RecordLayer3ProjectImageArtifactParams {
                    repo_url: "https://example.invalid/dependency-selection.git".to_string(),
                    resolved_source_commit: "2222222222222222222222222222222222222222".to_string(),
                    source_ref: Some("refs/heads/feature".to_string()),
                    recipe_cache_key: key.to_string(),
                    recipe_name: "dependency-selection".to_string(),
                    recipe_toml: "[recipe]\nname = \"dependency-selection\"\n".to_string(),
                    source_materialization:
                        StartingPointSourceMaterialization::DependencyInputsOnly,
                    parent_base_image: "base:latest".to_string(),
                    parent_base_image_digest: "sha256:base".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: immutable_reference.clone(),
                    execution_environment: environment.clone(),
                    architecture: architecture.clone(),
                    size_bytes: 4096,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(4096),
                    build_duration: Duration::from_millis(10),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed marked immutable Layer-3 record");
        let decision = layer3_parent_decision_from_record(&immutable, Some(key))
            .expect("marked immutable Layer-3 record must be eligible");
        assert_eq!(decision.provider_reference, immutable_reference);

        let lineage_candidate = |parent_artifact_identity: String| Layer4ParentCandidate {
            record_id: "candidate-layer4".to_string(),
            record_kind: "clean-build".to_string(),
            artifact_identity: "candidate-layer4-artifact".to_string(),
            parent_artifact_identity: Some(parent_artifact_identity),
            provider_reference: "candidate-layer4-provider-ref".to_string(),
            resolved_source_commit: "4444444444444444444444444444444444444444".to_string(),
            recipe_cache_key: Some("layer4-key".to_string()),
            layer3_lineage_identity: None,
            created_at: "2026-09-03T00:00:00Z".to_string(),
        };
        let historical_identity =
            historical.artifact_identity.clone().expect("historical artifact identity");
        let immutable_identity =
            immutable.artifact_identity.clone().expect("immutable artifact identity");
        assert_eq!(
            layer3_lineage_identity(
                &lineage_candidate(historical_identity.clone()),
                &BTreeMap::from([(historical_identity, &historical)]),
                StartingPointArtifactKind::LocalVmImage,
                &environment,
                &architecture,
                true,
            ),
            None,
            "dependency-only Layer-4 ancestry must reject a historical mutable Layer-3 parent; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            layer3_lineage_identity(
                &lineage_candidate(immutable_identity.clone()),
                &BTreeMap::from([(immutable_identity, &immutable)]),
                StartingPointArtifactKind::LocalVmImage,
                &environment,
                &architecture,
                true,
            )
            .map(|identity| identity.recipe_cache_key),
            Some(key.to_string()),
            "dependency-only Layer-4 ancestry must retain an explicitly immutable Layer-3 parent; {}",
            m66_log_context(&log_path)
        );

        let records = store
            .find_by_recipe_cache_key("https://example.invalid/dependency-selection.git", key, 100)
            .await
            .expect("query dependency-keyed Layer-3 records");
        let eligible = records
            .iter()
            .filter_map(|record| layer3_parent_decision_from_record(record, Some(key)))
            .collect::<Vec<_>>();
        append_m66_log(
            &log_path,
            format!(
                "historical_id={}\nimmutable_id={}\nrecords={}\neligible={eligible:#?}",
                historical.id,
                immutable.id,
                records.len()
            ),
        );
        assert_eq!(
            eligible.len(),
            1,
            "dependency selection must admit exactly one explicitly immutable record; {}",
            m66_log_context(&log_path)
        );

        let ambiguous_params = ah_local_db::RecordLayer3ProjectImageArtifactParams {
            repo_url: "https://example.invalid/dependency-selection.git".to_string(),
            resolved_source_commit: "3333333333333333333333333333333333333333".to_string(),
            source_ref: Some("refs/heads/other".to_string()),
            recipe_cache_key: key.to_string(),
            recipe_name: "dependency-selection-alt".to_string(),
            recipe_toml: "[recipe]\nname = \"dependency-selection-alt\"\n".to_string(),
            source_materialization: StartingPointSourceMaterialization::DependencyInputsOnly,
            parent_base_image: "base:latest".to_string(),
            parent_base_image_digest: "sha256:base-alt".to_string(),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            provider: "mock".to_string(),
            provider_reference: format!("dependency-selection-alt:layer3-{key}"),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalVm,
                name: "mock".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: std::env::consts::ARCH.to_string(),
                variant: None,
            },
            size_bytes: 4096,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(4096),
            build_duration: Duration::from_millis(10),
            created_at: chrono::Utc::now() + chrono::Duration::seconds(1),
        };
        let ambiguous = store
            .record_layer3_project_image_artifact(&ambiguous_params)
            .await
            .expect("seed second immutable Layer-3 record");
        append_m66_log(&log_path, format!("ambiguous_id={}\n", ambiguous.id));
        let ambiguity = find_layer3_parent_blocking(
            vec![ambiguous_params.repo_url.clone()],
            ambiguous_params.resolved_source_commit.clone(),
            key.to_string(),
            true,
            StartingPointArtifactKind::LocalVmImage,
            ambiguous_params.execution_environment.clone(),
            ambiguous_params.architecture.clone(),
        )
        .expect_err("two distinct immutable Layer-3 records must be ambiguous");
        assert!(
            ambiguity.to_string().contains("ambiguous Layer-3 artifact selection"),
            "unexpected ambiguity failure: {ambiguity:#}; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn run_vm_starting_point_stale_layer4_ancestor_falls_back_to_layer3() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let recipe_path = root.join(".ah").join("vm-recipe-linux.toml");
        let recipe_bytes = std::fs::read(&recipe_path).expect("read fixture recipe");
        let recipe = Recipe::from_str(std::str::from_utf8(&recipe_bytes).unwrap())
            .expect("parse fixture recipe");
        let layer3_cache_key = layer3_project_cache_key_with_base_digest(
            &recipe,
            &recipe_bytes,
            root,
            &ah_recipe_cache_identity(),
            "mock",
            "sha256:mock-base-image",
        )
        .expect("compute current fixture Layer-3 key");
        let environment = StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "mock".to_string(),
        };
        let architecture = StartingPointArchitecture {
            os: "linux".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            variant: None,
        };

        let db = ah_local_db::Database::open_default().await.expect("open isolated AH database");
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let layer3_record = store
            .record_layer3_project_image_artifact(
                &ah_local_db::RecordLayer3ProjectImageArtifactParams {
                    repo_url: root.canonicalize().unwrap().display().to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: layer3_cache_key,
                    recipe_name: "demo".to_string(),
                    recipe_toml: "[recipe]\nname = \"demo\"\n".to_string(),
                    source_materialization: StartingPointSourceMaterialization::FullCheckout,
                    parent_base_image: recipe.base.image.clone(),
                    parent_base_image_digest: "sha256:mock-base-image".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "seeded-layer3-for-stale-ancestor".to_string(),
                    execution_environment: environment.clone(),
                    architecture: architecture.clone(),
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed valid Layer-3 lineage for stale Layer-4 ancestor");
        let layer3_artifact_identity = layer3_record
            .artifact_identity
            .as_deref()
            .expect("seeded Layer-3 artifact identity")
            .to_string();
        let stale_record = store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: root.canonicalize().unwrap().display().to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "stale-parent-cache-key".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: layer3_artifact_identity,
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "stale-layer4-ancestor-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: environment,
                    architecture,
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
        let _env = crate::test_env::EnvSnapshot::take();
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
        let recipe_path = root.join(".ah").join("vm-recipe-linux.toml");
        let recipe_bytes = std::fs::read(&recipe_path).expect("read fixture recipe");
        let recipe = Recipe::from_str(std::str::from_utf8(&recipe_bytes).unwrap())
            .expect("parse fixture recipe");
        let layer3_cache_key = layer3_project_cache_key_with_base_digest(
            &recipe,
            &recipe_bytes,
            root,
            &ah_recipe_cache_identity(),
            "mock",
            "sha256:mock-base-image",
        )
        .expect("compute current fixture Layer-3 key");
        let layer3_record = store
            .record_layer3_project_image_artifact(
                &ah_local_db::RecordLayer3ProjectImageArtifactParams {
                    repo_url: canonical_repo.clone(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: layer3_cache_key,
                    recipe_name: "demo".to_string(),
                    recipe_toml: "[recipe]\nname = \"demo\"\n".to_string(),
                    source_materialization: StartingPointSourceMaterialization::FullCheckout,
                    parent_base_image: recipe.base.image.clone(),
                    parent_base_image_digest: "sha256:mock-base-image".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "shared-current-layer3-image".to_string(),
                    execution_environment: environment.clone(),
                    architecture: architecture.clone(),
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now() - chrono::Duration::minutes(10),
                },
            )
            .await
            .expect("seed current Layer-3 lineage for both repo aliases");
        let layer3_artifact_identity = layer3_record
            .artifact_identity
            .as_deref()
            .expect("seeded Layer-3 artifact identity")
            .to_string();
        store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: ".".to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "legacy-dot-parent".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: layer3_artifact_identity.clone(),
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
                    parent_artifact_identity: layer3_artifact_identity,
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

    /// Whether `runtime_bin` (`docker` or `podman`) can reach its daemon:
    /// `<runtime> info` succeeds. `Err` carries what it printed.
    fn container_runtime_reachable(runtime_bin: &str) -> Result<(), String> {
        match std::process::Command::new(runtime_bin).arg("info").reliable_output() {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(format!(
                "`{runtime_bin} info` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(error) => Err(format!("`{runtime_bin} info` could not run: {error}")),
        }
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn e2e_image_backed_starting_points_devcontainer() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_domain_types::starting_point::{
            ProviderNativeArtifactRef, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        // The live image build needs a container runtime this user can
        // reach. Where there is none (no daemon, or a socket the user may not
        // open) the test records a skip naming the runtime's own error, so the
        // skipped-tests report shows it; a job that provisions a runtime sets
        // `AH_RUN_CI_SKIPPED_TESTS`, and there the same condition fails.
        let runtime_bin = ah_vm::backends::docker::DockerOrchestrator::detect()
            .map(|orchestrator| orchestrator.runtime_bin().to_string())
            .unwrap_or_else(|| "docker".to_string());
        if let Err(reason) = container_runtime_reachable(&runtime_bin) {
            if std::env::var_os(ci_skip_tracker::RUN_CI_SKIPPED_TESTS_ENV).is_some() {
                panic!("no usable container runtime ({reason})");
            }
            ci_skip_tracker::record_skipped_test(
                "vm::recipe::tests::e2e_image_backed_starting_points_devcontainer",
                &format!("no usable container runtime: {reason}"),
            );
            tracing::warn!(%reason, "skipping: no usable container runtime");
            return;
        }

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
            runtime_bin,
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
        assert_eq!(environment.name, "docker");
        let provider_ref: ProviderNativeArtifactRef = serde_json::from_str(
            layer4.provider_artifact_ref_json.as_deref().expect("provider ref JSON"),
        )
        .expect("parse provider ref");
        assert_eq!(provider_ref.provider, "oci");
        assert_eq!(
            provider_ref.metadata.get("layer").map(String::as_str),
            Some("4")
        );
        assert_eq!(
            provider_ref.metadata.get(RECIPE_TOML_METADATA_KEY).map(String::as_str),
            Some(recipe.as_str()),
            "devcontainer Layer-4 provenance must retain the exact validated recipe bytes; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_layer4_builder_uses_existing_ancestor_for_incremental_build() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let recipe_path = root.join(".ah").join("vm-recipe-linux.toml");
        let recipe_bytes = std::fs::read(&recipe_path).expect("read fixture recipe");
        let recipe = Recipe::from_str(std::str::from_utf8(&recipe_bytes).unwrap())
            .expect("parse fixture recipe");
        let layer3_cache_key = layer3_project_cache_key_with_base_digest(
            &recipe,
            &recipe_bytes,
            root,
            &ah_recipe_cache_identity(),
            "mock",
            "sha256:mock-base-image",
        )
        .expect("compute current fixture Layer-3 key");
        let environment = StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::LocalVm,
            name: "mock".to_string(),
        };
        let architecture = StartingPointArchitecture {
            os: "linux".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            variant: None,
        };
        let layer3_record = store
            .record_layer3_project_image_artifact(
                &ah_local_db::RecordLayer3ProjectImageArtifactParams {
                    repo_url: root.display().to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: layer3_cache_key,
                    recipe_name: "demo".to_string(),
                    recipe_toml: "[recipe]\nname = \"demo\"\n".to_string(),
                    source_materialization: StartingPointSourceMaterialization::FullCheckout,
                    parent_base_image: recipe.base.image.clone(),
                    parent_base_image_digest: "sha256:mock-base-image".to_string(),
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "ah-parent-layer3-image".to_string(),
                    execution_environment: environment.clone(),
                    architecture: architecture.clone(),
                    size_bytes: 8192,
                    actual_size_bytes: Some(4096),
                    logical_size_bytes: Some(8192),
                    build_duration: Duration::from_millis(100),
                    created_at: chrono::Utc::now(),
                },
            )
            .await
            .expect("seed current Layer-3 lineage for incremental parent");
        let layer3_artifact_identity = layer3_record
            .artifact_identity
            .as_deref()
            .expect("seeded Layer-3 artifact identity")
            .to_string();
        let parent_record = store
            .record_layer4_branch_starting_point_artifact(
                &ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
                    repo_url: root.display().to_string(),
                    resolved_source_commit: parent_commit.clone(),
                    source_ref: Some("refs/heads/master".to_string()),
                    recipe_cache_key: "parent-layer4-materialization".to_string(),
                    recipe_name: "demo".to_string(),
                    mode: "clean".to_string(),
                    parent_artifact_identity: layer3_artifact_identity,
                    artifact_kind: StartingPointArtifactKind::LocalVmImage,
                    provider: "mock".to_string(),
                    provider_reference: "ah-parent-layer4-image".to_string(),
                    provider_metadata: Default::default(),
                    execution_environment: environment,
                    architecture,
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
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.as_str() == "image_digest:ah-linux-nixos-base")
                .count(),
            1,
            "ancestor selection must validate the current Layer-3 base digest exactly once without rebuilding Layer 3; calls={calls:?}; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_layer4_builder_rebuild_forces_layer3_parent_selection() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn auto_backend_dispatches_by_family() {
        assert_eq!(auto_backend("macos-tahoe"), "tart");
        // Linux backend depends on host
        let linux_backend = auto_backend("linux-ubuntu-24.04");
        assert!(linux_backend == "lima" || linux_backend == "qemu");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn self_digest_returns_hex_or_unknown() {
        let digest = self_digest().unwrap();
        assert!(
            digest == "unknown"
                || (digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit())),
            "got: {digest}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn layer3_cache_key_uses_stable_ah_source_identity_across_rebuilds() {
        struct SyntheticAhBuild<'a> {
            executable_bytes: &'a [u8],
            identity_inputs: AhRecipeCacheIdentityInputs<'a>,
        }

        let tmp = tempfile::tempdir().unwrap();
        write_file(&tmp.path().join("bootstrap.sh"), "#!/bin/sh\nexit 0\n");
        let recipe = Recipe::from_str(LINUX_VM_RECIPE).unwrap();
        let log_path = write_m66_log(
            "layer3_cache_key_uses_stable_ah_source_identity_across_rebuilds",
            "checking source-stable AH recipe identity\n",
        );
        let test_tail_a = b"#[cfg(test)]\nfn interleaved_hook() {}\nfn behavior() { stable(); }\n\
#[cfg(test)]\nmod tests { fn case_a() {} }\n";
        let test_tail_b = b"#[cfg(test)]\nfn interleaved_hook() {}\nfn behavior() { stable(); }\n\
#[cfg(test)]\nmod tests { fn case_b() { assert!(true); } }\n";
        let production_change =
            b"#[cfg(test)]\nfn interleaved_hook() {}\nfn behavior() { changed(); }\n\
#[cfg(test)]\nmod tests { fn case_a() {} }\n";
        let trimmed_a = ah_rust_production_source(test_tail_a);
        let trimmed_b = ah_rust_production_source(test_tail_b);
        let trimmed_production_change = ah_rust_production_source(production_change);
        assert_eq!(
            trimmed_a, trimmed_b,
            "terminal test-module edits must be excluded"
        );
        assert_ne!(
            trimmed_a, trimmed_production_change,
            "production-prefix edits must remain in recipe identity"
        );
        assert!(
            String::from_utf8_lossy(trimmed_a).contains("interleaved_hook"),
            "interleaved cfg(test) code before the tail is conservatively included"
        );
        let raw_string_marker = br###"const FIXTURE: &str = r#"
#[cfg(test)]
mod tests {
"#;
fn behavior() { stable(); }
#[cfg(test)]
mod tests { fn actual_test() {} }
"###;
        let raw_string_trimmed = ah_rust_production_source(raw_string_marker);
        assert!(
            String::from_utf8_lossy(raw_string_trimmed).contains("fn behavior()"),
            "marker-like raw-string contents must not hide later production code"
        );
        assert!(
            !String::from_utf8_lossy(raw_string_trimmed).contains("actual_test"),
            "the real terminal test module should still be excluded"
        );
        for production_module in [
            b"fn before() {}\n#[cfg(not(test))]\nmod tests { fn production() {} }\n".as_slice(),
            b"fn before() {}\n#[cfg(any(test, target_os = \"linux\"))]\nmod tests { fn production() {} }\n"
                .as_slice(),
            b"fn before() {}\n#[cfg(test)]\nmod tests {}\nfn after() {}\n".as_slice(),
        ] {
            assert_eq!(
                ah_rust_production_source(production_module),
                production_module,
                "modules that may compile in production or precede production code must remain hashed"
            );
        }
        const STANDARD_TEST_MODULE: &[u8] = b"\n#[cfg(test)]\nmod tests {";
        const RECIPE_TEST_MODULE: &[u8] =
            b"\n#[cfg(all(test, any(target_os = \"linux\", target_os = \"macos\")))]\nmod tests {";
        const ALLOWED_TEST_MODULE: &[u8] =
            b"\n#[allow(clippy::disallowed_methods)]\n#[cfg(test)]\nmod tests {";
        for (path, source, marker) in [
            (
                "ah-cli/src/vm/mod.rs",
                include_bytes!("mod.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-cli/src/vm/recipe.rs",
                include_bytes!("recipe.rs").as_slice(),
                RECIPE_TEST_MODULE,
            ),
            (
                "ah-vm-recipe/src/cache.rs",
                include_bytes!("../../../ah-vm-recipe/src/cache.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm-recipe/src/cloud.rs",
                include_bytes!("../../../ah-vm-recipe/src/cloud.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm-recipe/src/docker.rs",
                include_bytes!("../../../ah-vm-recipe/src/docker.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm-recipe/src/driver.rs",
                include_bytes!("../../../ah-vm-recipe/src/driver.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm-recipe/src/expr.rs",
                include_bytes!("../../../ah-vm-recipe/src/expr.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm-recipe/src/schema.rs",
                include_bytes!("../../../ah-vm-recipe/src/schema.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/images.rs",
                include_bytes!("../../../ah-vm/src/images.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/orchestrator.rs",
                include_bytes!("../../../ah-vm/src/orchestrator.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/provision.rs",
                include_bytes!("../../../ah-vm/src/provision.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/docker.rs",
                include_bytes!("../../../ah-vm/src/backends/docker.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/hyperv.rs",
                include_bytes!("../../../ah-vm/src/backends/hyperv.rs").as_slice(),
                ALLOWED_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/lima.rs",
                include_bytes!("../../../ah-vm/src/backends/lima.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/qemu_kvm.rs",
                include_bytes!("../../../ah-vm/src/backends/qemu_kvm.rs").as_slice(),
                ALLOWED_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/tart.rs",
                include_bytes!("../../../ah-vm/src/backends/tart.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/utm.rs",
                include_bytes!("../../../ah-vm/src/backends/utm.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
            (
                "ah-vm/src/backends/wsl.rs",
                include_bytes!("../../../ah-vm/src/backends/wsl.rs").as_slice(),
                STANDARD_TEST_MODULE,
            ),
        ] {
            let marker_index = source
                .windows(marker.len())
                .position(|window| window == marker)
                .unwrap_or_else(|| panic!("missing known terminal test boundary in {path}"));
            // The boundary is the start of the ATTRIBUTE RUN that ends at
            // `#[cfg(test)]`, not the `#[cfg(test)]` line itself.
            // `ah_rust_production_source` cuts at `attribute_run_boundary` on
            // purpose: an attribute sitting above `#[cfg(test)]` belongs to the
            // test module and is test-only. `lima.rs` carries
            // `#[allow(clippy::disallowed_methods)]` there, 37 bytes, which is
            // exactly what `marker_index + 1` alone over-counted (67173 against
            // the extractor's correct 67136). Walking the run back keeps this
            // expectation derived from each file instead of from the shape the
            // other five happen to have.
            let mut expected_prefix_len = marker_index + 1;
            while expected_prefix_len > 0 {
                let line_end = expected_prefix_len - 1;
                let line_start = source[..line_end]
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |index| index + 1);
                if !source[line_start..line_end].trim_ascii().starts_with(b"#[") {
                    break;
                }
                expected_prefix_len = line_start;
            }
            let actual_prefix = ah_rust_production_source(source);
            assert_eq!(
                actual_prefix.len(),
                expected_prefix_len,
                "production identity did not stop at the known test boundary in {path}"
            );
            let mut changed_tail = source.to_vec();
            changed_tail.extend_from_slice(b"\n// test-only identity mutation\n");
            assert_eq!(
                ah_rust_production_source(&changed_tail),
                actual_prefix,
                "mutating bytes after the actual test boundary changed {path} identity"
            );
            let mut changed_prefix = source.to_vec();
            changed_prefix[0] ^= 1;
            assert_ne!(
                ah_rust_production_source(&changed_prefix),
                actual_prefix,
                "mutating the production prefix did not change {path} identity"
            );
        }
        let tail_sources_a = [("engine.rs", trimmed_a)];
        let tail_sources_b = [("engine.rs", trimmed_b)];
        let production_sources = [("engine.rs", trimmed_production_change)];
        let sources = [
            (
                "recipe.rs",
                b"fn recipe_behavior() { stable(); }".as_slice(),
            ),
            (
                "driver.rs",
                b"fn driver_behavior() { stable(); }".as_slice(),
            ),
        ];
        let manifests = [
            (
                "Cargo.toml",
                b"[workspace.package]\nversion='0.4.0'".as_slice(),
            ),
            (
                "Cargo.lock",
                b"version = 3\n[[package]]\nname='sha2'".as_slice(),
            ),
        ];
        let common_inputs = AhRecipeCacheIdentityInputs {
            package_version: "0.4.0",
            target_os: "linux",
            target_arch: "x86_64",
            enabled_features: &["default", "zfs"],
            manifests: &manifests,
            sources: &sources,
        };
        let tail_identity_a = ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
            sources: &tail_sources_a,
            ..common_inputs
        });
        let tail_identity_b = ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
            sources: &tail_sources_b,
            ..common_inputs
        });
        let production_identity =
            ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
                sources: &production_sources,
                ..common_inputs
            });
        assert_eq!(
            tail_identity_a, tail_identity_b,
            "test-tail changes must not invalidate recipe identity"
        );
        assert_ne!(
            tail_identity_a, production_identity,
            "production-prefix changes must invalidate recipe identity"
        );
        let first_build = SyntheticAhBuild {
            executable_bytes: b"ELF build-id=first profile=dev",
            identity_inputs: common_inputs,
        };
        let second_build = SyntheticAhBuild {
            executable_bytes: b"ELF build-id=second profile=dev",
            identity_inputs: common_inputs,
        };
        assert_ne!(first_build.executable_bytes, second_build.executable_bytes);
        let first_build_identity =
            ah_recipe_cache_identity_from_inputs(first_build.identity_inputs);
        let second_build_identity =
            ah_recipe_cache_identity_from_inputs(second_build.identity_inputs);
        let changed_sources = [
            (
                "recipe.rs",
                b"fn recipe_behavior() { changed(); }".as_slice(),
            ),
            (
                "driver.rs",
                b"fn driver_behavior() { stable(); }".as_slice(),
            ),
        ];
        let changed_identity = ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
            sources: &changed_sources,
            ..common_inputs
        });
        let changed_manifests = [
            (
                "Cargo.toml",
                b"[workspace.package]\nversion='0.4.0'".as_slice(),
            ),
            (
                "Cargo.lock",
                b"version = 3\n[[package]]\nname='sha2-new'".as_slice(),
            ),
        ];
        let changed_manifest_identity =
            ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
                manifests: &changed_manifests,
                ..common_inputs
            });
        let changed_feature_identity =
            ah_recipe_cache_identity_from_inputs(AhRecipeCacheIdentityInputs {
                enabled_features: &["default", "zfs", "test-support"],
                ..common_inputs
            });

        let layer3_key = |identity: &str| {
            layer3_project_cache_key_with_base_digest(
                &recipe,
                LINUX_VM_RECIPE.as_bytes(),
                tmp.path(),
                identity,
                "qemu",
                "sha256:stable-base",
            )
            .unwrap()
        };
        let first_key = layer3_key(&first_build_identity);
        let second_key = layer3_key(&second_build_identity);
        let changed_key = layer3_key(&changed_identity);
        append_m66_log(
            &log_path,
            format!(
                "first_identity={first_build_identity}\nsecond_identity={second_build_identity}\n\
                 changed_identity={changed_identity}\nchanged_manifest_identity={changed_manifest_identity}\n\
                 changed_feature_identity={changed_feature_identity}\nfirst_key={first_key}\n\
                 second_key={second_key}\nchanged_key={changed_key}"
            ),
        );

        assert_eq!(
            first_build_identity,
            second_build_identity,
            "rebuilding identical AH sources must preserve recipe identity; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            first_key,
            second_key,
            "identical AH source rebuilds must preserve Layer-3 identity; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            first_build_identity,
            changed_identity,
            "a recipe-engine behavior source change must invalidate AH identity; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            first_build_identity,
            changed_manifest_identity,
            "a dependency lockfile change must invalidate AH identity; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            first_build_identity,
            changed_feature_identity,
            "a compile-time feature change must invalidate AH identity; {}",
            m66_log_context(&log_path)
        );
        assert_ne!(
            first_key,
            changed_key,
            "a recipe-engine behavior source change must invalidate Layer 3; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn vm_recipe_work_dir_uses_xdg_cache_home() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn vm_recipe_work_dir_falls_back_to_home_cache() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::serial(env)]
    fn run_vm_shell_uses_container_exec_for_docker_backend() {
        let _env = crate::test_env::EnvSnapshot::take();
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
        let runtime_script = format!(
            "#!/bin/sh\nprintf 'CALL:' >> '{}'\nprintf '%s ' \"$@\" >> '{}'\nprintf '\\n' >> '{}'\ncase \"$1\" in\n  create) echo fake-container ;;\n  start|exec|rm) exit 0 ;;\n  *) exit 64 ;;\nesac\n",
            log_path.display(),
            log_path.display(),
            log_path.display()
        );
        #[cfg(unix)]
        ah_test_process_tree::write_executable(&runtime_path, runtime_script).unwrap();
        #[cfg(not(unix))]
        write_file(&runtime_path, &runtime_script);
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
    #[serial_test::parallel(env)]
    fn run_vm_import_rejects_missing_artifact() {
        use ah_vm::mock::MockVmOrchestrator;
        let log_path = write_m66_log("vm-import-missing-source", "test started\n");
        let mock = Arc::new(MockVmOrchestrator::new());
        let args = VmImportArgs {
            path: PathBuf::from("/nonexistent/does-not-exist.tart"),
            as_name: "ignored".to_string(),
            backend: None,
            replace: false,
        };
        let err = run_vm_import(mock, &args).expect_err("should bail");
        append_m66_log(&log_path, format!("error={err}"));
        assert!(
            err.to_string().contains("does not exist"),
            "got: {err}; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_vm_import_uses_backend_import_hook() {
        use ah_vm::mock::MockVmOrchestrator;
        let log_path = write_m66_log("vm-import-create-only-dispatch", "test started\n");
        let temp = tempfile::tempdir().expect("temp import artifact");
        let artifact = temp.path().join("base.qcow2");
        std::fs::write(&artifact, b"fake qcow2").expect("write import artifact");
        let mock = Arc::new(MockVmOrchestrator::new());
        let args = VmImportArgs {
            path: artifact.clone(),
            as_name: "ah-linux-nixos-base".to_string(),
            backend: None,
            replace: false,
        };

        let out = run_vm_import(mock.clone(), &args).expect("import via mock backend");
        append_m66_log(&log_path, format!("output={out:?}"));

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
        assert!(
            mock.calls_for("import_image_replacing").is_empty(),
            "create-only dispatch must never opt into replacement; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_import_clap_defaults_to_refusal_and_parses_replace() {
        use clap::{CommandFactory as _, Parser as _};

        #[derive(clap::Parser)]
        struct ImportParser {
            #[command(flatten)]
            args: VmImportArgs,
        }

        let log_path = write_m66_log("vm-import-clap-replace", "test started\n");
        let create_only =
            ImportParser::try_parse_from(["import-test", "/tmp/base.qcow2", "--as", "ah-base"])
                .expect("create-only import should parse");
        assert!(!create_only.args.replace, "replacement must be opt-in");

        let replacing = ImportParser::try_parse_from([
            "import-test",
            "/tmp/base.qcow2",
            "--as",
            "ah-base",
            "--replace",
        ])
        .expect("replacement import should parse");
        assert!(replacing.args.replace, "--replace must enable replacement");

        let mut help = Vec::new();
        ImportParser::command().write_long_help(&mut help).expect("render import help");
        let help = String::from_utf8(help).expect("help is UTF-8");
        append_m66_log(&log_path, &help);
        assert!(
            help.contains("--replace")
                && help.contains("destructive opt-in")
                && help.contains("atomic replacement"),
            "replace help must state risk and guarantee; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_vm_import_refuses_existing_alias_without_replace() {
        use ah_vm::mock::MockVmOrchestrator;
        let log_path = write_m66_log("vm-import-default-refusal", "test started\n");
        let temp = tempfile::tempdir().expect("temp import artifact");
        let artifact = temp.path().join("base.qcow2");
        std::fs::write(&artifact, b"new image").expect("write import artifact");
        let mock = Arc::new(MockVmOrchestrator::new().with_image("ah-base"));
        let args = VmImportArgs {
            path: artifact,
            as_name: "ah-base".to_string(),
            backend: None,
            replace: false,
        };

        let error = run_vm_import(mock.clone(), &args).expect_err("existing alias must be refused");
        append_m66_log(&log_path, format!("error={error}"));
        assert!(
            error.to_string().contains("already exists") && error.to_string().contains("--replace"),
            "refusal must explain the explicit override: {error}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.list_images().expect("list mock images"),
            vec!["ah-base"],
            "refusal must not duplicate or mutate the alias"
        );
        assert_eq!(mock.calls_for("import_image").len(), 1);
        assert!(mock.calls_for("import_image_replacing").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_vm_import_replace_dispatches_and_formats_json_and_human_output() {
        use ah_vm::mock::MockVmOrchestrator;
        let log_path = write_m66_log("vm-import-replace-dispatch", "test started\n");
        let temp = tempfile::tempdir().expect("temp import artifact");
        let artifact = temp.path().join("base.qcow2");
        std::fs::write(&artifact, b"new image").expect("write import artifact");
        let mock = Arc::new(MockVmOrchestrator::new().with_image("ah-base"));
        let args = VmImportArgs {
            path: artifact.clone(),
            as_name: "ah-base".to_string(),
            backend: Some("mock".to_string()),
            replace: true,
        };

        let json_output = run_vm_import_with_format(mock.clone(), &args, true)
            .expect("replacement JSON dispatch");
        let value: serde_json::Value =
            serde_json::from_str(&json_output).expect("valid JSON import output");
        assert_eq!(value["action"], "vm_import");
        assert_eq!(value["alias"], "ah-base");
        assert_eq!(value["backend"], "mock");
        assert_eq!(value["replace"], true);
        assert_eq!(value["source"], artifact.to_string_lossy().as_ref());

        let human_output = run_vm_import(mock.clone(), &args).expect("replacement human dispatch");
        append_m66_log(
            &log_path,
            format!("json={json_output}\nhuman={human_output:?}"),
        );
        assert!(
            human_output.contains("existing alias replaced atomically if present"),
            "human output must disclose replacement policy; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.list_images().expect("list mock images"),
            vec!["ah-base"],
            "replacement must preserve one canonical alias"
        );
        assert!(mock.calls_for("import_image").is_empty());
        assert_eq!(mock.calls_for("import_image_replacing").len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_vm_import_replace_reports_precise_unsupported_guidance() {
        use ah_vm::mock::MockVmOrchestrator;
        let log_path = write_m66_log("vm-import-replace-unsupported", "test started\n");
        let temp = tempfile::tempdir().expect("temp import artifact");
        let artifact = temp.path().join("base.qcow2");
        std::fs::write(&artifact, b"new image").expect("write import artifact");
        let mock = Arc::new(MockVmOrchestrator::new().with_import_replacement_supported(false));
        let args = VmImportArgs {
            path: artifact,
            as_name: "ah-base".to_string(),
            backend: Some("mock".to_string()),
            replace: true,
        };

        let error = run_vm_import(mock.clone(), &args)
            .expect_err("backend without atomic replacement must refuse --replace");
        append_m66_log(&log_path, format!("error={error}"));
        let message = error.to_string();
        assert!(
            message.contains("does not support atomic image replacement")
                && message.contains("unique name"),
            "unsupported replacement must give a safe alternative: {message}; {}",
            m66_log_context(&log_path)
        );
        assert!(
            !message.contains("ah vm promote"),
            "generic backends must not advertise an unconfirmed promote path: {message}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(mock.calls_for("import_image_replacing").len(), 1);
        assert!(mock.list_images().expect("list mock images").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_vm_import_replace_reports_post_publication_durability_failure() {
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log("vm-import-replace-durability-unknown", "test started\n");
        let temp = tempfile::tempdir().expect("temp import artifact");
        let artifact = temp.path().join("base.qcow2");
        std::fs::write(&artifact, b"complete new image").expect("write import artifact");
        let mock = Arc::new(
            MockVmOrchestrator::new()
                .with_image("ah-base")
                .with_import_replacement_durability_failure(true),
        );
        let args = VmImportArgs {
            path: artifact,
            as_name: "ah-base".to_string(),
            backend: Some("mock".to_string()),
            replace: true,
        };

        let error = run_vm_import_with_format(mock.clone(), &args, true)
            .expect_err("directory-sync failure must not be reported as successful JSON");
        let message = error.to_string();
        append_m66_log(&log_path, format!("error={message}"));
        assert!(
            message.contains("atomically published a complete image")
                && message.contains("crash durability is indeterminate")
                && message.contains("do not assume the previous alias remains")
                && message.contains("retry blindly"),
            "post-publication error must state the observable alias and recovery contract: \
             {message}; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.list_images().expect("list mock images"),
            vec!["ah-base"],
            "the mock must model that publication occurred before durability failed"
        );
        assert_eq!(mock.calls_for("import_image_replacing").len(), 1);
    }

    // -----------------------------------------------------------------
    // SC22 C1d: ah vm gc --older-than
    // -----------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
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

    async fn vm_gc_registry_fixture() -> (
        tempfile::TempDir,
        Database,
        TenantContext,
        PersistentVmGcArtifactRegistry,
    ) {
        let temp = tempfile::tempdir().expect("create VM GC registry fixture");
        let database = Database::open(
            &format!("sqlite:{}", temp.path().join("state.db").display()),
            &Default::default(),
        )
        .await
        .expect("open migrated VM GC registry");
        let tenant = TenantContext::default();
        let registry = PersistentVmGcArtifactRegistry::new(database.clone(), tenant.clone());
        (temp, database, tenant, registry)
    }

    async fn seed_vm_gc_artifact(
        database: &Database,
        tenant: &TenantContext,
        provider: &str,
        reference: &str,
        kind: StartingPointArtifactKind,
        environment_kind: StartingPointExecutionEnvironmentKind,
        environment_name: &str,
    ) -> StartingPointRecord {
        use sha2::{Digest as _, Sha256};
        let suffix = hex::encode(Sha256::digest(format!("{provider}:{reference}").as_bytes()));
        StartingPointStore::new(database.pool(), tenant)
            .record_layer3_project_image_artifact(&RecordLayer3ProjectImageArtifactParams {
                repo_url: format!("https://example.invalid/vm-gc-{suffix}.git"),
                resolved_source_commit: "1111111111111111111111111111111111111111".to_string(),
                source_ref: Some("refs/heads/dev".to_string()),
                recipe_cache_key: suffix.to_string(),
                recipe_name: "vm-gc-fixture".to_string(),
                recipe_toml: "[recipe]\nname = \"vm-gc-fixture\"\n".to_string(),
                source_materialization: StartingPointSourceMaterialization::FullCheckout,
                parent_base_image: "ah-linux-base".to_string(),
                parent_base_image_digest:
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        .to_string(),
                artifact_kind: kind,
                provider: provider.to_string(),
                provider_reference: reference.to_string(),
                execution_environment: StartingPointExecutionEnvironment {
                    kind: environment_kind,
                    name: environment_name.to_string(),
                },
                architecture: StartingPointArchitecture {
                    os: "linux".to_string(),
                    arch: "x86_64".to_string(),
                    variant: None,
                },
                size_bytes: 4096,
                actual_size_bytes: Some(2048),
                logical_size_bytes: Some(4096),
                build_duration: Duration::from_millis(10),
                created_at: chrono::Utc::now(),
            })
            .await
            .expect("seed persisted image artifact")
    }

    fn vm_gc_reconcile_args(dry_run: bool) -> VmGcArgs {
        VmGcArgs {
            keep: None,
            older_than: None,
            dry_run,
            prune_stopped_executors: false,
        }
    }

    /// R6 in the VM-artifact collector, on a hub: its claim goes through
    /// `crate::gc::claim_on_hub`. The hub's answer (a stub daemon here; the
    /// shared claim has real-PostgreSQL tests in `crate::gc`) decides: in use
    /// means no claim, no daemon means no claim, unused means the claim.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn on_a_hub_the_vm_collector_claims_only_what_the_hub_says_is_unused() {
        use crate::session_write::{
            SessionOp, SessionWriteReply, SessionWriteRoute, StubRoute, Unavailable,
        };
        let (temp, database, tenant, _local_registry) = vm_gc_registry_fixture().await;
        let record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-hub-qemu",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let identity = record.artifact_identity.clone().expect("an image artifact");
        let daemon_db = temp.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&daemon_db, "hub-test")
            .expect("the hub's marker");
        let on_hub = |answer: Option<bool>| {
            let route = SessionWriteRoute::stubbed(
                &daemon_db,
                StubRoute(std::sync::Arc::new(move |op: &SessionOp| {
                    match (op, answer) {
                        (_, None) => Err(Unavailable("no daemon in this test".to_string())),
                        (SessionOp::Registry(_), Some(used)) => Ok(SessionWriteReply::Registry {
                            value: serde_json::Value::Bool(used),
                        }),
                        _ => Ok(SessionWriteReply::Done),
                    }
                })),
            );
            PersistentVmGcArtifactRegistry::on_hub(
                database.clone(),
                tenant.clone(),
                crate::gc::HubStartingPointUse::through(&daemon_db, route),
            )
        };
        // (i) A hub session uses it: no claim.
        assert_eq!(
            on_hub(Some(true)).claim_if_not_in_use(&record.id, &identity).expect("claim"),
            None
        );
        assert!(on_hub(Some(true)).is_in_use(&record.id, &identity).expect("check"));
        // (iii) No daemon: no claim, and it counts as in use.
        assert_eq!(
            on_hub(None).claim_if_not_in_use(&record.id, &identity).expect("claim"),
            None
        );
        assert!(on_hub(None).is_in_use(&record.id, &identity).expect("check"));
        // Unused on the hub: claimed.
        assert!(
            on_hub(Some(false))
                .claim_if_not_in_use(&record.id, &identity)
                .expect("claim")
                .is_some()
        );
        assert!(!daemon_db.exists());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_metadata_residue_dry_run_is_nonmutating_and_preserves_existing_images() {
        let log = VmGcTestLog::new("vm-gc-metadata-residue-dry-run");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let stale = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-stale-qemu",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let existing = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-existing-qemu",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let mock = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-existing-qemu");
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &vm_gc_reconcile_args(true),
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("dry-run metadata reconciliation");
        let table = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &vm_gc_reconcile_args(true),
            false,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("human-readable dry-run metadata reconciliation");
        log.record(format!(
            "json_output={output}\ntable_output={table}\ncalls={:#?}\n",
            mock.calls()
        ));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).expect("parse GC JSON");

        assert_eq!(
            json["metadata_residue_candidate_count"],
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["metadata_residue_removed_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["metadata_residue_failure_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["candidates"][0]["record_id"],
            stale.id,
            "log={}",
            log_path.display()
        );
        let store = StartingPointStore::new(database.pool(), &tenant);
        assert!(
            store.get(&stale.id).await.unwrap().is_some(),
            "log={}",
            log_path.display()
        );
        assert!(
            store.get(&existing.id).await.unwrap().is_some(),
            "log={}",
            log_path.display()
        );
        assert!(
            mock.calls_for("delete_image").is_empty(),
            "log={}",
            log_path.display()
        );
        for identity in [
            stale.id.as_str(),
            stale.artifact_identity.as_deref().expect("artifact identity"),
            "ah-stale-qemu",
            "qemu",
        ] {
            assert!(
                table.contains(identity),
                "table output must audit metadata identity {identity:?}; {}",
                m66_log_context(&log_path)
            );
        }
        assert!(
            table.contains(
                "Summary: image candidates=0, metadata residue candidates=1, images deleted=0, metadata residue removed=0, native-image metadata removed=0, failures=0."
            ),
            "table output must audit reconciliation counts; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_metadata_residue_apply_is_idempotent() {
        let log = VmGcTestLog::new("vm-gc-metadata-residue-idempotence");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let stale = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-stale-idempotent",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let mock = ah_vm::mock::MockVmOrchestrator::new().with_id("qemu");
        let apply = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &vm_gc_reconcile_args(false),
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("apply metadata reconciliation");
        let repeat = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &vm_gc_reconcile_args(false),
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("repeat metadata reconciliation");
        log.record(format!(
            "apply={apply}\nrepeat={repeat}\ncalls={:#?}\n",
            mock.calls()
        ));
        let log_path = log.path.clone();
        let apply: serde_json::Value = serde_json::from_str(&apply).unwrap();
        let repeat: serde_json::Value = serde_json::from_str(&repeat).unwrap();

        assert_eq!(
            apply["metadata_residue_candidate_count"],
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            apply["metadata_residue_removed_count"],
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            apply["metadata_residue_removed"][0]["record_id"],
            stale.id,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            repeat["metadata_residue_candidate_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            repeat["metadata_residue_removed_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get_including_tombstoned(&stale.id)
                .await
                .unwrap()
                .is_none(),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            mock.calls_for("image_exists").len(),
            2,
            "apply must probe before and after its atomic claim; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_metadata_residue_restores_claim_when_image_reappears() {
        let log = VmGcTestLog::new("vm-gc-metadata-reappears-after-claim");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-reappearing-image",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let mock = ah_vm::mock::MockVmOrchestrator::new().with_id("qemu");
        mock.set_image_exists_results("ah-reappearing-image", [false, true]);
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &vm_gc_reconcile_args(false),
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("reappearing-image reconciliation report");
        log.record(format!("output={output}\ncalls={:#?}\n", mock.calls()));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
            panic!("parse GC JSON: {error}; {}", m66_log_context(&log_path))
        });

        assert_eq!(
            json["metadata_residue_candidate_count"],
            1,
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            json["metadata_residue_removed_count"],
            0,
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.calls_for("image_exists").len(),
            2,
            "the second probe must happen after the claim; {}",
            m66_log_context(&log_path)
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get(&record.id)
                .await
                .unwrap()
                .is_some(),
            "a reappearing provider image must restore active metadata; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_metadata_residue_scopes_provider_backend_and_excludes_cloud() {
        let log = VmGcTestLog::new("vm-gc-metadata-provider-scope");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let store = StartingPointStore::new(database.pool(), &tenant);
        let qemu = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-stale-qemu-scope",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let docker = seed_vm_gc_artifact(
            &database,
            &tenant,
            "oci",
            "ah-project:stale-docker-scope",
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
            "docker",
        )
        .await;
        sqlx::query(
            "UPDATE starting_points SET artifact_json = '{', storage_json = '{' WHERE id = ?",
        )
        .bind(&docker.id)
        .execute(database.pool())
        .await
        .expect("corrupt unselected Docker ownership fixture");
        let cloud = seed_vm_gc_artifact(
            &database,
            &tenant,
            "aws-ec2",
            "ami-stale-cloud-scope",
            StartingPointArtifactKind::CloudVmImage,
            StartingPointExecutionEnvironmentKind::CloudVm,
            "aws-ec2",
        )
        .await;
        let filesystem = store
            .insert(&ah_local_db::CreateStartingPointParams {
                id: Some("vm-gc-filesystem-scope".to_string()),
                kind: "clean-clone".to_string(),
                repo_url: "https://example.invalid/vm-gc-filesystem-scope.git".to_string(),
                base_commit: "2222222222222222222222222222222222222222".to_string(),
                working_copy_patch: None,
                storage_json: serde_json::json!({
                    "type": "fs-snapshot",
                    "snapshot_id": "vm-gc-filesystem-scope",
                    "provider_kind": "git",
                    "snapshot_meta": {},
                })
                .to_string(),
                disk_usage_bytes: 1024,
                creation_duration_ms: 1,
                artifact: None,
            })
            .await
            .expect("seed non-image starting-point record");
        let mock = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-native-scope");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("scoped QEMU reconciliation");
        log.record(format!("output={output}\ncalls={:#?}\n", mock.calls()));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
            panic!("parse GC JSON: {error}; {}", m66_log_context(&log_path))
        });

        assert!(
            store.get_including_tombstoned(&qemu.id).await.unwrap().is_none(),
            "log={}",
            log_path.display()
        );
        assert!(
            store.get(&docker.id).await.unwrap().is_some(),
            "log={}",
            log_path.display()
        );
        assert!(
            store.get(&cloud.id).await.unwrap().is_some(),
            "{}",
            m66_log_context(&log_path)
        );
        assert!(
            store.get(&filesystem.id).await.unwrap().is_some(),
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            json["image_candidate_count"],
            1,
            "unselected and non-image records must not suppress selected-backend GC; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            json["metadata_residue_failure_count"],
            0,
            "{}",
            m66_log_context(&log_path)
        );
        assert!(
            mock.list_images().unwrap().is_empty(),
            "the selected native image must be deleted; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_malformed_image_ownership_blocks_native_deletion() {
        let log = VmGcTestLog::new("vm-gc-malformed-ownership-fails-closed");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let malformed = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-malformed-ownership",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        sqlx::query(
            "UPDATE starting_points \
             SET artifact_json = '{', artifact_kind = NULL, artifact_identity = NULL, \
                 provider_artifact_ref_json = NULL, execution_environment_json = NULL, \
                 storage_json = ? \
             WHERE id = ?",
        )
        .bind(serde_json::json!({ "type": "image-artifact" }).to_string())
        .bind(&malformed.id)
        .execute(database.pool())
        .await
        .expect("corrupt image ownership fixture");
        let qemu = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-native-with-uncertain-owner-qemu");
        let docker = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("docker")
            .with_image("ah-native-with-uncertain-owner-docker");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&qemu, &docker],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("malformed-ownership fail-closed report");
        log.record(format!(
            "output={output}\nqemu_calls={:#?}\ndocker_calls={:#?}\n",
            qemu.calls(),
            docker.calls()
        ));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
            panic!("parse GC JSON: {error}; {}", m66_log_context(&log_path))
        });

        assert_eq!(
            json["image_candidate_count"],
            0,
            "untrusted ownership must suppress native retention deletion; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            json["metadata_residue_failure_count"],
            2,
            "ambiguous ownership must be auditable for every selected backend; {}",
            m66_log_context(&log_path)
        );
        assert!(
            qemu.calls_for("delete_image").is_empty()
                && docker.calls_for("delete_image").is_empty(),
            "every selected native backend must fail closed on ambiguous catalog ownership; {}",
            m66_log_context(&log_path)
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get(&malformed.id)
                .await
                .unwrap()
                .is_some(),
            "malformed ownership must remain available for diagnosis; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_surviving_ownership_projection_fences_only_its_selected_backend() {
        struct CorruptionCase {
            name: &'static str,
            artifact_json: Option<&'static str>,
            artifact_kind: Option<&'static str>,
            storage_json: &'static str,
            keep_provider_projection: bool,
            keep_environment_projection: bool,
        }

        let log = VmGcTestLog::new("vm-gc-surviving-ownership-projection-fails-closed");
        let cases = [
            CorruptionCase {
                name: "provider-with-absent-discriminators",
                artifact_json: None,
                artifact_kind: None,
                storage_json: "{}",
                keep_provider_projection: true,
                keep_environment_projection: false,
            },
            CorruptionCase {
                name: "provider-with-malformed-json-discriminators",
                artifact_json: Some("{"),
                artifact_kind: None,
                storage_json: "{",
                keep_provider_projection: true,
                keep_environment_projection: false,
            },
            CorruptionCase {
                name: "provider-with-contradictory-filesystem-discriminators",
                artifact_json: Some("{"),
                artifact_kind: Some("filesystem-snapshot"),
                storage_json: r#"{"type":"fs-snapshot","snapshot_id":"wrong-kind","provider_kind":"git","snapshot_meta":{}}"#,
                keep_provider_projection: true,
                keep_environment_projection: false,
            },
            CorruptionCase {
                name: "environment-with-absent-discriminators",
                artifact_json: None,
                artifact_kind: None,
                storage_json: "{}",
                keep_provider_projection: false,
                keep_environment_projection: true,
            },
        ];

        for case in cases {
            let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
            let reference = format!("ah-surviving-ownership-{}", case.name);
            let malformed = seed_vm_gc_artifact(
                &database,
                &tenant,
                "qemu",
                &reference,
                StartingPointArtifactKind::LocalVmImage,
                StartingPointExecutionEnvironmentKind::LocalVm,
                "qemu",
            )
            .await;
            let provider_projection = case
                .keep_provider_projection
                .then(|| malformed.provider_artifact_ref_json.clone())
                .flatten();
            let environment_projection = case
                .keep_environment_projection
                .then(|| malformed.execution_environment_json.clone())
                .flatten();
            sqlx::query(
                "UPDATE starting_points \
                 SET artifact_json = ?, artifact_kind = ?, artifact_identity = NULL, \
                     provider_artifact_ref_json = ?, execution_environment_json = ?, \
                     storage_json = ? \
                 WHERE id = ?",
            )
            .bind(case.artifact_json)
            .bind(case.artifact_kind)
            .bind(provider_projection.as_deref())
            .bind(environment_projection.as_deref())
            .bind(case.storage_json)
            .bind(&malformed.id)
            .execute(database.pool())
            .await
            .unwrap_or_else(|error| panic!("corrupt {} fixture: {error}", case.name));
            let qemu =
                ah_vm::mock::MockVmOrchestrator::new().with_id("qemu").with_image(&reference);
            let docker_reference = format!("ah-unrelated-docker-{}", case.name);
            let docker = ah_vm::mock::MockVmOrchestrator::new()
                .with_id("docker")
                .with_image(&docker_reference);
            let args = VmGcArgs {
                keep: Some(0),
                ..vm_gc_reconcile_args(false)
            };
            let output = run_vm_gc_with_format_and_stale_after_and_registry(
                &[&qemu, &docker],
                &args,
                true,
                Duration::ZERO,
                Some(&registry),
            )
            .unwrap_or_else(|error| panic!("reconcile {} fixture: {error}", case.name));
            log.record(format!(
                "case={}\noutput={output}\nqemu_calls={:#?}\ndocker_calls={:#?}\n",
                case.name,
                qemu.calls(),
                docker.calls()
            ));
            let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
                panic!(
                    "parse {} GC JSON: {error}; {}",
                    case.name,
                    m66_log_context(&log.path)
                )
            });

            assert_eq!(
                json["image_candidate_count"],
                1,
                "{} ownership projection must suppress only QEMU deletion; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                json["metadata_residue_failure_count"],
                1,
                "{} ownership projection must report its malformed record; {}",
                case.name,
                m66_log_context(&log.path)
            );
            let failure = &json["metadata_residue_failures"][0];
            assert_eq!(
                failure["record_id"],
                malformed.id,
                "{} audit failure must identify the malformed row; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                failure["orchestrator"],
                "qemu",
                "{} ownership projection must attribute the failure to QEMU; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                failure["operation"],
                "validate-metadata",
                "{} audit failure must identify metadata validation; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert!(
                failure["error"].as_str().is_some_and(|error| !error.is_empty()),
                "{} audit failure must explain why validation failed; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert!(
                qemu.calls_for("delete_image").is_empty(),
                "{} ownership projection must fence QEMU deletion; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                docker.calls_for("delete_image").len(),
                1,
                "{} must not fence an unrelated selected backend; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                qemu.list_images().expect("list retained QEMU image"),
                vec![reference],
                "{} native image must remain present; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert!(
                docker.list_images().expect("list collected Docker image").is_empty(),
                "{} unrelated Docker image must be collected; {}",
                case.name,
                m66_log_context(&log.path)
            );
            let reloaded = StartingPointStore::new(database.pool(), &tenant)
                .get(&malformed.id)
                .await
                .unwrap_or_else(|error| panic!("reload {} fixture: {error}", case.name))
                .unwrap_or_else(|| panic!("{} malformed metadata was removed", case.name));
            assert_eq!(
                reloaded.artifact_json.as_deref(),
                case.artifact_json,
                "{} malformed artifact metadata must remain unchanged; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                reloaded.artifact_kind.as_deref(),
                case.artifact_kind,
                "{} malformed kind projection must remain unchanged; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                reloaded.provider_artifact_ref_json,
                provider_projection,
                "{} provider projection must remain unchanged; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                reloaded.execution_environment_json,
                environment_projection,
                "{} environment projection must remain unchanged; {}",
                case.name,
                m66_log_context(&log.path)
            );
            assert_eq!(
                reloaded.storage_json,
                case.storage_json,
                "{} malformed storage metadata must remain unchanged; {}",
                case.name,
                m66_log_context(&log.path)
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_unselected_ownership_projections_do_not_fence_selected_backend() {
        let log = VmGcTestLog::new("vm-gc-unselected-ownership-does-not-fence");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let unselected = seed_vm_gc_artifact(
            &database,
            &tenant,
            "lima",
            "ah-unselected-lima",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "lima",
        )
        .await;
        sqlx::query(
            "UPDATE starting_points \
             SET artifact_json = NULL, artifact_kind = NULL, artifact_identity = NULL, \
                 storage_json = '{}' \
             WHERE id = ?",
        )
        .bind(&unselected.id)
        .execute(database.pool())
        .await
        .expect("corrupt unselected ownership fixture");
        let qemu = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-selected-qemu-candidate");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&qemu],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("unselected ownership reconciliation report");
        log.record(format!("output={output}\nqemu_calls={:#?}\n", qemu.calls()));
        let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
            panic!("parse GC JSON: {error}; {}", m66_log_context(&log.path))
        });

        assert_eq!(
            json["image_candidate_count"],
            1,
            "unselected ownership must not suppress selected-backend collection; {}",
            m66_log_context(&log.path)
        );
        assert_eq!(
            json["metadata_residue_failure_count"],
            0,
            "unselected ownership must not be attributed to QEMU; {}",
            m66_log_context(&log.path)
        );
        assert_eq!(
            qemu.calls_for("delete_image").len(),
            1,
            "selected QEMU candidate must be deleted; {}",
            m66_log_context(&log.path)
        );
        assert!(
            qemu.list_images().expect("list collected QEMU image").is_empty(),
            "selected QEMU candidate must not remain; {}",
            m66_log_context(&log.path)
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get(&unselected.id)
                .await
                .expect("reload unselected ownership fixture")
                .is_some(),
            "unselected malformed metadata must remain untouched; {}",
            m66_log_context(&log.path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_conflicting_ownership_fences_every_named_backend() {
        let log = VmGcTestLog::new("vm-gc-conflicting-ownership-fails-closed");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let conflicting = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-conflicting-ownership",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let docker_reference = ProviderNativeArtifactRef {
            provider: "oci".to_string(),
            reference: "ah-conflicting-ownership:latest".to_string(),
            metadata: BTreeMap::new(),
        };
        let docker_environment = StartingPointExecutionEnvironment {
            kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            name: "docker".to_string(),
        };
        sqlx::query(
            "UPDATE starting_points \
             SET provider_artifact_ref_json = ?, execution_environment_json = ? \
             WHERE id = ?",
        )
        .bind(serde_json::to_string(&docker_reference).expect("serialize conflicting provider"))
        .bind(
            serde_json::to_string(&docker_environment).expect("serialize conflicting environment"),
        )
        .bind(&conflicting.id)
        .execute(database.pool())
        .await
        .expect("corrupt indexed ownership projections");
        let qemu = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-native-conflicting-owner-qemu");
        let docker = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("docker")
            .with_image("ah-native-conflicting-owner-docker");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&qemu, &docker],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("conflicting-ownership fail-closed report");
        log.record(format!(
            "output={output}\nqemu_calls={:#?}\ndocker_calls={:#?}\n",
            qemu.calls(),
            docker.calls()
        ));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
            panic!("parse GC JSON: {error}; {}", m66_log_context(&log_path))
        });

        assert_eq!(
            json["image_candidate_count"],
            0,
            "conflicting projections must suppress native retention deletion; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            json["metadata_residue_failure_count"],
            2,
            "every selected backend named by a projection must report the conflict; {}",
            m66_log_context(&log_path)
        );
        assert!(
            qemu.calls_for("delete_image").is_empty()
                && docker.calls_for("delete_image").is_empty(),
            "conflicting ownership must fence both selected backends; {}",
            m66_log_context(&log_path)
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get(&conflicting.id)
                .await
                .unwrap()
                .is_some(),
            "conflicting ownership must remain available for diagnosis; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_metadata_residue_fails_closed_on_inventory_and_probe_errors() {
        let log = VmGcTestLog::new("vm-gc-metadata-inventory-probe-failures");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let qemu_record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-qemu-inventory-uncertain",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let docker_record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "oci",
            "ah-project:probe-uncertain",
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
            "docker",
        )
        .await;
        let qemu = ah_vm::mock::MockVmOrchestrator::new().with_id("qemu");
        qemu.set_list_images_error("synthetic inventory failure");
        let docker = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("docker")
            .with_image("ah-project:probe-uncertain");
        docker.set_image_exists_error("ah-project:probe-uncertain", "synthetic probe failure");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&qemu, &docker],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("fail-closed reconciliation report");
        log.record(format!(
            "output={output}\nqemu_calls={:#?}\ndocker_calls={:#?}\n",
            qemu.calls(),
            docker.calls()
        ));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap();
        let store = StartingPointStore::new(database.pool(), &tenant);

        assert_eq!(
            json["metadata_residue_candidate_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["image_candidate_count"],
            0,
            "provider probe uncertainty must suppress native deletion; log={}",
            log_path.display()
        );
        assert_eq!(
            json["metadata_residue_failure_count"],
            2,
            "log={}",
            log_path.display()
        );
        assert!(
            store.get(&qemu_record.id).await.unwrap().is_some(),
            "log={}",
            log_path.display()
        );
        assert!(
            store.get(&docker_record.id).await.unwrap().is_some(),
            "log={}",
            log_path.display()
        );
        assert!(
            qemu.calls_for("delete_image").is_empty(),
            "log={}",
            log_path.display()
        );
        assert!(
            docker.calls_for("delete_image").is_empty(),
            "log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_native_delete_failure_restores_persisted_metadata() {
        let log = VmGcTestLog::new("vm-gc-native-delete-failure-ordering");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-native-delete-fails",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let mock = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-native-delete-fails");
        mock.set_delete_image_error("ah-native-delete-fails", "synthetic native delete failure")
            .unwrap();
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("native-delete failure report");
        log.record(format!("output={output}\ncalls={:#?}\n", mock.calls()));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert_eq!(json["deleted_count"], 0, "log={}", log_path.display());
        assert_eq!(json["failure_count"], 1, "log={}", log_path.display());
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get(&record.id)
                .await
                .unwrap()
                .is_some(),
            "failed native deletion must restore active metadata; log={}",
            log_path.display()
        );
        assert_eq!(
            mock.list_images().unwrap(),
            vec!["ah-native-delete-fails"],
            "log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_successful_native_delete_removes_persisted_metadata() {
        let log = VmGcTestLog::new("vm-gc-native-delete-metadata-cleanup");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-native-delete-succeeds",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let mock = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-native-delete-succeeds");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("successful native-delete report");
        log.record(format!("output={output}\ncalls={:#?}\n", mock.calls()));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert_eq!(json["deleted_count"], 1, "log={}", log_path.display());
        assert_eq!(
            json["metadata_record_removed_count"],
            1,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["metadata_records_removed"][0]["record_id"],
            record.id,
            "log={}",
            log_path.display()
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get_including_tombstoned(&record.id)
                .await
                .unwrap()
                .is_none(),
            "log={}",
            log_path.display()
        );
        assert!(
            mock.list_images().unwrap().is_empty(),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            mock.calls_for("image_exists").len(),
            2,
            "native cleanup must re-probe after claiming metadata; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_native_candidate_disappearing_after_claim_finalizes_metadata_only() {
        let log = VmGcTestLog::new("vm-gc-native-disappears-after-claim");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-native-disappears",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        let mock = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-native-disappears");
        mock.set_image_exists_results("ah-native-disappears", [true, false]);
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("native disappearance reconciliation report");
        log.record(format!("output={output}\ncalls={:#?}\n", mock.calls()));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|error| {
            panic!("parse GC JSON: {error}; {}", m66_log_context(&log_path))
        });

        assert_eq!(json["deleted_count"], 1, "{}", m66_log_context(&log_path));
        assert_eq!(
            json["metadata_residue_removed_count"],
            1,
            "{}",
            m66_log_context(&log_path)
        );
        assert!(
            mock.calls_for("delete_image").is_empty(),
            "an already-absent image must not be deleted from a stale inventory snapshot; {}",
            m66_log_context(&log_path)
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get_including_tombstoned(&record.id)
                .await
                .unwrap()
                .is_none(),
            "authoritatively absent provider state must finalize the exact claim; {}",
            m66_log_context(&log_path)
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_gc_preserves_native_image_and_metadata_used_by_active_session() {
        let log = VmGcTestLog::new("vm-gc-active-session-protection");
        let (_temp, database, tenant, registry) = vm_gc_registry_fixture().await;
        let record = seed_vm_gc_artifact(
            &database,
            &tenant,
            "qemu",
            "ah-active-session-image",
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            "qemu",
        )
        .await;
        ah_local_db::test_insert_minimal_session_row(
            database.pool(),
            "vm-gc-active-session",
            tenant.org_id().as_str(),
        )
        .await
        .expect("insert active session fixture");
        let sessions = SessionStore::new(database.pool(), &tenant);
        let mut session = sessions
            .get("vm-gc-active-session")
            .await
            .unwrap()
            .expect("active session fixture exists");
        session.base_snapshot_id = Some(record.id.clone());
        session.starting_point_artifact_identity = record.artifact_identity.clone();
        sessions.update(&session).await.expect("bind active session to image artifact");
        let mock = ah_vm::mock::MockVmOrchestrator::new()
            .with_id("qemu")
            .with_image("ah-active-session-image");
        let args = VmGcArgs {
            keep: Some(0),
            ..vm_gc_reconcile_args(false)
        };
        let output = run_vm_gc_with_format_and_stale_after_and_registry(
            &[&mock],
            &args,
            true,
            Duration::ZERO,
            Some(&registry),
        )
        .expect("active-session protection report");
        log.record(format!("output={output}\ncalls={:#?}\n", mock.calls()));
        let log_path = log.path.clone();
        let json: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert_eq!(
            json["image_candidate_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            json["metadata_residue_candidate_count"],
            0,
            "log={}",
            log_path.display()
        );
        assert!(
            StartingPointStore::new(database.pool(), &tenant)
                .get(&record.id)
                .await
                .unwrap()
                .is_some(),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            mock.list_images().unwrap(),
            vec!["ah-active-session-image"],
            "log={}",
            log_path.display()
        );
        assert!(
            mock.calls_for("delete_image").is_empty(),
            "log={}",
            log_path.display()
        );
    }

    /// `--older-than` with a backend that exposes timestamps prunes
    /// only images older than the cutoff. Mock images use
    /// `with_image_at` so the test is deterministic.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn starting_point_image_prefix_handles_vm_filenames_and_oci_tags() {
        let log_path = write_m66_log(
            "starting-point-image-prefix-reference-variants",
            "checking VM filename and OCI tag prefix derivation\n",
        );
        let vm_prefix = starting_point_image_prefix(
            "ah-linux-nixos-24.11-agent-harbor-startingpoint-abc123-deadbeef",
            "startingpoint-abc123-deadbeef",
        );
        let oci_prefix = starting_point_image_prefix(
            "ah-linux-nixos-agent-harbor:startingpoint-abc123-deadbeef",
            "startingpoint-abc123-deadbeef",
        );
        append_m66_log(
            &log_path,
            format!("vm_prefix={vm_prefix:?}\noci_prefix={oci_prefix:?}"),
        );

        assert_eq!(
            vm_prefix.as_deref(),
            Some("ah-linux-nixos-24.11-agent-harbor-startingpoint-"),
            "{}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            oci_prefix.as_deref(),
            Some("ah-linux-nixos-agent-harbor:startingpoint-"),
            "{}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_prunes_only_old_layer4_images_for_current_recipe() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log(
            "starting-point-retention-recipe-scope",
            "checking recipe-scoped count retention\n",
        );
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

        let outcome = expect_m66_result(
            apply_starting_point_retention(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&retention),
            ),
            "apply recipe-scoped starting-point retention",
            &log_path,
        );
        let images = expect_m66_result(
            mock.list_images(),
            "list images after recipe-scoped retention",
            &log_path,
        );
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\nimages={images:?}\ncalls={:?}",
                outcome.deleted,
                outcome.failures,
                mock.calls(),
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![
                "ah-linux-nixos-24.11-agent-harbor-startingpoint-old.qcow2".to_string(),
                "ah-linux-nixos-24.11-agent-harbor-startingpoint-mid.qcow2".to_string()
            ],
            "only old Layer-4 images for this recipe should be pruned; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome.failures.is_empty(),
            "unexpected failures: {:?}; {}",
            outcome.failures,
            m66_log_context(&log_path)
        );
        assert!(
            images.contains(&"/store/ah-linux-nixos-24.11-agent-harbor.qcow2".to_string()),
            "Layer-3 project image must not be matched by Layer-4 retention; {}",
            m66_log_context(&log_path)
        );
        assert!(
            images.contains(&"/store/ah-linux-nixos-base.qcow2".to_string()),
            "base image must not be matched by Layer-4 retention; {}",
            m66_log_context(&log_path)
        );
        assert!(
            images.contains(&"/store/ah-other-project-startingpoint-old.qcow2".to_string()),
            "other recipes' starting-point images must not be pruned; {}",
            m66_log_context(&log_path)
        );
        assert!(
            images.contains(&format!("/store/{current_image}.qcow2")),
            "the just-built starting-point image must always be preserved; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.calls_for("delete_image").len(),
            2,
            "retention should delete exactly the two old matching images; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_count_includes_current_in_total_after_exact_deduplication() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log(
            "starting-point-retention-current-count-deduplication",
            "checking total keep_count accounting with a tied-old current image and duplicate rows\n",
        );
        let current_image = "ah-project:startingpoint-current";
        let expired_old = "ah-project:startingpoint-expired-old";
        let expired_mid = "ah-project:startingpoint-expired-mid";
        let retained_mid = "ah-project:startingpoint-retained-mid";
        let retained_new = "ah-project:startingpoint-retained-new";
        let now = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at(current_image, now - chrono::Duration::days(5))
            .with_image_at(current_image, now - chrono::Duration::days(5))
            .with_image_at(expired_old, now - chrono::Duration::days(5))
            .with_image_at(expired_mid, now - chrono::Duration::days(4))
            .with_image_at(retained_mid, now - chrono::Duration::days(2))
            .with_image_at(retained_new, now - chrono::Duration::days(1))
            .with_image_at(retained_new, now - chrono::Duration::days(1));

        let outcome = expect_m66_result(
            apply_starting_point_retention(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&Retention {
                    keep_count: Some(3),
                    keep_for: None,
                }),
            ),
            "apply count-only starting-point retention",
            &log_path,
        );
        let images = expect_m66_result(
            mock.list_images(),
            "list images after count-only retention",
            &log_path,
        );
        let unique_matching_images = images
            .iter()
            .filter(|image| image.starts_with("ah-project:startingpoint-"))
            .cloned()
            .collect::<BTreeSet<_>>();
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\nimages={images:?}\nunique_matching={unique_matching_images:?}\ncalls={:?}",
                outcome.deleted,
                outcome.failures,
                mock.calls(),
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![expired_old.to_string(), expired_mid.to_string()],
            "current must consume one of three retained slots even when it sorts oldest; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome.failures.is_empty(),
            "count-only retention must complete without failures; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            unique_matching_images,
            BTreeSet::from([
                current_image.to_string(),
                retained_mid.to_string(),
                retained_new.to_string(),
            ]),
            "keep_count=3 must leave exactly three unique matching references; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.calls_for("delete_image").len(),
            2,
            "duplicate inventory rows must not distort the count or duplicate deletion; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_current_equivalent_references_share_one_revision_slot() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log(
            "starting-point-retention-current-equivalent-references",
            "checking that backend spellings of the current revision share one count slot\n",
        );
        let current_image = "ah-project:startingpoint-current";
        let current_store_path = "/store/ah-project:startingpoint-current.qcow2";
        let old_image = "ah-project:startingpoint-old";
        let mid_image = "ah-project:startingpoint-mid";
        let new_image = "ah-project:startingpoint-new";
        let now = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at(current_image, now)
            .with_image_at(current_store_path, now)
            .with_image_at(old_image, now - chrono::Duration::days(3))
            .with_image_at(mid_image, now - chrono::Duration::days(2))
            .with_image_at(new_image, now - chrono::Duration::days(1));

        let outcome = expect_m66_result(
            apply_starting_point_retention(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&Retention {
                    keep_count: Some(3),
                    keep_for: None,
                }),
            ),
            "apply retention with equivalent current references",
            &log_path,
        );
        let images = expect_m66_result(
            mock.list_images(),
            "list images after equivalent-current retention",
            &log_path,
        );
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\nimages={images:?}\ncalls={:?}",
                outcome.deleted,
                outcome.failures,
                mock.calls(),
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![old_image.to_string()],
            "three retained revisions are current, mid, and new even when current has two references; {}",
            m66_log_context(&log_path)
        );
        for current_reference in [current_image, current_store_path] {
            assert!(
                images.contains(&current_reference.to_string()),
                "every reference equivalent to the current revision must remain protected; {}",
                m66_log_context(&log_path)
            );
        }
        for retained_revision in [mid_image, new_image] {
            assert!(
                images.contains(&retained_revision.to_string()),
                "the two newest non-current revisions must fill the remaining count slots; {}",
                m66_log_context(&log_path)
            );
        }
        assert!(
            outcome.failures.is_empty(),
            "equivalent-current retention must complete without failures; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.calls_for("delete_image").len(),
            1,
            "only the oldest non-current revision should be deleted; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_zero_count_preserves_only_current_safety_floor() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log(
            "starting-point-retention-zero-count-current-floor",
            "checking keep_count=0 current-image safety floor\n",
        );
        let current_image = "ah-project:startingpoint-current";
        let old_image = "ah-project:startingpoint-old";
        let new_image = "ah-project:startingpoint-new";
        let now = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at(current_image, now - chrono::Duration::days(2))
            .with_image_at(old_image, now - chrono::Duration::days(3))
            .with_image_at(new_image, now - chrono::Duration::days(1));

        let outcome = expect_m66_result(
            apply_starting_point_retention(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&Retention {
                    keep_count: Some(0),
                    keep_for: None,
                }),
            ),
            "apply zero-count starting-point retention",
            &log_path,
        );
        let images = expect_m66_result(
            mock.list_images(),
            "list images after zero-count retention",
            &log_path,
        );
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\nimages={images:?}\ncalls={:?}",
                outcome.deleted,
                outcome.failures,
                mock.calls(),
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![old_image.to_string(), new_image.to_string()],
            "zero count must prune every non-current matching image; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            images,
            vec![current_image.to_string()],
            "the current image is the one-image safety floor for keep_count=0; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome.failures.is_empty(),
            "zero-count retention must complete without failures; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_combines_count_and_age_permissively_with_current_counted() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log(
            "starting-point-retention-count-age-permissive",
            "checking that either count or age retention is sufficient\n",
        );
        let current_image = "ah-project:startingpoint-current";
        let expired_image = "ah-project:startingpoint-expired";
        let recent_image = "ah-project:startingpoint-recent";
        let now = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at(current_image, now - chrono::Duration::days(20))
            .with_image_at(expired_image, now - chrono::Duration::days(10))
            .with_image_at(recent_image, now - chrono::Duration::hours(1));

        let outcome = expect_m66_result(
            apply_starting_point_retention(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&Retention {
                    keep_count: Some(1),
                    keep_for: Some("2d".to_string()),
                }),
            ),
            "apply combined starting-point retention",
            &log_path,
        );
        let images = expect_m66_result(
            mock.list_images(),
            "list images after combined retention",
            &log_path,
        );
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\nimages={images:?}\ncalls={:?}",
                outcome.deleted,
                outcome.failures,
                mock.calls(),
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![expired_image.to_string()],
            "only an image outside both retention windows may be deleted; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            images,
            vec![current_image.to_string(), recent_image.to_string()],
            "current is retained by count and recent is retained by age; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome.failures.is_empty(),
            "combined retention must complete without failures; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_age_only_protects_unknown_timestamps() {
        use ah_vm::VmOrchestrator as _;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = write_m66_log(
            "starting-point-retention-age-only-unknown-timestamp",
            "checking conservative age-only handling for unknown timestamps\n",
        );
        let current_image = "ah-project:startingpoint-current";
        let expired_image = "ah-project:startingpoint-expired";
        let recent_image = "ah-project:startingpoint-recent";
        let unknown_image = "ah-project:startingpoint-unknown";
        let now = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at(current_image, now - chrono::Duration::days(20))
            .with_image_at(expired_image, now - chrono::Duration::days(10))
            .with_image_at(recent_image, now - chrono::Duration::hours(1))
            .with_image_at(unknown_image, now - chrono::Duration::days(30))
            .with_image_at(unknown_image, now - chrono::Duration::days(30));
        // Leave one inventory row but remove its timestamp metadata, modeling
        // a backend that can enumerate an image without reporting its age.
        expect_m66_result(
            mock.delete_image(unknown_image),
            "prepare unknown-timestamp inventory row",
            &log_path,
        );
        mock.clear_calls();

        let outcome = expect_m66_result(
            apply_starting_point_retention(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&Retention {
                    keep_count: None,
                    keep_for: Some("2d".to_string()),
                }),
            ),
            "apply age-only starting-point retention",
            &log_path,
        );
        let images = expect_m66_result(
            mock.list_images(),
            "list images after age-only retention",
            &log_path,
        );
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\nimages={images:?}\ncalls={:?}",
                outcome.deleted,
                outcome.failures,
                mock.calls(),
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![expired_image.to_string()],
            "age-only retention may delete only the known-expired non-current image; {}",
            m66_log_context(&log_path)
        );
        for protected_image in [current_image, recent_image, unknown_image] {
            assert!(
                images.contains(&protected_image.to_string()),
                "current, recent, and unknown-age images must remain protected; {}",
                m66_log_context(&log_path)
            );
        }
        assert!(
            outcome.failures.is_empty(),
            "unknown timestamp is conservative metadata, not a retention failure; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            mock.calls_for("delete_image").len(),
            1,
            "age-only retention should attempt only the known-expired image; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_prunes_only_stopped_owned_resources_for_expired_image() {
        use ah_vm::mock::MockVmOrchestrator;
        use ah_vm::{VmCreateOptions, VmOrchestrator as _, VmState};

        fn create_vm(
            mock: &MockVmOrchestrator,
            name: &str,
            image: &str,
            log_path: &Path,
        ) -> String {
            expect_m66_result(
                mock.create_vm(&VmCreateOptions {
                    name: Some(name),
                    image,
                    cpus: None,
                    memory_mb: None,
                    disk_gb: None,
                    mounts: Vec::new(),
                    ssh_user: None,
                    cloud_init: None,
                }),
                &format!("create mock VM {name}"),
                log_path,
            )
        }

        let log_path = write_m66_log(
            "starting-point-retention-stopped-resource-cleanup",
            "checking crash-leftover resource cleanup before image retention\n",
        );
        let failed_delete_ts = chrono::Utc::now() - chrono::Duration::days(4);
        let old_ts = chrono::Utc::now() - chrono::Duration::days(3);
        let retained_ts = chrono::Utc::now() - chrono::Duration::days(1);
        let current_ts = chrono::Utc::now();
        let old_image = "ah-project:startingpoint-old";
        let failed_delete_image = "ah-project:startingpoint-delete-failure";
        let retained_image = "ah-project:startingpoint-retained";
        let current_image = "ah-project:startingpoint-current";
        let different_image = "ah-other:startingpoint-old";
        let colliding_image = "registry.example/team/ah-project:startingpoint-old";
        let mock = MockVmOrchestrator::new()
            .with_image_at(failed_delete_image, failed_delete_ts)
            .with_image_at(old_image, old_ts)
            .with_image_at(old_image, old_ts)
            .with_image_at(retained_image, retained_ts)
            .with_image_at(current_image, current_ts);

        let stale_executor = create_vm(&mock, "ah-dc-stale-executor", old_image, &log_path);
        let stale_helper = create_vm(&mock, "ah-flatten-stale-helper", old_image, &log_path);
        let raced_running = create_vm(&mock, "ah-dc-raced-running", old_image, &log_path);
        let running = create_vm(&mock, "ah-dc-running", old_image, &log_path);
        expect_m66_result(mock.start_vm(&running), "start running executor", &log_path);
        let paused = create_vm(&mock, "ah-flatten-paused", old_image, &log_path);
        expect_m66_result(
            mock.set_vm_state(&paused, VmState::Paused),
            "pause flatten helper",
            &log_path,
        );
        let non_ah = create_vm(&mock, "user-container", old_image, &log_path);
        let current = create_vm(&mock, "ah-dc-current", current_image, &log_path);
        let retained = create_vm(&mock, "ah-flatten-retained", retained_image, &log_path);
        let different = create_vm(&mock, "ah-dc-different", different_image, &log_path);
        let registry_collision = create_vm(
            &mock,
            "ah-dc-registry-collision",
            colliding_image,
            &log_path,
        );
        let unknown = create_vm(&mock, "ah-dc-unknown-image", old_image, &log_path);
        expect_m66_result(
            mock.set_vm_image_unknown(&unknown),
            "hide VM image metadata",
            &log_path,
        );
        let lookup_failure = create_vm(&mock, "ah-flatten-lookup-failure", old_image, &log_path);
        expect_m66_result(
            mock.set_vm_image_error(&lookup_failure, "synthetic image lookup failure"),
            "inject image lookup failure",
            &log_path,
        );
        expect_m66_result(
            mock.set_delete_vm_error(
                &raced_running,
                "container became running before non-forced deletion",
            ),
            "inject stopped-to-running deletion race",
            &log_path,
        );
        expect_m66_result(
            mock.set_delete_image_error(failed_delete_image, "synthetic image deletion failure"),
            "inject image deletion failure",
            &log_path,
        );
        mock.clear_calls();

        let outcome = expect_m66_result(
            apply_starting_point_retention_with_resource_reconciliation(
                &mock,
                current_image,
                "startingpoint-current",
                Some(&Retention {
                    keep_count: Some(2),
                    keep_for: None,
                }),
                true,
            ),
            "run starting-point retention",
            &log_path,
        );
        let calls = mock.calls();
        append_m66_log(
            &log_path,
            format!(
                "deleted={:?}\nfailures={:?}\ncalls={calls:?}",
                outcome.deleted, outcome.failures
            ),
        );

        assert_eq!(
            outcome.deleted,
            vec![old_image.to_string()],
            "the image deletion result must still be reported after a resource deletion failure; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            outcome.failures.len(),
            3,
            "lookup, resource deletion, and image deletion failures must each be reported; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome
                .failures
                .iter()
                .any(|failure| failure.contains("synthetic image lookup failure")),
            "image lookup failure must be retained in the outcome; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome
                .failures
                .iter()
                .any(|failure| failure.contains("became running before non-forced deletion")),
            "the stopped-to-running race must be preserved and reported; {}",
            m66_log_context(&log_path)
        );
        assert!(
            outcome
                .failures
                .iter()
                .any(|failure| failure.contains("synthetic image deletion failure")),
            "image deletion failure must be retained in the outcome; {}",
            m66_log_context(&log_path)
        );

        for deleted_vm in [&stale_executor, &stale_helper] {
            assert!(
                matches!(mock.get_vm(deleted_vm), Err(ah_vm::VmError::NotFound(_))),
                "matched stopped AH resource {deleted_vm} should be deleted; {}",
                m66_log_context(&log_path)
            );
        }
        for preserved_vm in [
            &raced_running,
            &running,
            &paused,
            &non_ah,
            &current,
            &retained,
            &different,
            &registry_collision,
            &unknown,
            &lookup_failure,
        ] {
            assert!(
                mock.get_vm(preserved_vm).is_ok(),
                "resource {preserved_vm} must be preserved; {}",
                m66_log_context(&log_path)
            );
        }

        let mut actual_vm_deletions = calls
            .iter()
            .filter(|call| call.method == "delete_vm")
            .map(|call| (call.args[0].clone(), call.args[1].clone()))
            .collect::<Vec<_>>();
        actual_vm_deletions.sort();
        let mut expected_vm_deletions = vec![
            (stale_executor.clone(), "force=false".to_string()),
            (stale_helper.clone(), "force=false".to_string()),
            (raced_running.clone(), "force=false".to_string()),
        ];
        expected_vm_deletions.sort();
        assert_eq!(
            actual_vm_deletions,
            expected_vm_deletions,
            "only stopped owned resources with an exact expired-image match may be deleted; {}",
            m66_log_context(&log_path)
        );

        let image_delete_index = calls
            .iter()
            .position(|call| call.method == "delete_image" && call.args == [old_image])
            .unwrap_or_else(|| {
                panic!(
                    "missing expired image deletion call; {}",
                    m66_log_context(&log_path)
                )
            });
        assert!(
            calls
                .iter()
                .enumerate()
                .filter(|(_, call)| call.method == "delete_vm")
                .all(|(index, _)| index < image_delete_index),
            "all matched resources must be pruned before deleting the expired image; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            calls.iter().filter(|call| call.method == "delete_image").count(),
            2,
            "each distinct expired image should be attempted exactly once; {}",
            m66_log_context(&log_path)
        );
        for image in [old_image, failed_delete_image] {
            assert_eq!(
                calls
                    .iter()
                    .filter(|call| call.method == "delete_image" && call.args == [image])
                    .count(),
                1,
                "duplicate image inventory rows must not duplicate cleanup for {image}; {}",
                m66_log_context(&log_path)
            );
        }

        let looked_up_ids = calls
            .iter()
            .filter(|call| call.method == "vm_image")
            .map(|call| call.args[0].as_str())
            .collect::<BTreeSet<_>>();
        assert!(
            !looked_up_ids.contains(running.as_str())
                && !looked_up_ids.contains(paused.as_str())
                && !looked_up_ids.contains(non_ah.as_str()),
            "non-stopped and non-owned resources must not even have image metadata inspected; {}",
            m66_log_context(&log_path)
        );
        assert!(
            looked_up_ids.contains(unknown.as_str())
                && looked_up_ids.contains(lookup_failure.as_str())
                && looked_up_ids.contains(registry_collision.as_str()),
            "unknown, failed, and colliding image lookup paths must be exercised conservatively; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_retention_isolates_container_inventory_failures_to_docker() {
        use ah_vm::mock::MockVmOrchestrator;

        fn retention_mock() -> MockVmOrchestrator {
            let old_ts = chrono::Utc::now() - chrono::Duration::days(2);
            MockVmOrchestrator::new()
                .with_image_at("ah-project:startingpoint-old", old_ts)
                .with_image_at("ah-project:startingpoint-current", chrono::Utc::now())
        }

        let log_path = write_m66_log(
            "starting-point-retention-container-inventory-failure",
            "checking backend-specific stopped-container reconciliation\n",
        );
        let retention = Retention {
            keep_count: Some(1),
            keep_for: None,
        };

        let non_container = retention_mock();
        non_container.set_list_vms_error("irrelevant non-container inventory failure");
        let non_container_outcome = expect_m66_result(
            apply_starting_point_retention(
                &non_container,
                "ah-project:startingpoint-current",
                "startingpoint-current",
                Some(&retention),
            ),
            "run non-container starting-point retention",
            &log_path,
        );

        let docker = retention_mock();
        docker.set_list_vms_error("synthetic Docker inventory failure");
        let docker_outcome = expect_m66_result(
            apply_starting_point_retention_with_resource_reconciliation(
                &docker,
                "ah-project:startingpoint-current",
                "startingpoint-current",
                Some(&retention),
                true,
            ),
            "run Docker starting-point retention",
            &log_path,
        );
        append_m66_log(
            &log_path,
            format!(
                "non_container_deleted={:?}\nnon_container_failures={:?}\n\
                 non_container_calls={:?}\ndocker_deleted={:?}\ndocker_failures={:?}\n\
                 docker_calls={:?}",
                non_container_outcome.deleted,
                non_container_outcome.failures,
                non_container.calls(),
                docker_outcome.deleted,
                docker_outcome.failures,
                docker.calls(),
            ),
        );

        assert_eq!(
            non_container_outcome.deleted,
            vec!["ah-project:startingpoint-old"],
            "non-container image retention should remain functional; {}",
            m66_log_context(&log_path)
        );
        assert!(
            non_container_outcome.failures.is_empty(),
            "an unrelated VM inventory failure must not affect non-container retention; {}",
            m66_log_context(&log_path)
        );
        assert!(
            non_container.calls_for("list_vms").is_empty(),
            "non-container retention must not inspect VM inventory; {}",
            m66_log_context(&log_path)
        );

        assert_eq!(
            docker_outcome.deleted,
            vec!["ah-project:startingpoint-old"],
            "Docker retention should still attempt unforced image deletion; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            docker_outcome.failures.len(),
            1,
            "Docker inventory failure should be reported exactly once; {}",
            m66_log_context(&log_path)
        );
        assert!(
            docker_outcome.failures[0].contains("synthetic Docker inventory failure"),
            "Docker inventory diagnostic should be preserved; {}",
            m66_log_context(&log_path)
        );
        assert_eq!(
            docker.calls_for("list_vms").len(),
            1,
            "Docker retention should inspect stopped crash residue once; {}",
            m66_log_context(&log_path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
