// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A name the branch took from the lower layer names a new object.
//!
//! The branch can take a name from its lower layer (the host workspace) in
//! three ways: remove the object there (a file, a directory, or a link —
//! `RemoveDirectoryW` and `unlink(2)` remove a link itself), rename it away,
//! or rename another object onto it. What the branch makes at that name
//! afterwards is a new object of the branch, and nothing the lower layer
//! still has at or below the name shows through it — a directory made there
//! is new and empty, as on the host, where the old object is gone. Overlay
//! filesystems call such a directory *opaque*
//! (<https://docs.kernel.org/filesystems/overlayfs.html#whiteouts-and-opaque-directories>;
//! `specs/AgentHarborFS/AgentHarborFS.md` § "Copy-up Triggers & Whiteouts";
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2).
//!
//! A renamed directory takes everything its view held with it — the lower
//! entries too, which are made objects of the branch first — and the old
//! name is gone.
//!
//! Until 2026-10-07 a whiteout hid only the exact name it was recorded for:
//! a directory made where a host junction was removed listed the junction
//! target's entries and could not be removed (`DirectoryNotEmpty`); and a
//! rename recorded no whiteout at all, so a renamed workspace directory or
//! file stayed under its old name while its new name held an empty
//! directory (issue `2026-10-06-a-directory-made-over-a-removed-host-link-lists-the-links-target`, fixed in `4989e26d95`,
//! issue `2026-10-07-renaming-a-workspace-directory-or-file-leaves-it-at-its-old-name`, fixed in `4989e26d95`).

use super::windows_links::Session;
use super::*;
use crate::error::FsResult;
use crate::platform::{O_CREAT, O_DIRECTORY, O_EXCL, O_RDONLY, O_TRUNC, O_WRONLY};
use std::path::{Path, PathBuf};

/// The lower tree every case starts from, under `root`:
///
/// ```text
/// tdir/inner.txt          — a link target
/// old/a.txt old/sub/b.txt — renamed away
/// src/s.txt               — renamed onto `dst`
/// dst/d.txt               — removed first
/// f.txt                   — a file renamed away
/// ```
fn lower_tree(root: &Path) {
    for (file, content) in [
        ("tdir/inner.txt", "INNER"),
        ("old/a.txt", "A"),
        ("old/sub/b.txt", "B"),
        ("src/s.txt", "S"),
        ("dst/d.txt", "D"),
        ("f.txt", "F"),
    ] {
        let file = root.join(file);
        std::fs::create_dir_all(file.parent().expect("a tree file has a parent"))
            .expect("lower directory");
        std::fs::write(file, content).expect("lower file");
    }
}

fn sorted_names(listing: FsResult<Vec<(DirEntry, Attributes)>>, what: &str) -> Vec<String> {
    let mut names: Vec<String> = listing
        .unwrap_or_else(|e| panic!("list {what}: {e:?}"))
        .into_iter()
        .map(|(entry, _)| entry.name)
        .collect();
    names.sort();
    names
}

/// The host keeps everything the branch took.
fn assert_lower_tree_unchanged(root: &Path) {
    for (file, content) in [
        ("tdir/inner.txt", "INNER"),
        ("old/a.txt", "A"),
        ("old/sub/b.txt", "B"),
        ("src/s.txt", "S"),
        ("dst/d.txt", "D"),
        ("f.txt", "F"),
    ] {
        assert_eq!(
            std::fs::read_to_string(root.join(file)).ok().as_deref(),
            Some(content),
            "the host's {file}"
        );
    }
    for made in ["moved", "g.txt", "dst/s.txt"] {
        assert!(!root.join(made).exists(), "{made} reached the host");
    }
}

// ── The interpose session: what the shim's calls reach ──────────────────

fn session() -> Session {
    let s = Session::new();
    lower_tree(s.ws.path());
    s
}

fn list(s: &Session, rel: &str) -> Vec<String> {
    let dir = if rel.is_empty() {
        s.ws.path().to_path_buf()
    } else {
        s.ws(rel)
    };
    sorted_names(s.core.readdir_plus(&s.pid, &dir), rel)
}

/// What an open of `rel` serves: the content of a file, `dir` for a
/// directory, or the error's variant.
fn open_outcome(s: &Session, rel: &str) -> String {
    match s.open(&s.ws(rel), O_RDONLY) {
        Ok(target) if target.path.is_dir() => "dir".to_string(),
        Ok(target) => std::fs::read_to_string(&target.path).unwrap_or_else(|e| format!("{e}")),
        Err(e) => format!("{e:?}"),
    }
}

fn stat_outcome(s: &Session, rel: &str) -> String {
    match s.core.stat(&s.pid, &s.ws(rel)) {
        Ok(_) => "Ok".to_string(),
        Err(e) => format!("{e:?}"),
    }
}

