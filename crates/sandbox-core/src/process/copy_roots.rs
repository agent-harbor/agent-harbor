// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The folders where snapshot providers keep the copies of workspaces, which
//! every sandbox covers wherever its finished view would show them
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2).
//!
//! A ZFS clone holds the whole dataset it was made of: the home's credential
//! folders, other repositories, and beside it the clones of other sessions.
//! A sandbox covers what it hides at the path where it lies, not at the path
//! of a copy, so the folder of the copies is covered as a whole: at its own
//! path, which the host's `/tmp` shows when the private `/tmp` is off or
//! `/tmp` is granted, and at every path where a granted folder around it
//! shows it under another name. The session's own copy, its working directory
//! or its branch view, is carried across the cover with the covers that lie
//! in it. The own copy reaches only as far as those places: a grant that lies
//! in the folder outside them, also elsewhere in the same copy, is refused
//! before anything is mounted, and so is an own place that is, holds or lies
//! in the copy of a credential folder, which no cover hides at the copy's
//! path.

use std::path::{Path, PathBuf};

use super::ProcessManager;
use crate::Result;
use crate::error::Error;

impl ProcessManager {
    /// The folders of workspace copies a launch covers:
    /// [`ah_domain_types::ZFS_CLONE_MOUNT_ROOT`], and those added with
    /// [`ProcessManager::with_snapshot_copy_root`].
    fn snapshot_copy_roots(&self) -> Vec<PathBuf> {
        std::iter::once(PathBuf::from(ah_domain_types::ZFS_CLONE_MOUNT_ROOT))
            .chain(self.launch_options.snapshot_copy_roots.iter().cloned())
            .collect()
    }

    /// The places of this launch that lie in the session's own copy, by
    /// their resolved paths: its working directory, the copy the launcher
    /// names ([`ProcessManager::with_own_snapshot_copy`]), and an overlay's
    /// branch view that is bound over the working directory.
    ///
    /// An overlay bound over a wider target (a whole dataset, its
    /// `bind_target`) shows the copy there; its branch view, the copy's
    /// root, is not a place of this launch at its own path, so it is neither
    /// carried across the cover nor counted as the own copy. Carrying it
    /// would show the whole copy at its own path, without the covers that
    /// lie on the bind target.
    fn own_copy_places(&self) -> Vec<PathBuf> {
        let mut places: Vec<PathBuf> = self.config.working_dir.iter().map(PathBuf::from).collect();
        if let Some(fs) = &self.filesystem_config {
            places.extend(fs.working_dir.iter().map(PathBuf::from));
        }
        places.extend(self.launch_options.own_snapshot_copy.iter().cloned());
        let over_working_dir = self
            .config
            .agentharborfs_overlay
            .as_ref()
            .filter(|overlay| overlay.bind_target.is_none());
        if let Some(overlay) = over_working_dir {
            places.push(PathBuf::from(&overlay.branch_view_path));
            places.push(PathBuf::from(&overlay.fuse_mount_path));
        }
        places.into_iter().filter_map(|place| place.canonicalize().ok()).collect()
    }

    /// Decide, in the launcher before it forks, where this sandbox would show
    /// a folder of workspace copies, and refuse a grant that lies in one.
    ///
    /// The places are the folder itself, by its name and resolved, and for
    /// each bind whose resolved source is the folder or a folder around it,
    /// the same folder below the bind's target. A folder that does not exist
    /// when the launch is planned is planned by its name; nothing is created
    /// for it.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a bind, read-only path or overlay that is or lies
    /// in a folder of copies outside the session's own places there (the
    /// working directory, the branch view or the copy the launcher names,
    /// each with what lies below it, never the folder itself), and for an own
    /// place in a folder of copies that is, holds or lies in the copy of a
    /// credential folder ([`credential_copy_at`]).
    pub(super) fn plan_copy_root_covers(&self) -> Result<Vec<PathBuf>> {
        let mut binds: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut granted: Vec<PathBuf> = Vec::new();
        if let Some(fs) = &self.filesystem_config {
            for (source, target) in fs.bind_mounts.iter().chain(&fs.readonly_bind_mounts) {
                binds.push((source.into(), target.into()));
                granted.push(source.into());
            }
            granted.extend(fs.readonly_paths.iter().map(PathBuf::from));
            granted.extend(fs.overlay_paths.iter().map(PathBuf::from));
        }
        let own = self.own_copy_places();
        let homes = super::credential_folders::credential_homes()?;
        let mut places: Vec<PathBuf> = Vec::new();
        let mut add = |place: PathBuf| {
            if !places.contains(&place) {
                places.push(place);
            }
        };
        for root in self.snapshot_copy_roots() {
            let Ok(real_root) = root.canonicalize() else {
                // No copy lies there now. One mounted before the sandbox
                // starts is still covered; the cover skips a place that does
                // not exist then.
                add(root.clone());
                continue;
            };
            // The session's own copy reaches only as far as its own places
            // (working directory, branch view, the copy the launcher names),
            // and is never the folder of copies itself.
            let mut own_copies: Vec<PathBuf> = own
                .iter()
                .filter(|place| place.starts_with(&real_root) && **place != real_root)
                .cloned()
                .collect();
            if own.contains(&real_root) {
                return Err(Error::Config(format!(
                    "a sandbox cannot work in {}: it is the folder of the copies of workspaces, \
                     which holds the copies of other sessions. Work in the session's own copy",
                    real_root.display()
                )));
            }
            for place in &own_copies {
                if let Some(copy) = credential_copy_at(
                    place,
                    &real_root,
                    &homes,
                    self.launch_options.own_copy_origin.as_ref(),
                ) {
                    return Err(Error::Config(format!(
                        "a sandbox cannot work in {}: in the copy of a workspace it is, holds or \
                         lies in {}, a copy of a credential folder, which no cover hides there. \
                         Work in a folder of the copy that does not hold it",
                        place.display(),
                        copy.display()
                    )));
                }
            }
            own_copies.extend(self.own_workspace_root_in(&real_root, &homes)?);
            for place in &granted {
                // A grant that cannot be resolved cannot be mounted either.
                let Ok(real) = place.canonicalize() else {
                    continue;
                };
                if real.starts_with(&real_root)
                    && !own_copies.iter().any(|copy| real.starts_with(copy))
                {
                    return Err(Error::Config(format!(
                        "a sandbox cannot be given {}: it is or lies in {}, the folder of the \
                         copies of workspaces, which every sandbox covers. Give the workspace \
                         itself",
                        place.display(),
                        root.display()
                    )));
                }
            }
            add(root.clone());
            add(real_root.clone());
            for (source, target) in &binds {
                let Ok(real_source) = source.canonicalize() else {
                    continue;
                };
                if let Ok(below) = real_root.strip_prefix(&real_source) {
                    add(target.join(below));
                }
            }
        }
        Ok(places)
    }

