// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH-Remote-Sessions **M13 / Test B** — a decisive in-place `ah ssh` remote
//! session against a REAL Ubuntu guest VM (a genuinely separate machine).
//!
//! Every other SSH-remote test uses the `LocalSshd` loopback fixture where the
//! "remote" filesystem IS the local filesystem, so only a daemon-injected
//! `AH_REMOTE_EXEC_NONCE` distinguishes real remote routing from a local
//! coincidence. This test removes that ambiguity: the daemon is SCP-uploaded to
//! and exec'd on a genuine Ubuntu guest (built by Nix, booted under QEMU/KVM),
//! and the agent's `runCmd` writes a marker into the guest's `--workdir`. Three
//! independent facts make the proof decisive:
//!
//! 1. The marker is read back from the GUEST filesystem via an independent
//!    `ssh` probe (`vm.exec("cat …")`), not from any local path.
//! 2. The marker carries the daemon-injected routing nonce, proving the command
//!    ran THROUGH the remote command-exec daemon.
//! 3. The marker is absent from every local path (recorder workspace, cwd).
//!
//! ## Portable-daemon prerequisite
//!
//! The default (glibc) `ah-remote-session-daemon` built on NixOS is dynamically
//! linked against the Nix store's `ld-linux`, which does not exist on stock
//! Ubuntu, so it cannot exec on the guest. This test requires a static musl
//! daemon supplied via `AH_REMOTE_SESSION_DAEMON_BIN` (built by
//! `nix build .#ah-remote-session-daemon-musl`). The test is `#[ignore]`d and
//! skips gracefully with a clear message if that env is not set.
//!
//! @tag ah-harness-vm ssh-remote-sessions m13 test-b vm
//! @spec specs/SSH-Remote-Sessions.md

#![allow(clippy::disallowed_methods)] // eprintln! for test progress visibility

#[cfg(target_os = "linux")]
mod m13 {
    use ah_process_output::ReliableOutput;
    use ah_remote_exec::{OperatingSystem, RemoteHost, SshConfig};
    use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use ah_harness_vm::{VMConfig, VMInstance};

    // ==== Duplicated helpers (they live in the ah-cli test binary, not a
    // library API, so they cannot be imported here). Kept behaviourally
    // identical to `crates/ah-cli/tests/remote_agent_matrix.rs`. ====

    /// Point AF_UNIX socket paths at a short base so they stay under the
    /// ~104-byte `sun_path` cap. Mirrors the loopback suites.
    fn use_short_socket_tmpdir() {
        // SAFETY: each test binary runs as its own process under nextest.
        unsafe {
            std::env::set_var("TMPDIR", "/tmp");
        }
    }

