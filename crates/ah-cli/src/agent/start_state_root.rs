// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The root of Agent Harbor's own on-disk state, and the checks on the
//! directories under it that a sandboxed launch binds back in: the agent's
//! managed home, the session's agent-config directory and the folders of the
//! Extensions the launch runs. They live here to keep `start.rs` within the
//! repository's file-size limit.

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

    /// Refuse a dynamic-mode launch with the host's home whose agent keeps
    /// its configuration, login or state in a directory the sandbox keeps
    /// from the session (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`
    /// §5.4.3): the agent could read neither its login nor its prompt there,
    /// and a login made in the session would be lost. Runs before the
    /// launch writes anything for the agent. `state_root` is the managed
    /// state root this launch resolved.
    pub(super) fn check_agent_directories(
        &self,
        config: &AgentLaunchConfig,
        state_root: Option<&Path>,
    ) -> anyhow::Result<()> {
        if self.home_isolation.enabled()
            || self.sandbox_mode() == crate::sandbox::SandboxModeArg::Static
        {
            return Ok(());
        }
        let Some(executor) = local_agent_executor(self.agent) else {
            return Ok(());
        };
        let mut directories = agent_live_directories(executor.as_ref(), &config.home_dir);
        directories.push(executor.state_dir(&config.home_dir));
        let mut state =
            crate::sandbox::agent_harbor_state_dirs(&|key: &str| std::env::var(key).ok());
        state.extend(state_root.map(Path::to_path_buf));
        let mut grants = self.sandbox_rw_paths();
        grants.extend(self.directory_exposure.read_write.iter().cloned());
        grants.push(config.working_dir.clone());
        if let Some((directory, held_by)) =
            agent_directory_in_state(&directories, &config.home_dir, &state, &grants)
        {
            anyhow::bail!(
                "refusing to start the agent: its directory {} leads into {}, which holds Agent \
                 Harbor's own state and is kept from a sandboxed session. Move the agent's \
                 directory out of it, or launch without --home-isolation host",
                directory.display(),
                held_by.display()
            );
        }
        Ok(())
    }
}