    /// The repository root the launcher grants for the working directory
    /// ([`ProcessManager::with_own_workspace_root`]), resolved, when it lies in
    /// the folder of copies `real_root` and counts as an own place there;
    /// `None` when none is named or it lies elsewhere (or cannot be resolved,
    /// and so cannot be mounted).
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a root in the folder that is the folder itself,
    /// is reached through a link, does not hold the working directory, or
    /// holds the home or a copy of the home or of a credential folder.
    fn own_workspace_root_in(
        &self,
        real_root: &Path,
        homes: &[PathBuf],
    ) -> Result<Option<PathBuf>> {
        let Some(given) = &self.launch_options.own_workspace_root else {
            return Ok(None);
        };
        let Ok(real) = given.canonicalize() else {
            return Ok(None);
        };
        if !real.starts_with(real_root) {
            return Ok(None);
        }
        let refuse = |why: String| {
            Err(Error::Config(format!(
                "a sandbox cannot be given {} as the root of its workspace: {why}",
                given.display()
            )))
        };
        if real == real_root {
            return refuse("it is the folder of the copies of workspaces".to_string());
        }
        if std::path::absolute(given).ok().as_deref() != Some(real.as_path()) {
            return refuse(format!(
                "it is reached through a link (to {}) in the folder of the copies of workspaces",
                real.display()
            ));
        }
        let working_dir = self
            .config
            .working_dir
            .as_deref()
            .and_then(|dir| Path::new(dir).canonicalize().ok());
        if !working_dir.is_some_and(|dir| dir.starts_with(&real)) {
            return refuse("it does not hold the working directory".to_string());
        }
        for home in homes {
            let real_home = home.canonicalize().unwrap_or_else(|_| home.clone());
            if home.starts_with(&real) || real_home.starts_with(&real) {
                return refuse(format!("it holds the home {}", home.display()));
            }
        }
        if let Some(copy) = credential_copy_at(
            &real,
            real_root,
            homes,
            self.launch_options.own_copy_origin.as_ref(),
        ) {
            return refuse(format!(
                "it is, holds or lies in {}, a copy of a credential folder",
                copy.display()
            ));
        }
        if let Some(copy) = home_copy_at(
            &real,
            real_root,
            homes,
            self.launch_options.own_copy_origin.as_ref(),
        ) {
            return refuse(format!(
                "it is or holds {}, a copy of the home",
                copy.display()
            ));
        }
        Ok(Some(real))
    }

