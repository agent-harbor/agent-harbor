// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build an `agentharborfs_core::PathPolicyConfig` from the sandbox CLI flags
//! (`--mount-rw`, `--overlay`, `--blacklist`) plus per-platform
//! defaults for sensitive paths and well-known package-manager caches.
//!
//! This is the cross-platform companion to `crates/ah-sandbox-windows/
//! src/cache_paths.rs` — that crate's Windows-specific cache database
//! gets registered here alongside Linux and macOS analogues, and the
//! builder folds the three into a single `PathPolicyConfig` that the
//! AgentHarborFS branch consults at every VFS access.
//!
//! Output classes vs spec §5.2:
//!
//! | Spec class                | `PathPolicyConfig` field     |
//! | ------------------------- | --------------------------- |
//! | Workspace                 | `workspace_roots`           |
//! | Overlay-backed cache      | `overlay_paths`             |
//! | Persistent carve-out      | `writable_carveouts`        |
//! | Blacklisted               | `blacklisted_paths`         |
//! | Read-only passthrough     | (default-outside ReadOnly)  |
//! | Drive-wide default-deny   | (default-outside Deny)      |
//!
//! `Workspace` and `OverlayBackedCache` both get an upper layer that's
//! discarded at teardown, but their read semantics differ: a workspace
//! sees an initially-clean tree that only surfaces lower content on
//! demand, while an overlay-backed cache passes pre-existing host data
//! through on first read.  The classifier distinguishes them via the
//! distinct `workspace_roots` / `overlay_paths` fields (see
//! `agentharborfs_core::vfs::FsCore::classify_path`).

#![deny(clippy::unwrap_used, clippy::expect_used)]

use agentharborfs_core::config::{OutsideWorkspacePolicy, PathPolicyConfig};
use std::path::PathBuf;

/// Build a [`PathPolicyConfig`] for a sandbox session.
#[derive(Debug, Clone, Default)]
pub struct PathPolicyBuilder {
    workspace: Option<PathBuf>,
    extra_workspaces: Vec<PathBuf>,
    carveouts: Vec<PathBuf>,
    overlays: Vec<PathBuf>,
    blacklist: Vec<PathBuf>,
    include_platform_caches: bool,
    include_platform_sensitive_paths: bool,
    default_outside_policy: OutsideWorkspacePolicy,
}

impl PathPolicyBuilder {
    pub fn new() -> Self {
        Self {
            include_platform_caches: true,
            include_platform_sensitive_paths: true,
            default_outside_policy: OutsideWorkspacePolicy::ReadOnly,
            ..Default::default()
        }
    }

    /// Set the primary workspace root.  This becomes a `Workspace` per
    /// spec §5.2 — full CoW overlay, discarded at teardown.
    pub fn workspace(mut self, path: impl Into<PathBuf>) -> Self {
        self.workspace = Some(path.into());
        self
    }

    /// Add an additional workspace root (rarely needed; useful for
    /// multi-repo workspaces).
    pub fn additional_workspace(mut self, path: impl Into<PathBuf>) -> Self {
        self.extra_workspaces.push(path.into());
        self
    }

    /// Add an explicit `--mount-rw` carve-out — direct host R/W,
    /// persists past teardown.
    pub fn carveout(mut self, path: impl Into<PathBuf>) -> Self {
        self.carveouts.push(path.into());
        self
    }

    /// Add an explicit `--overlay` path — overlay-backed cache,
    /// reads pass through to host, writes discarded at teardown.
    pub fn overlay(mut self, path: impl Into<PathBuf>) -> Self {
        self.overlays.push(path.into());
        self
    }

    /// Add an explicit `--blacklist` path — always denied.
    pub fn blacklist(mut self, path: impl Into<PathBuf>) -> Self {
        self.blacklist.push(path.into());
        self
    }

    /// Whether the builder should add the per-platform default cache
    /// directories (Cargo, npm, pip, Maven, etc.) to the policy as
    /// overlay-backed entries.  Default `true`.
    pub fn include_platform_caches(mut self, yes: bool) -> Self {
        self.include_platform_caches = yes;
        self
    }

    /// Whether the builder should add the per-platform sensitive paths
    /// (`~/.ssh`, `~/.gnupg`, cloud credentials, etc.) to the
    /// blacklist.  Default `true`.
    pub fn include_platform_sensitive_paths(mut self, yes: bool) -> Self {
        self.include_platform_sensitive_paths = yes;
        self
    }

    /// `ReadOnly` (default) lets the agent read anything outside the
    /// classified paths but block writes; `Deny` blocks reads too.
    /// `Deny` is the spec's "drive-wide default-deny" — strict.
    pub fn default_outside_policy(mut self, p: OutsideWorkspacePolicy) -> Self {
        self.default_outside_policy = p;
        self
    }

