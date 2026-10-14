// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolve the filesystem boundary of a repository, independently of its cwd.
//! Git's private directory, common directory and object stores are part of the
//! working repository even when `.git` is a gitfile or a symlink outside it.

use anyhow::{Context, Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug)]
struct Repository {
    worktree: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    objects: PathBuf,
}

/// One snapshot/bind boundary, plus the launch directory inside that boundary.
/// Keep these separate: broadening the snapshot must never change the process cwd.
#[derive(Debug)]
pub struct RepositoryIsolation {
    /// The source directory a snapshot provider must capture. It is never
    /// bound as a whole; see [`Self::git_binds`].
    pub root: PathBuf,
    /// The canonical launch directory, independent of the snapshot boundary.
    pub cwd: PathBuf,
    repository: Option<Repository>,
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .output()
        .context("run Git repository discovery")?;
    if !output.status.success() {
        bail!(
            "not a usable git repository at {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim_end_matches(['\r', '\n']).to_owned())
}

fn git_path(cwd: &Path, args: &[&str]) -> Result<PathBuf> {
    let value = git(cwd, args)?;
    let path = PathBuf::from(value);
    let path = if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    };
    fs::canonicalize(&path).with_context(|| format!("resolve Git metadata {}", path.display()))
}

/// The worktree of the repository Git uses for the canonical directory `cwd`,
/// or `None` when no `.git` marker is above it. Refuses a `.git` marker Git
/// cannot open, or one Git resolves past to some enclosing repository (a
/// dangling `x/.git -> ../.repo/projects/x.git` inside another checkout), and a
/// directory inside a Git directory: in each case `git rev-parse` alone would
/// silently answer with the wrong repository, or none.
pub fn usable_worktree(cwd: &Path) -> Result<Option<PathBuf>> {
    if let Some(git_dir) = cwd.ancestors().find(|dir| dir.file_name() == Some(".git".as_ref())) {
        bail!(
            "not a usable git repository at {}: it is inside the Git directory {}",
            cwd.display(),
            git_dir.display()
        );
    }
    let marker = cwd.ancestors().find(|dir| fs::symlink_metadata(dir.join(".git")).is_ok());
    let Some(marker) = marker else {
        return Ok(None);
    };
    let worktree = git_path(cwd, &["rev-parse", "--show-toplevel"])?;
    if worktree != marker {
        bail!(
            "not a usable git repository at {}: Git discovered {} instead",
            marker.display(),
            worktree.display()
        );
    }
    Ok(Some(worktree))
}

impl RepositoryIsolation {
    /// The smallest directory holding the launch directory, its repository's
    /// worktree and every Git metadata directory — what Git needs, and nothing
    /// beside it: not the detected workspace root, which can sweep in unrelated
    /// repositories (`~/m` above `~/m/dev`). Refuse an unusable `.git` marker
    /// (or a launch inside a Git directory) instead of silently discovering an
    /// enclosing, unrelated repository. No marker is fine for non-Git projects.
    pub fn discover(cwd: &Path) -> Result<Self> {
        let cwd = fs::canonicalize(cwd).context("resolve launch directory")?;
        let repository = if let Some(worktree) = usable_worktree(&cwd)? {
            let git_dir = git_path(&cwd, &["rev-parse", "--absolute-git-dir"])?;
            let common_dir = git_path(
                &cwd,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            let objects = git_path(
                &cwd,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ],
            )?;
            Some(Repository {
                worktree,
                git_dir,
                common_dir,
                objects,
            })
        } else {
            None
        };
        let mut root =
            repository.as_ref().map_or_else(|| cwd.clone(), |repo| repo.worktree.clone());
        if let Some(repo) = &repository {
            for path in [&repo.git_dir, &repo.common_dir, &repo.objects] {
                while !path.starts_with(&root) {
                    root = root
                        .parent()
                        .context("Git metadata has no common snapshot root")?
                        .to_path_buf();
                }
            }
        }
        if root.parent().is_none() {
            bail!(
                "Git metadata requires snapshotting the filesystem root; move the repository and its Git directories into one workspace"
            );
        }
        Ok(Self {
            root,
            cwd,
            repository,
        })
    }

