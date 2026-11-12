// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded Git source carriers for dependency-first Layer-3 images.
//!
//! Host Git administration directories are not portable build inputs: they can
//! contain credentials, absolute worktree paths, alternates, and unreachable
//! cruft. This module instead constructs shallow repositories whose object
//! stores contain exactly one selected commit and the trees/blobs reachable
//! from that commit. Direct submodule gitlinks receive equivalent repositories.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use ah_source_snapshot::{
    IsolatedGitSnapshot, build_isolated_git_snapshot_with_max_submodule_depth,
};
use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::schema::Recipe;

const CHECKOUT_IDENTITY_VERSION: &[u8] = b"ah-layer3-checkout-seed/v2\n";
const CARRIER_SCHEMA: &str = "ah-layer3-checkout-carrier/v2";
const DEPENDENCY_CONTEXT_SCHEMA: &str = "ah-layer3-dependency-context/v1";
const DEPENDENCY_CONTEXT_PRODUCER: &str = "ah-vm-recipe";
pub(crate) const DEPENDENCY_CONTEXT_MANIFEST: &str = ".ah-layer3-dependency-context.json";
const CHECKOUT_MATERIALIZED_MARKER: &str = ".ah-layer3-checkout-materialized";
const CHECKOUT_MATERIALIZED_CARRIER_FILE: &str = "checkout-materialized.marker";
const CHECKOUT_MATERIALIZED_VERSION: &str = "ah-layer3-checkout-materialized/v1";
const CARRIER_TEMP_PREFIX: &str = ".ah-layer3-checkout-seed-";
const DEPENDENCY_TEMP_PREFIX: &str = ".ah-layer3-dependencies-";

/// One tracked dependency input copied before the Layer-3 warmup boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackedDependencyInput {
    pub(crate) relative_path: PathBuf,
    pub(crate) git_mode: String,
    pub(crate) digest: String,
}

/// Planned bounded checkout seed and its semantic source identity.
#[derive(Debug)]
pub(crate) struct Layer3CheckoutSeedPlan {
    snapshot: IsolatedGitSnapshot,
    repositories: Vec<SeedRepository>,
    source_identity: String,
}

/// Immutable source snapshot used to keep a dependency-first build coherent.
///
/// The hardened source snapshot is the canonical carrier. Dependency files,
/// scripts, cache inputs, and checkout materialization are all derived from
/// that one private checkout and never reread the host worktree.
#[derive(Debug)]
pub(crate) struct Layer3SourcePlan {
    dependency_inputs: Vec<TrackedDependencyInput>,
    stage_dependency_inputs: BTreeMap<String, Vec<TrackedDependencyInput>>,
    dependency_snapshot: tempfile::TempDir,
    checkout_carrier: tempfile::TempDir,
    checkout_seed: Layer3CheckoutSeedPlan,
}

impl Layer3SourcePlan {
    /// Exact `glob::glob` expansion captured from the private frozen checkout.
    /// Do not recreate this by matching aggregate paths: `glob::Pattern` has
    /// different traversal semantics, notably around `**` and separators.
    pub(crate) fn dependency_inputs_for_stage(
        &self,
        stage_name: &str,
    ) -> Result<&[TrackedDependencyInput]> {
        self.stage_dependency_inputs
            .get(stage_name)
            .map(Vec::as_slice)
            .with_context(|| format!("frozen dependency plan has no stage '{stage_name}'"))
    }

    pub(crate) fn script_bytes(&self, script: &str) -> Result<Vec<u8>> {
        let relative = normalize_relative_path(Path::new(script))?;
        if !self.dependency_inputs.iter().any(|input| input.relative_path == relative) {
            bail!("frozen dependency plan does not contain script '{script}'");
        }
        Ok(fs::read(self.dependency_snapshot.path().join(&relative))?)
    }

    pub(crate) fn frozen_script_bytes(&self, script: &str) -> Result<Vec<u8>> {
        let path = self.frozen_checkout_file_path(Path::new(script))?;
        Ok(fs::read(path)?)
    }

    pub(crate) fn copy_frozen_dependency_file(
        &self,
        relative: &Path,
        destination: &Path,
    ) -> Result<()> {
        let relative = normalize_relative_path(relative)?;
        if !self.dependency_inputs.iter().any(|input| input.relative_path == relative) {
            bail!(
                "frozen dependency plan does not contain {}",
                relative.display()
            );
        }
        copy_dependency_entry(&self.dependency_snapshot.path().join(relative), destination)
    }

    pub(crate) fn frozen_dependency_file_path(&self, relative: &Path) -> Result<PathBuf> {
        let relative = normalize_relative_path(relative)?;
        if !self.dependency_inputs.iter().any(|input| input.relative_path == relative) {
            bail!(
                "frozen dependency plan does not contain {}",
                relative.display()
            );
        }
        Ok(self.dependency_snapshot.path().join(relative))
    }

    pub(crate) fn frozen_checkout_file_path(&self, relative: &Path) -> Result<PathBuf> {
        let relative = normalize_relative_path(relative)?;
        let tracked = tracked_path_modes(self.checkout_seed.snapshot.workspace_path())?;
        // `tracked` is keyed by Git paths, which always use `/`.
        let relative_text = path_text(&relative)
            .with_context(|| format!("tracked source path {} is not usable", relative.display()))?;
        let mode = tracked.get(&relative_text).with_context(|| {
            format!(
                "frozen source snapshot does not track {}",
                relative.display()
            )
        })?;
        if !matches!(mode.as_str(), "100644" | "100755") {
            bail!(
                "frozen stage script '{}' is not a regular tracked file",
                relative.display()
            );
        }
        let path = self.checkout_seed.snapshot.workspace_path().join(&relative);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect frozen tracked source {}", relative.display()))?;
        if !metadata.file_type().is_file() {
            bail!(
                "frozen stage script '{}' is not a regular file",
                relative.display()
            );
        }
        Ok(path)
    }

    pub(crate) fn copy_frozen_checkout_file(
        &self,
        relative: &Path,
        destination: &Path,
    ) -> Result<()> {
        let source = self.frozen_checkout_file_path(relative)?;
        copy_dependency_entry(&source, destination)
    }

    pub(crate) fn checkout_seed(&self) -> &Layer3CheckoutSeedPlan {
        &self.checkout_seed
    }

    pub(crate) fn materialize_frozen_checkout_carrier(&self, destination: &Path) -> Result<()> {
        copy_directory_tree(self.checkout_carrier.path(), destination)
    }
}

impl Layer3CheckoutSeedPlan {
    pub(crate) fn source_identity(&self) -> &str {
        &self.source_identity
    }
}

#[derive(Debug)]
struct SeedRepository {
    checkout_path: String,
    source_root: PathBuf,
    commit: String,
    object_format: String,
    combined_patch: Vec<u8>,
    index_entries: Vec<u8>,
    tracked_entries: Vec<TrackedCarrierEntry>,
}

#[derive(Debug)]
struct TrackedCarrierEntry {
    relative_path: PathBuf,
    state: TrackedCarrierState,
}

#[derive(Debug)]
enum TrackedCarrierState {
    Missing,
    Regular { git_mode: String, digest: String },
    Symlink { digest: String },
}

/// Resolve and hash the source state retained in an opted-in Layer-3 image.
pub(crate) fn plan_layer3_checkout_seed(root: &Path) -> Result<Layer3CheckoutSeedPlan> {
    let snapshot = build_isolated_git_snapshot_with_max_submodule_depth(root, 1).with_context(
        || {
            format!(
                "capture hardened Layer-3 source snapshot from {} (carrier supports direct submodules only)",
                root.display()
            )
        },
    )?;
    let frozen_root = snapshot.workspace_path();
    let superproject_commit = git_text(frozen_root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let superproject_format = git_object_format(frozen_root)?;
    validate_oid(&superproject_commit, &superproject_format)?;
    ensure_supported_index_state(frozen_root)?;
    ensure_provider_path_is_available(
        frozen_root,
        &superproject_commit,
        DEPENDENCY_CONTEXT_MANIFEST,
    )?;
    ensure_provider_path_is_available(
        frozen_root,
        &superproject_commit,
        CHECKOUT_MATERIALIZED_MARKER,
    )?;
    ensure_no_staged_gitlink_changes(frozen_root, &superproject_commit)?;

    let direct_gitlinks = gitlinks_at_commit(frozen_root, &superproject_commit)?;
    let direct_paths = direct_gitlinks
        .iter()
        .map(|(path, _)| Ok((validate_checkout_path(path)?, path.as_str())))
        .collect::<Result<BTreeMap<_, _>>>()?;
    for repository in snapshot
        .repositories()
        .iter()
        .filter(|repository| !repository.relative_path.as_os_str().is_empty())
    {
        if !direct_paths.contains_key(&repository.relative_path) {
            bail!(
                "Layer-3 checkout seed supports direct submodules only; frozen snapshot contains indirect repository '{}'",
                repository.relative_path.display()
            );
        }
    }
    if snapshot.repositories().len() != direct_gitlinks.len() + 1 {
        bail!(
            "Layer-3 checkout seed direct-submodule manifest is incomplete: expected {} repositories, captured {}",
            direct_gitlinks.len() + 1,
            snapshot.repositories().len()
        );
    }

    let mut repositories = vec![capture_seed_repository(
        ".",
        frozen_root,
        superproject_commit,
        superproject_format,
        true,
    )?];

    for (path, required_commit) in direct_gitlinks {
        let relative = validate_checkout_path(&path)?;
        let source_root = frozen_root.join(&relative);
        ensure_git_commit(&source_root, &required_commit).with_context(|| {
            format!(
                "Layer-3 submodule '{}' does not contain required gitlink commit {required_commit}",
                path
            )
        })?;
        ensure_supported_index_state(&source_root)
            .with_context(|| format!("inspect Layer-3 submodule '{path}' index"))?;
        let submodule_commit = git_text(&source_root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        let nested_head = gitlinks_at_commit(&source_root, &submodule_commit)?;
        let nested_index = repository_index_path_modes(&source_root)?
            .into_iter()
            .filter_map(|(path, mode)| (mode == "160000").then_some(path))
            .collect::<Vec<_>>();
        if !nested_head.is_empty() || !nested_index.is_empty() {
            let mut paths = nested_head
                .into_iter()
                .map(|(path, _)| path)
                .chain(nested_index)
                .collect::<Vec<_>>();
            paths.sort();
            paths.dedup();
            bail!(
                "Layer-3 checkout seed supports direct submodules only; submodule '{}' contains nested gitlinks: {}",
                path,
                paths.join(", ")
            );
        }
        ensure_no_staged_gitlink_changes(&source_root, &submodule_commit).with_context(|| {
            format!("inspect staged gitlink changes in Layer-3 submodule '{path}'")
        })?;
        let object_format = git_object_format(&source_root)?;
        validate_oid(&submodule_commit, &object_format)?;
        repositories.push(capture_seed_repository(
            &path,
            &source_root,
            submodule_commit,
            object_format,
            false,
        )?);
    }

    let mut hasher = Sha256::new();
    hasher.update(CHECKOUT_IDENTITY_VERSION);
    for repository in &repositories {
        hash_field(&mut hasher, repository.checkout_path.as_bytes());
        hash_field(&mut hasher, repository.commit.as_bytes());
        hash_field(&mut hasher, repository.object_format.as_bytes());
        hash_field(&mut hasher, &repository.combined_patch);
        hash_field(&mut hasher, &repository.index_entries);
        for entry in &repository.tracked_entries {
            hash_field(
                &mut hasher,
                entry.relative_path.as_os_str().as_encoded_bytes(),
            );
            match &entry.state {
                TrackedCarrierState::Missing => hash_field(&mut hasher, b"missing"),
                TrackedCarrierState::Regular { git_mode, digest } => {
                    hash_field(&mut hasher, b"regular");
                    hash_field(&mut hasher, git_mode.as_bytes());
                    hash_field(&mut hasher, digest.as_bytes());
                }
                TrackedCarrierState::Symlink { digest } => {
                    hash_field(&mut hasher, b"symlink");
                    hash_field(&mut hasher, digest.as_bytes());
                }
            }
        }
    }

    Ok(Layer3CheckoutSeedPlan {
        snapshot,
        repositories,
        source_identity: hex::encode(hasher.finalize()),
    })
}

fn capture_seed_repository(
    checkout_path: &str,
    source_root: &Path,
    commit: String,
    object_format: String,
    ignore_submodules: bool,
) -> Result<SeedRepository> {
    Ok(SeedRepository {
        checkout_path: checkout_path.to_string(),
        source_root: source_root.to_path_buf(),
        commit: commit.clone(),
        object_format,
        combined_patch: tracked_patch_from_frozen_repository(
            source_root,
            &commit,
            ignore_submodules,
        )?,
        index_entries: git_bytes(source_root, &["ls-files", "--stage", "-z"])?,
        tracked_entries: capture_tracked_carrier_entries(source_root, &commit)?,
    })
}

/// Expand the dependency surface declared by Layer-3 stages through the
/// configured warmup boundary. Every copied path must be tracked by Git.
pub(crate) fn tracked_layer3_dependency_inputs(
    recipe: &Recipe,
    root: &Path,
) -> Result<Vec<TrackedDependencyInput>> {
    recipe
        .layer3_source
        .as_ref()
        .context("tracked dependency inputs require [layer3_source]")?;
    let warmup_index = recipe
        .layer3_source_warmup_index()
        .context("validated [layer3_source] warmup stage is missing")?;
    let mut inputs = BTreeMap::<PathBuf, TrackedDependencyInput>::new();

    for stage in &recipe.layer3_stages()[..=warmup_index] {
        for input in tracked_dependency_inputs_for_globs(&stage.cache_key_inputs, root)? {
            inputs.insert(input.relative_path.clone(), input);
        }
        for script in stage.idempotence_script_paths() {
            let input =
                tracked_dependency_input_for_exact_path(script, root).with_context(|| {
                    format!(
                        "stage '{}': capture exact tracked warmup script '{}'",
                        stage.name, script
                    )
                })?;
            inputs.insert(input.relative_path.clone(), input);
        }
    }

    if inputs.is_empty() {
        bail!("dependency-first Layer-3 source provisioning produced an empty dependency context");
    }
    Ok(inputs.into_values().collect())
}

/// Capture a coherent dependency context plus checkout/dirty-state plan.
pub(crate) fn capture_layer3_source_plan(recipe: &Recipe, root: &Path) -> Result<Layer3SourcePlan> {
    capture_layer3_source_plan_with_hook(recipe, root, || {})
}

fn capture_layer3_source_plan_with_hook(
    recipe: &Recipe,
    root: &Path,
    after_capture: impl FnOnce(),
) -> Result<Layer3SourcePlan> {
    // `ah-source-snapshot` performs the only host capture. Every Git-derived
    // representation below is computed inside its fresh, sanitized checkout.
    let checkout_seed = plan_layer3_checkout_seed(root)?;
    after_capture();
    let frozen_checkout = checkout_seed.snapshot.workspace_path();
    let dependency_inputs = tracked_layer3_dependency_inputs(recipe, frozen_checkout)?;
    let stage_dependency_inputs = recipe
        .execution_stages()
        .into_iter()
        .map(|stage| {
            tracked_dependency_inputs_for_globs(&stage.cache_key_inputs, frozen_checkout)
                .map(|inputs| (stage.name.clone(), inputs))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let dependency_snapshot = tempfile::Builder::new()
        .prefix("ah-layer3-source-plan-")
        .tempdir()
        .context("create frozen Layer-3 dependency snapshot")?;
    write_dependency_context_contents(
        frozen_checkout,
        dependency_snapshot.path(),
        &dependency_inputs,
    )?;
    let checkout_carrier = tempfile::Builder::new()
        .prefix("ah-layer3-frozen-carrier-")
        .tempdir()
        .context("create frozen Layer-3 checkout carrier")?;
    materialize_layer3_checkout_seed(&checkout_seed, checkout_carrier.path())?;
    Ok(Layer3SourcePlan {
        dependency_inputs,
        stage_dependency_inputs,
        dependency_snapshot,
        checkout_carrier,
        checkout_seed,
    })
}

fn copy_directory_tree(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination.parent().context("frozen carrier destination has no parent")?;
    fs::create_dir_all(parent)?;
    remove_path_no_follow(destination)?;
    let temporary = tempfile::Builder::new().prefix(CARRIER_TEMP_PREFIX).tempdir_in(parent)?;
    let mut directories = vec![source.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(source)?;
            if entry.file_type()?.is_dir() {
                fs::create_dir_all(temporary.path().join(relative))?;
                directories.push(path);
            } else {
                copy_dependency_entry(&path, &temporary.path().join(relative))?;
            }
        }
    }
    // Keep the TempDir armed until publication succeeds. If a concurrent
    // publisher wins the destination race, dropping it removes only this
    // invocation's unpublished tree instead of leaking a kept directory.
    fs::rename(temporary.path(), destination)?;
    Ok(())
}

/// Expand one stage's dependency globs using the exact tracked-file semantics
/// shared by cache identity and Docker context materialization.
fn tracked_dependency_input_for_exact_path(
    path: &str,
    root: &Path,
) -> Result<TrackedDependencyInput> {
    let relative = normalize_relative_path(Path::new(path))
        .with_context(|| format!("dependency input '{path}' is not a safe tracked path"))?;
    let tracked = tracked_path_modes(root)?;
    tracked_dependency_input_at_relative(root, &relative, &tracked).with_context(|| {
        format!(
            "exact dependency input '{}' is unavailable",
            relative.display()
        )
    })
}

fn tracked_dependency_input_at_relative(
    root: &Path,
    relative: &Path,
    tracked: &BTreeMap<String, String>,
) -> Result<TrackedDependencyInput> {
    let path = root.join(relative);
    let metadata = fs::symlink_metadata(&path)
        .with_context(|| format!("inspect dependency input {}", path.display()))?;
    if !metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
        bail!(
            "dependency input '{}' is not a regular file or symlink",
            relative.display()
        );
    }
    // `tracked` is keyed by Git paths, which always use `/`. Rendering the
    // platform spelling would miss every nested path on Windows.
    let relative_text = path_text(relative)
        .with_context(|| format!("dependency input path {} is not usable", relative.display()))?;
    let indexed_mode = tracked.get(&relative_text).with_context(|| {
        format!(
            "dependency input '{}' is not tracked by Git",
            relative.display()
        )
    })?;
    let git_mode = effective_dependency_git_mode(indexed_mode, &metadata).with_context(|| {
        format!(
            "dependency input '{}' has an unsupported tracked file type",
            relative.display()
        )
    })?;
    let digest = dependency_input_digest(root, relative, &metadata, &git_mode)?;
    Ok(TrackedDependencyInput {
        relative_path: relative.to_path_buf(),
        git_mode,
        digest,
    })
}

pub(crate) fn tracked_dependency_inputs_for_globs(
    patterns: &[String],
    root: &Path,
) -> Result<Vec<TrackedDependencyInput>> {
    let tracked = tracked_path_modes(root)?;
    let mut inputs = BTreeMap::<PathBuf, TrackedDependencyInput>::new();
    for pattern in patterns {
        let full_pattern = root.join(pattern).to_string_lossy().to_string();
        let mut matched = false;
        let entries = glob::glob(&full_pattern)
            .with_context(|| format!("invalid dependency input glob '{pattern}'"))?;
        for entry in entries {
            let path = entry.with_context(|| {
                format!(
                    "expand dependency input glob '{pattern}' beneath {}",
                    root.display()
                )
            })?;
            let metadata = fs::symlink_metadata(&path)
                .with_context(|| format!("inspect dependency input {}", path.display()))?;
            if !metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
                continue;
            }
            let relative = path.strip_prefix(root).with_context(|| {
                format!(
                    "dependency input {} escaped project root {}",
                    path.display(),
                    root.display()
                )
            })?;
            let relative = normalize_relative_path(relative).with_context(|| {
                format!(
                    "dependency input {} is not a safe relative path",
                    relative.display()
                )
            })?;
            let input = tracked_dependency_input_at_relative(root, &relative, &tracked)
                .with_context(|| {
                    format!(
                        "dependency input '{}' matched by '{}' is invalid",
                        relative.display(),
                        pattern
                    )
                })?;
            inputs.insert(relative, input);
            matched = true;
        }
        if !matched {
            bail!("dependency input glob '{pattern}' matched no tracked files");
        }
    }
    Ok(inputs.into_values().collect())
}

/// Materialize the tracked dependency-only source surface declared by a
/// dependency-first Layer-3 recipe.
///
/// This intentionally excludes checkout-carrier source, untracked files, and
/// host Git administration state. OCI, VM, cloud, and live context-validation
/// callers use the same atomic publication path.
pub fn materialize_layer3_dependency_context(
    recipe: &Recipe,
    root: &Path,
    destination: &Path,
) -> Result<()> {
    let plan = capture_layer3_source_plan(recipe, root)?;
    materialize_layer3_dependency_context_from_plan(&plan, destination)
}

/// Publish a context from an already frozen [`Layer3SourcePlan`].
pub(crate) fn materialize_layer3_dependency_context_from_plan(
    plan: &Layer3SourcePlan,
    destination: &Path,
) -> Result<()> {
    materialize_layer3_dependency_context_from_plan_with_hook(plan, destination, |_| {})
}

fn materialize_layer3_dependency_context_from_plan_with_hook(
    plan: &Layer3SourcePlan,
    destination: &Path,
    after_temporary_created: impl FnOnce(&Path),
) -> Result<()> {
    let parent = destination
        .parent()
        .context("Layer-3 dependency context destination has no parent")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("create dependency context parent {}", parent.display()))?;
    remove_path_no_follow(destination)?;

    let temporary = tempfile::Builder::new()
        .prefix(DEPENDENCY_TEMP_PREFIX)
        .tempdir_in(parent)
        .with_context(|| {
            format!(
                "create Layer-3 dependency context temporary in {}",
                parent.display()
            )
        })?;
    copy_dependency_context_snapshot(plan.dependency_snapshot.path(), temporary.path())?;
    after_temporary_created(temporary.path());

    fs::rename(temporary.path(), destination).with_context(|| {
        format!(
            "publish Layer-3 dependency context {} -> {}",
            temporary.path().display(),
            destination.display()
        )
    })?;
    Ok(())
}

