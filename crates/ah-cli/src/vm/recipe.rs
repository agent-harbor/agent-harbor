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

    /// Override the auto-selected backend (`tart`, `lima`, `qemu`, `kubevirt`).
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
    run_vm_build(orch, &build_args, start_dir)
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
pub fn run_vm_gc(orchestrators: &[&dyn VmOrchestrator], args: &VmGcArgs) -> Result<String> {
    let mut out = String::new();
    let mut to_delete: Vec<(String, String, &dyn VmOrchestrator)> = Vec::new();

    for orch in orchestrators {
        let vms: Vec<VmInfo> = match orch.list_vms() {
            Ok(v) => v,
            Err(_) => continue,
        };
        // For SC4 we apply retention only by `--keep` count; the
        // `--older-than` filter requires per-image creation timestamps
        // which the orchestrator surface doesn't yet expose. Documented
        // limitation.
        let mut candidates: Vec<_> =
            vms.into_iter().filter(|v| v.name.starts_with("ah-")).collect();
        candidates.sort_by(|a, b| a.name.cmp(&b.name));
        if let Some(keep) = args.keep {
            if candidates.len() > keep {
                let drop_count = candidates.len() - keep;
                for vm in candidates.into_iter().take(drop_count) {
                    to_delete.push((vm.id.clone(), vm.name.clone(), *orch));
                }
            }
        }
    }

    if to_delete.is_empty() {
        out.push_str("Nothing to GC.\n");
        return Ok(out);
    }

    if args.dry_run {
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
    if let Some(d) = &args.older_than {
        out.push_str(&format!(
            "NOTE: --older-than {d} not yet enforced (creation timestamps unavailable).\n"
        ));
    }
    Ok(out)
}

/// Implementation of `ah vm promote`.
pub fn run_vm_promote(
    orchestrators: &[&dyn VmOrchestrator],
    args: &VmPromoteArgs,
) -> Result<String> {
    let _ = orchestrators;
    // Promotion = re-tagging. Our orchestrator surface doesn't yet
    // expose a generic "tag" primitive, so we surface a clear stub.
    Ok(format!(
        "ah vm promote not yet implemented for any backend; would repoint '{}' → '{}'\n",
        args.image, args.to
    ))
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
pub fn run_vm_shell<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmShellArgs,
) -> Result<String> {
    let _ = (orch, args);
    Ok(format!(
        "ah vm shell {} not yet implemented; use `tart run` / `limactl shell` directly\n",
        args.image
    ))
}

/// Implementation of `ah vm import`.
pub fn run_vm_import<O: VmOrchestrator + ?Sized>(
    orch: Arc<O>,
    args: &VmImportArgs,
) -> Result<String> {
    let _ = orch;
    Ok(format!(
        "ah vm import {} --as {} not yet implemented; for Tart use `tart import` directly\n",
        args.path.display(),
        args.as_name
    ))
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
        let out = run_vm_build(mock, &args, Some(root)).expect("build");
        assert!(out.contains("built image:"), "got: {out}");
        assert!(out.contains("stage first: exit 0"));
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
}