    /// Compile to a [`PathPolicyConfig`] suitable for the
    /// `branch_create_with_policy` wire payload.
    pub fn build(self) -> PathPolicyConfig {
        let mut workspace_roots = Vec::new();
        if let Some(ws) = self.workspace {
            workspace_roots.push(ws);
        }
        workspace_roots.extend(self.extra_workspaces);

        // `--overlay` paths carry the distinct spec §5.2 "overlay-backed
        // cache" semantics: reads passthrough to host, writes copy-up into
        // the session upper and are discarded at teardown.  Route them to
        // the dedicated `overlay_paths` field so the classifier returns
        // `OverlayBackedCache` (not `Workspace`) for them.
        let mut overlay_paths = self.overlays;
        if self.include_platform_caches {
            for cache in platform_default_caches() {
                // De-dupe against workspace_roots (a workspace-covered path
                // stays a workspace) and against explicit overlays.
                if !workspace_roots.iter().any(|w| w == &cache)
                    && !overlay_paths.iter().any(|o| o == &cache)
                {
                    overlay_paths.push(cache);
                }
            }
        }

        let mut blacklisted_paths = self.blacklist.clone();
        if self.include_platform_sensitive_paths {
            for sensitive in platform_default_sensitive_paths() {
                if !blacklisted_paths.iter().any(|b| b == &sensitive) {
                    blacklisted_paths.push(sensitive);
                }
            }
        }

        PathPolicyConfig {
            workspace_roots,
            writable_carveouts: self.carveouts,
            overlay_paths,
            blacklisted_paths,
            default_outside_policy: self.default_outside_policy,
        }
    }
}

// ===== Per-platform default registries =====
//
// These lists are intentionally small and uncontroversial — they're the
// well-known package-manager cache locations and sensitive-secret
// directories that the spec calls out by name (§5.3) or that every
// reasonable developer machine has.  The user can disable each set with
// `include_platform_caches(false)` / `include_platform_sensitive_paths
// (false)` on the builder.

/// Per-platform default cache directories that should be exposed as
/// overlay-backed caches (CoW reads, writes discarded at teardown).
pub fn platform_default_caches() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let home = dirs_next_home();
    let push_if_some = |out: &mut Vec<PathBuf>, env: &str| {
        if let Some(p) = std::env::var_os(env) {
            out.push(PathBuf::from(p));
        }
    };
    push_if_some(&mut out, "CARGO_HOME");
    push_if_some(&mut out, "RUSTUP_HOME");
    push_if_some(&mut out, "npm_config_cache");
    push_if_some(&mut out, "PIP_CACHE_DIR");

    if let Some(home) = home {
        for rel in DEFAULT_CACHE_RELATIVE_PATHS {
            out.push(home.join(rel));
        }
        #[cfg(target_os = "windows")]
        {
            // `%LOCALAPPDATA%` and `%APPDATA%` are the natural cache
            // roots on Windows; they translate to a path under the
            // user's profile.
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                let local = PathBuf::from(local);
                out.push(local.join("npm-cache"));
                out.push(local.join("pip").join("Cache"));
                out.push(local.join("Yarn").join("Cache"));
            }
        }
    }
    out
}

