// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The root of Agent Harbor's own on-disk state, and the checks on the
//! directories under it that a sandboxed launch binds back in: the agent's
//! managed home and the session's agent-config directory. They live here to keep `start.rs` within the repository's
//! file-size limit.

use super::*;

/// Root of Agent Harbor's own on-disk state — `$AH_HOME`, or `~/.agent-harbor`.
///
/// This is a **write** root: AH-managed agent HOMEs hang off it
/// ([`AgentStartArgs::managed_agent_home_path`]), and launching an agent
/// materializes seeded configuration and projected credentials underneath —
/// including `.claude.json`, `.codex/auth.json` and the agent's other native
/// credential files.
///
/// The home therefore has to come from [`ah_core::resolve_effective_user_home`]
/// and not from `dirs::home_dir()`. On Windows `dirs::home_dir()` is
/// `SHGetKnownFolderPath(FOLDERID_Profile)`, which ignores `HOME` and
/// `USERPROFILE`: a test that isolated itself by exporting those two variables
/// would still have this function hand it the developer's real profile, and the
/// launch would write agent state into it. That asymmetry is invisible on Linux,
/// where `dirs::home_dir()` reads `$HOME` and the same test is genuinely
/// isolated. See `ah_core::user_home` for the measured behavior, and
/// `AgentStartArgs::build_agent_config` for the sibling `--home-isolation host`
/// path that was fixed for the same reason after the 2026-07-17 incident.
///
/// An unresolvable home is an error rather than a `/tmp` guess: `/tmp` is not a
/// real location on Windows, and quietly writing an agent HOME (with projected
/// credentials in it) somewhere other than where the operator will look for it
/// is worse than refusing to launch.
///
/// The root is absolute: a relative `AH_HOME` is resolved against the current
/// directory, because the agent's `HOME` and the sandbox's mounts are built
/// from it and neither can be relative. It has no `..` for the same reason.
pub(crate) fn ah_managed_state_root() -> anyhow::Result<PathBuf> {
    if let Some(ah_home) = std::env::var_os("AH_HOME").filter(|value| !value.is_empty()) {
        let root = std::path::absolute(&ah_home).with_context(|| {
            format!(
                "cannot resolve AH_HOME '{}' against the current directory",
                Path::new(&ah_home).display()
            )
        })?;
        return Ok(without_parent_components(&root));
    }

    let home = ah_core::resolve_effective_user_home().ok_or_else(|| {
        anyhow::anyhow!(
            "Could not determine a home directory for Agent Harbor state. Set AH_HOME to an \
             explicit directory, or ensure HOME/USERPROFILE names an existing path."
        )
    })?;
    Ok(home.join(ah_domain_types::agent_harbor_state::MANAGED_STATE_DIR_NAME))
}

/// `path` with every `..` resolved to the parent of the directory a symbolic
/// link leads to, not of the link. A name before a `..` that cannot be resolved
/// (a directory that does not exist) is dropped with it.
fn without_parent_components(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        if component == std::path::Component::ParentDir {
            resolved = std::fs::canonicalize(&resolved).unwrap_or(resolved);
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    resolved
}

#[cfg(target_os = "linux")]
impl AgentStartArgs {
    /// The managed state root this launch's local sandbox hides; `None`
    /// without a local sandbox. A root that cannot be resolved refuses the
    /// launch: the sandbox could not hide it.
    ///
    /// `AH_HOME`, when set, is made absolute in this process's environment
    /// too. What reads it later (the daemon directory, whose entries the
    /// sandbox hides, and a launch re-run inside a branch view, which starts
    /// in another directory) then names the same root.
    pub(super) fn state_root_to_hide(&self) -> anyhow::Result<Option<PathBuf>> {
        if !self.sandboxed_locally() {
            return Ok(None);
        }
        let root = ah_managed_state_root().context(
            "refusing to start the agent: the directory that holds Agent Harbor's state cannot \
             be resolved, so the sandbox could not hide it",
        )?;
        if std::env::var_os("AH_HOME").is_some_and(|value| !value.is_empty()) {
            std::env::set_var("AH_HOME", &root);
        }
        Ok(Some(root))
    }
}

/// Refuse a managed home `home` that is not at its own place below the managed
/// state root `root`: the sandbox binds the home read-write into a view that
/// hides the root, so neither the home nor a directory between the root and it
/// may be a symbolic link. The root itself may be reached through one. A home
/// that does not exist yet passes; the launch creates it in place.
#[cfg(target_os = "linux")]
pub(crate) fn check_managed_home(home: &Path, root: Option<&Path>) -> anyhow::Result<()> {
    let below = root.and_then(|root| Some((root, home.strip_prefix(root).ok()?)));
    let Some((root, below)) = below.filter(|(_, below)| {
        below.components().next().is_some()
            && below.components().all(|c| matches!(c, std::path::Component::Normal(_)))
    }) else {
        anyhow::bail!(
            "refusing to start the agent: its managed home {} is not inside the managed state root",
            home.display()
        );
    };
    let mut path = root.to_path_buf();
    for component in below.components() {
        path.push(component);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => anyhow::bail!(
                "refusing to start the agent: {} must be a directory of its own, not a symbolic \
                 link or a file, because the agent's managed home is there",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "refusing to start the agent: cannot check {}",
                        path.display()
                    )
                });
            }
        }
    }
    Ok(())
}

/// Whether `dir`, this launch's own agent-config session directory,
/// may be bound read-only into a sandbox that hides the managed state root
/// `root` whole. It must be a real directory: opened without following a
/// symlink in its last component
/// (`ah_fs_snapshots_daemon::containment::open_dir_nofollow`), owned by this
/// process's effective user, and, with every symlink above it resolved,
/// inside `root` resolved the same way and the very directory that was
/// opened. Anything else (a symlink, a foreign-owned directory, an ancestor
/// link leading out of the root) is refused with the reason, and the launch
/// binds nothing for it.
#[cfg(target_os = "linux")]
pub(crate) fn own_session_dir_bindable(dir: &Path, root: Option<&Path>) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    let opened = ah_fs_snapshots_daemon::containment::open_dir_nofollow(dir)
        .map_err(|e| format!("not a directory reached without a final symlink: {e}"))?;
    let meta = std::fs::File::from(opened).metadata().map_err(|e| format!("fstat: {e}"))?;
    let euid = nix::unistd::geteuid().as_raw();
    if meta.uid() != euid {
        return Err(format!("owned by uid {}, not by uid {euid}", meta.uid()));
    }
    let root = root.ok_or_else(|| "no managed state root to bind it under".to_string())?;
    let resolve = |path: &Path| {
        std::fs::canonicalize(path).map_err(|e| format!("resolve {}: {e}", path.display()))
    };
    let (real_dir, real_root) = (resolve(dir)?, resolve(root)?);
    if !real_dir.starts_with(&real_root) || real_dir == real_root {
        return Err(format!(
            "resolves to {}, not strictly inside the managed state root {}",
            real_dir.display(),
            real_root.display()
        ));
    }
    let at_path = std::fs::metadata(&real_dir).map_err(|e| format!("stat: {e}"))?;
    if (at_path.dev(), at_path.ino()) != (meta.dev(), meta.ino()) {
        return Err("changed while it was checked".to_string());
    }
    Ok(())
}
