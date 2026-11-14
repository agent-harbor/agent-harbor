// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a workspace object's listings and by-name queries report of its
//! size, allocation size and times in interpose mode
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File
//! size and times"): [`FsCore::interposed_object_metadata`],
//! [`FsCore::lstat_with_object_metadata`] and
//! [`FsCore::listing_object_metadata`] report what an open of the object
//! reports — the host object's record until the session copies it up, its
//! copy's in the backstore afterwards, where the session's forwarded handle
//! writes. Until 2026-10-07 a listing took the size from the overlay's node,
//! which a write through the forwarded handle never updates: a file the
//! session wrote was listed as empty, and no listing reported a time
//! (agent-harbor-pm
//! `issues/2026-10-07-a-workspace-directory-listing-reports-a-file-the-session-wrote-as-empty.md`).

use super::windows_links::Session;
use crate::ObjectMetadata;
use crate::platform::{O_CREAT, O_EXCL, O_NOFOLLOW, O_RDONLY, O_WRONLY};
use crate::win_host_object;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

/// What an open of the host object at `path` reports.
fn opened(path: &Path) -> ObjectMetadata {
    win_host_object::query(path).expect("host object").metadata()
}

/// `metadata` without its allocation size: a copy-up that block-clones a
/// file on ReFS rounds the host file's own allocation up to whole clusters
/// (measured 2026-10-08: 8 → 4096 for a 5-byte file) and changes nothing
/// else about it.
fn untouched(metadata: ObjectMetadata) -> ObjectMetadata {
    ObjectMetadata {
        allocation_size: 0,
        ..metadata
    }
}

/// What the host's own listing of `path`'s directory reports for it.
fn host_listed(path: &Path) -> ObjectMetadata {
    let name = path.file_name().expect("a name").to_string_lossy();
    win_host_object::list_dir(path.parent().expect("a directory"))
        .expect("host listing")
        .into_iter()
        .find(|e| e.name == name)
        .expect("listed")
        .metadata()
}

/// What an interposed listing of `dir` reports for each entry, by name.
fn listed(s: &Session, dir: &Path) -> HashMap<String, Option<ObjectMetadata>> {
    let h = s.core.opendir(&s.pid, dir).expect("opendir");
    let entries = s.core.readdir_all(&s.pid, h).expect("listing");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    let metadata = s.core.listing_object_metadata(&s.pid, h, &names).expect("metadata");
    s.core.closedir(&s.pid, h).expect("closedir");
    names.iter().map(|n| n.to_string()).zip(metadata).collect()
}

/// Append `data` to the file at `path` — what the session's write through a
/// forwarded handle does to the object's copy, past the overlay.
fn append(path: &Path, data: &[u8]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open the copy");
    file.write_all(data).expect("write");
}

/// An unmodified workspace file reports its host file's record; once an
/// interposed open has copied it up and the session has written it through
/// the forwarded handle, every by-name query and listing reports the copy's
/// — the written size and the copy's times — and the host file keeps its
/// own.
#[test]
fn a_written_workspace_file_reports_its_copys_size_and_times() {
    let s = Session::new();
    let ws_file = s.ws("tfile.txt");
    let host_before = opened(&ws_file);
    assert_eq!(host_before.size, 5, "fixture");
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &ws_file),
        Some(host_before),
        "a query before any open reports the host file's"
    );
    assert_eq!(
        listed(&s, s.ws.path())["tfile.txt"],
        Some(host_listed(&ws_file)),
        "a listing before any open reports the host's listing"
    );

    let copy = s.open(&ws_file, O_WRONLY).expect("open for writing").path;
    assert_ne!(copy, ws_file, "the open is served from the branch");
    append(&copy, b"+app");
    let modified =
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    std::fs::File::options()
        .write(true)
        .open(&copy)
        .and_then(|f| f.set_modified(modified))
        .expect("set the copy's last write time");

    let want = opened(&copy);
    assert_eq!(want.size, 9);
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &ws_file),
        Some(want),
        "a query reports what an open of the copy reports"
    );
    let (stat, metadata) = s.core.lstat_with_object_metadata(&s.pid, &ws_file).expect("lstat");
    assert_eq!(metadata, Some(want), "lstat carries the same record");
    assert_eq!(stat.st_mode & 0o170000, 0o100000, "still a file");
    let listed = listed(&s, s.ws.path())["tfile.txt"].expect("listed with a record");
    assert_eq!(
        listed,
        host_listed(&copy),
        "a listing reports the copy's directory entry"
    );
    assert_eq!(
        (listed.size, listed.last_write_time),
        (9, want.last_write_time),
        "a closed file's entry is its written size and time"
    );
    assert_eq!(
        s.core.interposed_file_attributes(&s.pid, &ws_file),
        Some(want.attributes),
        "the attributes are the same record's"
    );
    assert_eq!(
        untouched(opened(&ws_file)),
        untouched(host_before),
        "the host file is untouched"
    );
}

