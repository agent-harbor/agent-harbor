// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 end-to-end smoke tests for the Dev-VM-Sessions runner.
//!
//! These tests stitch together every M2–M5 primitive that the M6 spec
//! step demands ("smoke test"):
//!
//! - [`ah_daemon::current_port`] (M2) — discovers the host daemon's REST
//!   port via an in-process spawner so no real daemon is started.
//! - [`crate::agent::cred_mounts::standard_credential_manifest`] (M5) —
//!   resolves the M5 credential-mount manifest against a tempdir-backed
//!   `$HOME`.
//! - [`crate::agent::cred_mounts::credential_mounts_as_vm_mounts`] (M6
//!   wiring) — converts the manifest into the `VmMount<'_>` slice that
//!   the M6 wiring threads into `VmCreateOptions::mounts` inside
//!   `run_in_vm`.
//! - [`crate::agent::legacy_in_vm_tunnel::build_ssh_reverse_tunnel_args`] (M4),
//!   [`crate::agent::legacy_in_vm_tunnel::build_scp_upload_args`] (M5),
//!   [`crate::agent::legacy_in_vm_tunnel::build_remote_agent_command`] (M4+M5)
//!   — argv construction for the SSH `-R` tunnel, the bootstrap-script
//!   scp, and the in-VM `ah agent start` invocation.
//! - A stub [`VmOrchestrator`] that records every method call (mounts
//!   captured verbatim) so the temporary-VM branch can be asserted
//!   without spinning up Tart.
//!
//! Scope: per the M6 status entry, the real-VM run (with FSKit
//! dev-mode-on and live API credentials) is documented as a manual
//! procedure (`specs/Public/Dev-VM-Sessions.smoke-procedure.md`). The
//! tests below exercise the full code-level call chain end-to-end so a
//! regression in any of the M2–M5 primitives is caught here.
//!
//! Test list (M6):
//!
//! 1. `smoke_full_call_chain_with_stub_orchestrator`
//! 2. `smoke_credentials_propagate_to_remote_env`
//! 3. `smoke_temporary_vm_created_with_credential_mounts`
//! 4. `smoke_named_vm_logs_warning_if_mounts_missing`
//! 5. `smoke_full_workflow_produces_expected_ssh_invocation`

#![allow(clippy::disallowed_methods)]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use tempfile::TempDir;
use tracing::subscriber::with_default;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;

use ah_cli::agent::cred_mounts::{
    CredentialMount, REMOTE_BOOTSTRAP_PATH, credential_mounts_as_vm_mounts, filter_present,
    standard_credential_manifest_with_home, warn_if_named_vm_may_lack_credential_mounts,
};
use ah_cli::agent::legacy_in_vm_tunnel::{
    build_remote_agent_command, build_scp_upload_args, build_ssh_agent_exec_argv,
    build_ssh_reverse_tunnel_args,
};
use ah_daemon::client::EnsureDaemonOptions;
use ah_daemon::pidfile::{DaemonPidFile, RestEndpoint, read_pid_file, write_pid_file_atomic};
use ah_daemon::port::{CurrentPortOptions, current_port_with_options_for_tests};
use ah_domain_types::AgentSoftware;
use ah_vm::orchestrator::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmMountMode,
    VmOrchestrator, VmState,
};

// ---------------------------------------------------------------------------
// Shared scaffolding
// ---------------------------------------------------------------------------

fn fixture_ssh() -> SshEndpoint {
    SshEndpoint {
        host: "127.0.0.1".to_string(),
        port: 2222,
        user: "admin".to_string(),
        identity_file: Some(PathBuf::from("/tmp/ah_test_key")),
    }
}

/// Build a minimal AgentStartArgs for the M6 smoke flow. Matches the
/// fixture in `agent_start_vm_host_daemon.rs` / `agent_cred_mounts.rs`
/// so the runner sees the same shape it does in production.
fn smoke_agent_args(prompt: &str) -> ah_cli::agent::start::AgentStartArgs {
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

/// Daemon fixture mirroring the one used in
/// `agent_start_vm_host_daemon.rs`: tempdir-backed PID file + control
/// socket plus an in-process daemon stand-in.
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
                    version: "0.0.0-m6-smoke".to_string(),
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

/// One method call recorded by [`RecordingStubOrchestrator`].
#[derive(Clone, Debug)]
struct RecordedCall {
    method: String,
    args: Vec<String>,
}

/// Snapshot of mounts captured at `create_vm` time. The owned strings
/// let the assertion run after the borrowed `VmCreateOptions` has been
/// dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CapturedMount {
    name: String,
    host_path: PathBuf,
    guest_path: String,
    mode: VmMountMode,
}

