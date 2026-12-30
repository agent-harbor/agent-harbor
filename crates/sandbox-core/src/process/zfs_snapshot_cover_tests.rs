// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the ZFS control-directory cover. They need no ZFS: the mount
//! table is an argument, and an ordinary directory stands in for the control
//! directory where one is covered.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

use super::*;

const ROOT: &[u8] = b"20 1 0:30 / / rw,relatime shared:2 - zfs pool/root rw,xattr,noacl";
const HOME: &[u8] = b"40 20 0:40 / /home rw,relatime shared:1 - zfs pool/home rw,xattr,noacl";
const NESTED: &[u8] = b"41 40 0:41 / /home/u/w rw,relatime - zfs pool/home/w rw,xattr";
const SNAPSHOT: &[u8] =
    b"99 40 0:44 / /home/.zfs/snapshot/s1 ro,relatime shared:9 - zfs pool/home@s1 ro,xattr";
const FOLDER_BIND: &[u8] =
    b"37 33 0:31 /store /nix/store ro,relatime shared:4 - zfs pool/nix rw,xattr";
const FILE_BIND: &[u8] = b"38 20 0:30 /etc/passwd /etc/passwd ro,relatime - zfs pool/root rw,xattr";
const EXT4: &[u8] = b"21 1 8:1 / /boot rw,relatime shared:3 - ext4 /dev/sda1 rw";

fn controls(lines: &[&[u8]]) -> Vec<PathBuf> {
    zfs_control_dirs(&parse_mountinfo(&lines.join(&b'\n')).expect("mount table"))
}

fn paths(expected: &[&str]) -> Vec<PathBuf> {
    expected.iter().map(PathBuf::from).collect()
}

/// Every dataset root is listed, parents first whatever the table's order,
/// and one mounted twice at the same place only once.
#[test]
fn every_dataset_root_is_listed_once_parents_first() {
    assert_eq!(
        controls(&[NESTED, HOME, EXT4, ROOT, HOME]),
        paths(&["/.zfs", "/home/.zfs", "/home/u/w/.zfs"])
    );
    assert!(controls(&[EXT4]).is_empty());
}

/// A bind of a folder or of a file shows no dataset root. A bind of the root
/// at another place does.
#[test]
fn a_bind_counts_only_when_it_shows_the_dataset_root() {
    assert!(controls(&[FOLDER_BIND, FILE_BIND]).is_empty());
    let root_bind = b"50 20 0:40 / /mnt/copy rw - zfs pool/home rw";
    assert_eq!(controls(&[root_bind]), paths(&["/mnt/copy/.zfs"]));
}

/// A snapshot mounted below a listed control directory goes with it. The
/// directory's name alone excludes nothing.
#[test]
fn a_mount_is_left_out_only_below_a_listed_control_directory() {
    assert_eq!(controls(&[SNAPSHOT, HOME]), paths(&["/home/.zfs"]));
    let odd = b"51 20 0:45 / /srv/.zfs/data rw - zfs pool/data rw";
    assert_eq!(controls(&[odd]), paths(&["/srv/.zfs/data/.zfs"]));
}

/// Mount points are bytes with the kernel's octal escapes undone.
#[test]
fn mount_points_are_unescaped_and_need_not_be_utf8() {
    let line = b"52 20 0:46 / /srv/a\\040b\\134\xff rw - zfs pool/odd rw";
    let listed = controls(&[line]);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].as_os_str().as_bytes(), b"/srv/a b\\\xff/.zfs");
}

/// A line that cannot be read stops the launch: it could name a dataset.
#[test]
fn an_unreadable_table_is_an_error() {
    assert!(parse_mountinfo(b"40 20 0:40 / /home rw zfs pool/home rw").is_err());
    let table = [HOME, b"garbage"].join(&b'\n');
    assert!(cover_zfs_control_dirs(&table, &[], 1000, 100).is_err());
}

/// A launch that works in a snapshot is refused by name, not left with an
/// empty directory. One beside the control directory is not concerned.
#[test]
fn a_launch_inside_a_control_directory_is_refused() {
    let inside = [PathBuf::from("/nonexistent/.zfs/snapshot/s1/work")];
    let table = table_for(Path::new("/nonexistent"));
    let error = cover_zfs_control_dirs(&table, &inside, 1000, 100).expect_err("refused");
    assert!(
        error.to_string().contains("/nonexistent/.zfs/snapshot/s1/work"),
        "{error}"
    );
    let beside = [PathBuf::from("/nonexistent/.zfsx")];
    assert_eq!(
        cover_zfs_control_dirs(&table, &beside, 1000, 100).expect("absent"),
        0
    );
}

/// A table that shows `dir` as a dataset root.
fn table_for(dir: &Path) -> Vec<u8> {
    let mut line = b"60 20 0:50 / ".to_vec();
    line.extend_from_slice(dir.as_os_str().as_bytes());
    line.extend_from_slice(b" rw - zfs pool/x rw");
    line
}

fn own_ids() -> (u32, u32) {
    (geteuid().as_raw(), nix::unistd::getegid().as_raw())
}

/// Nothing to cover is no failure. What is there and cannot be covered is
/// one: this process may not mount, and a file is no control directory.
#[test]
fn an_absent_directory_is_skipped_and_an_uncoverable_one_is_an_error() {
    if geteuid().is_root() {
        ci_skip_tracker::skip_void!("root may mount, so the refused mount cannot be shown");
    }
    let (uid, gid) = own_ids();
    let dataset = tempfile::tempdir().expect("dataset");
    let table = table_for(dataset.path());
    assert_eq!(
        cover_zfs_control_dirs(&table, &[], uid, gid).expect("absent"),
        0
    );

    let control = dataset.path().join(CONTROL_DIR);
    std::fs::create_dir(&control).expect("control directory");
    let error = cover_zfs_control_dirs(&table, &[], uid, gid).expect_err("mounting is refused");
    assert!(error.to_string().contains(CONTROL_DIR), "{error}");

    std::fs::remove_dir(&control).expect("remove");
    std::fs::write(&control, b"").expect("file");
    assert!(cover_zfs_control_dirs(&table, &[], uid, gid).is_err());
}

