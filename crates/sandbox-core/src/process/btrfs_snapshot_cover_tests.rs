// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the Btrfs snapshot cover that need no Btrfs filesystem.

use super::*;

/// The request numbers of `include/uapi/linux/btrfs.h` as its own macros
/// expand on x86-64 and arm64.
#[test]
fn the_requests_match_the_kernel_header() {
    assert_eq!(GET_SUBVOL_INFO, 0x81f8_943c);
    assert_eq!(GET_SUBVOL_ROOTREF, 0xd000_943d);
    assert_eq!(INO_LOOKUP_USER, 0xd000_943e);
    assert_eq!(std::mem::offset_of!(SubvolInfo, flags), 288);
    assert_eq!(std::mem::offset_of!(SubvolInfo, parent_uuid), 312);
}

/// Only the request that fills its structure all the same may answer with a
/// positive number.
#[test]
fn a_positive_answer_is_a_success_for_one_request_only() {
    for request in [GET_SUBVOL_INFO, GET_SUBVOL_ROOTREF, INO_LOOKUP_USER] {
        assert!(ioctl_result(request, 0).is_ok());
        assert!(ioctl_result(request, -1).is_err());
        assert_eq!(ioctl_result(request, 1).is_ok(), request == GET_SUBVOL_INFO);
    }
}

/// Every Btrfs mount is walked, a bind of a folder too: a snapshot can lie
/// below any of them.
#[test]
fn every_btrfs_mount_is_walked_parents_first() {
    let table = b"30 1 0:30 /@home/u/w /home/u/w rw - btrfs /dev/sda2 rw\n\
        31 1 0:30 /@ / rw - btrfs /dev/sda2 rw\n\
        32 1 0:30 /@ / rw - btrfs /dev/sda2 rw\n\
        33 1 8:1 / /boot rw - ext4 /dev/sda1 rw\n";
    let mounts = parse_mountinfo(table).expect("mount table");
    assert_eq!(
        walk_starts(&mounts, &[PathBuf::from("/home/u")]),
        ["/", "/home/u", "/home/u/w"].map(PathBuf::from)
    );
    let table = b"33 1 8:1 / /boot rw - ext4 /dev/sda1 rw";
    let mounts = parse_mountinfo(table).expect("mount table");
    assert!(walk_starts(&mounts, &[PathBuf::from("/home/u")]).is_empty());
}

/// What lies behind a cover is done; what was carried across it is not.
#[test]
fn a_carried_path_is_not_behind_the_cover() {
    let walk = Walk {
        kept: &[PathBuf::from("/h/.snapshots/w"), PathBuf::from("/h")],
        grants: &[],
        own: Vec::new(),
        hidden_whole: &[],
        view: None,
        view_source: None,
        second_places: Vec::new(),
        mounted: Vec::new(),
        workload: None,
        list_only: false,
        covered: vec![PathBuf::from("/h/.snapshots")],
        writable: Vec::new(),
    };
    assert!(walk.is_behind_a_cover(Path::new("/h/.snapshots/1/snapshot")));
    assert!(!walk.is_behind_a_cover(Path::new("/h/.snapshots/w/old")));
    assert!(!walk.is_behind_a_cover(Path::new("/h/.snapshotsx")));
}

const INNER_ENV: &str = "AH_TEST_BTRFS_COVER_DIR";

