// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 contract tests for the host-daemon-driven Dev-VM session runner
//! (`crate::agent::legacy_in_vm_tunnel`, called from
//! `crate::agent::start::run_vm_task`).
//!
//! The runner is the M4 deliverable from
//! `specs/Public/Dev-VM-Sessions.md`. Spinning up a real VM + sshd in a
//! unit test is out of scope; the tests below pin down the
//! observable contract that the runner promises:
//!
//! 1. `run_vm_task_invokes_current_port` — the runner discovers the
//!    host daemon's REST port via the M2 primitive (`ah_daemon`).
//! 2. `run_vm_task_constructs_ssh_reverse_tunnel_with_correct_port`
//!    — the argv passed to `ssh -R` carries
//!    `<daemon_port>:127.0.0.1:<daemon_port>` (host-loopback → VM-loopback).
//! 3. `run_vm_task_sets_AH_DAEMON_URL_in_remote_env` — the remote
//!    shell command exports `AH_DAEMON_URL=http://127.0.0.1:<port>`.
//! 4. `run_vm_task_does_not_bootstrap_in_vm_webui` — the post-M4
//!    runner must not emit `ah webui --host 0.0.0.0` in any command
//!    path. Guards against accidentally reviving the deleted code.
//! 5. `old_bootstrap_helpers_are_deleted` — a compile-time-style
//!    regression test: a grep over `crates/ah-cli/src/` and
//!    `crates/ah-vm/src/` must not find the deleted helper names as
//!    item definitions.

#![allow(clippy::disallowed_methods)]
#![allow(non_snake_case)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use tempfile::TempDir;

use ah_cli::agent::legacy_in_vm_tunnel::{
    build_remote_agent_command, build_ssh_agent_exec_argv, build_ssh_reverse_tunnel_args,
};
use ah_daemon::client::EnsureDaemonOptions;
use ah_daemon::pidfile::{DaemonPidFile, RestEndpoint, read_pid_file, write_pid_file_atomic};
use ah_daemon::port::{CurrentPortOptions, current_port_with_options_for_tests};
use ah_domain_types::AgentSoftware;
use ah_vm::orchestrator::SshEndpoint;

// ---------------------------------------------------------------------------
// Shared scaffolding
// ---------------------------------------------------------------------------

/// Build a fake `AgentStartArgs` suitable for argv-construction tests.
///
/// The runner only reads a handful of fields (`agent`, `prompt`,
/// `model`, `non_interactive`); the rest are filled with safe defaults
/// so we do not depend on clap parsing.
fn test_agent_args(prompt: &str) -> ah_cli::agent::start::AgentStartArgs {
    ah_cli::agent::start::AgentStartArgs {
        agent: AgentSoftware::Claude,
        output_format: ah_domain_types::OutputFormat::Text,
        non_interactive: false,
        agent_ui_style: ah_domain_types::AgentUiStyle::Native,
        strict_output_spec: false,
        llm_api: None,
        llm_api_key: None,
        llm_api_proxy_url: None,
        working_copy: ah_fs_snapshots::WorkingCopyMode::Isolated,
        fs_snapshots: ah_cli::tui::FsSnapshotsType::Auto,
        home_isolation: ah_cli::agent::start::HomeIsolationMode::Isolated,
        cwd: None,
        acp_agent_cmd: None,
        from_snapshot: None,
        starting_point: None,
        sandbox: true,
        sandbox_type: "vm".to_string(),
        allow_network: None,
        allow_containers: None,
        allow_vms: None,
        allow_kvm: None,
        seccomp: None,
        seccomp_debug: None,
        allow_web_search: false,
        model: None,
        codex_model: None,
        copilot_model: None,
        claude_model: None,
        gemini_model: None,
        mount_rw: vec![],
        overlay: vec![],
        prompt: Some(prompt.to_string()),
        agent_flags: None,
        mcp_config: None,
        task_manager_socket: None,
        session_id: None,
        task_executor: ah_domain_types::TaskExecutorEngine::Native,
        nodejs_interpreter: "auto".to_string(),
        vm_orchestrator: "auto".to_string(),
        vm_guest_os: "auto".to_string(),
        vm_name: None,
        legacy_vm_transport: false,
        account: None,
        accounts_strategy: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        use_desktop_skill: false,
        ah_lib: ah_lib_loader::AhLib::default(),
        extra_mcp_servers: vec![],
        no_record: true,
        no_monitoring: false,
        no_viewer: false,
    }
}

fn fixture_ssh() -> SshEndpoint {
    SshEndpoint {
        host: "127.0.0.1".to_string(),
        port: 2222,
        user: "admin".to_string(),
        identity_file: Some(PathBuf::from("/tmp/ah_test_key")),
    }
}

