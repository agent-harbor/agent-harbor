// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The paths a launch is given to write to, with their symbolic links
//! resolved once.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3 ("A grant
//! through a link").
//!
//! A launch checks what it is given long before the sandbox mounts it: a copy
//! of the workspace can be made in between. If the mount followed the link a
//! second time, whoever can change the link would choose what the sandbox may
//! write to. So the launcher resolves every such path here, before its first
//! check, and passes on the real path alone. The link's name is kept for one
//! purpose: where the sandbox covers the folder that holds the link, it makes
//! the link again, to the path that was resolved, so the name still works.
//! Both names then lead to one place, with the same covers on it.

use std::os::fd::AsFd as _;
use std::path::{Path, PathBuf};

use sandbox_fs::mount_api;
use tracing::warn;

use crate::Result;
use crate::error::Error;

/// What the name of a grant led to when it was resolved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Place {
    /// The path without a link. What did not exist is named below its nearest
    /// existing folder.
    Real(PathBuf),
    /// A link to nothing, or a path that cannot be resolved: never granted.
    Nowhere,
    /// Not an absolute path without `..`. It is passed on as it is; the write
    /// policy refuses it.
    AsNamed,
}

/// One path a launch is given.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Grant {
    name: PathBuf,
    place: Place,
    /// The names that lead to the place through a link: as it was given, and
    /// with the links in the folder around it resolved.
    links: Vec<PathBuf>,
}

/// The paths a launch is given to write to, resolved once (see the
/// [module documentation](self)).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GrantedPaths {
    grants: Vec<Grant>,
}

impl GrantedPaths {
    /// Resolve `names`. This is the only look at them; call it before the
    /// first check of the launch.
    pub fn resolve<I>(names: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<PathBuf>,
    {
        let grants = names
            .into_iter()
            .map(|name| {
                let name: PathBuf = name.into();
                let place = resolve_once(&name);
                if place == Place::Nowhere {
                    warn!(
                        path = %name.display(),
                        "a path given to the sandbox leads nowhere or cannot be resolved; it is \
                         not granted"
                    );
                }
                let links = match &place {
                    Place::Real(real) => names_through_links(&name, real),
                    Place::Nowhere | Place::AsNamed => Vec::new(),
                };
                Grant { name, place, links }
            })
            .collect();
        Self { grants }
    }

    /// The paths to grant, each once.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.paths_for(self.grants.iter().map(|grant| &grant.name))
    }

    /// `names` with each one that was resolved here replaced by the path it
    /// led to then, each once. One that led nowhere is left out, and one that
    /// was not resolved here stays as it is.
    #[must_use]
    pub fn paths_for<'a>(&self, names: impl IntoIterator<Item = &'a PathBuf>) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = Vec::new();
        for name in names {
            let known = self.grants.iter().find(|grant| grant.name == *name);
            let path = match known.map(|grant| &grant.place) {
                Some(Place::Real(real)) => real,
                Some(Place::Nowhere) => continue,
                Some(Place::AsNamed) | None => name,
            };
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
        paths
    }

    /// The names that lead to a granted path through a link, with that path,
    /// outermost first.
    #[must_use]
    pub fn links(&self) -> Vec<(&Path, &Path)> {
        let mut links: Vec<(&Path, &Path)> = Vec::new();
        for grant in &self.grants {
            if let Place::Real(real) = &grant.place {
                links.extend(grant.links.iter().map(|name| (name.as_path(), real.as_path())));
            }
        }
        links.sort_by_key(|(name, _)| name.components().count());
        links
    }

    /// Whether `path` is one of the resolved paths.
    pub(super) fn holds(&self, path: &Path) -> bool {
        self.real_paths().any(|real| real == path)
    }

    /// Refuse the launch when a resolved path leads somewhere else by now: a
    /// folder on it, or the path itself, was replaced by a link. Called right
    /// before the paths are mounted. A path with nothing at it is no error:
    /// there is nothing to mount.
    ///
    /// # Errors
    ///
    /// [`Error::Execution`], naming the path.
    pub(super) fn refuse_replaced(&self) -> Result<()> {
        for real in self.real_paths() {
            let why = match std::fs::canonicalize(real) {
                Ok(found) if found == real => continue,
                Ok(found) => format!("it leads to {} now", found.display()),
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && std::fs::symlink_metadata(real).is_err() =>
                {
                    continue;
                }
                Err(error) => error.to_string(),
            };
            return Err(Error::Execution(format!(
                "refusing to start: {}, which the sandbox is given, was replaced after it was \
                 checked: {why}",
                real.display()
            )));
        }
        Ok(())
    }

    fn real_paths(&self) -> impl Iterator<Item = &Path> {
        self.grants.iter().filter_map(|grant| match &grant.place {
            Place::Real(real) => Some(real.as_path()),
            Place::Nowhere | Place::AsNamed => None,
        })
    }
}

