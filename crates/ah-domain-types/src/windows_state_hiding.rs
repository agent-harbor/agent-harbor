// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the Windows local sandbox hides from its workload, and what it
//! re-allows inside what it hides (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 5.3.1, audit SEC-699).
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

use sha2::{Digest, Sha256};

use crate::agent_harbor_state::{
    EnvLookup, SENSITIVE_CONFIG_DIR_NAMES, SENSITIVE_CREDENTIAL_DIR_NAMES, StatePlatform,
    agent_harbor_protected_config, agent_harbor_state_roots, xdg_state_roots,
};

/// The Windows sandbox's hiding plan for one launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsHidePlan {
    /// Paths the workload may not reach, each with everything below it: the
    /// state roots hidden whole, then the sensitive entries. Each once, in
    /// that order. A path that does not exist is listed too; the launcher
    /// creates the missing state roots and Agent Harbor's own missing entry
    /// directories ([`Self::dirs_to_create`]) and skips another missing
    /// entry.
    pub hidden: Vec<PathBuf>,
    /// The subset of [`Self::hidden`] that are state roots hidden whole (the
    /// launcher creates a missing one, so a file Agent Harbor writes there
    /// during the session inherits the deny).
    pub hidden_roots: Vec<PathBuf>,
    /// The subset of [`Self::hidden`] that belong to other programs (the mail,
    /// chat and browser stores of the shared set): hidden where the launcher
    /// can change their permissions, and named in a warning where it cannot,
    /// rather than refusing the launch.
    pub third_party: Vec<PathBuf>,
    /// Agent Harbor's own entry directories outside every hidden root (the
    /// credential `vault\`, `keys\` and `temp\` and the server key store
    /// `keys\` beside each user configuration directory): created, empty
    /// (with their parent's permissions), when missing, so the hiding covers
    /// them before anything is stored there and a workload cannot create one
    /// of its own first.
    pub dirs_to_create: Vec<PathBuf>,
    /// Directories above a hidden path that must not let the workload move or
    /// delete what is below them: each hidden path's parent and, for a path in
    /// the user's profile, every directory up to the profile itself. They are
    /// not hidden; they deny deleting or renaming themselves, deleting or
    /// renaming a child through them, and changing their permissions or
    /// owner, so a hidden path cannot be moved away and replaced.
    pub guarded_ancestors: Vec<PathBuf>,
    /// The subset of [`Self::guarded_ancestors`] that are Agent Harbor's own
    /// directories (an `agent-harbor` configuration directory and its
    /// `credentials`), which also deny creating files and directories in
    /// them, so a workload cannot create a missing entry first. Never the
    /// user's home or the workload's home, which the workload must be able to
    /// write.
    pub create_guarded: Vec<PathBuf>,
    /// Paths strictly inside a hidden path the workload may read but not
    /// change: the user configuration files there
    /// ([`agent_harbor_protected_config`]'s `config_files`, such as
    /// `%APPDATA%\agent-harbor\config.toml` and `$AH_HOME\config.toml`).
    pub read_only: Vec<PathBuf>,
    /// Paths strictly inside a hidden path that this launch hands its
    /// workload read-write (its working directory, its agent's home, its
    /// read-write grants such as the session's artifact directory, and the
    /// session's secret directory when the launch hands one): reachable by
    /// this launch only.
    pub read_write: Vec<PathBuf>,
    /// State roots kept entry by entry rather than hidden whole, with why
    /// ([`whole_root_blocker`]).
    pub kept_entry_by_entry: Vec<(PathBuf, &'static str)>,
    /// The directories of the override files (`AH_DAEMON_DB_PATH` and its
    /// companions, `AH_CHAT_HISTORY_KEY_FILE`) outside every hidden root. The
    /// launcher creates a missing one hidden whole, so no entry can be
    /// created there first, and records it ([`Self::place_record`]); an
    /// existing one the record does not name is the user's directory and is
    /// left as it is (the launcher names it in a warning).
    pub override_dirs: Vec<PathBuf>,
    /// Override entries whose directory the workload must be able to write
    /// (a drive or share root, the user's home or a directory holding it, the
    /// workload's home or a read-write grant, or a directory holding or inside
    /// one), each with the reason: nothing there can refuse new entries, so a
    /// missing entry is not protected from being created first. Named in a
    /// warning.
    pub unguarded_overrides: Vec<(PathBuf, &'static str)>,
    /// Where the launcher records the override places it creates (by file
    /// ID), so a later launch recognises only those as Agent Harbor's: a
    /// file in the first state root hidden whole that holds no read-write
    /// carve-out, out of every workload's reach. `None` when there is no
    /// such root; a created place is then not recognised by a later launch,
    /// which leaves it as it is and names it in a warning.
    pub place_record: Option<PathBuf>,
}

/// The name of the override-place record in a hidden state root
/// ([`WindowsHidePlan::place_record`]).
pub const PLACE_RECORD_FILE: &str = "override-places-v1.txt";

impl WindowsHidePlan {
    /// Every carve-out of the plan with its access: `true` for read-write.
    pub fn carve_outs(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.read_only
            .iter()
            .map(|p| (p.as_path(), false))
            .chain(self.read_write.iter().map(|p| (p.as_path(), true)))
    }

    /// Whether `path` is one of the other programs' stores
    /// ([`Self::third_party`]).
    pub fn is_third_party(&self, path: &Path) -> bool {
        self.third_party.iter().any(|t| same_path(t, path))
    }
}

/// The inputs of [`windows_hide_plan`] that come from the launch.
#[derive(Debug, Clone, Copy)]
pub struct WindowsHideLaunch<'a> {
    /// The host's sensitive set on Windows,
    /// `agent_harbor_sensitive_paths_on_host(StatePlatform::Windows, env)`
    /// (the caller resolves it, since it reads the filesystem).
    pub sensitive_paths: &'a [PathBuf],
    /// The members of `sensitive_paths` that are other programs' stores
    /// (`client_stores::communication_client_stores` and
    /// `browser_stores::browser_profile_stores` on Windows).
    pub third_party_stores: &'a [PathBuf],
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
    let state = agent_harbor_state_roots(platform, env);
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in state.state_roots.iter().cloned().chain(xdg_state_roots(platform, env)) {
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
    for path in launch.third_party_stores {
        if plan.hidden.iter().any(|h| same_path(h, path)) {
            push_unique(&mut plan.third_party, path.clone());
        }
    }

    let inside_root = |path: &Path| {
        plan.hidden_roots.iter().any(|r| same_path(r, path) || strictly_inside(path, r))
    };
    let mut dirs_to_create = Vec::new();
    let own_dirs = state
        .credential_dirs
        .iter()
        .flat_map(|d| SENSITIVE_CREDENTIAL_DIR_NAMES.iter().map(move |n| d.join(n)))
        .chain(
            state
                .config_dirs
                .iter()
                .flat_map(|d| SENSITIVE_CONFIG_DIR_NAMES.iter().map(move |n| d.join(n))),
        );
    for dir in own_dirs {
        if !inside_root(&dir) {
            push_unique(&mut dirs_to_create, dir);
        }
    }
    // The overrides name places outside the state roots. The recordings
    // directory (`AH_RECORDINGS_DIR`) is created when missing, so it is hidden
    // whole before anything is recorded there. The directory of every other
    // override (a file, or the connector proposal directory, beside the daemon
    // database or the chat-history key) goes to `override_dirs`: created and
    // made to refuse new entries when missing, left as the user's when it
    // exists.
    let recordings = crate::agent_harbor_state::absolute_var(env, "AH_RECORDINGS_DIR");
    let mut override_dirs = Vec::new();
    for path in &state.explicit_paths {
        if inside_root(path) {
            continue;
        }
        if recordings.as_deref().is_some_and(|dir| same_path(dir, path)) {
            push_unique(&mut dirs_to_create, path.clone());
            continue;
        }
        // The parent the Windows way (`\` or `/`), whatever the host.
        let Some(dir) = ancestors(path).pop() else {
            continue;
        };
        if inside_root(&dir) {
            continue;
        }
        match override_dir_blocker(
            &dir,
            launch.read_write_grants,
            user_home.as_deref(),
            launch.workload_home,
        ) {
            Some(reason) => plan.unguarded_overrides.push((path.clone(), reason)),
            None => push_unique(&mut override_dirs, dir),
        }
    }
    plan.dirs_to_create = dirs_to_create;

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

    // Every directory above a hidden path that is not itself hidden: its
    // parent always, and up to the user's profile for a path inside it.
    let mut guarded = Vec::new();
    for hidden in &plan.hidden {
        if inside_hidden(hidden) {
            continue; // below another hidden path, which guards it whole
        }
        let in_profile = user_home.as_deref().filter(|home| strictly_inside(hidden, home));
        for (index, ancestor) in ancestors(hidden).into_iter().rev().enumerate() {
            let within_profile = in_profile
                .is_some_and(|home| same_path(&ancestor, home) || strictly_inside(&ancestor, home));
            if index > 0 && !within_profile {
                break;
            }
            if components(&ancestor).len() <= 1 || inside_hidden(&ancestor) {
                break;
            }
            push_unique(&mut guarded, ancestor);
        }
    }
    // Agent Harbor's own directories among them also refuse new entries.
    let homes: Vec<&Path> = user_home.as_deref().into_iter().chain(launch.workload_home).collect();
    plan.create_guarded = guarded
        .iter()
        .filter(|dir| is_agent_harbor_dir(dir) && !homes.iter().any(|h| same_path(h, dir)))
        .cloned()
        .collect();
    plan.override_dirs = override_dirs;
    plan.guarded_ancestors = guarded;
    plan.read_only = read_only;
    plan.read_write = read_write;
    plan.place_record = plan
        .hidden_roots
        .iter()
        .find(|root| {
            !plan.read_write.iter().any(|w| same_path(w, root) || strictly_inside(w, root))
        })
        .map(|root| root.join(PLACE_RECORD_FILE));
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
    let unc = is_unc(root);
    if components(root).len() <= if unc { 2 } else { 1 } {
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

/// Why the directory `dir` of an override file cannot refuse new entries
/// from the workload, or `None` when it can: a drive or share root, the
/// user's home or a directory holding it, or a directory that is, holds or
/// is inside the workload's home or a read-write grant (the workload must be
/// able to create entries there).
fn override_dir_blocker(
    dir: &Path,
    grants: &[PathBuf],
    user_home: Option<&Path>,
    workload_home: Option<&Path>,
) -> Option<&'static str> {
    let unc = is_unc(dir);
    if components(dir).len() <= if unc { 2 } else { 1 } {
        return Some("the directory is a drive or share root");
    }
    if user_home.is_some_and(|home| same_path(home, dir) || strictly_inside(home, dir)) {
        return Some("the directory is the user's home or holds it");
    }
    let touches = |other: &Path| {
        same_path(other, dir) || strictly_inside(other, dir) || strictly_inside(dir, other)
    };
    if workload_home.is_some_and(touches) {
        return Some("the directory is, holds or is inside the workload's home");
    }
    if grants.iter().any(|grant| touches(grant)) {
        return Some("the directory is, holds or is inside a read-write grant");
    }
    None
}

/// Whether `dir` is one of Agent Harbor's own directories: an
/// `agent-harbor` directory, or the `credentials` directory in one.
fn is_agent_harbor_dir(dir: &Path) -> bool {
    let parts = components(dir);
    match parts.as_slice() {
        [.., last] if last == "agent-harbor" => true,
        [.., app, last] => app == "agent-harbor" && last == "credentials",
        _ => false,
    }
}

/// `path`'s text without a Win32 verbatim prefix: `\\?\UNC\server\share` is
/// `\\server\share`, `\\?\C:\x` (or `\\.\`, `\??\`) is `C:\x`.
fn without_verbatim_prefix(text: &str) -> String {
    for unc in [r"\\?\UNC\", r"\\?\unc\", r"\??\UNC\"] {
        if let Some(rest) = text.strip_prefix(unc) {
            return format!(r"\\{rest}");
        }
    }
    for prefix in [r"\\?\", r"\\.\", r"\??\"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    text.to_string()
}

/// Whether `path` is a UNC path (`\\server\share\...`, any prefix form).
fn is_unc(path: &Path) -> bool {
    let text = without_verbatim_prefix(&path.to_string_lossy());
    text.starts_with(r"\\") || text.starts_with("//")
}

/// The components of `path` the Windows way: without a verbatim prefix, split
/// at either separator, empty and `.` components dropped, ASCII lower-cased.
fn components(path: &Path) -> Vec<String> {
    without_verbatim_prefix(&path.to_string_lossy())
        .split(['\\', '/'])
        .filter(|c| !c.is_empty() && *c != ".")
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

// The sandbox SID (SEC-699, SEC-761): one derivation for every holder of
// Agent Harbor state that denies the sandbox.

/// The identifier authority of the derived SIDs:
/// `SECURITY_RESOURCE_MANAGER_AUTHORITY` (5-9), whose SIDs belong to no
/// account and to no well-known group.
const DERIVED_SID_AUTHORITY: [u8; 6] = [0, 0, 0, 0, 0, 9];

/// A domain separator, so these SIDs never coincide with another derivation.
const DERIVED_SID_CONTEXT: &[u8] = b"agent-harbor/windows-sandbox-sid/v1\0";

/// The binary SID derived from `label`: `S-1-9-a-b-c-d`, the four
/// sub-authorities the first 16 bytes of SHA-256 over the label.
pub fn derived_sid(label: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(DERIVED_SID_CONTEXT);
    hasher.update(label.as_bytes());
    let digest = hasher.finalize();
    let mut sid = Vec::with_capacity(8 + 16);
    sid.push(1); // revision
    sid.push(4); // sub-authority count
    sid.extend_from_slice(&DERIVED_SID_AUTHORITY);
    sid.extend_from_slice(&digest[..16]);
    sid
}

/// The SID every Windows sandbox token restricts to and every hidden path
/// denies.
pub fn hidden_sid() -> Vec<u8> {
    derived_sid("hidden")
}

/// `sid` in the `S-1-…` string form, for messages.
pub fn sid_string(sid: &[u8]) -> String {
    if sid.len() < 8 {
        return "S-?".to_string();
    }
    let authority = sid[2..8].iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
    let mut out = format!("S-{}-{authority}", sid[0]);
    for chunk in sid[8..].chunks_exact(4) {
        let value = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        out.push_str(&format!("-{value}"));
    }
    out
}

#[cfg(test)]
#[path = "windows_state_hiding/tests.rs"]
mod tests;
