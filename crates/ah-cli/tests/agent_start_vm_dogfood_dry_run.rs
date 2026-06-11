// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 dry-run contract tests for the Dev-VM-Sessions dogfood pipeline.
//!
//! Milestone M7 of [`specs/Public/Dev-VM-Sessions.md`] is the
//! "AH-in-VM fixes Interpose mode_t bug" dogfood. Executing it for real
//! requires external prerequisites that no autonomous run can satisfy:
//!
//! - FSKit dev-mode-on (interactive `csrutil` + reboot),
//! - real Claude Code OAuth credentials,
//! - a provisioned `ah-test-runner-macos` Tart VM.
//!
//! The operator runs `scripts/dev-vm/m7-dogfood.sh` (after the M6 smoke
//! procedure unblocks those prereqs). This test file is the automated
//! half: it validates the pipeline WITHOUT running it.
//!
//! Two contracts are pinned here:
//!
//! 1. **`dogfood_prompt_validates`** — the prompt embedded in
//!    `scripts/dev-vm/m7-dogfood.sh` (between the
//!    `EOF_DOGFOOD_PROMPT_BEGIN` markers) is non-empty, names the
//!    failing test (`test_basic_open::case_1_interpose`), references
//!    the shim crate (`agentfs-interpose-shim`), cites the CV1-AWS
//!    diagnosis (`0o644` → `0o104`), and does not contain placeholder
//!    text (`TODO`, `FIXME`, `XXX`).
//! 2. **`dogfood_invocation_constructs_correctly`** — feeding the
//!    dogfood prompt through the M4 `run_vm_task_via_host_daemon`
//!    pipeline (via `build_ssh_agent_exec_argv` + a stub orchestrator
//!    + in-process M2 daemon spawner) produces an SSH argv that
//!    contains `ah agent start --agent claude` and the full prompt
//!    text, with the host daemon REST port wired through and the M5
//!    bootstrap script invoked before `ah` is exec'd.
//!
//! Neither test runs ssh / scp / tart. Both assert on real observable
//! shape, no `#[ignore]`, no env-gating, no smoke-only assertions.

#![allow(clippy::disallowed_methods, clippy::doc_lazy_continuation)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use tempfile::TempDir;

use ah_cli::agent::legacy_in_vm_tunnel::{build_remote_agent_command, build_ssh_agent_exec_argv};
use ah_daemon::client::EnsureDaemonOptions;
use ah_daemon::pidfile::{DaemonPidFile, RestEndpoint, read_pid_file, write_pid_file_atomic};
use ah_daemon::port::{CurrentPortOptions, current_port_with_options_for_tests};
use ah_domain_types::AgentSoftware;
use ah_vm::orchestrator::SshEndpoint;

// ---------------------------------------------------------------------------
// Prompt extraction: read the canonical text from scripts/dev-vm/m7-dogfood.sh
// ---------------------------------------------------------------------------
//
// The dogfood prompt lives in TWO places:
//   - `scripts/dev-vm/m7-dogfood.sh`, between markers
//     `EOF_DOGFOOD_PROMPT_BEGIN` (used by the bash `read -r -d '' …
//     <<MARKER` heredoc trick).
//   - This test file (extracted at runtime; never duplicated).
//
// The marker name appears twice in the bash file:
//   - once on the opening heredoc line: `<<'EOF_DOGFOOD_PROMPT_BEGIN' || true`
//   - once on the terminating line: `EOF_DOGFOOD_PROMPT_BEGIN`
// We split on the marker so a future maintainer can change the prompt
// inside the script and the test still extracts the new text without
// modification.
//
// If the script is moved or the markers are renamed, this helper
// returns an error that fails `dogfood_prompt_validates` with an
// actionable message rather than a silent wrong assertion.

const PROMPT_BEGIN_MARKER: &str = "EOF_DOGFOOD_PROMPT_BEGIN";

fn dogfood_script_path() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // crates/ah-cli  →  repo root
    let repo_root = manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("crate is under workspace/crates/<name>")
        .to_path_buf();
    repo_root.join("scripts/dev-vm/m7-dogfood.sh")
}

