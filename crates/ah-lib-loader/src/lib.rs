// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loader for the ah-lib standard library.
//!
//! The ah-lib directory contains runtime assets that Agent Harbor provides to
//! agents: review agent prompts, skill files, agent system prompts, and
//! workflow commands.
//!
//! Resolution order:
//! 1. **Overlay directory** (`--ah-lib-overlay`): checked first; files here
//!    take precedence over the base.
//! 2. **Base directory**: an explicit `--ah-lib` is a full replacement. When
//!    no explicit base is supplied, packaged binaries discover the ah-lib that
//!    ships with their runtime through `AH_LIB_DIR`, `AH_RUNTIME_ROOT`, or a
//!    supported executable-relative distribution layout.
//! 3. **Embedded assets** (compiled in via `rust-embed`): the final fallback
//!    when no external base is configured or discovered.

use rust_embed::Embed;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod shipped;

// `struct EmbeddedAhLib`: the `rust-embed` declaration of the embedded ah-lib
// assets, restricted to the shipped set. `build.rs` generates it from
// `src/shipped.rs`, the same list it derives cargo's change tracking from.
include!(concat!(env!("OUT_DIR"), "/embedded_ah_lib.rs"));

const AH_LIB_DIR_ENV: &str = "AH_LIB_DIR";
const AH_RUNTIME_ROOT_ENV: &str = "AH_RUNTIME_ROOT";

