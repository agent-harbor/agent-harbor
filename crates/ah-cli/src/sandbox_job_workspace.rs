// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The working directory a `local-sandbox` job may name
//! (`specs/REST-Service/Direct-Sandbox-Launch.md`, `workingDirectory`).
//!
//! A job runs as the daemon's account, in the directory its request names,
//! with that directory writable. So the per-user daemon admits only a
//! directory that, resolved, lies at or below one of its workspace roots
//! (`[sandbox-jobs] workspace-roots`, host layers only, else the account's
//! passwd home); that is a real directory owned by the account and not
//! writable by its group or others, as is every directory from the root down
//! to it; and that is not, is not inside and does not contain one of the
//! daemon's own directories or a path a sandbox hides. The workspace the
//! launcher makes writable for a job started there (the nearest enclosing
//! workspace marker, else the Git worktree, else the directory itself) must
//! pass the same checks. Under the default root (the passwd home, when the
//! key is unset) a directory, or its workspace, whose path below the home
//! has a part beginning with a dot, or that is `~/bin` or inside it, is
//! refused too: those hold what runs outside every sandbox
//! (`~/.config/systemd/user`, `~/.config/autostart`, `~/.local/bin`). A
//! named root admits them. The directory is opened once, component by
//! component without following a link, and the job's launcher starts in that
//! open directory ([`OpenedWorkingDirectory`]).

use std::ffi::CString;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ah_rest_server::sandbox_jobs::{OpenedWorkingDirectory, WorkingDirectoryGate};

use crate::server::executor_workspace::{WorkspaceRootPolicy, path_is_within};

/// Where the roots are in the resolved host configuration.
pub const WORKSPACE_ROOTS_POINTER: &str = "/sandbox-jobs/workspace-roots";

/// The directories jobs may be started in: the `sandbox-jobs.workspace-roots`
/// key of `resolved_config` when it is set (its absolute entries; a relative
/// one is ignored and logged, and a value that is not an array admits none),
/// else `passwd_home`, the account's home as its passwd entry gives it.
pub fn workspace_roots(
    resolved_config: &serde_json::Value,
    passwd_home: Option<&Path>,
) -> Vec<PathBuf> {
    match resolved_config.pointer(WORKSPACE_ROOTS_POINTER) {
        None | Some(serde_json::Value::Null) => passwd_home.map(Path::to_path_buf).into_iter().collect(),
        Some(serde_json::Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| {
                let root = entry.as_str().map(PathBuf::from).filter(|root| root.is_absolute());
                if root.is_none() {
                    tracing::warn!(
                        component = "sandbox-jobs",
                        "sandbox-jobs.workspace-roots entries are absolute path strings; ignoring one"
                    );
                }
                root
            })
            .collect(),
        Some(_) => {
            tracing::warn!(
                component = "sandbox-jobs",
                "sandbox-jobs.workspace-roots is an array of absolute paths; ignoring it, so no \
                 workingDirectory is admitted"
            );
            Vec::new()
        }
    }
}

/// The daemon's own directories and the paths a sandbox hides, none of which
/// a job's working directory may be, be inside, or contain: the daemon's
/// state directory (its database, its capability key and the jobs folder,
/// which lies in it), the Agent Harbor state roots, the configuration
/// directories and files, the sensitive-path set, and the credential folders
/// a sandbox hides under a home
/// ([`ah_domain_types::agent_harbor_state::HOME_CREDENTIAL_FOLDERS`]: `~/.ssh`,
/// `~/.gnupg`, ...), each from the daemon's environment and from the
/// account's own home (`passwd_home`, its password-database entry), whatever
/// `HOME` and the XDG variables say.
///
/// The jobs folder itself, and every folder in it, the server refuses on its
/// own for every substrate (`Ledger::holds` in ah-rest-server); a folder
/// above it is or contains the state directory and is refused here.
pub fn protected_directories(passwd_home: Option<&Path>) -> Vec<PathBuf> {
    use ah_domain_types::agent_harbor_state as state;
    let env = |key: &str| std::env::var_os(key);
    let daemon_dir = crate::sandbox_jobs::daemon_sandbox_state_dir();
    let mut out = vec![daemon_dir.clone()];
    out.extend(state::linux_state_roots_to_hide_with_account(
        &env,
        Some(&daemon_dir),
        passwd_home,
    ));
    let worktree_suffix = ah_domain_types::workspace::get_worktree_suffix();
    let config = state::agent_harbor_protected_config_with_account(
        state::StatePlatform::current(),
        &env,
        None,
        worktree_suffix.as_deref(),
        passwd_home,
    );
    out.extend(config.all().cloned());
    out.extend(state::host_agent_harbor_sensitive_paths());
    for home in state::homes_to_hide_in(&env, passwd_home) {
        out.extend(state::home_credential_folders(&home));
    }
    let system_config = config_core::paths::system_config_path();
    for file in [
        config_core::paths::resolve_user_config_path(&system_config),
        system_config,
    ] {
        if let Some(parent) = file.parent().filter(|parent| parent.parent().is_some()) {
            out.push(parent.to_path_buf());
        }
        out.push(file);
    }
    out
}