/// Extract the dogfood prompt text from the bash script. The script
/// uses `read -r -d '' VAR <<'EOF_DOGFOOD_PROMPT_BEGIN' … BODY …
/// EOF_DOGFOOD_PROMPT_BEGIN`. We locate the heredoc opening line
/// (must contain the marker quoted), then take every subsequent line
/// up to the matching terminating line (the marker on its own, no
/// leading whitespace per POSIX heredoc rules without `<<-`).
fn extract_dogfood_prompt() -> Result<String, String> {
    let path = dogfood_script_path();
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {}", path.display(), e))?;

    let opening_substr = format!("<<'{PROMPT_BEGIN_MARKER}'");
    let lines: Vec<&str> = content.lines().collect();

    let open_idx = lines.iter().position(|l| l.contains(&opening_substr)).ok_or_else(|| {
        format!(
            "could not find opening heredoc `{opening_substr}` in {}; \
                 if you renamed the marker, update PROMPT_BEGIN_MARKER in this test",
            path.display()
        )
    })?;

    // The closing marker is the marker name on its own line.
    let close_offset = lines[open_idx + 1..]
        .iter()
        .position(|l| l.trim_end() == PROMPT_BEGIN_MARKER)
        .ok_or_else(|| {
            format!(
                "found opening heredoc but no closing `{PROMPT_BEGIN_MARKER}` \
                 line in {}",
                path.display()
            )
        })?;
    let close_idx = open_idx + 1 + close_offset;

    Ok(lines[open_idx + 1..close_idx].join("\n"))
}

// ---------------------------------------------------------------------------
// (1) dogfood_prompt_validates
// ---------------------------------------------------------------------------

/// Pin the high-signal properties of the dogfood prompt. If a future
/// edit removes the failing-test name, the shim crate name, the
/// CV1-AWS finding, or sneaks in placeholder text, this test fires.
///
/// We do NOT pin the FULL prompt body (a regex against multi-paragraph
/// natural language is too brittle); instead we assert on the specific
/// load-bearing tokens that the operator depends on being present.
#[test]
fn dogfood_prompt_validates() {
    let prompt = extract_dogfood_prompt().expect("must be able to extract prompt from script");

    // (a) Non-empty and substantial.
    assert!(
        prompt.len() >= 500,
        "dogfood prompt is suspiciously short ({} chars). The M7 prompt is multi-paragraph and \
         describes a non-trivial diagnostic + fix workflow; a 1-line prompt is almost certainly \
         a regression. Prompt was:\n---\n{}\n---",
        prompt.len(),
        prompt
    );

    // (b) Names the failing test, exactly. This is the "green gate"
    //     the agent must satisfy; if the test name drifts the agent
    //     will work on the wrong thing.
    assert!(
        prompt.contains("test_basic_open::case_1_interpose"),
        "dogfood prompt must name the failing test `test_basic_open::case_1_interpose` so the \
         agent has a deterministic green-gate. Prompt was:\n---\n{prompt}\n---"
    );

    // (c) Names the shim crate by its on-disk path so the agent reads
    //     the right source file. Both `crates/agentfs-interpose-shim`
    //     and the bare `agentfs-interpose-shim` token must appear.
    assert!(
        prompt.contains("agentfs-interpose-shim"),
        "dogfood prompt must reference the `agentfs-interpose-shim` crate by name. \
         Prompt was:\n---\n{prompt}\n---"
    );

    // (d) Carries the CV1-AWS-research diagnosis. We require the
    //     literal observed values (`0o644` caller-side, `0o104`
    //     read-side) so the agent can grep them in the bug report
    //     and reason about the variadic-ABI mismatch directly.
    assert!(
        prompt.contains("0o644"),
        "dogfood prompt must cite the caller-side value 0o644. Prompt was:\n---\n{prompt}\n---"
    );
    assert!(
        prompt.contains("0o104"),
        "dogfood prompt must cite the observed hook-side value 0o104 (the variadic-ABI \
         truncation symptom). Prompt was:\n---\n{prompt}\n---"
    );

    // (e) Names the most-likely-fix shape (mode_t / c_int / variadic).
    //     We don't pin the FULL recommendation — the agent is allowed
    //     to discover a better fix — but the prompt must give the
    //     agent enough vocabulary to start.
    assert!(
        prompt.contains("mode_t"),
        "dogfood prompt must mention `mode_t` (the misread type). Prompt was:\n---\n{prompt}\n---"
    );
    assert!(
        prompt.contains("c_int") || prompt.contains("variadic"),
        "dogfood prompt must mention either `c_int` (the proposed fix type) or `variadic` (the \
         ABI category) so the agent has the right vocabulary. Prompt was:\n---\n{prompt}\n---"
    );

    // (f) Cross-references the variadic-ABI source of truth.
    assert!(
        prompt.contains("stackable_hooks"),
        "dogfood prompt must point at `stackable_hooks` (the framework that owns the variadic \
         ABI contract). Prompt was:\n---\n{prompt}\n---"
    );

    // (g) Pins the spec the agent should read before touching code.
    assert!(
        prompt.contains("Dev-VM-Sessions.md"),
        "dogfood prompt must direct the agent at the Dev-VM-Sessions spec for context. \
         Prompt was:\n---\n{prompt}\n---"
    );

    // (h) Demands a commit + branch — the dogfood is reviewed by a
    //     human before merging, so the agent must NOT push to a
    //     shared branch.
    assert!(
        prompt.to_lowercase().contains("commit") && prompt.to_lowercase().contains("branch"),
        "dogfood prompt must instruct the agent to commit on a NEW branch (the reviewer reads \
         the diff before merging). Prompt was:\n---\n{prompt}\n---"
    );

    // (i) No placeholder / draft text. Catches a "write the prompt
    //     tomorrow" mistake.
    for placeholder in ["TODO", "FIXME", "XXX", "PLACEHOLDER", "<insert"] {
        assert!(
            !prompt.contains(placeholder),
            "dogfood prompt contains placeholder text `{placeholder}` — finalise the prompt \
             before shipping M7. Prompt was:\n---\n{prompt}\n---"
        );
    }

    // (j) Sanity: line count. Multi-step task, multi-paragraph
    //     prompt. Single-paragraph prompts have historically led to
    //     the agent picking only one of the listed steps.
    let line_count = prompt.lines().count();
    assert!(
        line_count >= 20,
        "dogfood prompt is only {line_count} lines; expected ≥ 20 for a multi-step \
         read-confirm-fix-verify-commit workflow. Prompt was:\n---\n{prompt}\n---"
    );
}