/// Find a shipped ah-lib under a package or activation runtime root.
///
/// The candidates cover the layouts documented in `specs/Packaging.md`:
/// unified/native packages, portable tarballs, and macOS application bundles.
fn ah_lib_under_runtime_root(runtime_root: &Path) -> Option<PathBuf> {
    [
        runtime_root.join("share/agent-harbor/ah-lib"),
        runtime_root.join("share/ah-lib"),
        runtime_root.join("Contents/Resources/ah-lib"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_dir())
}

/// Discover a packaged ah-lib without relying on an operating-system-specific
/// installation prefix.
///
/// Stable package launchers set `AH_RUNTIME_ROOT`. Executable-relative lookup
/// keeps directly extracted portable tarballs and the CLI inside a macOS app
/// bundle usable even when no launcher is involved.
fn discover_packaged_ah_lib(
    runtime_root: Option<&Path>,
    current_executable: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = runtime_root.and_then(ah_lib_under_runtime_root) {
        return Some(path);
    }

    let bin_dir = current_executable?.parent()?;
    let install_root = bin_dir.parent()?;
    ah_lib_under_runtime_root(install_root)
        // macOS stores the CLI in Contents/Resources/cli and ah-lib beside it.
        .or_else(|| {
            let candidate = install_root.join("ah-lib");
            candidate.is_dir().then_some(candidate)
        })
}

fn packaged_ah_lib_from_environment() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(AH_LIB_DIR_ENV).filter(|path| !path.is_empty()) {
        // AH_LIB_DIR is an explicit launcher/operator contract. Preserve the
        // configured path even when it is missing so failures identify package
        // corruption instead of silently selecting a different library.
        return Some(PathBuf::from(path));
    }

    let runtime_root = std::env::var_os(AH_RUNTIME_ROOT_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let current_executable = std::env::current_exe().ok();
    discover_packaged_ah_lib(runtime_root.as_deref(), current_executable.as_deref())
}

/// Errors returned by the ah-lib loader.
#[derive(Debug, thiserror::Error)]
pub enum AhLibError {
    #[error(
        "asset not found: {category}/{name}{base_hint}",
        base_hint = base_path
            .as_ref()
            .map(|path| format!(" in ah-lib base {}", path.display()))
            .unwrap_or_default()
    )]
    NotFound {
        category: String,
        name: String,
        /// External base selected for this lookup, if any. Retaining it in the
        /// diagnostic makes a broken packaged `AH_LIB_DIR` distinguishable
        /// from an unavailable embedded asset.
        base_path: Option<PathBuf>,
    },

    #[error("failed to read asset {path}: {source}")]
    ReadError {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// The ah-lib loader.
///
/// Resolves assets by checking (in order): overlay directory, base directory,
/// then embedded assets.
#[derive(Debug, Clone)]
pub struct AhLib {
    /// Full replacement for the built-in ah-lib (`--ah-lib`).
    base_path: Option<PathBuf>,
    /// Overlay on top of the base/embedded ah-lib (`--ah-lib-overlay`).
    overlay_path: Option<PathBuf>,
}

impl AhLib {
    /// Create a new loader using only embedded assets.
    pub fn embedded() -> Self {
        Self {
            base_path: None,
            overlay_path: None,
        }
    }

    /// Create a new loader with optional base and overlay paths.
    ///
    /// An explicit base remains a full replacement and takes precedence over
    /// packaged-library discovery. Without one, the loader uses the ah-lib
    /// shipped with the active runtime when available, then embedded assets.
    pub fn new(base_path: Option<PathBuf>, overlay_path: Option<PathBuf>) -> Self {
        let explicit_base = base_path.is_some();
        let lib = Self::new_quiet(base_path, overlay_path);
        if let Some(ref p) = lib.base_path {
            let source = if explicit_base { "custom" } else { "packaged" };
            tracing::info!(path = %p.display(), source, "Using ah-lib base path");
        }
        if let Some(ref p) = lib.overlay_path {
            tracing::info!(path = %p.display(), "Using ah-lib overlay path");
        }
        lib
    }

    /// [`Self::new`] without announcing the chosen paths: for the lookups
    /// every command makes in passing (the built-in Extensions each
    /// configuration resolution reads), which must not repeat the
    /// announcement on every invocation.
    pub fn new_quiet(base_path: Option<PathBuf>, overlay_path: Option<PathBuf>) -> Self {
        Self {
            base_path: base_path.or_else(packaged_ah_lib_from_environment),
            overlay_path,
        }
    }

    /// The configured base directory (`--ah-lib`), if any.
    ///
    /// Exposed so out-of-process consumers of ah-lib assets — the workflow
    /// loop scripts launched by `ah exec` — can be pointed at the same tree
    /// this loader resolves against instead of guessing from the working
    /// directory.
    pub fn base_path(&self) -> Option<&Path> {
        self.base_path.as_deref()
    }

    /// The configured overlay directory (`--ah-lib-overlay`), if any.
    pub fn overlay_path(&self) -> Option<&Path> {
        self.overlay_path.as_deref()
    }

    /// Return a loader that uses `overlay_path` only when this loader does not
    /// already have an explicit overlay and the path exists.
    ///
    /// This supports project-local ah-lib conventions without letting them
    /// override a CLI/config-specified `--ah-lib-overlay`.
    pub fn with_default_overlay_if_exists(&self, overlay_path: impl AsRef<Path>) -> Self {
        if self.overlay_path.is_some() {
            return self.clone();
        }

        let overlay_path = overlay_path.as_ref();
        if !overlay_path.exists() {
            return self.clone();
        }

        Self::new(self.base_path.clone(), Some(overlay_path.to_path_buf()))
    }

    /// Load a review agent prompt by name.
    ///
    /// The name should match the filename stem (e.g. `"Security-Reviewer"`
    /// loads `review-agents/Security-Reviewer.md`).
    pub fn review_agent(&self, name: &str) -> Result<String, AhLibError> {
        self.load("review-agents", &format!("{name}.md"))
    }

    /// Load the shared review harness.
    pub fn review_harness(&self) -> Result<String, AhLibError> {
        self.load("review-agents", "Shared-Review-Harness.md")
    }

    /// Load the review agents overview.
    pub fn review_agents_overview(&self) -> Result<String, AhLibError> {
        self.load("review-agents", "Code-Review-Agents-Overview.md")
    }

    /// Load a review prompt fragment by name.
    ///
    /// Fragments are optional prompt sections stored under
    /// `review-agents/fragments/`. The name should match the filename stem
    /// (e.g. `"Project-Instructions"` loads
    /// `review-agents/fragments/Project-Instructions.md`).
    pub fn review_fragment(&self, name: &str) -> Result<String, AhLibError> {
        self.load("review-agents/fragments", &format!("{name}.md"))
    }

    /// Load a skill file by name.
    ///
    /// The name should match the filename stem (e.g. `"Desktop-Automation"`
    /// loads `skills/Desktop-Automation.md`).
    pub fn skill(&self, name: &str) -> Result<String, AhLibError> {
        self.load("skills", &format!("{name}.md"))
    }

    /// Load an agent system prompt by name.
    ///
    /// The name should match the filename stem (e.g. `"Implementation-Agent"`
    /// loads `agents/Implementation-Agent.md`).
    pub fn agent_prompt(&self, name: &str) -> Result<String, AhLibError> {
        self.load("agents", &format!("{name}.md"))
    }

    /// Load a role's system prompt at one tier.
    ///
    /// `role` is the role name as `[prompts.roles.<role>]` spells it
    /// (`implementation`, `reviewer`, …) and `tier` is `"lite"` or `"full"`,
    /// so this resolves `roles/<role>/<tier>-prompt.md` — the paths
    /// `specs/Configuration.md` § "`[prompts]` Section" writes as
    /// `ah-lib://roles/<role>/<tier>-prompt.md` — through the same
    /// overlay → base → embedded chain as every other asset. A project that
    /// drops its own `roles/reviewer/full-prompt.md` into an overlay therefore
    /// replaces the built-in one without touching configuration.
    pub fn role_prompt(&self, role: &str, tier: &str) -> Result<String, AhLibError> {
        self.load(&format!("roles/{role}"), &format!("{tier}-prompt.md"))
    }

    /// Load a workflow command by name.
    ///
    /// The name should match the filename (e.g. `"front-end-task"`
    /// loads `workflows/front-end-task`).
    pub fn workflow(&self, name: &str) -> Result<String, AhLibError> {
        self.load("workflows", name)
    }

    /// Load a Manager Agent per-situation prompt template by name.
    ///
    /// The name should match the filename stem (e.g. `"Heartbeat-Decision"`
    /// loads `agents/manager/Heartbeat-Decision.md`). These are the overridable
    /// "textual function" templates specified by
    /// `specs/Manager-Agent-Invocations.md`.
    pub fn manager_template(&self, name: &str) -> Result<String, AhLibError> {
        self.load("agents/manager", &format!("{name}.md"))
    }

    /// Load an arbitrary asset from `{category}/{filename}` through the same
    /// overlay → base → embedded resolution as the typed helpers above.
    ///
    /// Prefer a typed helper (e.g. [`Self::manager_template`]) where one
    /// exists; this escape hatch exists for callers that compute the category
    /// dynamically.
    pub fn load_category_asset(
        &self,
        category: &str,
        filename: &str,
    ) -> Result<String, AhLibError> {
        self.load(category, filename)
    }

    /// List all available assets in a category.
    ///
    /// Returns filename stems (without extensions) for categories that use
    /// `.md` files, or full filenames for workflows.
    pub fn list_category(&self, category: &str) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();

        // Collect from embedded assets
        for path in EmbeddedAhLib::iter() {
            if let Some(rest) = path.strip_prefix(&format!("{category}/")) {
                names.insert(rest.to_string());
            }
        }

        // Collect from base directory (replaces embedded if set)
        if let Some(ref base) = self.base_path {
            // When a base path is set, it replaces embedded — clear and re-read
            names.clear();
            if let Ok(entries) = std::fs::read_dir(base.join(category)) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        names.insert(name.to_string());
                    }
                }
            }
        }

        // Add from overlay (additive on top of base/embedded)
        if let Some(ref overlay) = self.overlay_path {
            if let Ok(entries) = std::fs::read_dir(overlay.join(category)) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        names.insert(name.to_string());
                    }
                }
            }
        }

        names.into_iter().collect()
    }

    /// Load an asset from `{category}/{filename}`.
    fn load(&self, category: &str, filename: &str) -> Result<String, AhLibError> {
        let relative = format!("{category}/{filename}");
        self.load_path(&relative)
    }

    /// Load an asset by its full crate-relative path (e.g.
    /// `review-agents/Security-Reviewer.md`) through the same overlay → base →
    /// embedded resolution as the typed helpers.
    ///
    /// This is the entry point the CFG7 file-reference resolver uses for the
    /// `ah-lib://<path>` scheme (Configuration.md §"File references and virtual
    /// files"): a config value naming an ah-lib asset resolves through exactly
    /// this overlay chain, so an overlay or base override wins over the embedded
    /// default identically to the typed helpers. On a `NotFound` the caller
    /// keeps its own fail-open/closed behavior.
    ///
    /// The `{category}` reported on [`AhLibError::NotFound`] is the parent path
    /// (everything before the last `/`), and `{name}` the final component.
    pub fn load_path(&self, relative: &str) -> Result<String, AhLibError> {
        match self.layers(relative).next() {
            Some(layer) => layer.text,
            None => Err(self.not_found(relative)),
        }
    }

    /// Every copy of the asset `relative` along the chain, highest precedence
    /// first: the overlay's, then the base's, or the embedded one when no base
    /// is configured (a base replaces the embedded assets, so it is never
    /// followed by them). A tier without the file contributes nothing, so the
    /// result is empty when no tier has it.
    ///
    /// [`Self::load_path`] is the first element of this list. Readers that
    /// must be able to refuse one copy and fall back to the next — the
    /// world-data loader, which refuses a schema version it does not read
    /// (`specs/ah-lib/ah-lib-overview.md` § 5) — walk the whole list instead,
    /// followed by [`Self::embedded_layer`] when the list does not end there.
    pub fn load_path_layers(&self, relative: &str) -> Vec<AssetLayer> {
        self.layers(relative).collect()
    }

    /// The chain walk behind [`Self::load_path`] and
    /// [`Self::load_path_layers`]. Lazy, so `load_path` reads only the copy it
    /// returns and never the lower tiers' copies.
    fn layers<'a>(&'a self, relative: &'a str) -> impl Iterator<Item = AssetLayer> + 'a {
        let on_disk = [
            (AssetTier::Overlay, self.overlay_path.as_ref()),
            (AssetTier::Base, self.base_path.as_ref()),
        ]
        .into_iter()
        .filter_map(move |(tier, root)| {
            let path = root?.join(relative);
            if !path.exists() {
                return None;
            }
            tracing::debug!(path = %path.display(), tier = tier.label(), "Loading ah-lib asset");
            let text = std::fs::read_to_string(&path).map_err(|source| AhLibError::ReadError {
                path: path.clone(),
                source,
            });
            Some(AssetLayer {
                tier,
                path: Some(path),
                text,
            })
        });
        // A base replaces the embedded assets: they end the chain only
        // without one. `once_with` defers the copy out of the binary until
        // the walk gets that far.
        let embedded = std::iter::once_with(move || {
            if self.base_path.is_none() {
                Self::embedded_layer(relative)
            } else {
                None
            }
        })
        .flatten();
        on_disk.chain(embedded)
    }

    /// The copy of the asset `relative` compiled into this binary, whatever
    /// base is configured; `None` when the binary embeds no such file.
    ///
    /// [`Self::load_path_layers`] ends at this copy only when no base is
    /// configured. The world-data loader also falls back to it under a base:
    /// the embedded copy is the one file guaranteed to carry a schema version
    /// this build reads (`specs/ah-lib/ah-lib-overview.md` § 5, "ending at
    /// the copy embedded in the release").
    pub fn embedded_layer(relative: &str) -> Option<AssetLayer> {
        let file = EmbeddedAhLib::get(relative)?;
        tracing::debug!(asset = %relative, "Loading from embedded assets");
        let text =
            String::from_utf8(file.data.to_vec()).map_err(|_| not_found_error(relative, None));
        Some(AssetLayer {
            tier: AssetTier::Embedded,
            path: None,
            text,
        })
    }

    /// The [`AhLibError::NotFound`] for `relative` under this chain's base.
    fn not_found(&self, relative: &str) -> AhLibError {
        not_found_error(relative, self.base_path.clone())
    }
}