/// Everything around a kept path is gone, the path itself is as it was and
/// writable, and nothing can be made beside it.
#[test]
fn a_kept_path_survives_a_cover_around_it() {
    if let Some(dir) = std::env::var_os(INNER_ENV) {
        let snapshots = Path::new(&dir).join("s");
        let work = snapshots.join("1/snapshot/work");
        // A launcher's umask must not close the way to the kept path.
        umask(Mode::S_IRWXG | Mode::S_IRWXO);
        let kept = [work.clone()];
        let mut walk = Walk {
            kept: &kept,
            grants: &[],
            own: Vec::new(),
            hidden_whole: &[],
            view: None,
            view_source: None,
            second_places: Vec::new(),
            mounted: Vec::new(),
            workload: Some(0),
            list_only: false,
            covered: Vec::new(),
            writable: Vec::new(),
        };
        walk.cover(&snapshots).expect("cover");
        assert_eq!(walk.covered, std::slice::from_ref(&snapshots));
        assert!(!snapshots.join("1/snapshot/secret").exists());
        assert!(!snapshots.join("2").exists());
        assert_eq!(std::fs::read(work.join("file")).expect("read"), b"work");
        std::fs::write(work.join("new"), b"").expect("the kept path is writable");
        let beside = std::fs::write(snapshots.join("new"), b"").expect_err("read-only");
        assert_eq!(beside.raw_os_error(), Some(libc::EROFS));
        let way = std::fs::metadata(snapshots.join("1")).expect("way");
        assert_eq!(way.mode() & 0o777, 0o755);
        return;
    }
    let in_namespace = |program: &OsStr| {
        let mut command = std::process::Command::new("unshare");
        command.args(["--user", "--map-root-user", "--mount", "--"]).arg(program);
        command
    };
    if !in_namespace("true".as_ref()).status().is_ok_and(|status| status.success()) {
        ci_skip_tracker::skip_void!("no `unshare` with user and mount namespaces here");
    }
    let dir = tempfile::tempdir().expect("directory");
    let snapshot = dir.path().join("s/1/snapshot");
    std::fs::create_dir_all(snapshot.join("work")).expect("work");
    std::fs::create_dir_all(dir.path().join("s/2")).expect("other snapshot");
    std::fs::write(snapshot.join("secret"), b"marker").expect("marker");
    std::fs::write(snapshot.join("work/file"), b"work").expect("file");
    let test = std::env::current_exe().expect("test binary");
    let status = in_namespace(test.as_os_str())
        .args(["--exact", "--nocapture"])
        .arg("process::btrfs_snapshot_cover::tests::a_kept_path_survives_a_cover_around_it")
        .env(INNER_ENV, dir.path())
        .status()
        .expect("run in a namespace");
    assert!(
        status.success(),
        "the test failed in its namespace: {status}"
    );
}

/// An ordinary directory named `.snapshots` on another filesystem stays.
#[test]
fn a_snapshots_directory_on_another_filesystem_is_left_alone() {
    // procfs stands in for any filesystem that is not Btrfs.
    assert!(!is_btrfs_dir(Path::new("/proc")).expect("procfs"));
    assert!(!is_btrfs_dir(Path::new("/nonexistent")).expect("absent"));
}

/// A missing `.snapshots`, a link and a file by that name are no failures.
#[test]
fn what_is_no_directory_is_skipped() {
    let dir = tempfile::tempdir().expect("directory");
    std::fs::write(dir.path().join("file"), b"").expect("file");
    std::os::unix::fs::symlink("/", dir.path().join("link")).expect("link");
    let mut walk = Walk {
        kept: &[],
        grants: &[],
        own: Vec::new(),
        hidden_whole: &[],
        view: None,
        view_source: None,
        second_places: Vec::new(),
        mounted: Vec::new(),
        workload: Some(0),
        list_only: false,
        covered: Vec::new(),
        writable: Vec::new(),
    };
    for name in ["missing", "file", "link"] {
        walk.cover(&dir.path().join(name)).expect(name);
    }
    assert!(walk.covered.is_empty());
}

/// Snapshots in which the home's path exists hold a copy of it, others do
/// not. (The comparison by uuid needs Btrfs.)
#[test]
fn a_snapshot_with_the_homes_path_inside_is_a_copy_of_the_home() {
    let dir = tempfile::tempdir().expect("directory");
    let home = resolved(dir.path()).join("home/u");
    std::fs::create_dir_all(&home).expect("home");
    let snapshot = |name: &str| WritableSnapshot {
        path: resolved(dir.path()).join(name),
        source: [7; 16],
    };
    let snapshots = [snapshot("copy"), snapshot("container")];
    let place = home.strip_prefix("/").expect("absolute");
    std::fs::create_dir_all(snapshots[0].path.join(place)).expect("copied home");
    std::fs::create_dir_all(&snapshots[1].path).expect("container");
    assert_eq!(home_copies(&snapshots, &home), [&snapshots[0].path]);
}