    /// Cover each of `places` ([`Self::plan_copy_root_covers`]) that this
    /// sandbox's view shows, with an empty owner-only folder. The sandbox's
    /// own mounts below it, and the session's own copy with the covers that
    /// lie in it, are carried across. Runs after the covers of hidden places,
    /// credential folders and Agent Harbor's state. A place that does not exist
    /// is skipped.
    ///
    /// # Errors
    ///
    /// [`Error::Execution`] when a place cannot be looked at or covered: the
    /// sandbox is then not started.
    pub(super) fn cover_copy_roots(
        &self,
        places: &[PathBuf],
        mounted_overlays: &[PathBuf],
    ) -> Result<()> {
        if places.is_empty() {
            return Ok(());
        }
        let mut carry = self.sandbox_mount_targets();
        carry.extend(mounted_overlays.iter().cloned());
        carry.extend(self.own_copy_places());
        // A second cover on one place, by another name of it, would hide what
        // the first one carried.
        let mut covered = std::collections::HashSet::new();
        for place in places {
            // A place this view does not show needs no cover, and none is
            // created: on a visible host `/tmp` that would create it there.
            match std::fs::symlink_metadata(place) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(Error::Execution(format!(
                        "the sandbox is not started: the folder of workspace copies {} cannot be \
                         looked at: {e}",
                        place.display()
                    )));
                }
            }
            // What is carried lies below the place, never the place itself.
            let real_place = super::fs_policy::resolved(place);
            if !covered.insert(real_place.clone()) {
                continue;
            }
            let carry: Vec<PathBuf> = carry
                .iter()
                .filter(|kept| **kept != *place && **kept != real_place)
                .cloned()
                .collect();
            self.hide_carrying(place, "0700", &carry).map_err(|e| {
                Error::Execution(format!(
                    "the sandbox is not started: the folder of workspace copies {} cannot be \
                     covered: {e}",
                    place.display()
                ))
            })?;
            tracing::debug!(place = %place.display(), "folder of workspace copies covered");
        }
        Ok(())
    }
}

/// The copy of a credential folder of `homes` that `place`, a session's own
/// place in the folder of copies `root` (both resolved), is, holds or lies
/// in, or `None`.
///
/// With the copy's origin ([`source_of_copy`]), the copy of each credential
/// folder (as named and resolved) that lies in the copied host folder is
/// looked for where it lies, and nothing else counts. Without it, where the
/// copy's tree lay is not known here. Each credential folder is taken as named below its home and
/// below the home with its links resolved, and at its own resolved target
/// when it is a link. Its copy lies either at the copy's top, as the folder's
/// path below its home (the home copied itself) or as its own name (the
/// folder around it copied itself), or anywhere in the copy as a longer
/// ending of its path (`<home's name>/<folder>`, or more of the path before
/// it). Each is looked for below each folder between the copy's top and
/// `place`. A folder of a repository that has such a name refuses too, and so
/// does one that cannot be looked at: the check fails closed.
pub(super) fn credential_copy_at(
    place: &Path,
    root: &Path,
    homes: &[PathBuf],
    origin: Option<&(PathBuf, PathBuf)>,
) -> Option<PathBuf> {
    let top = copy_around(place, root)?;
    if let Some(source) = source_of_copy(&top, root, origin) {
        let exact: Vec<PathBuf> = homes
            .iter()
            .flat_map(|home| {
                let mut spellings = vec![home.clone()];
                spellings.extend(home.canonicalize().ok().filter(|real| real != home));
                spellings
            })
            .flat_map(|home| {
                super::credential_folders::HOME_CREDENTIAL_FOLDERS
                    .iter()
                    .flat_map(move |folder| {
                        let path = home.join(folder);
                        let target = path.canonicalize().ok();
                        std::iter::once(path).chain(target)
                    })
            })
            .filter_map(|path| path.strip_prefix(&source).ok().map(Path::to_path_buf))
            .collect();
        return copy_in(place, &top, &exact, &[], true);
    }
    let names = |path: &Path| -> Vec<std::ffi::OsString> {
        path.components()
            .filter_map(|part| match part {
                std::path::Component::Normal(name) => Some(name.to_owned()),
                _ => None,
            })
            .collect()
    };
    let mut at_top: Vec<PathBuf> = Vec::new();
    let mut anywhere: Vec<PathBuf> = Vec::new();
    for home in homes {
        let mut spellings = vec![home.clone()];
        spellings.extend(home.canonicalize().ok().filter(|real| real != home));
        for folder in super::credential_folders::HOME_CREDENTIAL_FOLDERS {
            at_top.push(PathBuf::from(folder));
            let mut paths: Vec<PathBuf> = spellings.iter().map(|home| home.join(folder)).collect();
            if let Ok(target) = home.join(folder).canonicalize() {
                if !paths.contains(&target) {
                    at_top.extend(target.file_name().map(PathBuf::from));
                    // Its target is a folder of its own: its last name alone
                    // counts only at the top, its longer endings anywhere.
                    paths.push(target);
                }
            }
            for path in &paths {
                let parts = names(path);
                let shortest = if paths[..spellings.len()].contains(path) {
                    Path::new(folder).components().count()
                } else {
                    1
                };
                for start in 0..parts.len().saturating_sub(shortest) {
                    anywhere.push(parts[start..].iter().collect());
                }
            }
        }
    }
    copy_in(place, &top, &at_top, &anywhere, true)
}

