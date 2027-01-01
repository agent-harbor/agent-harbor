// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! No sandbox is given `/`, by its name or by a link that leads there
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2).
//!
//! A sandbox covers what it hides at the path where it lies. A second mount of
//! the whole tree, laid over the sandbox's root, holds the same files without
//! those covers. A folder below `/` that holds hidden places is another
//! matter: it is mounted onto itself, the covers are laid on it, and a link to
//! it stays a link (`fs_policy::kept_below`).
//!
//! A folder counts by its device and inode, not by its text, so every
//! spelling, every link and every other mount of the same folder is the same
//! place. The launcher asks first, for the message. The sandbox's setup asks
//! again: each folder it mounts, an overlay's and a writable area of a sealed
//! tree too, is opened once, judged and mounted from that descriptor. The path
//! of what it mounts is not resolved again between the two.

use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use nix::libc;

use super::ProcessManager;
use crate::Result;
use crate::error::Error;

/// Why a sandbox is not given `place`, which leads to `/`.
#[must_use]
pub fn refusal(place: &Path) -> String {
    format!(
        "a sandbox cannot be given {}: it leads to /, all files of this computer, and would show \
         what every sandbox hides. Give the folder that the command needs",
        place.display()
    )
}

/// Whether `place` is `/`, however it is spelled or linked. A place that
/// cannot be looked at cannot be mounted either, and is not.
#[must_use]
pub fn is_whole_tree(place: &Path) -> bool {
    std::fs::metadata(place).is_ok_and(|found| is_root(&found))
}

fn is_root(found: &std::fs::Metadata) -> bool {
    // Without `/` nothing can be compared, so nothing is given.
    match std::fs::metadata("/") {
        Ok(root) => (found.dev(), found.ino()) == (root.dev(), root.ino()),
        Err(_) => true,
    }
}

/// Open `place`, links followed, to mount it from the descriptor.
///
/// # Errors
///
/// [`Error::Config`] when it is `/` and the launch is a `sandbox`;
/// [`Error::Io`] when it cannot be opened.
pub(super) fn open_grant(place: &Path, sandbox: bool) -> Result<OwnedFd> {
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(place)?;
    if sandbox && is_root(&file.metadata()?) {
        return Err(Error::Config(refusal(place)));
    }
    #[cfg(test)]
    tests::after_judging();
    Ok(file.into())
}

/// Refuse the launch when one of `places` is `/` now. One that is missing is
/// left to the caller.
pub(super) fn refuse_whole_tree<'a>(places: impl IntoIterator<Item = &'a PathBuf>) -> Result<()> {
    match places.into_iter().find(|place| is_whole_tree(place)) {
        Some(place) => Err(Error::Config(refusal(place))),
        None => Ok(()),
    }
}

impl ProcessManager {
    /// Refuse a launch that works in `/` or is given it.
    ///
    /// # Errors
    ///
    /// [`Error::Config`], naming the path as it was given.
    pub(super) fn refuse_grants_of_the_whole_tree(&self) -> Result<()> {
        let Some(fs) = &self.filesystem_config else {
            // Such a launch mounts nothing of the host.
            return Ok(());
        };
        let working_dir = fs.working_dir.as_ref().or(self.config.working_dir.as_ref());
        let views = self.config.agentharborfs_overlay.iter().flat_map(|view| {
            view.carried_host_paths
                .iter()
                .chain(&view.bind_target)
                .chain(std::iter::once(&view.branch_view_path))
        });
        let places: Vec<PathBuf> = working_dir
            .into_iter()
            .chain(fs.bind_mounts.iter().chain(&fs.readonly_bind_mounts).flat_map(|(s, t)| [s, t]))
            .chain(&fs.readonly_paths)
            .chain(&fs.overlay_paths)
            .chain(views)
            .map(PathBuf::from)
            .collect();
        refuse_whole_tree(&places)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NamespaceConfig, ProcessConfig};
    use super::*;
    use crate::scratch_user_env::ScratchUserEnv;
    use sandbox_fs::FilesystemConfig;

    const REFUSED: &str = "it leads to /, all files of this computer";

    fn text(path: &Path) -> String {
        path.to_str().expect("a UTF-8 path").to_string()
    }

    fn manager(config: ProcessConfig, fs: FilesystemConfig) -> ProcessManager {
        ProcessManager::with_config(config)
            .with_namespace_config(NamespaceConfig {
                user_ns: true,
                mount_ns: true,
                ..NamespaceConfig::default()
            })
            .with_filesystem_config(fs)
    }