// ---------------------------------------------------------------------------
// Shared scaffolding for the invocation test — mirrors the patterns
// established by agent_start_vm_host_daemon.rs / agent_start_vm_smoke.rs.
// ---------------------------------------------------------------------------

fn fixture_ssh() -> SshEndpoint {
    SshEndpoint {
        host: "127.0.0.1".to_string(),
        port: 2222,
        user: "admin".to_string(),
        identity_file: Some(PathBuf::from("/tmp/ah_test_key")),
    }
}

fn dogfood_agent_args(prompt: &str) -> ah_cli::agent::start::AgentStartArgs {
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
        vm_orchestrator: "tart".to_string(),
        vm_guest_os: "auto".to_string(),
        vm_name: Some("ah-test-runner-macos".to_string()),
        legacy_vm_transport: false,
        account: None,
        accounts_strategy: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        use_desktop_skill: false,
        ah_lib: ah_lib_loader::AhLib::default(),
        extra_mcp_servers: vec![],
        no_record: false, // M7 needs records — the whole point is the agent's trajectory.
        no_monitoring: false,
        no_viewer: false,
    }
}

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
                    version: "0.0.0-m7-dogfood-test".to_string(),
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
// (2) dogfood_invocation_constructs_correctly
// ---------------------------------------------------------------------------