/// The directory `rel` is new and empty, and can be filled, emptied and
/// removed as an empty directory is.
fn assert_new_empty_directory(s: &Session, rel: &str, lower_child: &str) {
    assert!(list(s, rel).is_empty(), "{rel} must be empty");
    let child = format!("{rel}/{lower_child}");
    assert_eq!(stat_outcome(s, &child), "NotFound", "stat {child}");
    assert_eq!(open_outcome(s, &child), "NotFound", "open {child}");
    let new = s.ws(&format!("{rel}/new.txt"));
    let target = s.open(&new, O_WRONLY | O_CREAT | O_TRUNC).expect("create in the new directory");
    std::fs::write(&target.path, "NEW").expect("write");
    assert_eq!(list(s, rel), ["new.txt"]);
    s.core.unlink(&s.pid, &new).expect("unlink");
    assert!(list(s, rel).is_empty(), "{rel} after the unlink");
    s.core.rmdir(&s.pid, &s.ws(rel)).expect("an empty directory is removed");
    assert_eq!(stat_outcome(s, rel), "NotFound", "{rel} after its removal");
}

#[cfg(windows)]
fn host_junction(link: &Path, target: &Path) {
    use ah_process_output::ReliableOutput;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let output = std::process::Command::new(Path::new(&system_root).join(r"System32\cmd.exe"))
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .reliable_output()
        .expect("run mklink");
    assert!(output.status.success(), "mklink /J: {output:?}");
}

#[cfg(windows)]
#[test]
fn a_directory_made_where_a_lower_junction_was_removed_is_new_and_empty() {
    // `mkdir` and an exclusive directory create through the open.
    for by_open in [false, true] {
        let s = session();
        host_junction(&s.ws("lnk"), &s.ws("tdir"));
        s.core.rmdir(&s.pid, &s.ws("lnk")).expect("rmdir removes the link itself");
        if by_open {
            let target = s
                .open(&s.ws("lnk"), O_RDONLY | O_CREAT | O_EXCL | O_DIRECTORY)
                .expect("FILE_CREATE of a directory");
            assert_eq!(target.created, Some(true));
        } else {
            s.core.mkdir(&s.pid, &s.ws("lnk"), 0o755).expect("mkdir");
        }
        assert_new_empty_directory(&s, "lnk", "inner.txt");
        assert!(!list(&s, "").contains(&"lnk".to_string()));
        // The target, and the host's junction, are untouched.
        assert_eq!(list(&s, "tdir"), ["inner.txt"]);
        assert_eq!(open_outcome(&s, "tdir/inner.txt"), "INNER");
        assert_eq!(
            std::fs::read_to_string(s.ws("lnk").join("inner.txt")).ok().as_deref(),
            Some("INNER"),
            "the host keeps its junction"
        );
        assert_lower_tree_unchanged(s.ws.path());
    }
}

#[test]
fn a_renamed_lower_directory_takes_its_entries_and_leaves_its_old_name() {
    let s = session();
    s.core.rename(&s.pid, &s.ws("old"), &s.ws("moved")).expect("rename");

    assert_eq!(stat_outcome(&s, "old"), "NotFound");
    assert_eq!(open_outcome(&s, "old"), "NotFound");
    assert_eq!(stat_outcome(&s, "old/a.txt"), "NotFound");
    assert_eq!(open_outcome(&s, "old/a.txt"), "NotFound");
    let root = list(&s, "");
    assert!(root.contains(&"moved".to_string()) && !root.contains(&"old".to_string()));

    assert_eq!(list(&s, "moved"), ["a.txt", "sub"]);
    assert_eq!(list(&s, "moved/sub"), ["b.txt"]);
    assert_eq!(open_outcome(&s, "moved/a.txt"), "A");
    assert_eq!(open_outcome(&s, "moved/sub/b.txt"), "B");
    // A second rename finds nothing at the old name.
    assert!(matches!(
        s.core.rename(&s.pid, &s.ws("old"), &s.ws("again")),
        Err(FsError::NotFound)
    ));
    assert_lower_tree_unchanged(s.ws.path());
}

#[test]
fn a_directory_made_where_a_lower_directory_was_renamed_away_is_new_and_empty() {
    // `mkdir` and an exclusive directory create through the open.
    for by_open in [false, true] {
        let s = session();
        s.core.rename(&s.pid, &s.ws("old"), &s.ws("moved")).expect("rename");
        if by_open {
            let target = s
                .open(&s.ws("old"), O_RDONLY | O_CREAT | O_EXCL | O_DIRECTORY)
                .expect("FILE_CREATE of a directory");
            assert_eq!(target.created, Some(true));
        } else {
            s.core.mkdir(&s.pid, &s.ws("old"), 0o755).expect("mkdir");
        }
        assert_eq!(stat_outcome(&s, "old/sub/b.txt"), "NotFound");
        assert_eq!(list(&s, "moved"), ["a.txt", "sub"]);
        assert_new_empty_directory(&s, "old", "a.txt");
        assert_lower_tree_unchanged(s.ws.path());
    }
}

