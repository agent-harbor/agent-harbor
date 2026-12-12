// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production clients still mount once the root snapshots daemon contains
//! request paths.
//!
//! The daemon serves a FUSE mount point, an interpose runtime directory or an
//! interpose socket only strictly beneath the caller's per-user root
//! `<base>/<uid>/` (`ah_fs_snapshots_daemon::containment`). Every client used
//! to name paths under `$XDG_RUNTIME_DIR` (`agentharborfs-<hash>`,
//! `agentharborfs-interpose-sessions/...`), so on landing that rule every
//! on-demand FUSE mount and every interpose session was refused. The clients
//! now ask the daemon for the root (`ResolveUserRoot`) and place their paths
//! beneath it.
//!
//! These tests start a real `DaemonServer` on a temporary socket (the base of
//! the per-user roots under a temporary directory, `AGENTHARBORFSD_USER_ROOT`,
//! and stub helpers: a FUSE host that is ready once it made its control file,
//! an interpose daemon that is ready once its socket path exists), and drive
//! it with the functions `ah-fs-snapshots` itself uses to choose those paths
//! ([`on_demand_fuse_mount_point`], [`interpose_session_hints`]) over the real
//! client. The controls send the pre-containment paths and see them refused,
//! so the accepted paths are accepted for being under the root, not because
//! the daemon accepts anything. The FUSE request carries an in-memory
//! backstore instead of the provider's workspace overlay, so the daemon writes
//! no copy-up store outside the temporary directory; containment looks only
//! at the paths.

#![cfg(target_os = "linux")]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_fs_snapshots::{interpose_session_hints, on_demand_fuse_mount_point};
use ah_fs_snapshots_daemon::client::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
    AgentHarborFsInterposeMountHints, AgentHarborFsInterposeMountRequest,
    AgentHarborFsMaterializationMode, DaemonClient, DaemonError,
};
use ah_fs_snapshots_daemon::server::{DaemonServer, DaemonState};

/// Serializes the tests here: they set process-wide environment variables.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn ids() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions and cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