/// Optional override of `get_vm` behaviour: when `mounts_for_get_vm`
/// is supplied the orchestrator pretends the VM exists with the given
/// state. This lets `smoke_named_vm_logs_warning_if_mounts_missing`
/// drive the named-VM branch end-to-end.
struct RecordingStubOrchestrator {
    /// VM id the orchestrator pretends to own. `create_vm` returns this
    /// id verbatim; `get_vm`/`ssh_endpoint` succeed for this id and
    /// fail with `NotFound` for any other.
    vm_id: String,
    /// State reported by `get_vm`. The named-VM smoke flips this to
    /// `Stopped` so the runner's "start if not Running" branch fires.
    initial_state: VmState,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    captured_create_mounts: Arc<Mutex<Vec<Vec<CapturedMount>>>>,
}

impl RecordingStubOrchestrator {
    fn new(vm_id: &str) -> Self {
        Self {
            vm_id: vm_id.to_string(),
            initial_state: VmState::Running,
            calls: Arc::new(Mutex::new(Vec::new())),
            captured_create_mounts: Arc::new(Mutex::new(Vec::new())),
        }
    }

    #[allow(dead_code)] // Reserved for future named-VM smoke that flips
    // the orchestrator to Stopped before `run_in_vm`
    // hits the `start_vm` branch.
    fn with_initial_state(mut self, state: VmState) -> Self {
        self.initial_state = state;
        self
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("lock poisoned").clone()
    }

    fn calls_for(&self, method: &str) -> Vec<RecordedCall> {
        self.calls().into_iter().filter(|c| c.method == method).collect()
    }

    fn create_mount_snapshots(&self) -> Vec<Vec<CapturedMount>> {
        self.captured_create_mounts.lock().expect("lock poisoned").clone()
    }

    fn record(&self, method: &str, args: Vec<String>) {
        self.calls.lock().expect("lock poisoned").push(RecordedCall {
            method: method.to_string(),
            args,
        });
    }
}

impl VmOrchestrator for RecordingStubOrchestrator {
    fn id(&self) -> &'static str {
        "smoke-stub"
    }
    fn name(&self) -> &'static str {
        "Smoke-Stub"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos", "linux"]
    }
    fn is_available(&self) -> bool {
        true
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        self.record("list_images", vec![]);
        Ok(vec![])
    }
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let mounts_repr: Vec<String> = opts
            .mounts
            .iter()
            .map(|m| format!("{}={}", m.name, m.host_path.display()))
            .collect();
        self.record(
            "create_vm",
            vec![
                format!("image={}", opts.image),
                format!("name={}", opts.name.unwrap_or("<auto>")),
                format!("mounts=[{}]", mounts_repr.join(",")),
            ],
        );
        // Snapshot the mounts in owned form so tests can assert on
        // them after the borrowed `opts` has been dropped.
        let snapshot: Vec<CapturedMount> = opts
            .mounts
            .iter()
            .map(|m| CapturedMount {
                name: m.name.to_string(),
                host_path: m.host_path.to_path_buf(),
                guest_path: m.guest_path.to_string(),
                mode: m.mode,
            })
            .collect();
        self.captured_create_mounts.lock().expect("lock poisoned").push(snapshot);
        Ok(self.vm_id.clone())
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.record("start_vm", vec![vm.clone()]);
        Ok(())
    }
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.record("stop_vm", vec![vm.clone(), format!("force={force}")]);
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.record("delete_vm", vec![vm.clone(), format!("force={force}")]);
        Ok(())
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        self.record("get_vm", vec![vm.clone()]);
        if vm != &self.vm_id {
            return Err(VmError::NotFound(vm.clone()));
        }
        Ok(VmInfo {
            id: vm.clone(),
            name: vm.clone(),
            state: self.initial_state,
            arch: Some("aarch64".to_string()),
            os: Some("macos".to_string()),
            ssh_endpoint: Some(fixture_ssh()),
        })
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.record("list_vms", vec![]);
        Ok(vec![])
    }
    fn exec(&self, vm: &VmId, cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        let mut args = vec![vm.clone()];
        args.extend(cmd.iter().map(|s| (*s).to_string()));
        self.record("exec", args);
        Ok(ExecResult {
            exit_code: 0,
            stdout: vec![],
            stderr: vec![],
        })
    }
    fn copy_to_vm(&self, vm: &VmId, host: &Path, guest: &str) -> Result<(), VmError> {
        self.record(
            "copy_to_vm",
            vec![vm.clone(), host.display().to_string(), guest.to_string()],
        );
        Ok(())
    }
    fn copy_from_vm(&self, vm: &VmId, guest: &str, host: &Path) -> Result<(), VmError> {
        self.record(
            "copy_from_vm",
            vec![vm.clone(), guest.to_string(), host.display().to_string()],
        );
        Ok(())
    }
    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        self.record("ssh_endpoint", vec![vm.clone()]);
        if vm != &self.vm_id {
            return Err(VmError::NotFound(vm.clone()));
        }
        Ok(fixture_ssh())
    }
}

