// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Entering an AgentHarborFS interpose branch: `ah branch exec` (and so
//! `enter`, `create --exec` and the `[branch] post-create` hook) starts its
//! command **bound** to the branch.
//!
//! An interpose branch has no directory a plain process could enter. Only a
//! process the interpose shim binds to it sees it, at the source path
//! (`specs/CLI/snapshot.md` § `ah branch exec`, "Branches isolated by process
//! interposition"; `specs/AgentHarborFS/AgentHarborFS.md` § Interpose). The
//! launcher therefore:
//!
//! - refuses, with exit `1`, a branch whose daemon cannot be reached or does
//!   not hold it, naming the branch and the daemon (binding fails closed; the
//!   shim fails a process's filesystem calls when its own bind fails);
//! - refuses, with exit `126`, a command the shim cannot load into
//!   (`ah_unix_image`): it would run unbound and write into the source;
//! - starts the command with the shim preloaded (`LD_PRELOAD` /
//!   `DYLD_INSERT_LIBRARIES`), the daemon endpoint
//!   (`AGENTHARBORFS_INTERPOSE_SOCKET`) and the daemon branch id
//!   (`AGENTHARBORFS_BRANCH_ID`), at the source path, so the shim binds it
//!   before its first filesystem call, and every descendant inherits the
//!   binding with the environment;
//! - on macOS puts the packaged `sandbox-tools` first on `PATH`, so `sh`,
//!   `git` and the core utilities resolve to images the shim loads into.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::branch_context::{
    BINDING_INTERPOSE, ENV_BRANCH_BINDING, ENV_INTERPOSE_BRANCH_ID, ENV_INTERPOSE_SOCKET,
    InterposeView, SpawnFailure,
};

/// The interpose shim's preload variable on this platform.
const PRELOAD_VAR: &str = if cfg!(target_os = "macos") {
    "DYLD_INSERT_LIBRARIES"
} else {
    "LD_PRELOAD"
};

/// Replace this process with `argv`, bound to the interpose branch `view`,
/// running in `cwd` (a path under the source). Returns only on failure: a
/// [`SpawnFailure`] (exit `126`/`127`) when the command cannot be started,
/// any other error (exit `1`) when the branch cannot be bound.
pub fn exec_bound(
    branch_id: &str,
    view: &InterposeView,
    cwd: &Path,
    argv: &[OsString],
) -> Result<std::convert::Infallible> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        ensure_served(branch_id, view)?;
        let shim = crate::sandbox::find_agentharborfs_interpose_shim().with_context(|| {
            format!(
                "branch {branch_id} is an AgentHarborFS interpose branch, and the interpose shim \
                 (libagentharborfs_interpose_shim) that binds a process to it is not installed; \
                 nothing was started"
            )
        })?;
        let path_var = launch_path_var();
        refuse_unloadable(&argv[0], cwd, path_var.as_ref())?;
        export_binding_env(view, &shim, path_var);
        crate::branch_context::exec_at_path(cwd, argv)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (view, cwd, argv);
        bail!(
            "branch {branch_id} is an AgentHarborFS interpose branch; AgentHarborFS interpose \
             branches on Windows need a long-lived interpose daemon, which is not available yet"
        )
    }
}

/// Refuse, before anything starts, a branch the daemon does not serve: the
/// endpoint is gone, does not answer, or does not hold the branch.
fn ensure_served(branch_id: &str, view: &InterposeView) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let served =
            ah_fs_snapshots::interpose_branch_is_served(&view.endpoint, &view.daemon_branch_id)
                .with_context(|| {
                    format!(
                        "cannot bind to branch {branch_id}: the AgentHarborFS daemon at {} that \
                         serves it does not answer",
                        view.endpoint.display()
                    )
                })?;
        if !served {
            bail!(
                "cannot bind to branch {branch_id}: the AgentHarborFS daemon at {} does not hold \
                 its interpose branch {}; nothing was started",
                view.endpoint.display(),
                view.daemon_branch_id
            );
        }
    }
    let _ = (branch_id, view);
    Ok(())
}

/// The `PATH` the bound command is started with: this process's, with the
/// packaged `sandbox-tools` first on macOS.
fn launch_path_var() -> Option<OsString> {
    let current = std::env::var_os("PATH");
    #[cfg(target_os = "macos")]
    {
        if let Some(tools) = crate::sandbox::discover_sandbox_tools_dir() {
            let mut dirs = vec![tools];
            if let Some(current) = &current {
                dirs.extend(std::env::split_paths(current));
            }
            return std::env::join_paths(dirs).ok().or(current);
        }
    }
    current
}

/// Exit `126` (as a shell does for "found but cannot run") when `program`
/// resolves to an image the shim cannot load into.
fn refuse_unloadable(program: &OsString, cwd: &Path, path_var: Option<&OsString>) -> Result<()> {
    let Some(image) = resolve_program(program, cwd, path_var) else {
        // Not found: `exec` reports it as 127.
        return Ok(());
    };
    match ah_unix_image::shim_cannot_load(&image) {
        Ok(Some(unloadable)) => Err(anyhow::Error::new(SpawnFailure {
            program: program.clone(),
            code: 126,
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                unloadable.to_string(),
            ),
        })),
        // Unreadable: `exec` reports why it cannot run it.
        Ok(None) | Err(_) => Ok(()),
    }
}

