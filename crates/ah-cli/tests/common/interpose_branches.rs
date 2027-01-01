// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: AgentHarborFS **interpose** branches for `ah branch` tests
//! (WA3b F1, `specs/CLI/snapshot.md` § `ah branch exec`, "Branches isolated
//! by process interposition").
//!
//! An interpose branch is served by a long-lived AgentHarborFS daemon. In
//! production on Linux that daemon is started by the snapshots daemon's
//! interpose supervisor (`ah-fs-snapshots-daemon`); [`SnapshotsDaemon`]
//! starts this checkout's `ah-fs-snapshots-daemon` binary as a test-owned
//! process on a private socket, so `ah branch create --fs-snapshots
//! agentharborfs-interpose` takes exactly the production path (the
//! supervisor mounts the interpose session, the branch is handed to its
//! ledger obligation, `ah branch delete` reclaims it). No mocks: the real
//! `ah`, the real supervisor and `agentharborfs-daemon`, and the real shim.
//! The test kills only the daemon it started; the supervisor reaps the
//! `agentharborfs-daemon` it spawned.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// `target/<profile>/<name>`, beside the `ah` under test.
pub fn sibling_binary(name: &str) -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_ah"))
        .parent()
        .expect("ah has a target directory")
        .join(name)
}

/// A test-owned `ah-fs-snapshots-daemon` on a private socket.
pub struct SnapshotsDaemon {
    child: Child,
    socket: PathBuf,
    log: PathBuf,
    _dir: tempfile::TempDir,
    /// Holds the interpose runtime directory, beneath the daemon's per-user
    /// root; removed after the daemon has ended.
    runtime: tempfile::TempDir,
}

impl SnapshotsDaemon {
    /// Start the daemon and wait until its socket accepts connections.
    pub fn start(tag: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("wa3b-f1-{tag}-"))
            .tempdir()
            .expect("daemon directory");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                .expect("private daemon directory");
        }
        let socket = dir.path().join("ah-fs-snapshots-daemon.sock");
        let log = dir.path().join("ah-fs-snapshots-daemon.log");
        let binary = sibling_binary("ah-fs-snapshots-daemon");
        assert!(
            binary.exists(),
            "{} is not built (`cargo build -p ah-fs-snapshots-daemon`)",
            binary.display()
        );
        let out = std::fs::File::create(&log).expect("daemon log");
        let err = out.try_clone().expect("daemon log");
        let mut child = Command::new(&binary)
            .arg("--socket-path")
            .arg(&socket)
            .arg("--log-level")
            .arg("info")
            .arg("--log-dir")
            .arg(dir.path())
            .env(
                "AGENTHARBORFS_INTERPOSE_DAEMON_BIN",
                sibling_binary("agentharborfs-daemon"),
            )
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .expect("start ah-fs-snapshots-daemon");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                break;
            }
            if let Some(status) = child.try_wait().expect("poll the daemon") {
                panic!(
                    "ah-fs-snapshots-daemon exited ({status}) before listening; log: {}",
                    log.display()
                );
            }
            assert!(
                Instant::now() < deadline,
                "ah-fs-snapshots-daemon did not listen within 20 s; log: {}",
                log.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        // The daemon takes a runtime directory only beneath its per-user root
        // (`specs/Sandboxing/Privileged-Daemon.md`), and says where that is.
        let runtime = ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&socket)
            .resolve_user_root()
            .map_err(|error| error.to_string())
            .and_then(|root| {
                // A short name: a Unix socket path has about 100 bytes (`unix(7)`).
                tempfile::Builder::new()
                    .prefix("t-")
                    .tempdir_in(&root)
                    .map_err(|error| format!("{}: {error}", root.display()))
            })
            .unwrap_or_else(|error| {
                let _ = child.kill();
                let _ = child.wait();
                panic!("no runtime directory beneath the daemon's per-user root: {error}");
            });
        Self {
            child,
            socket,
            log,
            _dir: dir,
            runtime,
        }
    }

    /// The daemon's socket (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`).
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The daemon's log, for a failure message.
    pub fn log(&self) -> &Path {
        &self.log
    }
}