/// Bind the granted directory `dir` onto itself from a descriptor opened
/// without following a link, so no link put on its path meanwhile is mounted.
pub(super) fn bind_directory(dir: &Path) -> Result<()> {
    mount_api::open_directory_no_symlinks(dir)
        .and_then(|fd| mount_api::bind_directory_onto_itself(fd.as_fd(), None))
        .map_err(|error| {
            Error::Execution(format!(
                "bind the granted directory {}: {error}",
                dir.display()
            ))
        })
}

/// The place `name` leads to now.
fn resolve_once(name: &Path) -> Place {
    if !sandbox_fs::policy::is_normalized_absolute(name) {
        return Place::AsNamed;
    }
    for existing in name.ancestors() {
        match std::fs::canonicalize(existing) {
            Ok(real) => {
                // Joining nothing would add a trailing separator.
                let real = match name.strip_prefix(existing) {
                    Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                    _ => real,
                };
                // The filesystem configuration holds UTF-8 text.
                return if real.to_str().is_some() {
                    Place::Real(real)
                } else {
                    Place::Nowhere
                };
            }
            // Missing, and no link to a missing place either: the folder
            // around it decides.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(existing).is_err() => {}
            Err(_) => return Place::Nowhere,
        }
    }
    Place::Nowhere
}

/// The spellings of `name` that lead to `real` through a link: its own, and
/// its last part in the resolved folder around it, which is the name the link
/// has where a cover is made at that folder's real path.
fn names_through_links(name: &Path, real: &Path) -> Vec<PathBuf> {
    // Without `.` and a trailing separator, which would name the target.
    let name: PathBuf = name.components().collect();
    let in_real_folder = name
        .parent()
        .and_then(|folder| std::fs::canonicalize(folder).ok())
        .zip(name.file_name())
        .map(|(folder, last)| folder.join(last));
    let mut links = Vec::new();
    for spelling in std::iter::once(name).chain(in_real_folder) {
        if spelling != real && !links.contains(&spelling) {
            links.push(spelling);
        }
    }
    links
}

#[cfg(test)]
mod tests {
    //! Real files, folders and links in a temporary folder. No stand-ins.
    //! That a sandbox grants the paths is tested with real sandboxes in
    //! `crates/ah-cli/tests/sandbox_hidden_logins_linux.rs`.

    use super::super::{NamespaceConfig, ProcessManager};
    use super::*;
    use crate::scratch_user_env::ScratchUserEnv;
    use std::os::unix::fs::symlink;

    struct Scratch {
        _dir: tempfile::TempDir,
        base: PathBuf,
    }

    /// A temporary folder, resolved, with the folders `first` and `second`.
    fn scratch() -> Scratch {
        let dir = tempfile::tempdir().expect("temporary folder");
        let base = dir.path().canonicalize().expect("resolve the temporary folder");
        for folder in ["first", "second"] {
            std::fs::create_dir(base.join(folder)).expect("folder");
        }
        Scratch { _dir: dir, base }
    }