/// [`AhLibError::NotFound`] for the asset path `relative`: `{category}` is the
/// parent path (everything before the last `/`), `{name}` the final component.
fn not_found_error(relative: &str, base_path: Option<PathBuf>) -> AhLibError {
    let (category, filename) = relative.rsplit_once('/').unwrap_or(("", relative));
    AhLibError::NotFound {
        category: category.to_string(),
        name: filename.to_string(),
        base_path,
    }
}

/// One tier's copy of a file asset, as [`AhLib::load_path_layers`] found it.
#[derive(Debug)]
pub struct AssetLayer {
    /// The tier the copy is in.
    pub tier: AssetTier,
    /// The file on disk; `None` for the embedded copy.
    pub path: Option<PathBuf>,
    /// Its text, or why it could not be read.
    pub text: Result<String, AhLibError>,
}

impl AssetLayer {
    /// Where the copy is, for diagnostics: the file's path, or
    /// `embedded ah-lib`.
    pub fn location(&self) -> String {
        match &self.path {
            Some(path) => path.display().to_string(),
            None => "embedded ah-lib".to_string(),
        }
    }
}

/// Which tier of the overlay chain a directory of assets resolved from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetTier {
    /// The overlay directory (`--ah-lib-overlay`, `ah-lib.overlay-path`).
    Overlay,
    /// The base directory (`--ah-lib`, `ah-lib.path`, or a packaged ah-lib).
    Base,
    /// The assets compiled into the binary.
    Embedded,
}

impl AssetTier {
    /// A short label for diagnostics (`overlay`, `base`, `embedded`).
    pub fn label(self) -> &'static str {
        match self {
            AssetTier::Overlay => "overlay",
            AssetTier::Base => "base",
            AssetTier::Embedded => "embedded",
        }
    }
}

/// A directory of ah-lib assets as the overlay chain resolved it.
#[derive(Debug, Clone)]
pub enum AssetDir {
    /// A directory on disk (the overlay's or the base's).
    Filesystem {
        /// The tier it came from.
        tier: AssetTier,
        /// The directory.
        path: PathBuf,
    },
    /// Files compiled into the binary: each file's path relative to the
    /// directory (POSIX `/` separators) and its bytes, sorted by path.
    Embedded(Vec<(String, Vec<u8>)>),
}

impl AssetDir {
    /// The tier this directory resolved from.
    pub fn tier(&self) -> AssetTier {
        match self {
            AssetDir::Filesystem { tier, .. } => *tier,
            AssetDir::Embedded(_) => AssetTier::Embedded,
        }
    }
}

