// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launched agent's own directories in the home, and which of them a
//! dynamic-mode sandbox binds read-write. They live here to keep `start.rs`
//! within the repository's file-size limit.

use super::*;

/// The launched agent's configuration directory and the directories holding
/// its credential files in `home` (never `home` itself).
pub(crate) fn agent_live_directories(executor: &dyn AgentExecutor, home: &Path) -> Vec<PathBuf> {
    let mut directories = vec![executor.config_dir(home)];
    directories.extend(
        executor
            .credential_paths()
            .into_iter()
            .filter_map(|credential| home.join(credential).parent().map(Path::to_path_buf))
            .filter(|parent| parent != home),
    );
    directories
}

/// The agent's own directories a dynamic-mode sandbox with the host's home
/// keeps writable on the host (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`
/// §5.4.3): [`agent_live_directories`] and its state directory in `home`.
/// A missing one is created on the host first (mode `0700`), so that a
/// first login there is kept; one that is a symbolic link is bound at its
/// target, unless the target is a home or contains one. A file at the top
/// of the home (Claude Code's `~/.claude.json`) is not one: an agent saves
/// it by renaming a new copy over it, which a bind refuses, so it stays in
/// the home layer. `state_root` is the managed state root the launch
/// resolved (`AH_HOME`, else `~/.agent-harbor`), which the environment may
/// no longer name; a directory leading into it is not bound either.
#[cfg(target_os = "linux")]
pub(crate) fn agent_own_directories_to_bind(
    executor: &dyn AgentExecutor,
    home: &Path,
    state_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut directories = agent_live_directories(executor, home);
    directories.push(executor.state_dir(home));
    let homes = [
        home.to_path_buf(),
        std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf()),
    ];
    let mut binds: Vec<PathBuf> = Vec::new();
    for directory in directories {
        if !directory.starts_with(home) || directory == home {
            continue;
        }
        if std::fs::symlink_metadata(&directory).is_err() {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            if let Err(error) = builder.create(&directory) {
                tracing::warn!(
                    path = %directory.display(),
                    %error,
                    "cannot create the agent's directory on the host; its writes stay in the \
                     home layer"
                );
                continue;
            }
        }
        let Ok(target) = std::fs::canonicalize(&directory) else {
            continue;
        };
        if !target.is_dir() || homes.iter().any(|home| home.starts_with(&target)) {
            continue;
        }
        // A link aimed at Agent Harbor's own state would make it writable.
        if let Some(protected) = crate::sandbox::agent_harbor_state_overlap(
            &target,
            |key| std::env::var(key).ok(),
            &state_root.map(Path::to_path_buf).into_iter().collect::<Vec<_>>(),
        ) {
            tracing::warn!(
                path = %directory.display(),
                target = %target.display(),
                protected = %protected.display(),
                "the agent's directory leads into Agent Harbor's state; it is not bound, and its \
                 writes stay in the home layer"
            );
            continue;
        }
        if !binds.contains(&target) {
            binds.push(target);
        }
    }
    binds
}
