// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted task root of an agent launch is resolved from the repository
//! root without following a symbolic link (`ah_proc_contain::task_root`).
//!
//! An earlier session's agent writes the repository's tree, so it can turn a
//! subdirectory into a link to any directory (`$HOME`, another checkout).
//! When the user then launches from inside that subdirectory, the task root
//! must be refused rather than become the link's target. A launch from a
//! plain subdirectory, and one through the user's own links above the
//! repository, must still resolve.
//!
//! Each test writes its full output to its own log
//! (`ah_proc_contain::contract::TestLog`), named on stderr only when it
//! fails.

#![cfg(unix)]

use ah_proc_contain::contract::TestLog;
use ah_proc_contain::task_root::{
    TaskRoot, TaskRootError, lexical_absolute, logical_absolute, logical_dir,
    resolve_launch_task_root, resolve_task_root,
};
use std::os::unix::fs::{MetadataExt as _, symlink};
use std::path::{Path, PathBuf};

/// Run `body` with its own log; on failure, record why and fail with the
/// log's path (printed by the log's `Drop`).
fn logged(name: &str, body: impl FnOnce(&mut TestLog) -> Result<(), String>) {
    let mut log = match TestLog::new(name) {
        Ok(log) => log,
        Err(error) => panic!("{name}: cannot create the test log: {error}"),
    };
    log.record(format!("test: {name}"));
    if let Err(message) = body(&mut log) {
        log.record(format!("FAILED: {message}"));
        panic!("{name} failed; see {}", log.path().display());
    }
    log.record("result: ok");
}

/// A repository with a `.git` directory and a plain `src/deep` directory,
/// beside a directory `outside` the repository with something in it.
struct Layout {
    _temp: tempfile::TempDir,
    /// The temporary directory, physical (no link in it).
    base: PathBuf,
    repo: PathBuf,
    outside: PathBuf,
}

impl Layout {
    fn new() -> Result<Self, String> {
        let temp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        // Physical, so the user's own links above it (macOS `/var`) are out
        // of the comparisons below.
        let base = temp.path().canonicalize().map_err(|e| format!("canonicalize: {e}"))?;
        let repo = base.join("repo");
        let outside = base.join("outside");
        for dir in [
            repo.join(".git"),
            repo.join("src/deep"),
            outside.join("secret"),
        ] {
            std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        }
        Ok(Self {
            _temp: temp,
            base,
            repo,
            outside,
        })
    }

    /// Whether `dir` is a repository root (it holds a `.git` entry) inside
    /// this layout, so a checkout that happens to hold the temporary
    /// directory plays no part.
    fn is_root(&self, dir: &Path) -> bool {
        dir.starts_with(&self.base) && dir.join(".git").symlink_metadata().is_ok()
    }

    /// Turn `repo/<name>` into a link to `target`, as an earlier agent can.
    fn plant_link(&self, name: &str, target: &Path) -> Result<PathBuf, String> {
        let link = self.repo.join(name);
        symlink(target, &link).map_err(|e| format!("symlink {}: {e}", link.display()))?;
        Ok(link)
    }
}

/// The device and inode of `path`.
fn identity_of_path(path: &Path) -> Result<(u64, u64), String> {
    let metadata = std::fs::metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    Ok((metadata.dev(), metadata.ino()))
}