/// The default root: `passwd_home` when `resolved_config` leaves
/// `sandbox-jobs.workspace-roots` unset, so that [`workspace_roots`] falls
/// back to it; `None` when the key names the roots.
pub fn default_workspace_root(
    resolved_config: &serde_json::Value,
    passwd_home: Option<&Path>,
) -> Option<PathBuf> {
    match resolved_config.pointer(WORKSPACE_ROOTS_POINTER) {
        None | Some(serde_json::Value::Null) => passwd_home.map(Path::to_path_buf),
        Some(_) => None,
    }
}

/// The gate the per-user daemon installs
/// ([`ah_rest_server::sandbox_jobs::SandboxJobConfig::working_directory_gate`]).
///
/// When the account's own home cannot be looked up, the gate admits no
/// working directory: the directories it protects under that home would be
/// unknown.
pub fn production_gate() -> WorkingDirectoryGate {
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    gate_for_lookup(
        ah_domain_types::agent_harbor_state::account_home_for_launch(),
        crate::server::executor_workspace::host_configuration,
        euid,
    )
}

/// [`gate_for`] the resolved host configuration and what the lookup of the
/// account's own home answered. When the lookup failed, a gate that admits no
/// directory, below a root the configuration names neither; the configuration
/// is then not read.
fn gate_for_lookup(
    account_home: std::io::Result<Option<PathBuf>>,
    resolved_config: impl FnOnce() -> serde_json::Value,
    euid: libc::uid_t,
) -> WorkingDirectoryGate {
    match account_home {
        Ok(passwd_home) => gate_for(&resolved_config(), passwd_home.as_deref(), euid),
        Err(error) => {
            tracing::warn!(
                component = "sandbox-jobs",
                %error,
                "every sandbox job workingDirectory is refused"
            );
            gate_for(
                &serde_json::json!({ "sandbox-jobs": { "workspace-roots": [] } }),
                None,
                euid,
            )
        }
    }
}

/// The gate for the resolved host configuration `resolved_config`, the
/// account's passwd home and its effective UID `euid`: what
/// [`production_gate`] installs.
pub fn gate_for(
    resolved_config: &serde_json::Value,
    passwd_home: Option<&Path>,
    euid: libc::uid_t,
) -> WorkingDirectoryGate {
    let roots = workspace_roots(resolved_config, passwd_home);
    let default_root = default_workspace_root(resolved_config, passwd_home);
    let policy = WorkspaceRootPolicy::new(roots, protected_directories(passwd_home));
    if policy.roots.is_empty() {
        tracing::warn!(
            component = "sandbox-jobs",
            "no sandbox job workspace root: every workingDirectory is refused until \
             `sandbox-jobs.workspace-roots` names one"
        );
    }
    WorkingDirectoryGate(Arc::new(move |requested: &Path| {
        open_job_working_directory_below(requested, &policy, default_root.as_deref(), euid)
    }))
}

/// Check `requested` against `policy` and open it for a job of the account
/// `euid`: the directory opened and its resolved path, or why it is refused.
/// As [`open_job_working_directory_below`] with roots that are all named.
pub fn open_job_working_directory(
    requested: &Path,
    policy: &WorkspaceRootPolicy,
    euid: libc::uid_t,
) -> Result<OpenedWorkingDirectory, String> {
    open_job_working_directory_below(requested, policy, None, euid)
}

/// [`open_job_working_directory`], where `default_root`, when set, is the
/// passwd home the roots fell back to ([`default_workspace_root`]): below it
/// a directory, or its workspace, in a folder whose name begins with a dot
/// or in `~/bin` is refused ([`hidden_or_bin_below`]), and so is one that
/// is in, or holds, what such a name links to ([`hidden_or_bin_targets`]).
pub fn open_job_working_directory_below(
    requested: &Path,
    policy: &WorkspaceRootPolicy,
    default_root: Option<&Path>,
    euid: libc::uid_t,
) -> Result<OpenedWorkingDirectory, String> {
    if !requested.is_absolute() {
        return Err("is not an absolute path".into());
    }
    let resolved = dunce::canonicalize(requested)
        .map_err(|error| format!("cannot be resolved to an existing directory: {error}"))?;
    let workspace = launch_workspace(&resolved)?;
    if let Some(home) = default_root {
        let targets = hidden_or_bin_targets(home);
        for path in [resolved.as_path(), workspace.as_path()] {
            if hidden_or_bin_below(path, home)
                || targets
                    .iter()
                    .any(|target| path_is_within(path, target) || path_is_within(target, path))
            {
                let what = "a folder whose name begins with a dot, or in ~/bin, below the \
                            account's home, or in or above what such a name links to, which \
                            the default workspace root does not admit (name it, or a folder \
                            above it, in sandbox-jobs.workspace-roots; naming the home itself \
                            admits every such folder and is not advised)";
                return Err(if path == workspace.as_path() && workspace != resolved {
                    format!(
                        "lies in the workspace {}, which is in {what}",
                        workspace.display()
                    )
                } else {
                    format!("is in {what}")
                });
            }
        }
    }
    for path in [requested, resolved.as_path(), workspace.as_path()] {
        if touches_a_protected_directory(policy, path) {
            return Err(if path == workspace.as_path() && workspace != resolved {
                format!(
                    "lies in the workspace {}, which is, is inside, or contains one of the \
                     daemon's own directories or a path a sandbox hides",
                    workspace.display()
                )
            } else {
                "is, is inside, or contains one of the daemon's own directories or a path a \
                 sandbox hides"
                    .into()
            });
        }
    }
    // The workspace is `resolved` or an ancestor of it, so a root that holds
    // the workspace holds `resolved` too, and the walk below checks every
    // directory from that root down to `resolved`, the workspace among them.
    let root_depth = policy
        .roots
        .iter()
        .filter(|root| path_is_within(&workspace, root))
        .map(|root| root.components().count())
        .max()
        .ok_or_else(|| {
            if workspace == resolved {
                "is not inside a directory this server starts sandbox jobs in \
                 (sandbox-jobs.workspace-roots)"
                    .to_string()
            } else {
                format!(
                    "lies in the workspace {}, which is not inside a directory this server \
                     starts sandbox jobs in (sandbox-jobs.workspace-roots)",
                    workspace.display()
                )
            }
        })?;
    let fd = open_without_links(&resolved, root_depth, euid)?;
    Ok(OpenedWorkingDirectory {
        fd: Arc::new(fd),
        path: resolved,
    })
}

