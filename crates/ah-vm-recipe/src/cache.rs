// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cache-key composition + local cache index.
//!
//! Implements the algorithm in
//! [`specs/Public/Project-VM-Recipes.md §"Cache key composition"`](https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Project-VM-Recipes.md).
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

use fs2::FileExt;
use sha2::{Digest, Sha256};

use crate::expr::{Context, Expr};
use crate::schema::{HostFileCacheKeyMode, Recipe, Stage};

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
    inputs.recipe.validate().map_err(|e| anyhow::anyhow!("invalid recipe: {e}"))?;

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

    let mut running = prefix()?;
    let mut keys: Vec<(usize, CacheKey)> = Vec::new();
    let stages = scoped_stages(inputs.recipe, scope);
    for (idx, stage) in stages.iter().enumerate() {
        if !stage_survives_only_if(stage, inputs.expr_context)? {
            continue;
        }
        hash_stage(&mut running, stage, inputs.recipe_root)?;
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
        let blob = match hf.cache_key {
            HostFileCacheKeyMode::Content => {
                match resolve_host_file_source(&hf.source, recipe_root) {
                    Some(resolved) => match fs::read(&resolved) {
                        Ok(bytes) => sha256_hex(&bytes),
                        Err(_) => "<unreadable>".to_string(),
                    },
                    None => "<unresolved>".to_string(),
                }
            }
            HostFileCacheKeyMode::Metadata => "<metadata-only>".to_string(),
        };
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

/// Expand `${VAR}` and `~` in a host-file source path, resolving
/// relative paths against the recipe root. This mirrors the build
/// materialization path so cache keys are stable for logically
/// identical recipes invoked through relative or absolute recipe paths.
fn resolve_host_file_source(src: &str, recipe_root: &Path) -> Option<PathBuf> {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // find closing '}'
            if let Some(end_rel) = src[i + 2..].find('}') {
                let var = &src[i + 2..i + 2 + end_rel];
                if let Ok(val) = std::env::var(var) {
                    out.push_str(&val);
                    i = i + 2 + end_rel + 1;
                    continue;
                } else {
                    // Unresolved env var — short-circuit to None.
                    return None;
                }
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
    let path = PathBuf::from(out);
    if path.is_relative() {
        Some(recipe_root.join(path))
    } else {
        Some(path)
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
    use std::io::Write;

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
}