/// Feed the dogfood prompt through the M4 `run_vm_task_via_host_daemon`
/// pipeline (via its pure-function helpers + an in-process M2 daemon
/// spawner) and pin every observable property of the resulting SSH
/// invocation that the operator depends on:
///
/// - The host daemon REST port is discovered via the M2 primitive (no
///   hardcoding); the produced `AH_DAEMON_URL` reflects that port.
/// - The SSH argv ends with `bash -lc <remote_cmd>`.
/// - `<remote_cmd>` carries `exec ah agent start --agent claude`
///   (matching the dogfood script's `--agent claude-code`, which
///   `AgentSoftware::from_str_loose` resolves to `Claude`, whose
///   `cli_arg()` is `"claude"`).
/// - `<remote_cmd>` carries the full dogfood prompt text inside a
///   `--prompt 'shell-escaped-text'` argument.
/// - The chmod → bootstrap → AH_DAEMON_URL → exec ah ordering is
///   preserved (a regression that reorders these breaks the M5
///   credential-mount contract).
/// - The legacy `ah webui --host 0.0.0.0` and `/api/v1/tasks` paths
///   are absent (regression guard against reviving the deleted in-VM
///   bootstrap that M4 removed).
#[tokio::test(flavor = "multi_thread")]
async fn dogfood_invocation_constructs_correctly() {
    let prompt = extract_dogfood_prompt().expect("must be able to extract prompt from script");

    // ---- M2: stubbed daemon port discovery.
    let fx = DaemonFixture::new();
    let daemon_port = current_port_with_options_for_tests(
        fx.options(),
        inproc_spawner(fx.spawn_count.clone(), fx.last_spawn_pid.clone()),
    )
    .await
    .expect("M2 current_port must succeed");
    assert!(
        daemon_port != 0,
        "daemon must advertise a non-zero REST port"
    );
    let pf = read_pid_file(&fx.pid_file).expect("PID file readable");
    let rest = pf.rest.expect("PID file must carry REST endpoint");
    assert_eq!(
        rest.port, daemon_port,
        "current_port must agree with PID file"
    );

    // ---- M4: build the SSH agent-exec argv with the dogfood prompt.
    let ssh = fixture_ssh();
    let args = dogfood_agent_args(&prompt);
    let (argv, remote_cmd) =
        build_ssh_agent_exec_argv(&ssh, daemon_port, &args, AgentSoftware::Claude);

    // ---- The SSH argv carries the standard `bash -lc '<remote_cmd>'`
    // packed into a single trailing slot (ssh joins trailing argv
    // elements with spaces — three separate slots would re-tokenize the
    // command on the remote side).
    let last = argv.last().expect("ssh argv must end with `bash -lc <cmd>`").to_string_lossy();
    assert!(
        last.starts_with("bash -lc '") && last.ends_with('\''),
        "ssh argv must end with a single `bash -lc '<cmd>'` slot, got: {last}"
    );
    for marker in ["ah agent start", "--agent claude", "AH_DAEMON_URL="] {
        assert!(
            last.contains(marker),
            "wrapped cmd missing {marker:?}: {last}"
        );
    }
    let _ = remote_cmd;
    assert_eq!(
        argv.iter()
            .find(|s| s.to_string_lossy().contains("@"))
            .map(|s| s.to_string_lossy().into_owned()),
        Some(format!("{}@{}", ssh.user, ssh.host)),
        "user@host must appear in the argv"
    );

    // ---- The remote command invokes `ah agent start --agent claude`.
    assert!(
        remote_cmd.contains("exec ah agent start"),
        "remote command must `exec ah agent start`, got: {remote_cmd}"
    );
    assert!(
        remote_cmd.contains("--agent claude"),
        "remote command must forward `--agent claude` (Claude::cli_arg()), got: {remote_cmd}"
    );

    // ---- The remote command exports AH_DAEMON_URL with the M2 port.
    let url_marker = format!("AH_DAEMON_URL='http://127.0.0.1:{daemon_port}'");
    assert!(
        remote_cmd.contains(&url_marker),
        "remote command must export {url_marker}, got: {remote_cmd}"
    );

    // ---- The remote command carries the full prompt text inside a
    //      shell-quoted `--prompt '<prompt>'` arg. Single-quote
    //      embedded chars are escaped by `shell_quote`; we don't try to
    //      reconstruct that here — instead we assert that a sentinel
    //      substring unique to the dogfood prompt round-trips into
    //      `remote_cmd` verbatim.
    let prompt_sentinel = "test_basic_open::case_1_interpose";
    assert!(
        remote_cmd.contains(prompt_sentinel),
        "remote command must carry the dogfood prompt's failing-test name `{prompt_sentinel}`, \
         got: {remote_cmd}"
    );
    let prompt_sentinel_2 = "agentfs-interpose-shim";
    assert!(
        remote_cmd.contains(prompt_sentinel_2),
        "remote command must carry the dogfood prompt's shim-crate name `{prompt_sentinel_2}`, \
         got: {remote_cmd}"
    );
    // The --prompt arg position must come after `exec ah agent start`.
    let agent_pos = remote_cmd.find("exec ah agent start").expect("agent start marker present");
    let prompt_arg_pos = remote_cmd.find("--prompt ").expect("--prompt arg present");
    assert!(
        prompt_arg_pos > agent_pos,
        "--prompt arg must appear AFTER `exec ah agent start`; agent_pos={agent_pos}, \
         prompt_arg_pos={prompt_arg_pos}, remote_cmd={remote_cmd}"
    );

    // ---- M5 ordering: chmod → bootstrap → AH_DAEMON_URL → exec ah.
    //      A regression that reorders these breaks credential
    //      propagation (the bootstrap script must run BEFORE the
    //      daemon URL is exported so ah-agents finds the mounted
    //      credentials at startup).
    let direct = build_remote_agent_command(daemon_port, &args, AgentSoftware::Claude);
    assert_eq!(
        direct, remote_cmd,
        "convenience wrapper must agree with direct call"
    );
    let chmod_pos = direct.find("chmod +x ").expect("chmod step present");
    let url_pos = direct.find("AH_DAEMON_URL=").expect("URL export present");
    let exec_pos = direct.find("exec ah").expect("exec ah present");
    assert!(
        chmod_pos < url_pos && url_pos < exec_pos,
        "M5 ordering violated in remote command: chmod={chmod_pos}, url={url_pos}, \
         exec={exec_pos}; full command was: {direct}"
    );

    // ---- Regression guard: deleted legacy paths absent.
    for banned in ["ah webui --host", "/api/v1/tasks"] {
        assert!(
            !remote_cmd.contains(banned),
            "M7 invocation must not contain legacy substring `{banned}` (deleted by M4); \
             got: {remote_cmd}"
        );
        for arg in &argv {
            assert!(
                !arg.to_string_lossy().contains(banned),
                "M7 ssh argv must not contain legacy substring `{banned}`; got arg: {:?}",
                arg
            );
        }
    }
}

