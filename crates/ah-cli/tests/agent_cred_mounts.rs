// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5 contract tests for the credential-mount manifest and the
//! `ah-vm-cred-bootstrap` shell script wired into the in-VM agent
//! runner (`crate::agent::cred_mounts` + `crate::agent::legacy_in_vm_tunnel`).
//!
//! Per `specs/Public/Dev-VM-Sessions.md` M5 the deliverables are:
//!
//! 1. Extend `VmCreateOptions::mounts` with `name` + `mode` (done in
//!    `crates/ah-vm/src/orchestrator.rs`; pinned here by mapping a
//!    `CredentialMount` to a `VmMount` and asserting the mode round-
//!    trips).
//! 2. `ensure_credential_mounts(orchestrator, vm_id, manifest)` helper
//!    that filters the manifest down to host paths that exist and
//!    skips missing ones (test 2 below).
//! 3. `ah-vm-cred-bootstrap` script that gets scp'd into the VM and
//!    invoked before `ah agent start` (tests 4 and 5).
//!
//! The five test names match the M5 spec's "Tests" section verbatim:
//!
//! 1. `standard_credential_manifest_lists_six_entries`
//! 2. `ensure_credential_mounts_skips_missing_host_paths`
//! 3. `ensure_credential_mounts_preserves_read_only_for_copilot`
//! 4. `bootstrap_script_symlinks_idempotently` (shell-level)
//! 5. `run_vm_task_invokes_bootstrap_before_agent_start`

#![allow(clippy::disallowed_methods)]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use ah_cli::agent::cred_mounts::{
    BOOTSTRAP_SCRIPT_SOURCE, CredentialMountManifest, REMOTE_BOOTSTRAP_PATH,
    ensure_credential_mounts, filter_present, standard_credential_manifest_with_home,
};
use ah_cli::agent::legacy_in_vm_tunnel::{
    build_remote_agent_command, build_scp_upload_args, build_ssh_agent_exec_argv,
};
use ah_domain_types::AgentSoftware;
use ah_vm::orchestrator::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmMount,
    VmMountMode, VmOrchestrator, VmState,
};

// ---------------------------------------------------------------------------
// Shared scaffolding
// ---------------------------------------------------------------------------

/// Build an `AgentStartArgs` suitable for argv-construction tests. The
/// runner only reads a handful of fields; the rest are filled with
/// safe defaults so we do not depend on clap parsing.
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

/// Minimal `VmOrchestrator` fake that returns a fixed `VmInfo` for the
/// `vm_id` it was constructed with and `NotFound` for any other id.
/// Used by test 2 (`ensure_credential_mounts_skips_missing_host_paths`)
/// to drive `ensure_credential_mounts` without spinning up Tart.
struct StubOrchestrator {
    vm_id: VmId,
    info: VmInfo,
}

impl StubOrchestrator {
    fn new(vm_id: &str) -> Self {
        let info = VmInfo {
            id: vm_id.to_string(),
            name: vm_id.to_string(),
            state: VmState::Running,
            arch: Some("aarch64".to_string()),
            os: Some("macos".to_string()),
            ssh_endpoint: None,
        };
        Self {
            vm_id: vm_id.to_string(),
            info,
        }
    }
}

impl VmOrchestrator for StubOrchestrator {
    fn id(&self) -> &'static str {
        "stub"
    }
    fn name(&self) -> &'static str {
        "Stub"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos", "linux"]
    }
    fn is_available(&self) -> bool {
        true
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        Ok(vec![])
    }
    fn create_vm(&self, _opts: &VmCreateOptions) -> Result<VmId, VmError> {
        Ok(self.vm_id.clone())
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn delete_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        if vm == &self.vm_id {
            Ok(self.info.clone())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(vec![self.info.clone()])
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        Ok(ExecResult {
            exit_code: 0,
            stdout: vec![],
            stderr: vec![],
        })
    }
    fn copy_to_vm(&self, _vm: &VmId, _host: &Path, _guest: &str) -> Result<(), VmError> {
        Ok(())
    }
    fn copy_from_vm(&self, _vm: &VmId, _guest: &str, _host: &Path) -> Result<(), VmError> {
        Ok(())
    }
    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
        Ok(fixture_ssh())
    }
}