/// A file an interposed open creates is the branch's alone: every query and
/// listing reports its copy's record — the size the session wrote, not the
/// overlay node's empty one — and it never reaches the host workspace.
#[test]
fn a_created_workspace_file_reports_its_copys_size() {
    let s = Session::new();
    let name = s.ws("made.txt");
    let target = s
        .core
        .fd_open_windows_resolve_target_with_attributes(4242, &name, O_WRONLY | O_CREAT | O_EXCL, 0)
        .expect("create");
    append(&target.path, b"new!");
    let want = opened(&target.path);
    assert_eq!(want.size, 4);
    assert_eq!(s.core.interposed_object_metadata(&s.pid, &name), Some(want));
    assert_eq!(
        listed(&s, s.ws.path())["made.txt"].map(|m| m.size),
        Some(4),
        "listed with the size the session wrote"
    );
    assert!(!name.exists(), "the branch's, not the host's");
}

/// A file the session is still writing is listed as its copy's directory
/// entry records it, and listing it does not bring that entry up to date —
/// a listing is the file system's own answer for the directory
/// (`Local-Sandboxing-on-Windows.md` § 5.8 "File size and times").
///
/// A directory entry records a file's size and allocation size as they were
/// when the file system last brought it up to date. Measured 2026-10-09: on
/// NTFS a 4-byte file created and still open lists 0 / 0 (its open 4 / 8)
/// until a handle on it other than the writer's closes, then 4 / 8; on ReFS
/// it lists 0 / 1024 and then 4 / 1024. So the entry is what the copy's own
/// listing says before and after the session lists it.
#[test]
fn a_file_still_being_written_is_listed_as_its_copys_entry_records_it() {
    let s = Session::new();
    let name = s.ws("open.txt");
    let target = s
        .core
        .fd_open_windows_resolve_target_with_attributes(4242, &name, O_WRONLY | O_CREAT | O_EXCL, 0)
        .expect("create");
    // The writer the session holds through the forwarded handle.
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&target.path)
        .expect("open the copy");
    writer.write_all(b"open").expect("write");
    let before = host_listed(&target.path);
    assert_eq!(
        before.size, 0,
        "fixture: the copy's entry lags its open while only the writer has it open"
    );
    assert_eq!(
        listed(&s, s.ws.path())["open.txt"],
        Some(before),
        "listed as the copy's directory entry records it"
    );
    assert_eq!(
        host_listed(&target.path),
        before,
        "listing it left the copy's directory entry as it was"
    );
    // Once the writer closes, the entry is up to date, and so is the listing.
    drop(writer);
    let after = host_listed(&target.path);
    assert_eq!(after.size, 4, "the entry after the writer closed");
    assert_eq!(listed(&s, s.ws.path())["open.txt"], Some(after));
}

/// A directory reports its own record too — the host directory's until it
/// is copied up as a parent, its copy's afterwards — and an object outside
/// the workspace reports the host's; a blacklisted one none.
#[test]
fn directories_and_objects_outside_the_workspace_report_their_own_record() {
    let s = Session::new();
    let dir = s.ws("tdir");
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &dir),
        Some(opened(&dir))
    );
    let inner = s.open(&dir.join("inner.txt"), O_RDONLY).expect("open inner");
    let dir_copy = inner.path.parent().expect("the copy's directory");
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &dir),
        Some(opened(dir_copy)),
        "a directory copied up as a parent reports its copy's"
    );
    let outside = s.out.path().join("outside.txt");
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &outside),
        Some(opened(&outside))
    );
}

/// An object the session only reads keeps its times through the copy-up an
/// open makes, as on the host, where nothing touched it: the copy is made
/// with the lower object's times, a file's and a directory's. Until
/// 2026-10-07 the copy had the time of the copy-up, so the first open of an
/// unmodified file reported times its listing had not.
#[test]
fn a_copy_up_keeps_the_objects_times() {
    let s = Session::new();
    let file = s.ws("tfile.txt");
    let dir = s.ws("tdir");
    let file_before = opened(&file);
    let dir_before = opened(&dir);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let copy = s.open(&file, O_RDONLY).expect("open").path;
    assert_ne!(copy, file);
    assert_eq!(
        win_host_object::query(&copy).unwrap().times(),
        win_host_object::query(&file).unwrap().times(),
        "the copy of the file has the host file's times"
    );
    assert_eq!(
        untouched(opened(&file)),
        untouched(file_before),
        "the host file is untouched"
    );
    let dir_copy = s.open(&dir, O_RDONLY).expect("open the directory").path;
    assert_eq!(
        win_host_object::query(&dir_copy).unwrap().times(),
        win_host_object::query(&dir).unwrap().times(),
        "the copy of the directory has the host directory's times"
    );
    assert_eq!(opened(&dir), dir_before, "the host directory is untouched");
}