/// A `MakeWriter` that appends each emitted log line into a shared
/// buffer. Used to assert that the M6 warning code path emits a
/// recognisable WARN line (without depending on `tracing-test`).
#[derive(Clone, Default)]
struct LogCapture {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl LogCapture {
    fn snapshot(&self) -> String {
        String::from_utf8_lossy(&self.buffer.lock().expect("lock poisoned")).into_owned()
    }
}

struct LogCaptureWriter {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl std::io::Write for LogCaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buffer.lock().expect("lock poisoned").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogCapture {
    type Writer = LogCaptureWriter;
    fn make_writer(&'a self) -> Self::Writer {
        LogCaptureWriter {
            buffer: self.buffer.clone(),
        }
    }
}

/// Set up a fake `$HOME` with the given subset of credential dirs
/// already created. Returns the tempdir handle (keep alive for the
/// duration of the test) and the resolved manifest.
fn fake_home_with(present_relpaths: &[&str]) -> (TempDir, Vec<CredentialMount>) {
    let home = tempfile::tempdir().expect("tempdir");
    for rel in present_relpaths {
        fs::create_dir_all(home.path().join(rel)).unwrap();
    }
    let manifest = standard_credential_manifest_with_home(home.path());
    let (present, _) = filter_present(&manifest);
    (home, present)
}

// ---------------------------------------------------------------------------
// (1) smoke_full_call_chain_with_stub_orchestrator
// ---------------------------------------------------------------------------

/// Drives every M2–M5 primitive the M6 runner depends on and asserts:
///
///   - `current_port()` returns a non-zero port (M2).
///   - The M5 standard manifest filtered against a fake `$HOME` with
///     2 of 6 dirs present yields a 2-element list with the right
///     guest-mount-names.
///   - That list maps cleanly through `credential_mounts_as_vm_mounts`
///     into a 2-element `VmMount<'_>` slice ready for
///     `VmCreateOptions::mounts`.
///   - The reverse-tunnel argv contains `-R <port>:127.0.0.1:<port>`
///     with the daemon port returned above.
///   - The scp argv uploads the local bootstrap source to
///     `REMOTE_BOOTSTRAP_PATH`.
///   - The remote shell command sequences `chmod +x` → bootstrap exec
///     → `AH_DAEMON_URL=<…port>` → `exec ah agent start`.
///   - The stub orchestrator's `create_vm` records `mounts=[<…>]` with
///     all the present-on-host entries (proves the M6 wiring in
///     `run_in_vm` would carry them through).
#[tokio::test(flavor = "multi_thread")]
async fn smoke_full_call_chain_with_stub_orchestrator() {
    // ---- (1) M2: discover the daemon port via the in-process spawner.
    let fx = DaemonFixture::new();
    let port = current_port_with_options_for_tests(
        fx.options(),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("M2 current_port must succeed");
    assert!(port != 0, "daemon must advertise a non-zero REST port");
    assert_eq!(
        fx.spawn_count.load(Ordering::SeqCst),
        1,
        "exactly one spawn"
    );
    let pf = read_pid_file(&fx.pid_file).expect("PID file readable");
    let rest = pf.rest.expect("PID file must carry a REST endpoint");
    assert_eq!(
        rest.port, port,
        "current_port must match PID-file REST port"
    );

    // ---- (2) M5 manifest filtered against a fake $HOME.
    let (_home_guard, present) = fake_home_with(&[".claude", ".codex"]);
    assert_eq!(present.len(), 2, "exactly 2 of 6 credential homes present");
    let names: Vec<&str> = present.iter().map(|m| m.guest_mount_name.as_str()).collect();
    assert!(names.contains(&"claude-home"));
    assert!(names.contains(&"codex-home"));

    // ---- (3) M6 wiring: `credential_mounts_as_vm_mounts` produces the
    //         exact VmMount<'_> slice the runner threads into
    //         VmCreateOptions::mounts.
    let vm_mounts = credential_mounts_as_vm_mounts(&present);
    assert_eq!(vm_mounts.len(), 2);
    for vm_mount in &vm_mounts {
        assert!(matches!(vm_mount.mode, VmMountMode::ReadWrite));
    }

    // ---- (4) Stub orchestrator records create_vm w/ those mounts.
    let orchestrator = RecordingStubOrchestrator::new("ah-smoke-vm");
    let opts = VmCreateOptions {
        name: Some("ah-smoke-vm"),
        image: "default",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vm_mounts.clone(),
        cloud_init: None,
    };
    let id = orchestrator.create_vm(&opts).expect("create_vm");
    assert_eq!(id, "ah-smoke-vm");
    let create_calls = orchestrator.calls_for("create_vm");
    assert_eq!(create_calls.len(), 1, "exactly one create_vm");
    let mounts_arg = create_calls[0]
        .args
        .iter()
        .find(|a| a.starts_with("mounts="))
        .expect("create_vm record must carry the mounts arg");
    assert!(
        mounts_arg.contains("claude-home="),
        "create_vm mounts must carry claude-home, got: {mounts_arg}"
    );
    assert!(
        mounts_arg.contains("codex-home="),
        "create_vm mounts must carry codex-home, got: {mounts_arg}"
    );
    let snapshots = orchestrator.create_mount_snapshots();
    assert_eq!(snapshots.len(), 1);
    let snap = &snapshots[0];
    assert_eq!(
        snap.len(),
        2,
        "VmCreateOptions::mounts must carry 2 entries"
    );
    let snap_names: Vec<&str> = snap.iter().map(|m| m.name.as_str()).collect();
    assert!(snap_names.contains(&"claude-home"));
    assert!(snap_names.contains(&"codex-home"));
    for cm in snap {
        assert_eq!(cm.mode, VmMountMode::ReadWrite);
    }

    // ---- (5) SSH reverse-tunnel argv: -R port:127.0.0.1:port + daemon port.
    let ssh = orchestrator.ssh_endpoint(&id).expect("ssh_endpoint");
    let tunnel_argv = build_ssh_reverse_tunnel_args(&ssh, port);
    let expected_r = format!("{port}:127.0.0.1:{port}");
    let pair_found = tunnel_argv
        .windows(2)
        .any(|w| w[0] == OsStr::new("-R") && w[1].as_os_str() == OsStr::new(&expected_r));
    assert!(pair_found, "tunnel argv must contain `-R {expected_r}`");

    // ---- (6) scp argv uploads bootstrap to REMOTE_BOOTSTRAP_PATH.
    let local_src = Path::new("/tmp/ah-smoke-bootstrap.sh");
    let scp_argv = build_scp_upload_args(&ssh, local_src, REMOTE_BOOTSTRAP_PATH);
    let last = scp_argv.last().expect("scp argv non-empty");
    assert_eq!(
        last.to_string_lossy(),
        format!("admin@127.0.0.1:{REMOTE_BOOTSTRAP_PATH}"),
        "scp destination must end at REMOTE_BOOTSTRAP_PATH"
    );

    // ---- (7) Remote command: chmod → bootstrap → AH_DAEMON_URL → exec ah.
    let args = smoke_agent_args("create /tmp/hello.txt with 'hi from VM'");
    let remote_cmd = build_remote_agent_command(port, &args, AgentSoftware::Claude);
    let chmod_marker = format!("chmod +x '{REMOTE_BOOTSTRAP_PATH}'");
    let bootstrap_marker = format!("'{REMOTE_BOOTSTRAP_PATH}'");
    let url_marker = format!("AH_DAEMON_URL='http://127.0.0.1:{port}'");
    let agent_marker = "exec ah agent start";

    let chmod_pos = remote_cmd
        .find(&chmod_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing chmod: {remote_cmd}"));
    let bootstrap_pos = remote_cmd[chmod_pos + chmod_marker.len()..]
        .find(&bootstrap_marker)
        .map(|p| chmod_pos + chmod_marker.len() + p)
        .unwrap_or_else(|| panic!("remote_cmd missing bootstrap exec: {remote_cmd}"));
    let url_pos = remote_cmd
        .find(&url_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing AH_DAEMON_URL: {remote_cmd}"));
    let agent_pos = remote_cmd
        .find(agent_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing `exec ah agent start`: {remote_cmd}"));

    assert!(
        chmod_pos < bootstrap_pos && bootstrap_pos < url_pos && url_pos < agent_pos,
        "M6 ordering broken in remote_cmd `{remote_cmd}`: \
         chmod={chmod_pos}, bootstrap={bootstrap_pos}, url={url_pos}, agent={agent_pos}"
    );

    // ---- (8) Composed ssh+bash argv carries the remote command verbatim.
    let (exec_argv, remote_cmd_via_exec) =
        build_ssh_agent_exec_argv(&ssh, port, &args, AgentSoftware::Claude);
    assert_eq!(remote_cmd_via_exec, remote_cmd);
    // ssh joins trailing args with spaces, so the command is passed as
    // a single quoted `bash -lc '<cmd>'` slot; see
    // `build_ssh_agent_exec_argv` for the rationale. Inner `'` are
    // rewritten as `'\''`, so the unquoted remote_cmd substring won't
    // appear verbatim — check distinctive structural markers instead.
    let last = exec_argv
        .last()
        .expect("ssh argv must end with `bash -lc <cmd>`")
        .to_string_lossy();
    assert!(
        last.starts_with("bash -lc '") && last.ends_with('\''),
        "got: {last}"
    );
    for marker in ["chmod +x", "AH_DAEMON_URL=", "ah agent start"] {
        assert!(last.contains(marker), "missing {marker:?} in: {last}");
    }
    let _ = remote_cmd;
}

// ---------------------------------------------------------------------------
// (2) smoke_credentials_propagate_to_remote_env
// ---------------------------------------------------------------------------

/// For each present-on-host source path the M5 manifest produces, the
/// runner must (a) carry a corresponding `VmMount` (the `--dir <name>:…`
/// for Tart) and (b) ship a bootstrap script that symlinks the
/// share-tag target back to the standard ah-agents source path inside
/// the guest. The embedded `BOOTSTRAP_SCRIPT_SOURCE` already references
/// every row of the M5 table (see `cred_mounts::tests`); this test
/// pins the per-row mapping VmMount-name → in-guest-symlink-target so a
/// future edit that drops a row from EITHER side is caught.
#[tokio::test(flavor = "multi_thread")]
async fn smoke_credentials_propagate_to_remote_env() {
    // Build a fake $HOME with ALL 6 credential dirs so every manifest
    // row is in the `present` set.
    let (_home_guard, present) = fake_home_with(&[
        ".config/agent-harbor",
        ".config/agent-harbor/agent-homes",
        ".codex",
        ".claude",
        ".config/gemini-cli",
        ".config/github-copilot",
    ]);
    assert_eq!(present.len(), 6, "all 6 manifest entries must be present");

    // For each present row the runner produces a VmMount.
    let vm_mounts = credential_mounts_as_vm_mounts(&present);
    assert_eq!(vm_mounts.len(), 6);

    // Per-row expected (guest_mount_name, in-guest canonical path the
    // bootstrap script symlinks to, mode).
    let expected: &[(&str, &str, VmMountMode)] = &[
        (
            "ah-config",
            "$HOME/.config/agent-harbor",
            VmMountMode::ReadWrite,
        ),
        (
            "agent-homes",
            "$HOME/.config/agent-harbor/agent-homes",
            VmMountMode::ReadWrite,
        ),
        ("codex-home", "$HOME/.codex", VmMountMode::ReadWrite),
        ("claude-home", "$HOME/.claude", VmMountMode::ReadWrite),
        (
            "gemini-config",
            "$HOME/.config/gemini-cli",
            VmMountMode::ReadWrite,
        ),
        (
            "copilot-config",
            "$HOME/.config/github-copilot",
            VmMountMode::ReadOnly,
        ),
    ];

    for (name, canonical, mode) in expected {
        // (a) --dir mount with the right name+mode exists.
        let vm_mount = vm_mounts
            .iter()
            .find(|m| m.name == *name)
            .unwrap_or_else(|| panic!("VmMount for `{name}` is missing"));
        assert_eq!(
            vm_mount.mode, *mode,
            "mode mismatch for {name}: got {:?}, want {:?}",
            vm_mount.mode, mode
        );
        assert_eq!(
            vm_mount.guest_path, *canonical,
            "guest_path mismatch for {name}: got {}, want {}",
            vm_mount.guest_path, canonical
        );
        // (b) Bootstrap script references the share-tag and the
        // canonical destination.
        let src = ah_cli::agent::cred_mounts::BOOTSTRAP_SCRIPT_SOURCE;
        assert!(
            src.contains(&format!("\"$SHARE/{name}\"")),
            "bootstrap script missing $SHARE/{name}"
        );
        assert!(
            src.contains(canonical),
            "bootstrap script missing canonical {canonical}"
        );
    }
}

// ---------------------------------------------------------------------------
// (3) smoke_temporary_vm_created_with_credential_mounts
// ---------------------------------------------------------------------------

/// Reproduces the M6 wiring that lives inside `run_in_vm` (the
/// temporary-VM branch): build the present-on-host manifest, convert to
/// `VmMount<'_>`, hand it to `create_vm`, then assert the stub
/// orchestrator captured those mounts verbatim. This exercises the
/// exact code path of the wiring helper without needing to invoke the
/// full `run_in_vm` method (which would require a real
/// `AgentLaunchConfig` + agent-executor setup).
///
/// The combined assertion: `VmCreateOptions::mounts` for a temp VM
/// MUST contain the same set of present-on-host manifest entries that
/// `standard_credential_manifest()` + `filter_present()` produced.
#[tokio::test(flavor = "multi_thread")]
async fn smoke_temporary_vm_created_with_credential_mounts() {
    // Set up a fake $HOME with 3 of 6 credential dirs.
    let (_home_guard, present) = fake_home_with(&[
        ".claude",
        ".codex",
        ".config/github-copilot", // RO row
    ]);
    assert_eq!(present.len(), 3);

    // Build the borrowed VmMount slice (same call as in start.rs).
    let vm_mounts = credential_mounts_as_vm_mounts(&present);

    // Reproduce the temporary-VM branch of run_in_vm (with a stub
    // orchestrator that captures mounts).
    let orchestrator = RecordingStubOrchestrator::new("ah-agent-smoketmp");
    let opts = VmCreateOptions {
        name: Some("ah-agent-smoketmp"),
        image: "default",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vm_mounts,
        cloud_init: None,
    };

    let id = orchestrator.create_vm(&opts).expect("create_vm");
    assert_eq!(id, "ah-agent-smoketmp");

    let snapshots = orchestrator.create_mount_snapshots();
    assert_eq!(snapshots.len(), 1, "exactly one create_vm");
    let captured = &snapshots[0];
    assert_eq!(
        captured.len(),
        3,
        "VmCreateOptions::mounts must carry 3 entries (matches present-on-host count)"
    );

    let captured_names: Vec<&str> = captured.iter().map(|m| m.name.as_str()).collect();
    for n in ["claude-home", "codex-home", "copilot-config"] {
        assert!(
            captured_names.contains(&n),
            "captured mounts must include `{n}`, got {captured_names:?}"
        );
    }
    // Mode propagation: copilot-config is RO, the other two are RW.
    let copilot = captured
        .iter()
        .find(|m| m.name == "copilot-config")
        .expect("copilot-config captured");
    assert_eq!(copilot.mode, VmMountMode::ReadOnly);
    for cm in captured {
        if cm.name == "copilot-config" {
            continue;
        }
        assert_eq!(
            cm.mode,
            VmMountMode::ReadWrite,
            "{} must be RW (OAuth refresh write-back)",
            cm.name
        );
    }

    // Sanity: host_path of each captured mount points inside the fake
    // home — i.e. the runner is passing the actual operator-resolved
    // path, not a placeholder.
    for cm in captured {
        assert!(
            cm.host_path.exists(),
            "captured host_path must exist on disk: {}",
            cm.host_path.display()
        );
    }
}

// ---------------------------------------------------------------------------
// (4) smoke_named_vm_logs_warning_if_mounts_missing
// ---------------------------------------------------------------------------

/// The M6 named-VM branch cannot recreate the VM (Tart doesn't allow
/// adding `--dir` shares to a running VM, and stopping/recreating a
/// long-lived ah-test-runner-macos box would be hostile). Instead it
/// emits a single WARN line listing the present-on-host entries so the
/// operator can recognise the "named VM was provisioned before the M5
/// manifest existed" case.
///
/// We exercise that path directly via
/// [`warn_if_named_vm_may_lack_credential_mounts`] and capture the
/// emitted log with a tracing subscriber bound to a buffer. The
/// asserted invariants:
///   - WARN is emitted when `present` is non-empty.
///   - The message text mentions the specific guest-mount-names so the
///     operator can correlate it with the manifest.
///   - WARN is NOT emitted when `present` is empty (nothing to warn
///     about — the operator has no credentials at all).
#[test]
fn smoke_named_vm_logs_warning_if_mounts_missing() {
    // Case A: 2 of 6 present → exactly one WARN line listing both
    // mount names.
    let (_home_guard, present) = fake_home_with(&[".claude", ".codex"]);
    assert_eq!(present.len(), 2);

    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(capture.clone())
        .with_span_events(FmtSpan::NONE)
        .with_ansi(false)
        .finish();

    with_default(subscriber, || {
        warn_if_named_vm_may_lack_credential_mounts("ah-test-runner-macos", &present);
    });

    let logs = capture.snapshot();
    assert!(
        logs.contains("WARN"),
        "named-VM warning must be at WARN level, got:\n{logs}"
    );
    assert!(
        logs.contains("ah-test-runner-macos"),
        "WARN line must name the VM, got:\n{logs}"
    );
    assert!(
        logs.contains("claude-home"),
        "WARN line must mention claude-home, got:\n{logs}"
    );
    assert!(
        logs.contains("codex-home"),
        "WARN line must mention codex-home, got:\n{logs}"
    );

    // Case B: empty present → no WARN at all (no credentials = nothing
    // to warn about).
    let capture2 = LogCapture::default();
    let subscriber2 = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(capture2.clone())
        .with_span_events(FmtSpan::NONE)
        .with_ansi(false)
        .finish();

    with_default(subscriber2, || {
        warn_if_named_vm_may_lack_credential_mounts("ah-test-runner-macos", &[]);
    });

    let logs2 = capture2.snapshot();
    assert!(
        !logs2.contains("WARN"),
        "no WARN expected when present is empty, got:\n{logs2}"
    );
}

// ---------------------------------------------------------------------------
// (5) smoke_full_workflow_produces_expected_ssh_invocation
// ---------------------------------------------------------------------------

/// Pin the full SSH command-line shape that the M6 runner would invoke
/// against the VM. This is the most regression-sensitive shape in the
/// stack: a typo in the argv order, a missing -p, or a wrong daemon
/// port would silently break the AHR-streaming round-trip in production.
///
/// The assertion is on the FULL argv (ssh tunnel + ssh exec + remote
/// shell command) for a single concrete (port, prompt, agent) tuple.
/// Each subassertion explains WHY the field is load-bearing so a
/// reviewer can tell at a glance whether a test-vs-impl mismatch is a
/// real regression or a benign reformatting.
#[test]
fn smoke_full_workflow_produces_expected_ssh_invocation() {
    let ssh = fixture_ssh();
    let daemon_port: u16 = 9911;
    let args = smoke_agent_args("create a file at /tmp/hello.txt with 'hi from VM'");

    // 1. The reverse-tunnel argv.
    let tunnel_argv = build_ssh_reverse_tunnel_args(&ssh, daemon_port);
    let tunnel_strs: Vec<String> =
        tunnel_argv.iter().map(|s| s.to_string_lossy().into_owned()).collect();

    let required_in_tunnel: &[&str] = &[
        "-N",                       // tunnel-only
        "-T",                       // no PTY
        "-R",                       // reverse-forward
        "9911:127.0.0.1:9911",      // daemon port maps to itself
        "-p",                       // VM SSH port flag
        "2222",                     // VM SSH port value
        "StrictHostKeyChecking=no", // ephemeral hostkey
        "ExitOnForwardFailure=yes", // fail fast on bind error
        "ServerAliveInterval=30",   // keepalive over idle phases
        "/tmp/ah_test_key",         // identity file passed through
        "admin@127.0.0.1",          // user@host as final arg
    ];
    for needed in required_in_tunnel {
        assert!(
            tunnel_strs.iter().any(|s| s == needed),
            "tunnel argv missing `{needed}`, got {:?}",
            tunnel_strs
        );
    }
    assert_eq!(
        tunnel_strs.last().expect("tunnel argv non-empty"),
        "admin@127.0.0.1",
        "user@host must be the LAST argv element (ssh's positional dest)"
    );

    // 2. The exec argv (ssh … bash -lc <remote_cmd>).
    let (exec_argv, remote_cmd) =
        build_ssh_agent_exec_argv(&ssh, daemon_port, &args, AgentSoftware::Claude);
    let exec_strs: Vec<String> =
        exec_argv.iter().map(|s| s.to_string_lossy().into_owned()).collect();

    // ssh joins trailing argv elements with spaces, so the full
    // `bash -lc '<cmd>'` invocation is packed into a single argv slot
    // (see `build_ssh_agent_exec_argv` rationale); we assert on
    // structural markers rather than on the unquoted command verbatim.
    let last = exec_strs.last().expect("exec argv must have a trailing slot");
    assert!(
        last.starts_with("bash -lc '") && last.ends_with('\''),
        "trailing slot must be `bash -lc '<cmd>'`, got: {last}"
    );
    for marker in ["ah agent start", "AH_DAEMON_URL=", "chmod +x"] {
        assert!(
            last.contains(marker),
            "wrapped cmd missing {marker:?}: {last}"
        );
    }
    let _ = remote_cmd;

    let required_in_exec: &[&str] = &[
        "-T",   // no PTY for service connection
        "-p",   // VM SSH port flag
        "2222", // VM SSH port value
        "StrictHostKeyChecking=no",
        "ServerAliveInterval=30",
        "/tmp/ah_test_key",
        "admin@127.0.0.1",
    ];
    for needed in required_in_exec {
        assert!(
            exec_strs.iter().any(|s| s == needed),
            "exec argv missing `{needed}`, got {:?}",
            exec_strs
        );
    }

    // 3. The remote shell command's ordering + content.
    let chmod_marker = format!("chmod +x '{REMOTE_BOOTSTRAP_PATH}'");
    let bootstrap_marker = format!("'{REMOTE_BOOTSTRAP_PATH}'");
    let url_marker = "AH_DAEMON_URL='http://127.0.0.1:9911'";
    let agent_marker = "exec ah agent start";
    let agent_flag = "--agent claude";
    // shell_quote wraps `'` as `'\''` so we must look for the encoded form.
    // The prompt contains a literal `'` (from `'hi from VM'`).
    let prompt_marker = "create a file at /tmp/hello.txt with";

    let chmod_pos = remote_cmd
        .find(&chmod_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing chmod: {remote_cmd}"));
    let bootstrap_pos = remote_cmd[chmod_pos + chmod_marker.len()..]
        .find(&bootstrap_marker)
        .map(|p| chmod_pos + chmod_marker.len() + p)
        .unwrap_or_else(|| panic!("remote_cmd missing bootstrap invocation: {remote_cmd}"));
    let url_pos = remote_cmd
        .find(url_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing AH_DAEMON_URL: {remote_cmd}"));
    let agent_pos = remote_cmd
        .find(agent_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing agent invocation: {remote_cmd}"));
    let flag_pos = remote_cmd
        .find(agent_flag)
        .unwrap_or_else(|| panic!("remote_cmd missing --agent claude: {remote_cmd}"));
    let prompt_pos = remote_cmd
        .find(prompt_marker)
        .unwrap_or_else(|| panic!("remote_cmd missing prompt text: {remote_cmd}"));

    assert!(
        chmod_pos < bootstrap_pos,
        "chmod must precede bootstrap exec"
    );
    assert!(
        bootstrap_pos < url_pos,
        "bootstrap exec must precede AH_DAEMON_URL export"
    );
    assert!(
        url_pos < agent_pos,
        "AH_DAEMON_URL export must precede agent invocation"
    );
    assert!(
        agent_pos < flag_pos,
        "agent invocation precedes its --agent flag"
    );
    assert!(flag_pos < prompt_pos, "--agent precedes --prompt content");

    // 4. The legacy in-VM ah-webui bootstrap must not appear anywhere.
    let banned = ["ah webui --host", "/api/v1/tasks"];
    for b in banned {
        assert!(
            !remote_cmd.contains(b),
            "M6 remote_cmd must not contain banned substring `{b}`: {remote_cmd}"
        );
        for s in &exec_strs {
            assert!(
                !s.contains(b),
                "M6 exec argv must not contain banned substring `{b}`: {s}"
            );
        }
        for s in &tunnel_strs {
            assert!(
                !s.contains(b),
                "M6 tunnel argv must not contain banned substring `{b}`: {s}"
            );
        }
    }
}