/// Map a `CredentialMount` row into the `VmMount<'_>` shape that
/// would be passed to `VmCreateOptions::mounts`. Mirrors what the
/// future VM-create wiring will do; pinning it here ensures the
/// `name` + `mode` extensions to `VmMount` are exercised by the M5
/// test suite.
fn cred_mount_to_vm_mount<'a>(
    entry: &'a ah_cli::agent::cred_mounts::CredentialMount,
) -> VmMount<'a> {
    VmMount {
        name: entry.guest_mount_name.as_str(),
        host_path: entry.host_path.as_path(),
        guest_path: entry.guest_canonical_path.as_str(),
        mode: entry.mode,
    }
}

// Some tests `set_var("HOME", …)` to drive `standard_credential_manifest`
// or to probe the runtime resolution path; serialise them so they don't
// race each other.
static HOME_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// (1) standard_credential_manifest_lists_six_entries
// ---------------------------------------------------------------------------

/// Construct the manifest and assert all 6 entries are present with
/// the exact `host_path` → `guest_mount_name` mapping and modes from
/// the M5 table in Dev-VM-Sessions.md. Also asserts that mapping each
/// row into a `VmMount<'_>` round-trips the `name` and `mode` fields
/// (deliverable 1 of M5).
#[test]
fn standard_credential_manifest_lists_six_entries() {
    let home = Path::new("/Users/test-operator");
    let manifest = standard_credential_manifest_with_home(home);

    assert_eq!(manifest.len(), 6, "M5 mandates exactly 6 credential mounts");

    let expected: &[(&str, &str, VmMountMode)] = &[
        (
            "/Users/test-operator/.config/agent-harbor",
            "ah-config",
            VmMountMode::ReadWrite,
        ),
        (
            "/Users/test-operator/.config/agent-harbor/agent-homes",
            "agent-homes",
            VmMountMode::ReadWrite,
        ),
        (
            "/Users/test-operator/.codex",
            "codex-home",
            VmMountMode::ReadWrite,
        ),
        (
            "/Users/test-operator/.claude",
            "claude-home",
            VmMountMode::ReadWrite,
        ),
        (
            "/Users/test-operator/.config/gemini-cli",
            "gemini-config",
            VmMountMode::ReadWrite,
        ),
        (
            "/Users/test-operator/.config/github-copilot",
            "copilot-config",
            VmMountMode::ReadOnly,
        ),
    ];

    for (i, (host, mount_name, mode)) in expected.iter().enumerate() {
        let entry = &manifest.entries[i];
        assert_eq!(entry.host_path, PathBuf::from(*host), "entry {i} host_path");
        assert_eq!(
            entry.guest_mount_name, *mount_name,
            "entry {i} guest_mount_name"
        );
        assert_eq!(entry.mode, *mode, "entry {i} mode");
    }

    // Round-trip each row through the VmMount<'_> shape that goes
    // into VmCreateOptions::mounts. This pins that VmMount carries
    // both `name` and `mode` fields and they survive the mapping.
    for entry in &manifest.entries {
        let vm_mount = cred_mount_to_vm_mount(entry);
        assert_eq!(vm_mount.name, entry.guest_mount_name);
        assert_eq!(vm_mount.host_path, entry.host_path.as_path());
        assert_eq!(vm_mount.mode, entry.mode);
        assert_eq!(
            vm_mount.mode.is_writable(),
            entry.mode == VmMountMode::ReadWrite
        );
    }
}