fn listing<'a>(kept: &'a [PathBuf], grants: &'a [PathBuf]) -> Walk<'a> {
    Walk {
        kept,
        grants,
        own: vec![[9; 16]],
        hidden_whole: &[],
        view: None,
        view_source: None,
        second_places: Vec::new(),
        mounted: Vec::new(),
        workload: None,
        list_only: true,
        covered: Vec::new(),
        writable: Vec::new(),
    }
}

/// A user's snapshot the launch works in is its own, at a second mount too; one
/// beside it is not. Each is noted once.
#[test]
fn the_launchs_own_snapshot_is_not_noted() {
    let kept = [PathBuf::from("/h/copy1/w")];
    let mut walk = listing(&kept, &[]);
    for name in ["1", "3", "3"] {
        walk.note_writable(&PathBuf::from(format!("/h/copy{name}")), [3; 16], [1; 16]);
    }
    walk.note_writable(Path::new("/other-mount/copy1"), [9; 16], [1; 16]);
    let noted: Vec<_> = walk.writable.iter().map(|snapshot| &snapshot.path).collect();
    assert_eq!(noted, [Path::new("/h/copy3")]);
}

/// A grant inside a hidden copy is refused by name, also when it contains the
/// working folder. One in the working folder, or around the copy, is fine.
#[test]
fn a_grant_inside_a_hidden_copy_is_refused() {
    let dir = tempfile::tempdir().expect("directory");
    let copy = resolved(dir.path()).join("ah_workspace_1");
    let work = copy.join("home/w");
    std::fs::create_dir_all(work.join("cache")).expect("working folder");
    let kept = [work.clone()];
    let fine = [work.join("cache"), work.clone(), resolved(dir.path())];
    let mut walk = listing(&kept, &fine);
    walk.cover(&copy).expect("fine");
    assert_eq!(walk.covered, std::slice::from_ref(&copy));
    // Starting above the copy allows nothing in it either.
    let (above, grants) = ([resolved(dir.path())], [copy.join("other")]);
    let error = listing(&above, &grants).cover(&copy).expect_err("refused");
    assert!(error.to_string().contains("leave it out"), "{error}");
    // The launch's own branch, granted at its source, is no foreign grant.
    let source = [copy.clone()];
    let mut own = listing(&above, &source);
    own.view_source = Some(copy.clone());
    own.cover(&copy).expect("the launch's own view");
    assert_eq!(own.second_places, source);
    for refused in [copy.join("home"), copy.join("other")] {
        let grants = [refused.clone()];
        let error = listing(&kept, &grants).cover(&copy).expect_err("refused");
        let start = format!("start in {}, or use `ah branch`", refused.display());
        assert_eq!(
            error.to_string().contains(&start),
            refused != copy.join("other")
        );
        assert!(
            error.to_string().contains(&*refused.to_string_lossy()),
            "{error}"
        );
    }
}

/// Below a folder another cover hides whole, nothing is covered or named.
#[test]
fn a_folder_hidden_whole_is_left_to_its_own_cover() {
    let dir = tempfile::tempdir().expect("directory");
    let whole = [resolved(dir.path()).join("copies")];
    let (inside, beside) = (
        whole[0].join("ah_workspace_1"),
        resolved(dir.path()).join("ah_workspace_2"),
    );
    for path in [&inside, &beside] {
        std::fs::create_dir_all(path).expect("copy");
    }
    let mut walk = listing(&[], &[]);
    walk.hidden_whole = &whole;
    walk.cover(&inside).expect("skipped");
    walk.cover(&beside).expect("listed");
    assert_eq!(walk.covered, std::slice::from_ref(&beside));
    walk.note_writable(&inside, [3; 16], [1; 16]);
    walk.note_writable(&beside, [4; 16], [1; 16]);
    assert_eq!(walk.writable.len(), 1);
}

/// The provider's three names, with an id, and nothing else.
#[test]
fn the_providers_copies_are_told_by_name() {
    for name in ["ah_workspace_1f", "ah_branch_1f", "ah_session_snapshot_1f"] {
        assert!(is_provider_copy(&Path::new("/h").join(name)), "{name}");
    }
    for name in ["ah_workspace_", "ah_workspace", "my_ah_branch_1", "work"] {
        assert!(!is_provider_copy(&Path::new("/h").join(name)), "{name}");
    }
}

