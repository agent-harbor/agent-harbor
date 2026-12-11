// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Containment of the paths a request names (security audit of the root
//! snapshots daemon: any peer got local root with one request).
//!
//! - `MountAgentHarborFsFuse { mount_point: /etc }` made the daemon
//!   `create_dir_all` the mount point and chown it to the caller, following
//!   symlinks.
//! - `MountAgentHarborFsInterposeWithHints { socket_path: /etc/shadow }` made
//!   it unlink `/etc/shadow` and chown and chmod `/etc` to the caller, 0770.
//!
//! Every such path must now lie under the caller's per-user root
//! `<base>/<uid>/`, resolved without following symlinks, and is refused
//! otherwise before anything is created, chowned, chmodded or unlinked.
//!
//! These tests drive the request handler (`DaemonState::process_request`) with
//! a temporary directory standing in for `/`: `<temp>/etc` for `/etc`, and
//! `<temp>/run/agentharborfsd` for the base of the per-user roots
//! (`AGENTHARBORFSD_USER_ROOT`). Nothing outside the temporary directory is
//! touched. They run in a binary of their own because they set the daemon's
//! environment (helper binaries, runtime directories), which the unit tests
//! of the managers set too.
//!
//! The refusal checks compile against the daemon before the fix (the
//! regression run on unfixed code): they recognise the refusal by its words
//! and look at the stand-ins, not at any new API.

#![cfg(unix)]

use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use ah_fs_snapshots_daemon::server::{ActiveSessions, DaemonState, PeerCred};
use ah_fs_snapshots_daemon::types::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsInterposeMountHints,
    AgentHarborFsInterposeMountRequest, AgentHarborFsMaterializationMode,
    AgentHarborFsRamDiskBackstore, Request, Response,
};

/// Serializes the tests here: they set process-wide environment variables.
static ENV_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// The uid and gid a request runs as: another user's when the tests run as
/// root (so a chown to it shows), else the tests' own (a non-root peer may
/// name only itself).
fn requester() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions.
    let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if euid == 0 {
        (4242, 4242)
    } else {
        (euid, egid)
    }
}

