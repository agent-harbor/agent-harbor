// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the Windows local sandbox hides from its workload, and what it
//! re-allows inside what it hides (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 5.3.1, audit #699).
//!
//! The set is the one every platform hides ([`crate::agent_harbor_state`]):
//! the sensitive entries of [`agent_harbor_sensitive_paths_on_host`] on
//! [`StatePlatform::Windows`], and, as on Linux, each Agent Harbor state root
//! **whole** ([`agent_harbor_state_roots`]'s `state_roots` and the XDG state
//! directories of [`xdg_state_roots`]), so a file Agent Harbor keeps there
//! without naming it in the entry list (a voice capture, a database backup,
//! a device token) is hidden too. This module only arranges that set for the
//! Windows mechanism, which is access control rather than mounts: a deny for
//! the sandbox on each hidden path, and an allow for one launch on each path
//! that launch is handed inside a hidden one. The mechanism itself lives in
//! `ah_sandbox_windows::state_hiding`.
//!
//! Paths are compared the Windows way on every host (either separator,
//! ASCII case-insensitive), so the plan is computed and tested everywhere.
//!
//! [`agent_harbor_sensitive_paths_on_host`]: crate::agent_harbor_state::agent_harbor_sensitive_paths_on_host

use std::path::{Path, PathBuf};

use crate::agent_harbor_state::{
    EnvLookup, StatePlatform, agent_harbor_protected_config, agent_harbor_state_roots,
    xdg_state_roots,
};

/// The Windows sandbox's hiding plan for one launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsHidePlan {
    /// Paths the workload may not reach, each with everything below it: the
    /// state roots hidden whole, then the sensitive entries. Each once, in
    /// that order. A path that does not exist is listed too; the launcher
    /// creates the missing state roots and skips a missing entry.
    pub hidden: Vec<PathBuf>,
    /// The subset of [`Self::hidden`] that are state roots hidden whole (the
    /// launcher creates a missing one, so a file Agent Harbor writes there
    /// during the session inherits the deny).
    pub hidden_roots: Vec<PathBuf>,
    /// Paths strictly inside a hidden path the workload may read but not
    /// change: the user configuration files there
    /// ([`agent_harbor_protected_config`]'s `config_files`, such as
    /// `%APPDATA%\agent-harbor\config.toml` and `$AH_HOME\config.toml`).
    pub read_only: Vec<PathBuf>,
    /// Paths strictly inside a hidden path that this launch hands its
    /// workload read-write (its working directory, its agent's home, the
    /// session's own secret directory): reachable by this launch only.
    pub read_write: Vec<PathBuf>,
    /// Directories strictly between a hidden path and a carve-out inside it,
    /// each with the carve-out it leads to: the workload may read their
    /// attributes and pass through them, nothing else, so a tool that checks
    /// each component of the carve-out's path still finds it.
    pub passages: Vec<(PathBuf, PathBuf)>,
    /// State roots kept entry by entry rather than hidden whole, with why
    /// ([`whole_root_blocker`]).
    pub kept_entry_by_entry: Vec<(PathBuf, &'static str)>,
}

impl WindowsHidePlan {
    /// Every carve-out of the plan with its access: `true` for read-write.
    pub fn carve_outs(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.read_only
            .iter()
            .map(|p| (p.as_path(), false))
            .chain(self.read_write.iter().map(|p| (p.as_path(), true)))
    }
}

/// The inputs of [`windows_hide_plan`] that come from the launch.
#[derive(Debug, Clone, Copy)]
pub struct WindowsHideLaunch<'a> {
    /// The host's sensitive set on Windows,
    /// `agent_harbor_sensitive_paths_on_host(StatePlatform::Windows, env)`
    /// (the caller resolves it, since it reads the filesystem).
    pub sensitive_paths: &'a [PathBuf],
    /// The paths this launch hands its workload read-write.
    pub read_write_grants: &'a [PathBuf],
    /// The `HOME` the workload runs with.
    pub workload_home: Option<&'a Path>,
}