fn log_path(test: &str) -> PathBuf {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-fs-snapshots");
    std::fs::create_dir_all(&dir).expect("log dir");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    dir.join(format!("{test}-{}-{nanos}.log", std::process::id()))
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
        std::env::set_var(key, value);
        Self { key, old }
    }

    fn remove(key: &'static str) -> Self {
        let old = std::env::var_os(key);
        std::env::remove_var(key);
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

/// A real daemon on a temporary socket, its per-user roots under a temporary
/// base, and stub helpers.
struct World {
    // Dropped first: shuts the server and its supervisors down.
    runtime: Option<tokio::runtime::Runtime>,
    client: DaemonClient,
    base: PathBuf,
    workspace: PathBuf,
    _temp: tempfile::TempDir,
    _env: Vec<ScopedEnv>,
}

impl World {
    fn new() -> Self {
        // A short root: an interpose socket goes four levels below the base
        // and must fit a Unix socket path (`unix(7)`).
        let temp = tempfile::Builder::new().prefix("ahc-").tempdir_in("/tmp").expect("temp root");
        let open = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(temp.path(), open.clone()).unwrap();
        let base = temp.path().join("r");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, open.clone()).unwrap();
        let workspace = temp.path().join("ws");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::set_permissions(&workspace, open.clone()).unwrap();
        let stubs = temp.path().join("stubs");
        std::fs::create_dir(&stubs).unwrap();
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
        // The daemon reads its base when its state is made, and the helpers
        // and runtime directory when it mounts.
        let env = vec![
            ScopedEnv::set("AGENTHARBORFSD_USER_ROOT", &base),
            ScopedEnv::set("AGENTHARBORFS_FUSE_HOST_BIN", &fuse_host),
            ScopedEnv::set("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &interpose),
            ScopedEnv::set(
                "AGENTHARBORFS_FUSE_RUNTIME_DIR",
                temp.path().join("fuse-runtime"),
            ),
            ScopedEnv::remove("AGENTHARBORFS_FUSE_MOUNT_POINT"),
            ScopedEnv::remove("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR"),
        ];

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("daemon runtime");
        let socket = temp.path().join("daemon.sock");
        let state = Arc::new(DaemonState::new_with_options(
            "info".to_string(),
            false,
            temp.path().join("logs"),
            Vec::new(),
            Vec::new(),
            false,
        ));
        let mut server = {
            let _entered = runtime.enter();
            DaemonServer::new(socket.clone(), state).expect("daemon server")
        };
        runtime.spawn(async move {
            let _ = server.run().await;
        });
        let client =
            DaemonClient::with_socket_path(&socket).with_io_timeout(Duration::from_secs(20));
        for _ in 0..250 {
            if client.ping().is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        client.ping().expect("the daemon answers");
        Self {
            runtime: Some(runtime),
            client,
            base,
            workspace,
            _temp: temp,
            _env: env,
        }
    }

    fn fuse_request(
        &self,
        mount_point: &Path,
        uid: u32,
        gid: u32,
    ) -> AgentHarborFsFuseMountRequest {
        AgentHarborFsFuseMountRequest {
            mount_point: mount_point.to_string_lossy().into_owned().into_bytes(),
            uid,
            gid,
            allow_other: false,
            // The stub host makes a control file, not a real FUSE mount. For a
            // non-root uid without `allow_root` the supervisor counts a host
            // ready only once the mount point appears in mountinfo
            // (`fuse_manager::wait_for_control`), which a stub never does;
            // with `allow_root` the control file is the readiness signal, as
            // in `path_containment.rs`. Containment looks only at the path.
            allow_root: true,
            auto_unmount: false,
            writeback_cache: false,
            mount_timeout_ms: 10_000,
            backstore: AgentHarborFsFuseBackstore::InMemory(Vec::new()),
            materialization_mode: AgentHarborFsMaterializationMode::lazy(),
        }
    }

    fn interpose_request(&self, uid: u32, gid: u32) -> AgentHarborFsInterposeMountRequest {
        AgentHarborFsInterposeMountRequest {
            repo_root: self.workspace.to_string_lossy().into_owned().into_bytes(),
            uid,
            gid,
            mount_timeout_ms: 10_000,
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.client.unmount_agentharborfs_fuse(b"");
        let _ = self.client.unmount_agentharborfs_interpose();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(5));
        }
    }
}

fn is_containment_refusal(result: &Result<impl std::fmt::Debug, DaemonError>) -> bool {
    matches!(result, Err(DaemonError::DaemonError(message))
        if message.contains("refused") && message.contains("per-user root"))
}

/// (a) `ResolveUserRoot` names `<base>/<uid>` and makes it the daemon's,
/// 0755, which the caller cannot write.
#[test]
fn contain_resolve_user_root_names_the_daemon_owned_root() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let world = World::new();
    let (uid, _) = ids();
    let log = log_path("contain_resolve_user_root_names_the_daemon_owned_root");

    let root = world.client.resolve_user_root();
    let meta = root
        .as_ref()
        .ok()
        .and_then(|root| std::fs::symlink_metadata(root).ok())
        .map(|m| (m.is_dir(), m.uid(), m.mode() & 0o777));
    std::fs::write(&log, format!("root: {root:?}\nmeta: {meta:?}\n")).unwrap();

    assert_eq!(
        root.as_ref().ok(),
        Some(&world.base.join(uid.to_string())),
        "the per-user root is <base>/<uid>; log {}",
        log.display()
    );
    // The test process is the daemon's user: the root is the daemon's.
    assert_eq!(
        meta,
        Some((true, uid, 0o755)),
        "the per-user root is a daemon-owned 0755 directory; log {}",
        log.display()
    );
}