/// Whether the resolved `path` lies below `home` (as given or resolved) in a
/// folder whose name begins with a dot, at any depth, or is `home/bin` or
/// inside it.
fn hidden_or_bin_below(path: &Path, home: &Path) -> bool {
    let resolved_home = dunce::canonicalize(home).ok();
    [Some(home), resolved_home.as_deref()]
        .iter()
        .flatten()
        .filter_map(|home| path.strip_prefix(home).ok())
        .any(|below| {
            let mut parts = below.components().map(|part| part.as_os_str().as_bytes());
            let first = parts.next();
            first == Some(b"bin".as_slice())
                || first.into_iter().chain(parts).any(|name| name.starts_with(b"."))
        })
}

/// The real folders and files behind the parts of `home` the default root
/// refuses by name, so that a link cannot carry them to a plainly named place
/// (`~/bin` linking to `~/dotfiles/bin`, `~/.bashrc` to
/// `~/dotfiles/bash/.bashrc`, which runs at the next login): every entry
/// directly in the home whose name begins with a dot or is `bin`, and
/// `~/.local/bin`, `~/.config/systemd/user` and `~/.config/autostart`, each
/// resolved through its links. The gate refuses a directory, or its
/// workspace, that is in one of them or holds one. A folder that is the home
/// or holds it is left out, since it would refuse everything; the home is
/// refused anyway. A link whose target does not exist yet, and a link deeper
/// in the home (`~/.config/x`), are not looked at.
fn hidden_or_bin_targets(home: &Path) -> Vec<PathBuf> {
    let resolved_home = dunce::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let mut named: Vec<PathBuf> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.as_bytes();
            name.starts_with(b".") || name == b"bin"
        })
        .map(|entry| entry.path())
        .collect();
    named.extend(
        [".local/bin", ".config/systemd/user", ".config/autostart"]
            .iter()
            .map(|below| home.join(below)),
    );
    named
        .into_iter()
        .filter_map(|path| dunce::canonicalize(path).ok())
        .filter(|target| !path_is_within(&resolved_home, target))
        .collect()
}

/// Whether `path` is, is inside, or contains one of `policy`'s protected
/// directories.
fn touches_a_protected_directory(policy: &WorkspaceRootPolicy, path: &Path) -> bool {
    policy
        .protected
        .iter()
        .any(|protected| path_is_within(path, protected) || path_is_within(protected, path))
}

/// The workspace a job's launcher makes writable when it starts in the
/// resolved directory `dir`: the same answer `ah sandbox` computes
/// ([`ah_core::repository_isolation::workspace_root`]), the nearest
/// enclosing workspace marker, else the Git worktree, else `dir` itself. The
/// gate checks it as it checks `dir`, so a job's workspace never reaches
/// past what the gate admits. The answer is a resolved path, as `dir` is.
fn launch_workspace(dir: &Path) -> Result<PathBuf, String> {
    ah_core::repository_isolation::workspace_root(dir)
        .map_err(|error| format!("its workspace cannot be determined: {error:#}"))
}

/// Check that the absolute `path`, opened from `/` without following a link
/// ([`open_without_links`]), is the directory `expected` identifies by device
/// and inode number. A sandbox job's launcher checks the path it made of its
/// working directory this way before it uses that path; `Err` says why the
/// path does not name it (a link on the way, another directory there, or
/// nothing).
pub fn check_path_names_directory(path: &Path, expected: (u64, u64)) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    // Past the path's own depth, so no component is checked for its owner.
    let opened = std::fs::File::from(open_without_links(path, usize::MAX, 0)?);
    let metadata = opened.metadata().map_err(|error| format!("{}: {error}", path.display()))?;
    if (metadata.dev(), metadata.ino()) != expected {
        return Err(format!(
            "{} is no longer the directory the job started in",
            path.display()
        ));
    }
    Ok(())
}