/// The warning is one line, names five paths and counts the rest.
#[test]
fn the_warning_names_five_copies_and_counts_the_rest() {
    assert_eq!(home_copies_warning(&[]), None);
    let paths: Vec<PathBuf> = (1..=7).map(|n| PathBuf::from(format!("/b/s{n}\n"))).collect();
    let copies: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let five = home_copies_warning(&copies[..5]).expect("warning");
    assert!(
        five.contains("/b/s5\\n") && !five.contains("more"),
        "{five}"
    );
    let seven = home_copies_warning(&copies).expect("warning");
    assert!(seven.ends_with("/b/s5\\n, and 2 more\n"), "{seven}");
    assert_eq!(seven.matches('\n').count(), 1);
}

/// Back to a subvolume that is no snapshot; a missing step or a circle cannot
/// be told.
#[test]
fn a_lineage_is_complete_or_unknown() {
    let id = |n: u8| [n; 16];
    let known = [
        (id(1), id(0)),
        (id(2), id(1)),
        (id(3), id(2)),
        (id(5), id(4)),
    ];
    assert_eq!(lineage(id(3), &known), Some(vec![id(3), id(2), id(1)]));
    assert_eq!(lineage(id(5), &known), None);
    assert_eq!(lineage(id(7), &[(id(7), id(8)), (id(8), id(7))]), None);
}

/// A repository in the copy is allowed; the home at the root, inside it, or by
/// its own path is not, and neither is a copy of unknown origin. (A copy taken
/// from the home's subvolume needs Btrfs.)
#[test]
fn a_root_that_holds_the_home_does_not_count() {
    let dir = tempfile::tempdir().expect("directory");
    let copy = resolved(dir.path()).join("ah_workspace_1");
    let repository = copy.join("repository");
    let home = resolved(dir.path()).join("home/u");
    for path in [&repository, &home] {
        std::fs::create_dir_all(path).expect("directory");
    }
    let line = [[1; 16]];
    let holds = |root: &Path, home: &Path| {
        holds_home(
            root,
            &copy,
            home,
            Some(&line),
            &Origin::Lineage(Some(&line)),
        )
    };
    assert!(!holds(&repository, &home));
    assert!(holds(&repository, &repository));
    assert!(holds(&repository, &repository.join("home")));
    assert!(holds_home(
        &repository,
        &copy,
        &home,
        Some(&line),
        &Origin::Lineage(None)
    ));
    let place = home.strip_prefix("/").expect("absolute");
    std::fs::create_dir_all(repository.join(place)).expect("copied home");
    assert!(holds(&repository, &home));
}

/// A repository with a `.ssh` of its own: taken for a home, unless the launcher
/// says what it is a copy of. An origin that holds the home is no excuse.
#[test]
fn an_origin_tells_a_repository_from_a_home() {
    let dir = tempfile::tempdir().expect("directory");
    let base = resolved(dir.path());
    let (copy, home) = (base.join("ah_workspace_1"), base.join("homes/u"));
    for path in [&copy.join(".ssh"), &home, &base.join("project")] {
        std::fs::create_dir_all(path).expect("directory");
    }
    let line = [[1; 16]];
    let holds =
        |root: &Path, origin: Origin<'_>| holds_home(root, &copy, &home, Some(&line), &origin);
    let homes = std::slice::from_ref(&home);
    let project = (copy.clone(), base.join("project"));
    assert!(origin_named(&copy, &copy, homes, None));
    assert!(!origin_named(&copy, &copy, homes, Some(&project)));
    assert!(!holds(&copy, Origin::Folder(&base.join("project"), None)));
    assert!(holds(&copy, Origin::Folder(&home, None)));
    assert!(holds(&copy, Origin::Folder(&base.join("homes"), None)));
    assert!(holds(
        &copy.join("u"),
        Origin::Folder(&base.join("homes"), None)
    ));
    std::os::unix::fs::symlink(base.join("homes"), base.join("elsewhere")).expect("link");
    let elsewhere = base.join("elsewhere");
    assert!(
        holds(&copy, Origin::Folder(&elsewhere, None)),
        "the same folder by another path"
    );
    assert!(!holds(
        &copy.join("v"),
        Origin::Folder(&base.join("homes"), None)
    ));
}