    /// One way a launch is given a place, tried with a link to `/` (also one
    /// link further away), `/` itself, and, as the control, a link to an
    /// ordinary folder and one to the folder around the home, whose hidden
    /// places are covered.
    fn refused_when_given(way: &str, launch: impl Fn(String) -> (ProcessConfig, FilesystemConfig)) {
        let user = ScratchUserEnv::new();
        let base = user.home().join("work");
        std::fs::create_dir_all(base.join("ordinary")).expect("ordinary folder");
        let link = |name: &str, target: &Path| {
            let link = base.join(name);
            std::os::unix::fs::symlink(target, &link).expect("link");
            link
        };
        let around = user.home().parent().expect("the folder around the home");
        for place in [
            link("folder", &base.join("ordinary")),
            link("around", around),
        ] {
            let (config, fs) = launch(text(&place));
            if let Err(error) = manager(config, fs).prepare_launch() {
                panic!("{way}: {} must be accepted: {error}", place.display());
            }
        }
        let root = link("root", Path::new("/"));
        let further = link("further", &root);
        for place in [root, further, PathBuf::from("/")] {
            let (config, fs) = launch(text(&place));
            let said = manager(config, fs)
                .prepare_launch()
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(
                said.contains(REFUSED) && said.contains(&text(&place)),
                "{way}: {} must be refused, got {said:?}",
                place.display()
            );
        }
    }

    #[test]
    #[serial_test::file_serial]
    fn a_working_directory_that_leads_to_the_whole_tree_is_refused() {
        refused_when_given("working directory", |place| {
            let config = ProcessConfig {
                working_dir: Some(place),
                ..ProcessConfig::default()
            };
            (config, FilesystemConfig::default())
        });
    }

    #[test]
    #[serial_test::file_serial]
    fn a_writable_path_that_leads_to_the_whole_tree_is_refused() {
        refused_when_given("writable path", |place| {
            let fs = FilesystemConfig {
                bind_mounts: vec![(place.clone(), place)],
                ..FilesystemConfig::default()
            };
            (ProcessConfig::default(), fs)
        });
    }

    #[test]
    #[serial_test::file_serial]
    fn a_read_only_path_that_leads_to_the_whole_tree_is_refused() {
        refused_when_given("read-only path", |place| {
            let fs = FilesystemConfig {
                readonly_bind_mounts: vec![(place.clone(), place)],
                ..FilesystemConfig::default()
            };
            (ProcessConfig::default(), fs)
        });
        refused_when_given("read-only tree", |place| {
            let fs = FilesystemConfig {
                readonly_paths: vec![place],
                ..FilesystemConfig::default()
            };
            (ProcessConfig::default(), fs)
        });
    }

    #[test]
    #[serial_test::file_serial]
    fn an_overlay_that_leads_to_the_whole_tree_is_refused() {
        refused_when_given("overlay", |place| {
            let fs = FilesystemConfig {
                overlay_paths: vec![place],
                ..FilesystemConfig::default()
            };
            (ProcessConfig::default(), fs)
        });
    }