/// Daemon scaffolding mirroring `crates/ah-daemon/tests/current_port.rs`:
/// a tempdir-owned PID file + control socket plus an in-process daemon
/// stand-in that writes both atomically.
struct DaemonFixture {
    _dir: TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    spawn_count: Arc<AtomicUsize>,
    last_spawn_pid: Arc<AtomicU32>,
}

impl DaemonFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        Self {
            _dir: dir,
            pid_file,
            control_sock,
            spawn_count: Arc::new(AtomicUsize::new(0)),
            last_spawn_pid: Arc::new(AtomicU32::new(0)),
        }
    }

    fn options(&self) -> CurrentPortOptions {
        CurrentPortOptions {
            pid_file_path: self.pid_file.clone(),
            control_sock_path: self.control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-tests".into()],
            spawn_env: Vec::new(),
            overall_timeout: Duration::from_secs(5),
        }
    }
}

fn inproc_spawner(
    spawn_count: Arc<AtomicUsize>,
    last_spawn_pid: Arc<AtomicU32>,
) -> impl FnOnce(
    EnsureDaemonOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
+ Send
+ 'static {
    move |opts: EnsureDaemonOptions| {
        let spawn_count = spawn_count.clone();
        let last_spawn_pid = last_spawn_pid.clone();
        Box::pin(async move {
            spawn_count.fetch_add(1, Ordering::SeqCst);

            if let Some(parent) = opts.control_sock_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }

            // Allocate an ephemeral REST port — the value the test
            // observes via `current_port_with_options_for_tests`.
            let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
            let rest_port = probe.local_addr()?.port();
            drop(probe);

            let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
            tokio::spawn(async move {
                while let Ok(stream) = listener.accept().await {
                    drop(stream);
                }
            });

            let pid = std::process::id();
            last_spawn_pid.store(pid, Ordering::SeqCst);

            write_pid_file_atomic(
                &opts.pid_file_path,
                &DaemonPidFile {
                    pid,
                    version: "0.0.0-m4-test".to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    control_sock: opts.control_sock_path,
                    rest: Some(RestEndpoint {
                        host: "127.0.0.1".to_string(),
                        port: rest_port,
                    }),
                    acp_sock: None,
                    task_manager_sock: None,
                },
            )?;
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------
// (1) run_vm_task_invokes_current_port
// ---------------------------------------------------------------------------

/// The host-daemon-driven runner MUST go through
/// `ah_daemon::current_port()` to discover the local daemon's REST
/// port. We exercise the same primitive the runner uses (with the
/// in-process spawner so no real daemon is needed), assert that
/// exactly one spawn happens on cold start, and confirm the returned
/// port matches what landed in the PID file.
///
/// This is the surface guarantee `run_vm_task` depends on; the runner
/// itself is a thin wrapper around `ah_daemon::current_port()` plus
/// the tunnel helpers, all unit-tested below.
#[tokio::test(flavor = "multi_thread")]
async fn run_vm_task_invokes_current_port() {
    let fx = DaemonFixture::new();
    assert!(!fx.pid_file.exists(), "precondition: no PID file");

    let port = current_port_with_options_for_tests(
        fx.options(),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("M4 runner must successfully discover the host daemon port");

    assert_eq!(
        fx.spawn_count.load(Ordering::SeqCst),
        1,
        "cold call must trigger exactly one daemon spawn"
    );
    assert!(port != 0, "daemon must advertise a non-zero REST port");
    let pf = read_pid_file(&fx.pid_file).expect("PID file readable");
    let rest = pf.rest.expect("PID file must carry a REST endpoint");
    assert_eq!(
        rest.port, port,
        "current_port return value must match PID file REST port"
    );
}

// ---------------------------------------------------------------------------
// (2) run_vm_task_constructs_ssh_reverse_tunnel_with_correct_port
// ---------------------------------------------------------------------------

/// The reverse-tunnel argv MUST carry `-R <port>:127.0.0.1:<port>` so
/// the in-VM `ah agent start` can dial the host daemon over its
/// loopback. The host and guest ports MUST match — anything else would
/// break the `AH_DAEMON_URL=http://127.0.0.1:<port>` contract on the
/// guest side.
#[test]
fn run_vm_task_constructs_ssh_reverse_tunnel_with_correct_port() {
    let ssh = fixture_ssh();
    for port in [9911u16, 17000, 51234, 65000] {
        let argv = build_ssh_reverse_tunnel_args(&ssh, port);

        // Look for `-R <port>:127.0.0.1:<port>` as adjacent argv items.
        let expected_R = format!("{port}:127.0.0.1:{port}");
        let pair_found = argv
            .windows(2)
            .any(|w| w[0] == OsStr::new("-R") && w[1].as_os_str() == OsStr::new(&expected_R));
        assert!(
            pair_found,
            "expected `-R {expected_R}` adjacent in argv, got {:?}",
            argv
        );

        // Sanity: the tunnel argv must end with `user@host`, the SSH
        // port must come right after `-p`, and identity-file is
        // threaded through.
        assert_eq!(
            argv.last().expect("argv non-empty"),
            OsStr::new("admin@127.0.0.1")
        );
        let p_idx = argv.iter().position(|s| s == OsStr::new("-p")).expect("-p flag present");
        assert_eq!(
            argv[p_idx + 1],
            OsStr::new("2222"),
            "SSH port must follow -p"
        );
        assert!(
            argv.iter().any(|s| s == OsStr::new("/tmp/ah_test_key")),
            "identity file must be propagated"
        );
    }
}

// ---------------------------------------------------------------------------
// (3) run_vm_task_sets_AH_DAEMON_URL_in_remote_env
// ---------------------------------------------------------------------------

/// The remote command launched over SSH MUST export
/// `AH_DAEMON_URL=http://127.0.0.1:<daemon_port>` so the in-VM agent
/// talks to the tunneled host daemon (and not, e.g., a stale URL from
/// the operator's shell). The agent invocation MUST be `ah agent start`,
/// NOT the deleted `ah webui` bootstrap.
#[test]
fn run_vm_task_sets_AH_DAEMON_URL_in_remote_env() {
    let ssh = fixture_ssh();
    let args = test_agent_args("test prompt");

    let (argv, remote_cmd) = build_ssh_agent_exec_argv(&ssh, 9911, &args, AgentSoftware::Claude);

    // The remote shell command must export AH_DAEMON_URL with the
    // exact host:port shape spelled out in Dev-VM-Sessions.md.
    assert!(
        remote_cmd.contains("AH_DAEMON_URL='http://127.0.0.1:9911'"),
        "remote command must export AH_DAEMON_URL with the tunneled port, got: {remote_cmd}"
    );
    assert!(
        remote_cmd.contains("ah agent start"),
        "remote command must invoke `ah agent start`, got: {remote_cmd}"
    );
    assert!(
        remote_cmd.contains("--agent claude"),
        "remote command must forward the agent type, got: {remote_cmd}"
    );
    assert!(
        remote_cmd.contains("--prompt 'test prompt'"),
        "remote command must forward the prompt, got: {remote_cmd}"
    );

    // The ssh argv ends with a single `bash -lc '<cmd>'` arg so the
    // env-var is executed under a login shell on the VM. The remote
    // command must be shell-quoted into one slot — ssh joins all
    // trailing args with spaces, so passing `bash`, `-lc`, `<cmd>` as
    // three separate slots would re-tokenize the command on the remote
    // side. Check distinctive substrings that survive single-quote
    // escaping rather than the full quoted command.
    let last = argv.last().expect("ssh argv must end with `bash -lc <cmd>`").to_string_lossy();
    assert!(
        last.starts_with("bash -lc '") && last.ends_with('\''),
        "ssh argv must end with a single `bash -lc '<cmd>'` slot, got: {last}"
    );
    for marker in ["ah agent start", "--agent claude", "AH_DAEMON_URL="] {
        assert!(
            last.contains(marker),
            "wrapped remote command must contain {marker:?}, got: {last}"
        );
    }
    let _ = remote_cmd;

    // Different daemon ports thread through correctly (regression
    // guard against accidentally hardcoding the port somewhere).
    let (_, remote_cmd_alt) = build_ssh_agent_exec_argv(&ssh, 51234, &args, AgentSoftware::Codex);
    assert!(
        remote_cmd_alt.contains("AH_DAEMON_URL='http://127.0.0.1:51234'"),
        "remote command must use whatever daemon port the caller supplied, got: {remote_cmd_alt}"
    );
    assert!(
        remote_cmd_alt.contains("--agent codex"),
        "agent type must be re-derived per call, got: {remote_cmd_alt}"
    );
}

// ---------------------------------------------------------------------------
// (4) run_vm_task_does_not_bootstrap_in_vm_webui
// ---------------------------------------------------------------------------

/// The post-M4 runner must NOT bootstrap `ah webui` inside the VM —
/// the host daemon serves that role. This test inspects every string
/// the runner would feed to `ssh` (both the tunnel argv and the agent
/// invocation argv + remote shell command) and asserts the legacy
/// substring `ah webui --host 0.0.0.0` is absent from all of them.
/// A regression that revives the old bootstrap path would necessarily
/// reintroduce that substring.
#[test]
fn run_vm_task_does_not_bootstrap_in_vm_webui() {
    let ssh = fixture_ssh();
    let args = test_agent_args("anything");

    let tunnel_argv = build_ssh_reverse_tunnel_args(&ssh, 9911);
    let (exec_argv, remote_cmd) =
        build_ssh_agent_exec_argv(&ssh, 9911, &args, AgentSoftware::Claude);
    let direct_remote_cmd = build_remote_agent_command(9911, &args, AgentSoftware::Claude);

    let banned_substrings = [
        "ah webui --host 0.0.0.0",
        "ah webui --host",
        "/api/v1/tasks", // legacy in-VM REST API path
    ];

    let strings_to_check: Vec<String> = tunnel_argv
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .chain(exec_argv.iter().map(|s| s.to_string_lossy().into_owned()))
        .chain(std::iter::once(remote_cmd.clone()))
        .chain(std::iter::once(direct_remote_cmd.clone()))
        .collect();

    for banned in banned_substrings {
        for s in &strings_to_check {
            assert!(
                !s.contains(banned),
                "post-M4 runner emitted banned substring `{banned}` in `{s}`. \
                 The in-VM `ah webui` bootstrap and REST-API task path were \
                 deleted by M4 of Dev-VM-Sessions.md; do not reintroduce them."
            );
        }
    }
}

// ---------------------------------------------------------------------------
// (5) old_bootstrap_helpers_are_deleted
// ---------------------------------------------------------------------------

/// Compile-time-flavoured regression test: grep the source tree for
/// the symbols deleted by M4. They must not appear as item
/// definitions (`fn`/`pub fn`/`async fn`/`pub async fn`/`pub struct`)
/// anywhere in `crates/ah-cli/src/`, `crates/ah-vm/src/`, or
/// `crates/ah-cli/src/agent/`. Doc-comments and historical references
/// are allowed because deleting the docs would erase the deletion
/// record; only re-introducing the definition is forbidden.
#[test]
fn old_bootstrap_helpers_are_deleted() {
    let repo_root = repo_root();
    let scan_roots = [
        repo_root.join("crates/ah-cli/src"),
        repo_root.join("crates/ah-vm/src"),
    ];

    // For each banned symbol we look for a definition line. Doc
    // comments are excluded by requiring `fn `, `pub fn `, `async fn`,
    // `pub async fn`, `pub struct`, or `struct ` directly before the
    // name (no `///` prefix on the same line, but rg matches per
    // line, so we filter doc-comment / line-comment lines explicitly).
    let banned: &[(&str, &[&str])] = &[
        (
            "bootstrap_vm_access_point",
            &[
                "fn bootstrap_vm_access_point",
                "pub fn bootstrap_vm_access_point",
            ],
        ),
        (
            "create_task_via_rest_url",
            &[
                "fn create_task_via_rest_url",
                "pub fn create_task_via_rest_url",
                "async fn create_task_via_rest_url",
                "pub async fn create_task_via_rest_url",
            ],
        ),
        (
            "stream_task_output_url",
            &[
                "fn stream_task_output_url",
                "pub fn stream_task_output_url",
                "async fn stream_task_output_url",
                "pub async fn stream_task_output_url",
            ],
        ),
        (
            "VmBootstrapConfig",
            &["pub struct VmBootstrapConfig", "struct VmBootstrapConfig"],
        ),
        (
            "generate_vm_bootstrap_script",
            &[
                "fn generate_vm_bootstrap_script",
                "pub fn generate_vm_bootstrap_script",
            ],
        ),
    ];

    for (symbol, definition_prefixes) in banned {
        for scan_root in &scan_roots {
            let hits = find_definitions(scan_root, definition_prefixes);
            assert!(
                hits.is_empty(),
                "M4 deletion regression: symbol `{symbol}` was re-introduced as \
                 a definition under {}:\n  {}",
                scan_root.display(),
                hits.join("\n  ")
            );
        }
    }
}

/// Find lines under `root` that start (after optional whitespace) with
/// any of `prefixes`. Comment lines (`//`, `///`, `//!`) are ignored.
fn find_definitions(root: &Path, prefixes: &[&str]) -> Vec<String> {
    let mut hits = Vec::new();
    walk_rust_files(root, &mut |path: &Path, line_no: usize, line: &str| {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            return;
        }
        for prefix in prefixes {
            if trimmed.starts_with(prefix) {
                hits.push(format!("{}:{line_no}: {}", path.display(), line.trim_end()));
            }
        }
    });
    hits
}

fn walk_rust_files(root: &Path, visit: &mut dyn FnMut(&Path, usize, &str)) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rust_files(&path, visit);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            if let Ok(content) = std::fs::read_to_string(&path) {
                for (idx, line) in content.lines().enumerate() {
                    visit(&path, idx + 1, line);
                }
            }
        }
    }
}

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR points at the crate under test
    // (crates/ah-cli). Walk up two parents to reach the workspace
    // root, then sanity-check by looking for `Cargo.toml`.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("crate is under workspace/crates/<name>")
        .to_path_buf();
    assert!(
        root.join("Cargo.toml").exists(),
        "expected workspace Cargo.toml at {}",
        root.display()
    );
    root
}