fn write_dependency_context_contents(
    root: &Path,
    destination: &Path,
    inputs: &[TrackedDependencyInput],
) -> Result<()> {
    for input in inputs {
        if input.relative_path == Path::new(DEPENDENCY_CONTEXT_MANIFEST) {
            bail!(
                "tracked dependency input '{}' conflicts with the reserved provider manifest path",
                DEPENDENCY_CONTEXT_MANIFEST
            );
        }
        let source = root.join(&input.relative_path);
        let target = destination.join(&input.relative_path);
        copy_dependency_entry(&source, &target).with_context(|| {
            format!(
                "copy tracked Layer-3 dependency input {}",
                input.relative_path.display()
            )
        })?;
        let copied_metadata = fs::symlink_metadata(&target)?;
        let copied_digest = dependency_input_digest(
            destination,
            &input.relative_path,
            &copied_metadata,
            &input.git_mode,
        )?;
        if copied_digest != input.digest {
            bail!(
                "Layer-3 source race: dependency input '{}' changed while being captured",
                input.relative_path.display()
            );
        }
    }
    write_dependency_context_manifest(destination, inputs)
}

fn copy_dependency_context_snapshot(source: &Path, destination: &Path) -> Result<()> {
    let mut directories = vec![source.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let source_path = entry.path();
            if entry.file_type()?.is_dir() {
                directories.push(source_path);
                continue;
            }
            let relative = source_path.strip_prefix(source)?;
            copy_dependency_entry(&source_path, &destination.join(relative))?;
        }
    }
    Ok(())
}

/// Materialize a bounded carrier under `destination` using an atomic rename.
pub(crate) fn materialize_layer3_checkout_seed(
    plan: &Layer3CheckoutSeedPlan,
    destination: &Path,
) -> Result<()> {
    let parent = destination
        .parent()
        .context("Layer-3 checkout carrier destination has no parent")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("create checkout carrier parent {}", parent.display()))?;
    // `tempfile` owns cleanup. Scanning a shared parent for our prefix races
    // parallel builds/tests and can delete another live carrier.
    remove_path_no_follow(destination)?;

    let temp = tempfile::Builder::new()
        .prefix(CARRIER_TEMP_PREFIX)
        .tempdir_in(parent)
        .with_context(|| format!("create checkout carrier tempdir in {}", parent.display()))?;
    let temp_root = temp.path();
    fs::create_dir_all(temp_root.join("repos/submodules"))?;
    fs::create_dir_all(temp_root.join("patches/submodules"))?;
    fs::create_dir_all(temp_root.join("payloads/submodules"))?;
    let materialized_marker_payload = temp_root.join(CHECKOUT_MATERIALIZED_CARRIER_FILE);
    fs::write(
        &materialized_marker_payload,
        format!(
            "{CHECKOUT_MATERIALIZED_VERSION}\n{}\n",
            plan.source_identity
        ),
    )?;
    set_private(&materialized_marker_payload)?;

    let mut manifest = String::new();
    let mut metadata_repositories = Vec::new();
    let mut materializer = String::from_utf8(MATERIALIZE_CHECKOUT_SCRIPT_HEADER.to_vec())
        .expect("carrier materializer header is UTF-8");
    for repository in &plan.repositories {
        let slug = if repository.checkout_path == "." {
            "superproject".to_string()
        } else {
            format!("submodules/{}", path_slug(&repository.checkout_path))
        };
        let repo_rel = format!("repos/{slug}.git");
        let repo_dest = temp_root.join(&repo_rel);
        copy_directory_tree(&repository.source_root.join(".git"), &repo_dest).with_context(
            || {
                format!(
                    "copy sanitized frozen Git metadata for {}",
                    repository.checkout_path
                )
            },
        )?;

        let patch_rel = if repository.combined_patch.is_empty() {
            "-".to_string()
        } else {
            let patch_rel = format!("patches/{slug}.patch");
            let patch_path = temp_root.join(&patch_rel);
            if let Some(parent) = patch_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&patch_path, &repository.combined_patch)
                .with_context(|| format!("write tracked source patch {}", patch_path.display()))?;
            patch_rel
        };

        manifest.push_str(&format!(
            "repo\t{}\t{}\t{}\t{}\t{}\n",
            repository.checkout_path,
            repo_rel,
            repository.commit,
            repository.object_format,
            patch_rel
        ));

        append_checkout_directory_preparation(&mut materializer, &repository.checkout_path)?;
        materializer.push_str(&format!(
            "ah_select_repository \"$destination\" {}\n",
            shell_single_quote(&repository.checkout_path)
        ));

        let required_directories = required_carrier_directories(&repository.tracked_entries);
        let all_parent_directories = all_carrier_parent_directories(&repository.tracked_entries);
        for directory in sorted_paths_by_depth(&all_parent_directories, false) {
            let operation = if required_directories.contains(directory) {
                "ah_ensure_directory"
            } else {
                "ah_remove_unsafe_parent"
            };
            materializer.push_str(&format!(
                "{operation} \"$repo_target\" {}\n",
                shell_single_quote(&path_text(directory)?)
            ));
        }

        let mut removable_paths = repository
            .tracked_entries
            .iter()
            .map(|entry| entry.relative_path.clone())
            .filter(|path| !required_directories.contains(path))
            .collect::<BTreeSet<_>>();
        for relative in sorted_paths_by_depth(&removable_paths, true) {
            materializer.push_str(&format!(
                "ah_remove_path \"$repo_target\" {}\n",
                shell_single_quote(&path_text(relative)?)
            ));
        }
        removable_paths.clear();

        let mut entry_metadata = Vec::new();
        for (index, entry) in repository.tracked_entries.iter().enumerate() {
            let relative = path_text(&entry.relative_path)?;
            let state = match &entry.state {
                TrackedCarrierState::Missing => serde_json::json!({
                    "path": relative,
                    "state": "missing",
                }),
                TrackedCarrierState::Regular { git_mode, digest } => {
                    let payload_rel = format!("payloads/{slug}/{index}");
                    let payload = temp_root.join(&payload_rel);
                    copy_dependency_entry(
                        &repository.source_root.join(&entry.relative_path),
                        &payload,
                    )?;
                    let chmod = if git_mode == "100755" { "0755" } else { "0644" };
                    materializer.push_str(&format!(
                        "ah_copy_regular \"$carrier/{payload_rel}\" \"$repo_target\" {} {chmod}\n",
                        shell_single_quote(&relative)
                    ));
                    serde_json::json!({
                        "path": relative,
                        "state": "regular",
                        "git_mode": git_mode,
                        "digest": digest,
                        "payload": payload_rel,
                    })
                }
                TrackedCarrierState::Symlink { digest } => {
                    let payload_rel = format!("payloads/{slug}/{index}");
                    let payload = temp_root.join(&payload_rel);
                    copy_dependency_entry(
                        &repository.source_root.join(&entry.relative_path),
                        &payload,
                    )?;
                    materializer.push_str(&format!(
                        "ah_copy_symlink \"$carrier/{payload_rel}\" \"$repo_target\" {}\n",
                        shell_single_quote(&relative)
                    ));
                    serde_json::json!({
                        "path": relative,
                        "state": "symlink",
                        "git_mode": "120000",
                        "digest": digest,
                        "payload": payload_rel,
                    })
                }
            };
            entry_metadata.push(state);
        }
        materializer.push_str(&format!(
            "ah_replace_git \"$carrier/{repo_rel}\" \"$repo_target\"\n"
        ));
        metadata_repositories.push(serde_json::json!({
            "checkout_path": repository.checkout_path,
            "commit": repository.commit,
            "object_format": repository.object_format,
            "combined_patch": patch_rel,
            "tracked_entries": entry_metadata,
        }));
    }
    materializer.push_str(&format!(
        "rm -f \"$destination/{DEPENDENCY_CONTEXT_MANIFEST}\"\n\
         ah_publish_materialization_marker \
           \"$carrier/{CHECKOUT_MATERIALIZED_CARRIER_FILE}\" \
           \"$destination/{CHECKOUT_MATERIALIZED_MARKER}\"\n",
    ));

    fs::write(temp_root.join("manifest.tsv"), manifest.as_bytes())?;
    fs::write(
        temp_root.join("source-identity.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": CARRIER_SCHEMA,
            "source_identity": plan.source_identity,
            "repositories": metadata_repositories,
        }))?,
    )?;
    fs::write(temp_root.join("materialize.sh"), materializer.as_bytes())?;
    set_executable(&temp_root.join("materialize.sh"))?;

    fs::rename(temp.path(), destination).with_context(|| {
        format!(
            "publish Layer-3 checkout carrier {} -> {}",
            temp.path().display(),
            destination.display()
        )
    })?;
    Ok(())
}

fn append_checkout_directory_preparation(
    materializer: &mut String,
    checkout_path: &str,
) -> Result<()> {
    if checkout_path == "." {
        return Ok(());
    }
    let relative = validate_checkout_path(checkout_path)?;
    for prefix in path_prefixes(&relative) {
        materializer.push_str(&format!(
            "ah_ensure_directory \"$destination\" {}\n",
            shell_single_quote(&path_text(&prefix)?)
        ));
    }
    Ok(())
}

fn required_carrier_directories(entries: &[TrackedCarrierEntry]) -> BTreeSet<PathBuf> {
    entries
        .iter()
        .filter(|entry| !matches!(entry.state, TrackedCarrierState::Missing))
        .flat_map(|entry| path_parent_prefixes(&entry.relative_path))
        .collect()
}

fn all_carrier_parent_directories(entries: &[TrackedCarrierEntry]) -> BTreeSet<PathBuf> {
    entries
        .iter()
        .flat_map(|entry| path_parent_prefixes(&entry.relative_path))
        .collect()
}