impl AhLib {
    /// The immediate subdirectory names of `category` across the chain: the
    /// overlay's added to the base's, or to the embedded assets' when no base
    /// is configured (a base replaces the embedded assets, as for files).
    ///
    /// Used for asset kinds that are directories rather than files — the
    /// built-in Extensions under `extensions/<name>/`.
    pub fn list_subdirs(&self, category: &str) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        let read_dirs = |root: &Path, names: &mut std::collections::BTreeSet<String>| {
            if let Ok(entries) = std::fs::read_dir(root.join(category)) {
                for entry in entries.flatten() {
                    let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    if let (true, Some(name)) = (is_dir, entry.file_name().to_str()) {
                        names.insert(name.to_string());
                    }
                }
            }
        };
        match &self.base_path {
            Some(base) => read_dirs(base, &mut names),
            None => {
                let prefix = format!("{category}/");
                for path in EmbeddedAhLib::iter() {
                    if let Some((name, _)) =
                        path.strip_prefix(&prefix).and_then(|rest| rest.split_once('/'))
                    {
                        names.insert(name.to_string());
                    }
                }
            }
        }
        if let Some(overlay) = &self.overlay_path {
            read_dirs(overlay, &mut names);
        }
        names.into_iter().collect()
    }

    /// Resolve the directory `relative_dir` (for example
    /// `extensions/figma-wireframing`) through the chain **as a whole**: the
    /// overlay's directory when it exists, else the base's, else — only when
    /// no base is configured — the embedded files under it. Unlike single
    /// files, a directory is never assembled from several tiers: an asset that
    /// is a directory (an Extension's manifest and payload) is replaced whole,
    /// so one tier's manifest never describes another tier's payload.
    ///
    /// `None` when no tier has it.
    pub fn resolve_dir(&self, relative_dir: &str) -> Option<AssetDir> {
        let relative_dir = relative_dir.trim_end_matches('/');
        if let Some(overlay) = &self.overlay_path {
            let path = overlay.join(relative_dir);
            if path.is_dir() {
                return Some(AssetDir::Filesystem {
                    tier: AssetTier::Overlay,
                    path,
                });
            }
        }
        if let Some(base) = &self.base_path {
            let path = base.join(relative_dir);
            return path.is_dir().then_some(AssetDir::Filesystem {
                tier: AssetTier::Base,
                path,
            });
        }
        let prefix = format!("{relative_dir}/");
        let mut files: Vec<(String, Vec<u8>)> = EmbeddedAhLib::iter()
            .filter_map(|path| {
                let rest = path.strip_prefix(&prefix)?.to_string();
                let file = EmbeddedAhLib::get(&path)?;
                Some((rest, file.data.to_vec()))
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        (!files.is_empty()).then_some(AssetDir::Embedded(files))
    }
}

impl Default for AhLib {
    fn default() -> Self {
        Self::embedded()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = PathBuf::from("../../target/test-logs/ah-lib-loader");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    fn log_failure_hint(path: &Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    #[test]
    fn test_embedded_loads_review_agent() {
        let ah_lib = AhLib::embedded();
        let result = ah_lib.review_agent("Security-Reviewer");
        assert!(result.is_ok(), "Should load embedded Security-Reviewer");
        assert!(result.unwrap().contains("Security"));
    }

    #[test]
    fn test_embedded_review_harness_frames_security_as_defensive() {
        let ah_lib = AhLib::embedded();
        let harness = ah_lib.review_harness().expect("embedded review harness");
        assert!(harness.contains("Defensive security work only"));
        assert!(harness.contains("authorized defensive assessment"));
        assert!(harness.contains("mock services, fixtures, or local harnesses"));
        assert!(harness.contains("vulnerable or unauthorized code path is blocked"));
    }

    #[test]
    fn test_embedded_loads_skill() {
        let ah_lib = AhLib::embedded();
        let result = ah_lib.skill("Desktop-Automation");
        assert!(result.is_ok(), "Should load embedded Desktop-Automation");
    }

    #[test]
    fn test_embedded_loads_agent_prompt() {
        let ah_lib = AhLib::embedded();
        let result = ah_lib.agent_prompt("Implementation-Agent");
        assert!(result.is_ok(), "Should load embedded Implementation-Agent");
    }

    #[test]
    fn test_not_found() {
        let ah_lib = AhLib::embedded();
        let result = ah_lib.skill("Nonexistent-Skill");
        assert!(result.is_err());
    }

    #[test]
    fn test_directory_assets_resolve_whole_from_one_tier() {
        // Embedded: the shipped figma-wireframing built-in is a directory.
        let embedded = AhLib::embedded();
        assert!(
            embedded.list_subdirs("extensions").contains(&"figma-wireframing".to_string()),
            "{:?}",
            embedded.list_subdirs("extensions")
        );
        match embedded.resolve_dir("extensions/figma-wireframing") {
            Some(AssetDir::Embedded(files)) => assert!(
                files.iter().any(|(path, _)| path == "extra.toml" || path == "extension.toml"),
                "{:?}",
                files.iter().map(|f| &f.0).collect::<Vec<_>>()
            ),
            other => panic!("expected embedded files, got {other:?}"),
        }

        // An overlay directory replaces the whole directory and adds names.
        let overlay = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(overlay.path().join("extensions/figma-wireframing")).unwrap();
        std::fs::create_dir_all(overlay.path().join("extensions/added")).unwrap();
        let lib = AhLib::new(None, Some(overlay.path().to_path_buf()));
        let names = lib.list_subdirs("extensions");
        assert!(
            names.contains(&"added".to_string())
                && names.contains(&"figma-wireframing".to_string())
        );
        assert!(matches!(
            lib.resolve_dir("extensions/figma-wireframing"),
            Some(AssetDir::Filesystem {
                tier: AssetTier::Overlay,
                ..
            })
        ));

        // A base replaces the embedded assets: a name only embedded is gone.
        let base = tempfile::tempdir().unwrap();
        let lib = AhLib::new(Some(base.path().to_path_buf()), None);
        assert!(lib.resolve_dir("extensions/figma-wireframing").is_none());
        assert!(lib.list_subdirs("extensions").is_empty());
    }

    #[test]
    fn test_list_review_agents() {
        let ah_lib = AhLib::embedded();
        let agents = ah_lib.list_category("review-agents");
        assert!(
            agents.len() >= 12,
            "Should list at least 12 review agent files"
        );
    }

    #[test]
    fn test_overlay_takes_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let overlay = dir.path();
        std::fs::create_dir_all(overlay.join("skills")).unwrap();
        std::fs::write(
            overlay.join("skills/Desktop-Automation.md"),
            "# Custom overlay skill",
        )
        .unwrap();

        let ah_lib = AhLib::new(None, Some(overlay.to_path_buf()));
        let content = ah_lib.skill("Desktop-Automation").unwrap();
        assert_eq!(content, "# Custom overlay skill");
    }

    #[test]
    fn partial_project_overlay_overrides_and_uses_portable_embedded_fallback() {
        let log = write_test_log(
            "partial-project-overlay-portable-fallback",
            "starting partial project overlay portability regression\n",
        );
        let failure_hint = || log_failure_hint(&log);
        let repo = tempfile::tempdir()
            .unwrap_or_else(|err| panic!("create temporary project: {err}; {}", failure_hint()));
        let overlay = repo.path().join(".ah/ah-lib-overlay");
        std::fs::create_dir_all(overlay.join("review-agents")).unwrap_or_else(|err| {
            panic!(
                "create project overlay directory: {err}; {}",
                failure_hint()
            )
        });
        std::fs::write(
            overlay.join("review-agents/Security-Reviewer.md"),
            "# Project-configured security reviewer override",
        )
        .unwrap_or_else(|err| panic!("write project overlay asset: {err}; {}", failure_hint()));

        let ah_lib = AhLib::new(None, Some(overlay));
        let overridden = ah_lib.review_agent("Security-Reviewer");
        let fallback = ah_lib.review_harness();
        // rust-embed documents Borrowed data as compiled into the binary and
        // Owned data as a debug-time filesystem read from the build tree.
        // https://docs.rs/rust-embed/latest/rust_embed/trait.RustEmbed.html
        let fallback_storage =
            EmbeddedAhLib::get("review-agents/Shared-Review-Harness.md").map(|asset| {
                match asset.data {
                    std::borrow::Cow::Borrowed(_) => "compiled into binary",
                    std::borrow::Cow::Owned(_) => "compile-time source filesystem",
                }
            });
        std::fs::write(
            &log,
            format!(
                "override={overridden:?}\nfallback={fallback:?}\nfallback_storage={fallback_storage:?}\n"
            ),
        )
        .unwrap_or_else(|err| panic!("capture loader results: {err}; {}", failure_hint()));

        assert_eq!(
            overridden.unwrap_or_else(|err| {
                panic!("project override should load: {err}; {}", failure_hint())
            }),
            "# Project-configured security reviewer override",
            "overlay asset must take precedence; {}",
            failure_hint()
        );
        let fallback = fallback.unwrap_or_else(|err| {
            panic!(
                "missing overlay asset should fall back: {err}; {}",
                failure_hint()
            )
        });
        assert!(
            fallback.contains("Defensive security work only"),
            "shared harness must fall back to the built-in library; {}",
            failure_hint()
        );
        assert_eq!(
            fallback_storage,
            Some("compiled into binary"),
            "built-in fallback must survive relocation away from the compile-time source tree; {}",
            failure_hint()
        );
    }

    #[test]
    fn default_overlay_is_used_only_without_explicit_overlay() {
        let default_dir = tempfile::tempdir().unwrap();
        let explicit_dir = tempfile::tempdir().unwrap();

        std::fs::create_dir_all(default_dir.path().join("review-agents/fragments")).unwrap();
        std::fs::write(
            default_dir.path().join("review-agents/fragments/Project-Instructions.md"),
            "default project instructions",
        )
        .unwrap();
        std::fs::create_dir_all(explicit_dir.path().join("review-agents/fragments")).unwrap();
        std::fs::write(
            explicit_dir.path().join("review-agents/fragments/Project-Instructions.md"),
            "explicit project instructions",
        )
        .unwrap();

        let defaulted = AhLib::embedded().with_default_overlay_if_exists(default_dir.path());
        assert_eq!(
            defaulted.review_fragment("Project-Instructions").unwrap(),
            "default project instructions"
        );

        let explicit = AhLib::new(None, Some(explicit_dir.path().to_path_buf()))
            .with_default_overlay_if_exists(default_dir.path());
        assert_eq!(
            explicit.review_fragment("Project-Instructions").unwrap(),
            "explicit project instructions"
        );
    }

    #[test]
    fn packaged_library_discovery_covers_supported_runtime_layouts() {
        let log = write_test_log(
            "packaged-library-discovery-supported-layouts",
            "starting packaged ah-lib discovery regression\n",
        );
        let failure_hint = || log_failure_hint(&log);
        let fixture = tempfile::tempdir()
            .unwrap_or_else(|err| panic!("create package fixture: {err}; {}", failure_hint()));

        let unified_root = fixture.path().join("unified");
        let unified_ah_lib = unified_root.join("share/agent-harbor/ah-lib");
        std::fs::create_dir_all(&unified_ah_lib).unwrap_or_else(|err| {
            panic!("create unified package layout: {err}; {}", failure_hint())
        });

        let portable_root = fixture.path().join("portable");
        let portable_ah_lib = portable_root.join("share/ah-lib");
        std::fs::create_dir_all(portable_root.join("bin")).unwrap_or_else(|err| {
            panic!(
                "create portable binary directory: {err}; {}",
                failure_hint()
            )
        });
        std::fs::create_dir_all(&portable_ah_lib).unwrap_or_else(|err| {
            panic!("create portable package layout: {err}; {}", failure_hint())
        });

        let app_root = fixture.path().join("Agent Harbor.app");
        let app_resources = app_root.join("Contents/Resources");
        let app_ah_lib = app_resources.join("ah-lib");
        std::fs::create_dir_all(app_resources.join("cli"))
            .unwrap_or_else(|err| panic!("create app CLI directory: {err}; {}", failure_hint()));
        std::fs::create_dir_all(&app_ah_lib)
            .unwrap_or_else(|err| panic!("create app ah-lib: {err}; {}", failure_hint()));

        let unified = discover_packaged_ah_lib(Some(&unified_root), None);
        let portable_from_runtime = discover_packaged_ah_lib(Some(&portable_root), None);
        let portable_from_executable =
            discover_packaged_ah_lib(None, Some(&portable_root.join("bin/ah")));
        let app_from_runtime = discover_packaged_ah_lib(Some(&app_root), None);
        let app_from_executable =
            discover_packaged_ah_lib(None, Some(&app_resources.join("cli/ah")));
        let windows_app_from_executable =
            discover_packaged_ah_lib(None, Some(&app_resources.join("cli/ah.exe")));
        std::fs::write(
            &log,
            format!(
                "unified={unified:?}\nportable_runtime={portable_from_runtime:?}\nportable_executable={portable_from_executable:?}\napp_runtime={app_from_runtime:?}\napp_executable={app_from_executable:?}\nwindows_app_executable={windows_app_from_executable:?}\n"
            ),
        )
        .unwrap_or_else(|err| panic!("write discovery evidence: {err}; {}", failure_hint()));

        assert_eq!(
            unified.as_deref(),
            Some(unified_ah_lib.as_path()),
            "{}",
            failure_hint()
        );
        assert_eq!(
            portable_from_runtime.as_deref(),
            Some(portable_ah_lib.as_path()),
            "{}",
            failure_hint()
        );
        assert_eq!(
            portable_from_executable.as_deref(),
            Some(portable_ah_lib.as_path()),
            "{}",
            failure_hint()
        );
        assert_eq!(
            app_from_runtime.as_deref(),
            Some(app_ah_lib.as_path()),
            "{}",
            failure_hint()
        );
        assert_eq!(
            app_from_executable.as_deref(),
            Some(app_ah_lib.as_path()),
            "{}",
            failure_hint()
        );
        assert_eq!(
            windows_app_from_executable.as_deref(),
            Some(app_ah_lib.as_path()),
            "{}",
            failure_hint()
        );
    }

    #[test]
    fn test_base_replaces_embedded() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("skills")).unwrap();
        std::fs::write(base.join("skills/Custom-Skill.md"), "# Custom skill").unwrap();

        let ah_lib = AhLib::new(Some(base.to_path_buf()), None);

        // Custom skill should be found
        let content = ah_lib.skill("Custom-Skill").unwrap();
        assert_eq!(content, "# Custom skill");

        // Embedded skill should NOT be found (base replaces embedded)
        let result = ah_lib.skill("Desktop-Automation");
        assert!(result.is_err(), "Base should replace embedded, not augment");
    }

    // === M1 verification tests ===

    /// M1 verification: Desktop automation skill file is loadable from ah-lib.
    #[test]
    fn test_desktop_skill_from_ahlib() {
        let ah_lib = AhLib::embedded();
        let result = ah_lib.skill("Desktop-Automation");
        assert!(
            result.is_ok(),
            "Desktop-Automation skill should be loadable from ah-lib"
        );
        let content = result.unwrap();
        assert!(
            !content.is_empty(),
            "Desktop-Automation skill should not be empty"
        );
        // The skill file should contain relevant desktop automation content
        assert!(
            content.contains("desktop")
                || content.contains("Desktop")
                || content.contains("automation"),
            "Desktop-Automation skill should contain desktop-related content"
        );
    }

    /// M1 verification: All 12 review agent prompts are loadable by name.
    #[test]
    fn test_all_review_agents_loadable_by_name() {
        let ah_lib = AhLib::embedded();
        let expected_reviewers = [
            "Accessibility-Reviewer",
            "Architecture-Layering-Reviewer",
            "Compatibility-Policy-Reviewer",
            "Concurrency-Reviewer",
            "Corner-Cases-Reviewer",
            "Dependency-Hygiene-Reviewer",
            "Duplication-DRY-Reviewer",
            "Goal-Adherence-Reviewer",
            "Idioms-Conventions-Reviewer",
            "Performance-Reviewer",
            "Security-Reviewer",
            "Test-Integrity-Reviewer",
        ];

        for name in &expected_reviewers {
            let result = ah_lib.review_agent(name);
            assert!(
                result.is_ok(),
                "Review agent '{}' should be loadable from ah-lib",
                name
            );
            assert!(
                !result.unwrap().is_empty(),
                "Review agent '{}' should not be empty",
                name
            );
        }
    }

    /// M1 verification: Shared review harness is loadable.
    #[test]
    fn test_review_harness_loadable() {
        let ah_lib = AhLib::embedded();
        let result = ah_lib.review_harness();
        assert!(result.is_ok(), "Shared review harness should be loadable");
        assert!(
            !result.unwrap().is_empty(),
            "Shared review harness should not be empty"
        );
    }

    /// Review prompt templates and fragments are overridable through ah-lib.
    #[test]
    fn test_review_prompt_templates_and_fragments_are_overridable() {
        let dir = tempfile::tempdir().unwrap();
        let overlay = dir.path();
        std::fs::create_dir_all(overlay.join("review-agents/fragments")).unwrap();
        std::fs::write(
            overlay.join("review-agents/Shared-Review-Harness.md"),
            "# Overlay harness",
        )
        .unwrap();
        std::fs::write(
            overlay.join("review-agents/Security-Reviewer.md"),
            "# Overlay security reviewer",
        )
        .unwrap();
        std::fs::write(
            overlay.join("review-agents/fragments/Project-Instructions.md"),
            "# Overlay project instructions",
        )
        .unwrap();

        let ah_lib = AhLib::new(None, Some(overlay.to_path_buf()));
        assert_eq!(ah_lib.review_harness().unwrap(), "# Overlay harness");
        assert_eq!(
            ah_lib.review_agent("Security-Reviewer").unwrap(),
            "# Overlay security reviewer"
        );
        assert_eq!(
            ah_lib.review_fragment("Project-Instructions").unwrap(),
            "# Overlay project instructions"
        );
    }

    /// M1 verification: Agent prompts (Implementation-Agent, Manager-Agent) are loadable.
    #[test]
    fn test_agent_prompts_loadable() {
        let ah_lib = AhLib::embedded();

        let impl_result = ah_lib.agent_prompt("Implementation-Agent");
        assert!(
            impl_result.is_ok(),
            "Implementation-Agent prompt should be loadable"
        );
        assert!(!impl_result.unwrap().is_empty());

        let mgr_result = ah_lib.agent_prompt("Manager-Agent");
        assert!(
            mgr_result.is_ok(),
            "Manager-Agent prompt should be loadable"
        );
        assert!(!mgr_result.unwrap().is_empty());
    }

    #[test]
    fn test_overlay_augments_base() {
        let base_dir = tempfile::tempdir().unwrap();
        let overlay_dir = tempfile::tempdir().unwrap();

        std::fs::create_dir_all(base_dir.path().join("skills")).unwrap();
        std::fs::write(base_dir.path().join("skills/Base-Skill.md"), "# Base skill").unwrap();

        std::fs::create_dir_all(overlay_dir.path().join("skills")).unwrap();
        std::fs::write(
            overlay_dir.path().join("skills/Overlay-Skill.md"),
            "# Overlay skill",
        )
        .unwrap();

        let ah_lib = AhLib::new(
            Some(base_dir.path().to_path_buf()),
            Some(overlay_dir.path().to_path_buf()),
        );

        assert!(ah_lib.skill("Base-Skill").is_ok());
        assert!(ah_lib.skill("Overlay-Skill").is_ok());
    }

    /// `load_path_layers` lists every tier's copy, highest first, and a base
    /// is never followed by the embedded copy; `load_path` is its first entry.
    #[test]
    fn test_load_path_layers_lists_each_tier_copy() {
        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path().join("base");
        let overlay = temp.path().join("overlay");
        for (root, text) in [(&base, "base copy"), (&overlay, "overlay copy")] {
            std::fs::create_dir_all(root.join("world-data")).expect("dir");
            std::fs::write(root.join("world-data/x.toml"), text).expect("write");
        }
        std::fs::write(base.join("world-data/only-base.toml"), "base only").expect("write");

        let ah_lib = AhLib::new_quiet(Some(base.clone()), Some(overlay.clone()));
        let layers = ah_lib.load_path_layers("world-data/x.toml");
        let summary: Vec<(AssetTier, String)> = layers
            .iter()
            .map(|layer| (layer.tier, layer.text.as_ref().cloned().unwrap_or_default()))
            .collect();
        let log = write_test_log(
            "load_path_layers_lists_each_tier_copy",
            &format!("{summary:?}\n"),
        );
        let hint = log_failure_hint(&log);
        assert_eq!(
            summary,
            [
                (AssetTier::Overlay, "overlay copy".to_string()),
                (AssetTier::Base, "base copy".to_string()),
            ],
            "{hint}"
        );
        assert_eq!(
            ah_lib.load_path("world-data/x.toml").expect("first"),
            "overlay copy",
            "{hint}"
        );
        let only_base = ah_lib.load_path_layers("world-data/only-base.toml");
        assert_eq!(only_base.len(), 1, "{hint}");
        assert_eq!(only_base[0].tier, AssetTier::Base, "{hint}");
        assert!(
            ah_lib.load_path_layers("world-data/missing.toml").is_empty(),
            "{hint}"
        );

        // A base replaces the embedded assets: an asset only embedded has no
        // copy under a base, and its one copy without a base is the embedded one.
        let embedded_only = "review-agents/Shared-Review-Harness.md";
        assert!(ah_lib.load_path_layers(embedded_only).is_empty(), "{hint}");
        let embedded = AhLib::embedded().load_path_layers(embedded_only);
        assert_eq!(embedded.len(), 1, "{hint}");
        assert_eq!(embedded[0].tier, AssetTier::Embedded, "{hint}");
        assert_eq!(embedded[0].location(), "embedded ah-lib", "{hint}");
        // `embedded_layer` reaches that copy regardless of the base.
        let direct = AhLib::embedded_layer(embedded_only).expect("embedded copy");
        assert_eq!(direct.tier, AssetTier::Embedded, "{hint}");
        assert_eq!(
            direct.text.as_ref().ok(),
            embedded[0].text.as_ref().ok(),
            "{hint}"
        );
        assert!(
            AhLib::embedded_layer("world-data/missing.toml").is_none(),
            "{hint}"
        );
    }

    /// The embedded fallback holds only the shipped asset set: never the
    /// git-ignored `ah-lib/node_modules/` (Vitest's cache, installed
    /// development dependencies) or `ah-lib/dist/` (the `tsc` output that
    /// `just build-loop-driver` rewrites on every run); embedding them baked
    /// local test output into the binary. See `specs/Packaging.md`
    /// § Distribution and `src/shipped.rs`.
    ///
    /// This is red only when those directories exist when the crate is
    /// compiled, which is exactly when the defect bites.
    #[test]
    fn embedded_ah_lib_excludes_local_build_and_test_output() {
        let leaked: Vec<String> = EmbeddedAhLib::iter()
            .filter(|path| path.starts_with("node_modules/") || path.starts_with("dist/"))
            .map(|path| path.into_owned())
            .collect();
        let log = write_test_log(
            "embedded_ah_lib_excludes_local_build_and_test_output",
            &format!("embedded paths under node_modules/ or dist/:\n{leaked:#?}\n"),
        );
        let hint = log_failure_hint(&log);
        assert!(
            leaked.is_empty(),
            "{} embedded paths under node_modules/ or dist/, first {:?}; {hint}",
            leaked.len(),
            leaked.first()
        );
    }

    /// The checkout's `ah-lib/`, as the build script and the embed see it.
    fn source_ah_lib() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(shipped::AH_LIB_FROM_MANIFEST)
    }

    /// Every top-level entry of `ah-lib/` is either shipped (embedded and
    /// tracked) or one of the known unshipped outputs, and every shipped entry
    /// exists. A new top-level directory therefore cannot be silently left out
    /// of the embed and of cargo's change tracking: this test names it until
    /// `src/shipped.rs` classifies it.
    #[test]
    fn every_ah_lib_top_level_entry_is_classified() {
        let ah_lib = source_ah_lib();
        let mut on_disk: Vec<String> = std::fs::read_dir(&ah_lib)
            .unwrap_or_else(|err| panic!("read {}: {err}", ah_lib.display()))
            .map(|entry| {
                let entry = entry.expect("read ah-lib entry");
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        on_disk.sort();
        let unclassified: Vec<&String> = on_disk
            .iter()
            .filter(|name| {
                !shipped::SHIPPED_ENTRIES.contains(&name.as_str())
                    && !shipped::UNSHIPPED_ENTRIES.contains(&name.as_str())
            })
            .collect();
        let missing: Vec<&&str> = shipped::SHIPPED_ENTRIES
            .iter()
            .filter(|name| !on_disk.iter().any(|entry| entry == *name))
            .collect();
        let both: Vec<&&str> = shipped::SHIPPED_ENTRIES
            .iter()
            .filter(|name| shipped::UNSHIPPED_ENTRIES.contains(name))
            .collect();
        let log = write_test_log(
            "every_ah_lib_top_level_entry_is_classified",
            &format!(
                "ah-lib: {}\non disk: {on_disk:#?}\nunclassified: {unclassified:#?}\n\
                 listed but missing: {missing:#?}\nshipped and unshipped: {both:#?}\n",
                ah_lib.display()
            ),
        );
        let hint = log_failure_hint(&log);
        assert!(
            unclassified.is_empty(),
            "top-level ah-lib entries in neither SHIPPED_ENTRIES nor UNSHIPPED_ENTRIES of \
             crates/ah-lib-loader/src/shipped.rs: {unclassified:?}; {hint}"
        );
        assert!(
            missing.is_empty(),
            "SHIPPED_ENTRIES names entries that ah-lib does not have: {missing:?}; {hint}"
        );
        assert!(
            both.is_empty(),
            "entries both shipped and unshipped: {both:?}; {hint}"
        );
    }

    /// Collect every file beneath `dir` as a `/`-separated path relative to
    /// `root`, following symlinks as `rust-embed` does.
    fn files_beneath(root: &Path, dir: &Path, out: &mut Vec<String>) {
        if dir.is_file() {
            let relative = dir.strip_prefix(root).expect("path under ah-lib");
            let parts: Vec<String> = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(parts.join("/"));
            return;
        }
        let entries =
            std::fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
        for entry in entries {
            files_beneath(root, &entry.expect("read ah-lib entry").path(), out);
        }
    }

    /// The embedded set is exactly the files under the shipped entries as
    /// they are on disk now. It goes red when the crate was not rebuilt after
    /// a file was added, renamed or removed under a shipped directory (cargo
    /// served a stale embed: the fault 4a7975cd0b fixed), and when the embed
    /// picks up or drops anything the shipped list does not say.
    #[test]
    fn embedded_ah_lib_matches_the_shipped_tree() {
        let ah_lib = source_ah_lib();
        let mut on_disk = Vec::new();
        for path in shipped::tracked_paths(&ah_lib) {
            files_beneath(&ah_lib, &path, &mut on_disk);
        }
        on_disk.sort();
        let mut embedded: Vec<String> = EmbeddedAhLib::iter().map(|p| p.into_owned()).collect();
        embedded.sort();
        let not_embedded: Vec<&String> =
            on_disk.iter().filter(|path| !embedded.contains(path)).collect();
        let not_on_disk: Vec<&String> =
            embedded.iter().filter(|path| !on_disk.contains(path)).collect();
        let log = write_test_log(
            "embedded_ah_lib_matches_the_shipped_tree",
            &format!(
                "{} files on disk, {} embedded\nnot embedded: {not_embedded:#?}\n\
                 embedded but not on disk: {not_on_disk:#?}\n",
                on_disk.len(),
                embedded.len()
            ),
        );
        let hint = log_failure_hint(&log);
        assert!(!embedded.is_empty(), "nothing embedded; {hint}");
        assert!(
            not_embedded.is_empty() && not_on_disk.is_empty(),
            "the embedded ah-lib differs from the shipped tree ({} not embedded, first {:?}; \
             {} embedded but not on disk, first {:?}): a stale ah-lib-loader build or a \
             shipped-list mismatch; {hint}",
            not_embedded.len(),
            not_embedded.first(),
            not_on_disk.len(),
            not_on_disk.first()
        );
    }

    /// The build script watches each shipped entry that exists, never the
    /// whole `ah-lib/` and never an unshipped output, and the embed's globs
    /// come from the same list.
    #[test]
    fn build_script_tracks_each_shipped_entry_and_no_output() {
        let dir = tempfile::tempdir().expect("create temp ah-lib");
        let ah_lib = dir.path();
        for name in ["review-agents", "node_modules/.vite", "dist/workflows"] {
            std::fs::create_dir_all(ah_lib.join(name)).expect("create directory");
        }
        std::fs::write(ah_lib.join("README.md"), "readme").expect("write README.md");
        std::fs::write(ah_lib.join("review-agents/A.md"), "a").expect("write A.md");

        let tracked = shipped::tracked_paths(ah_lib);
        let (includes, excludes) = shipped::embed_globs();
        let declaration = shipped::embed_declaration();
        let log = write_test_log(
            "build_script_tracks_each_shipped_entry_and_no_output",
            &format!(
                "tracked: {tracked:#?}\nincludes: {includes:#?}\nexcludes: {excludes:#?}\n\
                 declaration:\n{declaration}\n"
            ),
        );
        let hint = log_failure_hint(&log);

        // Only the shipped entries present; an absent one would make cargo
        // rebuild on every build.
        assert_eq!(
            tracked,
            vec![ah_lib.join("README.md"), ah_lib.join("review-agents")],
            "{hint}"
        );
        for entry in shipped::SHIPPED_ENTRIES {
            assert!(includes.contains(&(*entry).to_owned()), "{entry}; {hint}");
            assert!(includes.contains(&format!("{entry}/**")), "{entry}; {hint}");
        }
        assert_eq!(includes.len(), 2 * shipped::SHIPPED_ENTRIES.len(), "{hint}");
        assert_eq!(excludes, vec!["dist/**", "node_modules/**"], "{hint}");
        for glob in includes.iter().chain(&excludes) {
            assert!(
                declaration.contains(&format!("{glob:?}]")),
                "{glob} missing from the declaration; {hint}"
            );
        }
        assert!(
            declaration.contains("#[folder = \"../../ah-lib/\"]"),
            "{hint}"
        );
    }
}