/// Open the absolute, resolved `path` from `/`, one component at a time, each
/// with `O_NOFOLLOW`, so a link anywhere on the way is refused, never
/// followed. From the component at `root_depth` (the root itself) down, each
/// directory must be owned by `euid` and not writable by its group or
/// others; a `root_depth` past the path's depth checks none.
fn open_without_links(
    path: &Path,
    root_depth: usize,
    euid: libc::uid_t,
) -> Result<OwnedFd, String> {
    // On Linux each directory is opened with `O_PATH`, which needs only the
    // search permission the path walk itself needs: a directory on the way
    // that its owner may enter but not list (mode 0711) is no obstacle. The
    // descriptor still serves `openat`, `fstat` and `fchdir`.
    #[cfg(target_os = "linux")]
    const FLAGS: libc::c_int = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    const FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: a NUL-terminated literal path.
    let raw = unsafe { libc::open(c"/".as_ptr(), FLAGS) };
    if raw < 0 {
        return Err(format!(
            "cannot open /: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `raw` is a descriptor this function just opened and owns.
    let mut current = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut walked = PathBuf::from("/");
    for (depth, component) in path.components().enumerate() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => return Err("is not a resolved path".into()),
        };
        walked.push(name);
        let name = CString::new(name.as_bytes()).map_err(|_| "holds a NUL byte".to_string())?;
        // SAFETY: `current` is an open directory and `name` a C string.
        let raw =
            unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), FLAGS | libc::O_NOFOLLOW) };
        if raw < 0 {
            return Err(format!(
                "{} is a symbolic link, is not a directory, or cannot be opened: {}",
                walked.display(),
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: as above.
        current = unsafe { OwnedFd::from_raw_fd(raw) };
        if depth + 1 >= root_depth {
            // SAFETY: a zeroed stat is a valid out-parameter.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: `current` is open; `stat` is valid for writes.
            if unsafe { libc::fstat(current.as_raw_fd(), &mut stat) } != 0 {
                return Err(format!(
                    "{}: {}",
                    walked.display(),
                    std::io::Error::last_os_error()
                ));
            }
            if stat.st_uid != euid {
                return Err(format!(
                    "{} is not owned by the daemon's account",
                    walked.display()
                ));
            }
            if stat.st_mode & 0o022 != 0 {
                return Err(format!(
                    "{} is writable by its group or by others",
                    walked.display()
                ));
            }
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    /// A root with a good directory, a protected directory inside it and a
    /// directory outside it, all in a temporary directory.
    struct Layout {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        good: PathBuf,
        protected: PathBuf,
        outside: PathBuf,
        policy: WorkspaceRootPolicy,
    }

    fn layout() -> Layout {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = dunce::canonicalize(tmp.path()).expect("canonical");
        let root = base.join("root");
        let good = root.join("project").join("work");
        let protected = root.join(".ssh");
        let outside = base.join("outside");
        for dir in [&good, &protected, &outside] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        for dir in [&root, &root.join("project"), &good, &protected, &outside] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).expect("mode");
        }
        let policy = WorkspaceRootPolicy::new([root.clone()], [protected.clone()]);
        Layout {
            _tmp: tmp,
            root,
            good,
            protected,
            outside,
            policy,
        }
    }

    fn euid() -> libc::uid_t {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    #[test]
    fn a_directory_below_a_root_is_opened_and_is_that_directory() {
        let l = layout();
        let opened = open_job_working_directory(&l.good, &l.policy, euid()).expect("admitted");
        assert_eq!(opened.path, l.good);
        let held = std::fs::File::from(opened.fd.try_clone().expect("dup"))
            .metadata()
            .expect("fstat");
        let meta = std::fs::metadata(&l.good).expect("metadata");
        assert_eq!((held.dev(), held.ino()), (meta.dev(), meta.ino()));
    }

    #[test]
    fn a_directory_outside_the_roots_is_refused() {
        let l = layout();
        let refused = open_job_working_directory(&l.outside, &l.policy, euid())
            .expect_err("a directory outside every root must be refused");
        assert!(refused.contains("workspace-roots"), "{refused}");
    }

    #[test]
    fn a_link_out_of_the_roots_is_refused_by_where_it_leads() {
        let l = layout();
        let link = l.root.join("looks-inside");
        std::os::unix::fs::symlink(&l.outside, &link).expect("symlink");
        let refused = open_job_working_directory(&link, &l.policy, euid())
            .expect_err("a link inside a root that leads out of it must be refused");
        assert!(refused.contains("workspace-roots"), "{refused}");
    }

    #[test]
    fn a_protected_directory_its_inside_and_what_contains_it_are_refused() {
        let l = layout();
        let inside = l.protected.join("deeper");
        std::fs::create_dir(&inside).expect("dir");
        let link = l.root.join("project").join("to-ssh");
        std::os::unix::fs::symlink(&l.protected, &link).expect("symlink");
        for (path, what) in [
            (&l.protected, "the protected directory"),
            (&inside, "a directory inside it"),
            (
                &l.root,
                "the root, which contains it (as the home contains ~/.ssh)",
            ),
            (&link, "a link to it"),
        ] {
            let refused = open_job_working_directory(path, &l.policy, euid())
                .expect_err(&format!("{what} must be refused"));
            assert!(refused.contains("own directories"), "{what}: {refused}");
        }
    }

    /// The jobs folder lies in the daemon's state folder, which is protected,
    /// so every folder above the jobs folder is refused here. The jobs folder
    /// itself and every folder in it the server refuses on its own
    /// (`Ledger::holds`, ah-rest-server: `a_job_does_not_run_where_the_jobs_are_kept`).
    ///
    /// Falsifying mutations: `protected_directories` starts from an empty list
    /// (the state folder out); the jobs folder moved out of the state folder
    /// (`daemon_sandbox_state_dir().join("sandbox-jobs")` -> `std::env::temp_dir().join("sandbox-jobs")`);
    /// the protected check one way only.
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn a_folder_above_the_jobs_folder_is_refused() {
        // The daemon's folders in a scratch folder outside every state root,
        // so only `protected_directories`' own entry can protect them.
        let _env = crate::test_env::EnvSnapshot::take();
        let scratch = tempfile::tempdir().expect("tempdir");
        std::env::set_var(
            "AH_DAEMON_DB_PATH",
            scratch.path().join("state").join("daemon.sqlite"),
        );
        let jobs = crate::sandbox_jobs::daemon_sandbox_ledger_dir();
        let state = crate::sandbox_jobs::daemon_sandbox_state_dir();
        let protected = protected_directories(None);
        assert!(
            protected.contains(&state),
            "the state folder must be protected: {} is not among {protected:?}",
            state.display()
        );
        assert!(
            jobs != state && path_is_within(&jobs, &state),
            "the jobs folder must lie in the protected state folder: {} is not in {}",
            jobs.display(),
            state.display()
        );
        let policy = WorkspaceRootPolicy::new(Vec::<PathBuf>::new(), protected);
        let above: Vec<&Path> = jobs.ancestors().skip(1).collect();
        assert!(above.len() >= 2, "{}", jobs.display());
        for folder in above {
            assert!(
                touches_a_protected_directory(&policy, folder),
                "a folder above the jobs folder must be refused: {} holds {}",
                folder.display(),
                jobs.display()
            );
        }
    }

    #[test]
    fn a_directory_others_can_write_on_the_way_down_is_refused() {
        let l = layout();
        let project = l.root.join("project");
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o777)).expect("mode");
        let refused = open_job_working_directory(&l.good, &l.policy, euid()).expect_err(
            "a group- or other-writable directory between the root and it must be refused",
        );
        assert!(
            refused.contains("writable by its group or by others"),
            "{refused}"
        );
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o700)).expect("mode");
        open_job_working_directory(&l.good, &l.policy, euid()).expect("control: admitted again");
    }

    #[test]
    fn a_directory_of_another_account_is_refused() {
        let l = layout();
        let refused = open_job_working_directory(&l.good, &l.policy, euid().wrapping_add(1))
            .expect_err("a directory the account does not own must be refused");
        assert!(
            refused.contains("not owned by the daemon's account"),
            "{refused}"
        );
    }

    #[test]
    fn a_link_put_on_the_way_after_resolution_is_never_followed() {
        let l = layout();
        let elsewhere = l.root.join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("dir");
        std::os::unix::fs::symlink(&elsewhere, l.root.join("swapped")).expect("symlink");
        let refused =
            open_without_links(&l.root.join("swapped"), l.root.components().count(), euid())
                .expect_err("a link met while opening must be refused");
        assert!(refused.contains("symbolic link"), "{refused}");
    }

    /// A directory below a root is refused when the workspace a launcher
    /// started there makes writable (`ah_core::repository_isolation::workspace_root`)
    /// fails the gate: a workspace marker above every root, a workspace
    /// marker at a root that holds a protected directory, and a Git
    /// repository there (Direct-Sandbox-Launch.md, `workingDirectory`).
    /// Control: with a marker between the root and the directory, whose
    /// workspace passes, the directory is admitted and is what the job
    /// starts in.
    ///
    /// Falsifying mutation: `let workspace = launch_workspace(&resolved)?;` -> `let workspace = launch_workspace(&resolved).map(|_| resolved.clone())?;`
    ///
    /// @tag unit
    #[test]
    fn a_directory_whose_workspace_reaches_past_the_gate_is_refused() {
        let l = layout();
        let project = l.root.join("project");
        let below_the_marker = WorkspaceRootPolicy::new([project.clone()], Vec::<PathBuf>::new());
        for (policy, marker_dir, expected, what) in [
            (
                &below_the_marker,
                &l.root,
                "workspace-roots",
                "a marker above every root",
            ),
            (
                &l.policy,
                &l.root,
                "own directories",
                "a marker at the root, which holds a protected directory",
            ),
        ] {
            let marker = marker_dir.join(".ah-workspace");
            std::fs::write(&marker, "").expect("marker");
            let refused = open_job_working_directory(&l.good, policy, euid())
                .expect_err(&format!("{what} must refuse the directory below it"));
            std::fs::remove_file(&marker).expect("remove the marker");
            assert!(
                refused.contains("lies in the workspace") && refused.contains(expected),
                "{what}: {refused}"
            );
        }

        let marker = project.join(".ah-workspace");
        std::fs::write(&marker, "").expect("marker");
        let opened = open_job_working_directory(&l.good, &l.policy, euid())
            .expect("control: a directory whose workspace passes the gate is admitted");
        assert_eq!(opened.path, l.good);
        std::fs::remove_file(&marker).expect("remove the marker");

        let init = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&l.root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .expect("run git init");
        assert!(init.success(), "git init {}: {init}", l.root.display());
        let refused = open_job_working_directory(&l.good, &l.policy, euid())
            .expect_err("a Git repository at the root must refuse the directory below it");
        assert!(
            refused.contains("lies in the workspace") && refused.contains("own directories"),
            "a Git repository at the root: {refused}"
        );
    }

    /// The check a sandbox job's launcher makes of the path it made of its
    /// working directory: that path, opened without following a link, must
    /// be the directory the launcher started in (Direct-Sandbox-Launch.md,
    /// `workingDirectory`). Refused: the directory renamed away and a link
    /// put at its path, and then another directory put there. Control: the
    /// unchanged path passes.
    ///
    /// Falsifying mutation: `if (metadata.dev(), metadata.ino()) != expected {` -> `if false {`
    ///
    /// @tag unit
    #[test]
    fn a_path_that_no_longer_names_the_launch_directory_is_refused() {
        let l = layout();
        let meta = std::fs::metadata(&l.good).expect("metadata");
        let started_in = (meta.dev(), meta.ino());
        check_path_names_directory(&l.good, started_in)
            .expect("control: the unchanged path names the directory");

        std::fs::rename(&l.good, l.good.with_extension("moved")).expect("rename");
        std::os::unix::fs::symlink(&l.outside, &l.good).expect("symlink");
        let refused = check_path_names_directory(&l.good, started_in)
            .expect_err("a link put at the path must be refused");
        assert!(refused.contains("symbolic link"), "{refused}");

        std::fs::remove_file(&l.good).expect("remove the link");
        std::fs::create_dir(&l.good).expect("another directory");
        let refused = check_path_names_directory(&l.good, started_in)
            .expect_err("another directory at the path must be refused");
        assert!(refused.contains("no longer the directory"), "{refused}");
    }

    /// A directory below one its owner may enter but not list (mode 0100 on
    /// the way) is still opened and checked: the walk needs only search
    /// permission on the directories above it. Control: the same check
    /// passes with the parent's mode restored.
    ///
    /// Falsifying mutation: `    const FLAGS: libc::c_int = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;` -> `    const FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;`
    ///
    /// @tag unit
    #[cfg(target_os = "linux")]
    #[test]
    fn a_directory_below_a_search_only_directory_is_checked() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let base = scratch.path().canonicalize().expect("canonicalize");
        let parent = base.join("search-only");
        let dir = parent.join("work");
        std::fs::create_dir_all(&dir).expect("create the directories");
        let meta = std::fs::metadata(&dir).expect("metadata");
        let started_in = (meta.dev(), meta.ino());
        check_path_names_directory(&dir, started_in)
            .expect("control: the directory is checked with its parent listable");

        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o100))
            .expect("make the parent search-only");
        let checked = check_path_names_directory(&dir, started_in);
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))
            .expect("restore the parent's mode");
        checked.expect("a search-only directory on the way must not stop the check");
    }

    #[test]
    fn the_roots_come_from_the_key_else_the_passwd_home() {
        let home = Path::new("/home/account");
        assert_eq!(
            workspace_roots(&serde_json::json!({}), Some(home)),
            vec![home.to_path_buf()]
        );
        assert_eq!(
            workspace_roots(
                &serde_json::json!({"sandbox-jobs": {"workspace-roots": ["/srv/w", "relative"]}}),
                Some(home)
            ),
            vec![PathBuf::from("/srv/w")]
        );
        assert!(
            workspace_roots(
                &serde_json::json!({"sandbox-jobs": {"workspace-roots": []}}),
                Some(home)
            )
            .is_empty()
        );
        assert!(
            workspace_roots(
                &serde_json::json!({"sandbox-jobs": {"workspace-roots": "/srv"}}),
                Some(home)
            )
            .is_empty()
        );
        assert!(workspace_roots(&serde_json::json!({}), None).is_empty());
    }

    /// A scratch passwd home, resolved, with the folders the default root
    /// refuses, a plain project folder, and the credential folders a sandbox
    /// hides; every folder owner-only, as the gate's walk wants it.
    struct ScratchHome {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        hidden_or_bin: Vec<PathBuf>,
        plain: PathBuf,
        credentials: Vec<PathBuf>,
    }

    fn scratch_home() -> ScratchHome {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = dunce::canonicalize(tmp.path()).expect("canonical").join("home");
        let hidden_or_bin: Vec<PathBuf> = [
            ".config/systemd/user",
            ".config/autostart",
            ".local/bin",
            "bin",
            "bin/tools",
            "project/.hidden",
        ]
        .iter()
        .map(|dir| home.join(dir))
        .collect();
        let plain = home.join("project").join("work");
        let credentials = ah_domain_types::agent_harbor_state::home_credential_folders(&home);
        for dir in hidden_or_bin.iter().chain(&credentials).chain([&plain]) {
            std::fs::create_dir_all(dir).expect("dir");
            for owned in dir.ancestors().take_while(|a| a.starts_with(&home)) {
                std::fs::set_permissions(owned, std::fs::Permissions::from_mode(0o700))
                    .expect("mode");
            }
        }
        ScratchHome {
            _tmp: tmp,
            home,
            hidden_or_bin,
            plain,
            credentials,
        }
    }

    /// The resolved configuration that names `root` as the only workspace
    /// root.
    fn naming(root: &Path) -> serde_json::Value {
        serde_json::json!({ "sandbox-jobs": { "workspace-roots": [root] } })
    }

    /// Under the default root (the passwd home, the key unset), a folder
    /// whose path below the home has a part beginning with a dot, or that is
    /// `~/bin` or inside it, is refused: what a job leaves there
    /// (`~/.config/systemd/user`, `~/.config/autostart`, `~/.local/bin`) runs
    /// outside every sandbox. Control: a plain folder below the home is
    /// admitted.
    ///
    /// Falsifying mutations: the gate never applies the default root (fault
    /// G1); only the first part below the home is looked at for a dot
    /// (fault G2); `~/bin` is admitted (fault G3).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn under_the_default_root_hidden_folders_and_bin_are_refused() {
        let h = scratch_home();
        let gate = gate_for(&serde_json::json!({}), Some(&h.home), euid());
        let opened =
            (gate.0)(&h.plain).expect("control: a plain folder below the home is admitted");
        assert_eq!(opened.path, h.plain);
        for dir in &h.hidden_or_bin {
            let refused = (gate.0)(dir).expect_err(&format!(
                "{} must be refused under the default root",
                dir.display()
            ));
            assert!(
                refused.contains("begins with a dot, or in ~/bin"),
                "{}: {refused}",
                dir.display()
            );
        }
    }

    /// A root the key names admits the folders the default root refuses:
    /// whoever needs one names it, or a folder above it. Only an unset key
    /// makes the passwd home the default root.
    ///
    /// Falsifying mutation: the passwd home counts as the default root even
    /// when the key names the roots (fault G4).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn a_named_root_admits_hidden_folders_and_bin() {
        let h = scratch_home();
        assert_eq!(
            default_workspace_root(&serde_json::json!({}), Some(&h.home)),
            Some(h.home.clone())
        );
        assert_eq!(
            default_workspace_root(&naming(&h.home), Some(&h.home)),
            None,
            "a named root is not the default root"
        );
        let gate = gate_for(&naming(&h.home), Some(&h.home), euid());
        for dir in &h.hidden_or_bin {
            let opened = (gate.0)(dir).unwrap_or_else(|refused| {
                panic!("a named root must admit {}: {refused}", dir.display())
            });
            assert_eq!(&opened.path, dir);
        }
    }

    /// The credential folders a sandbox hides under a home (`~/.ssh`,
    /// `~/.gnupg`, `~/.aws`, `~/.config/gcloud`, `~/.kube`, `~/.docker`) are
    /// refused as a job's folder even under a root that names the home, from
    /// the same list the sandbox hides them by. Control: a plain folder
    /// under that root is admitted.
    ///
    /// Falsifying mutations: the gate's protected set leaves the credential
    /// folders out (fault P1); the shared list loses `.ssh` (fault P2).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn the_credential_folders_are_refused_under_any_root() {
        let h = scratch_home();
        let gate = gate_for(&naming(&h.home), Some(&h.home), euid());
        (gate.0)(&h.plain).expect("control: a plain folder under a named root is admitted");
        assert!(
            h.credentials.iter().any(|dir| dir.ends_with(".ssh")),
            "the list must hold ~/.ssh: {:?}",
            h.credentials
        );
        for dir in &h.credentials {
            let refused = (gate.0)(dir).expect_err(&format!(
                "the credential folder {} must be refused",
                dir.display()
            ));
            assert!(
                refused.contains("a path a sandbox hides"),
                "{}: {refused}",
                dir.display()
            );
        }
        let ssh = h.home.join(".ssh");
        let refused = (gate.0)(&ssh).expect_err("~/.ssh must be refused");
        assert!(refused.contains("a path a sandbox hides"), "{refused}");
    }

    /// When the account's own home cannot be looked up, no folder is a job's:
    /// neither one under the home nor one under a root that the
    /// configuration names, since the directories protected under the home
    /// are unknown. Controls: with the home known, the same folder is
    /// admitted under both configurations.
    ///
    /// Falsifying mutation: after a failed lookup the gate goes by the
    /// configuration (fault V3).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn without_the_accounts_home_no_folder_is_admitted() {
        let h = scratch_home();
        for config in [serde_json::json!({}), naming(&h.home)] {
            let known = gate_for_lookup(Ok(Some(h.home.clone())), || config.clone(), euid());
            (known.0)(&h.plain).expect("control: admitted when the home is known");

            let failed = Err(std::io::Error::other("the lookup failed"));
            let unknown = gate_for_lookup(failed, || config.clone(), euid());
            for dir in [&h.home, &h.plain] {
                assert!(
                    (unknown.0)(dir).is_err(),
                    "without the account's home {} must be refused under {config}",
                    dir.display()
                );
            }
        }
    }

    /// Under the default root, a link cannot carry `~/bin` or a hidden folder
    /// to a plainly named place: the real folder behind `~/bin` (a GNU Stow
    /// layout, `~/bin` -> `~/stow/bin`) and behind `~/.local/bin` is refused
    /// too. Control: a root the key names admits both.
    ///
    /// Falsifying mutation: the folders behind the links are not looked at
    /// (fault G5).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn under_the_default_root_a_linked_bin_is_refused_at_its_target() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = dunce::canonicalize(tmp.path()).expect("canonical").join("home");
        let stow_bin = home.join("stow").join("bin");
        let local_bin = home.join("elsewhere").join("local-bin");
        for dir in [&stow_bin, &local_bin, &home.join(".local")] {
            std::fs::create_dir_all(dir).expect("dir");
            for owned in dir.ancestors().take_while(|a| a.starts_with(&home)) {
                std::fs::set_permissions(owned, std::fs::Permissions::from_mode(0o700))
                    .expect("mode");
            }
        }
        std::os::unix::fs::symlink(&stow_bin, home.join("bin")).expect("link");
        std::os::unix::fs::symlink(&local_bin, home.join(".local").join("bin")).expect("link");
        let gate = gate_for(&serde_json::json!({}), Some(&home), euid());
        for target in [&stow_bin, &local_bin] {
            let refused = (gate.0)(target).expect_err(&format!(
                "{} must be refused under the default root",
                target.display()
            ));
            assert!(
                refused.contains("begins with a dot, or in ~/bin"),
                "{}: {refused}",
                target.display()
            );
        }
        let named = gate_for(&naming(&home), Some(&home), euid());
        for target in [&stow_bin, &local_bin] {
            (named.0)(target).unwrap_or_else(|refused| {
                panic!(
                    "control: a named root must admit {}: {refused}",
                    target.display()
                )
            });
        }
    }

    /// A scratch home whose `~/bin` and `~/.bashrc` are links into plainly
    /// named folders (a GNU Stow layout), with a plain project beside them.
    struct LinkedHome {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        /// `~/dotfiles`, a workspace (its marker stands for the Git worktree
        /// of a dotfiles repository), holding `bin`, which `~/bin` links to.
        dotfiles: PathBuf,
        /// A folder beside `bin` in that workspace.
        beside_bin: PathBuf,
        /// The folder of the file `~/.bashrc` links to.
        bash: PathBuf,
        /// A plain project, linked to by nothing.
        plain: PathBuf,
    }

    fn linked_home() -> LinkedHome {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = dunce::canonicalize(tmp.path()).expect("canonical").join("home");
        let dotfiles = home.join("dotfiles");
        let beside_bin = dotfiles.join("other");
        let bash = home.join("conf").join("bash");
        let plain = home.join("projects").join("plain");
        for dir in [&dotfiles.join("bin"), &beside_bin, &bash, &plain] {
            std::fs::create_dir_all(dir).expect("dir");
            for owned in dir.ancestors().take_while(|a| a.starts_with(&home)) {
                std::fs::set_permissions(owned, std::fs::Permissions::from_mode(0o700))
                    .expect("mode");
            }
        }
        std::fs::write(dotfiles.join(".ah-workspace"), b"").expect("marker");
        std::fs::write(bash.join(".bashrc"), b"").expect("file");
        std::os::unix::fs::symlink(dotfiles.join("bin"), home.join("bin")).expect("link");
        std::os::unix::fs::symlink(bash.join(".bashrc"), home.join(".bashrc")).expect("link");
        LinkedHome {
            _tmp: tmp,
            home,
            dotfiles,
            beside_bin,
            bash,
            plain,
        }
    }

    /// The refusal of `dir` by the default root of `home`, which must come.
    fn refused_by_default_root(home: &Path, dir: &Path) -> String {
        let gate = gate_for(&serde_json::json!({}), Some(home), euid());
        let refused = (gate.0)(dir).expect_err(&format!(
            "{} must be refused under the default root",
            dir.display()
        ));
        assert!(
            refused.contains("in or above what such a name links to"),
            "{}: {refused}",
            dir.display()
        );
        refused
    }

    /// The control of the three tests below: a plain project in the same
    /// home is admitted under the default root.
    fn plain_project_is_admitted(h: &LinkedHome) {
        let gate = gate_for(&serde_json::json!({}), Some(&h.home), euid());
        (gate.0)(&h.plain).unwrap_or_else(|refused| {
            panic!("control: a plain project must be admitted: {refused}")
        });
    }

    /// Under the default root a folder that HOLDS the real folder behind
    /// `~/bin` is refused: a job in `~/dotfiles` could write
    /// `~/dotfiles/bin`, which runs outside every sandbox. Control: a plain
    /// project.
    ///
    /// Falsifying mutation: only a folder in a target is refused, not one
    /// holding it (fault G6).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn under_the_default_root_a_folder_holding_a_linked_bin_is_refused() {
        let h = linked_home();
        plain_project_is_admitted(&h);
        refused_by_default_root(&h.home, &h.dotfiles);
    }

    /// Under the default root a folder beside the linked `bin` is refused
    /// when its workspace (`~/dotfiles`, the dotfiles' Git worktree) holds
    /// `bin`: the launcher makes the whole workspace writable. Control: a
    /// plain project.
    ///
    /// Falsifying mutation: only a folder in a target is refused, not one
    /// holding it (fault G6).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn under_the_default_root_a_folder_whose_workspace_holds_a_linked_bin_is_refused() {
        let h = linked_home();
        plain_project_is_admitted(&h);
        let refused = refused_by_default_root(&h.home, &h.beside_bin);
        assert!(
            refused.contains("lies in the workspace"),
            "the refusal names the workspace: {refused}"
        );
    }

    /// Under the default root the folder of the FILE a linked `~/.bashrc`
    /// leads to is refused: a job there could change what runs at the next
    /// login. Control: a plain project.
    ///
    /// Falsifying mutation: only folders are kept as targets (fault G7).
    ///
    /// @tag unit
    #[test]
    #[serial_test::serial(env)]
    fn under_the_default_root_the_folder_of_a_linked_dotfile_is_refused() {
        let h = linked_home();
        plain_project_is_admitted(&h);
        refused_by_default_root(&h.home, &h.bash);
    }
}
