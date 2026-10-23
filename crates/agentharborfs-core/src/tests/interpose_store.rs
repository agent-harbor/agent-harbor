// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An interposed open in a persistent core is served from the store, as a
//! FUSE passthrough open is (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`
//! § The interpose transport): the descriptor is onto the stream's blob, the
//! lower workspace and the backstore never receive the content, snapshots
//! and branches keep their own versions, and what was written is there
//! after the store is reopened. The real core over a real store and a real
//! lower directory; writes go through the forwarded descriptor with
//! `write(2)`, as the interposed process's would. No mocks.

use super::*;
use std::fs;
use std::os::fd::FromRawFd;
use std::path::PathBuf;

const PID_NUM: u32 = 4242;

struct Session {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    store: PathBuf,
}

impl Session {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::write(workspace.join("src/lib.rs"), b"lower").unwrap();
        let store = dir.path().join("store");
        Self {
            _dir: dir,
            workspace,
            store,
        }
    }

    fn open(&self) -> FsCore {
        self.open_with(false)
    }

    fn open_with(&self, enforce_posix_permissions: bool) -> FsCore {
        let config = FsConfig {
            security: crate::config::SecurityPolicy {
                enforce_posix_permissions,
                default_uid: unsafe { libc::getuid() },
                default_gid: unsafe { libc::getgid() },
                ..Default::default()
            },
            case_sensitivity: CaseSensitivity::Sensitive,
            backstore: BackstoreMode::Persistent {
                root: self.store.clone(),
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(self.workspace.clone()),
                ..Default::default()
            },
            interpose: InterposeConfig {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let core = FsCore::new(config).expect("open the persistent interpose core");
        core.register_process(PID_NUM, PID_NUM, unsafe { libc::getuid() }, unsafe {
            libc::getgid()
        });
        core
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.workspace.join(rel)
    }
}

fn fd_open(core: &FsCore, path: &Path, flags: i32) -> Result<fs::File, String> {
    core.fd_open(PID_NUM, path, flags as u32, 0o644)
        .map(|fd| unsafe { fs::File::from_raw_fd(fd as i32) })
}

fn write_through(core: &FsCore, path: &Path, flags: i32, data: &[u8]) {
    use std::io::Write;
    let mut file = fd_open(core, path, flags).expect("forwarded open");
    file.write_all(data).unwrap();
}

fn read_through(core: &FsCore, path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut file = fd_open(core, path, libc::O_RDONLY).expect("forwarded open");
    let mut out = Vec::new();
    file.read_to_end(&mut out).unwrap();
    out
}

/// No path-mirrored copy of a workspace file exists anywhere in the store.
fn assert_no_upper_copy(session: &Session, rel: &str) {
    for root in [session.store.clone(), session.store.join("upper")] {
        let mirrored = root.join(session.path(rel).strip_prefix("/").unwrap());
        assert!(
            !mirrored.exists(),
            "a path-mirrored copy exists: {}",
            mirrored.display()
        );
        let short = root.join(rel);
        assert!(
            !short.exists(),
            "a path-mirrored copy exists: {}",
            short.display()
        );
    }
}

#[test]
fn an_interposed_write_goes_to_the_store_not_the_workspace() {
    let session = Session::new();
    let core = session.open();
    let pid = PID::new(PID_NUM);
    let lib = session.path("src/lib.rs");

    write_through(
        &core,
        &lib,
        libc::O_WRONLY | libc::O_TRUNC,
        b"changed in the branch",
    );
    write_through(
        &core,
        &session.path("src/new.rs"),
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        b"created",
    );

    assert_eq!(read_through(&core, &lib), b"changed in the branch");
    assert_eq!(core.stat(&pid, &lib).unwrap().st_size, 21);
    assert_eq!(
        core.stat(&pid, &session.path("src/new.rs")).unwrap().st_size,
        7
    );
    assert_eq!(
        fs::read(&lib).unwrap(),
        b"lower",
        "the workspace was written"
    );
    assert!(
        !session.path("src/new.rs").exists(),
        "the workspace was written"
    );
    assert_no_upper_copy(&session, "src/lib.rs");
    assert_no_upper_copy(&session, "src/new.rs");

    // An exclusive create of an existing name fails; a directory is not
    // forwarded (the shim opens it on the branch view).
    let exists = fd_open(&core, &lib, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL);
    assert!(exists.unwrap_err().contains("exists"));
    let dir = fd_open(
        &core,
        &session.path("src"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    );
    assert!(dir.unwrap_err().contains("ForwardingUnavailable"));
}

#[test]
fn snapshots_and_branches_keep_their_versions_of_interposed_writes() {
    let session = Session::new();
    let core = session.open();
    let lib = session.path("src/lib.rs");

    write_through(&core, &lib, libc::O_WRONLY | libc::O_TRUNC, b"v1");
    let snap = core.snapshot_create(Some("v1")).unwrap();
    // The blob is shared with the snapshot now: a writable open clones it.
    write_through(&core, &lib, libc::O_WRONLY | libc::O_TRUNC, b"v2");
    let other = core.branch_create_from_snapshot(snap, None).unwrap();
    core.bind_process_to_branch_for_interpose_with_pid(other, PID_NUM).unwrap();
    assert_eq!(
        read_through(&core, &lib),
        b"v1",
        "the snapshot saw a later write"
    );
    write_through(&core, &lib, libc::O_WRONLY | libc::O_APPEND, b"+other");
    assert_eq!(read_through(&core, &lib), b"v1+other");
    core.unbind_process_for_interpose_with_pid(PID_NUM).unwrap();
    assert_eq!(
        read_through(&core, &lib),
        b"v2",
        "another branch saw the write"
    );
}

#[test]
fn interposed_writes_survive_reopening_the_store() {
    let session = Session::new();
    {
        let core = session.open();
        write_through(
            &core,
            &session.path("src/lib.rs"),
            libc::O_RDWR | libc::O_TRUNC,
            b"kept",
        );
        write_through(
            &core,
            &session.path("made.txt"),
            libc::O_WRONLY | libc::O_CREAT,
            b"made",
        );
        core.snapshot_create(Some("s")).unwrap();
    }
    let core = session.open();
    let pid = PID::new(PID_NUM);
    assert_eq!(read_through(&core, &session.path("src/lib.rs")), b"kept");
    assert_eq!(read_through(&core, &session.path("made.txt")), b"made");
    assert_eq!(
        core.stat(&pid, &session.path("made.txt")).unwrap().st_size,
        4
    );
    assert_eq!(core.snapshot_list().len(), 1);
    assert_eq!(fs::read(session.path("src/lib.rs")).unwrap(), b"lower");
}

/// The branch view serves a session's branch with VFS paths, also in the
/// blank branch with a path policy that a sandbox session gets: a process
/// the shim does not reach creates files there.
#[test]
fn the_branch_view_creates_in_a_session_branch() {
    let session = Session::new();
    let core = session.open_with(true);
    let policy = crate::config::PathPolicyConfig {
        workspace_roots: vec![session.workspace.clone()],
        ..Default::default()
    };
    let branch = core.branch_create_blank_with_policy(Some("session"), Some(policy)).unwrap();
    let pid = PID::new(PID_NUM);
    FsCore::with_vfs_paths(|| {
        let handle = core
            .create_in_branch(branch, &pid, Path::new("/probe"), &rw_create())
            .expect("create through the branch view");
        core.close(&pid, handle).unwrap();
        assert!(core.getattr_in_branch(branch, &pid, Path::new("/probe")).is_ok());
        assert!(core.getattr_in_branch(branch, &pid, Path::new("/src/lib.rs")).is_ok());
    });
}

/// Times set through the core stand after an interposed write: the core
/// reports a file's modification time from its blob when that is later (a
/// process may have written through its descriptor), so a time set into the
/// past must reach the blob too, and must not reach a snapshot that shares
/// it. Found by `interpose_end_to_end_metadata_operations` on a persistent
/// store: `utimes` after a write reported the write's time.
#[test]
fn times_set_after_an_interposed_write_stand_and_stay_out_of_snapshots() {
    use agentharborfs_proto::messages::TimespecData;
    let session = Session::new();
    let pid = PID::new(PID_NUM);
    let lib = session.path("src/lib.rs");
    let set = |core: &FsCore| {
        let at = TimespecData {
            tv_sec: 1_609_459_200,
            tv_nsec: 0,
        };
        let mt = TimespecData {
            tv_sec: 1_609_545_600,
            tv_nsec: 0,
        };
        core.utimensat(&pid, &lib, Some((at, mt)), 0).expect("utimensat");
    };
    {
        let core = session.open();
        write_through(&core, &lib, libc::O_WRONLY | libc::O_TRUNC, b"written");
        let written = core.stat(&pid, &lib).unwrap().st_mtime;
        assert!(written > 1_609_545_600);
        // The snapshot shares the blob the branch then sets times on.
        let snap = core.snapshot_create(Some("written")).unwrap();
        set(&core);
        assert_eq!(core.stat(&pid, &lib).unwrap().st_mtime, 1_609_545_600);
        assert_eq!(read_through(&core, &lib), b"written");

        let other = core.branch_create_from_snapshot(snap, None).unwrap();
        core.bind_process_to_branch_for_interpose_with_pid(other, PID_NUM).unwrap();
        assert_eq!(
            core.stat(&pid, &lib).unwrap().st_mtime,
            written,
            "the times reached the snapshot"
        );
        assert_eq!(read_through(&core, &lib), b"written");
        core.unbind_process_for_interpose_with_pid(PID_NUM).unwrap();

        // A write after the times were set is reported again.
        set(&core);
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_through(&core, &lib, libc::O_WRONLY | libc::O_APPEND, b"+more");
        assert!(core.stat(&pid, &lib).unwrap().st_mtime > 1_609_545_600);
        set(&core);
    }
    let core = session.open();
    assert_eq!(
        core.stat(&pid, &lib).unwrap().st_mtime,
        1_609_545_600,
        "the times were lost when the store was reopened"
    );
}