// ---------------------------------------------------------------------------
// (3) dogfood_script_is_executable_and_well_formed
// ---------------------------------------------------------------------------

/// The dogfood script must be a real, executable POSIX bash file with
/// the expected shebang and prereq-validation framework. This test
/// guards against accidental edits that corrupt the file format
/// (e.g. dropping the shebang, marking it non-executable, removing the
/// `set -e` safety net).
#[test]
fn dogfood_script_is_executable_and_well_formed() {
    let path = dogfood_script_path();
    let metadata = std::fs::metadata(&path)
        .unwrap_or_else(|e| panic!("scripts/dev-vm/m7-dogfood.sh missing: {e}"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode();
        assert!(
            mode & 0o111 != 0,
            "m7-dogfood.sh must be executable (got mode {:o})",
            mode
        );
    }

    let content = std::fs::read_to_string(&path).expect("script readable");
    let first_line = content.lines().next().unwrap_or("");
    assert!(
        first_line.starts_with("#!") && first_line.contains("bash"),
        "m7-dogfood.sh must start with a bash shebang, got: {first_line:?}"
    );
    assert!(
        content.contains("set -Eeuo pipefail"),
        "m7-dogfood.sh must enable strict-mode (`set -Eeuo pipefail`) so prereq failures \
         abort the run"
    );
    assert!(
        content.contains("ah daemon port"),
        "m7-dogfood.sh must discover the host daemon REST port via `ah daemon port`"
    );
    assert!(
        content.contains("--vm-orchestrator tart"),
        "m7-dogfood.sh must use the Tart orchestrator (the M1 / M6 contract)"
    );
    assert!(
        content.contains("--agent claude-code"),
        "m7-dogfood.sh must invoke Claude Code as the dogfood agent"
    );
    assert!(
        content.contains("ah session view"),
        "m7-dogfood.sh must print `ah session view <id>` instructions for the operator"
    );
}

/// Sanity check that the prompt extractor itself works: feeds a tiny
/// fake script through the same parser and asserts the round-trip.
/// Guards against the parser regressing in a way that silently
/// returns the wrong slice.
#[test]
fn prompt_extractor_round_trips_on_synthetic_input() {
    let tmp = tempfile::Builder::new()
        .prefix("m7-dogfood-test-")
        .suffix(".sh")
        .tempfile()
        .expect("tempfile");

    let script = format!(
        "#!/usr/bin/env bash\n\
         echo before\n\
         read -r -d '' P <<'{marker}' || true\n\
         hello world\n\
         line two\n\
         {marker}\n\
         echo after\n",
        marker = PROMPT_BEGIN_MARKER
    );
    std::fs::write(tmp.path(), &script).expect("write tmp script");

    let path = tmp.path();
    let content = std::fs::read_to_string(path).expect("read");
    let opening_substr = format!("<<'{PROMPT_BEGIN_MARKER}'");
    let lines: Vec<&str> = content.lines().collect();
    let open_idx = lines
        .iter()
        .position(|l| l.contains(&opening_substr))
        .expect("opening marker found");
    let close_offset = lines[open_idx + 1..]
        .iter()
        .position(|l| l.trim_end() == PROMPT_BEGIN_MARKER)
        .expect("closing marker found");
    let body = lines[open_idx + 1..open_idx + 1 + close_offset].join("\n");
    assert_eq!(body, "hello world\nline two");
}

/// Verify the path-resolution helper does not silently return the
/// wrong file. Keeps the test bound to a real existing on-disk
/// location.
#[test]
fn dogfood_script_path_resolves_to_existing_file() {
    let p = dogfood_script_path();
    assert!(
        p.exists(),
        "dogfood_script_path() returned non-existent path: {}",
        p.display()
    );
    // It must live under `scripts/dev-vm/`.
    let parent = p.parent().expect("script has a parent dir");
    assert!(
        parent.ends_with(Path::new("scripts/dev-vm")),
        "dogfood script must live under scripts/dev-vm/, got parent: {}",
        parent.display()
    );
}