    /// Verify that a native snapshot can capture worktree and metadata together.
    pub fn check_same_filesystem(&self) -> Result<()> {
        // A native snapshot does not capture a child filesystem's live mounts.
        // Refuse that topology rather than letting Git mutate live metadata.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let device = fs::metadata(&self.root)?.dev();
            if let Some(repo) = &self.repository {
                for path in [
                    &self.cwd,
                    &repo.worktree,
                    &repo.git_dir,
                    &repo.common_dir,
                    &repo.objects,
                ] {
                    if fs::metadata(path)?.dev() != device {
                        bail!(
                            "Git metadata/worktree {} is on a different filesystem from snapshot root {}; cannot isolate them in one snapshot",
                            path.display(),
                            self.root.display()
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// The directories Git writes for a process in the launch directory,
    /// besides the launch directory itself, each to be bound on its own: the
    /// worktree when the launch is below it, and the Git directory, common
    /// directory and object store that lie outside it. `root`, their common
    /// ancestor, is only ever a snapshot's extent. Bound, it would make
    /// writable whatever lies between them: `$HOME` for a linked worktree of a
    /// repository elsewhere, every member of a repo-tool workspace.
    pub fn git_binds(&self) -> Vec<PathBuf> {
        let Some(repo) = &self.repository else {
            return Vec::new();
        };
        let mut binds: Vec<PathBuf> = Vec::new();
        for path in [
            &repo.worktree,
            &repo.git_dir,
            &repo.common_dir,
            &repo.objects,
        ] {
            if path.starts_with(&self.cwd) || binds.iter().any(|bind| path.starts_with(bind)) {
                continue;
            }
            binds.retain(|bind| !bind.starts_with(path));
            binds.push(path.clone());
        }
        binds
    }

    /// [`Self::git_binds`] for a sandbox without a snapshot, where each one is
    /// a live host directory the launch directory's own `.git` names — which an
    /// earlier agent in that directory could have rewritten. Refuses a bind
    /// at or above `home` (or `/`), a `.git` directory that belongs to another
    /// checkout, and a linked worktree's Git directory that is not one of its
    /// common directory's `worktrees/*` naming this worktree back (Git writes
    /// that back pointer when it adds the worktree).
    pub fn live_git_binds(&self, home: Option<&Path>) -> Result<Vec<PathBuf>> {
        let Some(repo) = &self.repository else {
            return Ok(Vec::new());
        };
        let binds = self.git_binds();
        let home = home.map(|home| fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf()));
        for bind in &binds {
            if bind.parent().is_none() || home.as_ref().is_some_and(|home| home.starts_with(bind)) {
                bail!(
                    "Git metadata {} of {} is at or above the home directory; refusing to bind it writable",
                    bind.display(),
                    self.cwd.display()
                );
            }
        }
        if repo.git_dir.file_name() == Some(".git".as_ref())
            && repo.git_dir.parent() != Some(repo.worktree.as_path())
        {
            bail!(
                "Git directory {} of {} belongs to the checkout {}; refusing to bind it writable",
                repo.git_dir.display(),
                repo.worktree.display(),
                repo.git_dir.parent().unwrap_or(&repo.git_dir).display()
            );
        }
        if repo.git_dir != repo.common_dir
            && (repo.git_dir.parent() != Some(repo.common_dir.join("worktrees").as_path())
                || !pointer_resolves_to(
                    &repo.git_dir.join("gitdir"),
                    None,
                    &repo.worktree.join(".git"),
                ))
        {
            bail!(
                "linked worktree {} has a Git directory {} its common directory {} does not record for it; refusing to bind them writable",
                repo.worktree.display(),
                repo.git_dir.display(),
                repo.common_dir.display()
            );
        }
        Ok(binds)
    }

    /// The launch cwd in a materialized snapshot of `root`.
    pub fn cwd_in(&self, snapshot_root: &Path) -> Result<PathBuf> {
        Ok(snapshot_root.join(self.cwd.strip_prefix(&self.root)?))
    }

    /// Make every Git link in a materialized snapshot of `root` resolve to
    /// metadata captured in that same snapshot. A link that already does (the
    /// relative `.git -> ../.repo/projects/x.git` of a repo-tool workspace) is
    /// left alone; one that would reach the live source (an absolute gitfile, a
    /// linked worktree's absolute `gitdir`) is rewritten relative, so it also
    /// survives the view being bound back at the original path. This runs
    /// before any branch/ref/index mutation, and it never writes the source.
    pub fn relocate(&self, snapshot_root: &Path) -> Result<()> {
        let Some(repo) = &self.repository else {
            return Ok(());
        };
        let snapshot_root = fs::canonicalize(snapshot_root)?;
        if snapshot_root == self.root {
            bail!("refusing to relocate Git metadata in the live workspace");
        }
        let mapped = |source: &Path| -> Result<PathBuf> {
            let candidate = snapshot_root.join(source.strip_prefix(&self.root)?);
            let resolved = fs::canonicalize(&candidate).with_context(|| {
                format!(
                    "Git metadata missing from snapshot: {}",
                    candidate.display()
                )
            })?;
            if !resolved.starts_with(&snapshot_root) {
                bail!(
                    "Git metadata {} escapes snapshot {}",
                    candidate.display(),
                    snapshot_root.display()
                );
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if fs::metadata(&resolved)?.dev() != fs::metadata(&snapshot_root)?.dev() {
                    bail!(
                        "Git metadata {} is not on the snapshot filesystem",
                        resolved.display()
                    );
                }
            }
            Ok(resolved)
        };
        let worktree = mapped(&repo.worktree)?;
        let git_dir = mapped(&repo.git_dir)?;
        let common_dir = mapped(&repo.common_dir)?;
        let objects = mapped(&repo.objects)?;
        // Never turn a cloned metadata symlink into a write to its live target.
        for file in [
            git_dir.join("commondir"),
            git_dir.join("gitdir"),
            common_dir.join("config"),
            git_dir.join("config.worktree"),
        ] {
            if let Ok(metadata) = fs::symlink_metadata(&file) {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    bail!(
                        "cannot safely relocate Git metadata file {}",
                        file.display()
                    );
                }
            }
        }
        let entry = worktree.join(".git");
        let metadata = fs::symlink_metadata(&entry)?;
        let entry_ok = if metadata.file_type().is_symlink() {
            resolves_to(&entry, &git_dir)
        } else if metadata.is_file() {
            pointer_resolves_to(&entry, Some("gitdir: "), &git_dir)
        } else {
            true // an embedded .git directory moved with the worktree
        };
        if !entry_ok {
            fs::remove_file(&entry)?;
            fs::write(
                &entry,
                format!("gitdir: {}\n", relative(&worktree, &git_dir)?.display()),
            )?;
        }
        let commondir = git_dir.join("commondir");
        if commondir.exists() && !pointer_resolves_to(&commondir, None, &common_dir) {
            fs::write(
                &commondir,
                format!("{}\n", relative(&git_dir, &common_dir)?.display()),
            )?;
        }
        let back_pointer = git_dir.join("gitdir");
        if back_pointer.exists() && !pointer_resolves_to(&back_pointer, None, &entry) {
            fs::write(
                &back_pointer,
                format!("{}\n", relative(&git_dir, &entry)?.display()),
            )?;
        }
        let objects_entry = common_dir.join("objects");
        if fs::symlink_metadata(&objects_entry)?.file_type().is_symlink()
            && !resolves_to(&objects_entry, &objects)
        {
            #[cfg(unix)]
            {
                fs::remove_file(&objects_entry)?;
                std::os::unix::fs::symlink(relative(&common_dir, &objects)?, &objects_entry)?;
            }
        }
        // Relative core.worktree coordinates already survive relocation. Only
        // absolute values need rebasing, relative to the config's Git directory
        // (the common repo may describe a different, main worktree).
        for (directory, name) in [(&common_dir, "config"), (&git_dir, "config.worktree")] {
            let config = directory.join(name);
            if !config.exists() {
                continue;
            }
            let output = Command::new("git")
                .arg("config")
                .arg("--file")
                .arg(&config)
                .arg("--get")
                .arg("core.worktree")
                .output()?;
            if output.status.success() {
                let value = String::from_utf8(output.stdout)?;
                let target = PathBuf::from(value.trim_end_matches(['\r', '\n']));
                if target.is_absolute() {
                    let target = mapped(&target)?;
                    let status = Command::new("git")
                        .arg("config")
                        .arg("--file")
                        .arg(&config)
                        .arg("core.worktree")
                        .arg(relative(directory, &target)?)
                        .status()?;
                    if !status.success() {
                        bail!("cannot relocate snapshot core.worktree");
                    }
                }
            }
        }
        // Alternate object stores (`objects/info/alternates`) are deliberately
        // left in place: Git only ever reads an alternate, never writes it, so
        // the view's refs, index and new objects stay in the snapshot. Copying
        // them in would cost a full repack of the repository on every launch.
        // Any other symlink in the metadata (`refs`, `packed-refs`, `logs`,
        // `hooks`, `worktrees`, ...) that leaves the snapshot would send Git's
        // writes to the live tree, whatever path the view is presented at.
        let mut visited = Vec::new();
        for dir in [&git_dir, &common_dir, &objects] {
            refuse_escaping_links(dir, &snapshot_root, &mut visited)?;
        }
        let found = git_path(&worktree, &["rev-parse", "--absolute-git-dir"])?;
        let common = git_path(
            &worktree,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if found != git_dir || common != common_dir {
            bail!("prepared repository does not use the snapshot's Git metadata");
        }
        Ok(())
    }
}

fn resolves_to(link: &Path, target: &Path) -> bool {
    fs::canonicalize(link).is_ok_and(|resolved| resolved == target)
}

/// A gitfile/commondir/gitdir names a path, relative to its own directory or
/// absolute; read it the way Git does.
fn pointer_resolves_to(file: &Path, strip: Option<&str>, target: &Path) -> bool {
    fs::read_to_string(file).is_ok_and(|text| {
        let text = text.trim_end_matches(['\r', '\n']);
        let Some(value) = strip.map_or(Some(text), |prefix| text.strip_prefix(prefix)) else {
            return false;
        };
        resolves_to(&file.parent().unwrap_or(file).join(value), target)
    })
}

/// Refuse a symlink below `dir` whose target lies outside `snapshot_root`.
/// Directories a link leads to inside the snapshot are checked too.
fn refuse_escaping_links(
    dir: &Path,
    snapshot_root: &Path,
    visited: &mut Vec<PathBuf>,
) -> Result<()> {
    if visited.iter().any(|seen| dir.starts_with(seen)) {
        return Ok(());
    }
    visited.push(dir.to_path_buf());
    for entry in
        fs::read_dir(dir).with_context(|| format!("read Git metadata {}", dir.display()))?
    {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            // A dangling link is judged by where it points.
            let target = fs::canonicalize(&path).unwrap_or_else(|_| {
                lexically_normal(
                    &path.parent().unwrap_or(dir).join(fs::read_link(&path).unwrap_or_default()),
                )
            });
            if !target.starts_with(snapshot_root) {
                bail!(
                    "Git metadata link {} leads outside the snapshot to {}; cannot isolate it",
                    path.display(),
                    target.display()
                );
            }
            if target.is_dir() {
                refuse_escaping_links(&target, snapshot_root, visited)?;
            }
        } else if metadata.is_dir() {
            refuse_escaping_links(&path, snapshot_root, visited)?;
        }
    }
    Ok(())
}

fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                normal.pop();
            }
            std::path::Component::CurDir => {}
            other => normal.push(other),
        }
    }
    normal
}

