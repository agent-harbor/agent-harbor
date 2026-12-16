// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The files a macOS isolated dispatch creates as root, created so that no
//! other local account can redirect them.
//!
//! [`super::macos_isolated`]'s dispatch runs as root and writes a LaunchAgent
//! plist plus the job's stdout/stderr files. It used to put them straight into
//! the shared, world-writable (`1777`) `/var/tmp/agent-harbor/isolated`, create
//! them with `std::fs::write` and then `chown` / `chmod 666` them **by path**.
//! Every one of those calls follows a symlink, so whoever could plant a link at
//! one of those names got root to truncate, `chmod 666` or overwrite any file:
//!
//! * the uuid in the names is visible in the shared directory's listing as soon
//!   as `<label>.out` exists, so any local user could create `<label>.plist` as
//!   a link (or as a file of their own, which `std::fs::write` truncates and
//!   keeps — the plist root then bootstraps is theirs to rewrite);
//! * once `<label>.out` was chowned to the executor account, that account could
//!   replace it with a link before the `chmod 666` that followed.
//!
//! What this module does instead:
//!
//! * the shared directory (it stays `1777`, because `--output` captures land
//!   there and the executor account writes them) is checked before use: every
//!   directory on its real path is owned by root or the caller and is not
//!   writable by anybody else unless sticky, and the directory itself is not a
//!   link. That is what makes the paths below stable after they are checked.
//! * each dispatch gets its **own** directory inside it, created with `mkdir`
//!   (exclusive) and fixed to `0711` on the opened descriptor: root owns it, the
//!   executor account can reach a file in it by name but cannot create, rename
//!   or remove anything there.
//! * every file in it is created `O_CREAT|O_EXCL|O_NOFOLLOW`, and its owner and
//!   mode are set on the opened descriptor, never by path.
//!
//! Not macOS-specific on purpose, so the refusals are exercised on every Unix
//! CI host without root.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Mode of a per-dispatch directory: the owner (root) does everything; everyone
/// else may only traverse it to open a file they already have a name for.
pub const PRIVATE_DIR_MODE: u32 = 0o711;
/// Mode of the job's stdout/stderr files: their owner (the executor account)
/// writes them, root reads them back, nobody else can do either.
pub const JOB_OUTPUT_MODE: u32 = 0o600;
/// Mode of the dispatch plist. Read by `launchctl` as root; the same 0644 the
/// previous `std::fs::write` produced under the usual umask.
pub const PLIST_MODE: u32 = 0o644;
/// Mode of the shared directory captures are written into.
pub const SHARED_DIR_MODE: u32 = 0o1777;

fn refused(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, what)
}

fn euid() -> u32 {
    // SAFETY: geteuid(2) takes no arguments and has no failure mode.
    unsafe { libc::geteuid() }
}

/// Resolve `dir` and check every directory on its real path: owned by root or
/// by `owner`, and not group/world-writable unless the sticky bit is set (a
/// sticky directory lets nobody else rename or remove an entry they do not
/// own). Returns the resolved path, which is what callers must use from then on.
pub fn verify_trusted_ancestry(dir: &Path, owner: u32) -> io::Result<PathBuf> {
    let real = std::fs::canonicalize(dir)?;
    for ancestor in real.ancestors() {
        let meta = std::fs::symlink_metadata(ancestor)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(refused(format!(
                "{} is not a real directory",
                ancestor.display()
            )));
        }
        if meta.uid() != 0 && meta.uid() != owner {
            return Err(refused(format!(
                "{} is not owned by root or uid {owner} (owner {})",
                ancestor.display(),
                meta.uid()
            )));
        }
        let mode = meta.mode();
        if mode & 0o022 != 0 && mode & 0o1000 == 0 {
            return Err(refused(format!(
                "{} is writable by others without the sticky bit (mode {:o})",
                ancestor.display(),
                mode & 0o7777
            )));
        }
    }
    Ok(real)
}

fn open_dir_nofollow(dir: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
}

/// Create (if missing) and check the shared directory, then make it `1777` if
/// the caller owns it. Returns its resolved path.
pub fn prepare_shared_dir(shared: &Path) -> io::Result<PathBuf> {
    std::fs::create_dir_all(shared)?;
    // O_NOFOLLOW: the last component itself must not be a link (an ancestor
    // being one — `/var` on macOS — is resolved and checked below).
    let handle = open_dir_nofollow(shared)?;
    let real = verify_trusted_ancestry(shared, euid())?;
    let meta = handle.metadata()?;
    if meta.uid() == euid() && meta.mode() & 0o7777 != SHARED_DIR_MODE {
        handle.set_permissions(Permissions::from_mode(SHARED_DIR_MODE))?;
    }
    Ok(real)
}