/// The device and inode of the directory a task root holds open.
fn identity_of_root(root: &TaskRoot) -> Result<(u64, u64), String> {
    let owned = root.directory().try_clone_to_owned().map_err(|e| format!("dup: {e}"))?;
    let metadata = std::fs::File::from(owned).metadata().map_err(|e| format!("fstat: {e}"))?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Check that `result` is the refusal of the link `link` to `target`.
fn expect_link_refusal(
    log: &mut TestLog,
    what: &str,
    result: Result<TaskRoot, TaskRootError>,
    link: &Path,
    target: &Path,
) -> Result<(), String> {
    match result {
        Err(error @ TaskRootError::ThroughALink { .. }) => {
            let message = error.to_string();
            log.record(format!("{what}: refused: {message}"));
            let TaskRootError::ThroughALink {
                link: named,
                target: read,
                ..
            } = &error
            else {
                return Err(format!("{what}: matched variant changed: {error:?}"));
            };
            if named != link {
                return Err(format!(
                    "{what}: the refusal names {} instead of the link {}",
                    named.display(),
                    link.display()
                ));
            }
            if read.as_deref() != Some(target) {
                return Err(format!(
                    "{what}: the refusal says the link points to {read:?}, not {}",
                    target.display()
                ));
            }
            for part in ["symbolic link", "not followed", &link.display().to_string()] {
                if !message.contains(part) {
                    return Err(format!("{what}: the message lacks {part:?}: {message}"));
                }
            }
            Ok(())
        }
        Err(other) => Err(format!("{what}: refused for another reason: {other:?}")),
        Ok(root) => Err(format!(
            "{what}: resolved to {} (relative {}), through the link to {}: the link's \
             target became the trusted task root",
            root.path().display(),
            root.relative().display(),
            target.display()
        )),
    }
}

/// The defect: a repository subdirectory turned into a link to a directory
/// outside the repository, and a launch from inside it. The task root is
/// refused; it never becomes the link's target.
#[test]
fn launch_from_inside_a_subdirectory_linked_out_of_the_repository_is_refused() {
    logged(
        "launch_from_inside_a_subdirectory_linked_out_of_the_repository_is_refused",
        |log| {
            let layout = Layout::new()?;
            let link = layout.plant_link("sub", &layout.outside)?;
            log.record(format!(
                "{} -> {}",
                link.display(),
                layout.outside.display()
            ));

            // At the link itself, and below it.
            for launch in [link.clone(), link.join("secret")] {
                let what = format!("resolve_task_root from {}", launch.display());
                expect_link_refusal(
                    log,
                    &what,
                    resolve_task_root(&layout.repo, &launch),
                    &link,
                    &layout.outside,
                )?;
                let what = format!("resolve_launch_task_root from {}", launch.display());
                expect_link_refusal(
                    log,
                    &what,
                    resolve_launch_task_root(&launch, |dir| layout.is_root(dir)),
                    &link,
                    &layout.outside,
                )?;
            }
            Ok(())
        },
    );
}

/// The control: a launch from a plain subdirectory, and from the repository
/// root itself, resolves to that directory, which the task root holds open.
#[test]
fn launch_from_a_plain_subdirectory_resolves_inside_the_repository() {
    logged(
        "launch_from_a_plain_subdirectory_resolves_inside_the_repository",
        |log| {
            let layout = Layout::new()?;
            for (launch, relative) in [
                (layout.repo.join("src/deep"), PathBuf::from("src/deep")),
                (layout.repo.join("src"), PathBuf::from("src")),
                (layout.repo.clone(), PathBuf::new()),
            ] {
                let root = resolve_task_root(&layout.repo, &launch)
                    .map_err(|e| format!("{}: refused: {e}", launch.display()))?;
                log.record(format!(
                    "{} resolved to {}",
                    launch.display(),
                    root.path().display()
                ));
                if root.path() != launch || root.relative() != relative {
                    return Err(format!(
                        "{}: resolved to {} (relative {}), expected relative {}",
                        launch.display(),
                        root.path().display(),
                        root.relative().display(),
                        relative.display()
                    ));
                }
                if identity_of_root(&root)? != identity_of_path(&launch)? {
                    return Err(format!(
                        "{}: the held directory is another one",
                        launch.display()
                    ));
                }
                let found =
                    resolve_launch_task_root(&launch, |dir| layout.is_root(dir)).map_err(|e| {
                        format!("{}: refused from the outermost root: {e}", launch.display())
                    })?;
                if found.path() != launch || found.relative() != relative {
                    return Err(format!(
                        "{}: resolve_launch_task_root resolved to {}",
                        launch.display(),
                        found.path().display()
                    ));
                }
            }
            Ok(())
        },
    );
}

/// A link planted at `repo/sub` to a directory that holds its own `.git`
/// makes `repo/sub` look like the nearest repository root. The walk starts
/// at the outermost root, so the link is still refused.
#[test]
fn link_to_a_directory_with_its_own_repository_is_refused_from_the_outermost_root() {
    logged(
        "link_to_a_directory_with_its_own_repository_is_refused_from_the_outermost_root",
        |log| {
            let layout = Layout::new()?;
            let other = layout.base.join("home");
            for dir in [other.join(".git"), other.join("projects")] {
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
            }
            let link = layout.plant_link("sub", &other)?;
            log.record(format!(
                "{} -> {} (holds .git)",
                link.display(),
                other.display()
            ));
            for launch in [link.clone(), link.join("projects")] {
                let what = format!("resolve_launch_task_root from {}", launch.display());
                expect_link_refusal(
                    log,
                    &what,
                    resolve_launch_task_root(&launch, |dir| layout.is_root(dir)),
                    &link,
                    &other,
                )?;
            }
            Ok(())
        },
    );
}

/// Links at or above the repository root belong to the user (an agent
/// writes below the root), and are followed.
#[test]
fn links_at_or_above_the_repository_root_are_followed() {
    logged(
        "links_at_or_above_the_repository_root_are_followed",
        |log| {
            let layout = Layout::new()?;
            // `named/repo` is the repository through the user's own link.
            let named = layout.base.join("named");
            symlink(&layout.base, &named).map_err(|e| format!("symlink: {e}"))?;
            // `checkout` links to the repository root itself.
            let checkout = layout.base.join("checkout");
            symlink(&layout.repo, &checkout).map_err(|e| format!("symlink: {e}"))?;
            for (repo, launch) in [
                (named.join("repo"), named.join("repo/src/deep")),
                (checkout.clone(), checkout.join("src")),
            ] {
                let root = resolve_task_root(&repo, &launch)
                    .map_err(|e| format!("{}: refused: {e}", launch.display()))?;
                log.record(format!(
                    "{} resolved to {}",
                    launch.display(),
                    root.path().display()
                ));
                if root.path() != launch {
                    return Err(format!(
                        "{}: resolved to {}",
                        launch.display(),
                        root.path().display()
                    ));
                }
                if identity_of_root(&root)? != identity_of_path(&launch)? {
                    return Err(format!(
                        "{}: the held directory is another one",
                        launch.display()
                    ));
                }
            }
            let found =
                resolve_launch_task_root(&named.join("repo/src"), |dir| layout.is_root(dir))
                    .map_err(|e| format!("refused through the user's link: {e}"))?;
            if found.relative() != Path::new("src") {
                return Err(format!("through the user's link: {found:?}"));
            }
            Ok(())
        },
    );
}

/// A launch directory outside the repository, a relative path, a `..`
/// component, a component that is not a directory, and a missing one are
/// refused, each for its own reason. So is a launch directory with no
/// repository root above it: an agent can delete a repository's markers, and
/// a missing marker must not mean that nothing needs checking.
#[test]
fn launch_outside_the_repository_or_named_ambiguously_is_refused() {
    logged(
        "launch_outside_the_repository_or_named_ambiguously_is_refused",
        |log| {
            let layout = Layout::new()?;
            let file = layout.repo.join("src/file");
            std::fs::write(&file, b"x").map_err(|e| format!("write: {e}"))?;
            let cases: [(&str, PathBuf, PathBuf); 6] = [
                ("outside", layout.repo.clone(), layout.outside.clone()),
                (
                    "sibling prefix",
                    layout.repo.clone(),
                    layout.base.join("repository"),
                ),
                ("relative", layout.repo.clone(), PathBuf::from("repo/src")),
                (
                    "dot-dot",
                    layout.repo.clone(),
                    layout.repo.join("src/../src"),
                ),
                ("file", layout.repo.clone(), file.join("below")),
                (
                    "missing",
                    layout.repo.clone(),
                    layout.repo.join("gone/deeper"),
                ),
            ];
            for (case, repo, launch) in cases {
                let result = resolve_task_root(&repo, &launch);
                log.record(format!("{case}: {result:?}"));
                let fits = match (case, &result) {
                    (
                        "outside" | "sibling prefix",
                        Err(TaskRootError::OutsideRepository { .. }),
                    ) => true,
                    ("relative", Err(TaskRootError::NotAbsolute { .. })) => true,
                    ("dot-dot", Err(TaskRootError::ParentComponent { .. })) => true,
                    ("file", Err(TaskRootError::NotADirectory { path, .. })) => *path == file,
                    ("missing", Err(TaskRootError::Io { source, .. })) => {
                        source.kind() == std::io::ErrorKind::NotFound
                    }
                    _ => false,
                };
                if !fits {
                    return Err(format!("{case}: unexpected result {result:?}"));
                }
            }
            match resolve_launch_task_root(&layout.outside, |dir| layout.is_root(dir)) {
                Err(TaskRootError::NoRepositoryRoot { launch_dir })
                    if launch_dir == layout.outside =>
                {
                    Ok(())
                }
                other => Err(format!(
                    "no repository: expected NoRepositoryRoot, got {other:?}"
                )),
            }
        },
    );
}

/// `getcwd` hides the link: the launch directory the walk needs is the one
/// the user named, which `PWD` keeps (`pwd -L`).
#[test]
fn pwd_names_the_launch_directory_only_when_it_names_the_current_directory() {
    logged(
        "pwd_names_the_launch_directory_only_when_it_names_the_current_directory",
        |log| {
            let layout = Layout::new()?;
            let link = layout.plant_link("sub", &layout.outside)?;
            // `cd repo/sub` leaves `getcwd` at `outside` and `PWD` at the link.
            let physical = layout.outside.clone();
            let named = logical_dir(Some(link.as_os_str()), &physical);
            log.record(format!(
                "PWD={} getcwd={} -> {}",
                link.display(),
                physical.display(),
                named.display()
            ));
            if named != link {
                return Err(format!(
                    "PWD naming the current directory was not used: {}",
                    named.display()
                ));
            }
            let dotted = format!("{}/./sub", layout.repo.display());
            let dot_dotted = format!("{}/src/../sub", layout.repo.display());
            let another = layout.repo.join("src");
            for pwd in [
                None,
                Some(PathBuf::from("repo/sub")),
                Some(PathBuf::from(dotted)),
                Some(PathBuf::from(dot_dotted)),
                Some(another),
                Some(layout.base.join("missing")),
            ] {
                let chosen = logical_dir(pwd.as_deref().map(Path::as_os_str), &physical);
                log.record(format!("PWD={pwd:?} -> {}", chosen.display()));
                if chosen != physical {
                    return Err(format!("PWD={pwd:?} was used: {}", chosen.display()));
                }
            }
            Ok(())
        },
    );
}

/// A launch directory named with `..` (`--cwd sub/../src`) is made absolute
/// by its text, as `cd -L` does: the walk then checks the directory the user
/// named, not the parent of a link's target.
#[test]
fn a_named_launch_directory_is_made_absolute_by_its_text() {
    logged(
        "a_named_launch_directory_is_made_absolute_by_its_text",
        |log| {
            let cases = [
                ("a/b", "/x/y", "/x/y/a/b"),
                ("../c", "/x/y", "/x/c"),
                ("./a/./b/", "/x", "/x/a/b"),
                ("/r/s/../t/./u", "/ignored", "/r/t/u"),
                ("/..", "/ignored", "/"),
                ("a/../../..", "/x", "/"),
            ];
            for (path, base, expected) in cases {
                let made = lexical_absolute(Path::new(path), Path::new(base));
                log.record(format!("{path} from {base} -> {}", made.display()));
                if made != Path::new(expected) {
                    return Err(format!(
                        "{path} from {base}: {} instead of {expected}",
                        made.display()
                    ));
                }
            }

            let layout = Layout::new()?;
            let link = layout.plant_link("sub", &layout.outside)?;
            log.record(format!(
                "{} -> {}",
                link.display(),
                layout.outside.display()
            ));
            // Through the kernel, `repo/sub/..` is `outside`'s parent; by its
            // text it is the repository, and that is what is walked and used.
            let named = layout.repo.join("sub/../src");
            let made = logical_absolute(&named).map_err(|e| format!("logical_absolute: {e}"))?;
            if made != layout.repo.join("src") {
                return Err(format!("{}: made {}", named.display(), made.display()));
            }
            let root = resolve_task_root(&layout.repo, &made)
                .map_err(|e| format!("{}: refused: {e}", made.display()))?;
            if identity_of_root(&root)? != identity_of_path(&layout.repo.join("src"))? {
                return Err(format!(
                    "{}: the held directory is another one",
                    made.display()
                ));
            }
            // Left as given, the `..` is refused rather than compared by text.
            match resolve_task_root(&layout.repo, &named) {
                Err(TaskRootError::ParentComponent { .. }) => Ok(()),
                other => Err(format!("{} as given: {other:?}", named.display())),
            }
        },
    );
}

/// Whether this kernel runs `openat2` (Linux 5.6 and later, unless a
/// seccomp filter refuses it), which the walk needs to admit a link that
/// stays inside the repository.
#[cfg(target_os = "linux")]
fn openat2_runs() -> bool {
    use std::os::fd::FromRawFd as _;
    // SAFETY: `open_how` holds only integers, for which all-zero is valid.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
    // SAFETY: the path is a NUL-terminated literal, and `how` is an
    // `open_how` of the size passed.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            c"/".as_ptr(),
            std::ptr::addr_of!(how),
            std::mem::size_of::<libc::open_how>(),
        )
    };
    let Ok(fd) = i32::try_from(fd) else {
        return false;
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: `openat2` returned a new descriptor that nothing else owns.
    drop(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) });
    true
}