impl SnapshotsDaemon {
    /// The interpose runtime directory every `ah` of this fixture asks the
    /// supervisor for (`AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT`): inside a
    /// directory of the fixture's own beneath the daemon's per-user root, so
    /// the session's socket, status files and backstore go with the fixture
    /// instead of staying in that root (an interpose branch outlives the `ah`
    /// that made it, so nothing else removes them).
    pub fn runtime_hint_env(&self) -> (&'static str, PathBuf) {
        (
            "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT",
            self.runtime.path().join("rt"),
        )
    }
}

impl Drop for SnapshotsDaemon {
    fn drop(&mut self) {
        // Only the process this fixture started. SIGTERM first: the
        // supervisor then stops the interpose daemon it spawned and removes
        // the session's backstore; SIGKILL would orphan the daemon.
        let pid = self.child.id() as libc::pid_t;
        // SAFETY: kill(2) on our own unreaped child.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The variables a test removes from every `ah` it runs, so the caller's
/// own branch context or interpose binding cannot leak into the test.
pub const CLEARED_ENV: &[&str] = &[
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_BRANCH_PRE_CREATE",
    "AH_BRANCH_POST_CREATE",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_BINDING",
    "AH_SESSION_ID",
    "AGENTHARBORFS_INTERPOSE_SOCKET",
    "AGENTHARBORFS_BRANCH_ID",
    "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
    "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
    "AGENTHARBORFS_INTERPOSE_BRANCH_VIEW",
    "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR",
    "AGENTHARBORFS_INTERPOSE_HOST_OUTSIDE_WORKSPACE",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
];

/// The interpose shim this checkout built, which `ah` must inject rather
/// than one installed on the host (`AGENTHARBORFS_INTERPOSE_SHIM_PATH` wins
/// over every other location `ah` searches).
pub fn shim_env() -> (&'static str, PathBuf) {
    let shim = sibling_binary(if cfg!(target_os = "macos") {
        "libagentharborfs_interpose_shim.dylib"
    } else {
        "libagentharborfs_interpose_shim.so"
    });
    assert!(shim.exists(), "{} is not built", shim.display());
    ("AGENTHARBORFS_INTERPOSE_SHIM_PATH", shim)
}

/// A minimal statically linked ELF executable for this host's architecture
/// that exits 0: one `PT_LOAD` segment and no `PT_INTERP`, so the kernel
/// starts it without the dynamic loader and `LD_PRELOAD` never applies.
/// Written at `path` with mode 0755.
#[cfg(target_os = "linux")]
pub fn write_static_exit0(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let (machine, code): (u16, Vec<u8>) = if cfg!(target_arch = "x86_64") {
        // mov eax, 60 (exit); xor edi, edi; syscall
        (62, vec![0xb8, 0x3c, 0, 0, 0, 0x31, 0xff, 0x0f, 0x05])
    } else if cfg!(target_arch = "aarch64") {
        // mov x8, #93 (exit); mov x0, #0; svc #0
        let words: [u32; 3] = [0xd280_0ba8, 0xd280_0000, 0xd400_0001];
        (183, words.iter().flat_map(|w| w.to_le_bytes()).collect())
    } else {
        panic!("no static test image for this architecture");
    };
    let base: u64 = 0x40_0000;
    let header_len: u64 = 64 + 56;
    let mut elf = vec![0u8; 64];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // little endian
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&machine.to_le_bytes());
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[24..32].copy_from_slice(&(base + header_len).to_le_bytes()); // e_entry
    elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
    let total = header_len + code.len() as u64;
    let mut phdr = vec![0u8; 56];
    phdr[..4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    phdr[4..8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    phdr[16..24].copy_from_slice(&base.to_le_bytes()); // p_vaddr
    phdr[24..32].copy_from_slice(&base.to_le_bytes()); // p_paddr
    phdr[32..40].copy_from_slice(&total.to_le_bytes()); // p_filesz
    phdr[40..48].copy_from_slice(&total.to_le_bytes()); // p_memsz
    phdr[48..56].copy_from_slice(&0x1000u64.to_le_bytes()); // p_align
    elf.extend(phdr);
    elf.extend(code);
    std::fs::write(path, elf).expect("write the static image");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}