    /// Resolve the static musl `ah-remote-session-daemon` to upload to the guest.
    /// M13 mandates the portable binary via `AH_REMOTE_SESSION_DAEMON_BIN`; the
    /// default Nix-store daemon is dynamically linked and cannot exec on Ubuntu.
    fn musl_daemon() -> Option<PathBuf> {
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

    /// A fresh, unique routing-witness nonce. The daemon injects it into every
    /// command-exec child as `AH_REMOTE_EXEC_NONCE`; the canonical scenario reads
    /// it and writes it into the marker, so the marker contains this exact value
    /// iff the command ran THROUGH the remote command-exec daemon.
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

    /// Write a scenario whose `runCmd` edits a file AND runs a command: it writes
    /// `$AH_REMOTE_EXEC_NONCE` into `marker_path`, reads it back, prints DONE.
    /// Identical envelope to the loopback suites' `write_canonical_scenario`.
    fn write_canonical_scenario(dir: &Path, marker_path: &str) -> PathBuf {
        let scenario = format!(
            r#"# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
name: remote_edit_and_command
tags: [acp, terminal, ssh-remote-sessions, m13]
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

    /// Drive `mock-agent` for real through the production recorder + ACP client
    /// stack. `extra_env` carries the `ah task --remote` command-exec routing.
    /// Returns a stable, volatile-stripped signature of the recorded session.
    fn run_mock_agent_recorded(
        scenario: &Path,
        workdir: &Path,
        ahr: &Path,
        extra_env: &[(String, String)],
    ) -> String {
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
            .arg("m13-test-b")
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

    /// Extract the recorded command output bytes from a `.ahr` file.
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

    /// Derive a stable signature from the recorded agent session: keep only the
    /// load-bearing semantic content and drop volatile per-run fields.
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
            sig.push(scrub_volatile(line));
        }
        sig.join("\n")
    }

    fn scrub_volatile(line: &str) -> String {
        use std::sync::OnceLock;
        static PATTERNS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
        let patterns = PATTERNS.get_or_init(|| {
            [
                r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?",
                r"tui-session-[0-9a-fA-F-]+",
                r#"/(?:private/)?tmp/[^\s"',]*"#,
                r"\b\d{5,}\b",
            ]
            .iter()
            .map(|p| regex::Regex::new(p).expect("valid scrub regex"))
            .collect()
        });
        let mut s = line.to_string();
        for re in patterns {
            s = re.replace_all(&s, "<volatile>").into_owned();
        }
        s
    }

    /// Reserve a free local TCP port for QEMU's SSH host-forward.
    fn pick_available_port() -> u16 {
        std::net::TcpListener::bind("0.0.0.0:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .expect("reserve a free TCP port")
    }

    /// M13 / Test B. See module docs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "M13: requires KVM + static musl daemon (AH_REMOTE_SESSION_DAEMON_BIN) + ubuntu-2404-vm image"]
    async fn m13_ssh_inplace_agent_command_lands_on_real_guest_fs() {
        use_short_socket_tmpdir();

        // ---- Prerequisite: the portable static-musl daemon ----
        let daemon = match musl_daemon() {
            Some(p) => p,
            None => {
                eprintln!(
                    "[m13] SKIP: AH_REMOTE_SESSION_DAEMON_BIN is not set to an existing static \
                     musl `ah-remote-session-daemon`. Build it with \
                     `nix build .#ah-remote-session-daemon-musl` and export the path. The default \
                     Nix-store daemon is dynamically linked and cannot exec on a stock Ubuntu guest."
                );
                return;
            }
        };
        eprintln!("[m13] using musl daemon: {}", daemon.display());

        // ---- (b) Build + boot the real Ubuntu guest ----
        let name = format!("m13-ssh-inplace-{}", std::process::id());
        let ssh_key_path = PathBuf::from(format!("result-{name}/ssh-key/id_ed25519"));
        let config = VMConfig {
            name: name.clone(),
            vm_package: "ubuntu-2404-vm".to_string(),
            ssh_port: pick_available_port(),
            ssh_username: "agent".to_string(),
            ssh_key_path,
        };

        eprintln!("[m13] building/locating VM image (nix build; cached is fast)...");
        let mut vm = tokio::task::spawn_blocking(move || VMInstance::new(config))
            .await
            .expect("join VM build thread")
            .expect("build ubuntu-2404-vm image");

        eprintln!("[m13] starting VM...");
        vm.start().await.expect("start VM");
        // The harness may reassign the forward port on collision — re-read it.
        eprintln!(
            "[m13] waiting for SSH on port {} (<=240s)...",
            vm.ssh_port()
        );
        vm.wait_for_ssh(Duration::from_secs(240)).await.expect("guest SSH ready");
        eprintln!("[m13] guest SSH is up.");

        // ---- (c) Build the RemoteHost/SshConfig from the live guest ----
        let workdir = format!("/tmp/ah-m13-{}", std::process::id());
        vm.exec(&format!("mkdir -p '{workdir}'"), Duration::from_secs(15))
            .await
            .expect("create guest workdir");

        let host = RemoteHost::with_key_file(
            "127.0.0.1",
            vm.ssh_username(),
            vm.ssh_key_path().to_path_buf(),
            OperatingSystem::Linux,
        )
        .with_port(vm.ssh_port());
        let ssh_config = SshConfig::for_testing();

        // ---- (d) Open the in-place remote session (daemon SCP-uploaded + exec'd
        // on the guest) ----
        let nonce = fresh_exec_nonce();
        eprintln!("[m13] opening in-place RemoteSession (uploads+execs daemon on guest)...");
        let mut session = RemoteSession::open(RemoteSessionConfig {
            host,
            ssh_config,
            daemon_binary: daemon.clone(),
            fs_shim_binary: None, // in-place ignores it
            // VM startup is slower, but failed tests must still self-clean.
            idle_timeout_secs: Some(120),
            mode: ServerMode::InPlace,
            workdir: Some(workdir.clone()),
            provision_source: Default::default(), // Auto → SCP upload
            command_exec_nonce: Some(nonce.clone()),
        })
        .await
        .expect("open in-place remote session against real guest (daemon must exec on Ubuntu)");
        eprintln!("[m13] remote session open; daemon is running on the guest.");

        // ---- (e) Drive the real agent; its runCmd routes through the forwarded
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

        // ---- (f) DECISIVE PROBE: read the marker off the REAL guest disk ----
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
        eprintln!("[m13] guest marker read-back:\n{guest_bytes}");
        assert!(
            guest_bytes.contains("edit+command marker"),
            "the agent's runCmd must execute on the REAL guest FS under --workdir \
             (independent ssh probe of {guest_path}); got: {guest_bytes:?}"
        );
        // Decisive: the marker must carry the daemon-injected nonce, proving the
        // command ran THROUGH the guest command-exec daemon (not a local PTY).
        assert!(
            guest_bytes.contains(&nonce),
            "the guest marker must contain the daemon-injected nonce {nonce:?} \
             (proves real remote daemon routing); got: {guest_bytes:?}"
        );

        // ---- (g) No local leak: the marker must be absent/clean from every
        // local path ----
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
                     the real guest",
                    p.display()
                );
            }
        }
        // The nonce must not appear anywhere local either (it is guest-only).
        assert!(
            !workdir_local.join(marker_rel).exists()
                || !std::fs::read_to_string(workdir_local.join(marker_rel))
                    .unwrap_or_default()
                    .contains(&nonce),
            "the routing nonce leaked onto a local path; it must exist only on the guest"
        );

        // ---- (h) Tear down ----
        eprintln!("[m13] closing session + stopping VM...");
        session.close().await.expect("close in-place session");
        vm.stop().await.expect("stop VM");

        // Best-effort cleanup of the result symlink.
        let result_link = PathBuf::from(format!("result-{name}"));
        if result_link.exists() {
            let _ = std::fs::remove_file(&result_link);
        }
        eprintln!("[m13] PASS: marker+nonce landed on the real guest, no local leak, VM stopped.");
    }
}