    /// The setup mounts the folder it opened. A link that was turned to `/`
    /// after the launcher asked is refused there, before anything is mounted.
    ///
    /// The steps run on a thread of their own. A process that may mount gives
    /// it a mount namespace first, so a step that fails to refuse changes
    /// nothing outside; any other process cannot mount.
    #[test]
    fn a_link_turned_to_the_whole_tree_later_is_refused_when_it_is_mounted() {
        let scratch = tempfile::tempdir().expect("scratch folder");
        let folder = scratch.path().join("folder");
        let link = scratch.path().join("link");
        std::fs::create_dir(&folder).expect("folder");
        std::os::unix::fs::symlink(&folder, &link).expect("link");
        open_grant(&link, true).expect("a link to an ordinary folder");
        std::fs::remove_file(&link).expect("remove the link");
        std::os::unix::fs::symlink("/", &link).expect("turn the link");

        let fs = FilesystemConfig {
            bind_mounts: vec![(text(&link), text(&link))],
            blacklist_paths: Vec::new(),
            ..FilesystemConfig::default()
        };
        let manager = manager(ProcessConfig::default(), fs);
        let plan = sandbox_fs::policy::WritePlan {
            overlays: vec![link.clone()],
            writable: vec![link],
            seal_root: true,
            ..Default::default()
        };
        let steps = move || {
            use nix::mount::{MsFlags, mount};
            if nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWNS).is_ok() {
                let private = MsFlags::MS_REC | MsFlags::MS_PRIVATE;
                mount(None::<&str>, "/", None::<&str>, private, None::<&str>)
                    .expect("a mount namespace of our own");
            }
            [
                ("bind", manager.setup_filesystem_bind_mounts()),
                (
                    "overlay",
                    manager.mount_ephemeral_overlays(&plan).map(|_| ()),
                ),
                ("seal", manager.seal_tree(&plan, &plan.overlays, &[])),
            ]
            .map(|(step, outcome)| {
                let said = outcome.err().map(|error| error.to_string());
                (step, said.unwrap_or_default())
            })
        };
        for (step, said) in std::thread::spawn(steps).join().expect("the steps end") {
            assert!(said.contains(REFUSED), "{step}: got {said:?}");
        }
    }

    thread_local! {
        /// What a test does right after a grant was judged, once.
        static AFTER_JUDGING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn after_judging() {
        if let Some(step) = AFTER_JUDGING.with(|step| step.borrow_mut().take()) {
            step();
        }
    }

    /// Set in the second run of a test, which has namespaces of its own.
    const INSIDE: &str = "SANDBOX_WHOLE_TREE_TEST_INSIDE";

    /// Give a link to an ordinary folder to `mount_it`, one step of the
    /// sandbox's setup, and turn the link to `/` right after the step has
    /// judged it. The folder that was judged is mounted, and nothing on `/`.
    ///
    /// `name` is the calling test, which runs itself again in a user and mount
    /// namespace of its own to be allowed to mount.
    fn mounted_as_judged(name: &str, mount_it: impl Fn(&Path) -> Result<()>) {
        use ah_process_output::ReliableOutput as _;
        use std::os::fd::AsRawFd as _;

        if std::env::var_os(INSIDE).is_none() {
            // Removed here: in the second run it holds mounts.
            let scratch = tempfile::tempdir().expect("scratch folder");
            let out = std::process::Command::new("unshare")
                .args(["--user", "--map-root-user", "--mount", "--"])
                .arg(std::env::current_exe().expect("test executable"))
                .arg(format!("process::whole_tree::tests::{name}"))
                .args(["--exact", "--nocapture", "--test-threads=1"])
                .env(INSIDE, "1")
                .env("TMPDIR", scratch.path())
                .stdin(std::process::Stdio::null())
                .reliable_output()
                .expect("run the test again");
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            // A name that matches no test exits 0 as well.
            assert!(
                out.status.success() && said.contains("1 passed"),
                "{name}, second run:\n{said}"
            );
            return;
        }
        let scratch = tempfile::tempdir().expect("scratch folder");
        let base = scratch.path().canonicalize().expect("resolve the folder");
        let (judged, link) = (base.join("judged"), base.join("link"));
        std::fs::create_dir(&judged).expect("folder");
        std::os::unix::fs::symlink(&judged, &link).expect("link");
        let mounts_at = |place: &Path| {
            let mounts = std::fs::read_to_string("/proc/self/mountinfo").expect("mounts");
            let place = text(place);
            mounts
                .lines()
                .filter(|line| line.split(' ').nth(4) == Some(place.as_str()))
                .count()
        };
        let at_root = mounts_at(Path::new("/"));
        // A clone of the scratch folder's mount: it stays writable when the
        // tree is sealed.
        let beside = sandbox_fs::mount_api::clone_tree(&base).expect("clone");
        AFTER_JUDGING.with(|step| {
            *step.borrow_mut() = Some(Box::new(move || {
                let link = format!("/proc/self/fd/{}/link", beside.as_raw_fd());
                std::fs::remove_file(&link).expect("remove the link");
                std::os::unix::fs::symlink("/", &link).expect("turn the link");
            }));
        });
        let outcome = mount_it(&link).map_err(|error| error.to_string());
        assert!(is_whole_tree(&link), "the link was not turned: {outcome:?}");
        assert_eq!(
            (outcome, mounts_at(&judged), mounts_at(Path::new("/"))),
            (Ok(()), 1, at_root),
            "(outcome, mounts on the judged folder, mounts on /)"
        );
    }

    #[test]
    fn a_writable_path_is_mounted_as_it_was_judged() {
        mounted_as_judged("a_writable_path_is_mounted_as_it_was_judged", |link| {
            let fs = FilesystemConfig {
                bind_mounts: vec![(text(link), text(link))],
                ..FilesystemConfig::default()
            };
            manager(ProcessConfig::default(), fs).setup_filesystem_bind_mounts()
        });
    }

    #[test]
    fn an_overlay_is_mounted_as_it_was_judged() {
        mounted_as_judged("an_overlay_is_mounted_as_it_was_judged", |link| {
            let plan = sandbox_fs::policy::WritePlan {
                overlays: vec![link.to_path_buf()],
                ..Default::default()
            };
            manager(ProcessConfig::default(), FilesystemConfig::default())
                .mount_ephemeral_overlays(&plan)
                .map(|_| ())
        });
    }

    /// The working folder is bound like every writable path. In the static
    /// posture it is mounted once more when the tree is sealed, to stay
    /// writable.
    #[test]
    fn a_working_directory_is_kept_writable_as_it_was_judged() {
        mounted_as_judged(
            "a_working_directory_is_kept_writable_as_it_was_judged",
            |link| {
                let config = ProcessConfig {
                    working_dir: Some(text(link)),
                    ..ProcessConfig::default()
                };
                let plan = sandbox_fs::policy::WritePlan {
                    writable: vec![link.to_path_buf()],
                    seal_root: true,
                    ..Default::default()
                };
                manager(config, FilesystemConfig::default()).seal_tree(&plan, &[], &[])
            },
        );
    }
}