/// The copy of the home of `homes` that `place`, an own place in the folder
/// of copies `root` (both resolved), is or holds, or `None` (a place that
/// lies in it is judged by its credential folders alone): a
/// folder named as an ending of the home's path, written or with its links
/// resolved, anywhere between the copy's top and `place` or below `place`.
/// A home copied as the copy itself has no such name; it is found by its
/// credential folders ([`credential_copy_at`]).
pub(super) fn home_copy_at(
    place: &Path,
    root: &Path,
    homes: &[PathBuf],
    origin: Option<&(PathBuf, PathBuf)>,
) -> Option<PathBuf> {
    let top = copy_around(place, root)?;
    if let Some(source) = source_of_copy(&top, root, origin) {
        let exact: Vec<PathBuf> = homes
            .iter()
            .flat_map(|home| std::iter::once(home.clone()).chain(home.canonicalize().ok()))
            .filter_map(|home| home.strip_prefix(&source).ok().map(Path::to_path_buf))
            .collect();
        return copy_in(place, &top, &exact, &[], false);
    }
    let mut anywhere: Vec<PathBuf> = Vec::new();
    for home in homes {
        let mut spellings = vec![home.clone()];
        spellings.extend(home.canonicalize().ok().filter(|real| real != home));
        for spelling in spellings {
            let parts: Vec<_> = spelling
                .components()
                .filter(|part| matches!(part, std::path::Component::Normal(_)))
                .collect();
            for start in 0..parts.len() {
                anywhere.push(parts[start..].iter().collect());
            }
        }
    }
    copy_in(place, &top, &[], &anywhere, false)
}

/// The host folder that the copy `top` in the folder of copies `root` is the
/// copy of, by the origin the launcher names
/// ([`ProcessManager::with_own_copy_origin`]): `None` without one, or when it
/// names another copy. A copy keeps the tree it was made of, so the folder
/// as many levels above the origin's source as its copy lies below `top`.
fn source_of_copy(top: &Path, root: &Path, origin: Option<&(PathBuf, PathBuf)>) -> Option<PathBuf> {
    let (copy, source) = origin?;
    let copy = copy.canonicalize().ok()?;
    // A source that cannot be resolved places nothing: the names decide.
    let source = source.canonicalize().ok()?;
    if copy_around(&copy, root)? != top {
        return None;
    }
    let depth = copy.strip_prefix(top).ok()?.components().count();
    source.ancestors().nth(depth).map(Path::to_path_buf)
}

/// The first of `at_top` below `top`, then of `anywhere` below `top` or a
/// folder between it and `place`, that is or lies in `place`, or, when
/// `lies_in` is set, holds it, and that exists or cannot be looked at (the
/// search fails closed); a file, or a path through one, is none.
fn copy_in(
    place: &Path,
    top: &Path,
    at_top: &[PathBuf],
    anywhere: &[PathBuf],
    lies_in: bool,
) -> Option<PathBuf> {
    let bases: Vec<&Path> = place.ancestors().take_while(|base| base.starts_with(top)).collect();
    let found = |base: &Path, ending: &Path| {
        let copy = base.join(ending);
        let present = match std::fs::symlink_metadata(&copy) {
            // A copy of a folder is a folder; a link may lead to one.
            Ok(metadata) => !metadata.is_file(),
            Err(error) => !matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ),
        };
        ((copy.starts_with(place) || (lies_in && place.starts_with(&copy))) && present)
            .then_some(copy)
    };
    at_top.iter().find_map(|ending| found(top, ending)).or_else(|| {
        anywhere
            .iter()
            .find_map(|ending| bases.iter().find_map(|base| found(base, ending)))
    })
}

/// The copy that `place` (resolved) is or lies in: the folder directly below
/// `root` (resolved) on its way. `None` for a place outside `root`, and for
/// `root` itself.
fn copy_around(place: &Path, root: &Path) -> Option<PathBuf> {
    let first = place.strip_prefix(root).ok()?.components().next()?;
    Some(root.join(first))
}

#[cfg(test)]
mod tests {
    use super::super::{NamespaceConfig, ProcessConfig};
    use super::*;
    use crate::scratch_user_env::ScratchUserEnv;

    fn text(path: &Path) -> String {
        path.to_str().expect("a UTF-8 path").to_string()
    }

    /// A scratch folder (resolved) with a folder of copies `copies` holding
    /// the copies `own` and `other`, each with a `ws` folder.
    struct Fixture {
        _user: ScratchUserEnv,
        _scratch: tempfile::TempDir,
        base: PathBuf,
        copies: PathBuf,
        own: PathBuf,
        other: PathBuf,
    }

    fn fixture() -> Fixture {
        let user = ScratchUserEnv::new();
        let scratch = tempfile::tempdir().expect("scratch");
        let base = scratch.path().canonicalize().expect("resolved scratch");
        let copies = base.join("copies");
        let (own, other) = (copies.join("own"), copies.join("other"));
        for dir in [&own, &other] {
            std::fs::create_dir_all(dir.join("ws")).expect("copy");
        }
        Fixture {
            _user: user,
            _scratch: scratch,
            base,
            copies,
            own,
            other,
        }
    }

    /// What planning the covers says for a launch in `working_dir` with the
    /// binds `rw` (onto themselves) and `ro` (source, target).
    fn planned(
        f: &Fixture,
        working_dir: &Path,
        rw: &[&Path],
        ro: &[(&Path, &Path)],
    ) -> std::result::Result<Vec<PathBuf>, String> {
        manager(f, working_dir, rw, ro, None)
            .plan_copy_root_covers()
            .map_err(|error| error.to_string())
    }