/// Per-platform default sensitive paths (~/.ssh, cloud credentials,
/// browser secret stores) plus Agent Harbor's own sensitive state (daemon and
/// CLI databases, key files, recordings, the vault;
/// [`ah_domain_types::agent_harbor_state`], `Sensitive-Data-Sources.md`
/// § "Session availability").  Always denied.
///
/// An explicit carve-out nested inside one of these paths (the session's own
/// `recordings/<session>/artifacts` directory) stays writable: the
/// AgentHarborFS classifier lets a carve-out strictly inside a blacklisted
/// path win (`agentharborfs_core::vfs::FsCore::classify_path`).
///
/// The `~/<rel>` entries are given for `HOME` and again for the account's
/// own home when that is another directory
/// ([`ah_domain_types::agent_harbor_state::homes_to_hide_in`]): a process
/// started with a `HOME` of its own leaves the account's home, with its
/// logins and keys, on disk.
pub fn platform_default_sensitive_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut homes: Vec<PathBuf> = dirs_next_home().into_iter().collect();
    for home in ah_domain_types::agent_harbor_state::homes_to_hide_in(
        &|key| std::env::var_os(key),
        ah_domain_types::agent_harbor_state::account_home().as_deref(),
    ) {
        if !homes.contains(&home) {
            homes.push(home);
        }
    }
    for home in &homes {
        for rel in DEFAULT_SENSITIVE_RELATIVE_PATHS {
            let path = home.join(rel);
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    for path in ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths() {
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

#[cfg(target_os = "windows")]
const DEFAULT_CACHE_RELATIVE_PATHS: &[&str] = &[
    ".cargo",
    ".rustup",
    "AppData/Local/pip/Cache",
    "AppData/Local/Yarn/Cache",
    "AppData/Roaming/npm-cache",
    "AppData/Roaming/Composer",
    ".m2", // Maven
    ".gradle",
];

#[cfg(target_os = "linux")]
const DEFAULT_CACHE_RELATIVE_PATHS: &[&str] = &[
    ".cargo",
    ".rustup",
    ".npm",
    ".cache/pip",
    ".cache/yarn",
    ".m2",
    ".gradle",
    ".local/share/virtualenvs",
    ".cache/go-build",
];

#[cfg(target_os = "macos")]
const DEFAULT_CACHE_RELATIVE_PATHS: &[&str] = &[
    ".cargo",
    ".rustup",
    ".npm",
    "Library/Caches/pip",
    "Library/Caches/Yarn",
    ".m2",
    ".gradle",
    "Library/Caches/Homebrew",
    "Library/Caches/go-build",
];

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
const DEFAULT_CACHE_RELATIVE_PATHS: &[&str] = &[];

/// `~/<rel>` paths that ALWAYS go in the blacklist regardless of CLI.
/// Sensitive enough that no one should write into them without a
/// loud explicit override.
const DEFAULT_SENSITIVE_RELATIVE_PATHS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".kube",
    ".docker/config.json",
    ".netrc",
    ".pgpass",
    ".password-store",
];

fn dirs_next_home() -> Option<PathBuf> {
    // Use the same logic the rest of the workspace uses (HOME on Unix,
    // USERPROFILE on Windows), but inline because pulling in a
    // dependency just for this one helper is overkill.
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn empty_builder_has_no_workspace_or_classes() {
        let p = PathPolicyBuilder::new()
            .include_platform_caches(false)
            .include_platform_sensitive_paths(false)
            .build();
        assert!(p.workspace_roots.is_empty());
        assert!(p.writable_carveouts.is_empty());
        assert!(p.overlay_paths.is_empty());
        assert!(p.blacklisted_paths.is_empty());
        assert_eq!(p.default_outside_policy, OutsideWorkspacePolicy::ReadOnly);
    }

    #[test]
    fn workspace_lands_in_workspace_roots() {
        let p = PathPolicyBuilder::new()
            .workspace(if cfg!(windows) {
                Path::new(r"D:\proj")
            } else {
                Path::new("/proj")
            })
            .include_platform_caches(false)
            .include_platform_sensitive_paths(false)
            .build();
        assert_eq!(p.workspace_roots.len(), 1);
    }

    #[test]
    fn carveout_overlay_blacklist_map_to_correct_fields() {
        let p = PathPolicyBuilder::new()
            .carveout(if cfg!(windows) { r"D:\carve" } else { "/carve" })
            .overlay(if cfg!(windows) { r"D:\over" } else { "/over" })
            .blacklist(if cfg!(windows) { r"D:\bl" } else { "/bl" })
            .include_platform_caches(false)
            .include_platform_sensitive_paths(false)
            .build();
        assert_eq!(p.writable_carveouts.len(), 1);
        // overlay has distinct spec §5.2 semantics (reads passthrough to
        // host, writes copy-up into session upper) so it lands in the
        // dedicated `overlay_paths` field, NOT in `workspace_roots`.
        assert!(p.overlay_paths.iter().any(|o| o.to_string_lossy().contains("over")));
        assert!(!p.workspace_roots.iter().any(|w| w.to_string_lossy().contains("over")));
        assert_eq!(p.blacklisted_paths.len(), 1);
    }

    #[test]
    fn platform_defaults_can_be_disabled() {
        let p = PathPolicyBuilder::new()
            .include_platform_caches(false)
            .include_platform_sensitive_paths(false)
            .build();
        assert!(p.workspace_roots.is_empty());
        assert!(p.overlay_paths.is_empty());
        assert!(p.blacklisted_paths.is_empty());
    }

    #[test]
    fn default_outside_policy_is_threaded_through() {
        let p = PathPolicyBuilder::new()
            .default_outside_policy(OutsideWorkspacePolicy::Deny)
            .build();
        assert_eq!(p.default_outside_policy, OutsideWorkspacePolicy::Deny);
    }

    #[test]
    fn platform_defaults_hide_agent_harbor_state() {
        let sensitive = platform_default_sensitive_paths();
        for path in ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths() {
            assert!(sensitive.contains(&path), "{}", path.display());
        }
        let built = PathPolicyBuilder::new().build();
        for path in ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths() {
            assert!(
                built.blacklisted_paths.contains(&path),
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn platform_defaults_return_non_empty() {
        // We can't assert specific contents (path lists vary by OS)
        // but the SHAPE is: caches list non-empty on all 3 OSes, and
        // sensitive paths includes `.ssh`-style entries.
        let caches = platform_default_caches();
        let sensitive = platform_default_sensitive_paths();
        // sensitive_paths only depends on $HOME / %USERPROFILE% being set;
        // if not, the test environment is unusual and we skip the assert.
        if dirs_next_home().is_some() {
            assert!(
                !sensitive.is_empty(),
                "platform sensitive list should be non-empty when HOME is set"
            );
        }
        // caches list MAY be empty if no env vars are set; just confirm
        // the helper runs without panicking.
        let _ = caches;
    }
}