fn path_parent_prefixes(path: &Path) -> Vec<PathBuf> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(path_prefixes)
        .unwrap_or_default()
}

fn path_prefixes(path: &Path) -> Vec<PathBuf> {
    let mut current = PathBuf::new();
    let mut prefixes = Vec::new();
    for component in path.components() {
        if let Component::Normal(component) = component {
            current.push(component);
            prefixes.push(current.clone());
        }
    }
    prefixes
}

fn sorted_paths_by_depth(paths: &BTreeSet<PathBuf>, reverse: bool) -> Vec<&Path> {
    let mut paths = paths.iter().map(PathBuf::as_path).collect::<Vec<_>>();
    paths.sort_by(|left, right| {
        let order = left.components().count().cmp(&right.components().count());
        let order = if order == std::cmp::Ordering::Equal {
            left.as_os_str().as_encoded_bytes().cmp(right.as_os_str().as_encoded_bytes())
        } else {
            order
        };
        if reverse { order.reverse() } else { order }
    });
    paths
}

/// Render a repository-relative path the way Git always spells it: components
/// joined with `/`.
///
/// `Path`/`PathBuf` use the *platform* separator, so a path parsed out of Git
/// output and rebuilt by [`normalize_relative_path`] comes back with
/// backslashes on Windows. Every consumer of this text is either Git itself
/// (the `git ls-files` mode maps are keyed by Git paths) or the Linux guest
/// (the materializer script and the carrier/dependency manifests), and both
/// require `/`. Rendering the platform spelling would look up the wrong key on
/// the host and emit an unusable path in the guest.
fn path_text(path: &Path) -> Result<String> {
    let mut text = String::new();
    for component in path.components() {
        let Component::Normal(value) = component else {
            bail!(
                "repository-relative path {} has an unsupported component",
                path.display()
            );
        };
        let value = value
            .to_str()
            .with_context(|| format!("Layer-3 carrier path {} is not UTF-8", path.display()))?;
        if !text.is_empty() {
            text.push('/');
        }
        text.push_str(value);
    }
    if text.is_empty() {
        bail!("expected a non-empty repository-relative path");
    }
    Ok(text)
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn tracked_patch_from_frozen_repository(
    repo: &Path,
    commit: &str,
    ignore_submodules: bool,
) -> Result<Vec<u8>> {
    // This worktree-converting operation is permitted only inside the fresh
    // ah-source-snapshot repository. Calling it on a host checkout would
    // execute repository-local clean/process filters.
    let mut command = git_command();
    command.arg("-C").arg(repo).args([
        "diff",
        "--binary",
        "--full-index",
        "--no-ext-diff",
        "--no-textconv",
    ]);
    if ignore_submodules {
        command.arg("--ignore-submodules=all");
    }
    let output =
        command.arg(commit).arg("--").reliable_output().with_context(|| {
            format!("compute tracked Layer-3 source patch in {}", repo.display())
        })?;
    if !output.status.success() {
        bail!(
            "git diff failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

fn capture_tracked_carrier_entries(repo: &Path, commit: &str) -> Result<Vec<TrackedCarrierEntry>> {
    let head = tree_path_modes(repo, commit)?;
    let index = repository_index_path_modes(repo)?;
    let paths = head.keys().chain(index.keys()).cloned().collect::<BTreeSet<_>>();
    let mut entries = Vec::with_capacity(paths.len());
    for relative_text in paths.iter().map(String::as_str) {
        let indexed_mode = index.get(relative_text);
        let head_mode = head.get(relative_text);
        if indexed_mode.is_some_and(|mode| mode == "160000")
            || head_mode.is_some_and(|mode| mode == "160000")
        {
            continue;
        }
        let relative = normalize_relative_path(Path::new(relative_text))
            .with_context(|| format!("tracked carrier path {relative_text:?} is unsafe"))?;
        let path = repo.join(&relative);
        // A `120000` index entry is a symbolic link no matter how the host
        // filesystem happens to store it. Git-for-Windows checks such an entry
        // out as a *plain file whose bytes are the link target* whenever
        // `core.symlinks=false`, which is its default, so classifying by
        // `symlink_metadata` alone would ship the entry to the Linux guest as a
        // `100644` regular file — a typechange in the guest, and a
        // `source_identity` that silently partitions the Layer-3 cache between
        // a Windows and a Linux host for the very same repository.
        //
        // This override is deliberately `not(unix)`-only. On unix the
        // filesystem type is authoritative and a plain file at a `120000` path
        // is a genuine typechange that must keep travelling as a regular file.
        #[cfg(not(unix))]
        let index_says_symlink = indexed_mode.is_some_and(|mode| mode == "120000");
        #[cfg(unix)]
        let index_says_symlink = false;
        // A path removed from the index is no longer tracked source even when
        // raw worktree bytes remain at that name (for example after
        // `git rm --cached`). Treat it as a deletion without inspecting those
        // now-untracked bytes. This also permits an indexed child to replace a
        // committed file with a directory in the frozen checkout.
        let state = if indexed_mode.is_none() {
            TrackedCarrierState::Missing
        } else {
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    TrackedCarrierState::Missing
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("inspect frozen tracked path {}", relative.display())
                    });
                }
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || (index_says_symlink && metadata.file_type().is_file()) =>
                {
                    TrackedCarrierState::Symlink {
                        digest: carrier_symlink_digest(repo, &relative, &metadata)?,
                    }
                }
                Ok(metadata) if metadata.file_type().is_file() => {
                    let mode = effective_dependency_git_mode(
                        indexed_mode.or(head_mode).map(String::as_str).unwrap_or("100644"),
                        &metadata,
                    )?;
                    TrackedCarrierState::Regular {
                        git_mode: mode,
                        digest: raw_carrier_entry_digest(repo, &relative, &metadata)?,
                    }
                }
                Ok(_) => {
                    bail!(
                        "frozen tracked path '{}' is neither a regular file, symlink, nor deletion",
                        relative.display()
                    );
                }
            }
        };
        entries.push(TrackedCarrierEntry {
            relative_path: relative,
            state,
        });
    }
    Ok(entries)
}

fn tree_path_modes(repo: &Path, commit: &str) -> Result<BTreeMap<String, String>> {
    let output = git_bytes(repo, &["ls-tree", "-r", "-z", commit])?;
    let mut paths = BTreeMap::new();
    for entry in output.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let tab = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .context("malformed git ls-tree entry")?;
        let metadata = std::str::from_utf8(&entry[..tab])?;
        let mode = metadata.split_whitespace().next().context("git ls-tree entry has no mode")?;
        let path = std::str::from_utf8(&entry[tab + 1..])?;
        paths.insert(path.to_string(), mode.to_string());
    }
    Ok(paths)
}

fn repository_index_path_modes(repo: &Path) -> Result<BTreeMap<String, String>> {
    let output = git_bytes(repo, &["ls-files", "--stage", "-z"])?;
    let mut paths = BTreeMap::new();
    for entry in output.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let tab = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .context("malformed git ls-files --stage entry")?;
        let metadata = std::str::from_utf8(&entry[..tab])?;
        let mut fields = metadata.split_whitespace();
        let mode = fields.next().context("git ls-files entry has no mode")?;
        let _oid = fields.next().context("git ls-files entry has no object ID")?;
        let stage = fields.next().context("git ls-files entry has no stage")?;
        if stage != "0" {
            bail!("unmerged Git index entries are not representable in a Layer-3 carrier");
        }
        let path = std::str::from_utf8(&entry[tab + 1..])?;
        paths.insert(path.to_string(), mode.to_string());
    }
    Ok(paths)
}

fn raw_carrier_entry_digest(
    root: &Path,
    relative: &Path,
    metadata: &fs::Metadata,
) -> Result<String> {
    if metadata.file_type().is_symlink() {
        return carrier_symlink_digest(root, relative, metadata);
    }
    let mut hasher = Sha256::new();
    hasher.update(b"file\0");
    hasher.update(fs::read(root.join(relative))?);
    Ok(hex::encode(hasher.finalize()))
}

/// Digest a tracked symbolic link from its *target bytes*, whichever way the
/// host stores the link.
///
/// Hashing the target rather than the on-disk representation is what keeps
/// `Layer3CheckoutSeedPlan::source_identity` — a Layer-3 image cache key —
/// identical between a Linux host, where the frozen entry is a real symbolic
/// link, and a Windows host with `core.symlinks=false`, where Git materializes
/// the identical bytes as a plain file. Both read back the same `120000` blob,
/// so both must hash the same.
fn carrier_symlink_digest(root: &Path, relative: &Path, metadata: &fs::Metadata) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"symlink\0");
    hasher.update(carrier_symlink_target_bytes(root, relative, metadata)?);
    Ok(hex::encode(hasher.finalize()))
}

/// The exact bytes Git stores in a tracked entry's `120000` blob.
fn carrier_symlink_target_bytes(
    root: &Path,
    relative: &Path,
    metadata: &fs::Metadata,
) -> Result<Vec<u8>> {
    let path = root.join(relative);
    if metadata.file_type().is_symlink() {
        return Ok(fs::read_link(&path)?.into_os_string().into_encoded_bytes());
    }
    // The `core.symlinks=false` representation: the file's bytes *are* the
    // target text, with no trailing newline, exactly as Git wrote them.
    Ok(fs::read(&path)?)
}

fn ensure_no_staged_gitlink_changes(repo: &Path, commit: &str) -> Result<()> {
    let output = git_bytes(
        repo,
        &["diff", "--cached", "--raw", "--no-abbrev", commit, "--"],
    )?;
    for line in output.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
        let metadata = line.split(|byte| *byte == b'\t').next().unwrap_or(line);
        let metadata = std::str::from_utf8(metadata)?;
        let mut fields = metadata.split_whitespace();
        let old_mode = fields.next().unwrap_or_default().trim_start_matches(':');
        let new_mode = fields.next().unwrap_or_default();
        if old_mode == "160000" || new_mode == "160000" {
            bail!(
                "staged submodule gitlink changes are not representable in a Layer-3 checkout seed; commit the gitlink update or reset the index first"
            );
        }
    }
    Ok(())
}

fn ensure_supported_index_state(repo: &Path) -> Result<()> {
    let unmerged = git_bytes(repo, &["ls-files", "--unmerged", "-z"])?;
    if !unmerged.is_empty() {
        bail!("unmerged Git index entries are not representable in a Layer-3 checkout seed");
    }

    let git_dir = git_text(repo, &["rev-parse", "--absolute-git-dir"])?;
    let grafts = Path::new(&git_dir).join("info/grafts");
    if fs::metadata(&grafts).is_ok_and(|metadata| metadata.len() > 0) {
        bail!(
            "Git grafts at {} are not supported for Layer-3 checkout seeds",
            grafts.display()
        );
    }
    Ok(())
}

fn ensure_provider_path_is_available(repo: &Path, commit: &str, reserved_path: &str) -> Result<()> {
    let committed = git_bytes(
        repo,
        &["ls-tree", "-z", "--name-only", commit, "--", reserved_path],
    )?;
    let indexed = tracked_path_modes(repo)?;
    let indexed_collision = indexed.keys().any(|path| {
        path == reserved_path
            || path.strip_prefix(reserved_path).is_some_and(|suffix| suffix.starts_with('/'))
    });
    if !committed.is_empty() || indexed_collision {
        bail!(
            "tracked source path '{}' conflicts with a reserved provider metadata path",
            reserved_path
        );
    }
    Ok(())
}

fn gitlinks_at_commit(repo: &Path, commit: &str) -> Result<Vec<(String, String)>> {
    let output = git_bytes(repo, &["ls-tree", "-r", "-z", commit])?;
    let mut gitlinks = Vec::new();
    for entry in output.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let tab = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .context("malformed git ls-tree entry without path separator")?;
        let metadata = std::str::from_utf8(&entry[..tab])?;
        let mut fields = metadata.split_whitespace();
        let (Some(mode), Some(kind), Some(object_id), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            bail!("malformed git ls-tree metadata {metadata:?}");
        };
        if mode == "160000" && kind == "commit" {
            let path = std::str::from_utf8(&entry[tab + 1..])?;
            validate_checkout_path(path)?;
            gitlinks.push((path.to_string(), object_id.to_string()));
        }
    }
    Ok(gitlinks)
}

fn tracked_path_modes(root: &Path) -> Result<BTreeMap<String, String>> {
    let output = git_bytes(root, &["ls-files", "--stage", "--recurse-submodules", "-z"])?;
    let mut paths = BTreeMap::new();
    for entry in output.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let tab = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .context("malformed git ls-files --stage entry")?;
        let metadata = std::str::from_utf8(&entry[..tab])?;
        let mode = metadata.split_whitespace().next().context("git ls-files entry has no mode")?;
        let path = std::str::from_utf8(&entry[tab + 1..])?;
        paths.insert(path.to_string(), mode.to_string());
    }
    Ok(paths)
}