/// (b) The mount point the provider chooses for an on-demand FUSE mount is
/// served; (c) the pre-containment `$XDG_RUNTIME_DIR/agentharborfs-<hash>` is
/// refused.
#[test]
fn contain_on_demand_fuse_mount_point_is_served_and_the_old_one_refused() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let world = World::new();
    let (uid, gid) = ids();
    let log = log_path("contain_on_demand_fuse_mount_point_is_served_and_the_old_one_refused");
    let user_root = world.base.join(uid.to_string());

    let mount_point = on_demand_fuse_mount_point(&world.client, &world.workspace, uid, gid);
    let served = mount_point.as_ref().ok().map(|mount_point| {
        world.client.mount_agentharborfs_fuse(world.fuse_request(mount_point, uid, gid))
    });
    let control = mount_point
        .as_ref()
        .ok()
        .map(|mount_point| mount_point.join(".agentharborfs/control").exists());
    let owner = mount_point
        .as_ref()
        .ok()
        .and_then(|mount_point| std::fs::metadata(mount_point).ok())
        .map(|m| m.uid());

    // The mount point the provider chose before `ResolveUserRoot`: beside the
    // default mount, under `$XDG_RUNTIME_DIR`.
    let default = ah_domain_types::get_default_mount_point();
    let canonical = std::fs::canonicalize(&world.workspace).unwrap();
    let old = default.parent().expect("the default mount has a parent").join(format!(
        "{}-{}",
        default.file_name().unwrap().to_string_lossy(),
        ah_domain_types::path_hash(&canonical)
    ));
    let old_existed = old.exists();
    let refused = world.client.mount_agentharborfs_fuse(world.fuse_request(&old, uid, gid));
    std::fs::write(
        &log,
        format!(
            "mount point: {mount_point:?}\nserved: {served:?}\ncontrol: {control:?}\n\
             owner: {owner:?}\nold: {}\nold refused: {refused:?}\n",
            old.display()
        ),
    )
    .unwrap();

    let mount_point = mount_point.expect("the provider resolves a mount point");
    assert_eq!(
        mount_point.parent(),
        Some(user_root.as_path()),
        "the mount point lies directly beneath the per-user root; log {}",
        log.display()
    );
    let status = served.expect("a mount was requested").unwrap_or_else(|error| {
        panic!(
            "the daemon refused the provider's mount point: {error}; log {}",
            log.display()
        )
    });
    assert_eq!(
        AgentHarborFsFuseState::from_code(status.state),
        AgentHarborFsFuseState::Running,
        "the host runs at the provider's mount point; log {}",
        log.display()
    );
    assert_eq!(
        control,
        Some(true),
        "the stub host made its control file there"
    );
    assert_eq!(
        owner,
        Some(uid),
        "the daemon gave the mount point to the caller"
    );

    assert!(
        is_containment_refusal(&refused),
        "the pre-containment mount point {} is refused for lying outside the per-user root: \
         {refused:?}; log {}",
        old.display(),
        log.display()
    );
    assert_eq!(
        old.exists(),
        old_existed,
        "a refused mount point is not created"
    );
}