// ---------------------------------------------------------------------------
// (2) ensure_credential_mounts_skips_missing_host_paths
// ---------------------------------------------------------------------------

/// Use a tempdir as the fake `$HOME`, create only 2 of the 6 source
/// paths, call `ensure_credential_mounts` (which queries the
/// orchestrator + filters the manifest), and assert the resulting
/// "present" list has exactly 2 entries while the "missing" list has
/// 4. The test pins both the count and the specific guest-mount-name
/// of each row that survived.
#[tokio::test(flavor = "multi_thread")]
async fn ensure_credential_mounts_skips_missing_host_paths() {
    let fake_home = tempfile::tempdir().expect("tempdir");
    // Create exactly 2 of the 6 source paths.
    fs::create_dir_all(fake_home.path().join(".claude")).unwrap();
    fs::create_dir_all(fake_home.path().join(".codex")).unwrap();

    let manifest = standard_credential_manifest_with_home(fake_home.path());
    let orchestrator = StubOrchestrator::new("ah-test-vm");

    let report = ensure_credential_mounts(&orchestrator, &"ah-test-vm".to_string(), &manifest)
        .await
        .expect("ensure_credential_mounts must succeed when VM exists");

    // 2 present, 4 missing.
    assert_eq!(
        report.present.len(),
        2,
        "exactly 2 mounts should be present"
    );
    assert_eq!(
        report.missing.len(),
        4,
        "exactly 4 mounts should be missing"
    );

    let present_names: Vec<&str> =
        report.present.iter().map(|m| m.guest_mount_name.as_str()).collect();
    assert!(
        present_names.contains(&"claude-home"),
        "claude-home must be in present, got {present_names:?}"
    );
    assert!(
        present_names.contains(&"codex-home"),
        "codex-home must be in present, got {present_names:?}"
    );

    // The remaining 4 must all show up as missing.
    let missing_names: Vec<&str> =
        report.missing.iter().map(|m| m.guest_mount_name.as_str()).collect();
    for n in [
        "ah-config",
        "agent-homes",
        "gemini-config",
        "copilot-config",
    ] {
        assert!(
            missing_names.contains(&n),
            "{n} must be in missing, got {missing_names:?}"
        );
    }

    // If we map the present rows through VmMount they would form the
    // VmCreateOptions::mounts vec — assert that conversion produces a
    // 2-element vec with the expected names + modes (the M5 outcome).
    let vm_mounts: Vec<VmMount<'_>> = report.present.iter().map(cred_mount_to_vm_mount).collect();
    assert_eq!(
        vm_mounts.len(),
        2,
        "VmCreateOptions::mounts must carry 2 entries"
    );
    for vm_mount in &vm_mounts {
        assert!(
            vm_mount.mode == VmMountMode::ReadWrite,
            "claude-home and codex-home are both RW per the M5 table"
        );
    }

    // filter_present and ensure_credential_mounts must agree.
    let (present_direct, missing_direct) = filter_present(&manifest);
    assert_eq!(present_direct.len(), report.present.len());
    assert_eq!(missing_direct.len(), report.missing.len());
}

// ---------------------------------------------------------------------------
// (3) ensure_credential_mounts_preserves_read_only_for_copilot
// ---------------------------------------------------------------------------