/// Where `execvp` would find `program`: as given when it names a path
/// (relative to `cwd`), else the first executable file of that name on
/// `path_var`.
fn resolve_program(program: &OsString, cwd: &Path, path_var: Option<&OsString>) -> Option<PathBuf> {
    let as_path = Path::new(program);
    if as_path.components().count() > 1 || program.to_string_lossy().contains('/') {
        return Some(if as_path.is_absolute() {
            as_path.to_path_buf()
        } else {
            cwd.join(as_path)
        });
    }
    std::env::split_paths(path_var?)
        .map(|dir| dir.join(as_path))
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// The environment a bound process starts with: the shim preloaded, the
/// daemon endpoint and branch, the workspace root and (when it is a
/// directory apart from the source) the path-mirrored upper. `None` removes
/// the variable.
fn binding_env(
    view: &InterposeView,
    shim: &Path,
    path_var: Option<OsString>,
) -> Vec<(&'static str, Option<OsString>)> {
    let preload = match std::env::var_os(PRELOAD_VAR).filter(|value| !value.is_empty()) {
        Some(existing) if std::env::split_paths(&existing).any(|entry| entry.as_path() == shim) => {
            existing
        }
        Some(existing) => {
            let mut merged = shim.as_os_str().to_os_string();
            merged.push(":");
            merged.push(existing);
            merged
        }
        None => shim.as_os_str().to_os_string(),
    };
    // The path-mirrored upper is named only when it is a directory apart from
    // the source: the shim treats a workspace and an upper that are one
    // directory as a bind and repeats operations on the host there.
    let upper = (view.upper_path != view.source_path).then(|| view.upper_path.clone().into());
    // A store-backed session (the supervisor's, on Linux) serves each branch
    // also through its branch view, `<view root>/branches/<daemon branch>`,
    // which the provider reported as the branch's upper. The shim executes
    // through it and must not repeat operations on the host
    // (`AgentHarborFS-Persistence.md` § The interpose transport), as
    // `ah sandbox` tells it with `AGENTHARBORFS_INTERPOSE_BRANCH_VIEW`.
    let branch_view = (view.upper_path != view.source_path
        && view.upper_path.ends_with(Path::new("branches").join(&view.daemon_branch_id)))
    .then(|| view.upper_path.clone().into_os_string());
    let mut env = vec![
        (PRELOAD_VAR, Some(preload)),
        (
            ENV_INTERPOSE_SOCKET,
            Some(view.endpoint.clone().into_os_string()),
        ),
        (
            ENV_INTERPOSE_BRANCH_ID,
            Some(OsString::from(&view.daemon_branch_id)),
        ),
        ("AGENTHARBORFS_INTERPOSE_ENABLED", Some(OsString::from("1"))),
        // Filesystem isolation of the source only: paths outside it are the
        // host's, served natively (the branch's path policy says the same
        // to the daemon). A sandbox started inside confines them itself.
        (
            "AGENTHARBORFS_INTERPOSE_HOST_OUTSIDE_WORKSPACE",
            Some(OsString::from("1")),
        ),
        (
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            Some(view.source_path.clone().into_os_string()),
        ),
        ("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT", upper),
        // This branch's view, or none: an outer one must not describe it.
        ("AGENTHARBORFS_INTERPOSE_BRANCH_VIEW", branch_view),
        (ENV_BRANCH_BINDING, Some(OsString::from(BINDING_INTERPOSE))),
    ];
    if let Some(path_var) = path_var {
        env.push(("PATH", Some(path_var)));
    }
    env
}

/// Export the binding into this process's environment, which the command
/// (it replaces this process) and every descendant inherit.
fn export_binding_env(view: &InterposeView, shim: &Path, path_var: Option<OsString>) {
    // Safety: `ah` is about to replace itself with the command; nothing else
    // reads the environment concurrently at this point.
    unsafe {
        for (key, value) in binding_env(view, shim, path_var) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Prepare `command` (whose program is `program`) to start bound to the
/// interpose branch `view`, in `cwd`: the checks and environment of
/// [`exec_bound`], for a launcher that waits for the command (the
/// `[branch] post-create` hook) rather than becoming it.
pub fn bind_command(
    branch_id: &str,
    view: &InterposeView,
    cwd: &Path,
    program: &OsString,
    command: &mut std::process::Command,
) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        ensure_served(branch_id, view)?;
        let shim = crate::sandbox::find_agentharborfs_interpose_shim().with_context(|| {
            format!(
                "branch {branch_id} is an AgentHarborFS interpose branch, and the interpose shim \
                 (libagentharborfs_interpose_shim) that binds a process to it is not installed"
            )
        })?;
        let path_var = launch_path_var();
        refuse_unloadable(program, cwd, path_var.as_ref())?;
        for (key, value) in binding_env(view, &shim, path_var) {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command.current_dir(cwd);
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (view, cwd, program, command);
        bail!(
            "branch {branch_id} is an AgentHarborFS interpose branch; AgentHarborFS interpose \
             branches on Windows need a long-lived interpose daemon, which is not available yet"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_resolved_as_execvp_would() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let tool = bin.join("tool");
        std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_var = OsString::from(bin.as_os_str());
        assert_eq!(
            resolve_program(&OsString::from("tool"), dir.path(), Some(&path_var)),
            Some(tool.clone())
        );
        assert_eq!(
            resolve_program(&OsString::from("./bin/tool"), dir.path(), None),
            Some(dir.path().join("./bin/tool"))
        );
        assert_eq!(
            resolve_program(&OsString::from("absent"), dir.path(), Some(&path_var)),
            None
        );
    }
}