/// (b) The socket and runtime directory the interpose harness chooses are
/// served; (c) the pre-containment
/// `$XDG_RUNTIME_DIR/agentharborfs-interpose-sessions/...` ones are refused.
#[test]
fn contain_interpose_session_hints_are_served_and_the_old_ones_refused() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let world = World::new();
    let (uid, gid) = ids();
    let log = log_path("contain_interpose_session_hints_are_served_and_the_old_ones_refused");
    let user_root = world.base.join(uid.to_string());

    let hints = interpose_session_hints(&world.client, uid, gid);
    let served = hints.as_ref().ok().and_then(Option::as_ref).map(|hints| {
        world.client.mount_agentharborfs_interpose_with_hints(
            world.interpose_request(uid, gid),
            hints.clone(),
        )
    });

    let runtime_base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    let old_runtime = runtime_base.join("agentharborfs-interpose-sessions").join(format!(
        "agentharborfs-driver-contain-{}",
        std::process::id()
    ));
    let old_hints = AgentHarborFsInterposeMountHints {
        socket_path: old_runtime
            .join("agentharborfs.sock")
            .to_string_lossy()
            .into_owned()
            .into_bytes(),
        runtime_dir: old_runtime.to_string_lossy().into_owned().into_bytes(),
    };
    let refused = world
        .client
        .mount_agentharborfs_interpose_with_hints(world.interpose_request(uid, gid), old_hints);
    std::fs::write(
        &log,
        format!(
            "hints: {hints:?}\nserved: {served:?}\nold runtime: {}\nold refused: {refused:?}\n",
            old_runtime.display()
        ),
    )
    .unwrap();

    let hints = hints
        .expect("the harness resolves its hints")
        .expect("a current daemon names a per-user root");
    let runtime = PathBuf::from(String::from_utf8(hints.runtime_dir.clone()).unwrap());
    let socket = PathBuf::from(String::from_utf8(hints.socket_path.clone()).unwrap());
    assert!(
        runtime.starts_with(&user_root)
            && runtime != user_root
            && socket.parent() == Some(&runtime),
        "the runtime directory lies beneath the per-user root and holds the socket; log {}",
        log.display()
    );
    let status = served.expect("a session was requested").unwrap_or_else(|error| {
        panic!(
            "the daemon refused the harness's hints: {error}; log {}",
            log.display()
        )
    });
    assert_eq!(
        AgentHarborFsFuseState::from_code(status.state),
        AgentHarborFsFuseState::Running,
        "the interpose daemon runs at the harness's socket; log {}",
        log.display()
    );
    assert_eq!(
        status.socket_path,
        hints.socket_path,
        "the session serves the socket the harness named; log {}",
        log.display()
    );
    let _ = world.client.unmount_agentharborfs_interpose_at(&socket);

    assert!(
        is_containment_refusal(&refused),
        "the pre-containment interpose hints under {} are refused for lying outside the \
         per-user root: {refused:?}; log {}",
        old_runtime.display(),
        log.display()
    );
    assert!(
        !old_runtime.exists(),
        "a refused runtime directory is not created"
    );
}

/// A daemon that predates `ResolveUserRoot` cannot decode it and drops the
/// connection; the clients keep the pre-containment paths for it, which such a
/// daemon (it predates containment too) serves.
#[test]
fn contain_an_older_daemon_keeps_the_pre_containment_paths() {
    use std::io::Read as _;
    let _lock = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let _no_override = ScopedEnv::remove("AGENTHARBORFS_FUSE_MOUNT_POINT");
    let (uid, gid) = ids();
    let log = log_path("contain_an_older_daemon_keeps_the_pre_containment_paths");
    let temp = tempfile::Builder::new().prefix("ahc-old-").tempdir_in("/tmp").unwrap();
    let socket = temp.path().join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind fake daemon");
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut length = [0_u8; 4];
            stream.read_exact(&mut length).expect("read request length");
            let mut body = vec![0_u8; u32::from_be_bytes(length) as usize];
            stream.read_exact(&mut body).expect("read request body");
            // An older daemon fails to decode the selector and closes.
        }
    });
    let client = DaemonClient::with_socket_path(&socket).with_io_timeout(Duration::from_secs(5));
    let workspace = temp.path();

    let mount_point = on_demand_fuse_mount_point(&client, workspace, uid, gid);
    let hints = interpose_session_hints(&client, uid, gid);
    server.join().expect("join fake daemon");
    std::fs::write(
        &log,
        format!("mount point: {mount_point:?}\nhints: {hints:?}\n"),
    )
    .unwrap();

    let default = ah_domain_types::get_default_mount_point();
    assert_eq!(
        mount_point.as_ref().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
        default.parent().map(Path::to_path_buf),
        "an older daemon gets the mount point beside the default mount; log {}",
        log.display()
    );
    assert!(
        matches!(hints, Ok(None)),
        "an older daemon gets no per-user-root hints (the harness keeps its own): {hints:?}; \
         log {}",
        log.display()
    );
}