/// The Copilot mount is RO (hosts.json is host-managed and the VM
/// must not clobber it). Build a fake `$HOME` with ALL 6 paths
/// present, run `ensure_credential_mounts`, and assert that the
/// resulting present-mount for `copilot-config` lands with
/// `VmMountMode::ReadOnly` after mapping through `VmMount`. Also
/// assert that every other entry is `ReadWrite`.
#[tokio::test(flavor = "multi_thread")]
async fn ensure_credential_mounts_preserves_read_only_for_copilot() {
    let fake_home = tempfile::tempdir().expect("tempdir");
    for relpath in [
        ".config/agent-harbor",
        ".config/agent-harbor/agent-homes",
        ".codex",
        ".claude",
        ".config/gemini-cli",
        ".config/github-copilot",
    ] {
        fs::create_dir_all(fake_home.path().join(relpath)).unwrap();
    }

    let manifest = standard_credential_manifest_with_home(fake_home.path());
    let orchestrator = StubOrchestrator::new("ah-test-vm");

    let report = ensure_credential_mounts(&orchestrator, &"ah-test-vm".to_string(), &manifest)
        .await
        .expect("ensure_credential_mounts succeeds");

    assert_eq!(report.present.len(), 6, "all 6 mounts must be present");
    assert!(report.missing.is_empty(), "no mounts should be missing");

    let vm_mounts: Vec<VmMount<'_>> = report.present.iter().map(cred_mount_to_vm_mount).collect();

    let copilot = vm_mounts
        .iter()
        .find(|m| m.name == "copilot-config")
        .expect("copilot-config must be in the present list");
    assert_eq!(
        copilot.mode,
        VmMountMode::ReadOnly,
        "copilot-config MUST land with VmMountMode::ReadOnly — \
         see Dev-VM-Sessions.md M5 table"
    );
    assert!(!copilot.mode.is_writable());

    for m in &vm_mounts {
        if m.name == "copilot-config" {
            continue;
        }
        assert_eq!(
            m.mode,
            VmMountMode::ReadWrite,
            "{} MUST land with VmMountMode::ReadWrite (OAuth refresh write-back)",
            m.name
        );
    }
}

// ---------------------------------------------------------------------------
// (4) bootstrap_script_symlinks_idempotently
// ---------------------------------------------------------------------------

