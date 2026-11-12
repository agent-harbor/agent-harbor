// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH-Remote-Sessions **M5 / M13-macOS** — a decisive in-place `ah ssh` remote
//! session against a REAL macOS guest VM.
//!
//! This mirrors the Linux `m13_ssh_inplace_real_guest.rs` cell exactly, but the
//! "genuinely separate machine" is a macOS (Darwin) guest launched via
//! [`DarwinVMInstance`] (QEMU + OpenCore, password-auth SSH on port 2225). It is
//! the test-coverage half of **M5** (macOS remote-target parity): macOS remotes
//! reach the daemon over the SAME OpenSSH transport as Linux (macOS ships
//! `sshd`), so the only differences from the Linux cell are (a) the guest is
//! launched by `DarwinVMInstance` instead of `VMInstance`, (b) SSH auth is
//! password-based (`AuthMethod::Password`, driven by `sshpass` inside the
//! `ah_remote_exec` SSH transport), and (c) the deployed daemon must be a
//! **Darwin** build (`ah-remote-session-daemon-<arch>-macos`), not the Linux
//! musl daemon.
//!
//! ## HOST-GATED: this cell CANNOT run on a Linux CI host
//!
//! It is gated three ways and SKIPS (never fails) unless ALL are satisfied:
//!
//! 1. `#[cfg(target_os = "macos")]` on the real body — booting a macOS guest
//!    that Apple's SLA permits requires Apple hardware; the CI Linux host
//!    compiles a no-op stub instead (see the `#[cfg(not(target_os = "macos"))]`
//!    placeholder at the bottom). This keeps the Linux build + test run green.
//! 2. `#[ignore]` — even on a Mac it only runs under `--run-ignored`.
//! 3. Runtime env gates (checked first, before any VM work): `DARWIN_VM_DIR`
//!    (a prebuilt macOS VM directory, mirroring `darwin_lifecycle.rs`) AND
//!    `AH_REMOTE_SESSION_DAEMON_BIN` pointing at a **macOS** daemon build. If
//!    either is missing the test prints a precise SKIP reason and returns.
//!
//! ## What still needs a mac runner + macOS daemon to VERIFY
//!
//! Nothing in this file has been executed against a real macOS guest — this is
//! scaffolding. To actually verify M5 remote parity a reviewer must, on an Apple
//! host: build a macOS remote-session daemon
//! (`ah-remote-session-daemon-{aarch64,x86_64}-macos`), build a macOS guest VM
//! dir, export `DARWIN_VM_DIR` + `AH_REMOTE_SESSION_DAEMON_BIN`, and run
//! `cargo nextest run -p ah-harness-vm --run-ignored only
//! m13_macos_ssh_inplace_agent_command_lands_on_real_guest_fs`.
//!
//! @tag ah-harness-vm ssh-remote-sessions m5 m13 macos vm host-gated
//! @spec specs/SSH-Remote-Sessions.md

#![allow(clippy::disallowed_methods)] // eprintln! for test progress visibility