/// The hiding plan of one Windows launch, resolved through `env` (the
/// launcher's environment, which names the directories the daemon and the
/// CLI use).
pub fn windows_hide_plan(env: EnvLookup<'_>, launch: WindowsHideLaunch<'_>) -> WindowsHidePlan {
    let platform = StatePlatform::Windows;
    let mut plan = WindowsHidePlan::default();

    let user_home = crate::agent_harbor_state::absolute_var(env, "USERPROFILE")
        .or_else(|| crate::agent_harbor_state::absolute_var(env, "HOME"));
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in agent_harbor_state_roots(platform, env)
        .state_roots
        .into_iter()
        .chain(xdg_state_roots(platform, env))
    {
        push_unique(&mut roots, root);
    }
    for root in roots {
        match whole_root_blocker(
            &root,
            launch.read_write_grants,
            user_home.as_deref(),
            launch.workload_home,
        ) {
            Some(reason) => plan.kept_entry_by_entry.push((root, reason)),
            None => {
                push_unique(&mut plan.hidden_roots, root.clone());
                push_unique(&mut plan.hidden, root);
            }
        }
    }
    for path in launch.sensitive_paths {
        push_unique(&mut plan.hidden, path.clone());
    }

    let inside_hidden = |path: &Path| plan.hidden.iter().any(|h| strictly_inside(path, h));
    let mut read_only = Vec::new();
    for file in agent_harbor_protected_config(platform, env, None, None).config_files {
        if inside_hidden(&file) {
            push_unique(&mut read_only, file);
        }
    }
    let mut read_write = Vec::new();
    for grant in launch.read_write_grants {
        if inside_hidden(grant) {
            push_unique(&mut read_write, grant.clone());
        }
    }
    plan.read_only = read_only;
    plan.read_write = read_write;

    let mut passages = Vec::new();
    for (carve_out, _) in plan.carve_outs() {
        for ancestor in ancestors(carve_out) {
            let below_hidden = plan.hidden.iter().any(|h| strictly_inside(&ancestor, h));
            if below_hidden {
                let entry = (ancestor, carve_out.to_path_buf());
                if !passages.contains(&entry) {
                    passages.push(entry);
                }
            }
        }
    }
    plan.passages = passages;
    plan
}

/// Why the state root `root` cannot be hidden whole on Windows, or `None`
/// when it can; the rule of the other platforms
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1), with paths
/// compared the Windows way.
///
/// - A drive or share root (`C:\`) would take the whole volume.
/// - A root the launch grants read-write itself is the caller's explicit
///   decision to expose it.
/// - A root that is the user's home or an ancestor of it would hide the
///   user's files, not only Agent Harbor's.
/// - A root that is the workload's home would take the home with it.
pub fn whole_root_blocker(
    root: &Path,
    grants: &[PathBuf],
    user_home: Option<&Path>,
    workload_home: Option<&Path>,
) -> Option<&'static str> {
    if components(root).len() <= 1 {
        return Some("the root is a drive or share root");
    }
    if grants.iter().any(|grant| same_path(grant, root)) {
        return Some("the launch grants the root itself");
    }
    if user_home.is_some_and(|home| same_path(home, root) || strictly_inside(home, root)) {
        return Some("the root is the user's home or contains it");
    }
    if workload_home.is_some_and(|home| same_path(home, root)) {
        return Some("the root is the workload's home");
    }
    None
}

/// The components of `path` the Windows way: split at either separator,
/// empty components dropped, ASCII lower-cased.
fn components(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(['\\', '/'])
        .filter(|c| !c.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// `path` in one spelling per Windows path: its components lower-cased and
/// joined with `\`. Two spellings of one path (either separator, any ASCII
/// case, a trailing separator) give the same key.
pub fn path_key(path: &Path) -> String {
    components(path).join("\\")
}

/// Whether `a` and `b` name the same path the Windows way.
pub fn same_path(a: &Path, b: &Path) -> bool {
    components(a) == components(b)
}

/// Whether `path` lies strictly inside `dir`, the Windows way.
pub fn strictly_inside(path: &Path, dir: &Path) -> bool {
    let path = components(path);
    let dir = components(dir);
    path.len() > dir.len() && path[..dir.len()] == dir[..]
}

/// The proper ancestors of `path`, nearest last, spelled as in `path` (its
/// text cut at each separator), so a Windows path splits on every host.
fn ancestors(path: &Path) -> Vec<PathBuf> {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    let mut out = Vec::new();
    for (index, ch) in trimmed.char_indices() {
        if (ch == '\\' || ch == '/') && index > 0 {
            let prefix = &trimmed[..index];
            // `C:` alone is a drive-relative path, not the drive root.
            let prefix = if prefix.len() == 2 && prefix.ends_with(':') {
                &trimmed[..=index]
            } else {
                prefix
            };
            let candidate = PathBuf::from(prefix);
            if !components(&candidate).is_empty() && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.iter().any(|p| same_path(p, &path)) {
        out.push(path);
    }
}

#[cfg(test)]
#[path = "windows_state_hiding/tests.rs"]
mod tests;