    /// Have the link `link` lead to `target` instead.
    fn swap(link: &Path, target: &Path) {
        std::fs::remove_file(link).expect("remove the link");
        symlink(target, link).expect("new link");
    }

    /// The link is read once: what it leads to afterwards changes nothing.
    #[test]
    fn a_link_changed_after_it_was_resolved_is_not_read_again() {
        let scratch = scratch();
        let link = scratch.base.join("link");
        symlink(scratch.base.join("first"), &link).expect("link");
        let granted = GrantedPaths::resolve([link.clone()]);

        swap(&link, &scratch.base.join("second"));

        let first = scratch.base.join("first");
        assert_eq!(
            granted.paths(),
            std::slice::from_ref(&first),
            "the folder that was checked"
        );
        assert_eq!(
            granted.paths_for([&link]),
            std::slice::from_ref(&first),
            "by the link's name"
        );
        assert_eq!(
            granted.links(),
            [(link.as_path(), first.as_path())],
            "the link is made again to the folder that was checked"
        );
        granted.refuse_replaced().expect("the folder itself is where it was");
    }

    /// The real path is refused when it, or a folder on it, is replaced by a
    /// link after the check, also where nothing was there at the check.
    #[test]
    fn a_folder_replaced_by_a_link_after_the_check_is_refused() {
        let scratch = scratch();
        let first = scratch.base.join("first");
        std::fs::create_dir(first.join("inner")).expect("inner folder");
        let missing = scratch.base.join("missing");
        let granted = GrantedPaths::resolve([first.join("inner")]);
        let granted_missing = GrantedPaths::resolve([missing.clone()]);
        granted.refuse_replaced().expect("nothing replaced");
        granted_missing.refuse_replaced().expect("nothing there");

        std::fs::rename(&first, scratch.base.join("moved")).expect("move the folder");
        granted.refuse_replaced().expect("nothing there is nothing to mount");
        std::fs::create_dir(scratch.base.join("second/inner")).expect("inner folder");
        symlink(scratch.base.join("second"), &first).expect("link in its place");
        symlink(scratch.base.join("second"), &missing).expect("link where nothing was");

        for granted in [granted, granted_missing] {
            let error = granted.refuse_replaced().expect_err("a replaced folder");
            assert!(
                error.to_string().contains("was replaced after it was checked"),
                "{error}"
            );
        }
    }

    /// Binding a granted folder fails at the opening when a link is in its
    /// place. The control: the folder itself gets past the opening. Without
    /// rights to mount, as here, the bind of it then fails in another way.
    #[test]
    fn a_link_in_place_of_a_granted_folder_is_not_opened() {
        let scratch = scratch();
        let link = scratch.base.join("link");
        symlink(scratch.base.join("second"), &link).expect("link");
        let bind = |dir: &Path| match bind_directory(dir) {
            Ok(()) => {
                // Run as root, it made a mount on this host.
                let _ = nix::mount::umount2(dir, nix::mount::MntFlags::MNT_DETACH);
                String::new()
            }
            Err(error) => error.to_string(),
        };
        let said = bind(&scratch.base.join("first"));
        assert!(
            !said.contains("openat2"),
            "the folder itself is not opened: {said:?}"
        );
        let said = bind(&link);
        assert!(
            said.contains("openat2"),
            "the link in place of a granted folder was opened: {said:?}"
        );
    }