/// Digest one tracked dependency input, and reject an escaping symbolic link
/// while doing it.
///
/// `git_mode` — not the raw filesystem type — decides whether this is a link,
/// because on a host that stores `120000` entries as plain files the
/// filesystem type would silently skip [`validate_symlink_target`] and let an
/// escaping link through. The digest is taken over the link *target bytes* so
/// it is identical on every host, matching [`carrier_symlink_digest`].
fn dependency_input_digest(
    root: &Path,
    relative: &Path,
    metadata: &fs::Metadata,
    git_mode: &str,
) -> Result<String> {
    let mut hasher = Sha256::new();
    if git_mode == "120000" || metadata.file_type().is_symlink() {
        let target_bytes = carrier_symlink_target_bytes(root, relative, metadata)?;
        validate_symlink_target(relative, &symlink_target_path(&target_bytes)?)?;
        hasher.update(b"symlink\0");
        hasher.update(&target_bytes);
    } else {
        hasher.update(b"file\0");
        hasher.update(fs::read(root.join(relative))?);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Decode the bytes of a Git `120000` blob into a path for validation.
fn symlink_target_path(bytes: &[u8]) -> Result<PathBuf> {
    if bytes.contains(&0) {
        bail!("tracked symlink target contains a NUL byte");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(std::str::from_utf8(bytes).context(
            "non-UTF-8 symlink targets require a Unix host",
        )?))
    }
}

fn effective_dependency_git_mode(indexed_mode: &str, metadata: &fs::Metadata) -> Result<String> {
    if metadata.file_type().is_symlink() {
        return Ok("120000".to_string());
    }
    if !metadata.file_type().is_file() {
        bail!("expected a regular file or symbolic link");
    }
    if !matches!(indexed_mode, "100644" | "100755" | "120000") {
        bail!("unsupported index mode {indexed_mode}");
    }
    // On a host that cannot represent symbolic links the index mode is the
    // only surviving statement that this entry *is* one: Git-for-Windows
    // checks a `120000` entry out as a plain file holding the target text when
    // `core.symlinks=false`. On unix the filesystem type already answered
    // above, so a plain file at a `120000` path stays a genuine typechange.
    #[cfg(not(unix))]
    if indexed_mode == "120000" {
        return Ok("120000".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let executable = metadata.permissions().mode() & 0o111 != 0;
        Ok(if executable { "100755" } else { "100644" }.to_string())
    }
    #[cfg(not(unix))]
    Ok(if indexed_mode == "100755" {
        "100755"
    } else {
        "100644"
    }
    .to_string())
}

fn write_dependency_context_manifest(root: &Path, inputs: &[TrackedDependencyInput]) -> Result<()> {
    let entries = inputs
        .iter()
        .map(|input| {
            // The manifest is consumed by the Linux guest, so it must carry
            // Git's `/`-separated spelling rather than the host's.
            let path = path_text(&input.relative_path)
                .context("dependency manifest path is not usable")?;
            let kind = match input.git_mode.as_str() {
                "100644" | "100755" => "file",
                "120000" => "symlink",
                mode => bail!(
                    "tracked dependency input '{}' has unsupported Git mode {mode}",
                    input.relative_path.display()
                ),
            };
            Ok(serde_json::json!({
                "path": path,
                "git_mode": input.git_mode,
                "kind": kind,
                "digest": input.digest,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let manifest = serde_json::to_vec_pretty(&serde_json::json!({
        "schema": DEPENDENCY_CONTEXT_SCHEMA,
        "producer": DEPENDENCY_CONTEXT_PRODUCER,
        "entries": entries,
    }))?;
    fs::write(root.join(DEPENDENCY_CONTEXT_MANIFEST), manifest)
        .context("write provider-created Layer-3 dependency context manifest")?;
    Ok(())
}

fn validate_symlink_target(relative: &Path, target: &Path) -> Result<()> {
    if target.is_absolute() {
        bail!(
            "tracked dependency symlink '{}' has absolute target '{}'",
            relative.display(),
            target.display()
        );
    }
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    normalize_relative_path(&parent.join(target)).with_context(|| {
        format!(
            "tracked dependency symlink '{}' escapes the project root through '{}'",
            relative.display(),
            target.display()
        )
    })?;
    Ok(())
}

fn validate_checkout_path(path: &str) -> Result<PathBuf> {
    if path.is_empty()
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".." | ".git"))
    {
        bail!("unsafe Git checkout path {path:?}");
    }
    normalize_relative_path(Path::new(path)).context("unsafe Git checkout path")
}

fn normalize_relative_path(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        bail!("expected a non-empty relative path");
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => {
                if value.to_string_lossy().eq_ignore_ascii_case(".git") {
                    bail!(".git path components are not allowed");
                }
                normalized.push(value);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    bail!("path escapes its root");
                }
            }
            Component::RootDir | Component::Prefix(_) => bail!("path is not relative"),
        }
    }
    if normalized.as_os_str().is_empty() {
        bail!("path normalizes to an empty value");
    }
    Ok(normalized)
}

fn git_object_format(repo: &Path) -> Result<String> {
    git_text(repo, &["rev-parse", "--show-object-format"]).or_else(|_| {
        let oid = git_text(repo, &["rev-parse", "HEAD"])?;
        match oid.len() {
            40 => Ok("sha1".to_string()),
            64 => Ok("sha256".to_string()),
            _ => bail!("cannot infer Git object format from object ID {oid:?}"),
        }
    })
}

fn validate_oid(oid: &str, object_format: &str) -> Result<()> {
    let expected = match object_format {
        "sha1" => 40,
        "sha256" => 64,
        other => bail!("unsupported Git object format {other:?}"),
    };
    if oid.len() != expected || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid {object_format} Git object ID {oid:?}");
    }
    Ok(())
}

fn ensure_git_commit(repo: &Path, commit: &str) -> Result<()> {
    let output = git_command()
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .reliable_output()?;
    if !output.status.success() {
        bail!("missing Git commit {commit} in {}", repo.display());
    }
    Ok(())
}

fn git_text(repo: &Path, args: &[&str]) -> Result<String> {
    let bytes = git_bytes(repo, args)?;
    let text = String::from_utf8(bytes).context("Git output is not UTF-8")?;
    let text = text.trim().to_string();
    if text.is_empty() {
        bail!("git {args:?} returned empty output in {}", repo.display());
    }
    Ok(text)
}

fn git_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_command()
        .arg("-C")
        .arg(repo)
        .args(args)
        .reliable_output()
        .with_context(|| format!("spawn git {args:?} in {}", repo.display()))?;
    if !output.status.success() {
        return Err(anyhow!(
            "git {args:?} failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("GIT_CONFIG_COUNT", "3")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null")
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
        .env_remove("GIT_COMMON_DIR");
    command
}

fn hash_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn path_slug(path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ah-layer3-submodule-path/v1\n");
    hash_field(&mut hasher, path.as_bytes());
    hex::encode(hasher.finalize())
}

fn copy_dependency_entry(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    if metadata.file_type().is_symlink() {
        // Only the unix arm recreates the link, so only it needs the target;
        // the fallback copies through the symlink by path. Reading the link is
        // gated with its use rather than left unconditional, so this does not
        // trip `-D warnings` on Windows.
        #[cfg(unix)]
        {
            let target = fs::read_link(source)?;
            std::os::unix::fs::symlink(target, destination)?;
        }
        #[cfg(not(unix))]
        fs::copy(source, destination).map(|_| ())?;
        return Ok(());
    }
    if !metadata.file_type().is_file() {
        bail!(
            "tracked dependency input {} is neither a regular file nor a symlink",
            source.display()
        );
    }
    fs::copy(source, destination)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = fs::metadata(destination)?.permissions();
        permissions.set_mode(metadata.permissions().mode());
        fs::set_permissions(destination, permissions)?;
    }
    Ok(())
}

fn remove_path_no_follow(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Set the unix executable bit. A no-op elsewhere: Windows has no mode bits, and
/// the guest scripts this is applied to are executed by the Linux guest, which
/// reads the mode from the snapshot's own index rather than from the host
/// filesystem.
fn set_executable(#[cfg_attr(not(unix), allow(unused_variables))] path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// Make provider metadata private before it enters a carrier. The guest
/// materializer independently recreates this mode instead of trusting archive
/// or cross-platform permission preservation.
fn set_private(#[cfg_attr(not(unix), allow(unused_variables))] path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// The carrier is mounted read-only from a scratch build stage. The script
/// replaces only tracked paths in the guest-local checkout. Unrelated caches
/// remain in place, while raw files, symlinks, modes, deletions, and the
/// sanitized staged index are restored exactly from the frozen snapshot.
const MATERIALIZE_CHECKOUT_SCRIPT_HEADER: &[u8] = br#"#!/bin/sh
set -eu

carrier=${1:?carrier path is required}
destination=${2:?checkout destination is required}

case "$destination" in
  /*) ;;
  *) echo "invalid non-absolute checkout destination: $destination" >&2; exit 64 ;;
esac
test -r "$carrier/manifest.tsv"
test -r "$carrier/source-identity.json"
mkdir -p "$destination"
if test -d "$destination/.ah-layer3-checkout-materialized" && test ! -L "$destination/.ah-layer3-checkout-materialized"; then
  echo "unsafe directory at reserved checkout marker path: $destination/.ah-layer3-checkout-materialized" >&2
  exit 66
fi

ah_ensure_directory() {
  root=$1
  relative=$2
  path="$root/$relative"
  if test -L "$path" || { test -e "$path" && test ! -d "$path"; }; then
    rm -rf "$path"
  fi
  mkdir -p "$path"
  test -d "$path" && test ! -L "$path"
}

ah_remove_unsafe_parent() {
  path="$1/$2"
  if test -L "$path" || { test -e "$path" && test ! -d "$path"; }; then
    rm -rf "$path"
  fi
}

ah_remove_path() {
  rm -rf "$1/$2"
}

ah_select_repository() {
  root=$1
  checkout_path=$2
  case "$checkout_path" in
    .) repo_target=$root ;;
    /*|../*|*/../*|*/..|*/./*|*/.|.git|*/.git/*)
      echo "unsafe checkout path in carrier: $checkout_path" >&2
      exit 65
      ;;
    *) repo_target="$root/$checkout_path" ;;
  esac
  test -d "$repo_target" && test ! -L "$repo_target"
}

ah_copy_regular() {
  source=$1
  root=$2
  relative=$3
  mode=$4
  test -f "$source" && test ! -L "$source"
  cp "$source" "$root/$relative"
  chmod "$mode" "$root/$relative"
}

ah_copy_symlink() {
  source=$1
  root=$2
  relative=$3
  if test -L "$source"; then
    cp -P "$source" "$root/$relative"
  else
    # A carrier frozen on a host that cannot create symbolic links (Windows
    # without SeCreateSymbolicLinkPrivilege, where Git sets core.symlinks=false)
    # stores the target as the payload's plain bytes -- exactly the bytes Git
    # itself writes into the worktree for a 120000 entry there. Reconstruct the
    # link from them so the guest checkout is identical either way.
    test -f "$source"
    target=$(cat "$source")
    test -n "$target"
    rm -f "$root/$relative"
    ln -s -- "$target" "$root/$relative"
  fi
  test -L "$root/$relative"
}

ah_replace_git() {
  source=$1
  root=$2
  test -d "$source"
  rm -rf "$root/.git"
  cp -R "$source" "$root/.git"
  test -d "$root/.git"
}

ah_publish_materialization_marker() {
  marker_source=$1
  marker_destination=$2
  marker_parent=${marker_destination%/*}
  test -f "$marker_source" && test ! -L "$marker_source"
  test -d "$marker_parent" && test ! -L "$marker_parent"

  # The provider owns this reserved path. Populate a private temporary and
  # atomically replace a stale regular file or symlink without following it. A
  # directory fails closed: recursively removing it could cross a hostile
  # nested mount. GNU mv's -T is load-bearing: a racing directory or
  # symlink-to-directory must never turn the marker into a child file or
  # redirect publication outside the checkout.
  marker_temporary=$(mktemp "$marker_parent/.ah-layer3-checkout-materialized.XXXXXX")
  trap 'test -z "${marker_temporary:-}" || rm -f -- "$marker_temporary"' EXIT
  trap 'test -z "${marker_temporary:-}" || rm -f -- "$marker_temporary"; exit 1' HUP INT TERM
  cp -- "$marker_source" "$marker_temporary"
  chmod 0600 "$marker_temporary"
  test -f "$marker_temporary" && test ! -L "$marker_temporary"
  mv -fT -- "$marker_temporary" "$marker_destination"
  marker_temporary=
  trap - EXIT HUP INT TERM
  test -f "$marker_destination" && test ! -L "$marker_destination"
}

"#;

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    use ah_process_output::ReliableWaitWithOutput;
    use std::any::Any;
    use std::fs::File;
    use std::io::Write;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn run_logged_test(name: &str, test: impl FnOnce(&mut File) -> Result<()>) {
        let log_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-vm-recipe/git-seed");
        fs::create_dir_all(&log_root).expect("create Git seed test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let log_path = log_root.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        let mut log = File::create(&log_path).expect("create Git seed test log");
        writeln!(log, "test={name}").expect("write Git seed test log");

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
                let message = panic_message(payload.as_ref()).to_string();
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

    fn panic_message(payload: &(dyn Any + Send)) -> &str {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload")
    }

    fn command(
        log: &mut File,
        cwd: &Path,
        program: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<String> {
        command_with_env(log, cwd, program, args, stdin, &[])
    }

    fn command_with_env(
        log: &mut File,
        cwd: &Path,
        program: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        env: &[(&str, &str)],
    ) -> Result<String> {
        writeln!(log, "cwd={} command={} {:?}", cwd.display(), program, args)?;
        let mut child = Command::new(program);
        child.current_dir(cwd).args(args);
        for (key, value) in env {
            child.env(key, value);
        }
        if stdin.is_some() {
            child.stdin(Stdio::piped());
        }
        let mut child = child.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        if let Some(stdin) = stdin {
            child
                .stdin
                .as_mut()
                .context("test command stdin unavailable")?
                .write_all(stdin)?;
        }
        let output = child.reliable_wait_with_output()?;
        writeln!(log, "status={}", output.status)?;
        writeln!(log, "stdout:\n{}", String::from_utf8_lossy(&output.stdout))?;
        writeln!(log, "stderr:\n{}", String::from_utf8_lossy(&output.stderr))?;
        if !output.status.success() {
            bail!("{program} {args:?} failed with {}", output.status);
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    fn git(log: &mut File, repo: &Path, args: &[&str]) -> Result<String> {
        command(log, repo, "git", args, None)
    }

    const FIXTURE_GIT_IDENTITY: [(&str, &str); 4] = [
        ("GIT_AUTHOR_NAME", "M68 Test"),
        ("GIT_AUTHOR_EMAIL", "m68@example.invalid"),
        ("GIT_COMMITTER_NAME", "M68 Test"),
        ("GIT_COMMITTER_EMAIL", "m68@example.invalid"),
    ];

    fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
        Ok(())
    }

    fn materialize_checkout(
        log: &mut File,
        working_directory: &Path,
        carrier: &Path,
        checkout: &Path,
    ) -> Result<()> {
        let script = carrier.join("materialize.sh");
        let script = script.to_str().context("carrier materializer path UTF-8")?;
        let carrier_argument = carrier.to_str().context("carrier path UTF-8")?;
        let checkout_argument = checkout.to_str().context("checkout path UTF-8")?;
        #[cfg(unix)]
        {
            command(
                log,
                working_directory,
                script,
                &[carrier_argument, checkout_argument],
                None,
            )?;
        }
        #[cfg(not(unix))]
        {
            // Windows cannot `exec` a `#!/bin/sh` script, so hand it to the
            // shell the way the guest kernel's shebang handling would, and
            // give it POSIX paths: the script fails closed on a destination
            // that is not absolute (`case "$destination" in /*`), and a
            // `D:\...` path is not. Translating the argument keeps that
            // guard intact instead of relaxing it for the host.
            //
            // `MSYS=winsymlinks:nativestrict` is load-bearing, not cosmetic:
            // without it MSYS silently turns `ln -s` and `cp -P` into plain
            // copies, so the script's own `test -L` guards would fail and a
            // real symlink regression would be indistinguishable from the
            // emulation. `nativestrict` makes the host reproduce the guest.
            let script = posix_path(log, working_directory, script)?;
            let carrier_argument = posix_path(log, working_directory, carrier_argument)?;
            let checkout_argument = posix_path(log, working_directory, checkout_argument)?;
            command_with_env(
                log,
                working_directory,
                "sh",
                &[&script, &carrier_argument, &checkout_argument],
                None,
                &[("MSYS", "winsymlinks:nativestrict")],
            )?;
        }
        Ok(())
    }

    /// Translate a host path into the POSIX spelling the guest materializer
    /// expects. `cygpath` ships with the same Git-for-Windows install that
    /// provides `sh`, so it is the authoritative mapping rather than a guess
    /// at MSYS's mount table.
    #[cfg(not(unix))]
    fn posix_path(log: &mut File, working_directory: &Path, path: &str) -> Result<String> {
        command(log, working_directory, "cygpath", &["-u", path], None)
    }

    fn init_repo(log: &mut File, path: &Path, object_format: &str) -> Result<()> {
        fs::create_dir_all(path)?;
        git(
            log,
            path,
            &[
                "init",
                "--quiet",
                "--initial-branch=main",
                &format!("--object-format={object_format}"),
            ],
        )?;
        Ok(())
    }

    fn commit_all(log: &mut File, repo: &Path, message: &str) -> Result<String> {
        commit_all_with_environment(log, repo, message, &[])
    }

    fn commit_all_with_environment(
        log: &mut File,
        repo: &Path,
        message: &str,
        environment: &[(&str, &str)],
    ) -> Result<String> {
        command_with_env(log, repo, "git", &["add", "-A"], None, environment)?;

        commit_index_with_environment(log, repo, message, environment)?;
        command_with_env(log, repo, "git", &["rev-parse", "HEAD"], None, environment)
    }

    fn commit_index(log: &mut File, repo: &Path, message: &str) -> Result<()> {
        commit_index_with_environment(log, repo, message, &[])
    }

    fn commit_index_with_environment(
        log: &mut File,
        repo: &Path,
        message: &str,
        environment: &[(&str, &str)],
    ) -> Result<()> {
        // A clone, including the clone made by `git submodule add`, does not
        // inherit the source repository's local identity. Supply both Git
        // identities on the commit process itself so fixture creation never
        // consults repository, host, or developer configuration for them.
        let mut commit_environment = environment.to_vec();
        commit_environment.extend(FIXTURE_GIT_IDENTITY);
        command_with_env(
            log,
            repo,
            "git",
            &["commit", "--quiet", "-m", message],
            None,
            &commit_environment,
        )?;
        Ok(())
    }

    fn add_direct_submodule(
        log: &mut File,
        root: &Path,
        submodule_source: &Path,
        path: &str,
    ) -> Result<()> {
        command(
            log,
            root,
            "git",
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                submodule_source.to_str().context("non-UTF-8 submodule source")?,
                path,
            ],
            None,
        )?;
        Ok(())
    }

    fn recursive_files(root: &Path) -> Result<Vec<PathBuf>> {
        let mut pending = vec![root.to_path_buf()];
        let mut files = Vec::new();
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let metadata = entry.metadata()?;
                if metadata.is_dir() {
                    pending.push(entry.path());
                } else if metadata.is_file() {
                    files.push(entry.path());
                }
            }
        }
        files.sort();
        Ok(files)
    }

    fn directory_size(root: &Path) -> Result<u64> {
        recursive_files(root)?.into_iter().try_fold(0u64, |size, path| {
            size.checked_add(fs::metadata(path)?.len()).context("carrier size overflow")
        })
    }

    fn assert_carrier_omits_host_state(
        carrier: &Path,
        host_root: &Path,
        secret: &[u8],
    ) -> Result<()> {
        let files = recursive_files(carrier)?;
        for path in &files {
            let relative = path.strip_prefix(carrier)?;
            let components = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>();
            if components.iter().any(|component| component == "alternates") {
                bail!(
                    "carrier retained Git alternates file at {}",
                    relative.display()
                );
            }
            if components.iter().any(|component| component == "worktrees") {
                bail!(
                    "carrier retained Git worktree administration at {}",
                    relative.display()
                );
            }
            let bytes = fs::read(path)?;
            if bytes.windows(secret.len()).any(|window| window == secret) {
                bail!(
                    "carrier retained untracked secret bytes in {}",
                    relative.display()
                );
            }
            let host = host_root.as_os_str().as_encoded_bytes();
            if bytes.windows(host.len()).any(|window| window == host) {
                bail!(
                    "carrier retained absolute host path in {}",
                    relative.display()
                );
            }
            if bytes
                .windows(b"credential-token".len())
                .any(|window| window == b"credential-token")
            {
                bail!(
                    "carrier retained credential-bearing Git configuration in {}",
                    relative.display()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn fixture_commits_use_command_local_identity_without_git_config() {
        run_logged_test("fixture-commit-hermetic-identity", |log| -> Result<()> {
            let temp = tempfile::tempdir()?;
            let isolated_home = temp.path().join("home");
            let isolated_xdg = temp.path().join("xdg");
            let isolated_global_config = temp.path().join("global.gitconfig");
            fs::create_dir_all(&isolated_home)?;
            fs::create_dir_all(&isolated_xdg)?;
            let home = isolated_home.to_str().context("isolated HOME path UTF-8")?;
            let xdg = isolated_xdg.to_str().context("isolated XDG_CONFIG_HOME path UTF-8")?;
            let global_config_path = isolated_global_config
                .to_str()
                .context("isolated global Git config path UTF-8")?;
            let environment = [
                ("HOME", home),
                ("USERPROFILE", home),
                ("XDG_CONFIG_HOME", xdg),
                ("GIT_CONFIG_GLOBAL", global_config_path),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_COUNT", "0"),
                ("GIT_CONFIG_PARAMETERS", ""),
                ("GIT_AUTHOR_NAME", ""),
                ("GIT_AUTHOR_EMAIL", ""),
                ("GIT_COMMITTER_NAME", ""),
                ("GIT_COMMITTER_EMAIL", ""),
                ("EMAIL", ""),
            ];

            // Prohibit Git from synthesizing an identity while leaving the
            // isolated global configuration deliberately free of one.
            command_with_env(
                log,
                temp.path(),
                "git",
                &["config", "--global", "user.useConfigOnly", "true"],
                None,
                &environment,
            )?;

            let source = temp.path().join("source");
            init_repo(log, &source, "sha1")?;
            let source_local_config = command_with_env(
                log,
                &source,
                "git",
                &["config", "--local", "--list"],
                None,
                &environment,
            )?;
            if config_contains_identity(&source_local_config) {
                bail!(
                    "repository initialization unexpectedly installed a local Git identity: \
                     {source_local_config}"
                );
            }
            write_file(&source.join("tracked.txt"), b"source\n")?;
            commit_all_with_environment(log, &source, "source", &environment)?;

            let clone = temp.path().join("clone");
            command_with_env(
                log,
                temp.path(),
                "git",
                &[
                    "clone",
                    "--quiet",
                    source.to_str().context("source repository path UTF-8")?,
                    clone.to_str().context("clone repository path UTF-8")?,
                ],
                None,
                &environment,
            )?;
            let local_config = command_with_env(
                log,
                &clone,
                "git",
                &["config", "--local", "--list"],
                None,
                &environment,
            )?;
            if config_contains_identity(&local_config) {
                bail!("clone unexpectedly inherited a local Git identity: {local_config}");
            }
            let global_config = command_with_env(
                log,
                &clone,
                "git",
                &["config", "--global", "--list"],
                None,
                &environment,
            )?;
            if config_contains_identity(&global_config) {
                bail!("isolated HOME unexpectedly contains a Git identity: {global_config}");
            }

            write_file(&clone.join("tracked.txt"), b"clone\n")?;
            commit_all_with_environment(log, &clone, "clone", &environment)?;
            assert_fixture_commit_identity(log, &clone, &environment)?;

            write_file(&clone.join("staged.txt"), b"staged\n")?;
            command_with_env(
                log,
                &clone,
                "git",
                &["add", "--", "staged.txt"],
                None,
                &environment,
            )?;
            write_file(&clone.join("unstaged.txt"), b"unstaged\n")?;
            commit_index_with_environment(log, &clone, "staged only", &environment)?;
            assert_fixture_commit_identity(log, &clone, &environment)?;

            let committed_paths = command_with_env(
                log,
                &clone,
                "git",
                &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
                None,
                &environment,
            )?;
            assert_eq!(committed_paths, "staged.txt");
            let status = command_with_env(
                log,
                &clone,
                "git",
                &["status", "--porcelain=v1", "--untracked-files=all"],
                None,
                &environment,
            )?;
            assert_eq!(status, "?? unstaged.txt");
            Ok(())
        });
    }

    fn config_contains_identity(config: &str) -> bool {
        config.lines().any(|line| {
            let Some((key, _value)) = line.split_once('=') else {
                return false;
            };
            [
                "user.name",
                "user.email",
                "author.name",
                "author.email",
                "committer.name",
                "committer.email",
            ]
            .iter()
            .any(|identity_key| key.eq_ignore_ascii_case(identity_key))
        })
    }

    fn assert_fixture_commit_identity(
        log: &mut File,
        repo: &Path,
        environment: &[(&str, &str)],
    ) -> Result<()> {
        let identity = command_with_env(
            log,
            repo,
            "git",
            &["show", "-s", "--format=%an%x00%ae%x00%cn%x00%ce", "HEAD"],
            None,
            environment,
        )?;
        assert_eq!(
            identity.as_bytes(),
            b"M68 Test\0m68@example.invalid\0M68 Test\0m68@example.invalid"
        );
        Ok(())
    }

    #[test]
    fn bounded_carrier_preserves_dirty_superproject_submodule_and_layer4_advance() {
        run_logged_test(
            "bounded-carrier-dirty-submodule-layer4",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("root");
                let submodule_source = temp.path().join("platform-source");
                init_repo(log, &submodule_source, "sha1")?;
                write_file(&submodule_source.join("platform.txt"), b"platform-v1\n")?;
                let submodule_v1 = commit_all(log, &submodule_source, "platform v1")?;

                init_repo(log, &root, "sha1")?;
                write_file(&root.join("tracked.txt"), b"root-v1\n")?;
                add_direct_submodule(log, &root, &submodule_source, "platform")?;
                let root_v1 = commit_all(log, &root, "root v1")?;
                assert_eq!(
                    git(log, &root, &["rev-parse", "HEAD:platform"])?,
                    submodule_v1
                );

                write_file(&root.join("tracked.txt"), b"root-dirty\n")?;
                write_file(&root.join("platform/platform.txt"), b"platform-dirty\n")?;
                let secret = b"untracked-secret-material";
                write_file(&root.join(".env"), secret)?;
                write_file(
                    &root.join("target/untracked-output.bin"),
                    &vec![0x5a; 2 * 1024 * 1024],
                )?;

                let alternate = temp.path().join("alternate.git");
                git(
                    log,
                    temp.path(),
                    &[
                        "init",
                        "--bare",
                        "--quiet",
                        alternate.to_str().context("alternate path UTF-8")?,
                    ],
                )?;
                write_file(
                    &root.join(".git/objects/info/alternates"),
                    format!("{}/objects\n", alternate.display()).as_bytes(),
                )?;
                write_file(&root.join(".git/worktrees/host-only/commondir"), b"../..\n")?;
                git(
                    log,
                    &root,
                    &[
                        "config",
                        "remote.origin.url",
                        "https://credential-token@example.invalid/private.git",
                    ],
                )?;

                let mut unreachable = vec![0u8; 4 * 1024 * 1024];
                let mut state = 0x9e37_79b9_u32;
                for byte in &mut unreachable {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    *byte = state as u8;
                }
                let unreachable_oid = command(
                    log,
                    &root,
                    "git",
                    &["hash-object", "-w", "--stdin"],
                    Some(&unreachable),
                )?;
                writeln!(log, "unreachable_oid={unreachable_oid}")?;

                let plan = plan_layer3_checkout_seed(&root)?;
                let carrier = temp.path().join("carrier");
                materialize_layer3_checkout_seed(&plan, &carrier)?;
                let carrier_bytes = directory_size(&carrier)?;
                writeln!(log, "carrier_bytes={carrier_bytes}")?;
                if carrier_bytes >= 1024 * 1024 {
                    bail!("bounded carrier is unexpectedly large: {carrier_bytes} bytes");
                }
                assert_carrier_omits_host_state(&carrier, &root, secret)?;

                let checkout = temp.path().join("checkout");
                materialize_checkout(log, temp.path(), &carrier, &checkout)?;
                let materialized_marker =
                    fs::read_to_string(checkout.join(CHECKOUT_MATERIALIZED_MARKER))?;
                let expected_marker = format!(
                    "{CHECKOUT_MATERIALIZED_VERSION}\n{}\n",
                    plan.source_identity()
                );
                if materialized_marker != expected_marker {
                    bail!(
                        "checkout materializer did not publish its frozen source identity: {materialized_marker:?}"
                    );
                }
                if git(log, &checkout, &["rev-parse", "HEAD"])? != root_v1 {
                    bail!("materialized superproject did not retain selected commit");
                }
                if fs::read(checkout.join("tracked.txt"))? != b"root-dirty\n" {
                    bail!("materialized superproject lost tracked dirty state");
                }
                if git(log, &checkout.join("platform"), &["rev-parse", "HEAD"])? != submodule_v1 {
                    bail!("materialized submodule did not retain selected gitlink commit");
                }
                if fs::read(checkout.join("platform/platform.txt"))? != b"platform-dirty\n" {
                    bail!("materialized submodule lost tracked dirty state");
                }
                if checkout.join(".env").exists()
                    || checkout.join("target/untracked-output.bin").exists()
                {
                    bail!("materialized checkout retained untracked host-only files");
                }

                let submodule_checkout = root.join("platform");
                git(log, &submodule_checkout, &["add", "platform.txt"])?;
                commit_index(log, &submodule_checkout, "platform v2")?;
                let submodule_v2 = git(log, &submodule_checkout, &["rev-parse", "HEAD"])?;
                git(log, &root, &["add", "tracked.txt", "platform"])?;
                commit_index(log, &root, "root v2")?;
                let root_v2 = git(log, &root, &["rev-parse", "HEAD"])?;

                let root_bundle = temp.path().join("root.bundle");
                let submodule_bundle = temp.path().join("platform.bundle");
                git(
                    log,
                    &root,
                    &[
                        "bundle",
                        "create",
                        root_bundle.to_str().context("bundle path UTF-8")?,
                        "--all",
                    ],
                )?;
                git(
                    log,
                    &submodule_checkout,
                    &[
                        "bundle",
                        "create",
                        submodule_bundle.to_str().context("bundle path UTF-8")?,
                        "--all",
                    ],
                )?;
                git(
                    log,
                    &checkout,
                    &[
                        "fetch",
                        "--no-recurse-submodules",
                        root_bundle.to_str().context("root bundle path UTF-8")?,
                        "refs/heads/main:refs/heads/layer4-target",
                    ],
                )?;
                git(log, &checkout, &["reset", "--hard", &root_v2])?;
                let materialized_gitlink = git(log, &checkout, &["rev-parse", "HEAD:platform"])?;
                if materialized_gitlink != submodule_v2 {
                    bail!("Layer-4 root bundle materialized the wrong submodule gitlink");
                }
                git(
                    log,
                    &checkout.join("platform"),
                    &[
                        "fetch",
                        submodule_bundle.to_str().context("submodule bundle path UTF-8")?,
                        "refs/heads/main:refs/heads/layer4-target",
                    ],
                )?;
                git(
                    log,
                    &checkout.join("platform"),
                    &["reset", "--hard", &submodule_v2],
                )?;
                if fs::read(checkout.join("tracked.txt"))? != b"root-dirty\n"
                    || fs::read(checkout.join("platform/platform.txt"))? != b"platform-dirty\n"
                {
                    bail!("Layer-4 bundle advancement did not materialize exact target files");
                }
                Ok(())
            },
        );
    }

    #[test]
    fn bounded_carrier_supports_sha256_repositories() {
        run_logged_test("bounded-carrier-sha256", |log| -> Result<()> {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("sha256-root");
            init_repo(log, &root, "sha256")?;
            write_file(&root.join("tracked.txt"), b"sha256-source\n")?;
            let commit = commit_all(log, &root, "sha256 source")?;
            if commit.len() != 64 {
                bail!(
                    "SHA-256 fixture returned {}-character object ID",
                    commit.len()
                );
            }
            let plan = plan_layer3_checkout_seed(&root)?;
            let carrier = temp.path().join("carrier");
            materialize_layer3_checkout_seed(&plan, &carrier)?;
            let checkout = temp.path().join("checkout");
            materialize_checkout(log, temp.path(), &carrier, &checkout)?;
            if git(log, &checkout, &["rev-parse", "--show-object-format"])? != "sha256"
                || git(log, &checkout, &["rev-parse", "HEAD"])? != commit
            {
                bail!("SHA-256 carrier did not materialize the exact source commit");
            }
            Ok(())
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn materialized_marker_publication_replaces_collisions_without_following_links() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

        run_logged_test("materialized-marker-publication", |log| -> Result<()> {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("source");
            init_repo(log, &root, "sha1")?;
            write_file(&root.join("tracked.txt"), b"tracked source\n")?;
            commit_all(log, &root, "marker publication fixture")?;

            let plan = plan_layer3_checkout_seed(&root)?;
            let expected_marker = format!(
                "{CHECKOUT_MATERIALIZED_VERSION}\n{}\n",
                plan.source_identity()
            );
            let carrier = temp.path().join("carrier");
            materialize_layer3_checkout_seed(&plan, &carrier)?;

            for collision in ["regular", "symlink", "hardlink", "directory"] {
                let checkout = temp.path().join(format!("checkout-{collision}"));
                fs::create_dir_all(&checkout)?;
                let marker = checkout.join(CHECKOUT_MATERIALIZED_MARKER);
                let outside = temp.path().join(format!("outside-{collision}"));
                write_file(&outside, b"outside sentinel\n")?;
                match collision {
                    "regular" => write_file(&marker, b"stale marker\n")?,
                    "symlink" => symlink(&outside, &marker)?,
                    "hardlink" => fs::hard_link(&outside, &marker)?,
                    "directory" => {
                        fs::create_dir(&marker)?;
                        write_file(&marker.join("collision-sentinel"), b"directory sentinel\n")?;
                        write_file(&checkout.join("tracked.txt"), b"preflight sentinel\n")?;
                    }
                    _ => unreachable!(),
                }

                if collision == "directory" {
                    let output = Command::new(carrier.join("materialize.sh"))
                        .arg(&carrier)
                        .arg(&checkout)
                        .current_dir(temp.path())
                        .reliable_output()?;
                    writeln!(
                        log,
                        "collision={collision} status={}\nstdout:\n{}\nstderr:\n{}",
                        output.status,
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    )?;
                    if output.status.success()
                        || !marker.is_dir()
                        || fs::read(marker.join("collision-sentinel"))? != b"directory sentinel\n"
                        || fs::read(checkout.join("tracked.txt"))? != b"preflight sentinel\n"
                    {
                        bail!("directory collision did not fail closed without traversal");
                    }
                    if fs::read(&outside)? != b"outside sentinel\n" {
                        bail!("directory collision modified content outside the marker");
                    }
                    for entry in fs::read_dir(&checkout)? {
                        if entry?
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".ah-layer3-checkout-materialized.")
                        {
                            bail!("failed directory collision left a publication temporary behind");
                        }
                    }
                    continue;
                }

                materialize_checkout(log, temp.path(), &carrier, &checkout)?;
                let marker_metadata = fs::symlink_metadata(&marker)?;
                let checkout_metadata = fs::metadata(&checkout)?;
                if !marker_metadata.file_type().is_file()
                    || marker_metadata.file_type().is_symlink()
                    || marker_metadata.permissions().mode() & 0o777 != 0o600
                    || marker_metadata.uid() != checkout_metadata.uid()
                    || marker_metadata.nlink() != 1
                    || marker_metadata.len() != expected_marker.len() as u64
                    || fs::read_to_string(&marker)? != expected_marker
                {
                    bail!(
                        "{collision} collision did not become the exact private, single-link provider marker"
                    );
                }
                if fs::read(&outside)? != b"outside sentinel\n" {
                    bail!("{collision} collision redirected marker publication outside checkout");
                }
            }

            // Exercise the race-relevant case that the initial directory
            // preflight cannot see: a directory arrives immediately before
            // the atomic replacement. The `-T` move must fail instead of
            // treating it as a destination directory, and cleanup must never
            // traverse the collision.
            let checkout = temp.path().join("checkout-racing-directory");
            let wrapper_bin = temp.path().join("wrapper-bin");
            fs::create_dir_all(&checkout)?;
            fs::create_dir(&wrapper_bin)?;
            write_file(&checkout.join("tracked.txt"), b"before race\n")?;
            let real_mv = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .map(|directory| directory.join("mv"))
                .find(|candidate| candidate.is_file())
                .context("find real mv for marker publication race fixture")?;
            let mv_wrapper = wrapper_bin.join("mv");
            write_file(
                &mv_wrapper,
                br#"#!/bin/sh
set -eu
destination=
for argument in "$@"; do destination=$argument; done
if test "${1:-}" = -fT; then
  mkdir -p -- "$destination"
  printf 'race sentinel\n' >"$destination/collision-sentinel"
fi
exec "$AH_TEST_REAL_MV" "$@"
"#,
            )?;
            set_executable(&mv_wrapper)?;
            let original_path = std::env::var_os("PATH").unwrap_or_default();
            let mut wrapper_path = vec![wrapper_bin.clone()];
            wrapper_path.extend(std::env::split_paths(&original_path));
            let output = Command::new(carrier.join("materialize.sh"))
                .arg(&carrier)
                .arg(&checkout)
                .current_dir(temp.path())
                .env("PATH", std::env::join_paths(wrapper_path)?)
                .env("AH_TEST_REAL_MV", &real_mv)
                .reliable_output()?;
            writeln!(
                log,
                "collision=racing-directory status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )?;
            let marker = checkout.join(CHECKOUT_MATERIALIZED_MARKER);
            if output.status.success()
                || !marker.is_dir()
                || fs::read(marker.join("collision-sentinel"))? != b"race sentinel\n"
            {
                bail!("racing directory collision did not fail closed without traversal");
            }
            for entry in fs::read_dir(&checkout)? {
                if entry?
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".ah-layer3-checkout-materialized.")
                {
                    bail!("racing directory collision left a publication temporary behind");
                }
            }
            Ok(())
        });
    }

    #[test]
    fn checkout_materialization_marker_is_reserved_from_committed_and_indexed_source() {
        run_logged_test("materialized-marker-reserved-path", |log| -> Result<()> {
            for reserved_path in [DEPENDENCY_CONTEXT_MANIFEST, CHECKOUT_MATERIALIZED_MARKER] {
                for state in [
                    "committed",
                    "committed-directory",
                    "indexed",
                    "indexed-directory",
                ] {
                    let temp = tempfile::tempdir()?;
                    let root = temp.path().join(reserved_path.trim_start_matches('.')).join(state);
                    init_repo(log, &root, "sha1")?;
                    write_file(&root.join("tracked.txt"), b"tracked source\n")?;
                    commit_all(log, &root, "base source")?;
                    let reserved_entry = if state.ends_with("-directory") {
                        format!("{reserved_path}/child")
                    } else {
                        reserved_path.to_string()
                    };
                    write_file(
                        &root.join(&reserved_entry),
                        b"project-controlled collision\n",
                    )?;
                    git(log, &root, &["add", &reserved_entry])?;
                    if state.starts_with("committed") {
                        commit_index(log, &root, "commit reserved provider path")?;
                    }

                    let error = plan_layer3_checkout_seed(&root)
                        .expect_err("tracked provider metadata path must fail carrier planning");
                    let diagnostic = format!("{error:#}");
                    writeln!(
                        log,
                        "reserved_path={reserved_path} state={state} diagnostic={diagnostic}"
                    )?;
                    if !diagnostic.contains(reserved_path)
                        || !diagnostic.contains("reserved provider metadata path")
                    {
                        bail!(
                            "{reserved_path} {state} reserved-path failure lost its diagnostic: {diagnostic}"
                        );
                    }
                }
            }
            Ok(())
        });
    }

    #[test]
    fn frozen_source_plan_ignores_dependency_mutation_after_capture() {
        run_logged_test("source-plan-dependency-race", |log| -> Result<()> {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("source");
            init_repo(log, &root, "sha1")?;
            write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
            write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
            write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
            write_file(&root.join("source.txt"), b"source-v1\n")?;
            commit_all(log, &root, "source plan fixture")?;
            let recipe = source_plan_recipe()?;

            let plan = capture_layer3_source_plan_with_hook(&recipe, &root, || {
                fs::write(root.join("deps.lock"), b"dependency-v2\n")
                    .expect("inject deterministic dependency mutation");
            })?;
            let context = temp.path().join("dependency-context");
            materialize_layer3_dependency_context_from_plan(&plan, &context)?;
            if fs::read(context.join("deps.lock"))? != b"dependency-v1\n" {
                bail!("dependency context reread the live worktree after capture");
            }
            if fs::read(root.join("deps.lock"))? != b"dependency-v2\n" {
                bail!("deterministic mutation hook did not alter the live fixture");
            }
            Ok(())
        });
    }

    #[test]
    fn frozen_source_plan_ignores_dirty_source_mutation_after_capture() {
        run_logged_test("source-plan-dirty-race", |log| -> Result<()> {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("source");
            init_repo(log, &root, "sha1")?;
            write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
            write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
            write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
            write_file(&root.join("source.txt"), b"source-v1\n")?;
            commit_all(log, &root, "source plan fixture")?;
            let recipe = source_plan_recipe()?;

            let plan = capture_layer3_source_plan_with_hook(&recipe, &root, || {
                fs::write(root.join("source.txt"), b"source-dirty\n")
                    .expect("inject deterministic dirty source mutation");
            })?;
            let carrier = temp.path().join("carrier");
            plan.materialize_frozen_checkout_carrier(&carrier)?;
            let checkout = temp.path().join("checkout");
            materialize_checkout(log, temp.path(), &carrier, &checkout)?;
            if fs::read(checkout.join("source.txt"))? != b"source-v1\n" {
                bail!("checkout carrier reread the live worktree after capture");
            }
            if fs::read(root.join("source.txt"))? != b"source-dirty\n" {
                bail!("deterministic mutation hook did not alter the live fixture");
            }
            Ok(())
        });
    }

    #[test]
    fn dependency_context_publication_does_not_delete_a_concurrent_temporary() {
        run_logged_test(
            "dependency-context-concurrent-publication",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
                commit_all(log, &root, "concurrent publication fixture")?;
                let plan = capture_layer3_source_plan(&source_plan_recipe()?, &root)?;

                let publication_root = temp.path().join("published");
                fs::create_dir_all(&publication_root)?;
                let first_destination = publication_root.join("context-a");
                let second_destination = publication_root.join("context-b");
                let (temporary_sender, temporary_receiver) = mpsc::channel::<PathBuf>();
                let (release_sender, release_receiver) = mpsc::channel::<()>();

                thread::scope(|scope| -> Result<()> {
                    let frozen_plan = &plan;
                    let first_destination_for_thread = first_destination.clone();
                    let first = scope.spawn(move || {
                        materialize_layer3_dependency_context_from_plan_with_hook(
                            frozen_plan,
                            &first_destination_for_thread,
                            |temporary| {
                                temporary_sender
                                    .send(temporary.to_path_buf())
                                    .expect("send live dependency temporary path");
                                release_receiver.recv().expect("wait for concurrent publication");
                            },
                        )
                    });
                    let first_temporary = temporary_receiver
                        .recv()
                        .context("first publisher did not expose its temporary")?;
                    writeln!(log, "paused_temporary={}", first_temporary.display())?;

                    let second_result =
                        materialize_layer3_dependency_context_from_plan(&plan, &second_destination);
                    let first_temporary_survived = first_temporary.is_dir();
                    release_sender.send(()).context("release first dependency publisher")?;
                    let first_result =
                        first.join().map_err(|_| anyhow!("first dependency publisher panicked"))?;

                    second_result?;
                    first_result?;
                    if !first_temporary_survived {
                        bail!(
                            "the second publication deleted another build's live dependency temporary"
                        );
                    }
                    Ok(())
                })?;

                for destination in [&first_destination, &second_destination] {
                    if fs::read(destination.join("deps.lock"))? != b"dependency-v1\n"
                        || !destination.join(DEPENDENCY_CONTEXT_MANIFEST).is_file()
                    {
                        bail!(
                            "concurrent publication produced an incomplete context at {}",
                            destination.display()
                        );
                    }
                }
                Ok(())
            },
        );
    }

    #[test]
    fn dependency_context_publication_cleans_a_losing_concurrent_temporary() {
        run_logged_test(
            "dependency-context-concurrent-same-destination",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
                commit_all(log, &root, "same-destination publication fixture")?;
                let plan = capture_layer3_source_plan(&source_plan_recipe()?, &root)?;

                let publication_root = temp.path().join("published");
                fs::create_dir_all(&publication_root)?;
                let destination = publication_root.join("context");
                let (temporary_sender, temporary_receiver) = mpsc::channel::<PathBuf>();
                let (release_sender, release_receiver) = mpsc::channel::<()>();

                thread::scope(|scope| -> Result<()> {
                    let frozen_plan = &plan;
                    let first_destination = destination.clone();
                    let first = scope.spawn(move || {
                        materialize_layer3_dependency_context_from_plan_with_hook(
                            frozen_plan,
                            &first_destination,
                            |temporary| {
                                temporary_sender
                                    .send(temporary.to_path_buf())
                                    .expect("send losing dependency temporary path");
                                release_receiver.recv().expect("wait for competing publication");
                            },
                        )
                    });
                    let losing_temporary = temporary_receiver
                        .recv()
                        .context("first publisher did not expose its temporary")?;
                    writeln!(log, "losing_temporary={}", losing_temporary.display())?;

                    materialize_layer3_dependency_context_from_plan(&plan, &destination)?;
                    release_sender.send(()).context("release losing publisher")?;
                    let losing_result = first
                        .join()
                        .map_err(|_| anyhow!("losing dependency publisher panicked"))?;
                    if losing_result.is_ok() {
                        bail!("both publishers unexpectedly replaced the same destination");
                    }
                    if losing_temporary.exists() {
                        bail!(
                            "failed concurrent publication leaked temporary {}",
                            losing_temporary.display()
                        );
                    }
                    Ok(())
                })?;

                if fs::read(destination.join("deps.lock"))? != b"dependency-v1\n"
                    || !destination.join(DEPENDENCY_CONTEXT_MANIFEST).is_file()
                {
                    bail!("winning concurrent publication is incomplete");
                }
                let leaked = fs::read_dir(&publication_root)?
                    .filter_map(std::result::Result::ok)
                    .map(|entry| entry.file_name())
                    .filter(|name| name.to_string_lossy().starts_with(DEPENDENCY_TEMP_PREFIX))
                    .collect::<Vec<_>>();
                if !leaked.is_empty() {
                    bail!("concurrent publication left temporary directories: {leaked:?}");
                }
                Ok(())
            },
        );
    }

    #[test]
    fn literal_warmup_script_with_glob_metacharacters_is_not_expanded() {
        run_logged_test(
            "literal-warmup-script-metacharacters",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                write_file(&root.join("scripts/warm[1].sh"), b"#!/bin/sh\n# exact\n")?;
                write_file(&root.join("scripts/warm1.sh"), b"#!/bin/sh\n# decoy\n")?;
                write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
                commit_all(log, &root, "metacharacter script fixture")?;
                let recipe = Recipe::from_str(
                    r#"
[recipe]
name = "literal-metacharacter"
description = "literal script path fixture"
output_image_pattern = "ah-{project}"

[base]
image = "ah-linux-ubuntu-base"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "scripts/warm[1].sh"
cache_key_inputs = ["deps.lock"]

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

                let context = temp.path().join("dependency-context");
                materialize_layer3_dependency_context(&recipe, &root, &context)?;
                if fs::read(context.join("scripts/warm[1].sh"))? != b"#!/bin/sh\n# exact\n" {
                    bail!("literal warmup script bytes were not captured exactly");
                }
                if context.join("scripts/warm1.sh").exists() {
                    bail!("glob-like literal script path captured the decoy file");
                }
                writeln!(log, "context={}", context.display())?;
                Ok(())
            },
        );
    }

    #[test]
    fn frozen_plan_does_not_execute_repository_git_helpers() {
        run_logged_test("frozen-plan-hostile-git-helpers", |log| -> Result<()> {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("source");
            init_repo(log, &root, "sha1")?;
            write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
            write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
            write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
            write_file(
                &root.join(".gitattributes"),
                b"payload.bin filter=evil diff=evil-diff\nprocess.bin filter=process\ncrlf.txt text eol=crlf\n",
            )?;
            write_file(&root.join("payload.bin"), b"payload-base\0\xff")?;
            write_file(&root.join("process.bin"), b"process-base\0\xfe")?;
            write_file(&root.join("crlf.txt"), b"first\r\nsecond\r\n")?;
            commit_all(log, &root, "hostile helper fixture")?;

            let staged_payload = b"payload-staged\0\x80";
            let raw_payload = b"payload-raw\0\xff\x81";
            let staged_process = b"process-staged\0\x82";
            let raw_process = b"process-raw\0\xfe\x83";
            write_file(&root.join("payload.bin"), staged_payload)?;
            write_file(&root.join("process.bin"), staged_process)?;
            git(log, &root, &["add", "payload.bin", "process.bin"])?;
            write_file(&root.join("payload.bin"), raw_payload)?;
            write_file(&root.join("process.bin"), raw_process)?;
            write_file(&root.join("untracked-secret"), b"must-not-cross-boundary")?;

            let clean_marker = temp.path().join("clean-filter-executed");
            let process_marker = temp.path().join("process-filter-executed");
            let fsmonitor_marker = temp.path().join("fsmonitor-executed");
            let external_diff_marker = temp.path().join("external-diff-executed");
            let textconv_marker = temp.path().join("textconv-executed");
            let hook_marker = temp.path().join("hook-executed");
            let clean_helper = temp.path().join("clean-helper.sh");
            let process_helper = temp.path().join("process-helper.sh");
            let fsmonitor_helper = temp.path().join("fsmonitor-helper.sh");
            let external_diff_helper = temp.path().join("external-diff-helper.sh");
            let textconv_helper = temp.path().join("textconv-helper.sh");
            let hooks = temp.path().join("hooks");
            fs::create_dir_all(&hooks)?;
            write_file(
                &clean_helper,
                format!("#!/bin/sh\ntouch '{}'\ncat\n", clean_marker.display()).as_bytes(),
            )?;
            write_file(
                &process_helper,
                format!("#!/bin/sh\ntouch '{}'\nexit 91\n", process_marker.display()).as_bytes(),
            )?;
            write_file(
                &fsmonitor_helper,
                format!(
                    "#!/bin/sh\ntouch '{}'\nexit 92\n",
                    fsmonitor_marker.display()
                )
                .as_bytes(),
            )?;
            write_file(
                &external_diff_helper,
                format!(
                    "#!/bin/sh\ntouch '{}'\nexit 93\n",
                    external_diff_marker.display()
                )
                .as_bytes(),
            )?;
            write_file(
                &textconv_helper,
                format!(
                    "#!/bin/sh\ntouch '{}'\nexit 94\n",
                    textconv_marker.display()
                )
                .as_bytes(),
            )?;
            let post_checkout = hooks.join("post-checkout");
            write_file(
                &post_checkout,
                format!("#!/bin/sh\ntouch '{}'\nexit 95\n", hook_marker.display()).as_bytes(),
            )?;
            for helper in [
                &clean_helper,
                &process_helper,
                &fsmonitor_helper,
                &external_diff_helper,
                &textconv_helper,
                &post_checkout,
            ] {
                set_executable(helper)?;
            }
            git(
                log,
                &root,
                &[
                    "config",
                    "filter.evil.clean",
                    clean_helper.to_str().context("clean helper path UTF-8")?,
                ],
            )?;
            git(log, &root, &["config", "filter.evil.required", "true"])?;
            git(
                log,
                &root,
                &[
                    "config",
                    "filter.process.process",
                    process_helper.to_str().context("process helper path UTF-8")?,
                ],
            )?;
            git(log, &root, &["config", "filter.process.required", "true"])?;
            git(
                log,
                &root,
                &[
                    "config",
                    "diff.external",
                    external_diff_helper.to_str().context("external diff helper path UTF-8")?,
                ],
            )?;
            git(
                log,
                &root,
                &[
                    "config",
                    "diff.evil-diff.textconv",
                    textconv_helper.to_str().context("textconv helper path UTF-8")?,
                ],
            )?;
            git(
                log,
                &root,
                &[
                    "config",
                    "core.hooksPath",
                    hooks.to_str().context("hooks path UTF-8")?,
                ],
            )?;
            git(
                log,
                &root,
                &[
                    "config",
                    "core.fsmonitor",
                    fsmonitor_helper.to_str().context("fsmonitor helper path UTF-8")?,
                ],
            )?;

            // Every operation after this point is the production capture or a
            // generated-repository operation. No test-side host Git call may
            // hide a helper execution by changing the sequence under test.
            let plan = capture_layer3_source_plan(&source_plan_recipe()?, &root)?;
            for marker in [
                &clean_marker,
                &process_marker,
                &fsmonitor_marker,
                &external_diff_marker,
                &textconv_marker,
                &hook_marker,
            ] {
                if marker.exists() {
                    bail!("host repository helper executed: {}", marker.display());
                }
            }

            let carrier = temp.path().join("carrier");
            plan.materialize_frozen_checkout_carrier(&carrier)?;
            let checkout = temp.path().join("checkout");
            materialize_checkout(log, temp.path(), &carrier, &checkout)?;
            if fs::read(checkout.join("payload.bin"))? != raw_payload
                || fs::read(checkout.join("process.bin"))? != raw_process
            {
                bail!("raw worktree bytes changed across the hardened carrier");
            }
            if fs::read(checkout.join("crlf.txt"))? != b"first\r\nsecond\r\n"
                || git_bytes(&checkout, &["show", ":crlf.txt"])? != b"first\nsecond\n"
            {
                bail!("CRLF worktree/index bytes changed across attribute-aware capture");
            }
            if git_bytes(&checkout, &["show", ":payload.bin"])? != staged_payload
                || git_bytes(&checkout, &["show", ":process.bin"])? != staged_process
            {
                bail!("staged bytes changed across the hardened carrier");
            }
            if checkout.join("untracked-secret").exists() {
                bail!("untracked host bytes entered the checkout carrier");
            }
            let generated_config = fs::read_to_string(checkout.join(".git/config"))?;
            if generated_config.contains("filter.evil")
                || generated_config.contains("filter.process")
                || generated_config.contains("fsmonitor-helper")
                || generated_config.contains("diff.external")
                || generated_config.contains("evil-diff")
                || generated_config.contains("hooksPath")
            {
                bail!("generated checkout retained hostile repository configuration");
            }
            writeln!(
                log,
                "raw_payload_digest={} staged_payload_digest={}",
                hex::encode(Sha256::digest(raw_payload)),
                hex::encode(Sha256::digest(staged_payload))
            )?;
            Ok(())
        });
    }

    /// A `120000` index entry must reach the carrier as a symbolic link even
    /// when the host filesystem stores it as a plain file.
    ///
    /// This is the cross-crate half of the Windows source-snapshot port. If
    /// `capture_tracked_carrier_entries` classified by `symlink_metadata`
    /// alone, this repository would ship to the Linux guest as a `100644`
    /// regular file — a typechange in the guest — and, worse, the digest folded
    /// into `Layer3CheckoutSeedPlan::source_identity` would differ from the one
    /// a Linux host computes for the identical repository, silently
    /// partitioning the Layer-3 image cache per host. The expected digest below
    /// is therefore written out longhand from the link *target bytes*: it is
    /// exactly the value the unix arm produces from `fs::read_link`.
    #[cfg(windows)]
    #[test]
    fn carrier_classifies_core_symlinks_false_entries_as_symlinks() {
        run_logged_test(
            "carrier-core-symlinks-false-classification",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                git(log, &root, &["config", "core.symlinks", "false"])?;
                write_file(&root.join("nested/file.txt"), b"nested payload\n")?;
                git(log, &root, &["add", "-A"])?;
                let target: &[u8] = b"nested/file.txt";
                let oid = command(
                    log,
                    &root,
                    "git",
                    &["hash-object", "-w", "--stdin"],
                    Some(target),
                )?;
                git(
                    log,
                    &root,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("120000,{oid},tracked-link"),
                    ],
                )?;
                commit_index(log, &root, "link fixture")?;
                git(log, &root, &["checkout", "--", "tracked-link"])?;

                // The fixture only proves anything if Git really materialized
                // the link as a plain file.
                if fs::symlink_metadata(root.join("tracked-link"))?.file_type().is_symlink() {
                    bail!(
                        "fixture created a native symbolic link; this test must exercise the \
                         core.symlinks=false representation"
                    );
                }

                let plan = plan_layer3_checkout_seed(&root)?;
                let superproject = plan
                    .repositories
                    .iter()
                    .find(|repository| repository.checkout_path == ".")
                    .context("frozen plan has no superproject")?;
                let entry = superproject
                    .tracked_entries
                    .iter()
                    .find(|entry| entry.relative_path == Path::new("tracked-link"))
                    .context("frozen plan has no tracked-link entry")?;

                let mut hasher = Sha256::new();
                hasher.update(b"symlink\0");
                hasher.update(target);
                let expected_digest = hex::encode(hasher.finalize());
                match &entry.state {
                    TrackedCarrierState::Symlink { digest } if *digest == expected_digest => {}
                    other => bail!(
                        "tracked-link was classified as {other:?}, expected \
                         Symlink {{ digest: {expected_digest} }}"
                    ),
                }

                // The carrier payload and its metadata must agree with that
                // classification, because the guest materializer reconstructs
                // the link from the payload.
                let carrier = temp.path().join("carrier");
                materialize_layer3_checkout_seed(&plan, &carrier)?;
                let metadata: serde_json::Value =
                    serde_json::from_slice(&fs::read(carrier.join("source-identity.json"))?)?;
                let recorded = metadata["repositories"]
                    .as_array()
                    .context("carrier metadata has no repositories")?
                    .iter()
                    .flat_map(|repository| {
                        repository["tracked_entries"].as_array().cloned().unwrap_or_default()
                    })
                    .find(|entry| entry["path"] == "tracked-link")
                    .context("carrier metadata has no tracked-link entry")?;
                if recorded["state"] != "symlink" || recorded["git_mode"] != "120000" {
                    bail!("carrier metadata recorded tracked-link as {recorded}");
                }
                let payload = carrier.join(
                    recorded["payload"].as_str().context("carrier entry has no payload path")?,
                );
                if fs::read(&payload)? != target {
                    bail!(
                        "carrier payload {} does not carry the link target bytes",
                        payload.display()
                    );
                }
                writeln!(log, "tracked-link digest={expected_digest}")?;
                Ok(())
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn carrier_restores_raw_tracked_state_and_preserves_unrelated_caches() {
        run_logged_test(
            "carrier-raw-state-and-cache-preservation",
            |log| -> Result<()> {
                use std::os::unix::fs::{PermissionsExt, symlink};

                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
                write_file(&root.join("binary.bin"), b"binary-base\0\xff")?;
                write_file(&root.join("deleted.txt"), b"delete-me\n")?;
                write_file(&root.join("mode.sh"), b"#!/bin/sh\nexit 0\n")?;
                write_file(&root.join("shape"), b"committed-file\n")?;
                write_file(&root.join("retained.txt"), b"now-untracked\n")?;
                write_file(&root.join("target-v1"), b"target one\n")?;
                symlink("target-v1", root.join("tracked-link"))?;
                commit_all(log, &root, "raw carrier fixture")?;

                let staged_binary = b"binary-staged\0\x80";
                let raw_binary = b"binary-raw\0\xff\x81";
                write_file(&root.join("binary.bin"), staged_binary)?;
                git(log, &root, &["add", "binary.bin"])?;
                write_file(&root.join("binary.bin"), raw_binary)?;
                fs::remove_file(root.join("deleted.txt"))?;
                let mut executable = fs::metadata(root.join("mode.sh"))?.permissions();
                executable.set_mode(0o755);
                fs::set_permissions(root.join("mode.sh"), executable)?;
                fs::remove_file(root.join("tracked-link"))?;
                symlink("target-v2", root.join("tracked-link"))?;

                write_file(
                    &root.join("new-crate/Cargo.toml"),
                    b"[package]\nname = \"new-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                )?;
                let staged_lib = b"pub const VALUE: &str = \"staged\";\n";
                let raw_lib = b"pub const VALUE: &str = \"raw\";\n";
                write_file(&root.join("new-crate/src/lib.rs"), staged_lib)?;
                git(
                    log,
                    &root,
                    &["add", "new-crate/Cargo.toml", "new-crate/src/lib.rs"],
                )?;
                write_file(&root.join("new-crate/src/lib.rs"), raw_lib)?;

                git(log, &root, &["rm", "--quiet", "shape"])?;
                write_file(&root.join("shape/child.txt"), b"replacement-child\n")?;
                git(log, &root, &["add", "shape/child.txt"])?;
                git(log, &root, &["rm", "--cached", "--quiet", "retained.txt"])?;
                write_file(&root.join("untracked-secret"), b"must-not-cross-boundary")?;

                let plan = capture_layer3_source_plan(&source_plan_recipe()?, &root)?;
                let carrier = temp.path().join("carrier");
                plan.materialize_frozen_checkout_carrier(&carrier)?;
                let checkout = temp.path().join("checkout");
                write_file(&checkout.join("new-crate/src/lib.rs"), b"")?;
                write_file(
                    &checkout.join("target/incremental/cache.bin"),
                    b"cargo-cache\n",
                )?;
                write_file(&checkout.join(".yarn/cache/archive.zip"), b"yarn-cache\n")?;
                materialize_checkout(log, temp.path(), &carrier, &checkout)?;

                if fs::read(checkout.join("binary.bin"))? != raw_binary
                    || git_bytes(&checkout, &["show", ":binary.bin"])? != staged_binary
                {
                    bail!("binary staged/unstaged bytes were not reproduced exactly");
                }
                if checkout.join("deleted.txt").exists()
                    || checkout.join("retained.txt").exists()
                    || checkout.join("untracked-secret").exists()
                {
                    bail!("deleted or untracked source crossed the carrier boundary");
                }
                if fs::metadata(checkout.join("mode.sh"))?.permissions().mode() & 0o111 == 0 {
                    bail!("dirty executable mode was not reproduced");
                }
                if fs::read_link(checkout.join("tracked-link"))? != Path::new("target-v2") {
                    bail!("dirty symlink target was not reproduced");
                }
                if fs::read(checkout.join("new-crate/src/lib.rs"))? != raw_lib
                    || git_bytes(&checkout, &["show", ":new-crate/src/lib.rs"])? != staged_lib
                    || fs::read(checkout.join("shape/child.txt"))? != b"replacement-child\n"
                {
                    bail!(
                        "newly staged source or file-to-directory replacement was not reproduced"
                    );
                }
                if fs::read(checkout.join("target/incremental/cache.bin"))? != b"cargo-cache\n"
                    || fs::read(checkout.join(".yarn/cache/archive.zip"))? != b"yarn-cache\n"
                {
                    bail!("checkout materialization deleted an unrelated dependency cache");
                }
                writeln!(
                    log,
                    "raw_binary_digest={} staged_binary_digest={}",
                    hex::encode(Sha256::digest(raw_binary)),
                    hex::encode(Sha256::digest(staged_binary))
                )?;
                Ok(())
            },
        );
    }

    fn source_plan_recipe() -> Result<Recipe> {
        Recipe::from_str(
            r#"
[recipe]
name = "source-plan-race"
description = "deterministic source-race fixture"
output_image_pattern = "ah-{project}"

[base]
image = "ah-linux-ubuntu-base"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "warmup.sh"
cache_key_inputs = ["deps.lock"]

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
        )
        .map_err(Into::into)
    }

    // POSIX-host only, like `carrier_restores_raw_tracked_state_and_preserves_
    // unrelated_caches` above. This does not exercise the carrier: it executes the
    // production LINUX GUEST script `scripts/dev-vm/stages/agent-harbor-dependency-
    // warmup.sh` directly on the host, under a `BASH_ENV` and a restricted PATH of
    // unix binaries. That script's embedded Python opens with
    // `os.O_DIRECTORY | os.O_NOFOLLOW`, neither of which exists in Windows Python.
    //
    // The alternative -- relaxing that open so a Windows host can run a guest
    // script -- would delete a fail-closed guarantee in the guest for the sake of a
    // host that never runs the guest, so it is not on the table. The warmup
    // verifier's real coverage is on the platform that actually runs it.
    #[cfg(unix)]
    #[test]
    fn dependency_context_manifest_matches_warmup_verifier_and_rejects_tampering() {
        run_logged_test(
            "dependency-context-manifest-warmup-verifier",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                write_file(&root.join("warmup.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
                write_file(&root.join("deps.lock"), b"dependency-v1\n")?;
                write_file(&root.join("source.txt"), b"must-not-enter-warmup\n")?;
                write_file(
                    &root.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                    br#"ah_project_path_is_git_checkout() {
  if [[ "${AH_TEST_REQUIRE_CMP_ABSENT:-0}" == "1" ]]; then
    if command -v cmp >/dev/null 2>&1; then
      echo "FAIL: cmp unexpectedly available in dependency warmup regression" >&2
      exit 91
    fi
    printf 'cmp-absent\n' >>"$AH_TEST_CMP_PROBE_LOG"
  fi
  return 1
}
"#,
                )?;
                commit_all(log, &root, "dependency fixture")?;

                let recipe = Recipe::from_str(
                    r#"
[recipe]
name = "manifest-contract"
description = "verify bounded dependency context"
output_image_pattern = "ah-{project}"

[base]
image = "ah-linux-ubuntu-base"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "warmup.sh"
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

[layer3_source]
strategy = "dependency-first"
share = "workspace"
destination = "/home/agent/project"
warmup_through = "dependency-warmup"

[output]
tags = ["latest"]
"#,
                )?;
                let context = temp.path().join("bounded-context");
                materialize_layer3_dependency_context(&recipe, &root, &context)?;
                if context.join("source.txt").exists() {
                    bail!("undeclared source file entered bounded dependency context");
                }

                let restricted_bin = temp.path().join("no-cmp-bin");
                fs::create_dir_all(&restricted_bin)?;
                // Resolving python3 exists only to symlink it into the
                // restricted bin dir, which is a unix-only construct. Gated with
                // its use so Windows neither trips `-D warnings` on a dead
                // binding nor pays for a pointless subprocess.
                #[cfg(unix)]
                {
                    let python = command(
                        log,
                        temp.path(),
                        "bash",
                        &["-c", "command -v python3"],
                        None,
                    )?;
                    std::os::unix::fs::symlink(&python, restricted_bin.join("python3"))?;
                }
                let bash_env = temp.path().join("restrict-warmup-path.sh");
                write_file(
                    &bash_env,
                    br#"export() {
  case "${1:-}" in
    PATH=*) builtin export "PATH=${AH_TEST_RESTRICTED_PATH:?}" ;;
    *) builtin export "$@" ;;
  esac
}
builtin export "PATH=${AH_TEST_RESTRICTED_PATH:?}"
"#,
                )?;
                let cmp_probe = temp.path().join("cmp-probe.log");
                let restricted_environment = [
                    ("BASH_ENV", bash_env.as_os_str()),
                    ("AH_TEST_RESTRICTED_PATH", restricted_bin.as_os_str()),
                    ("AH_TEST_CMP_PROBE_LOG", cmp_probe.as_os_str()),
                    ("AH_TEST_REQUIRE_CMP_ABSENT", std::ffi::OsStr::new("1")),
                ];

                let warmup = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh");
                let positive = temp.path().join("positive");
                command(
                    log,
                    temp.path(),
                    "cp",
                    &[
                        "-R",
                        context.to_str().context("bounded context path UTF-8")?,
                        positive.to_str().context("positive path UTF-8")?,
                    ],
                    None,
                )?;
                let output = run_dependency_warmup_verifier_with_environment(
                    log,
                    &warmup,
                    &context,
                    &positive,
                    &restricted_environment,
                )?;
                if !output.status.success() {
                    bail!(
                        "equal Rust materializer manifests failed without cmp: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                if !positive.join(".ah-layer3-dependencies-primed").is_file() {
                    bail!("verified warmup did not publish the dependency-ready marker");
                }

                let mismatched = temp.path().join("mismatched-manifest");
                command(
                    log,
                    temp.path(),
                    "cp",
                    &[
                        "-R",
                        context.to_str().context("bounded context path UTF-8")?,
                        mismatched.to_str().context("mismatched path UTF-8")?,
                    ],
                    None,
                )?;
                let mismatched_manifest = mismatched.join(".ah-layer3-dependency-context.json");
                let mut manifest_bytes = fs::read(&mismatched_manifest)?;
                manifest_bytes.extend_from_slice(b"\n");
                write_file(&mismatched_manifest, &manifest_bytes)?;
                let output = run_dependency_warmup_verifier_with_environment(
                    log,
                    &warmup,
                    &context,
                    &mismatched,
                    &restricted_environment,
                )?;
                if output.status.code() != Some(2)
                    || !String::from_utf8_lossy(&output.stderr)
                        .contains("copied manifest does not match its mounted source")
                {
                    bail!(
                        "byte-mismatched manifests did not fail with status 2 without cmp: status={} stderr={}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                if fs::read_to_string(&cmp_probe)? != "cmp-absent\ncmp-absent\n" {
                    bail!("warmup did not validate both manifest cases with cmp absent");
                }

                let tampered = temp.path().join("tampered");
                command(
                    log,
                    temp.path(),
                    "cp",
                    &[
                        "-R",
                        context.to_str().context("bounded context path UTF-8")?,
                        tampered.to_str().context("tampered path UTF-8")?,
                    ],
                    None,
                )?;
                write_file(&tampered.join("deps.lock"), b"dependency-tampered\n")?;
                let output = run_dependency_warmup_verifier(log, &warmup, &context, &tampered)?;
                if output.status.success()
                    || !String::from_utf8_lossy(&output.stderr)
                        .contains("bounded dependency context manifest verification failed")
                {
                    bail!(
                        "tampered dependency context was accepted: status={} stderr={}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    );
                }

                let extra = temp.path().join("extra");
                command(
                    log,
                    temp.path(),
                    "cp",
                    &[
                        "-R",
                        context.to_str().context("bounded context path UTF-8")?,
                        extra.to_str().context("extra path UTF-8")?,
                    ],
                    None,
                )?;
                write_file(&extra.join("undeclared.txt"), b"must fail closed\n")?;
                let output = run_dependency_warmup_verifier(log, &warmup, &context, &extra)?;
                if output.status.success()
                    || !String::from_utf8_lossy(&output.stderr)
                        .contains("bounded dependency context manifest verification failed")
                {
                    bail!(
                        "dependency context with an extra file was accepted: status={} stderr={}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    );
                }

                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;

                    let wrong_mode = temp.path().join("wrong-mode");
                    command(
                        log,
                        temp.path(),
                        "cp",
                        &[
                            "-R",
                            context.to_str().context("bounded context path UTF-8")?,
                            wrong_mode.to_str().context("wrong-mode path UTF-8")?,
                        ],
                        None,
                    )?;
                    let mut permissions = fs::metadata(wrong_mode.join("deps.lock"))?.permissions();
                    permissions.set_mode(0o755);
                    fs::set_permissions(wrong_mode.join("deps.lock"), permissions)?;
                    let output =
                        run_dependency_warmup_verifier(log, &warmup, &context, &wrong_mode)?;
                    if output.status.success()
                        || !String::from_utf8_lossy(&output.stderr)
                            .contains("bounded dependency context manifest verification failed")
                    {
                        bail!(
                            "dependency context with a tampered executable mode was accepted: status={} stderr={}",
                            output.status,
                            String::from_utf8_lossy(&output.stderr)
                        );
                    }
                }
                Ok(())
            },
        );
    }

    // POSIX-host only, for the same reason as
    // `dependency_context_manifest_matches_warmup_verifier_and_rejects_tampering`
    // above: it runs the Linux guest warmup script on the host.
    #[cfg(unix)]
    #[test]
    fn dependency_warmup_cleans_failed_placeholders_before_raw_checkout_materialization() {
        run_logged_test(
            "dependency-warmup-placeholder-cleanup",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let root = temp.path().join("source");
                init_repo(log, &root, "sha1")?;
                let production_warmup = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh");
                write_file(
                    &root.join("scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"),
                    &fs::read(&production_warmup)?,
                )?;
                write_file(&root.join("finalize.sh"), b"#!/bin/sh\n")?;
                write_file(
                    &root.join("Cargo.toml"),
                    b"[workspace]\nresolver = \"2\"\nmembers = [\"new-crate\"]\n",
                )?;
                write_file(&root.join("Cargo.lock"), b"version = 4\n")?;
                let attempt_marker = temp.path().join("cargo-attempted");
                let common = format!(
                    r#"ah_project_path_is_git_checkout() {{ return 1; }}
cargo() {{
  test "$1" = fetch
  test "$2" = --locked
  test -f "$PWD/new-crate/src/lib.rs"
  test ! -s "$PWD/new-crate/src/lib.rs"
  mkdir -p "$PWD/target"
  printf 'retained-cache\n' >"$PWD/target/warmup-cache"
  if test ! -e '{}'; then
    : >'{}'
    return 41
  fi
}}
"#,
                    attempt_marker.display(),
                    attempt_marker.display()
                );
                write_file(
                    &root.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                    common.as_bytes(),
                )?;
                commit_all(log, &root, "dependency warmup baseline")?;

                write_file(
                    &root.join("new-crate/Cargo.toml"),
                    b"[package]\nname = \"new-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                )?;
                let staged_source = b"pub const VALUE: &str = \"staged\";\n";
                let raw_source = b"pub const VALUE: &str = \"raw\";\n";
                write_file(&root.join("new-crate/src/lib.rs"), staged_source)?;
                git(
                    log,
                    &root,
                    &["add", "new-crate/Cargo.toml", "new-crate/src/lib.rs"],
                )?;
                write_file(&root.join("new-crate/src/lib.rs"), raw_source)?;

                let recipe = Recipe::from_str(
                    r#"
[recipe]
name = "warmup-cleanup"
description = "Cargo placeholder cleanup fixture"
output_image_pattern = "ah-{project}"

[base]
image = "ah-linux-ubuntu-base"
family = "linux-ubuntu-24.04"

[[stage]]
name = "dependency-warmup"
script = "scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"
cache_key_inputs = [
  "Cargo.toml",
  "Cargo.lock",
  "**/Cargo.toml",
  "scripts/dev-vm/stages/agent-harbor-project-common.sh",
]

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
                let plan = capture_layer3_source_plan(&recipe, &root)?;
                let context = temp.path().join("bounded-context");
                materialize_layer3_dependency_context_from_plan(&plan, &context)?;
                if context.join("new-crate/src/lib.rs").exists() {
                    bail!("dependency context leaked newly staged Rust source");
                }

                let failed_project = temp.path().join("failed-project");
                command(
                    log,
                    temp.path(),
                    "cp",
                    &[
                        "-R",
                        context.to_str().context("bounded context path UTF-8")?,
                        failed_project.to_str().context("failed project path UTF-8")?,
                    ],
                    None,
                )?;
                let failed = run_dependency_warmup_verifier(
                    log,
                    &production_warmup,
                    &context,
                    &failed_project,
                )?;
                if failed.status.code() != Some(41) {
                    bail!(
                        "injected Cargo failure returned {} instead of 41: {}",
                        failed.status,
                        String::from_utf8_lossy(&failed.stderr)
                    );
                }
                if failed_project.join("new-crate/src/lib.rs").exists() {
                    bail!("failed warmup left its Cargo target placeholder behind");
                }
                if fs::read(failed_project.join("target/warmup-cache"))? != b"retained-cache\n" {
                    bail!("placeholder trap deleted unrelated Cargo cache data");
                }

                let successful_project = temp.path().join("successful-project");
                command(
                    log,
                    temp.path(),
                    "cp",
                    &[
                        "-R",
                        context.to_str().context("bounded context path UTF-8")?,
                        successful_project.to_str().context("successful project path UTF-8")?,
                    ],
                    None,
                )?;
                let successful = run_dependency_warmup_verifier(
                    log,
                    &production_warmup,
                    &context,
                    &successful_project,
                )?;
                if !successful.status.success() {
                    bail!(
                        "warmup retry failed: {}",
                        String::from_utf8_lossy(&successful.stderr)
                    );
                }
                if successful_project.join("new-crate/src/lib.rs").exists() {
                    bail!("successful warmup left its Cargo target placeholder behind");
                }

                // Recreate the historical collision explicitly: the raw
                // carrier must replace the exact tracked path while retaining
                // the cache produced by the warmup.
                write_file(&successful_project.join("new-crate/src/lib.rs"), b"")?;
                let carrier = temp.path().join("carrier");
                plan.materialize_frozen_checkout_carrier(&carrier)?;
                materialize_checkout(log, temp.path(), &carrier, &successful_project)?;
                if fs::read(successful_project.join("new-crate/src/lib.rs"))? != raw_source
                    || git_bytes(&successful_project, &["show", ":new-crate/src/lib.rs"])?
                        != staged_source
                {
                    bail!("raw carrier did not replace a newly staged Cargo source collision");
                }
                if fs::read(successful_project.join("target/warmup-cache"))? != b"retained-cache\n"
                {
                    bail!("checkout materialization deleted the warmed Cargo cache");
                }
                Ok(())
            },
        );
    }

    // Both helpers exist only for the two `#[cfg(unix)]` warmup-verifier tests
    // above -- they run the Linux guest script on the host -- so they carry the
    // same gate. Without it they are dead code on Windows, and `prek` runs clippy
    // with `-D warnings`.
    #[cfg(unix)]
    fn run_dependency_warmup_verifier(
        log: &mut File,
        warmup: &Path,
        source_root: &Path,
        project_root: &Path,
    ) -> Result<std::process::Output> {
        run_dependency_warmup_verifier_with_environment(log, warmup, source_root, project_root, &[])
    }

    #[cfg(unix)]
    fn run_dependency_warmup_verifier_with_environment(
        log: &mut File,
        warmup: &Path,
        source_root: &Path,
        project_root: &Path,
        environment: &[(&str, &std::ffi::OsStr)],
    ) -> Result<std::process::Output> {
        writeln!(
            log,
            "warmup source_root={} project_root={} environment={environment:?}",
            source_root.display(),
            project_root.display()
        )?;
        let output = Command::new("bash")
            .arg(warmup)
            .env("AH_PROJECT_SOURCE_ROOT", source_root)
            .env("AH_PROJECT_BUILD_ROOT", project_root)
            .env("AH_BASE_FLAVOR", "ubuntu")
            .envs(environment.iter().copied())
            .reliable_output()
            .context("run dependency warmup verifier")?;
        writeln!(
            log,
            "warmup status={} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )?;
        Ok(output)
    }

    #[test]
    fn carrier_rejects_nested_and_staged_submodule_gitlinks() {
        run_logged_test(
            "carrier-rejects-unrepresentable-gitlinks",
            |log| -> Result<()> {
                let temp = tempfile::tempdir()?;
                let nested_source = temp.path().join("nested-source");
                init_repo(log, &nested_source, "sha1")?;
                write_file(&nested_source.join("nested.txt"), b"nested\n")?;
                commit_all(log, &nested_source, "nested")?;

                let direct_source = temp.path().join("direct-source");
                init_repo(log, &direct_source, "sha1")?;
                write_file(&direct_source.join("direct.txt"), b"direct\n")?;
                add_direct_submodule(log, &direct_source, &nested_source, "nested")?;
                commit_all(log, &direct_source, "direct with nested")?;

                let nested_root = temp.path().join("nested-root");
                init_repo(log, &nested_root, "sha1")?;
                add_direct_submodule(log, &nested_root, &direct_source, "platform")?;
                commit_all(log, &nested_root, "root with direct")?;
                let error = plan_layer3_checkout_seed(&nested_root)
                    .expect_err("nested submodule carrier must fail closed");
                writeln!(log, "nested_error={error:#}")?;
                if !format!("{error:#}").contains("direct submodules only") {
                    bail!("nested submodule error was not explicit: {error:#}");
                }

                let staged_sub_source = temp.path().join("staged-sub-source");
                init_repo(log, &staged_sub_source, "sha1")?;
                write_file(&staged_sub_source.join("platform.txt"), b"v1\n")?;
                commit_all(log, &staged_sub_source, "v1")?;
                let staged_root = temp.path().join("staged-root");
                init_repo(log, &staged_root, "sha1")?;
                add_direct_submodule(log, &staged_root, &staged_sub_source, "platform")?;
                commit_all(log, &staged_root, "root v1")?;
                write_file(&staged_root.join("platform/platform.txt"), b"v2\n")?;
                commit_all(log, &staged_root.join("platform"), "v2")?;
                git(log, &staged_root, &["add", "platform"])?;
                let error = plan_layer3_checkout_seed(&staged_root)
                    .expect_err("staged gitlink carrier must fail closed");
                writeln!(log, "staged_error={error:#}")?;
                if !format!("{error:#}").contains("staged submodule gitlink changes") {
                    bail!("staged gitlink error was not explicit: {error:#}");
                }
                Ok(())
            },
        );
    }
}