fn relative(from: &Path, to: &Path) -> Result<PathBuf> {
    let ancestor = from
        .ancestors()
        .find(|parent| to.starts_with(parent))
        .context("paths have no common ancestor")?;
    let mut result = PathBuf::new();
    for _ in from.strip_prefix(ancestor)?.components() {
        result.push("..");
    }
    result.push(to.strip_prefix(ancestor)?);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_relocated_absolute_gitfile_names_the_clones_git_dir_and_only_reads_alternates() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let repo = source.join("x");
        let git_dir = source.join(".repo/x.git");
        let cache = fixture.path().join("cache");
        let clone = fixture.path().join("clone");
        let (mut log, log_path) = tempfile::Builder::new()
            .prefix("repository-isolation-")
            .suffix(".log")
            .tempfile()
            .unwrap()
            .keep()
            .unwrap();
        let mut command = |cwd: &Path, args: &[&str]| {
            let result = git(cwd, args);
            writeln!(log, "git -C {} {args:?}: {result:?}", cwd.display()).unwrap();
            result.unwrap_or_else(|error| panic!("{error:#}; log: {}", log_path.display()))
        };
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        fs::create_dir(&cache).unwrap();
        fs::write(source.join(".ah-workspace"), "").unwrap();
        command(&repo, &["init", "-q"]);
        command(&repo, &["config", "user.name", "Isolation test"]);
        command(
            &repo,
            &["config", "user.email", "isolation@example.invalid"],
        );
        command(&repo, &["config", "commit.gpgsign", "false"]);
        command(&repo, &["config", "core.hooksPath", "/dev/null"]);
        command(&repo, &["config", "core.worktree", repo.to_str().unwrap()]);
        command(&repo, &["commit", "--allow-empty", "-qm", "host"]);
        let host_head = command(&repo, &["rev-parse", "HEAD"]);
        fs::rename(repo.join(".git"), &git_dir).unwrap();
        fs::write(
            repo.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        fs::rename(git_dir.join("objects"), cache.join("objects")).unwrap();
        let objects = source.join(".repo/object-store");
        fs::create_dir_all(objects.join("info")).unwrap();
        std::os::unix::fs::symlink("../object-store", git_dir.join("objects")).unwrap();
        fs::write(
            objects.join("info/alternates"),
            format!("{}\n", cache.join("objects").display()),
        )
        .unwrap();
        let isolation = RepositoryIsolation::discover(&repo).unwrap();
        assert_eq!(isolation.root, source);
        isolation.check_same_filesystem().unwrap();
        let copied = Command::new("cp")
            .args(["-a", "--reflink=auto"])
            .arg(source.join("."))
            .arg(&clone)
            .output()
            .unwrap();
        assert!(
            copied.status.success(),
            "copy failed: {copied:?}; log: {}",
            log_path.display()
        );
        let cache_before = count_files(&cache);
        isolation.relocate(&clone).unwrap();
        let cloned_repo = clone.join("x");
        // The source's gitfile is absolute and names the live git dir; the
        // clone's must name the clone's own copy, whatever path it is read at.
        assert_eq!(
            fs::read_to_string(cloned_repo.join(".git")).unwrap(),
            "gitdir: ../.repo/x.git\n",
            "log: {}",
            log_path.display()
        );
        command(
            &cloned_repo,
            &["commit", "--allow-empty", "-qm", "isolated"],
        );
        assert_eq!(
            command(&cloned_repo, &["log", "--format=%s"]),
            "isolated\nhost",
            "log: {}",
            log_path.display()
        );
        assert_eq!(
            command(&repo, &["rev-parse", "HEAD"]),
            host_head,
            "host ref changed; log: {}",
            log_path.display()
        );
        // The alternate is read, never written: the clone's new objects land
        // in its own object store.
        assert_eq!(
            count_files(&cache),
            cache_before,
            "log: {}",
            log_path.display()
        );
        assert!(clone.join(".repo/object-store/info/alternates").exists());
    }

    fn count_files(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    count_files(&entry.path())
                } else {
                    1
                }
            })
            .sum()
    }

    /// The workspace detection alone would stop at the member repository;
    /// its git directory through a relative `.git` symlink widens the boundary,
    /// and a materialized copy keeps that relative link untouched.
    #[test]
    fn a_git_dir_outside_the_detected_workspace_widens_the_boundary() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let repo = source.join("x");
        fs::create_dir_all(&repo).unwrap();
        // The marker makes `x` itself the detected workspace root.
        fs::write(repo.join(".ah-workspace"), "").unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        fs::create_dir_all(source.join(".repo/projects")).unwrap();
        fs::rename(repo.join(".git"), source.join(".repo/projects/x.git")).unwrap();
        std::os::unix::fs::symlink("../.repo/projects/x.git", repo.join(".git")).unwrap();
        let isolation = RepositoryIsolation::discover(&repo).unwrap();
        assert_eq!(isolation.root, fs::canonicalize(&source).unwrap());
        assert_eq!(isolation.cwd, fs::canonicalize(&repo).unwrap());

        let clone = fixture.path().join("clone");
        let copied = Command::new("cp").arg("-a").arg(&source).arg(&clone).status().unwrap();
        assert!(copied.success());
        isolation.relocate(&clone).unwrap();
        assert_eq!(
            fs::read_link(clone.join("x/.git")).unwrap(),
            Path::new("../.repo/projects/x.git")
        );
    }

    /// A `.git` marker git cannot open must not fall through to an enclosing
    /// repository: that is the dangling-symlink review workspace.
    #[test]
    fn a_dangling_git_link_is_refused_not_resolved_to_an_enclosing_repository() {
        let fixture = tempfile::tempdir().unwrap();
        let outer = fixture.path().join("outer");
        fs::create_dir_all(outer.join("x")).unwrap();
        fs::write(outer.join(".ah-workspace"), "").unwrap();
        git(&outer, &["init", "-q"]).unwrap();
        std::os::unix::fs::symlink("../.repo/projects/x.git", outer.join("x/.git")).unwrap();
        let error = RepositoryIsolation::discover(&outer.join("x")).unwrap_err();
        assert!(
            format!("{error:#}").contains("not a usable git repository"),
            "{error:#}"
        );
    }

    /// Only what Git needs is bound: a workspace marker above the repository
    /// (the `TopMostVcsParent` of `~/m/dev/codetracer` was `~/m`, sweeping in
    /// the unrelated `~/m/godot-demo-hcr`) does not widen the boundary.
    #[test]
    fn the_boundary_stops_at_the_repository_and_its_git_directories() {
        let fixture = tempfile::tempdir().unwrap();
        let m = fixture.path().join("m");
        let dev = m.join("dev");
        let repo = dev.join("codetracer");
        fs::create_dir_all(m.join("godot-demo-hcr")).unwrap();
        git(&m.join("godot-demo-hcr"), &["init", "-q"]).unwrap();
        fs::write(m.join(".ah-workspace"), "").unwrap();
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        fs::create_dir_all(dev.join(".repo/projects")).unwrap();
        fs::rename(repo.join(".git"), dev.join(".repo/projects/codetracer.git")).unwrap();
        std::os::unix::fs::symlink("../.repo/projects/codetracer.git", repo.join(".git")).unwrap();
        fs::create_dir(repo.join("src")).unwrap();
        let isolation = RepositoryIsolation::discover(&repo.join("src")).unwrap();
        assert_eq!(isolation.root, fs::canonicalize(&dev).unwrap());
        assert_eq!(isolation.cwd, fs::canonicalize(repo.join("src")).unwrap());

        // A plain repository is its own boundary.
        let plain = m.join("godot-demo-hcr");
        assert_eq!(
            RepositoryIsolation::discover(&plain).unwrap().root,
            fs::canonicalize(&plain).unwrap()
        );
    }

    /// A metadata symlink other than the ones `relocate` rewrites (`.git`,
    /// `commondir`, `gitdir`, `objects`) that reaches the live tree is refused.
    #[test]
    fn a_metadata_link_that_leaves_the_snapshot_is_refused() {
        let fixture = tempfile::tempdir().unwrap();
        let repo = fixture.path().join("x");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        let shared_logs = fixture.path().join("shared-logs");
        fs::create_dir(&shared_logs).unwrap();
        std::os::unix::fs::symlink(&shared_logs, repo.join(".git/logs")).unwrap();
        let isolation = RepositoryIsolation::discover(&repo).unwrap();
        let clone = fixture.path().join("clone");
        assert_eq!(isolation.root, fs::canonicalize(&repo).unwrap());
        let copied = Command::new("cp").arg("-a").arg(&repo).arg(&clone).status().unwrap();
        assert!(copied.success());
        let error = isolation.relocate(&clone).unwrap_err();
        assert!(
            format!("{error:#}").contains("logs leads outside the snapshot"),
            "{error:#}"
        );

        // The same link, relative and inside the snapshot, is accepted.
        fs::remove_file(clone.join(".git/logs")).unwrap();
        fs::create_dir(clone.join("shared-logs")).unwrap();
        std::os::unix::fs::symlink("../shared-logs", clone.join(".git/logs")).unwrap();
        isolation.relocate(&clone).unwrap();
    }

    /// Each Git metadata directory outside the launch directory is its own
    /// bind; their common ancestor (`root`) is not. For a linked worktree of a
    /// repository elsewhere that ancestor is the home directory; for a
    /// repo-tool member it is the workspace with every other member.
    #[test]
    fn the_git_binds_are_the_metadata_directories_not_their_common_ancestor() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(fixture.path()).unwrap().join("home");
        let repo = home.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "--allow-empty",
                "-qm",
                "t",
            ],
        )
        .unwrap();
        let worktree = home.join(".cache/ah/git-worktrees/x");
        git(
            &repo,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        )
        .unwrap();
        let linked = RepositoryIsolation::discover(&worktree).unwrap();
        assert_eq!(linked.root, home);
        assert_eq!(linked.git_binds(), vec![repo.join(".git")]);
        assert_eq!(
            linked.live_git_binds(Some(&home)).unwrap(),
            vec![repo.join(".git")]
        );

        let dev = home.join("dev");
        let member = dev.join("x");
        fs::create_dir_all(&member).unwrap();
        fs::create_dir_all(dev.join("y")).unwrap();
        git(&member, &["init", "-q"]).unwrap();
        fs::create_dir_all(dev.join(".repo/projects")).unwrap();
        fs::create_dir_all(dev.join(".repo/project-objects/x.git")).unwrap();
        fs::rename(member.join(".git"), dev.join(".repo/projects/x.git")).unwrap();
        fs::rename(
            dev.join(".repo/projects/x.git/objects"),
            dev.join(".repo/project-objects/x.git/objects"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "../../project-objects/x.git/objects",
            dev.join(".repo/projects/x.git/objects"),
        )
        .unwrap();
        std::os::unix::fs::symlink("../.repo/projects/x.git", member.join(".git")).unwrap();
        fs::create_dir(member.join("src")).unwrap();
        let isolation = RepositoryIsolation::discover(&member.join("src")).unwrap();
        assert_eq!(isolation.root, dev);
        assert_eq!(
            isolation.git_binds(),
            vec![
                member.clone(),
                dev.join(".repo/projects/x.git"),
                dev.join(".repo/project-objects/x.git/objects"),
            ]
        );
    }

    /// A repository whose worktree is the home directory (a dotfiles
    /// repository) would bind the whole home directory for a launch below it.
    #[test]
    fn a_live_bind_at_or_above_the_home_directory_is_refused() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(fixture.path()).unwrap();
        git(&home, &["init", "-q"]).unwrap();
        fs::create_dir(home.join("notes")).unwrap();
        let isolation = RepositoryIsolation::discover(&home.join("notes")).unwrap();
        assert_eq!(isolation.git_binds(), vec![home.clone()]);
        let error = isolation.live_git_binds(Some(&home)).unwrap_err();
        assert!(
            format!("{error:#}").contains("at or above the home directory"),
            "{error:#}"
        );
    }

    /// An agent with the live worktree can rewrite its `.git`; the next
    /// in-place launch must not bind whatever it names. Another checkout's
    /// `.git`, or a linked worktree's `commondir` pointed at another
    /// repository, is refused.
    #[test]
    fn a_retargeted_git_link_does_not_widen_the_next_live_launch() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(fixture.path()).unwrap().join("home");
        let other = home.join("other");
        fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]).unwrap();
        let x = home.join("x");
        fs::create_dir_all(&x).unwrap();
        git(&x, &["init", "-q"]).unwrap();
        fs::remove_dir_all(x.join(".git")).unwrap();
        fs::write(
            x.join(".git"),
            format!("gitdir: {}\n", other.join(".git").display()),
        )
        .unwrap();
        let error = RepositoryIsolation::discover(&x)
            .unwrap()
            .live_git_binds(Some(&home))
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("belongs to the checkout"),
            "{error:#}"
        );

        let repo = home.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "--allow-empty",
                "-qm",
                "t",
            ],
        )
        .unwrap();
        let worktree = home.join("wt");
        git(
            &repo,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        )
        .unwrap();
        RepositoryIsolation::discover(&worktree)
            .unwrap()
            .live_git_binds(Some(&home))
            .unwrap();
        fs::write(
            repo.join(".git/worktrees/wt/commondir"),
            format!("{}\n", other.join(".git").display()),
        )
        .unwrap();
        let error = RepositoryIsolation::discover(&worktree)
            .unwrap()
            .live_git_binds(Some(&home))
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("does not record for it"),
            "{error:#}"
        );

        // Nor is another linked worktree's Git directory: its back pointer
        // names that worktree.
        fs::write(repo.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
        git(
            &repo,
            &["worktree", "add", "-q", home.join("wt2").to_str().unwrap()],
        )
        .unwrap();
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", repo.join(".git/worktrees/wt2").display()),
        )
        .unwrap();
        let error = RepositoryIsolation::discover(&worktree)
            .unwrap()
            .live_git_binds(Some(&home))
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("does not record for it"),
            "{error:#}"
        );
    }

    /// Inside `.git` Git reports no worktree; that is refused, not widened.
    #[test]
    fn a_launch_inside_a_git_directory_is_refused() {
        let fixture = tempfile::tempdir().unwrap();
        git(fixture.path(), &["init", "-q"]).unwrap();
        let error = RepositoryIsolation::discover(&fixture.path().join(".git/refs")).unwrap_err();
        assert!(
            format!("{error:#}").contains("inside the Git directory"),
            "{error:#}"
        );
    }
}
