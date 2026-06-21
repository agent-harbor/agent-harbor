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

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_vm::{VmInfo, VmOrchestrator};
use ah_vm_recipe::{BuildOptions, Recipe, RecipeDriver};
use anyhow::{Context as _, Result, bail};
use clap::Args;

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
/// Materialises a per-commit / per-dirty-state image on top of a
/// Layer-3 project image. See
/// `specs/Public/Session-Starting-Points.md §"Starting Point
/// Lifecycle"` for the model.
///
/// Two modes:
///   --clean (default): check out HEAD on top of the Layer-3 image
///                       and run the project's build command.
///   --dirty           : rsync the host's uncommitted changes from
///                       the workspace bind-mount and skip the
///                       checkout.
///
/// The output image is tagged
/// `<recipe.name>-startingpoint-<short-sha>` so multiple per-commit
/// starting points can co-exist locally without name collisions.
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

    /// Materialize from the host's uncommitted worktree. Rsync's the
    /// dirty tree into the image before tagging.
    #[arg(long, conflicts_with = "clean")]
    pub dirty: bool,

    /// Commit ref to materialise in `--clean` mode (default: `HEAD`).
    #[arg(long, value_name = "REF")]
    pub r#ref: Option<String>,

    /// Override the auto-selected backend.
    #[arg(long)]
    pub backend: Option<String>,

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
    let recipe_root = recipe_path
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
        .unwrap_or_else(|| PathBuf::from("."));
    let recipe_bytes = std::fs::read(&recipe_path)
        .with_context(|| format!("read recipe {}", recipe_path.display()))?;
    let recipe =
        Recipe::from_str(std::str::from_utf8(&recipe_bytes).context("recipe is not UTF-8")?)
            .with_context(|| format!("parse recipe {}", recipe_path.display()))?;

    let work_dir = std::env::temp_dir().join("ah-vm-build");
    let _ = std::fs::create_dir_all(&work_dir);
    let driver = RecipeDriver::new(orch, work_dir);

    let opts = BuildOptions {
        no_cache: args.no_cache || args.rebuild,
        from_stage: args.from_stage.clone(),
        keep_on_failure: args.keep_on_failure,
        tag_override: args.tag.clone(),
        verbose: false,
    };

    let ah_digest = self_digest().unwrap_or_else(|_| "unknown".to_string());

    let outcome = driver.build(&recipe, &recipe_bytes, recipe_root, opts, &ah_digest)?;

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
    } else {
        out.push_str(&format!(
            "built image: {} (key {})\n",
            outcome.image_name, outcome.cache_key
        ));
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
/// don't expose per-image creation timestamps (everyone except Tart
/// and the mock today) return [`VmError::NotAvailable`]; the GC sweep
/// for those backends emits a NOTE line and falls back to the
/// `--keep <N>` count-based heuristic, preserving the previous
/// behavior so the command stays useful across mixed-backend
/// workstations.
pub fn run_vm_gc(orchestrators: &[&dyn VmOrchestrator], args: &VmGcArgs) -> Result<String> {
    let mut out = String::new();
    let mut to_delete: Vec<(String, String, &dyn VmOrchestrator)> = Vec::new();
    let mut older_than_skipped_backends: Vec<&str> = Vec::new();

    // Resolve --older-than into an absolute cutoff. Bail loudly on a
    // malformed duration so the operator notices their mistake before
    // the sweep silently does nothing.
    let cutoff: Option<chrono::DateTime<chrono::Utc>> = match &args.older_than {
        Some(s) => Some(chrono::Utc::now() - parse_human_duration(s)?),
        None => None,
    };

    for orch in orchestrators {
        let vms: Vec<VmInfo> = match orch.list_vms() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let mut candidates: Vec<_> =
            vms.into_iter().filter(|v| v.name.starts_with("ah-")).collect();
        candidates.sort_by(|a, b| a.name.cmp(&b.name));

        // SC22 C1d: when --older-than is set, filter by image age via
        // `image_created_at`. We treat each `VmInfo.name` as a
        // queryable image alias — for Tart this matches the bundle
        // name; for the mock it matches the image registered via
        // `with_image_at`.
        if let Some(cutoff_ts) = cutoff {
            let mut filtered: Vec<VmInfo> = Vec::new();
            let mut backend_supports_age = true;
            for vm in candidates {
                match orch.image_created_at(&vm.name) {
                    Ok(created_at) => {
                        if created_at <= cutoff_ts {
                            filtered.push(vm);
                        }
                    }
                    Err(ah_vm::VmError::NotAvailable(_)) => {
                        backend_supports_age = false;
                        filtered.push(vm);
                    }
                    Err(_) => {
                        // Treat unknown / lookup failures conservatively:
                        // skip the candidate (don't delete on an
                        // ambiguous result).
                        continue;
                    }
                }
            }
            if !backend_supports_age {
                older_than_skipped_backends.push(orch.id());
            }
            candidates = filtered;
        }

        if let Some(keep) = args.keep {
            if candidates.len() > keep {
                let drop_count = candidates.len() - keep;
                for vm in candidates.into_iter().take(drop_count) {
                    to_delete.push((vm.id.clone(), vm.name.clone(), *orch));
                }
            }
        } else if cutoff.is_some() {
            // --older-than without --keep: queue every age-filtered
            // candidate for deletion.
            for vm in candidates {
                to_delete.push((vm.id.clone(), vm.name.clone(), *orch));
            }
        }
    }

    if to_delete.is_empty() {
        out.push_str("Nothing to GC.\n");
    } else if args.dry_run {
        out.push_str("Would delete:\n");
        for (_, name, orch) in &to_delete {
            out.push_str(&format!("  {} ({})\n", name, orch.id()));
        }
    } else {
        for (id, name, orch) in &to_delete {
            match orch.delete_vm(id, true) {
                Ok(()) => out.push_str(&format!("Deleted {} ({}).\n", name, orch.id())),
                Err(e) => {
                    out.push_str(&format!("Failed to delete {} ({}): {e}\n", name, orch.id()))
                }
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
    let opts = ah_vm::VmCreateOptions {
        name: Some(&ephemeral_name),
        image: &args.image,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: Vec::new(),
        cloud_init: None,
    };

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

    let user = args.user.clone().unwrap_or(endpoint.user.clone());
    let mut ssh_cmd = Command::new("ssh");
    ssh_cmd
        .arg(format!("{user}@{}", endpoint.host))
        .arg("-p")
        .arg(endpoint.port.to_string())
        // Avoid prompting for host-key prompts on ephemeral VMs.
        .arg("-o")
        .arg("StrictHostKeyChecking=no")
        .arg("-o")
        .arg("UserKnownHostsFile=/dev/null")
        // Keep the operator's terminal interactive: inherit stdio.
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    if let Some(ref key) = endpoint.identity_file {
        ssh_cmd.arg("-i").arg(key);
    }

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
/// - Other backends: keep the documented stub since no other backend
///   in this workspace ships an import primitive yet.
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

    // Inspect the orchestrator id so we can pick the right CLI
    // invocation. We deliberately keep the dispatch in this thin
    // wrapper (rather than adding an `import_image` trait method) so
    // the trait surface stays focused on lifecycle operations.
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
        other => bail!(
            "ah vm import: backend '{other}' has no documented import primitive; \
             load the artifact via the backend's native tool and then run \
             `ah vm inspect <name>` to confirm registration"
        ),
    }
}

/// Implementation of `ah vm starting-point` (SC11 Layer-4).
///
/// Drives the Layer-3 project recipe + materialises a Layer-4
/// per-commit / per-dirty-state image tagged
/// `<recipe.name>-startingpoint-<sha>`. The substance mirrors
/// `scripts/dev-vm/stage3-starting-point.sh` for the VM case and
/// `scripts/dev-vm/stages/agent-harbor-starting-point.sh` for the
/// devcontainer case.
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
    let sha_output = std::process::Command::new("git")
        .args(["rev-parse", "--short", target_ref.as_str()])
        .current_dir(&workdir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    let tag_suffix = match mode {
        "clean" => format!("startingpoint-{sha_output}"),
        "dirty" => format!("startingpoint-{sha_output}-dirty"),
        _ => unreachable!(),
    };

    // 3. In dry-run mode, render the plan and exit.
    if args.dry_run {
        let recipe_bytes = std::fs::read(&recipe_path)
            .with_context(|| format!("read recipe {}", recipe_path.display()))?;
        let recipe =
            Recipe::from_str(std::str::from_utf8(&recipe_bytes).context("recipe is not UTF-8")?)
                .with_context(|| format!("parse recipe {}", recipe_path.display()))?;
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
                "sha": sha_output,
                "tag": tag_suffix,
                "stage": "scripts/dev-vm/stages/agent-harbor-starting-point.sh",
                "env": {
                    "AH_STARTING_POINT_MODE": "<mode>",
                    "AH_STARTING_POINT_REF": "<ref>",
                },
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
            tag_suffix,
        ));
        out.push_str(
            "\nIn-container stage that would be invoked: \
             scripts/dev-vm/stages/agent-harbor-starting-point.sh\n\
             with AH_STARTING_POINT_MODE=<mode> AH_STARTING_POINT_REF=<ref>.\n",
        );
        return Ok(out);
    }

    // 4. Delegate to run_vm_build with the per-commit tag override.
    // The recipe driver's cache-key path correctly factors the tag
    // override into the per-build identity so multiple starting
    // points at different commits don't collide in the image cache.
    let build_args = VmBuildArgs {
        recipe: Some(recipe_path.clone()),
        backend: args.backend.clone(),
        tag: Some(tag_suffix.clone()),
        cache_from: None,
        from_stage: None,
        // For dirty mode, force a fresh stage execution so the
        // rsync'd worktree actually ends up in the image (cache hits
        // would skip the bootstrap stage entirely).
        no_cache: mode == "dirty",
        rebuild: false,
        keep_on_failure: false,
        auto: true,
    };

    // Set the env vars the in-container starting-point stage reads
    // for mode + ref, then run the build.
    // SAFETY: single-threaded CLI; no other threads racing on env.
    unsafe {
        std::env::set_var("AH_STARTING_POINT_MODE", mode);
        std::env::set_var("AH_STARTING_POINT_REF", &target_ref);
    }

    let out = run_vm_build(orch, &build_args, start_dir, json)?;
    if json {
        let build: serde_json::Value =
            serde_json::from_str(out.trim()).context("parse build JSON output")?;
        Ok(serde_json::to_string_pretty(&serde_json::json!({
            "command": "ah vm starting-point",
            "dry_run": false,
            "mode": mode,
            "ref": target_ref,
            "sha": sha_output,
            "tag": tag_suffix,
            "build": build,
        }))? + "\n")
    } else {
        Ok(format!(
            "ah vm starting-point: mode={mode} ref={target_ref} sha={sha_output}\n{out}"
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vm_recipe::MockOrchestrator;
    use std::io::Write;

    fn write_file(p: &Path, content: &str) {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(content.as_bytes()).unwrap();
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

    #[test]
    fn run_vm_build_against_mock_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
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
            no_cache: false,
            rebuild: false,
            keep_on_failure: false,
            auto: true,
        };
        let out = run_vm_build(mock, &args, Some(root), false).expect("build");
        assert!(out.contains("built image:"), "got: {out}");
        assert!(out.contains("stage first: exit 0"));
    }

    #[test]
    fn run_vm_build_json_reports_image_cache_key_and_stages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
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
        assert_eq!(parsed["stages"][0]["name"], "first");
        assert_eq!(parsed["stages"][0]["exit_code"], 0);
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
            parsed["stage"],
            "scripts/dev-vm/stages/agent-harbor-starting-point.sh"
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
        use ah_vm::{VmCreateOptions, VmOrchestrator as _};
        let old_ts = chrono::Utc::now() - chrono::Duration::days(10);
        let new_ts = chrono::Utc::now();
        let mock = MockVmOrchestrator::new()
            .with_image_at("ah-old", old_ts)
            .with_image_at("ah-new", new_ts);
        // Each "image" needs a VM row whose name matches so
        // `run_vm_gc` enumerates it.
        for name in ["ah-old", "ah-new"] {
            let _ = mock
                .create_vm(&VmCreateOptions {
                    name: Some(name),
                    image: name,
                    cpus: None,
                    memory_mb: None,
                    disk_gb: None,
                    mounts: Vec::new(),
                    cloud_init: None,
                })
                .unwrap();
        }
        let orchs: Vec<&dyn ah_vm::VmOrchestrator> = vec![&mock];
        let args = VmGcArgs {
            keep: None,
            older_than: Some("7d".to_string()),
            dry_run: true,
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
}