    /// A link to nothing is not granted, a missing path is named below its
    /// real folder, a path the policy refuses is passed on, and two names of
    /// one folder are one grant.
    #[test]
    fn each_kind_of_name_is_resolved_as_documented() {
        let scratch = scratch();
        let first = scratch.base.join("first");
        let link = scratch.base.join("link");
        symlink(&first, &link).expect("link");
        let dangling = scratch.base.join("dangling");
        symlink(scratch.base.join("nothing"), &dangling).expect("link to nothing");

        assert!(GrantedPaths::resolve([dangling]).paths().is_empty());
        assert_eq!(
            GrantedPaths::resolve([link.join("new")]).paths(),
            [first.join("new")]
        );
        for refused in [PathBuf::from("relative"), link.join("../first")] {
            let granted = GrantedPaths::resolve([refused.clone()]);
            assert_eq!(granted.paths(), [refused]);
            assert!(granted.links().is_empty());
        }
        let both = GrantedPaths::resolve([link.clone(), first.clone()]);
        assert_eq!(both.paths(), std::slice::from_ref(&first));
        assert_eq!(both.links(), [(link.as_path(), first.as_path())]);
        let other = scratch.base.join("second");
        assert_eq!(
            both.paths_for([&link, &other]),
            [first, other],
            "a path that was not resolved here stays"
        );
    }

    /// A link in a folder that is itself reached by a link has a name in the
    /// real folder too, where a cover is made.
    #[test]
    fn a_link_is_known_by_its_name_in_the_real_folder() {
        let scratch = scratch();
        let first = scratch.base.join("first");
        let second = scratch.base.join("second");
        symlink(&second, first.join("link")).expect("link");
        let folder = scratch.base.join("folder");
        symlink(&first, &folder).expect("link to the folder");
        let granted = GrantedPaths::resolve([folder.join("link")]);
        let mut names: Vec<&Path> = granted.links().into_iter().map(|(name, _)| name).collect();
        names.sort();
        let mut expected = [first.join("link"), folder.join("link")];
        expected.sort();
        assert_eq!(names, expected);
    }

    /// What preparing a launch says that is given `grants` and hides `hidden`.
    fn prepared(grants: &[&Path], hidden: &[&Path]) -> std::result::Result<(), String> {
        let text = |path: &&Path| path.to_str().expect("a UTF-8 path").to_string();
        let fs = sandbox_fs::FilesystemConfig {
            bind_mounts: grants.iter().map(|path| (text(path), text(path))).collect(),
            hidden_paths: hidden.iter().map(text).collect(),
            ..sandbox_fs::FilesystemConfig::default()
        };
        ProcessManager::new()
            .with_namespace_config(NamespaceConfig {
                user_ns: true,
                mount_ns: true,
                ..NamespaceConfig::default()
            })
            .with_filesystem_config(fs)
            .prepare_launch()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// A hidden place that is also named through a link holds a grant. The
    /// launch starts when the place is hidden by its own path, where the grant
    /// is carried across the cover, and is refused when only the link's name
    /// is hidden, when the grant is the place itself, or when the place holds
    /// the home.
    #[test]
    #[serial_test::file_serial]
    fn a_hidden_place_named_by_a_link_needs_its_own_entry_to_hold_a_grant() {
        let user = ScratchUserEnv::new();
        let scratch = scratch();
        let homes = scratch.base.join("first/homes");
        let own = homes.join("own");
        std::fs::create_dir_all(&own).expect("home in the hidden folder");
        let link = scratch.base.join("link");
        symlink(scratch.base.join("first"), &link).expect("link");
        let linked = link.join("homes");

        prepared(&[&own], &[&homes, &linked]).expect("covered by its own path");
        let to_home = scratch.base.join("to-home");
        let around = user.home().parent().expect("a folder around the home");
        symlink(around, &to_home).expect("link");
        for (case, grant, hidden) in [
            ("no entry of its own", &own, vec![linked.as_path()]),
            (
                "the grant is the place",
                &homes,
                vec![homes.as_path(), linked.as_path()],
            ),
            (
                "the place holds the home",
                &own,
                vec![around, to_home.as_path()],
            ),
        ] {
            let said = prepared(&[grant.as_path()], &hidden).err().unwrap_or_default();
            assert!(said.contains("is a symbolic link"), "{case}: {said:?}");
        }
    }
}