/// The first of an agent's `directories` that is, or lies in, one of Agent
/// Harbor's `state` directories, with that directory; every path is compared
/// with its symbolic links resolved. A directory that does not exist counts
/// where its nearest existing parent lies, since it would be created there.
///
/// Two cases are not reported, because the session sees the directory: a
/// state directory that also holds `home` (its entries are hidden one by
/// one), and a directory in one of the launch's `grants` inside the state
/// directory (a grant is carried across the hiding).
#[cfg(target_os = "linux")]
pub(crate) fn agent_directory_in_state(
    directories: &[PathBuf],
    home: &Path,
    state: &[PathBuf],
    grants: &[PathBuf],
) -> Option<(PathBuf, PathBuf)> {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let home = real(home);
    let grants: Vec<PathBuf> = grants.iter().map(|grant| real(grant)).collect();
    directories.iter().find_map(|directory| {
        let target = directory.ancestors().find_map(|path| std::fs::canonicalize(path).ok())?;
        let held_by = state.iter().find(|held_by| {
            let root = real(held_by);
            let granted =
                grants.iter().any(|grant| grant.starts_with(&root) && target.starts_with(grant));
            target.starts_with(&root) && !home.starts_with(&root) && !granted
        })?;
        Some((directory.clone(), held_by.clone()))
    })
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

/// Add to `read_only_paths` the folder of each Extension the launch runs
/// (`ExtensionsTeardownGuard::extension_dirs`) that lies in the managed state
/// root `root`, which the sandbox hides whole. A program that an Extension's
/// MCP server or hook names by its path then starts in the sandbox; the store
/// around the folder and the folders of other Extensions stay hidden. A folder
/// elsewhere is not hidden with the root, and nothing is added for it.
///
/// The folder must pass [`own_session_dir_bindable`], so one that is itself a
/// symbolic link is not bound, nor is what it leads to. With the links above
/// it resolved it must lie where the root keeps Extensions
/// ([`is_extension_place`]), so a store that is a link to another part of the
/// root opens nothing there. It is added in its
/// resolved form, the only one a read-only bind takes
/// (`sandbox_fs::FilesystemConfig::readonly_bind_mounts`); the way through a
/// linked root still leads there.
#[cfg(target_os = "linux")]
pub(crate) fn bind_extension_dirs(
    launch: Option<&crate::agent::extensions_launch::ExtensionsTeardownGuard>,
    root: Option<&Path>,
    read_only_paths: &mut Vec<PathBuf>,
) {
    let (Some(launch), Some(root)) = (launch, root) else {
        return;
    };
    let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    for dir in launch.extension_dirs() {
        let resolved = std::fs::canonicalize(dir);
        let leads_into_root = resolved.as_ref().is_ok_and(|real| real.starts_with(&real_root));
        if !dir.starts_with(root) && !leads_into_root {
            continue;
        }
        let bindable = own_session_dir_bindable(dir, Some(root))
            .and_then(|()| resolved.map_err(|e| format!("resolve: {e}")))
            .and_then(|real| {
                if real.strip_prefix(&real_root).is_ok_and(is_extension_place) {
                    Ok(real)
                } else {
                    Err(format!("{} is no place for Extensions", real.display()))
                }
            });
        match bindable {
            Ok(real) => {
                if !read_only_paths.contains(&real) {
                    read_only_paths.push(real);
                }
            }
            Err(reason) => tracing::warn!(
                dir = %dir.display(),
                reason,
                "the folder of an Extension is not bound into the sandbox; it stays hidden from the agent"
            ),
        }
    }
}

/// Whether `below`, a path relative to the managed state root, is the folder of
/// one Extension: in the store or its older name (`ah_extensions::store`), or
/// in the copies of the built-in ones (`ah_extensions::builtin`).
#[cfg(target_os = "linux")]
fn is_extension_place(below: &Path) -> bool {
    let names: Vec<_> = below.components().map(|part| part.as_os_str().to_str()).collect();
    matches!(
        names.as_slice(),
        [Some("extensions" | "extras"), Some(_)]
            | [Some("cache"), Some("builtin-extensions"), Some(_), Some(_)]
    )
}

#[cfg(all(test, target_os = "linux"))]
mod extension_dirs_tests {
    use super::bind_extension_dirs;
    use crate::agent::extensions_launch::ExtensionsTeardownGuard;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    /// A scratch directory (resolved) and the state root `root` in it.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let scratch = tempfile::tempdir().expect("scratch");
        let base = scratch.path().canonicalize().expect("resolved scratch");
        let root = base.join("root");
        std::fs::create_dir(&root).expect("root");
        (scratch, base, root)
    }

    fn folder(path: PathBuf) -> PathBuf {
        std::fs::create_dir_all(&path).expect("folder");
        path
    }

    fn bound(dirs: &[&Path], root: &Path, mut given: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut launch = ExtensionsTeardownGuard::for_injected(Vec::new());
        launch.run_from(dirs.iter().map(|dir| dir.to_path_buf()));
        bind_extension_dirs(Some(&launch), Some(root), &mut given);
        given
    }

    #[test]
    fn the_folders_the_launch_runs_from_are_bound() {
        let (_scratch, _base, root) = fixture();
        let tool = folder(root.join("extensions/tool"));
        folder(root.join("extensions/other"));
        let built_in = folder(root.join("cache/builtin-extensions/0a1b/practice"));
        assert_eq!(
            bound(&[&tool, &built_in], &root, Vec::new()),
            [tool, built_in],
            "each folder of the launch must be bound, and nothing beside it"
        );
    }

    #[test]
    fn a_folder_that_is_given_already_is_not_added_again() {
        let (_scratch, _base, root) = fixture();
        let tool = folder(root.join("extensions/tool"));
        assert_eq!(
            bound(&[&tool], &root, vec![tool.clone()]),
            [tool],
            "a folder must be in the list once"
        );
    }

    #[test]
    fn a_folder_outside_the_root_is_left_alone() {
        let (_scratch, base, root) = fixture();
        let tool = folder(base.join("config/extensions/tool"));
        assert_eq!(bound(&[&tool], &root, Vec::new()), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_link_in_the_store_is_not_followed() {
        let (_scratch, base, root) = fixture();
        folder(root.join("extensions"));
        let link = root.join("extensions/linked");
        for target in [
            folder(root.join("extensions/other")),
            folder(base.join("outside/linked")),
        ] {
            let _ = std::fs::remove_file(&link);
            symlink(&target, &link).expect("link");
            assert_eq!(
                bound(&[&link], &root, Vec::new()),
                Vec::<PathBuf>::new(),
                "neither a link nor what it leads to may be bound"
            );
        }
    }

    #[test]
    fn a_store_that_links_to_another_part_of_the_root_opens_nothing() {
        let (_scratch, _base, root) = fixture();
        folder(root.join("agents/codex"));
        symlink(root.join("agents"), root.join("extensions")).expect("link");
        assert_eq!(
            bound(&[&root.join("extensions/codex")], &root, Vec::new()),
            Vec::<PathBuf>::new(),
            "only a place for Extensions may be bound"
        );
    }

    #[test]
    fn a_folder_reached_through_a_linked_root_is_bound_where_it_lies() {
        let (_scratch, base, root) = fixture();
        let tool = folder(root.join("extensions/tool"));
        let linked = base.join("linked-root");
        symlink(&root, &linked).expect("link");
        assert_eq!(
            bound(&[&linked.join("extensions/tool")], &linked, Vec::new()),
            std::slice::from_ref(&tool),
            "the folder must be bound in its resolved form"
        );
        assert_eq!(
            bound(&[&linked.join("extensions/tool")], &root, Vec::new()),
            [tool],
            "a store that leads into the root must be recognized"
        );
    }
}