#[test]
fn a_lower_directory_renamed_onto_a_removed_one_holds_only_its_own_entries() {
    let s = session();
    s.core.unlink(&s.pid, &s.ws("dst/d.txt")).expect("unlink");
    s.core.rmdir(&s.pid, &s.ws("dst")).expect("rmdir");
    s.core
        .rename(&s.pid, &s.ws("src"), &s.ws("dst"))
        .expect("rename onto the removed name");

    assert_eq!(list(&s, "dst"), ["s.txt"]);
    assert_eq!(open_outcome(&s, "dst/s.txt"), "S");
    assert_eq!(open_outcome(&s, "dst/d.txt"), "NotFound");
    assert_eq!(stat_outcome(&s, "src"), "NotFound");
    assert_lower_tree_unchanged(s.ws.path());
}

#[test]
fn a_renamed_lower_file_leaves_its_old_name() {
    let s = session();
    s.core.rename(&s.pid, &s.ws("f.txt"), &s.ws("g.txt")).expect("rename");

    assert_eq!(stat_outcome(&s, "f.txt"), "NotFound");
    assert_eq!(open_outcome(&s, "f.txt"), "NotFound");
    assert_eq!(open_outcome(&s, "g.txt"), "F");
    let root = list(&s, "");
    assert!(root.contains(&"g.txt".to_string()) && !root.contains(&"f.txt".to_string()));
    // The name is free again: an exclusive create makes a new, empty file.
    let target = s
        .open(&s.ws("f.txt"), O_WRONLY | O_CREAT | O_EXCL)
        .expect("CREATE_NEW of the renamed name");
    assert_eq!(target.created, Some(true));
    assert_eq!(open_outcome(&s, "f.txt"), "");
    assert_lower_tree_unchanged(s.ws.path());
}

#[test]
fn a_directory_made_over_a_taken_name_stays_new_when_renamed() {
    let s = session();
    s.core.rename(&s.pid, &s.ws("old"), &s.ws("moved")).expect("rename");
    s.core.mkdir(&s.pid, &s.ws("old"), 0o755).expect("mkdir");
    let n = s.open(&s.ws("old/n.txt"), O_WRONLY | O_CREAT | O_TRUNC).expect("create");
    std::fs::write(&n.path, "N").expect("write");
    s.core.rename(&s.pid, &s.ws("old"), &s.ws("again")).expect("rename again");

    assert_eq!(list(&s, "again"), ["n.txt"]);
    assert_eq!(open_outcome(&s, "again/n.txt"), "N");
    assert_eq!(stat_outcome(&s, "again/a.txt"), "NotFound");
    assert_eq!(stat_outcome(&s, "old"), "NotFound");
    s.core.mkdir(&s.pid, &s.ws("old"), 0o755).expect("mkdir a third time");
    assert!(list(&s, "old").is_empty());
    assert_eq!(list(&s, "moved"), ["a.txt", "sub"]);
    assert_lower_tree_unchanged(s.ws.path());
}

// ── A plain overlay: the FUSE, FSKit and WinFsp adapters ─────────────────

struct Overlay {
    _temp: tempfile::TempDir,
    lower: PathBuf,
    core: FsCore,
    pid: PID,
}