/// Off Linux there is no `openat2`.
#[cfg(not(target_os = "linux"))]
fn openat2_runs() -> bool {
    false
}

/// A link below the repository root that leads to a directory inside the
/// repository is admitted where `openat2(RESOLVE_BENEATH)` shows it stays
/// beneath the root (Linux): the task root's path names the link, and the
/// held directory is the one it leads to. A link that leaves the repository
/// is refused, even one that comes back into it (`../repo/src`), and so is
/// an absolute link. Without `openat2`, every link is refused.
#[test]
fn a_link_inside_the_repository_is_admitted_only_where_the_kernel_shows_it_stays_inside() {
    logged(
        "a_link_inside_the_repository_is_admitted_only_where_the_kernel_shows_it_stays_inside",
        |log| {
            let layout = Layout::new()?;
            let admits = openat2_runs();
            log.record(format!("openat2 runs here: {admits}"));
            let absolute = layout.repo.join("src");
            // (link name, target as written, launch below the link, the
            // directory reached when the link stays inside the repository)
            let cases: [(&str, &Path, &str, Option<PathBuf>); 5] = [
                (
                    "alias",
                    Path::new("src"),
                    "deep",
                    Some(layout.repo.join("src/deep")),
                ),
                (
                    "nested",
                    Path::new("src/deep"),
                    "",
                    Some(layout.repo.join("src/deep")),
                ),
                ("escape", Path::new("../outside"), "secret", None),
                ("return", Path::new("../repo/src"), "deep", None),
                ("absolute", &absolute, "deep", None),
            ];
            for (name, target, below, inside) in cases {
                let link = layout.plant_link(name, target)?;
                let launch = if below.is_empty() {
                    link.clone()
                } else {
                    link.join(below)
                };
                let what = format!(
                    "{} -> {} from {}",
                    link.display(),
                    target.display(),
                    launch.display()
                );
                let result = resolve_task_root(&layout.repo, &launch);
                match (&inside, admits) {
                    (Some(reached), true) => {
                        let root = result.map_err(|e| format!("{what}: refused: {e}"))?;
                        log.record(format!("{what}: admitted, path {}", root.path().display()));
                        if root.path() != launch {
                            return Err(format!(
                                "{what}: the task root names {}, not the launch directory",
                                root.path().display()
                            ));
                        }
                        if identity_of_root(&root)? != identity_of_path(reached)? {
                            return Err(format!(
                                "{what}: the held directory is not {}",
                                reached.display()
                            ));
                        }
                    }
                    _ => expect_link_refusal(log, &what, result, &link, target)?,
                }
            }
            Ok(())
        },
    );
}