/// Create `parent/name` as a fresh directory owned by the caller with
/// [`PRIVATE_DIR_MODE`]. Refuses if anything already exists at that name or if
/// `parent` fails [`verify_trusted_ancestry`].
pub fn create_private_dir(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let parent = verify_trusted_ancestry(parent, euid())?;
    let dir = parent.join(name);
    // mkdir(2) never follows a link at the final component: EEXIST instead.
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let handle = open_dir_nofollow(&dir)?;
    handle.set_permissions(Permissions::from_mode(PRIVATE_DIR_MODE))?;
    verify_private_dir(&dir)?;
    Ok(dir)
}

/// `dir` is a real directory owned by the caller that nobody else can write.
pub fn verify_private_dir(dir: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(refused(format!(
            "{} is not a real directory",
            dir.display()
        )));
    }
    if meta.uid() != euid() {
        return Err(refused(format!(
            "{} is not owned by the caller (owner {}, caller {})",
            dir.display(),
            meta.uid(),
            euid()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(refused(format!(
            "{} is writable by others (mode {:o})",
            dir.display(),
            meta.mode() & 0o7777
        )));
    }
    Ok(())
}

/// Create `dir/name` exclusively, never through a link, then set `mode` on
/// the opened descriptor.
fn create_new_file(dir: &Path, name: &str, mode: u32) -> io::Result<(PathBuf, File)> {
    verify_private_dir(dir)?;
    let path = dir.join(name);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true) // O_CREAT|O_EXCL: also refuses a dangling link
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&path)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    Ok((path, file))
}

/// Create an empty stdout/stderr file for a job that runs as `uid` — launchd
/// opens `StandardOutPath` as the job's user, so it must be theirs — owned by
/// `uid` (and `gid`, when given) and [`JOB_OUTPUT_MODE`], both set on the fd.
pub fn create_job_output(
    dir: &Path,
    name: &str,
    uid: u32,
    gid: Option<u32>,
) -> io::Result<PathBuf> {
    let (path, file) = create_new_file(dir, name, JOB_OUTPUT_MODE)?;
    std::os::unix::fs::fchown(&file, Some(uid), gid)?;
    Ok(path)
}