/// A directory the workload may not search hides the control directory from
/// it, unless the workload's user owns that directory and could open it.
#[test]
fn a_closed_directory_is_skipped_unless_the_workload_owns_it() {
    if geteuid().is_root() {
        ci_skip_tracker::skip_void!("root may search every directory");
    }
    let (uid, gid) = own_ids();
    let closed = tempfile::tempdir().expect("closed");
    let dataset = closed.path().join("dataset");
    std::fs::create_dir_all(dataset.join(CONTROL_DIR)).expect("control directory");
    let mode = |mode| {
        std::fs::set_permissions(closed.path(), std::fs::Permissions::from_mode(mode))
            .expect("change the mode");
    };
    mode(0o000);
    let looked_up = cover_if_reachable(&dataset.join(CONTROL_DIR));
    let owned = cover_zfs_control_dirs(&table_for(&dataset), &[], uid, gid);
    let owned_by_uid = denied_by_own_directory(&dataset.join(CONTROL_DIR), uid);
    mode(0o700);
    assert_eq!(looked_up.expect("denied"), Cover::Denied);
    assert!(owned_by_uid);
    assert!(owned.is_err(), "the owner can open the directory later");

    // `/root` belongs to root on every host; where others may search it, or
    // it is missing, there is nothing to show.
    let foreign = Path::new("/root/dataset/.zfs");
    if matches!(cover_if_reachable(foreign), Ok(Cover::Denied)) {
        assert!(!denied_by_own_directory(foreign, uid));
        let table = table_for(Path::new("/root/dataset"));
        assert_eq!(
            cover_zfs_control_dirs(&table, &[], uid, gid).expect("skipped"),
            0
        );
    }
}

/// The flags a change of credentials clears are back afterwards.
#[test]
fn the_parent_death_signal_and_the_dumpable_flag_survive() {
    let read = || {
        let mut signal: libc::c_int = 0;
        // SAFETY: writes one int to the valid pointer; the other takes none.
        unsafe {
            assert_eq!(
                libc::prctl(libc::PR_GET_PDEATHSIG, &mut signal as *mut libc::c_int),
                0
            );
            (signal, libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0))
        }
    };
    let set = |signal: libc::c_int, dumpable: libc::c_ulong| {
        // SAFETY: plain prctl calls with integer arguments.
        unsafe {
            assert_eq!(
                libc::prctl(libc::PR_SET_PDEATHSIG, signal as libc::c_ulong, 0, 0, 0),
                0
            );
            assert_eq!(libc::prctl(libc::PR_SET_DUMPABLE, dumpable, 0, 0, 0), 0);
        }
    };
    let before = read();
    set(libc::SIGTERM, 1);
    keeping_process_flags(|| set(0, 0)).expect("flags restored");
    let after = read();
    set(before.0, before.1 as libc::c_ulong);
    assert_eq!(after, (libc::SIGTERM, 1));
}

const INNER_ENV: &str = "AH_TEST_ZFS_COVER_DATASET";

/// In a mount namespace of its own, the cover leaves an empty directory that
/// cannot be written, and what lay below the control directory is gone.
#[test]
fn a_covered_directory_is_empty_and_read_only() {
    if let Some(dataset) = std::env::var_os(INNER_ENV) {
        let control = Path::new(&dataset).join(CONTROL_DIR);
        let marker = control.join("snapshot/s1/marker");
        assert!(marker.exists(), "nothing to cover");
        let (uid, gid) = own_ids();
        let covered = cover_zfs_control_dirs(&table_for(Path::new(&dataset)), &[], uid, gid);
        assert_eq!(covered.expect("cover"), 1);
        assert!(!marker.exists());
        assert_eq!(std::fs::read_dir(&control).expect("list").count(), 0);
        let written = std::fs::write(control.join("new"), b"").expect_err("read-only");
        assert_eq!(written.raw_os_error(), Some(libc::EROFS));
        return;
    }
    let in_namespace = |program: &std::ffi::OsStr| {
        let mut command = std::process::Command::new("unshare");
        command.args(["--user", "--map-root-user", "--mount", "--"]).arg(program);
        command
    };
    if !in_namespace("true".as_ref()).status().is_ok_and(|status| status.success()) {
        ci_skip_tracker::skip_void!("no `unshare` with user and mount namespaces here");
    }
    let dataset = tempfile::tempdir().expect("dataset");
    let snapshot = dataset.path().join(CONTROL_DIR).join("snapshot/s1");
    std::fs::create_dir_all(&snapshot).expect("snapshot");
    std::fs::write(snapshot.join("marker"), b"marker").expect("marker");
    let test = std::env::current_exe().expect("test binary");
    let status = in_namespace(test.as_os_str())
        .args(["--exact", "--nocapture"])
        .arg("process::zfs_snapshot_cover::tests::a_covered_directory_is_empty_and_read_only")
        .env(INNER_ENV, dataset.path())
        .status()
        .expect("run in a namespace");
    assert!(
        status.success(),
        "the test failed in its namespace: {status}"
    );
    assert!(
        snapshot.join("marker").exists(),
        "the cover left the namespace"
    );
}