impl Overlay {
    /// The lower tree, and `lnk`: a junction (Windows) or a symbolic link
    /// (elsewhere) to `tdir`.
    fn new() -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let lower = temp.path().join("lower");
        lower_tree(&lower);
        #[cfg(windows)]
        host_junction(&lower.join("lnk"), &lower.join("tdir"));
        #[cfg(unix)]
        std::os::unix::fs::symlink("tdir", lower.join("lnk")).expect("symlink");
        std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
        let core = test_core_with_overlay(&temp);
        let pid = core.register_process(1000, 1000, 0, 0);
        Overlay {
            _temp: temp,
            lower,
            core,
            pid,
        }
    }

    fn list(&self, dir: &str) -> Vec<String> {
        sorted_names(self.core.readdir_plus(&self.pid, dir.as_ref()), dir)
    }

    fn getattr(&self, path: &str) -> String {
        match self.core.getattr(&self.pid, path.as_ref()) {
            Ok(_) => "Ok".to_string(),
            Err(e) => format!("{e:?}"),
        }
    }

    fn read(&self, path: &str) -> String {
        let h = match self.core.open(&self.pid, path.as_ref(), &ro()) {
            Ok(h) => h,
            Err(e) => return format!("{e:?}"),
        };
        let mut buf = vec![0u8; 64];
        let n = self.core.read(&self.pid, h, 0, &mut buf).expect("read");
        self.core.close(&self.pid, h).expect("close");
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

#[test]
fn overlay_a_directory_made_where_a_lower_link_was_removed_is_new_and_empty() {
    let o = Overlay::new();
    // `RemoveDirectoryW` on a junction (Windows), `unlink(2)` on a symbolic
    // link (elsewhere): the link itself goes.
    #[cfg(windows)]
    o.core.rmdir(&o.pid, "/lnk".as_ref()).expect("rmdir the junction");
    #[cfg(unix)]
    o.core.unlink(&o.pid, "/lnk".as_ref()).expect("unlink the symbolic link");
    o.core.mkdir(&o.pid, "/lnk".as_ref(), 0o755).expect("mkdir");

    assert!(o.list("/lnk").is_empty());
    assert_eq!(o.getattr("/lnk/inner.txt"), "NotFound");
    o.core.rmdir(&o.pid, "/lnk".as_ref()).expect("an empty directory is removed");
    assert_eq!(o.getattr("/lnk"), "NotFound");
    assert_eq!(o.list("/tdir"), ["inner.txt"]);
    assert_lower_tree_unchanged(&o.lower);
}

#[test]
fn overlay_a_renamed_lower_directory_takes_its_entries_and_its_name_is_new() {
    let o = Overlay::new();
    o.core.rename(&o.pid, "/old".as_ref(), "/moved".as_ref()).expect("rename");

    assert_eq!(o.getattr("/old"), "NotFound");
    assert_eq!(o.getattr("/old/a.txt"), "NotFound");
    assert!(!o.list("/").contains(&"old".to_string()));
    assert_eq!(o.list("/moved"), ["a.txt", "sub"]);
    assert_eq!(o.read("/moved/a.txt"), "A");
    assert_eq!(o.read("/moved/sub/b.txt"), "B");

    o.core.mkdir(&o.pid, "/old".as_ref(), 0o755).expect("mkdir");
    assert!(o.list("/old").is_empty());
    assert_eq!(o.getattr("/old/sub"), "NotFound");
    o.core.rmdir(&o.pid, "/old".as_ref()).expect("rmdir");

    o.core
        .rename(&o.pid, "/f.txt".as_ref(), "/g.txt".as_ref())
        .expect("rename a file");
    assert_eq!(o.getattr("/f.txt"), "NotFound");
    assert_eq!(o.read("/g.txt"), "F");
    assert_lower_tree_unchanged(&o.lower);
}

/// The branch-explicit entry points the WinFsp adapter serves its mounted
/// volume through (`/.branches/<id>/…`).
#[test]
fn branch_explicit_a_renamed_directory_takes_its_entries_and_its_name_is_new() {
    let o = Overlay::new();
    let p = Path::new;
    let snapshot = o.core.snapshot_create(None).expect("snapshot");
    let branch = o.core.branch_create_from_snapshot(snapshot, None).expect("branch");
    let list = |dir: &str| -> Vec<String> {
        let h = o.core.opendir_in_branch(branch, &o.pid, p(dir)).expect("opendir");
        let mut names: Vec<String> = o
            .core
            .readdir_all(&o.pid, h)
            .expect("readdir")
            .into_iter()
            .map(|e| e.name)
            .collect();
        o.core.closedir(&o.pid, h).expect("closedir");
        names.sort();
        names
    };
    // The adapter's calls reach a lower-only directory once it has a node.
    o.core.mkdir_in_branch(branch, &o.pid, p("/old"), 0o755).expect("mkdir");
    o.core.rename_in_branch(branch, &o.pid, p("/old"), p("/moved")).expect("rename");

    assert!(matches!(
        o.core.getattr_in_branch(branch, &o.pid, p("/old")),
        Err(FsError::NotFound)
    ));
    assert!(matches!(
        o.core.getattr_in_branch(branch, &o.pid, p("/old/a.txt")),
        Err(FsError::NotFound)
    ));
    assert!(!list("/").contains(&"old".to_string()));
    assert_eq!(list("/moved"), ["a.txt", "sub"]);
    assert_eq!(list("/moved/sub"), ["b.txt"]);

    o.core.mkdir_in_branch(branch, &o.pid, p("/old"), 0o755).expect("mkdir again");
    assert!(list("/old").is_empty());
    o.core.rmdir_in_branch(branch, &o.pid, p("/old")).expect("rmdir");
    assert_lower_tree_unchanged(&o.lower);
}