#[cfg(target_os = "macos")]
mod m13_macos {
    use ah_remote_exec::{OperatingSystem, RemoteHost, SshConfig};
    use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};

    // ==== Helpers duplicated from the Linux m13 cell (they live in the ah-cli
    // test binary, not a library API, so they cannot be imported). Kept
    // behaviourally identical. ====

    fn use_short_socket_tmpdir() {
        // SAFETY: each test binary runs as its own process under nextest.
        unsafe {
            std::env::set_var("TMPDIR", "/tmp");
        }
    }

    /// Resolve the macOS `ah-remote-session-daemon` to upload to the guest. M5
    /// mandates a **Darwin** daemon build (the Linux musl daemon cannot exec on
    /// macOS). Supplied via `AH_REMOTE_SESSION_DAEMON_BIN`.
    fn macos_daemon() -> Option<PathBuf> {
        let p = PathBuf::from(std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN")?);
        p.exists().then_some(p)
    }

    fn ah_bin() -> PathBuf {
        #[allow(deprecated)]
        {
            assert_cmd::cargo::cargo_bin("ah")
        }
    }
    fn mock_agent_bin() -> PathBuf {
        #[allow(deprecated)]
        {
            assert_cmd::cargo::cargo_bin("mock-agent")
        }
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

    fn write_canonical_scenario(dir: &Path, marker_path: &str) -> PathBuf {
        let scenario = format!(
            r#"# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
name: remote_edit_and_command
tags: [acp, terminal, ssh-remote-sessions, m5, m13, macos]
acp:
  capabilities:
    loadSession: false
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Edit a file and run a command'
  - agentToolUse:
      toolName: runCmd
      args:
        cmd: "printf 'edit+command marker %s\n' \"$AH_REMOTE_EXEC_NONCE\" > '{marker}'; printf 'READBACK '; cat '{marker}'; printf 'DONE\n'"
      progress:
        - relativeTime: 0
          message: 'starting'
      status: in_progress
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Edited the file and ran the command'
"#,
            marker = marker_path
        );
        let path = dir.join("remote_edit_and_command.yaml");
        std::fs::write(&path, scenario).expect("write scenario");
        path
    }

    fn run_mock_agent_recorded(
        scenario: &Path,
        workdir: &Path,
        ahr: &Path,
        extra_env: &[(String, String)],
    ) -> String {
        use ah_process_output::ReliableOutput;
        let ah = ah_bin();
        let mock = mock_agent_bin();

        let mut cmd = Command::new(&ah);
        cmd.current_dir(workdir)
            .arg("agent")
            .arg("record")
            .arg("--out-file")
            .arg(ahr)
            .arg("--headless")
            .arg("--session-id")
            .arg("m13-macos")
            .arg("--")
            .arg(&ah)
            .arg("tui")
            .arg("acp-client")
            .arg("--acp-agent-cmd")
            .arg(format!(
                "{} --disable-follower --scenario {}",
                mock.display(),
                scenario.display()
            ))
            .arg("--prompt")
            .arg("Edit a file and run a command")
            .env("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "30000");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        let output = cmd.reliable_output().expect("run ah agent record");
        assert!(
            output.status.success(),
            "ah agent record failed\nstatus: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(ahr.exists(), "recording not created at {}", ahr.display());
        recording_signature(&ahr_output(ahr))
    }

    fn ahr_output(ahr: &Path) -> Vec<u8> {
        let mut reader = ah_recorder::AhrReader::new(ahr).expect("open ahr");
        let events = reader.read_all_events().expect("read ahr events");
        let mut bytes = Vec::new();
        for e in &events {
            if let ah_recorder::AhrEvent::Data { data, .. } = e {
                bytes.extend_from_slice(data);
            }
        }
        bytes
    }

    fn recording_signature(bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes).replace('\r', "");
        let mut sig: Vec<String> = Vec::new();
        for raw in text.lines() {
            let line = raw.trim();
            if !(line.contains("\"user_input\"")
                || line.contains("user_message_chunk")
                || line.contains("agent_message_chunk")
                || line.contains("\"content\""))
            {
                continue;
            }
            sig.push(line.to_string());
        }
        sig.join("\n")
    }

    fn pick_available_port() -> u16 {
        std::net::TcpListener::bind("0.0.0.0:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .expect("reserve a free TCP port")
    }

    /// M5 / M13-macOS. See module docs. Gated + skips unless run on a Mac with
    /// `DARWIN_VM_DIR` + a macOS `AH_REMOTE_SESSION_DAEMON_BIN`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "M5/M13-macOS: requires an Apple host, DARWIN_VM_DIR (prebuilt macOS VM), and a macOS ah-remote-session-daemon (AH_REMOTE_SESSION_DAEMON_BIN)"]
    async fn m13_macos_ssh_inplace_agent_command_lands_on_real_guest_fs() {
        use_short_socket_tmpdir();

        // ---- Runtime env gates (checked BEFORE any VM work) ----
        let vm_dir = match std::env::var_os("DARWIN_VM_DIR") {
            Some(d) => PathBuf::from(d),
            None => {
                eprintln!(
                    "[m13-macos] SKIP: DARWIN_VM_DIR is not set. Point it at a prebuilt macOS VM \
                     directory (see darwin_lifecycle.rs). macOS guests cannot be built on a Linux \
                     CI host."
                );
                return;
            }
        };
        let daemon = match macos_daemon() {
            Some(p) => p,
            None => {
                eprintln!(
                    "[m13-macos] SKIP: AH_REMOTE_SESSION_DAEMON_BIN is not set to an existing \
                     macOS `ah-remote-session-daemon` build. M5 requires a Darwin daemon \
                     (ah-remote-session-daemon-<arch>-macos); the Linux musl daemon cannot exec \
                     on macOS."
                );
                return;
            }
        };
        eprintln!(
            "[m13-macos] vm_dir={} daemon={}",
            vm_dir.display(),
            daemon.display()
        );

        // ---- Boot the real macOS guest (password auth, port 2225 by default) ----
        let ssh_port = pick_available_port();
        let config = DarwinVMConfig::new(
            format!("m13-macos-ssh-inplace-{}", std::process::id()),
            &vm_dir,
        )
        .with_ssh_port(ssh_port)
        .with_credentials("admin", "admin");

        let mut vm = DarwinVMInstance::new(config).expect("create Darwin VM instance");
        eprintln!("[m13-macos] starting macOS guest...");
        vm.start().await.expect("start Darwin VM");
        eprintln!(
            "[m13-macos] waiting for SSH on port {} (<=240s)...",
            vm.ssh_port()
        );
        vm.wait_for_ssh(Duration::from_secs(240)).await.expect("guest SSH ready");
        eprintln!("[m13-macos] guest SSH is up.");

        // ---- Build the RemoteHost/SshConfig from the live guest (password auth,
        // Darwin OS so the probe selects the macOS daemon artifact) ----
        let workdir = format!("/tmp/ah-m13-macos-{}", std::process::id());
        vm.exec(&format!("mkdir -p '{workdir}'"), Duration::from_secs(15))
            .await
            .expect("create guest workdir");

        let host = RemoteHost::with_password(
            "127.0.0.1",
            vm.ssh_username(),
            "admin",
            OperatingSystem::Macos,
        )
        .with_port(vm.ssh_port());
        let ssh_config = SshConfig::for_testing();

        // ---- Open the in-place remote session (macOS daemon SCP-uploaded +
        // exec'd on the guest) ----
        let nonce = fresh_exec_nonce();
        eprintln!("[m13-macos] opening in-place RemoteSession (uploads+execs macOS daemon)...");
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
            "open in-place remote session against real macOS guest (daemon must exec on macOS)",
        );
        eprintln!("[m13-macos] remote session open; daemon is running on the macOS guest.");

        // ---- Drive the real agent; its runCmd routes through the forwarded
        // command-exec socket to the guest daemon ----
        let cmd_exec_socket = session.local_command_exec_socket().to_string_lossy().into_owned();
        let extra_env = vec![("AH_REMOTE_COMMAND_EXEC_SOCKET".to_string(), cmd_exec_socket)];

        let tmp = tempfile::tempdir().expect("tempdir");
        let scen_dir = tmp.path().join("scenario");
        std::fs::create_dir_all(&scen_dir).unwrap();
        let marker_rel = "m13_marker.txt";
        let scenario = write_canonical_scenario(&scen_dir, marker_rel);

        let workdir_local = tmp.path().join("ws");
        std::fs::create_dir_all(&workdir_local).unwrap();
        let ahr = tmp.path().join("m13.ahr");
        let scenario_c = scenario.clone();
        let workdir_local_c = workdir_local.clone();
        let ahr_c = ahr.clone();
        let recording_sig = tokio::task::spawn_blocking(move || {
            run_mock_agent_recorded(&scenario_c, &workdir_local_c, &ahr_c, &extra_env)
        })
        .await
        .expect("join recorder thread");
        assert!(
            !recording_sig.trim().is_empty(),
            "the agent session recording must be non-empty (scenario was captured)"
        );

        // ---- DECISIVE PROBE: read the marker off the REAL macOS guest disk ----
        let guest_path = format!("{workdir}/{marker_rel}");
        let mut guest_bytes = String::new();
        for _ in 0..40 {
            let out = vm
                .exec(
                    &format!("cat '{guest_path}' 2>/dev/null || true"),
                    Duration::from_secs(15),
                )
                .await
                .expect("probe guest disk");
            if out.contains("edit+command marker") {
                guest_bytes = out;
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        eprintln!("[m13-macos] guest marker read-back:\n{guest_bytes}");
        assert!(
            guest_bytes.contains("edit+command marker"),
            "the agent's runCmd must execute on the REAL macOS guest FS under --workdir \
             (independent ssh probe of {guest_path}); got: {guest_bytes:?}"
        );
        assert!(
            guest_bytes.contains(&nonce),
            "the guest marker must contain the daemon-injected nonce {nonce:?} \
             (proves real remote daemon routing); got: {guest_bytes:?}"
        );

        // ---- No local leak ----
        for p in [
            workdir_local.join(marker_rel),
            std::env::current_dir().unwrap_or_default().join(marker_rel),
            tmp.path().join(marker_rel),
        ] {
            if p.exists() {
                let leaked = std::fs::read_to_string(&p).unwrap_or_default();
                assert!(
                    !leaked.contains("edit+command marker"),
                    "the command's write leaked onto a LOCAL path ({}); it must run only on \
                     the real macOS guest",
                    p.display()
                );
            }
        }

        // ---- Tear down ----
        eprintln!("[m13-macos] closing session + stopping VM...");
        session.close().await.expect("close in-place session");
        vm.stop().await.expect("stop VM");
        eprintln!("[m13-macos] PASS: marker+nonce landed on the real macOS guest, no local leak.");
    }
}

// On a non-macOS host (the Linux CI host this scaffolding was authored on) the
// real cell is not even compiled — booting a macOS guest requires Apple
// hardware. Provide a no-op stub so the harness reports the cell as present and
// SKIPPED rather than missing, keeping the Linux build + test run green.
#[cfg(not(target_os = "macos"))]
#[test]
#[ignore = "M5/M13-macOS is macOS-only; a Linux host cannot boot a macOS guest — see module docs"]
fn m13_macos_ssh_inplace_agent_command_lands_on_real_guest_fs() {
    // Intentionally empty: the macOS remote-parity cell needs an Apple host.
}