/// Write `contents` to a new `dir/name` (exclusive, no-follow) with `mode`.
pub fn write_new_file(dir: &Path, name: &str, contents: &[u8], mode: u32) -> io::Result<PathBuf> {
    let (path, mut file) = create_new_file(dir, name, mode)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn mode_of(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    /// A trusted scratch root plus a private dispatch directory inside it.
    fn private_dir() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let dir = create_private_dir(root.path(), "dispatch").unwrap();
        (root, dir)
    }

    /// A file outside the dispatch directory that a planted link points at.
    fn victim(root: &Path) -> PathBuf {
        let victim = root.join("victim");
        std::fs::write(&victim, b"precious").unwrap();
        std::fs::set_permissions(&victim, Permissions::from_mode(0o600)).unwrap();
        victim
    }

    fn assert_untouched(victim: &Path) {
        assert_eq!(std::fs::read(victim).unwrap(), b"precious");
        assert_eq!(mode_of(victim), 0o600);
    }

    fn me() -> (u32, u32) {
        // SAFETY: getegid(2) takes no arguments and has no failure mode.
        (euid(), unsafe { libc::getegid() })
    }

    /// (a) Mutation that falsifies it: replace `create_new(true)` +
    /// `O_NOFOLLOW` with `create(true).truncate(true)` (what `std::fs::write`
    /// does) — the link is followed, the victim truncated and re-moded to
    /// `JOB_OUTPUT_MODE`, and the dangling link's target created.
    #[test]
    fn a_link_planted_at_an_output_name_is_refused_and_its_target_untouched() {
        let (root, dir) = private_dir();
        let victim = victim(root.path());
        symlink(&victim, dir.join("job.out")).unwrap();
        // A dangling link too: O_CREAT alone would create its target.
        symlink(
            root.path().join("created-through-link"),
            dir.join("job.err"),
        )
        .unwrap();

        let (uid, gid) = me();
        assert!(create_job_output(&dir, "job.out", uid, Some(gid)).is_err());
        assert!(create_job_output(&dir, "job.err", uid, Some(gid)).is_err());
        assert_untouched(&victim);
        assert!(!root.path().join("created-through-link").exists());
    }

    /// (b) Mutation: replace `create_new(true)` with `create(true).truncate(true)`
    /// — a pre-existing file is then reused (truncated, re-moded) instead of
    /// refused.
    #[test]
    fn a_pre_existing_file_at_an_output_name_is_refused() {
        let (_root, dir) = private_dir();
        let existing = dir.join("job.out");
        std::fs::write(&existing, b"someone else's").unwrap();
        std::fs::set_permissions(&existing, Permissions::from_mode(0o640)).unwrap();

        let (uid, gid) = me();
        let err = create_job_output(&dir, "job.out", uid, Some(gid)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&existing).unwrap(), b"someone else's");
        assert_eq!(mode_of(&existing), 0o640);
    }

    /// (c) Mutation: delete the `mode() & 0o022` check in `verify_private_dir`
    /// (or the sticky clause in `verify_trusted_ancestry`) — the shared 1777-
    /// style directory without a sticky bit, and a 0777 dispatch directory, are
    /// then accepted.
    #[test]
    fn a_directory_writable_by_others_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let open = root.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, Permissions::from_mode(0o777)).unwrap();

        let (uid, gid) = me();
        let err = create_job_output(&open, "job.out", uid, Some(gid)).unwrap_err();
        assert!(err.to_string().contains("writable by others"), "{err}");
        assert!(!open.join("job.out").exists());
        // As the parent of a dispatch directory: world-writable without sticky.
        let err = create_private_dir(&open, "dispatch").unwrap_err();
        assert!(err.to_string().contains("without the sticky bit"), "{err}");
        assert!(!open.join("dispatch").exists());
        // The same directory with the sticky bit is an acceptable shared dir.
        std::fs::set_permissions(&open, Permissions::from_mode(0o1777)).unwrap();
        create_private_dir(&open, "dispatch").unwrap();
    }

    /// (c) Mutation: delete the `uid() != euid()` check in `verify_private_dir`
    /// (resp. the owner clause in `verify_trusted_ancestry`).
    #[test]
    fn a_directory_not_owned_by_the_caller_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (uid, gid) = me();
        if euid() == 0 {
            // As root we can make a directory somebody else's.
            let foreign = root.path().join("foreign");
            std::fs::create_dir(&foreign).unwrap();
            std::os::unix::fs::chown(&foreign, Some(1), None).unwrap();
            let err = create_job_output(&foreign, "job.out", uid, Some(gid)).unwrap_err();
            assert!(err.to_string().contains("not owned by the caller"), "{err}");
            let err = create_private_dir(&foreign, "dispatch").unwrap_err();
            assert!(
                err.to_string().contains("not owned by root or uid"),
                "{err}"
            );
            assert!(!foreign.join("job.out").exists());
        } else {
            // Without root, `/` is a real directory owned by somebody else.
            let err = verify_private_dir(Path::new("/")).unwrap_err();
            assert!(err.to_string().contains("not owned by the caller"), "{err}");
            // And our own scratch dir is untrusted for any uid that is not ours.
            let err = verify_trusted_ancestry(root.path(), euid() + 1).unwrap_err();
            assert!(
                err.to_string().contains("not owned by root or uid"),
                "{err}"
            );
        }
    }

    /// The shared directory itself being a link is refused even though its
    /// target would pass every ownership check.
    /// Mutation: drop `O_NOFOLLOW` from `open_dir_nofollow`.
    #[test]
    fn a_shared_directory_that_is_a_link_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, Permissions::from_mode(0o700)).unwrap();
        let link = root.path().join("isolated");
        symlink(&real, &link).unwrap();
        assert!(prepare_shared_dir(&link).is_err());
        assert_eq!(mode_of(&real), 0o700, "not chmod-ed 1777 through the link");
    }

    /// (d) Control. Mutation: change `JOB_OUTPUT_MODE`/`PRIVATE_DIR_MODE`, or
    /// drop the `set_permissions` on the fd (umask would then decide).
    #[test]
    fn the_normal_flow_yields_private_regular_files() {
        let root = tempfile::tempdir().unwrap();
        let shared = prepare_shared_dir(&root.path().join("isolated")).unwrap();
        assert_eq!(mode_of(&shared), SHARED_DIR_MODE);
        let dir = create_private_dir(&shared, "dispatch").unwrap();
        let meta = std::fs::symlink_metadata(&dir).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.mode() & 0o7777, PRIVATE_DIR_MODE);
        assert_eq!(meta.uid(), euid());

        let (uid, gid) = me();
        let out = create_job_output(&dir, "job.out", uid, Some(gid)).unwrap();
        let meta = std::fs::symlink_metadata(&out).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.mode() & 0o7777, JOB_OUTPUT_MODE);
        assert_eq!((meta.uid(), meta.gid()), (uid, gid));
        assert_eq!(meta.len(), 0);

        let plist = write_new_file(&dir, "job.plist", b"<plist/>", PLIST_MODE).unwrap();
        assert_eq!(std::fs::read(&plist).unwrap(), b"<plist/>");
        assert_eq!(mode_of(&plist), PLIST_MODE);

        // A second dispatch directory at the same name is refused, not reused.
        assert_eq!(
            create_private_dir(&shared, "dispatch").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    /// (e) Mutation: implement `write_new_file` as `std::fs::write` (the old
    /// plist writer) — the victim's contents are then replaced by the plist.
    #[test]
    fn the_plist_writer_refuses_a_planted_link() {
        let (root, dir) = private_dir();
        let victim = victim(root.path());
        symlink(&victim, dir.join("job.plist")).unwrap();
        assert!(write_new_file(&dir, "job.plist", b"<plist/>", PLIST_MODE).is_err());
        assert_untouched(&victim);
    }
}