fn log_path(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// Owner, group and mode of a path (not following a symlink).
type Stat = (u32, u32, u32);

/// The stand-ins as they are: the stat of `/etc` and `/etc/shadow`, and
/// what `/etc` holds.
type Snapshot = (Option<Stat>, Option<Stat>, Vec<String>);

/// Owner, group and mode of `path` (not following a symlink), or `None`.
fn stat(path: &Path) -> Option<Stat> {
    std::fs::symlink_metadata(path).ok().map(|m| (m.uid(), m.gid(), m.mode()))
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write stub");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
}

/// Restores an environment variable when dropped.
struct ScopedEnv {
    key: &'static str,
    old: Option<std::ffi::OsString>,
}

impl ScopedEnv {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let old = std::env::var_os(key);
        // SAFETY (edition 2024 would require it): the tests here hold
        // ENV_LOCK, and nothing else in this binary reads the environment.
        std::env::set_var(key, value);
        Self { key, old }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        match self.old.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// A temporary `/`: `etc/` with `etc/shadow`, the base of the per-user
/// roots, stub helpers, and the daemon environment pointing at them.
struct Root {
    temp: tempfile::TempDir,
    etc: PathBuf,
    shadow: PathBuf,
    base: PathBuf,
    _env: Vec<ScopedEnv>,
}

impl Root {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temp root");
        let open = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(temp.path(), open.clone()).unwrap();
        let etc = temp.path().join("etc");
        std::fs::create_dir(&etc).unwrap();
        std::fs::set_permissions(&etc, open.clone()).unwrap();
        let shadow = etc.join("shadow");
        std::fs::write(&shadow, b"root:*:0:0:::::\n").unwrap();
        std::fs::set_permissions(&shadow, std::fs::Permissions::from_mode(0o640)).unwrap();
        let base = temp.path().join("run/agentharborfsd");
        std::fs::create_dir_all(&base).unwrap();
        for dir in [temp.path().join("run"), base.clone()] {
            std::fs::set_permissions(&dir, open.clone()).unwrap();
        }
        let stubs = temp.path().join("stubs");
        std::fs::create_dir(&stubs).unwrap();
        std::fs::set_permissions(&stubs, open.clone()).unwrap();
        // A FUSE host that is ready once it made its control file, and an
        // interpose daemon that is ready once its socket path exists.
        let fuse_host = stubs.join("agentharborfs-fuse-host");
        write_script(
            &fuse_host,
            "#!/usr/bin/env bash\nset -eu\nmp=\"${@: -1}\"\nmkdir -p \"$mp/.agentharborfs\"\n\
             touch \"$mp/.agentharborfs/control\"\n\
             trap 'rm -f \"$mp/.agentharborfs/control\"; exit 0' TERM INT\n\
             while true; do sleep 1; done\n",
        );
        let interpose = stubs.join("agentharborfs-daemon");
        write_script(
            &interpose,
            "#!/usr/bin/env bash\nset -eu\nsock=\"$1\"\ntouch \"$sock\"\n\
             trap 'rm -f \"$sock\"; exit 0' TERM INT\nwhile true; do sleep 1; done\n",
        );
        let fuse_runtime = temp.path().join("fuse-runtime");
        let env = vec![
            ScopedEnv::set("AGENTHARBORFSD_USER_ROOT", &base),
            ScopedEnv::set("AGENTHARBORFS_FUSE_HOST_BIN", &fuse_host),
            ScopedEnv::set("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &interpose),
            ScopedEnv::set("AGENTHARBORFS_FUSE_RUNTIME_DIR", &fuse_runtime),
        ];
        Self {
            temp,
            etc,
            shadow,
            base,
            _env: env,
        }
    }

    fn user_root(&self, uid: u32) -> PathBuf {
        self.base.join(uid.to_string())
    }

    /// The stand-ins as they are: `/etc`, `/etc/shadow` and what `/etc` holds.
    fn snapshot(&self) -> Snapshot {
        (stat(&self.etc), stat(&self.shadow), listing(&self.etc))
    }

    fn state(&self) -> DaemonState {
        DaemonState::new_with_options(
            "info".to_string(),
            false,
            self.temp.path().join("logs"),
            Vec::new(),
            Vec::new(),
            false,
        )
    }
}

fn fuse_request(mount_point: &Path, uid: u32, gid: u32) -> Request {
    Request::MountAgentHarborFsFuse(AgentHarborFsFuseMountRequest {
        mount_point: mount_point.to_string_lossy().into_owned().into_bytes(),
        uid,
        gid,
        allow_other: false,
        allow_root: true,
        auto_unmount: false,
        writeback_cache: false,
        // Short: on unfixed code the stub never satisfies a request that
        // should have been refused, and the readiness wait is what returns.
        mount_timeout_ms: 1_500,
        backstore: AgentHarborFsFuseBackstore::InMemory(Vec::new()),
        materialization_mode: AgentHarborFsMaterializationMode::default(),
    })
}

fn interpose_request(
    repo: &Path,
    socket: &Path,
    runtime: Option<&Path>,
    uid: u32,
    gid: u32,
) -> Request {
    Request::MountAgentHarborFsInterposeWithHints((
        AgentHarborFsInterposeMountRequest {
            repo_root: repo.to_string_lossy().into_owned().into_bytes(),
            uid,
            gid,
            mount_timeout_ms: 1_500,
        },
        AgentHarborFsInterposeMountHints {
            socket_path: socket.to_string_lossy().into_owned().into_bytes(),
            runtime_dir: runtime
                .map(|dir| dir.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default(),
        },
    ))
}

async fn send(state: &DaemonState, request: Request, uid: u32, gid: u32) -> Response {
    state
        .process_request(
            request,
            "contain-test".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            Some(PeerCred::new(uid, gid)),
        )
        .await
}

fn refusal_text(response: &Response) -> Option<String> {
    match response {
        Response::Error(message) => Some(String::from_utf8_lossy(message).into_owned()),
        _ => None,
    }
}

/// Assert `response` is a containment refusal (the per-user root named in
/// its words) and that the stand-ins are as they were.
fn assert_refused_untouched(
    what: &str,
    response: &Response,
    root: &Root,
    before: &Snapshot,
    log: &Path,
) {
    let after = root.snapshot();
    let text = refusal_text(response);
    std::fs::write(
        log,
        format!(
            "{what}\nresponse: {text:?} ({response:?})\nbefore: {before:?}\nafter: {after:?}\n\
             shadow now: {:?}\n",
            std::fs::read(&root.shadow)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        ),
    )
    .unwrap();
    assert_eq!(
        &after,
        before,
        "{what}: the stand-in /etc or /etc/shadow changed; log {}",
        log.display()
    );
    assert!(
        text.as_deref()
            .is_some_and(|t| t.contains("refused") && t.contains("per-user root")),
        "{what}: expected a containment refusal, got {:?} ({response:?}); log {}",
        text,
        log.display()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_fuse_mount_point_outside_the_user_root_is_refused() {
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    let log = log_path("contain_fuse_mount_point_outside_the_user_root_is_refused");

    let before = root.snapshot();
    let response = send(&state, fuse_request(&root.etc, uid, gid), uid, gid).await;
    assert_refused_untouched("mount point /etc", &response, &root, &before, &log);

    let fresh = root.etc.join("agentharborfs-mnt");
    let response = send(&state, fuse_request(&fresh, uid, gid), uid, gid).await;
    assert_refused_untouched(
        "mount point /etc/agentharborfs-mnt",
        &response,
        &root,
        &before,
        &log,
    );
    assert!(!fresh.exists(), "a refused mount point must not be created");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_interpose_socket_outside_the_user_root_is_refused() {
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    let log = log_path("contain_interpose_socket_outside_the_user_root_is_refused");
    let repo = root.temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let before = root.snapshot();
    let response = send(
        &state,
        interpose_request(&repo, &root.shadow, None, uid, gid),
        uid,
        gid,
    )
    .await;
    assert_refused_untouched("socket /etc/shadow", &response, &root, &before, &log);
    assert!(root.shadow.exists(), "/etc/shadow must not be unlinked");

    // A runtime directory hint outside the root is refused the same way.
    let response = send(
        &state,
        interpose_request(
            &repo,
            &root.user_root(uid).join("rt/agentharborfs.sock"),
            Some(&root.etc),
            uid,
            gid,
        ),
        uid,
        gid,
    )
    .await;
    assert_refused_untouched("runtime dir /etc", &response, &root, &before, &log);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_symlink_inside_the_user_root_is_refused() {
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    let log = log_path("contain_symlink_inside_the_user_root_is_refused");
    let repo = root.temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    // The per-user root as the daemon keeps it, a directory the caller owns
    // in it, and the caller's link from there to the stand-in /etc. (A link
    // directly in the per-user root stands for one left by older daemons.)
    let user_root = root.user_root(uid);
    std::fs::create_dir(&user_root).unwrap();
    std::fs::set_permissions(&user_root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let own = user_root.join("own");
    std::fs::create_dir(&own).unwrap();
    std::os::unix::fs::chown(&own, Some(uid), Some(gid)).unwrap();
    symlink(&root.etc, own.join("link")).unwrap();
    symlink(&root.etc, user_root.join("link")).unwrap();

    let before = root.snapshot();
    for mount_point in [
        own.join("link"),
        user_root.join("link"),
        user_root.join("link/mnt"),
    ] {
        let response = send(&state, fuse_request(&mount_point, uid, gid), uid, gid).await;
        assert_refused_untouched(
            &format!("mount point {}", mount_point.display()),
            &response,
            &root,
            &before,
            &log,
        );
    }
    for socket in [own.join("link/shadow"), user_root.join("link/shadow")] {
        let response = send(
            &state,
            interpose_request(&repo, &socket, None, uid, gid),
            uid,
            gid,
        )
        .await;
        assert_refused_untouched(
            &format!("socket {}", socket.display()),
            &response,
            &root,
            &before,
            &log,
        );
    }
    assert!(
        root.shadow.exists(),
        "/etc/shadow must not be unlinked through a link"
    );
}

/// The control: paths under the caller's per-user root are served. The
/// mount point and the runtime directory are made and given to the caller;
/// the directories above them stay the daemon's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_valid_paths_under_the_user_root_are_served() {
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    // SAFETY: geteuid has no preconditions.
    let daemon_uid = unsafe { libc::geteuid() };
    let log = log_path("contain_valid_paths_under_the_user_root_are_served");
    let repo = root.temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let user_root = root.user_root(uid);

    let mount_point = user_root.join("sessions/fuse-mnt");
    let fuse = send(&state, fuse_request(&mount_point, uid, gid), uid, gid).await;
    let fuse_meta = std::fs::metadata(&mount_point)
        .ok()
        .map(|m| (m.uid(), m.gid(), m.mode() & 0o777));
    let sessions_meta = stat(&user_root.join("sessions")).map(|(u, _, m)| (u, m & 0o777));
    let unmounted = send(
        &state,
        Request::UnmountAgentHarborFsFuse(mount_point.to_string_lossy().into_owned().into_bytes()),
        uid,
        gid,
    )
    .await;

    let socket = user_root.join("sessions/interpose/agentharborfs.sock");
    let interpose = send(
        &state,
        interpose_request(&repo, &socket, None, uid, gid),
        uid,
        gid,
    )
    .await;
    let runtime_meta = std::fs::metadata(socket.parent().unwrap())
        .ok()
        .map(|m| (m.uid(), m.gid(), m.mode() & 0o777));
    let interpose_unmounted = send(
        &state,
        Request::UnmountAgentHarborFsInterpose(socket.to_string_lossy().into_owned().into_bytes()),
        uid,
        gid,
    )
    .await;
    std::fs::write(
        &log,
        format!(
            "fuse: {fuse:?}\nmount point: {fuse_meta:?}\nsessions: {sessions_meta:?}\n\
             fuse unmount: {unmounted:?}\ninterpose: {interpose:?}\nruntime: {runtime_meta:?}\n\
             interpose unmount: {interpose_unmounted:?}\n"
        ),
    )
    .unwrap();

    assert!(
        matches!(fuse, Response::AgentHarborFsFuseStatus(_)),
        "a mount point under the per-user root is served: {fuse:?}; log {}",
        log.display()
    );
    assert_eq!(
        fuse_meta,
        Some((uid, gid, 0o755)),
        "the mount point is the caller's"
    );
    assert_eq!(
        sessions_meta,
        Some((daemon_uid, 0o755)),
        "a directory above it stays the daemon's"
    );
    assert!(
        matches!(interpose, Response::AgentHarborFsInterposeStatus(_)),
        "a socket under the per-user root is served: {interpose:?}; log {}",
        log.display()
    );
    assert_eq!(
        runtime_meta,
        Some((uid, gid, 0o770)),
        "the runtime directory is the caller's"
    );
}

/// audit-mgr #565: the root of a `HostFs` backstore is not the daemon's to
/// make. Only the mount point was contained, and the daemon then ran
/// `create_dir_all` as root on whatever root the request named, so any peer
/// had root make 0755 directories anywhere (here under the stand-in `/etc`).
/// The host, run as the requester, makes its store itself. Whatever the
/// response, `/etc` is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_fuse_hostfs_root_is_not_created_by_the_daemon() {
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    let log = log_path("contain_fuse_hostfs_root_is_not_created_by_the_daemon");
    let store = root.etc.join("deep/new");
    let mount_point = root.user_root(uid).join("hostfs-mnt");
    let mut request = fuse_request(&mount_point, uid, gid);
    if let Request::MountAgentHarborFsFuse(mount) = &mut request {
        mount.backstore = AgentHarborFsFuseBackstore::HostFs(
            ah_fs_snapshots_daemon::types::AgentHarborFsHostFsBackstore {
                root: store.to_string_lossy().into_owned().into_bytes(),
                prefer_native_snapshots: false,
            },
        );
    }

    let before = root.snapshot();
    let response = send(&state, request, uid, gid).await;
    let after = root.snapshot();
    let unmounted = send(
        &state,
        Request::UnmountAgentHarborFsFuse(mount_point.to_string_lossy().into_owned().into_bytes()),
        uid,
        gid,
    )
    .await;
    let after_unmount = root.snapshot();
    std::fs::write(
        &log,
        format!(
            "response: {response:?}\nunmount: {unmounted:?}\nbefore: {before:?}\n\
             after: {after:?}\nafter unmount: {after_unmount:?}\n"
        ),
    )
    .unwrap();

    assert!(
        !root.etc.join("deep").exists(),
        "the daemon made the requested HostFs root under /etc; log {}",
        log.display()
    );
    assert_eq!(
        (&after, &after_unmount),
        (&before, &before),
        "the stand-in /etc changed; log {}",
        log.display()
    );
}

/// Mount points under `dir` now (field 5 of `/proc/self/mountinfo`; empty
/// where there is no such file).
fn mounts_under(dir: &Path) -> Vec<String> {
    let prefix = dir.to_string_lossy().into_owned();
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .filter(|mount_point| mount_point.starts_with(&prefix))
        .map(str::to_string)
        .collect()
}

/// What a caller who owned the FUSE runtime directory could swap in it.
#[derive(Clone, Copy, Debug)]
enum Swap {
    /// The directory itself, for a symlink to the root-owned `/etc`.
    Directory,
    /// Nothing: the directory is the caller's own, as the daemon used to
    /// chown it to its last requester.
    CallersDirectory,
    /// The entry of this name, for a symlink to `/etc/shadow` (to `/etc`
    /// for the tmpfs directory). `true` when its write is one the mount
    /// cannot go on without, so the request itself is refused.
    Entry(&'static str, bool),
}

/// The FUSE runtime directory is the daemon's alone. A root daemon writes
/// the host's config, mount point record, status, PID and log files there
/// and mounts a RamDisk's tmpfs in it; it used to chown the directory to the
/// requester first and then do all of that by path, following symlinks, so
/// the requester could swap the directory or an entry in it for a symlink
/// to a root-owned target between those steps and have root write or mount
/// there (the landing review's pre-existing HIGH). Now the directory must
/// be the daemon's and is used only through a descriptor opened without
/// following a symlink, each file is written `O_NOFOLLOW` and checked, and
/// the tmpfs directory is made and checked beneath it. Each swap such a
/// requester could have left is refused or ignored with nothing outside
/// written or mounted; and while a mount is served the requester cannot
/// swap anything, since the directory is not theirs to write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_fuse_runtime_dir_swapped_for_a_symlink_is_refused() {
    use std::os::unix::process::CommandExt;
    let _lock = ENV_LOCK.lock().await;
    let (uid, gid) = requester();
    // SAFETY: geteuid has no preconditions.
    let daemon_uid = unsafe { libc::geteuid() };
    let log = log_path("contain_fuse_runtime_dir_swapped_for_a_symlink_is_refused");
    let mut report = String::new();
    let mut failures = Vec::new();

    let mut cases = vec![
        ("the runtime directory is a symlink", Swap::Directory, false),
        (
            "the mount point record is a symlink",
            Swap::Entry("mountpoint", true),
            false,
        ),
        (
            "the host config is a symlink",
            Swap::Entry("fs-config.json", true),
            false,
        ),
        (
            "the host log is a symlink",
            Swap::Entry("agentharborfs-fuse-host.log", true),
            false,
        ),
        (
            "the status file is a symlink",
            Swap::Entry("status.json", false),
            false,
        ),
        (
            "the PID file is a symlink",
            Swap::Entry("agentharborfs-fuse-host.pid", false),
            false,
        ),
    ];
    if uid != daemon_uid {
        // Only a daemon serving another user can meet a directory of the
        // requester's; a tmpfs needs root.
        cases.push((
            "the runtime directory is the requester's",
            Swap::CallersDirectory,
            false,
        ));
        if cfg!(target_os = "linux") {
            cases.push((
                "the tmpfs directory is a symlink",
                Swap::Entry("tmpfs-backstore", true),
                true,
            ));
        }
    }

    for (what, swap, ram_disk) in cases {
        let root = Root::new();
        let runtime = root.temp.path().join("fuse-runtime");
        match swap {
            Swap::Directory => symlink(&root.etc, &runtime).unwrap(),
            Swap::CallersDirectory => {
                std::fs::create_dir(&runtime).unwrap();
                std::os::unix::fs::chown(&runtime, Some(uid), Some(gid)).unwrap();
            }
            Swap::Entry(name, _) => {
                std::fs::create_dir(&runtime).unwrap();
                std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
                let target = if name == "tmpfs-backstore" {
                    &root.etc
                } else {
                    &root.shadow
                };
                symlink(target, runtime.join(name)).unwrap();
            }
        }
        let state = root.state();
        let mount_point = root.user_root(uid).join("mnt");
        let mut request = fuse_request(&mount_point, uid, gid);
        if ram_disk {
            if let Request::MountAgentHarborFsFuse(mount) = &mut request {
                mount.backstore =
                    AgentHarborFsFuseBackstore::RamDisk(AgentHarborFsRamDiskBackstore {
                        size_mb: 8,
                    });
            }
        }
        let before = (root.snapshot(), std::fs::read(&root.shadow).ok());
        let mounts_before = mounts_under(root.temp.path());
        let response = send(&state, request, uid, gid).await;
        let after = (root.snapshot(), std::fs::read(&root.shadow).ok());
        let mounts_after = mounts_under(root.temp.path());
        let unmounted = send(
            &state,
            Request::UnmountAgentHarborFsFuse(
                mount_point.to_string_lossy().into_owned().into_bytes(),
            ),
            uid,
            gid,
        )
        .await;
        let text = refusal_text(&response);
        report.push_str(&format!(
            "== {what} ({swap:?}, ram disk {ram_disk})\nresponse: {text:?} ({response:?})\n\
             before: {before:?}\nafter: {after:?}\nmounts before: {mounts_before:?}\n\
             mounts after: {mounts_after:?}\nunmount: {unmounted:?}\n"
        ));
        if after != before {
            failures.push(format!("{what}: /etc or /etc/shadow changed"));
        }
        if mounts_after.iter().any(|m| !m.starts_with(&*mount_point.to_string_lossy())) {
            failures.push(format!(
                "{what}: something was mounted outside the mount point"
            ));
        }
        // The directory is refused by name; a planted entry the mount needs
        // fails the request; one it can do without (status, PID) is only
        // never followed.
        let refused = match swap {
            Swap::Directory | Swap::CallersDirectory => {
                text.as_deref().is_some_and(|t| t.contains("refused"))
            }
            Swap::Entry(_, true) => text.is_some(),
            Swap::Entry(_, false) => true,
        };
        if !refused {
            failures.push(format!("{what}: the mount was not refused"));
        }
    }

    // Between the supervisor's steps: while a mount is served, the requester
    // can swap nothing in the runtime directory, which is not theirs.
    if uid != daemon_uid {
        let root = Root::new();
        let runtime = root.temp.path().join("fuse-runtime");
        let state = root.state();
        let mount_point = root.user_root(uid).join("mnt");
        let response = send(&state, fuse_request(&mount_point, uid, gid), uid, gid).await;
        let attempts = [
            format!(
                "ln -sfn '{}' '{}/fs-config.json'",
                root.shadow.display(),
                runtime.display()
            ),
            format!(
                "ln -sfn '{}' '{}/status.json'",
                root.shadow.display(),
                runtime.display()
            ),
            format!(
                "ln -sfn '{}' '{}/tmpfs-backstore'",
                root.etc.display(),
                runtime.display()
            ),
            format!("mv '{}' '{}.moved'", runtime.display(), runtime.display()),
        ];
        let mut swapped = Vec::new();
        for attempt in &attempts {
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{attempt} 2>/dev/null"))
                .uid(uid)
                .gid(gid)
                .status()
                .expect("run a swap as the requester");
            if status.success() {
                swapped.push(attempt.clone());
            }
        }
        let runtime_owner = stat(&runtime).map(|(u, _, m)| (u, m & 0o777));
        let unmounted = send(
            &state,
            Request::UnmountAgentHarborFsFuse(
                mount_point.to_string_lossy().into_owned().into_bytes(),
            ),
            uid,
            gid,
        )
        .await;
        report.push_str(&format!(
            "== a served mount\nresponse: {response:?}\nruntime directory: {runtime_owner:?}\n\
             swaps that succeeded: {swapped:?}\nunmount: {unmounted:?}\n"
        ));
        if !matches!(response, Response::AgentHarborFsFuseStatus(_)) {
            failures.push(format!("a valid mount was not served: {response:?}"));
        }
        if runtime_owner != Some((daemon_uid, 0o755)) {
            failures.push(format!(
                "the runtime directory is not the daemon's 0755: {runtime_owner:?}"
            ));
        }
        if !swapped.is_empty() {
            failures.push(format!("the requester swapped {swapped:?}"));
        }
    }

    std::fs::write(&log, format!("{report}\nfailures: {failures:?}\n")).unwrap();
    assert!(
        failures.is_empty(),
        "runtime-directory swaps were not contained: {failures:?}; log {}",
        log.display()
    );
}

/// audit-mgr #569: the daemon keeps its own FUSE runtime directory in the
/// per-user root (`<uid>/fuse-runtime`), and only the directories above a
/// requested path were checked. Those are the daemon's in either case, so
/// a mount point such as `<uid>/fuse-runtime/fs-config.json` was made inside
/// the daemon's directory as one of the caller's. Every path a request names
/// in it (or names it itself, in any ASCII case) is refused, and nothing is
/// made there; the control, a mount point elsewhere in the per-user root,
/// is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contain_caller_paths_never_land_in_the_daemons_runtime_dir() {
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    let log = log_path("contain_caller_paths_never_land_in_the_daemons_runtime_dir");
    let repo = root.temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let user_root = root.user_root(uid);
    let reserved = user_root.join("fuse-runtime");
    let is_containment_refusal = |response: &Response| {
        refusal_text(response).is_some_and(|t| t.contains("refused") && t.contains("per-user root"))
    };
    let mut report = String::new();
    let mut failures = Vec::new();

    for mount_point in [
        reserved.join("fs-config.json"),
        reserved.join("tmpfs-backstore"),
        reserved.clone(),
        user_root.join("FUSE-Runtime/mnt"),
    ] {
        let response = send(&state, fuse_request(&mount_point, uid, gid), uid, gid).await;
        let unmounted = send(
            &state,
            Request::UnmountAgentHarborFsFuse(
                mount_point.to_string_lossy().into_owned().into_bytes(),
            ),
            uid,
            gid,
        )
        .await;
        report.push_str(&format!(
            "mount point {}: {response:?}\nunmount: {unmounted:?}\n",
            mount_point.display()
        ));
        if !is_containment_refusal(&response) {
            failures.push(format!(
                "mount point {} was not refused",
                mount_point.display()
            ));
        }
    }
    for (socket, runtime) in [
        (reserved.join("agentharborfs.sock"), None),
        (
            user_root.join("rt/agentharborfs.sock"),
            Some(reserved.join("rt")),
        ),
    ] {
        let response = send(
            &state,
            interpose_request(&repo, &socket, runtime.as_deref(), uid, gid),
            uid,
            gid,
        )
        .await;
        let unmounted = send(
            &state,
            Request::UnmountAgentHarborFsInterpose(
                socket.to_string_lossy().into_owned().into_bytes(),
            ),
            uid,
            gid,
        )
        .await;
        report.push_str(&format!(
            "socket {} (runtime {runtime:?}): {response:?}\nunmount: {unmounted:?}\n",
            socket.display()
        ));
        if !is_containment_refusal(&response) {
            failures.push(format!(
                "interpose socket {} / runtime {runtime:?} was not refused",
                socket.display()
            ));
        }
    }
    let made = listing(&user_root);
    report.push_str(&format!("per-user root holds: {made:?}\n"));
    if made.iter().any(|name| name.eq_ignore_ascii_case("fuse-runtime")) {
        failures.push(format!(
            "something was made in the daemon's runtime directory: {made:?}"
        ));
    }

    // The control: a mount point elsewhere in the per-user root is served.
    let mount_point = user_root.join("sessions/mnt");
    let fuse = send(&state, fuse_request(&mount_point, uid, gid), uid, gid).await;
    let unmounted = send(
        &state,
        Request::UnmountAgentHarborFsFuse(mount_point.to_string_lossy().into_owned().into_bytes()),
        uid,
        gid,
    )
    .await;
    report.push_str(&format!("control: {fuse:?}\nunmount: {unmounted:?}\n"));
    if !matches!(fuse, Response::AgentHarborFsFuseStatus(_)) {
        failures.push(format!("a mount point outside it was not served: {fuse:?}"));
    }

    std::fs::write(&log, format!("{report}\nfailures: {failures:?}\n")).unwrap();
    assert!(
        failures.is_empty(),
        "caller paths reached the daemon's runtime directory: {failures:?}; log {}",
        log.display()
    );
}

/// Mount a tmpfs with `options` on `dir`, and say whether that worked.
#[cfg(target_os = "linux")]
fn mount_tmpfs(options: &str, dir: &Path) -> bool {
    std::process::Command::new("mount")
        .args(["-t", "tmpfs", "-o", options, "tmpfs"])
        .arg(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Unmount `dir`, and say whether that worked.
#[cfg(target_os = "linux")]
fn unmount(dir: &Path) -> bool {
    std::process::Command::new("umount")
        .arg(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Audit review (mount crossing, HIGH): a caller FUSE-mounted its own server
/// on a mount point the daemon gave it, had the server report that
/// directory as root's (mode 0755), and named a mount point below it; the
/// walk accepted the "daemon's" directory, and the host then mounted by a
/// path the caller's server resolved (a symlink to `/etc`). A tmpfs owned by
/// root stands in for that server here: a directory on another filesystem
/// than the per-user root is refused as an ancestor, and a caller's
/// directory that is already a mount point is neither chowned nor mounted
/// over. Needs root (it mounts tmpfs), so it is ignored by default and run
/// as root with `--ignored`; run that way without root, it fails.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs root: sudo -E cargo test -p ah-fs-snapshots-daemon --test path_containment -- --ignored contain_fuse_mount_point_across_a_mount_is_refused"]
async fn contain_fuse_mount_point_across_a_mount_is_refused() {
    // SAFETY: geteuid has no preconditions.
    assert_eq!(
        unsafe { libc::geteuid() },
        0,
        "contain_fuse_mount_point_across_a_mount_is_refused mounts tmpfs and needs root"
    );
    let _lock = ENV_LOCK.lock().await;
    let root = Root::new();
    let state = root.state();
    let (uid, gid) = requester();
    let log = log_path("contain_fuse_mount_point_across_a_mount_is_refused");
    let user_root = root.user_root(uid);
    let open = std::fs::Permissions::from_mode(0o755);
    // The caller's former mount point, now covered by "its" filesystem that
    // reports root's 0755 directory, as a daemon directory would be.
    let crossed = user_root.join("a");
    // A daemon directory, and in it a caller's directory with a mount on it.
    let leaf = user_root.join("sessions/leaf");
    let sessions = user_root.join("sessions");
    for dir in [&user_root, &crossed, &sessions, &leaf] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, open.clone()).unwrap();
    }
    std::os::unix::fs::chown(&leaf, Some(uid), Some(gid)).unwrap();
    let mounted_crossed = mount_tmpfs("mode=0755", &crossed);
    let mounted_leaf = mount_tmpfs(&format!("mode=0755,uid={uid},gid={gid}"), &leaf);

    let below = crossed.join("b");
    let through_mount = send(&state, fuse_request(&below, uid, gid), uid, gid).await;
    let below_made = below.exists();
    let on_mount = send(&state, fuse_request(&leaf, uid, gid), uid, gid).await;
    let host_ran = leaf.join(".agentharborfs").exists();
    let leaf_owner = stat(&leaf);
    for mount_point in [&below, &leaf] {
        let _ = send(
            &state,
            Request::UnmountAgentHarborFsFuse(
                mount_point.to_string_lossy().into_owned().into_bytes(),
            ),
            uid,
            gid,
        )
        .await;
    }
    let unmounted = [&leaf, &crossed].map(|dir| unmount(dir.as_path()));
    std::fs::write(
        &log,
        format!(
            "mounted: crossed {mounted_crossed}, leaf {mounted_leaf}\n\
             through the mount: {through_mount:?}\nmade below it: {below_made}\n\
             on the mount: {on_mount:?}\nhost ran: {host_ran}\nleaf: {leaf_owner:?}\n\
             unmounted: {unmounted:?}\n"
        ),
    )
    .unwrap();

    assert!(
        mounted_crossed && mounted_leaf,
        "the test's tmpfs mounts failed; log {}",
        log.display()
    );
    assert!(
        refusal_text(&through_mount)
            .is_some_and(|t| t.contains("refused") && t.contains("per-user root")),
        "a mount point below a directory on another filesystem must be refused: \
         {through_mount:?}; log {}",
        log.display()
    );
    assert!(
        !below_made,
        "nothing is made through the mount; log {}",
        log.display()
    );
    assert!(
        matches!(on_mount, Response::Error(_)) && !host_ran,
        "a caller's directory that is already a mount point is not mounted over: \
         {on_mount:?}; log {}",
        log.display()
    );
}
