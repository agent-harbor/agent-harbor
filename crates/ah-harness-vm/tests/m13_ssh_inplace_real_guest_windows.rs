// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH-Remote-Sessions **M6 / M13-Windows** — an in-place remote session against
//! a REAL Windows guest VM.
//!
//! This mirrors the Linux `m13_ssh_inplace_real_guest.rs` cell, targeting a
//! Windows guest launched via [`WindowsVMInstance`] (QEMU/KVM + VirtIO,
//! password-auth SSH on port 2223, PowerShell as the default shell).
//!
//! ## Transport: SSH vs WinRM (investigated)
//!
//! The `ah-harness-vm` Windows guest image runs the OpenSSH server (`sshd`) —
//! `WindowsVMInstance::exec` connects over `ssh` and runs PowerShell as the
//! login shell (see `windows.rs`). So for the harness guest the reachable
//! transport is **SSH**, and this cell is written against the same
//! `RemoteSession` (SSH) path as the Linux/macOS cells. The production `ah winrm`
//! command instead selects the **WinRM** transport, which is scaffolded only:
//! `WinrmArgs` parses + resolves through the shared path but returns the
//! documented not-yet-implemented error on open (M6). See the companion
//! `ah_winrm_transport.rs` unit-test cell in `ah-cli` for the transport-selection
//! coverage.
//!
//! ## Blocking gaps that need a real Windows runner + Windows daemon to VERIFY
//!
//! This cell is scaffolding; it has NOT been executed. Beyond a bootable Windows
//! guest it needs, and a reviewer must supply/verify on a Windows-capable host:
//!
//! 1. A **Windows** `ah-remote-session-daemon` build
//!    (`ah-remote-session-daemon-<arch>-windows`, a `.exe`) — the Linux/macOS
//!    daemons cannot exec on Windows. Supplied via `AH_REMOTE_SESSION_DAEMON_BIN`.
//! 2. The in-place `RemoteSession` provisioner currently assumes a POSIX target
//!    (SCP path handling, `chmod +x`, POSIX socket-forward semantics). Whether it
//!    can drive a Windows guest over SSH+PowerShell is UNVERIFIED and is a genuine
//!    M6 implementation gap, separate from this test.
//! 3. The canonical scenario's `runCmd` is a POSIX `printf`/`cat` one-liner; a
//!    Windows guest would need a PowerShell-equivalent. This cell keeps the POSIX
//!    form because it is gated off on this host — adapting it is part of the M6
//!    Windows execution work.
//!
//! ## HOST-GATED: this cell CANNOT run on a Linux CI host
//!
//! Gated three ways; SKIPS (never fails) unless ALL hold:
//!
//! 1. `#[cfg(target_os = "windows")]` on the real body — a Windows guest that a
//!    Windows license permits is exercised only from a Windows host in this
//!    scaffolding; the Linux CI host compiles a no-op stub instead.
//! 2. `#[ignore]`.
//! 3. Runtime env gates: `WINDOWS_VM_DIR` (prebuilt Windows VM dir, mirroring
//!    `windows_lifecycle.rs`) AND a Windows `AH_REMOTE_SESSION_DAEMON_BIN`.
//!
//! @tag ah-harness-vm ssh-remote-sessions m6 m13 windows vm host-gated
//! @spec specs/Public/SSH-Remote-Sessions.md §1.2, §6

#![allow(clippy::disallowed_methods)] // eprintln! for test progress visibility

#[cfg(target_os = "windows")]
mod m13_windows {
    use ah_remote_exec::{OperatingSystem, RemoteHost, SshConfig};
    use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
    use std::path::PathBuf;
    use std::time::Duration;