    /// [`planned`], with `root` named as the repository root the launcher
    /// grants for the working directory.
    fn planned_with_root(
        f: &Fixture,
        working_dir: &Path,
        rw: &[&Path],
        root: &Path,
    ) -> std::result::Result<Vec<PathBuf>, String> {
        manager(f, working_dir, rw, &[], None)
            .with_own_workspace_root(Some(root.to_path_buf()))
            .plan_copy_root_covers()
            .map_err(|error| error.to_string())
    }

    /// [`planned`], with `origin` named as the copy's origin.
    fn planned_with_origin(
        f: &Fixture,
        working_dir: &Path,
        rw: &[&Path],
        origin: (&Path, &Path),
    ) -> std::result::Result<Vec<PathBuf>, String> {
        manager(f, working_dir, rw, &[], None)
            .with_own_copy_origin(Some((origin.0.to_path_buf(), origin.1.to_path_buf())))
            .plan_copy_root_covers()
            .map_err(|error| error.to_string())
    }

    /// The process manager [`planned`] plans with, naming `own` as the
    /// session's own copy.
    fn manager(
        f: &Fixture,
        working_dir: &Path,
        rw: &[&Path],
        ro: &[(&Path, &Path)],
        own: Option<&Path>,
    ) -> ProcessManager {
        let fs = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: rw.iter().map(|path| (text(path), text(path))).collect(),
            working_dir: Some(text(working_dir)),
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode: false,
            ipc_endpoint_dirs: Vec::new(),
            readonly_bind_mounts: ro
                .iter()
                .map(|(source, target)| (text(source), text(target)))
                .collect(),
            hidden_paths: Vec::new(),
        };
        ProcessManager::with_config(ProcessConfig {
            working_dir: Some(text(working_dir)),
            ..ProcessConfig::default()
        })
        .with_namespace_config(NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            ..NamespaceConfig::default()
        })
        .with_filesystem_config(fs)
        .with_snapshot_copy_root(f.copies.clone())
        .with_own_snapshot_copy(own.map(Path::to_path_buf))
    }

    #[test]
    fn the_folder_of_copies_is_covered_by_its_own_name() {
        let f = fixture();
        let work = f.base.join("work");
        std::fs::create_dir_all(&work).expect("work");
        let places = planned(&f, &work, &[&work], &[]).expect("an ordinary launch is accepted");
        assert!(
            places.contains(&f.copies),
            "the folder itself must be covered: {places:?}"
        );
    }

    #[test]
    fn a_folder_around_it_granted_under_another_name_is_covered_there() {
        let f = fixture();
        let work = f.base.join("work");
        let elsewhere = f.base.join("elsewhere");
        std::fs::create_dir_all(&work).expect("work");
        std::fs::create_dir_all(&elsewhere).expect("target");
        let places = planned(&f, &work, &[&work], &[(&f.base, &elsewhere)]).expect("accepted");
        assert!(
            places.contains(&elsewhere.join("copies")),
            "the folder must be covered below the bind's target as well: {places:?}"
        );
    }

    #[test]
    fn a_grant_in_another_copy_is_refused_and_the_own_copy_is_not() {
        let f = fixture();
        let own_ws = f.own.join("ws");
        planned(&f, &own_ws, &[&own_ws], &[]).expect("the session's own copy must stay usable");
        for (way, rw, ro) in [
            ("read-write", vec![f.other.join("ws")], vec![]),
            ("read-only", vec![], vec![f.other.join("ws")]),
            ("the folder itself", vec![f.copies.clone()], vec![]),
        ] {
            let rw: Vec<&Path> = rw.iter().map(PathBuf::as_path).collect();
            let ro: Vec<(&Path, &Path)> = ro.iter().map(|p| (p.as_path(), p.as_path())).collect();
            let error = planned(&f, &own_ws, &rw, &ro).expect_err(&format!(
                "{way}: a grant beside the own copy must be refused"
            ));
            assert!(
                error.contains("the folder of the copies of workspaces"),
                "{way}: the refusal must name the folder: {error}"
            );
        }
    }

    /// A grant elsewhere in the session's own copy, outside its working
    /// directory, is refused: there the copy of a home's credential folder
    /// lies uncovered. Control: a grant below the working directory is
    /// accepted.
    #[test]
    fn a_grant_in_the_own_copy_outside_the_working_directory_is_refused() {
        let f = fixture();
        let own_ws = f.own.join("ws");
        let below = own_ws.join("sub");
        let ssh = f.own.join("u/.ssh");
        for dir in [&below, &ssh] {
            std::fs::create_dir_all(dir).expect("folder");
        }
        planned(&f, &own_ws, &[&own_ws], &[(&below, &below)])
            .expect("control: a grant below the working directory must be accepted");
        for (way, rw, ro) in [
            ("read-only", vec![], vec![ssh.clone()]),
            ("read-write", vec![ssh.clone()], vec![]),
            ("the copy's root", vec![f.own.clone()], vec![]),
        ] {
            let rw: Vec<&Path> = std::iter::once(own_ws.as_path())
                .chain(rw.iter().map(PathBuf::as_path))
                .collect();
            let ro: Vec<(&Path, &Path)> = ro.iter().map(|p| (p.as_path(), p.as_path())).collect();
            let error = planned(&f, &own_ws, &rw, &ro).expect_err(&format!(
                "{way}: a grant in the own copy beside the working directory"
            ));
            assert!(
                error.contains("the folder of the copies of workspaces"),
                "{way}: {error}"
            );
        }
    }

    /// A working directory in a copy that is, holds or lies in the copy of
    /// the home's credential folder is refused, wherever the home lay in what
    /// was copied. Control: a working directory beside it is accepted.
    #[test]
    fn a_working_directory_at_or_above_the_copy_of_a_credential_folder_is_refused() {
        let f = fixture();
        let home = f._user.home().to_path_buf();
        let home_name = home.file_name().expect("a named home").to_owned();
        // The copy of a dataset that held the home's parent folder.
        let home_copy = f.own.join(&home_name);
        let ssh = home_copy.join(".ssh");
        let beside = home_copy.join("project");
        for dir in [&ssh, &beside] {
            std::fs::create_dir_all(dir).expect("folder");
        }
        planned(&f, &beside, &[&beside], &[])
            .expect("control: a working directory beside the credential folder's copy");
        // A folder of a repository named like a credential folder, below the
        // copy's top and not in a folder named like the home, is no copy of one.
        let repository = f.other.join("ws/repo");
        std::fs::create_dir_all(repository.join(".docker")).expect("repository");
        planned(&f, &repository, &[&repository], &[])
            .expect("control: a repository's own .docker folder");
        // The copy of the home itself: its credential folders at the copy's top.
        std::fs::create_dir_all(f.other.join(".gnupg")).expect("home copied whole");
        let error = planned(&f, &f.other, &[&f.other], &[])
            .expect_err("the copy of the home itself holds the copy of its .gnupg");
        assert!(error.contains(&text(&f.other.join(".gnupg"))), "{error}");
        for working_dir in [
            f.own.clone(),
            home_copy.clone(),
            ssh.clone(),
            ssh.join("keys"),
        ] {
            std::fs::create_dir_all(&working_dir).expect("working directory");
            let error = planned(&f, &working_dir, &[&working_dir], &[]).expect_err(&format!(
                "{} holds or lies in the copy of the home's .ssh",
                working_dir.display()
            ));
            assert!(
                error.contains("a copy of a credential folder") && error.contains(&text(&ssh)),
                "{}: {error}",
                working_dir.display()
            );
        }
    }

    /// A working directory that is the folder of copies itself is refused,
    /// and nothing of the folder is carried across its cover.
    #[test]
    fn a_working_directory_that_is_the_folder_of_copies_is_refused() {
        let f = fixture();
        let own_ws = f.own.join("ws");
        planned(&f, &own_ws, &[&own_ws], &[]).expect("control: a working directory in a copy");
        let error = planned(&f, &f.copies, &[], &[])
            .expect_err("the folder of copies as the working directory");
        assert!(
            error.contains("it is the folder of the copies of workspaces"),
            "{error}"
        );
    }

    /// The home's credential folders are found in a copy also when the
    /// home is reached through a link, by the name of the folder it leads to.
    #[test]
    fn the_copy_of_a_credential_folder_of_a_linked_home_is_found() {
        let f = fixture();
        let real_home = f._user.home().to_path_buf();
        let real_name = real_home.file_name().expect("a named home").to_owned();
        let link = f.base.join("linked-home");
        std::os::unix::fs::symlink(&real_home, &link).expect("link to the home");
        let _home = HomeFor::set(&link);
        let ssh = f.own.join("data").join(&real_name).join(".ssh");
        std::fs::create_dir_all(&ssh).expect("the copy of the real home's .ssh");
        let beside = f.own.join("data/project");
        std::fs::create_dir_all(&beside).expect("folder");
        planned(&f, &beside, &[&beside], &[]).expect("control: a folder beside it");
        let above = f.own.join("data");
        let error = planned(&f, &above, &[&above], &[])
            .expect_err("a working directory above the copy of the linked home's .ssh");
        assert!(error.contains(&text(&ssh)), "{error}");
    }

    /// A repository that is the copy's top and holds a `.docker` folder of
    /// its own: without the copy's origin it cannot be told from a copied
    /// home and is refused (fails closed); with its origin, a host folder that
    /// holds no home, it is accepted.
    #[test]
    fn a_repository_at_the_copys_top_with_a_folder_named_like_a_credential_folder_is_judged_by_its_origin()
     {
        let f = fixture();
        std::fs::create_dir_all(f.own.join(".docker")).expect("the repository's .docker");
        let error = planned(&f, &f.own, &[&f.own], &[])
            .expect_err("without an origin: a repository at the copy's top with a .docker folder");
        assert!(error.contains("a copy of a credential folder"), "{error}");
        let source = f.base.join("repositories/app");
        std::fs::create_dir_all(&source).expect("the copy's source");
        planned_with_origin(&f, &f.own, &[&f.own], (&f.own, &source)).expect(
            "with its origin, the repository's own .docker is no copy of a credential folder",
        );
    }

    /// With the copy's origin, the copy of the home's `.ssh` is found where it
    /// lies, and a folder elsewhere with the same names is not taken for it.
    #[test]
    fn with_the_copys_origin_the_copy_of_a_credential_folder_is_found_where_it_lies() {
        let f = fixture();
        let home = f._user.home().to_path_buf();
        let home_name = home.file_name().expect("a named home").to_owned();
        let host = home.parent().expect("the home's folder").to_path_buf();
        // The copy `own` is the copy of the folder that holds the home.
        let ssh = f.own.join(&home_name).join(".ssh");
        let alike = f.own.join("ws/vendored").join(&home_name).join(".ssh");
        for dir in [&ssh, &alike] {
            std::fs::create_dir_all(dir).expect("folder");
        }
        let error = planned_with_origin(&f, &f.own, &[&f.own], (&f.own, &host))
            .expect_err("the copy holds the copy of the home's .ssh");
        assert!(error.contains(&text(&ssh)), "{error}");
        let vendored = f.own.join("ws/vendored");
        planned_with_origin(&f, &vendored, &[&vendored], (&f.own, &host))
            .expect("a folder named like the home elsewhere in the copy is no copy of it");
        let error = planned(&f, &vendored, &[&vendored], &[])
            .expect_err("control: without the origin the names decide");
        assert!(error.contains(&text(&alike)), "{error}");
    }

    /// Points `HOME` at another spelling for a test's duration.
    struct HomeFor(Option<std::ffi::OsString>);

    impl HomeFor {
        fn set(home: &Path) -> Self {
            let previous = std::env::var_os("HOME");
            // SAFETY: nextest runs each test in a process of its own, and the
            // test starts no thread of its own, so none reads the environment
            // meanwhile.
            unsafe { std::env::set_var("HOME", home) };
            Self(previous)
        }
    }

    impl Drop for HomeFor {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            unsafe {
                match self.0.take() {
                    Some(home) => std::env::set_var("HOME", home),
                    None => std::env::remove_var("HOME"),
                }
            }
        }
    }

    /// A launch from a subfolder of its own copy, given the repository root
    /// that the launcher grants for it, is accepted; without the root named,
    /// that grant is refused.
    #[test]
    fn the_repository_root_the_launcher_grants_for_a_subfolder_is_an_own_place() {
        let f = fixture();
        let root = f.own.join("ws");
        let sub = root.join("crates/sub");
        std::fs::create_dir_all(&sub).expect("subfolder");
        planned_with_root(&f, &sub, &[&sub, &root], &root)
            .expect("the root granted for a subfolder, named, is accepted");
        let error = planned(&f, &sub, &[&sub, &root], &[])
            .expect_err("control: the same grant without the root named");
        assert!(
            error.contains("the folder of the copies of workspaces"),
            "{error}"
        );
        // A root that does not hold the working directory is no root of it.
        let beside = f.own.join("beside");
        std::fs::create_dir_all(&beside).expect("folder");
        let error = planned_with_root(&f, &sub, &[&sub, &beside], &beside)
            .expect_err("a root that does not hold the working directory");
        assert!(
            error.contains("it does not hold the working directory"),
            "{error}"
        );
    }

    /// A home that is itself a repository is no own root: copied as the
    /// whole copy, it is told by its credential folders; copied below the
    /// copy's top, by its name.
    #[test]
    fn a_home_that_is_a_repository_is_refused_as_the_root() {
        let f = fixture();
        let home_name = f._user.home().file_name().expect("a named home").to_owned();
        // The copy of the home itself, with its .ssh.
        std::fs::create_dir_all(f.other.join(".ssh")).expect("the copy's .ssh");
        let sub = f.other.join("ws");
        let error = planned_with_root(&f, &sub, &[&sub, &f.other], &f.other)
            .expect_err("the copy of a home with its .ssh as the root");
        assert!(error.contains("a copy of a credential folder"), "{error}");
        // The copy of a dataset holding the home, which holds no credential
        // folder: its name tells it.
        let home_copy = f.own.join("data").join(&home_name);
        let sub = home_copy.join("project");
        std::fs::create_dir_all(&sub).expect("subfolder");
        let error = planned_with_root(&f, &sub, &[&sub, &home_copy], &home_copy)
            .expect_err("the copy of the home as the root");
        assert!(error.contains("a copy of the home"), "{error}");
        // A root that only lies in the home's copy holds no copy of the home.
        planned_with_root(&f, &sub, &[&sub], &sub)
            .expect("control: a repository root inside the home's copy");
        // A file named like the home leads nowhere.
        let beside = f.own.join("tools");
        std::fs::create_dir_all(&beside).expect("folder");
        std::fs::write(beside.join(&home_name), b"").expect("a file named like the home");
        planned_with_root(&f, &beside, &[&beside], &beside)
            .expect("control: a file named like the home is no copy of it");
    }

    /// A root reached through a link is refused, even when it leads into the
    /// own copy.
    #[test]
    fn a_root_reached_through_a_link_is_refused() {
        let f = fixture();
        let root = f.own.join("ws");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).expect("subfolder");
        planned_with_root(&f, &sub, &[&sub, &root], &root).expect("control: the root as written");
        let link = f.base.join("root-link");
        std::os::unix::fs::symlink(&root, &link).expect("link to the root");
        let error = planned_with_root(&f, &sub, &[&sub, &link], &link)
            .expect_err("the root through a link");
        assert!(error.contains("it is reached through a link"), "{error}");
    }

    #[test]
    fn a_link_into_another_copy_is_refused() {
        let f = fixture();
        let own_ws = f.own.join("ws");
        let link = f.base.join("link");
        std::os::unix::fs::symlink(f.other.join("ws"), &link).expect("link");
        let error = planned(&f, &own_ws, &[&own_ws, &link], &[])
            .expect_err("a link that leads into another copy must be refused");
        assert!(
            error.contains(&text(&link)),
            "the refusal must name the grant: {error}"
        );
    }

    /// A folder of copies that does not exist when the launch is planned is
    /// still planned by its name: a copy mounted there before the sandbox
    /// starts is covered. Planning creates nothing.
    #[test]
    fn a_missing_folder_of_copies_is_planned_by_its_name_and_not_created() {
        let f = fixture();
        std::fs::remove_dir_all(&f.copies).expect("remove the folder");
        let work = f.base.join("work");
        std::fs::create_dir_all(&work).expect("work");
        let places = planned(&f, &work, &[&work], &[]).expect("accepted");
        assert!(
            places.contains(&f.copies),
            "the folder must be planned by its name: {places:?}"
        );
        assert!(!f.copies.exists(), "planning must create nothing");
    }

    /// Inside a branch view that keeps its copy visible at the provider's
    /// path, the working directory is the source path and the copy is
    /// granted at its own path. The copy the launcher names is the session's
    /// own: the grant is accepted, a grant beside it in the same copy is
    /// not. Control: without the name the grant is refused.
    #[test]
    fn a_copy_the_launcher_names_is_the_own_one_and_only_as_far_as_it_reaches() {
        let f = fixture();
        let work = f.base.join("work");
        std::fs::create_dir_all(&work).expect("work");
        let own_ws = f.own.join("ws");
        let beside = f.own.join("beside");
        std::fs::create_dir_all(&beside).expect("beside");

        let error = planned(&f, &work, &[&work, &own_ws], &[])
            .expect_err("control: a grant in a copy no one names must be refused");
        assert!(
            error.contains("the folder of the copies of workspaces"),
            "{error}"
        );

        manager(&f, &work, &[&work, &own_ws], &[], Some(&own_ws))
            .plan_copy_root_covers()
            .expect("the named own copy must be accepted");
        let error = manager(&f, &work, &[&work, &own_ws, &beside], &[], Some(&own_ws))
            .plan_copy_root_covers()
            .expect_err("a grant beside the named copy, in the same copy root, must be refused");
        assert!(error.to_string().contains(&text(&beside)), "{error}");
        let error = manager(&f, &work, &[&work, &f.other.join("ws")], &[], Some(&own_ws))
            .plan_copy_root_covers()
            .expect_err("another copy stays refused");
        assert!(
            error.to_string().contains("the folder of the copies of workspaces"),
            "{error}"
        );
        let error = manager(&f, &work, &[&work, &f.copies], &[], Some(&f.copies))
            .plan_copy_root_covers()
            .expect_err("the folder of copies itself is never the own copy");
        assert!(
            error.to_string().contains("the folder of the copies of workspaces"),
            "{error}"
        );
    }

    /// An overlay bound over a wider target (a whole dataset) shows its copy
    /// there. Its branch view, the copy's root, is no place of the launch at
    /// its own path: it is not carried across the cover, so the copy is not
    /// shown whole at its own path. An overlay bound over the working
    /// directory keeps its branch view.
    #[test]
    fn an_overlay_bound_over_a_wider_target_is_not_carried_at_its_own_path() {
        let f = fixture();
        let dataset = f.base.join("dataset");
        let work = dataset.join("ws");
        std::fs::create_dir_all(&work).expect("work");
        let with_overlay = |bind_target: Option<&Path>| {
            let mut manager = manager(&f, &work, &[&work], &[], None);
            manager.config.agentharborfs_overlay = Some(super::super::AgentHarborFsOverlayConfig {
                fuse_mount_path: text(&f.own),
                branch_view_path: text(&f.own),
                branch_id: None,
                bind_target: bind_target.map(text),
                carried_host_paths: Vec::new(),
            });
            manager.own_copy_places()
        };
        let places = with_overlay(Some(&dataset));
        assert!(
            !places.iter().any(|place| place.starts_with(&f.own)),
            "a copy bound over the dataset must not be carried at its own path: {places:?}"
        );
        let places = with_overlay(None);
        assert!(
            places.contains(&f.own),
            "a branch view bound over the working directory stays a place: {places:?}"
        );
    }
}