/// A child started through the task root runs in the directory that was
/// checked, even when an earlier agent swaps the checked path for a link out
/// of the repository between the check and the start.
#[test]
fn a_child_starts_in_the_checked_directory_after_its_path_is_swapped_for_a_link() {
    logged(
        "a_child_starts_in_the_checked_directory_after_its_path_is_swapped_for_a_link",
        |log| {
            let layout = Layout::new()?;
            let src = layout.repo.join("src");
            let root =
                resolve_task_root(&layout.repo, &src).map_err(|e| format!("resolve: {e}"))?;
            // The swap: the checked directory moves aside, and its name
            // becomes a link to the directory outside the repository.
            let moved = layout.repo.join("src-checked");
            std::fs::rename(&src, &moved).map_err(|e| format!("rename: {e}"))?;
            layout.plant_link("src", &layout.outside)?;
            let mut command = std::process::Command::new("pwd");
            command.arg("-P");
            root.set_child_directory(&mut command)
                .map_err(|e| format!("set_child_directory: {e}"))?;
            // #681: not `Command::output`.
            let output = ah_process_output::ReliableOutput::reliable_output(&mut command)
                .map_err(|e| format!("spawn pwd: {e}"))?;
            let printed = String::from_utf8_lossy(&output.stdout).trim_end().to_owned();
            log.record(format!("child pwd -P: {printed} ({})", output.status));
            if !output.status.success() {
                return Err(format!("pwd -P failed: {}", output.status));
            }
            if Path::new(&printed) != moved {
                return Err(format!(
                    "the child started in {printed}, not in the checked directory {} \
                     (the link to {} decided where the child runs)",
                    moved.display(),
                    layout.outside.display()
                ));
            }
            Ok(())
        },
    );
}