/// Copying an entry up into a directory the branch already has a copy of
/// leaves that directory's times as they were — the copy-up is not a change
/// the session made — while a file the session creates in it changes them,
/// as on the host.
#[test]
fn a_copy_up_into_a_copied_directory_leaves_its_times() {
    let s = Session::new();
    let dir = s.ws("tdir");
    std::fs::write(dir.join("second.txt"), "SECOND").unwrap();
    let dir_copy = s.open(&dir, O_RDONLY).expect("open the directory").path;
    let before = win_host_object::query(&dir_copy).unwrap().times();
    std::thread::sleep(std::time::Duration::from_millis(50));
    s.open(&dir.join("inner.txt"), O_RDONLY).expect("copy inner.txt up");
    s.open(&dir.join("second.txt"), O_RDONLY).expect("copy second.txt up");
    assert_eq!(
        win_host_object::query(&dir_copy).unwrap().times(),
        before,
        "copying entries up leaves the directory's times"
    );
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &dir).map(|m| m.last_write_time),
        Some(before.last_write)
    );
}

/// A link node keeps its own times, and every way of reading them agrees: a
/// query by name, a listing, and an open of the link itself, which is served
/// on an empty placeholder in the backstore — brought up to the node's times
/// at every such open, so a change of the link's times after the placeholder
/// was made is what the handle reports too (it reported the placeholder's
/// own until 2026-10-08, seen on the WinFsp transport as a junction whose
/// listing and handle disagreed on the change time).
#[test]
fn a_link_reports_its_own_times_by_name_in_a_listing_and_through_its_handle() {
    use crate::FileTimes;
    let s = Session::new();
    let link = s.ws("l_symfile");
    s.core.symlink(&s.pid, "tfile.txt", &link).expect("create link");
    let first = s.open(&link, O_RDONLY | O_NOFOLLOW).expect("open the link itself").path;
    let at = |secs: i64| FileTimes {
        atime: secs + 1,
        atime_nsec: 0,
        mtime: secs + 2,
        mtime_nsec: 0,
        ctime: secs + 3,
        ctime_nsec: 0,
        birthtime: secs,
        birthtime_nsec: 0,
    };
    s.core
        .set_times(&s.pid, &link, at(1_600_000_000))
        .expect("set the link's times");
    let by_name = s.core.interposed_object_metadata(&s.pid, &link).expect("a record");
    assert_eq!(
        (by_name.size, by_name.allocation_size),
        (0, 0),
        "a link has no data of its own"
    );
    // FILETIME of 2020-09-13 12:26:40 UTC + n seconds.
    let filetime = |secs: u64| (secs + 11_644_473_600) * 10_000_000;
    assert_eq!(
        (
            by_name.creation_time,
            by_name.last_access_time,
            by_name.last_write_time,
            by_name.change_time
        ),
        (
            filetime(1_600_000_000),
            filetime(1_600_000_001),
            filetime(1_600_000_002),
            filetime(1_600_000_003)
        ),
        "a query by name reports the link node's times"
    );
    let listed = listed(&s, s.ws.path())["l_symfile"].expect("listed with a record");
    let times = |m: ObjectMetadata| {
        (
            m.creation_time,
            m.last_access_time,
            m.last_write_time,
            m.change_time,
        )
    };
    assert_eq!(times(listed), times(by_name), "a listing reports the same");
    let again = s.open(&link, O_RDONLY | O_NOFOLLOW).expect("open the link itself again").path;
    assert_eq!(again, first, "the same placeholder");
    assert_eq!(
        times(opened(&again)),
        times(by_name),
        "the handle on the link reports the same"
    );
}