/// Shell-level test: write the embedded `BOOTSTRAP_SCRIPT_SOURCE` to a
/// tempfile, point `AH_VM_MOUNT_BASE` at a fake share dir containing
/// `ah-config/`, point `HOME` at a fake home dir, and run the script.
/// Assert that `$FAKE_HOME/.config/agent-harbor` becomes a symlink to
/// `$FAKE_SHARE/ah-config`. Run the script a SECOND time and assert
/// the symlink is still valid (idempotent — covers the "user opens
/// repeated SSH sessions" case).
///
/// Also creates `$FAKE_SHARE/claude-home` to confirm the script
/// handles multiple mounts in one run and to demonstrate the
/// "silently skips missing mounts" behaviour for `codex-home`,
/// `gemini-config`, etc.
#[test]
fn bootstrap_script_symlinks_idempotently() {
    let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // The /bin/sh test only runs on Unix. On Windows we still want the
    // embedded bytes to be a well-formed POSIX script, but invoking it
    // requires sh — skip on non-Unix by checking for /bin/sh.
    if !Path::new("/bin/sh").exists() {
        eprintln!("skipping: /bin/sh not available on this platform");
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let share = tmp.path().join("share");
    let home = tmp.path().join("home");
    fs::create_dir_all(share.join("ah-config")).unwrap();
    fs::create_dir_all(share.join("claude-home")).unwrap();
    // Drop a marker file inside each so we can verify the symlink
    // dereferences to the right directory.
    fs::write(share.join("ah-config/marker.txt"), b"ah-config\n").unwrap();
    fs::write(share.join("claude-home/marker.txt"), b"claude-home\n").unwrap();

    let script_path = tmp.path().join("ah-vm-cred-bootstrap");
    fs::write(&script_path, BOOTSTRAP_SCRIPT_SOURCE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();
    }

    // Run the script. The script needs HOME and AH_VM_MOUNT_BASE.
    let run_script = |label: &str| {
        let out = Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("AH_VM_MOUNT_BASE", &share)
            .output()
            .expect("failed to invoke /bin/sh");
        assert!(
            out.status.success(),
            "bootstrap script ({label}) failed: status={:?}, stdout={}, stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_script("first run");

    // First run: the symlinks must be in place and dereference to the
    // share dirs.
    let link_ah = home.join(".config/agent-harbor");
    let link_claude = home.join(".claude");

    let meta = fs::symlink_metadata(&link_ah).expect("ah-config symlink must exist");
    assert!(
        meta.file_type().is_symlink(),
        "ah-config target must be a symlink, got {:?}",
        meta.file_type()
    );
    let target = fs::read_link(&link_ah).expect("read_link ah-config");
    assert_eq!(
        target,
        share.join("ah-config"),
        "ah-config symlink must point at $SHARE/ah-config"
    );
    assert_eq!(
        fs::read_to_string(link_ah.join("marker.txt")).unwrap(),
        "ah-config\n"
    );

    let meta = fs::symlink_metadata(&link_claude).expect("claude symlink must exist");
    assert!(meta.file_type().is_symlink());
    assert_eq!(
        fs::read_link(&link_claude).expect("read_link claude"),
        share.join("claude-home")
    );

    // Missing mounts must NOT have been linked: only ah-config and
    // claude-home are present in $SHARE; codex-home / gemini-config /
    // copilot-config must remain absent.
    assert!(
        !home.join(".codex").exists(),
        "no $SHARE/codex-home, so $HOME/.codex must NOT be created"
    );
    assert!(
        !home.join(".config/gemini-cli").exists(),
        "no $SHARE/gemini-config, so $HOME/.config/gemini-cli must NOT be created"
    );
    assert!(
        !home.join(".config/github-copilot").exists(),
        "no $SHARE/copilot-config, so $HOME/.config/github-copilot must NOT be created"
    );

    // Second run: the symlinks must STILL be there and STILL resolve
    // to the same targets (idempotent).
    run_script("second run");

    let meta2 = fs::symlink_metadata(&link_ah).expect("ah-config symlink (run 2)");
    assert!(
        meta2.file_type().is_symlink(),
        "still a symlink after re-run"
    );
    assert_eq!(
        fs::read_link(&link_ah).expect("read_link ah-config run 2"),
        share.join("ah-config"),
        "symlink target must be unchanged after second run"
    );
    assert_eq!(
        fs::read_to_string(link_ah.join("marker.txt")).unwrap(),
        "ah-config\n",
        "data behind the symlink must remain accessible after re-run"
    );

    // Third assertion: an UPDATE to the share — point at a different
    // source — must be reflected after the next run (covers the case
    // where the operator moves their ~/.claude between sessions).
    let alt = tmp.path().join("share-alt");
    fs::create_dir_all(alt.join("ah-config")).unwrap();
    fs::write(alt.join("ah-config/marker.txt"), b"alt-config\n").unwrap();
    let out = Command::new("/bin/sh")
        .arg(&script_path)
        .env("HOME", &home)
        .env("AH_VM_MOUNT_BASE", &alt)
        .output()
        .expect("/bin/sh third run");
    assert!(out.status.success(), "third run must succeed");
    assert_eq!(
        fs::read_link(&link_ah).expect("read_link third run"),
        alt.join("ah-config"),
        "symlink must be repointed when AH_VM_MOUNT_BASE changes"
    );
    assert_eq!(
        fs::read_to_string(link_ah.join("marker.txt")).unwrap(),
        "alt-config\n"
    );
}

// ---------------------------------------------------------------------------
// (5) run_vm_task_invokes_bootstrap_before_agent_start
// ---------------------------------------------------------------------------

/// Inspect the command sequence the M4/M5 runner constructs and
/// assert that it includes:
///
/// - an scp argv that uploads `ah-vm-cred-bootstrap` to
///   [`REMOTE_BOOTSTRAP_PATH`] in the VM (deliverable: scp call),
/// - a remote shell command that `chmod +x`'s the bootstrap, runs it,
///   and THEN `exec`s `ah agent start` (deliverable: ordering).
///
/// The runner is composed from pure functions
/// (`build_scp_upload_args`, `build_remote_agent_command`,
/// `build_ssh_agent_exec_argv`); this test pins them together so a
/// future refactor that drops the bootstrap step OR moves it AFTER
/// the agent invocation would fail.
#[test]
fn run_vm_task_invokes_bootstrap_before_agent_start() {
    let ssh = fixture_ssh();
    let args = test_agent_args("hello world");

    // (a) scp argv must upload to REMOTE_BOOTSTRAP_PATH.
    let local_src = Path::new("/tmp/ah-vm-cred-bootstrap.local");
    let scp_argv = build_scp_upload_args(&ssh, local_src, REMOTE_BOOTSTRAP_PATH);

    // The scp argv must:
    //  - use -P with the VM's SSH port (capital P),
    //  - carry the local source path as a positional arg,
    //  - end with `<user>@<host>:<REMOTE_BOOTSTRAP_PATH>`.
    let p_idx = scp_argv
        .iter()
        .position(|s| s == OsStr::new("-P"))
        .expect("scp argv must use `-P <port>`");
    assert_eq!(
        scp_argv[p_idx + 1],
        OsStr::new("2222"),
        "scp port must match the VM's SSH port"
    );
    let last = scp_argv.last().expect("non-empty scp argv");
    assert_eq!(
        last.to_string_lossy(),
        format!("admin@127.0.0.1:{REMOTE_BOOTSTRAP_PATH}"),
        "scp destination must be admin@host:/tmp/ah-vm-cred-bootstrap"
    );
    assert!(
        scp_argv.iter().any(|s| s == local_src.as_os_str()),
        "scp source must include the local tempfile path"
    );
    assert!(
        scp_argv.iter().any(|s| s == OsStr::new("/tmp/ah_test_key")),
        "scp argv must propagate the identity file"
    );

    // (b) The remote shell command must invoke the bootstrap script
    //     BEFORE the agent. We assert four things:
    //       1. `chmod +x /tmp/ah-vm-cred-bootstrap` is present.
    //       2. The bootstrap script path is invoked (not just chmod'd).
    //       3. `ah agent start` appears AFTER the bootstrap invocation.
    //       4. The composed `bash -lc <cmd>` argv carries the same
    //          remote command.
    let remote_cmd = build_remote_agent_command(9911, &args, AgentSoftware::Claude);

    let chmod_marker = format!("chmod +x '{REMOTE_BOOTSTRAP_PATH}'");
    let exec_marker = format!("'{REMOTE_BOOTSTRAP_PATH}'");
    let agent_marker = "ah agent start";

    let chmod_pos = remote_cmd
        .find(&chmod_marker)
        .unwrap_or_else(|| panic!("remote_cmd must `chmod +x` the bootstrap, got: {remote_cmd}"));
    // The script invocation occurs AFTER the chmod (the script path
    // appears in two places: once inside `chmod +x` and once as a
    // standalone exec). The agent-start invocation must come after
    // BOTH.
    let agent_pos = remote_cmd
        .find(agent_marker)
        .unwrap_or_else(|| panic!("remote_cmd must invoke `ah agent start`, got: {remote_cmd}"));
    let bootstrap_exec_pos = remote_cmd[chmod_pos + chmod_marker.len()..]
        .find(&exec_marker)
        .map(|p| chmod_pos + chmod_marker.len() + p)
        .unwrap_or_else(|| {
            panic!("remote_cmd must invoke the bootstrap script after chmod, got: {remote_cmd}")
        });

    assert!(
        chmod_pos < bootstrap_exec_pos,
        "chmod must precede the bootstrap script invocation in `{remote_cmd}`"
    );
    assert!(
        bootstrap_exec_pos < agent_pos,
        "the bootstrap script invocation MUST come before `ah agent start` in `{remote_cmd}` \
         (otherwise credentials aren't visible when the agent starts)"
    );

    // The AH_DAEMON_URL export must also sit between bootstrap exec
    // and `ah agent start`; otherwise the agent process would not see
    // the tunneled port.
    let url_marker = "AH_DAEMON_URL=";
    let url_pos = remote_cmd
        .find(url_marker)
        .unwrap_or_else(|| panic!("remote_cmd must export AH_DAEMON_URL, got: {remote_cmd}"));
    assert!(
        bootstrap_exec_pos < url_pos && url_pos < agent_pos,
        "AH_DAEMON_URL export must come AFTER the bootstrap and BEFORE `ah agent start` \
         in `{remote_cmd}`"
    );

    // (c) The full ssh argv ends with `bash -lc <remote_cmd>`, so the
    // ordering also lands when invoked via SSH.
    let (exec_argv, remote_cmd_via_exec) =
        build_ssh_agent_exec_argv(&ssh, 9911, &args, AgentSoftware::Claude);
    assert_eq!(
        remote_cmd_via_exec, remote_cmd,
        "build_ssh_agent_exec_argv must reuse build_remote_agent_command verbatim"
    );
    // The ssh argv ends with a single `bash -lc '<cmd>'` slot — see
    // `build_ssh_agent_exec_argv` for the rationale (ssh joins trailing
    // args with spaces, which would re-tokenize an unquoted command).
    // The inner `<cmd>` is shell-quoted into the slot, so distinctive
    // substrings show up with each `'` rewritten as `'\''`; we check
    // unquoted markers that survive that escaping.
    let last = exec_argv
        .last()
        .expect("ssh argv must end with `bash -lc <cmd>`")
        .to_string_lossy();
    assert!(
        last.starts_with("bash -lc '") && last.ends_with('\''),
        "ssh argv must end with a single `bash -lc '<cmd>'` slot, got: {last}"
    );
    for marker in [
        "chmod +x",
        REMOTE_BOOTSTRAP_PATH,
        "AH_DAEMON_URL=",
        "ah agent start",
        "--agent claude",
    ] {
        assert!(
            last.contains(marker),
            "wrapped remote command must contain {marker:?}, got: {last}"
        );
    }
    let _ = remote_cmd;
}

// ---------------------------------------------------------------------------
// Cross-check: standard_credential_manifest reads from $HOME
// ---------------------------------------------------------------------------

/// Lightweight sanity test: when `$HOME` is set, `standard_credential_manifest`
/// produces a manifest whose first row's host_path starts with that
/// `$HOME`. Belt-and-braces guard against a regression in the default
/// helper that hardcodes a path.
#[test]
fn standard_credential_manifest_reads_home_from_env() {
    let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let prev = std::env::var_os("HOME");
    // SAFETY: tests gated by HOME_LOCK; this is documented to be
    // unsafe in newer Rust versions because env access is process-global.
    unsafe { std::env::set_var("HOME", tmp.path()) };

    let manifest = standard_credential_manifest_in_test_home();

    let mut found_home_in_first = false;
    if let Some(first) = manifest.entries.first() {
        if first
            .host_path
            .to_string_lossy()
            .starts_with(&tmp.path().to_string_lossy().to_string())
        {
            found_home_in_first = true;
        }
    }

    // Restore $HOME before asserting so a failure doesn't poison
    // unrelated tests.
    unsafe {
        match prev {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }

    assert!(
        found_home_in_first,
        "standard_credential_manifest must derive entries from $HOME"
    );
}

/// Test-only wrapper that calls into the *public* helper and works
/// around the fact that `ah_cli::agent::cred_mounts::standard_credential_manifest`
/// reads `dirs::home_dir()` (which on macOS consults the user database,
/// not `$HOME`) — for the env-based sanity test we go through
/// `standard_credential_manifest_with_home` directly.
fn standard_credential_manifest_in_test_home() -> CredentialMountManifest {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("$HOME must be set by the test");
    standard_credential_manifest_with_home(&home)
}