    use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};

    fn windows_daemon() -> Option<PathBuf> {
        let p = PathBuf::from(std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN")?);
        p.exists().then_some(p)
    }

    fn fresh_exec_nonce() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("ahnonce{:x}{:x}{:x}", std::process::id(), nanos, seq)
    }

    fn pick_available_port() -> u16 {
        std::net::TcpListener::bind("0.0.0.0:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .expect("reserve a free TCP port")
    }

    /// M6 / M13-Windows. See module docs. Gated + skips unless run on a Windows
    /// host with `WINDOWS_VM_DIR` + a Windows `AH_REMOTE_SESSION_DAEMON_BIN`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "M6/M13-Windows: requires a Windows host, WINDOWS_VM_DIR (prebuilt Windows VM), and a Windows ah-remote-session-daemon (AH_REMOTE_SESSION_DAEMON_BIN)"]
    async fn m13_windows_ssh_inplace_agent_command_lands_on_real_guest_fs() {
        // ---- Runtime env gates (checked BEFORE any VM work) ----
        let vm_dir = match std::env::var_os("WINDOWS_VM_DIR") {
            Some(d) => PathBuf::from(d),
            None => {
                eprintln!(
                    "[m13-windows] SKIP: WINDOWS_VM_DIR is not set. Point it at a prebuilt Windows \
                     VM directory (see windows_lifecycle.rs)."
                );
                return;
            }
        };
        let daemon = match windows_daemon() {
            Some(p) => p,
            None => {
                eprintln!(
                    "[m13-windows] SKIP: AH_REMOTE_SESSION_DAEMON_BIN is not set to an existing \
                     Windows `ah-remote-session-daemon` build. M6 requires a Windows daemon \
                     (ah-remote-session-daemon-<arch>-windows.exe)."
                );
                return;
            }
        };
        eprintln!(
            "[m13-windows] vm_dir={} daemon={}",
            vm_dir.display(),
            daemon.display()
        );

        // ---- Boot the real Windows guest (password auth, port 2223 by default) ----
        let ssh_port = pick_available_port();
        let config = WindowsVMConfig::new(
            format!("m13-windows-ssh-inplace-{}", std::process::id()),
            &vm_dir,
        )
        .with_ssh_port(ssh_port)
        .with_credentials("admin", "admin");

        let mut vm = WindowsVMInstance::new(config).expect("create Windows VM instance");
        eprintln!("[m13-windows] starting Windows guest...");
        vm.start().await.expect("start Windows VM");
        eprintln!(
            "[m13-windows] waiting for SSH on port {} (<=300s)...",
            vm.ssh_port()
        );
        vm.wait_for_ssh(Duration::from_secs(300)).await.expect("guest SSH ready");
        eprintln!("[m13-windows] guest SSH is up.");

        // ---- Build the RemoteHost/SshConfig from the live guest ----
        // NOTE (M6 gap): the in-place RemoteSession provisioner is POSIX-oriented.
        // Driving a Windows guest over SSH+PowerShell (path handling, daemon
        // launch, socket forwarding) is UNVERIFIED — this is where the M6 Windows
        // execution work lands. If `RemoteSession::open` cannot yet drive Windows,
        // this call is the first thing that will surface it on a real runner.
        let workdir = format!("C:\\ah-m13-windows-{}", std::process::id());
        let host = RemoteHost::with_password(
            "127.0.0.1",
            vm.ssh_username(),
            "admin",
            OperatingSystem::Windows,
        )
        .with_port(vm.ssh_port());
        let ssh_config = SshConfig::for_testing();

        let nonce = fresh_exec_nonce();
        eprintln!("[m13-windows] opening in-place RemoteSession (uploads+execs Windows daemon)...");
        let mut session = RemoteSession::open(RemoteSessionConfig {
            host,
            ssh_config,
            daemon_binary: daemon.clone(),
            fs_shim_binary: None,
            // VM startup is slower, but failed tests must still self-clean.
            idle_timeout_secs: Some(120),
            mode: ServerMode::InPlace,
            workdir: Some(workdir.clone()),
            provision_source: Default::default(),
            command_exec_nonce: Some(nonce.clone()),
        })
        .await
        .expect(
            "open in-place remote session against real Windows guest \
             (M6: Windows provisioner path is a known gap — see module docs)",
        );
        eprintln!("[m13-windows] remote session open; daemon is running on the Windows guest.");

        // NOTE: the full agent-drive + decisive-probe body is intentionally NOT
        // filled in for Windows: the canonical POSIX `runCmd` scenario and the
        // POSIX `cat` probe would need PowerShell equivalents, which is part of
        // the M6 Windows execution work that must be authored/verified on a real
        // Windows runner. This cell proves the session-open contract as far as the
        // scaffolding can express it, and is gated OFF on this Linux host.
        eprintln!("[m13-windows] closing session + stopping VM...");
        session.close().await.expect("close in-place session");
        vm.stop().await.expect("stop VM");
    }
}

// On a non-Windows host, the real cell is not compiled. Provide a no-op stub so
// the harness reports the cell as present and SKIPPED, keeping the Linux build +
// test run green.
#[cfg(not(target_os = "windows"))]
#[test]
#[ignore = "M6/M13-Windows is Windows-only; this scaffolding drives a Windows guest from a Windows host — see module docs"]
fn m13_windows_ssh_inplace_agent_command_lands_on_real_guest_fs() {
    // Intentionally empty: the Windows remote-parity cell needs a Windows host
    // and a Windows ah-remote-session-daemon build.
}