/// A host junction in the workspace, copied up as a link node by the open
/// of the link itself, keeps the host junction's four times — the change
/// time included, which `std`'s metadata does not carry (its "ctime" is the
/// creation time on Windows) and which the node took from it until
/// 2026-10-08, so a listing taken before the open (the host's record) and
/// the handle disagreed on it.
#[test]
fn a_host_link_copied_up_keeps_the_host_links_times() {
    use ah_process_output::ReliableOutput;
    let s = Session::new();
    let junction = s.ws("jn");
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let output = std::process::Command::new(Path::new(&system_root).join(r"System32\cmd.exe"))
        .args(["/c", "mklink", "/J"])
        .arg(&junction)
        .arg(s.ws("tdir"))
        .reliable_output()
        .expect("run mklink");
    assert!(output.status.success(), "mklink /J: {output:?}");
    // Its change time differs from its creation time on the host.
    std::thread::sleep(std::time::Duration::from_millis(50));
    win_host_object::set_attributes(&junction, 0x2).expect("make it hidden");
    let host = opened(&junction);
    assert_ne!(host.change_time, host.creation_time, "fixture");
    let times = |m: ObjectMetadata| {
        (
            m.creation_time,
            m.last_access_time,
            m.last_write_time,
            m.change_time,
        )
    };
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &junction).map(times),
        Some(times(host)),
        "before the copy-up: the host junction's record"
    );
    let link = s.open(&junction, O_RDONLY | O_NOFOLLOW).expect("open the junction itself");
    assert_eq!(
        s.core.interposed_object_metadata(&s.pid, &junction).map(times),
        Some(times(host)),
        "after the copy-up: the same times"
    );
    assert_eq!(
        times(opened(&link.path)),
        times(host),
        "and through its handle"
    );
}

/// The resolver the daemon uses leaves a file the open creates to the
/// daemon's own open of the copy, which it hands to the program
/// ([`crate::FsCore::fd_open_windows_resolve_target_for_open`],
/// `WindowsOpenTarget::create_pending`): the name is the branch's at once,
/// the copy does not exist until that open makes it, and the file is then
/// reported as its copy. A directory, and an object that exists, are made or
/// copied up by the resolver as before. Until 2026-10-10 the resolver made
/// every new file and closed it, so the program wrote through a reopen,
/// which ReFS lays out differently (agent-harbor-pm
/// `issues/2026-10-10-a-file-the-session-creates-is-made-by-an-open-the-program-does-not-hold.md`).
#[test]
fn a_file_the_daemons_open_creates_is_left_to_that_open() {
    let s = Session::new();
    for (name, flags) in [
        ("excl.txt", O_WRONLY | O_CREAT | O_EXCL),
        ("openif.txt", O_WRONLY | O_CREAT),
    ] {
        let path = s.ws(name);
        let target = s
            .core
            .fd_open_windows_resolve_target_for_open(4242, &path, flags, 0)
            .expect("resolve a create");
        assert_eq!(target.created, Some(true), "{name}: the open makes it");
        assert!(target.create_pending, "{name}: left to the caller's open");
        assert!(!target.path.exists(), "{name}: the copy is not made yet");
        assert!(
            listed(&s, s.ws.path()).contains_key(name),
            "{name}: the name is the branch's at once"
        );
        // The daemon's open makes it.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target.path)
            .expect("the caller's open makes the copy");
        file.write_all(b"new!").expect("write");
        drop(file);
        assert_eq!(
            s.core.interposed_object_metadata(&s.pid, &path),
            Some(opened(&target.path)),
            "{name}: reported as its copy"
        );
        // An open of the object it now is finds it.
        let again = s
            .core
            .fd_open_windows_resolve_target_for_open(4242, &path, flags & !O_EXCL, 0)
            .expect("resolve the existing file");
        assert_eq!(
            (again.created, again.create_pending),
            (Some(false), false),
            "{name}: an existing object is not created again"
        );
        assert!(!path.exists(), "{name}: the branch's, not the host's");
    }
    // An exclusive create of a name the branch has fails, as on the host.
    assert!(
        s.core
            .fd_open_windows_resolve_target_for_open(
                4242,
                &s.ws("excl.txt"),
                O_WRONLY | O_CREAT | O_EXCL,
                0
            )
            .is_err()
    );
    // A directory is made by the resolver.
    let dir = s.ws("newdir");
    let target = s
        .core
        .fd_open_windows_resolve_target_for_open(
            4242,
            &dir,
            crate::platform::O_DIRECTORY | O_CREAT | O_EXCL,
            0,
        )
        .expect("resolve a directory create");
    assert!(!target.create_pending, "a directory is made here");
    assert!(target.path.is_dir(), "the directory's copy is made");
    // A host file is copied up, not created.
    let host = s.ws("tfile.txt");
    let target = s
        .core
        .fd_open_windows_resolve_target_for_open(4242, &host, O_WRONLY | O_CREAT, 0)
        .expect("resolve a host file");
    assert_eq!(
        (target.created, target.create_pending),
        (Some(false), false)
    );
    assert!(target.path.is_file(), "the host file's copy is made");
}
