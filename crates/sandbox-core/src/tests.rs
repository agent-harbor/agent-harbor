// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for sandbox-core that verify namespace isolation actually works.
//!
//! ## Why These Tests Matter
//!
//! The specification in `Local-Sandboxing-on-Linux.md` states:
//!
//! > 3. **PID ns**: `unshare(CLONE_NEWPID)` → Execute fork(). The child process becomes
//! >    **PID 1** inside the user namespace; Parent remains as orchestrator until hand‑off.
//! >
//! > 6. **/proc**: mount a **new procfs** inside the child (which still holds CAP_SYS_ADMIN
//! >    as PID 1 in the user namespace). This is needed for correct `ps/kill`.
//!
//! These tests verify that the implementation correctly follows the specification,
//! particularly the requirement for a second fork after `unshare(CLONE_NEWPID)` to
//! actually enter the new PID namespace.
//!
//! ## Test Requirements
//!
//! These tests require `kernel.unprivileged_userns_clone=1` to be set. They should
//! NOT be skipped in environments where user namespaces are available - if they fail,
//! it indicates a real bug in the sandbox implementation.

use ah_process_output::ReliableOutput;
use ci_skip_tracker::skip_in_ci;

use crate::NamespaceConfig;
use crate::process::{ProcessConfig, ProcessManager};
use crate::scratch_user_env::ScratchUserEnv;

/// A test's own log under `target/test-logs/sandbox-core/`, as `AGENTS.md`
/// "Test writing guidelines" requires. Its path is printed only on failure.
pub(crate) struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    pub(crate) fn new(name: &str) -> Self {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox-core");
        std::fs::create_dir_all(&directory).expect("create the test-log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&directory)
            .expect("create a unique test log")
            .keep()
            .expect("keep the test log");
        let mut log = Self { file, path };
        log.record(format_args!("test: {name}"));
        log
    }

    pub(crate) fn record(&mut self, message: impl std::fmt::Display) {
        use std::io::Write as _;
        writeln!(self.file, "{message}").expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        use std::io::Write as _;
        let _ = self.file.flush();
        if std::thread::panicking() {
            // The runner's bounded failure report, not an application log.
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The launch guard of this crate's unit tests, called by
/// `ProcessManager::launch` (under `cfg(test)` only) with every path the
/// launch is about to create when missing: the protected Agent Harbor
/// configuration paths and the state roots it hides whole. A launch with any
/// such path must run in a [`ScratchUserEnv`], and none of the paths may lie
/// in the real user's home outside the fixture base: a test must never create
/// Agent Harbor directories there. Checking the paths the launch itself
/// resolved, rather than scanning the real home before and after, is what
/// makes this sound: the user's live daemon writes to that home on its own.
pub(crate) fn assert_launch_stays_in_a_scratch_home<'a>(
    paths: impl IntoIterator<Item = &'a std::path::Path>,
) {
    let paths: Vec<&std::path::Path> = paths.into_iter().collect();
    if paths.is_empty() {
        // Not a full-sandbox launch: it creates nothing.
        return;
    }
    let active = ScratchUserEnv::active();
    let Some(scratch) = active.last() else {
        panic!(
            "a full-sandbox launch in a test must run in a scratch user environment \
             (`let _user_env = ScratchUserEnv::new();` first in the test): the launcher \
             would create these in the real user's home when missing: {paths:?}"
        );
    };
    let base = crate::scratch_user_env::fixture_base();
    if let Some(real_home) = &scratch.replaced_home {
        let outside: Vec<_> = paths
            .iter()
            .filter(|path| path.starts_with(real_home) && !path.starts_with(&base))
            .collect();
        assert!(
            outside.is_empty(),
            "a full-sandbox launch in a test would create these in the real home {} \
             although it runs in the scratch home {}: {outside:?}",
            real_home.display(),
            scratch.home.display()
        );
    }
}

/// The integration tests of this crate are separate crates, which link the
/// library without `cfg(test)` and so without the launch guard above; the
/// same rule is checked on their source instead. Every test function of an
/// integration test file that constructs a sandbox launch must create a
/// [`ScratchUserEnv`] (`tests/support/scratch_user_env.rs`). A test that does
/// not reach a full-sandbox launch gets one too: harmless, and it keeps the
/// rule free of exceptions that would go stale.
#[test]
fn every_integration_test_that_launches_a_sandbox_runs_in_a_scratch_home() {
    /// The constructors through which an integration test launches a sandbox.
    const LAUNCHERS: [&str; 3] = [
        "ProcessManager::with_config(",
        "SessionSandbox::new(",
        "Sandbox::with_namespace_config(",
    ];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut checked = 0usize;
    let mut offenders = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("list the integration tests")
        .map(|entry| entry.expect("integration test entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read an integration test");
        if !LAUNCHERS.iter().any(|launcher| text.contains(launcher)) {
            continue;
        }
        for (name, body) in test_functions(&text) {
            checked += 1;
            if !body.contains("ScratchUserEnv::new()") {
                offenders.push(format!(
                    "{}::{name}",
                    file.file_name().expect("file name").to_string_lossy()
                ));
            }
        }
    }
    assert!(
        checked > 0,
        "no integration test found under {}",
        dir.display()
    );
    assert!(
        offenders.is_empty(),
        "these integration tests can launch a sandbox without a scratch user environment, \
         so the launch creates Agent Harbor directories in the real home; create one first \
         (`let _user_env = scratch_user_env::ScratchUserEnv::new();`): {offenders:#?}"
    );
}

/// The `#[test]`/`#[tokio::test]` functions of rustfmt-formatted `source`,
/// as (name, text from the signature to the closing brace at its indent).
fn test_functions(source: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let attribute = line.trim_start();
        if attribute != "#[test]" && !attribute.starts_with("#[tokio::test") {
            continue;
        }
        // Skip further attributes to the signature.
        let Some(signature) = lines.by_ref().find(|line| {
            let line = line.trim_start();
            line.starts_with("fn ") || line.starts_with("async fn ")
        }) else {
            break;
        };
        let indent = &signature[..signature.len() - signature.trim_start().len()];
        let name = signature
            .trim_start()
            .trim_start_matches("async ")
            .trim_start_matches("fn ")
            .split(['(', '<'])
            .next()
            .unwrap_or_default()
            .to_owned();
        let close = format!("{indent}}}");
        let mut body = String::from(signature);
        for line in lines.by_ref() {
            body.push('\n');
            body.push_str(line);
            if line == close {
                break;
            }
        }
        found.push((name, body));
    }
    found
}

/// Verify that a sandboxed process sees itself as PID 1 (or 2).
///
/// This test validates the double-fork pattern: after unshare(CLONE_NEWPID), the
/// calling process is NOT in the new PID namespace - only its children are.
/// The sandboxed command must be executed in a grandchild process to be PID 1.
///
/// PID 2 is also acceptable because `sh -c` may fork an additional child process
/// to execute the script body.
///
/// Uses the exit-code-as-assertion pattern: the shell script reads its own PID
/// from /proc/self/stat, checks it against the expected values, and exits non-zero
/// with a diagnostic message if the PID is unexpected (indicating a broken PID
/// namespace where host PIDs are visible).
#[test]
#[serial_test::file_serial]
fn test_sandbox_process_is_pid_1() {
    let _user_env = ScratchUserEnv::new();
    skip_in_ci!("PID namespace setup differs in CI runners");
    let _user_env = ScratchUserEnv::new();
    // Shell script that checks the shell's own PID is 1 or 2. Any other value
    // means the PID namespace was not properly entered (e.g., the double-fork
    // pattern is missing or broken).
    //
    // We read /proc/$$/stat (using the shell's $$ variable) instead of
    // /proc/self/stat with a pipeline, because a pipeline spawns child processes
    // whose PID would be higher (3, 4, ...) even in a correctly isolated namespace.
    // The shell itself (via execvp) replaces the grandchild that was PID 1.
    // PID 2 is acceptable because `sh -c` may fork an additional process.
    let check_script = r#"
        pid=$(cut -d' ' -f1 < /proc/$$/stat)
        [ "$pid" = "1" ] || [ "$pid" = "2" ] || {
            echo "Expected PID 1 or 2, got $pid" >&2
            exit 1
        }
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - the sandboxed process sees itself as PID 1 or 2,
            // confirming the PID namespace is correctly isolated.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "PID namespace isolation check failed - sandboxed process did not see \
                 itself as PID 1 or 2. This indicates the double-fork pattern after \
                 unshare(CLONE_NEWPID) is broken or the PID namespace was not entered: {}",
                e
            );
        }
    }
}

/// Verify that /proc inside the sandbox shows only sandbox processes.
///
/// When /proc is correctly mounted in the new PID namespace, `ls /proc` should
/// only show PID 1 (the shell) and PID 2+ for any child processes - NOT thousands
/// of host PIDs.
///
/// Uses the exit-code-as-assertion pattern: the shell script counts numeric
/// directories in /proc (each representing a PID) and asserts the count is at
/// most 10. A properly isolated PID namespace typically has 2-5 PIDs. If host
/// PIDs are leaking through (hundreds or thousands), the test fails with a
/// diagnostic message.
///
/// The bound of 10 is generous to accommodate minor variations in process
/// tree depth while still catching any host PID leakage.
#[test]
#[serial_test::file_serial]
fn test_sandbox_proc_shows_only_sandbox_pids() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script that counts numeric directories in /proc and asserts the
    // count does not exceed 10. On a host without PID namespace isolation,
    // this count would be in the hundreds or thousands.
    let check_script = r#"
        count=$(ls -1 /proc | grep -E '^[0-9]+$' | wc -l)
        [ "$count" -le 10 ] || {
            echo "Expected ≤10 PIDs in /proc, got $count (host PIDs leaking)" >&2
            exit 1
        }
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - /proc shows a small number of PIDs, confirming
            // that the PID namespace is properly isolated from the host.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("EINVAL") || err_str.contains("Invalid argument") {
                panic!(
                    "PID namespace setup failed - likely missing double-fork pattern. Error: {}",
                    e
                );
            }
            panic!(
                "PID namespace /proc isolation check failed - host PIDs may be leaking \
                 into the sandbox. The sandbox must mount a fresh procfs in the new PID \
                 namespace so only sandbox PIDs are visible: {}",
                e
            );
        }
    }
}

/// Returns the expected UID inside the sandbox.
///
/// The default `NamespaceConfig` (when `uid_map: None`) identity-maps the
/// caller's real UID into the namespace, so `getuid()` inside always returns
/// the real UID regardless of whether subordinate UID ranges are configured.
/// When subordinate ranges *are* present, the devcontainer-style 2-UID
/// mapping still produces the same end state (the post-mount `setresuid`
/// drops to the real UID).
fn expected_sandbox_uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

/// Verify that sandboxed processes run with the real user's UID (devcontainer behavior).
///
/// This test validates the "development container" user identity pattern where:
/// - The sandbox maps the host user's real UID/GID into the namespace
/// - After mount operations complete, privileges are dropped to the real UID
/// - The user does NOT appear as root (UID 0) or arbitrary UID (like 1)
///
/// When subordinate UID ranges are NOT available, the sandbox falls back to single-UID
/// mapping where UID 0 is mapped to the unprivileged host user.
///
/// This mimics `docker run --user $(id -u):$(id -g) ...` behavior.
/// See: specs/Private/Sandbox-User-Identity.status.md
#[test]
#[serial_test::file_serial]
fn test_sandbox_user_has_real_uid() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let expected_uid = expected_sandbox_uid();

    // Shell script that compares the actual UID against the expected value.
    // Exits 0 on match, 1 on mismatch with a diagnostic message on stderr.
    let check_script = r#"
        actual=$(id -u)
        if [ "$actual" = "$EXPECTED_UID" ]; then
            exit 0
        else
            echo "UID mismatch: expected $EXPECTED_UID, got $actual" >&2
            exit 1
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![("EXPECTED_UID".to_string(), expected_uid.to_string())],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None, // Use default mapping with real UID preservation
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - the actual UID inside the sandbox matches the expected value
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") && err_str.contains("uid_map") {
                panic!(
                    "UID mapping failed - parent must write uid_map before child continues. Error: {}",
                    e
                );
            }
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "Sandbox UID verification failed (expected UID {}): {}",
                expected_uid, e
            );
        }
    }
}

/// Verify that a simple echo command works in the sandbox.
///
/// This is a basic sanity test that the full sandbox pipeline works.
#[test]
#[serial_test::file_serial]
fn test_sandbox_basic_command_execution() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let config = ProcessConfig {
        command: vec!["echo".to_string(), "sandbox works".to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "Basic sandbox command execution failed: {:?}",
        result.err()
    );
}

/// Verify that environment variables are passed to sandboxed processes.
///
/// This test validates that user-supplied environment variables are correctly
/// propagated into the sandbox. It uses the exit-code-as-assertion pattern:
/// the shell script compares TEST_VAR against EXPECTED_VAL and exits non-zero
/// on mismatch, which causes `exec_as_pid1()` to return `Err`.
#[test]
#[serial_test::file_serial]
fn test_sandbox_environment_variables() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let expected_value = "sandbox_test_value";

    // Shell script that verifies TEST_VAR matches the expected value.
    // Exits 0 on match, 1 on mismatch with a diagnostic message on stderr.
    let check_script = r#"
        if [ "$TEST_VAR" = "$EXPECTED_VAL" ]; then
            exit 0
        else
            echo "TEST_VAR mismatch: expected '$EXPECTED_VAL', got '$TEST_VAR'" >&2
            exit 1
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![
            ("TEST_VAR".to_string(), expected_value.to_string()),
            ("EXPECTED_VAL".to_string(), expected_value.to_string()),
        ],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - TEST_VAR was correctly propagated and matched EXPECTED_VAL
        }
        Err(e) => {
            panic!(
                "Sandbox environment variable verification failed \
                 (expected TEST_VAR='{}'): {}",
                expected_value, e
            );
        }
    }
}

/// Verify that /tmp is isolated from the host filesystem.
///
/// This test creates a unique file in /tmp inside the sandbox and verifies
/// that the file does NOT appear on the host's /tmp. This is critical for
/// sandbox isolation - without tmpfs mounting over /tmp, files would leak.
#[test]
#[serial_test::file_serial]
fn test_sandbox_tmp_isolation() {
    let _user_env = ScratchUserEnv::new();
    skip_in_ci!("tmpfs /tmp isolation requires host mount namespace support not available in CI");
    let _user_env = ScratchUserEnv::new();
    use std::path::Path;

    // Generate a unique filename for this test
    let unique_id = std::process::id();
    let marker_filename = format!("/tmp/sandbox_isolation_test_{}", unique_id);

    // Make sure the marker doesn't exist on the host before the test
    let _ = std::fs::remove_file(&marker_filename);
    assert!(
        !Path::new(&marker_filename).exists(),
        "Marker file should not exist before test"
    );

    // Run a command inside the sandbox that creates the marker file
    let config = ProcessConfig {
        command: vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("touch {} && test -f {}", marker_filename, marker_filename),
        ],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "Sandbox command to create /tmp file failed: {:?}",
        result.err()
    );

    // CRITICAL: The marker file should NOT exist on the host's /tmp
    // because the sandbox mounted a fresh tmpfs over /tmp
    assert!(
        !Path::new(&marker_filename).exists(),
        "ISOLATION FAILURE: File created in sandbox leaked to host /tmp at {}",
        marker_filename
    );

    // Cleanup (shouldn't be necessary since file should not exist)
    let _ = std::fs::remove_file(&marker_filename);
}

/// Verify that sensitive directories (like ~/.ssh) are hidden inside the sandbox.
///
/// The sandbox mounts empty tmpfs filesystems over sensitive directories to
/// prevent access to SSH keys, cloud credentials, and other secrets.
///
/// Uses the exit-code-as-assertion pattern: the shell script checks whether
/// `~/.ssh` exists inside the sandbox and, if so, asserts it contains zero
/// visible entries. If `~/.ssh` does not exist on the host, the directory
/// will not be present in the sandbox either and the test passes trivially
/// (nothing to protect).
///
/// On systems where `~/.ssh` has files (e.g., SSH keys), this test verifies
/// that the tmpfs overlay actually hides them from the sandboxed process.
#[test]
#[serial_test::file_serial]
fn test_sandbox_secrets_protection() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let user_env = ScratchUserEnv::new();
    // A key in the scratch `~/.ssh`, so the check below has something to
    // hide on every host, not only where the real home has keys.
    let ssh = user_env.home().join(".ssh");
    std::fs::create_dir_all(&ssh).expect("fixture ~/.ssh");
    std::fs::write(ssh.join("id_fixture"), b"FIXTURE-KEY").expect("fixture key");
    // Shell script that verifies the tmpfs overlay hides ~/.ssh contents.
    //
    // If ~/.ssh exists (bind-mounted from host, then overlaid with tmpfs), it
    // must appear empty. If it does not exist at all, the test passes — there
    // is nothing sensitive to protect.
    let check_script = r#"
        if [ -d "$HOME/.ssh" ]; then
            count=$(ls -A "$HOME/.ssh" 2>/dev/null | wc -l)
            [ "$count" = "0" ] || {
                echo "~/.ssh is NOT empty: $count files visible (tmpfs overlay not working)" >&2
                exit 1
            }
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - ~/.ssh is either absent or empty inside the sandbox,
            // confirming the tmpfs overlay correctly hides sensitive files.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "Secrets protection test failed - ~/.ssh contents are visible inside the \
                 sandbox, indicating the tmpfs overlay is not working correctly: {}",
                e
            );
        }
    }
}

thread_local! {
    /// The stand-in account home a test launch on this thread uses
    /// (`process::account_home_for_launch`); none unless a test sets one.
    /// `Err` stands for a lookup that fails.
    pub(crate) static TEST_ACCOUNT_HOME: std::cell::RefCell<
        std::result::Result<Option<std::path::PathBuf>, ()>,
    > = const { std::cell::RefCell::new(Ok(None)) };
}

/// Clears the stand-in account home when dropped.
pub(crate) struct AccountHomeGuard;

impl Drop for AccountHomeGuard {
    fn drop(&mut self) {
        TEST_ACCOUNT_HOME.with(|home| *home.borrow_mut() = Ok(None));
    }
}

/// Launches on this thread take `home` as the account's own home (the
/// password-database home) until the guard drops. Tests never plant
/// anything in the real account's home.
pub(crate) fn with_account_home(home: &std::path::Path) -> AccountHomeGuard {
    TEST_ACCOUNT_HOME.with(|slot| *slot.borrow_mut() = Ok(Some(home.to_path_buf())));
    AccountHomeGuard
}

/// On this thread the lookup of the account's own home fails until the guard
/// drops.
pub(crate) fn with_failing_account_lookup() -> AccountHomeGuard {
    TEST_ACCOUNT_HOME.with(|slot| *slot.borrow_mut() = Err(()));
    AccountHomeGuard
}

/// Run `script` with `sh -c` in a full sandbox (user, mount, PID, network
/// namespaces), in `working_dir` when given.
fn run_hidden_set_script(script: &str, working_dir: Option<&std::path::Path>) -> crate::Result<()> {
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script.to_string()],
        working_dir: working_dir.map(|dir| dir.to_string_lossy().into_owned()),
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .exec_as_pid1()
}

/// A fixture directory under the workspace `target/` (never `/tmp`, which the
/// sandbox's private `/tmp` would hide on its own and make a check vacuous).
fn hidden_set_fixture() -> tempfile::TempDir {
    let base = crate::scratch_user_env::fixture_base();
    std::fs::create_dir_all(&base).expect("fixture base");
    tempfile::tempdir_in(&base).expect("fixture dir")
}

/// The account's own home is hidden like `HOME` when the launcher runs with
/// another `HOME` (a service, a test harness, a container): its credential
/// directories, its Agent Harbor state root (hidden whole, with a stand-in
/// device token in it) and the key store beside its user configuration.
/// The stand-in account home is a fixture (`with_account_home`); a file
/// beside the stand-ins, which nothing hides, must stay readable: the
/// control that the workload ran and sees the fixture.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_the_account_home_when_home_is_another_directory() {
    let _user_env = ScratchUserEnv::new();
    let fixture = hidden_set_fixture();
    let account = fixture.path().canonicalize().expect("canonical fixture").join("account");
    let plant = |rel: &str, body: &str| {
        let path = account.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("stand-in dir");
        std::fs::write(&path, body).expect("stand-in");
        path
    };
    let control = plant("visible.txt", "CONTROL");
    let ssh = plant(".ssh/id_standin", "STANDIN-KEY");
    let token = plant(
        ".local/state/agent-harbor/llm-proxy/standin/device-token.json",
        "STANDIN-TOKEN",
    );
    let apikey = plant(".config/agent-harbor/keys/standin.apikey", "STANDIN-APIKEY");
    let _account = with_account_home(&account);

    let script = format!(
        r#"
        [ "$(cat '{control}')" = CONTROL ] || {{ echo "control not readable" >&2; exit 10; }}
        if grep -q STANDIN-KEY '{ssh}' 2>/dev/null; then echo "account ~/.ssh visible" >&2; exit 11; fi
        if grep -q STANDIN-TOKEN '{token}' 2>/dev/null; then echo "account state root visible" >&2; exit 12; fi
        if grep -q STANDIN-APIKEY '{apikey}' 2>/dev/null; then echo "account key store visible" >&2; exit 13; fi
        exit 0
        "#,
        control = control.display(),
        ssh = ssh.display(),
        token = token.display(),
        apikey = apikey.display(),
    );
    let result = run_hidden_set_script(&script, None);
    assert!(
        result.is_ok(),
        "the account's own home must be hidden like HOME: {result:?}"
    );
}

/// A credential directory that is a symbolic link is covered at its target:
/// the stand-in key is unreadable by the target's own path too.
#[test]
#[serial_test::file_serial]
fn test_sandbox_covers_a_linked_credential_directory_at_its_target() {
    let user_env = ScratchUserEnv::new();
    let fixture = hidden_set_fixture();
    let root = fixture.path().canonicalize().expect("canonical fixture");
    let real = root.join("real-gnupg");
    std::fs::create_dir_all(&real).expect("link target");
    std::fs::write(real.join("standin.key"), "STANDIN-GPG").expect("stand-in");
    std::fs::write(root.join("visible.txt"), "CONTROL").expect("control");
    std::os::unix::fs::symlink(&real, user_env.home().join(".gnupg")).expect("link");

    let script = format!(
        r#"
        [ "$(cat '{root}/visible.txt')" = CONTROL ] || exit 10
        if grep -q STANDIN-GPG '{real}/standin.key' 2>/dev/null; then exit 11; fi
        if grep -q STANDIN-GPG "$HOME/.gnupg/standin.key" 2>/dev/null; then exit 12; fi
        exit 0
        "#,
        root = root.display(),
        real = real.display(),
    );
    let result = run_hidden_set_script(&script, None);
    assert!(
        result.is_ok(),
        "a linked ~/.gnupg must be covered at its target: {result:?}"
    );
}

/// A hidden path that is a dangling link, or a link loop, does not stop the
/// session: it is logged and skipped (people keep dead links in their homes).
#[test]
#[serial_test::file_serial]
fn test_sandbox_starts_with_dangling_and_looping_hidden_links() {
    let user_env = ScratchUserEnv::new();
    let home = user_env.home();
    std::os::unix::fs::symlink(home.join("no-such-target"), home.join(".ssh")).expect("dangling");
    std::os::unix::fs::symlink(home.join(".kube"), home.join(".kube")).expect("loop");
    let result = run_hidden_set_script("exit 0", None);
    assert!(
        result.is_ok(),
        "a dangling or looping hidden link must not refuse the session: {result:?}"
    );
}

/// A hidden path that links into the Nix store, readable by every user of
/// the host anyway, is left in view: covering the store path would break
/// every program that shares it. The store directory the link names must
/// still list and run inside the session.
#[test]
#[serial_test::file_serial]
fn test_sandbox_leaves_a_nix_store_target_of_a_hidden_link_in_view() {
    // The store directory of the `sh` the sandbox runs: on a host without a
    // Nix store there is no such target, and nothing to check.
    let Some(store_bin) = ["/run/current-system/sw/bin/sh", "/bin/sh"]
        .iter()
        .filter_map(|sh| std::fs::canonicalize(sh).ok())
        .find(|sh| sh.starts_with("/nix/store/"))
        .and_then(|sh| sh.parent().map(std::path::Path::to_path_buf))
    else {
        ci_skip_tracker::skip_void!("no Nix store on this host");
    };
    let user_env = ScratchUserEnv::new();
    std::os::unix::fs::symlink(&store_bin, user_env.home().join(".docker")).expect("link");
    let script = format!(
        r#"
        [ -x '{bin}/sh' ] || exit 10
        [ "$(ls -A '{bin}' | wc -l)" -gt 0 ] || exit 11
        exit 0
        "#,
        bin = store_bin.display(),
    );
    let result = run_hidden_set_script(&script, None);
    assert!(
        result.is_ok(),
        "a hidden link into the Nix store must leave the store path in view: {result:?}"
    );
}

/// Only a target in the Nix store is left in view by where it lies; any
/// other target of a hidden link is covered by its real location, whatever
/// its mode. A world-readable credential directory outside the store,
/// linked as `~/.aws`, must be unreadable in the session by its own path,
/// while a world-readable file beside it stays readable (the control).
#[test]
#[serial_test::file_serial]
fn test_sandbox_covers_a_world_readable_link_target_outside_the_store() {
    use std::os::unix::fs::PermissionsExt as _;
    let user_env = ScratchUserEnv::new();
    let fixture = hidden_set_fixture();
    let base = fixture.path().canonicalize().expect("canonical fixture");
    let public = base.join("public-aws");
    std::fs::create_dir_all(&public).expect("dir");
    std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let standin = public.join("credentials");
    std::fs::write(&standin, b"stand-in credentials\n").expect("stand-in");
    std::fs::set_permissions(&standin, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let control = base.join("visible.txt");
    std::fs::write(&control, b"visible\n").expect("control");
    std::fs::set_permissions(&control, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    std::os::unix::fs::symlink(&public, user_env.home().join(".aws")).expect("link");
    let script = format!(
        r#"
        [ -s '{control}' ] || exit 10
        if [ -s '{standin}' ]; then exit 11; fi
        if [ -s '{home}/.aws/credentials' ]; then exit 12; fi
        exit 0
        "#,
        control = control.display(),
        standin = standin.display(),
        home = user_env.home().display(),
    );
    let result = run_hidden_set_script(&script, None);
    assert!(
        result.is_ok(),
        "a world-readable link target outside the store must be hidden: {result:?}"
    );
}

/// A hidden path of Agent Harbor's state that lies under a symbolic link and
/// holds one of the launch's own grants starts: the grant is carried across
/// the cover, as it is when no link is on the way, and is not refused as a
/// "directory the session needs". `~/.agent-harbor` links to a directory
/// outside `HOME` (a layout the spec names), `host-home-credentials/` in it
/// is hidden, and the launch grants `host-home-credentials/proj` by its name
/// in `HOME`. The grant stays readable and the rest of the hidden directory
/// does not. Vacuity guard: the probe ran (`cd=ok`), and the host still
/// reads both files.
#[test]
#[serial_test::file_serial]
fn test_sandbox_carries_a_grant_inside_a_linked_hidden_state_path() {
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let user_env = ScratchUserEnv::new();
    let home = user_env.home().to_path_buf();
    let fixture = tempfile::Builder::new().prefix("l").tempdir_in(&base).expect("fixture");
    let linked_root = fixture.path().join("linked-root");
    let creds = linked_root.join("host-home-credentials");
    for (path, content) in [
        (creds.join("proj").join("grant.txt"), "GRANT"),
        (creds.join("other").join("secret.txt"), "OTHER"),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
        std::fs::write(&path, content).expect("fixture file");
    }
    std::os::unix::fs::symlink(&linked_root, home.join(".agent-harbor")).expect("link");
    let hidden = home.join(".agent-harbor").join("host-home-credentials");
    let grant = hidden.join("proj");
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    let script = format!(
        r#"
        {{
        if cd '{base}'; then echo cd=ok; else echo cd=failed; fi
        echo "grant=$(cat '{grant}/grant.txt' 2>/dev/null)"
        echo "other=$(cat '{hidden}/other/secret.txt' 2>/dev/null)"
        echo "other_target=$(cat '{creds}/other/secret.txt' 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        base = base.display(),
        grant = grant.display(),
        hidden = hidden.display(),
        creds = creds.display(),
        out = out.display(),
    );
    let out_dir_str = out_dir.path().to_string_lossy().to_string();
    let grant_str = grant.to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![
            (out_dir_str.clone(), out_dir_str),
            (grant_str.clone(), grant_str),
        ],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: vec![hidden.to_string_lossy().to_string()],
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .exec_as_pid1()
        .unwrap_or_else(|e| {
            panic!("a grant inside a linked hidden state path must not refuse the start: {e}")
        });

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    let value = |key: &str| {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    assert_eq!(
        value("cd").as_deref(),
        Some("ok"),
        "vacuity: the probe ran:\n{report}"
    );
    let expected = [("grant", "GRANT"), ("other", ""), ("other_target", "")];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(key).as_deref() != Some(*want))
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "the grant must be carried and the rest covered:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
    for (path, content) in [
        (creds.join("proj").join("grant.txt"), "GRANT"),
        (creds.join("other").join("secret.txt"), "OTHER"),
    ] {
        assert_eq!(
            std::fs::read_to_string(&path).expect("host read"),
            content,
            "the fixture is real on the host"
        );
    }
}

/// The same layout, with the grant named by the link's target
/// (`<linked root>/host-home-credentials/proj`) instead of by its name in
/// `HOME`: the cover mounts on the declared path and carries the grants
/// below it by that name, so this grant would be covered without a word.
/// The start is refused instead, naming the link (§5.2).
#[test]
#[serial_test::file_serial]
fn test_sandbox_refuses_a_grant_named_by_a_linked_hidden_state_paths_target() {
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let user_env = ScratchUserEnv::new();
    let home = user_env.home().to_path_buf();
    let fixture = tempfile::Builder::new().prefix("l").tempdir_in(&base).expect("fixture");
    let linked_root = fixture.path().join("linked-root");
    let creds = linked_root.join("host-home-credentials");
    for (path, content) in [
        (creds.join("proj").join("grant.txt"), "GRANT"),
        (creds.join("other").join("secret.txt"), "OTHER"),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
        std::fs::write(&path, content).expect("fixture file");
    }
    std::os::unix::fs::symlink(&linked_root, home.join(".agent-harbor")).expect("link");
    let hidden = home.join(".agent-harbor").join("host-home-credentials");
    let grant = creds.join("proj");
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    let script = format!(
        r#"
        {{
        if cd '{base}'; then echo cd=ok; else echo cd=failed; fi
        echo "grant=$(cat '{grant}/grant.txt' 2>/dev/null)"
        echo "other=$(cat '{hidden}/other/secret.txt' 2>/dev/null)"
        echo "other_target=$(cat '{creds}/other/secret.txt' 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        base = base.display(),
        grant = grant.display(),
        hidden = hidden.display(),
        creds = creds.display(),
        out = out.display(),
    );
    let out_dir_str = out_dir.path().to_string_lossy().to_string();
    let grant_str = grant.to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![
            (out_dir_str.clone(), out_dir_str),
            (grant_str.clone(), grant_str),
        ],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: vec![hidden.to_string_lossy().to_string()],
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .exec_as_pid1();
    let message = match result {
        Ok(()) => panic!("a grant named by a linked hidden path's target must refuse the start"),
        Err(e) => e.to_string(),
    };
    assert!(
        message.contains("refusing to start") && message.contains(".agent-harbor"),
        "the refusal names the link: {message}"
    );
    // The probe never ran, and the host is unchanged.
    assert!(!out.exists(), "the probe ran");
    for (path, content) in [
        (creds.join("proj").join("grant.txt"), "GRANT"),
        (creds.join("other").join("secret.txt"), "OTHER"),
    ] {
        assert_eq!(
            std::fs::read_to_string(&path).expect("host read"),
            content,
            "the fixture is real on the host"
        );
    }
}

/// A hidden link to a directory the session needs, or to one containing it,
/// refuses the start with a message naming the link, instead of covering
/// that directory: the workspace, the home itself, a system directory.
#[test]
#[serial_test::file_serial]
fn test_sandbox_refuses_hidden_links_to_needed_directories() {
    /// The link's target, from the home and the workspace.
    type LinkTarget = dyn Fn(&std::path::Path, &std::path::Path) -> std::path::PathBuf;
    let cases: [(&str, &LinkTarget); 3] = [
        (".kube", &|_, workspace| workspace.to_path_buf()),
        (".ssh", &|home, _| home.to_path_buf()),
        (".aws", &|_, _| std::path::PathBuf::from("/etc")),
    ];
    for (name, target) in cases {
        let user_env = ScratchUserEnv::new();
        let fixture = hidden_set_fixture();
        let workspace = fixture.path().canonicalize().expect("canonical fixture").join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let home = user_env.home().to_path_buf();
        std::os::unix::fs::symlink(target(&home, &workspace), home.join(name)).expect("link");
        let result = run_hidden_set_script("exit 0", Some(&workspace));
        let message = match &result {
            Ok(()) => panic!("a hidden {name} linked to a needed directory must refuse the start"),
            Err(e) => e.to_string(),
        };
        // Where the target is a path the session shows, the check of the
        // credential folders answers first. Both refusals name the link.
        let refused =
            message.contains("refusing to start") || message.contains("a sandbox cannot show");
        assert!(
            refused && message.contains(name),
            "the refusal must name the link {name}: {message}"
        );
        std::fs::remove_file(home.join(name)).expect("remove link");
    }
}

/// A ZFS snapshot of a dataset holds a copy of every file the sandbox hides
/// at its live path, reachable at `<mount point>/.zfs/snapshot/<name>/...`
/// even with `snapdir=hidden`. The dataset's `.zfs` must be unreachable in
/// the session, while a file in the live dataset stays readable (the
/// control).
///
/// It needs a ZFS dataset with a snapshot that holds a stand-in file, which
/// only root can make, so it runs where the environment names them:
/// `AH_TEST_ZFS_SNAPSHOT_STANDIN` (the stand-in's path through `.zfs`, under
/// `<mount point>/.zfs/snapshot/<name>/`) and `AH_TEST_ZFS_LIVE_CONTROL` (a
/// readable file in the live dataset). Without them it checks nothing.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_zfs_snapshot_directories() {
    let (Some(standin), Some(control)) = (
        std::env::var_os("AH_TEST_ZFS_SNAPSHOT_STANDIN"),
        std::env::var_os("AH_TEST_ZFS_LIVE_CONTROL"),
    ) else {
        ci_skip_tracker::skip_void!("no ZFS stand-in named (AH_TEST_ZFS_SNAPSHOT_STANDIN)");
    };
    let standin = std::path::PathBuf::from(standin);
    let control = std::path::PathBuf::from(control);
    assert!(
        standin.to_string_lossy().contains("/.zfs/snapshot/"),
        "the stand-in must be named through a .zfs snapshot directory: {}",
        standin.display()
    );
    let expected = std::fs::read_to_string(&standin).expect("the stand-in is readable on the host");
    assert!(!expected.is_empty(), "the stand-in must not be empty");
    let _user_env = ScratchUserEnv::new();
    let script = format!(
        r#"
        [ -s '{control}' ] || {{ echo "control not readable" >&2; exit 10; }}
        if [ -s '{standin}' ]; then echo "snapshot copy readable" >&2; exit 11; fi
        zfs_dir='{zfs}'
        if ls -A "$zfs_dir" 2>/dev/null | grep -q .; then echo ".zfs lists entries" >&2; exit 12; fi
        exit 0
        "#,
        control = control.display(),
        standin = standin.display(),
        zfs = standin
            .to_string_lossy()
            .split("/.zfs/")
            .next()
            .map(|mount| format!("{mount}/.zfs"))
            .unwrap_or_default(),
    );
    let result = run_hidden_set_script(&script, None);
    assert!(
        result.is_ok(),
        "a ZFS snapshot directory must be hidden: {result:?}"
    );
}

/// SDS1: Agent Harbor's own state is hidden inside the sandbox
/// (`Sensitive-Data-Sources.md` § "Session availability"). With `AH_HOME`
/// pointing at a fixture state root, the daemon database and the history key
/// file read as empty and `recordings/` lists nothing. The root is hidden
/// whole (`ProcessManager::hide_state_roots_whole`), so an unrelated file in
/// it reads as empty too, while a file beside the root, which nothing hides,
/// stays readable: the control that the workload ran and reads the fixture's
/// filesystem.
///
/// The fixture lives under the workspace `target/` directory rather than
/// `/tmp`, because the sandbox's private `/tmp` would hide a `/tmp` fixture on
/// its own and make the test pass vacuously.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_agent_harbor_state() {
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let _user_env = ScratchUserEnv::new();
    let home = tempfile::tempdir_in(&base).expect("fixture AH_HOME");
    let root = home.path().canonicalize().expect("canonical fixture");
    std::fs::write(root.join("daemon.sqlite"), b"FIXTURE-DATABASE").expect("db");
    std::fs::write(root.join("chat-history.master.key"), b"FIXTURE-KEY").expect("key");
    std::fs::create_dir_all(root.join("recordings").join("s1")).expect("recordings");
    std::fs::write(
        root.join("recordings").join("s1").join("recording.ahr"),
        b"x",
    )
    .expect("rec");
    std::fs::write(root.join("unrelated.txt"), b"UNRELATED").expect("unrelated");
    let beside_dir = tempfile::tempdir_in(&base).expect("beside the root");
    let beside = beside_dir.path().canonicalize().expect("canonical beside");
    std::fs::write(beside.join("visible.txt"), b"VISIBLE").expect("visible");
    // The sandbox resolves the set from the environment captured before it
    // forks; nextest runs each test in its own process.
    std::env::set_var("AH_HOME", &root);

    let r = root.display();
    let b = beside.display();
    let check_script = format!(
        r#"
        set -u
        [ "$(cat '{b}/visible.txt')" = "VISIBLE" ] || {{ echo "control file unreadable" >&2; exit 2; }}
        u=$(cat '{r}/unrelated.txt' 2>/dev/null || true)
        [ -z "$u" ] || {{ echo "the state root is not hidden whole" >&2; exit 1; }}
        db=$(cat '{r}/daemon.sqlite' 2>/dev/null || true)
        [ -z "$db" ] || {{ echo "daemon.sqlite readable" >&2; exit 1; }}
        key=$(cat '{r}/chat-history.master.key' 2>/dev/null || true)
        [ -z "$key" ] || {{ echo "history key readable" >&2; exit 1; }}
        n=$(ls -A '{r}/recordings' 2>/dev/null | wc -l)
        [ "$n" = "0" ] || {{ echo "recordings visible: $n" >&2; exit 1; }}
    "#
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .exec_as_pid1();
    std::env::remove_var("AH_HOME");
    // Negative control: outside the sandbox the fixture is readable.
    assert_eq!(
        std::fs::read(root.join("daemon.sqlite")).expect("host read"),
        b"FIXTURE-DATABASE"
    );
    if let Err(e) = result {
        panic!("Agent Harbor state is visible inside the sandbox (or the launch failed): {e}");
    }
}

/// The managed state root is hidden whole. With `AH_HOME` unset
/// (the scratch environment unsets it), the default root `~/.agent-harbor`
/// and a root the launcher names (`ProcessManager::with_agent_harbor_state_root`)
/// each read as an empty directory, their sentinels gone. Negative controls:
/// a file beside the named root and a file elsewhere in `HOME` stay readable,
/// so an empty answer is the hiding, not an unreadable fixture. Vacuity guard:
/// the probe ran (`cd=ok`), and the host still reads every sentinel.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_the_managed_state_root() {
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let user_env = ScratchUserEnv::new();
    let home = user_env.home().to_path_buf();
    let default_root = home.join(".agent-harbor");
    let fixture = tempfile::Builder::new().prefix("m").tempdir_in(&base).expect("fixture");
    let named_root = fixture.path().join("named-root");
    let beside = fixture.path().join("beside");
    let control_dir = home.join("control");
    let sentinel = |root: &std::path::Path| root.join("agents").join(".hidden-root-sentinel");
    for (path, content) in [
        (sentinel(&default_root), "DEFAULT-ROOT"),
        (sentinel(&named_root), "NAMED-ROOT"),
        (beside.join("visible.txt"), "BESIDE"),
        (control_dir.join("visible.txt"), "CONTROL"),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
        std::fs::write(&path, content).expect("fixture file");
    }
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    let script = format!(
        r#"
        {{
        if cd '{base}'; then echo cd=ok; else echo cd=failed; fi
        echo "default=$(cat '{default_sentinel}' 2>/dev/null)"
        echo "default_ls=$(ls -A '{default_root}' 2>/dev/null | tr '\n' ,)"
        echo "named=$(cat '{named_sentinel}' 2>/dev/null)"
        echo "named_ls=$(ls -A '{named_root}' 2>/dev/null | tr '\n' ,)"
        echo "beside=$(cat '{beside}' 2>/dev/null)"
        echo "control=$(cat '{control}' 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        base = base.display(),
        default_sentinel = sentinel(&default_root).display(),
        default_root = default_root.display(),
        named_sentinel = sentinel(&named_root).display(),
        named_root = named_root.display(),
        beside = beside.join("visible.txt").display(),
        control = control_dir.join("visible.txt").display(),
        out = out.display(),
    );
    let out_dir_str = out_dir.path().to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(out_dir_str.clone(), out_dir_str)],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .with_agent_harbor_state_root(Some(named_root.clone()))
        .exec_as_pid1()
        .unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    let value = |key: &str| {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    assert_eq!(
        value("cd").as_deref(),
        Some("ok"),
        "vacuity: the probe ran:\n{report}"
    );
    let expected = [
        ("default", ""),
        ("default_ls", ""),
        ("named", ""),
        ("named_ls", ""),
        ("beside", "BESIDE"),
        ("control", "CONTROL"),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(key).as_deref() != Some(*want))
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "the managed state root is not hidden whole:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
    for (root, content) in [(&default_root, "DEFAULT-ROOT"), (&named_root, "NAMED-ROOT")] {
        assert_eq!(
            std::fs::read_to_string(sentinel(root)).expect("host read"),
            content,
            "the fixture is real on the host"
        );
    }
}

/// A managed state root the launch grants itself is not hidden whole; the
/// directories of other agents and sessions in it (`MANAGED_AGENT_DIR_NAMES`)
/// still are, and the agent's own home, granted on its own, stays readable.
/// Vacuity guards: the probe ran, and files elsewhere in the root are
/// readable, so the root was not hidden whole.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_agent_directories_of_a_granted_state_root() {
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let user_env = ScratchUserEnv::new();
    let home = user_env.home().to_path_buf();
    let fixture = tempfile::Builder::new().prefix("g").tempdir_in(&base).expect("fixture");
    let root = fixture.path().join("granted-root");
    let own = root.join("agents").join("own");
    let files = [
        ("own", own.join("file"), "OWN"),
        (
            "other",
            root.join("agents").join("other").join("file"),
            "OTHER",
        ),
        (
            "session",
            root.join("agent-config").join("sessions").join("s").join("file"),
            "SESSION",
        ),
        (
            "projection",
            root.join("host-home-credentials").join("p").join("file"),
            "PROJECTION",
        ),
        ("beside", root.join("agent-config").join("file"), "BESIDE"),
        ("plain", root.join("file"), "PLAIN"),
        ("control", home.join("control").join("file"), "CONTROL"),
    ];
    for (_, path, content) in &files {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
        std::fs::write(path, content).expect("fixture file");
    }
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    let reads: String = files
        .iter()
        .map(|(key, path, _)| format!("echo \"{key}=$(cat '{}' 2>/dev/null)\"\n", path.display()))
        .collect();
    let script = format!(
        "{{\nif cd '{}'; then echo cd=ok; else echo cd=failed; fi\n{reads}}} > '{}' 2>&1\n",
        base.display(),
        out.display(),
    );
    let out_dir_str = out_dir.path().to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: [
            out_dir_str,
            root.display().to_string(),
            own.display().to_string(),
        ]
        .into_iter()
        .map(|path| (path.clone(), path))
        .collect(),
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .with_agent_harbor_state_root(Some(root.clone()))
        .exec_as_pid1()
        .unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    let value = |key: &str| {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    assert_eq!(
        value("cd").as_deref(),
        Some("ok"),
        "vacuity: the probe ran:\n{report}"
    );
    let hidden = ["other", "session", "projection"];
    let wrong: Vec<String> = files
        .iter()
        .map(|(key, _, content)| (*key, if hidden.contains(key) { "" } else { *content }))
        .filter(|(key, want)| value(key).as_deref() != Some(*want))
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "a granted state root shows the wrong directories:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
    for (key, path, content) in &files {
        assert_eq!(
            std::fs::read_to_string(path).expect("host read"),
            *content,
            "the host still has {key}"
        );
    }
}

/// SDS1, note of 2026-11-25 (`Sensitive-Data-Sources.md`;
/// `Local-Sandboxing-on-Linux.md` §5.4.1): a **visible** state root's
/// daemon endpoints are hidden. With `AH_HOME` at a fixture root that no
/// hidden directory covers, the daemon's control socket (`daemon.sock`) and
/// ACP socket (`acp.sock`) refuse a connect and are not sockets any more, and
/// its PID file (`server.pid`) reads empty, while the task-manager socket in
/// the root's `run/task-manager/` leaf (`Auto-Daemonization.md` AD-AREQ10),
/// carried read-only as a launch carries it, stays connectable. The root is
/// hidden whole (`ProcessManager::hide_state_roots_whole`): the workload can
/// still enter it, and an unrelated file in it reads empty like the rest.
///
/// The listeners are real sockets bound by this process, which is all the
/// claim is about: what a workload can reach at those paths. The same
/// connects from this unsandboxed process succeed, so each refusal is the
/// sandbox's. The fixture lives under `target/` for the reason
/// `test_sandbox_hides_agent_harbor_state` gives (a `/tmp` root is hidden
/// whole and would pass vacuously).
///
/// Every socket is bound and connected by a path relative to the fixture
/// root, on both sides of the sandbox: `sun_path` holds at most 107 bytes on
/// Linux (<https://man7.org/linux/man-pages/man7/unix.7.html>), and the
/// absolute path of `run/task-manager/task-manager.sock` under `target/`
/// passes that in a checkout with a long path, so the test's outcome would
/// otherwise depend on where the checkout is. A relative name resolves
/// through the same mounts, so the sandbox's hiding is what is tested.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_the_daemon_endpoints_of_a_visible_state_root() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let _user_env = ScratchUserEnv::new();
    let home = tempfile::Builder::new().prefix("e").tempdir_in(&base).expect("fixture AH_HOME");
    let root = home.path().to_path_buf();
    let leaf = root.join("run").join("task-manager");
    std::fs::create_dir_all(&leaf).expect("run/task-manager");
    // Relative names keep each socket path short (see the doc comment).
    // nextest runs each test in a process of its own, so changing this
    // process's working directory reaches no other test; it is restored below.
    let previous_cwd = std::env::current_dir().expect("current directory");
    std::env::set_current_dir(&root).expect("enter the fixture root");
    const DAEMON_SOCK: &str = "daemon.sock";
    const ACP_SOCK: &str = "acp.sock";
    const TASK_MANAGER_SOCK: &str = "run/task-manager/task-manager.sock";
    let _control = UnixListener::bind(DAEMON_SOCK).expect("bind daemon.sock");
    let _acp = UnixListener::bind(ACP_SOCK).expect("bind acp.sock");
    let _task_manager = UnixListener::bind(TASK_MANAGER_SOCK).expect("bind task-manager.sock");
    std::fs::write(root.join("server.pid"), b"{\"pid\":1,\"FIXTURE\":true}").expect("pid file");
    std::fs::write(root.join("visible.txt"), b"VISIBLE").expect("visible");
    // The control: unsandboxed, every endpoint is reachable.
    for socket in [DAEMON_SOCK, ACP_SOCK, TASK_MANAGER_SOCK] {
        UnixStream::connect(socket).unwrap_or_else(|e| panic!("control connect {socket}: {e}"));
    }
    // SAFETY: nextest runs each test in a process of its own; the sandbox
    // resolves the set from the environment captured before it forks.
    unsafe { std::env::set_var("AH_HOME", &root) };

    // The report goes to a directory of its own beside the root, the one
    // path the sandbox is granted to write.
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    let script = format!(
        r#"
        CONNECT='import socket,sys
s=socket.socket(socket.AF_UNIX)
try:
  s.connect(sys.argv[2]); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'
        {{
        if cd '{r}'; then echo cd=ok; else echo cd=failed; fi
        python3 -c "$CONNECT" daemon_sock '{daemon}'
        python3 -c "$CONNECT" acp_sock '{acp}'
        python3 -c "$CONNECT" task_manager '{task_manager}'
        if [ -S '{daemon}' ]; then echo daemon_sock_is_socket=yes; else echo daemon_sock_is_socket=no; fi
        if [ -S '{acp}' ]; then echo acp_sock_is_socket=yes; else echo acp_sock_is_socket=no; fi
        echo "server_pid=$(cat '{r}/server.pid' 2>/dev/null)"
        echo "visible=$(cat '{r}/visible.txt' 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        r = root.display(),
        daemon = DAEMON_SOCK,
        acp = ACP_SOCK,
        task_manager = TASK_MANAGER_SOCK,
        out = out.display(),
    );
    let out_dir_str = out_dir.path().to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        // Only the report needs writing; the root itself is not granted.
        bind_mounts: vec![(out_dir_str.clone(), out_dir_str)],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: vec![leaf.to_string_lossy().to_string()],
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .exec_as_pid1();
    // SAFETY: as above.
    unsafe { std::env::remove_var("AH_HOME") };
    std::env::set_current_dir(&previous_cwd).expect("restore the working directory");
    result.unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    let value = |key: &str| {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    let expected = [
        ("daemon_sock", "failed"),
        ("acp_sock", "failed"),
        ("daemon_sock_is_socket", "no"),
        ("acp_sock_is_socket", "no"),
        ("server_pid", ""),
        ("task_manager", "ok"),
        ("visible", ""),
        ("cd", "ok"),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(key).as_deref() != Some(*want))
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "the sandbox exposes the daemon endpoints of a visible state root:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
    // The fixture is real: the host still sees the PID file's content.
    assert!(
        std::fs::read_to_string(root.join("server.pid"))
            .expect("host read")
            .contains("FIXTURE")
    );
}

/// SDS1, note of 2026-11-25 (`Sensitive-Data-Sources.md`;
/// `Local-Sandboxing-on-Linux.md` §5.4.1, "The daemon's own endpoints are
/// hidden"): a daemon that binds its endpoints **after** the sandbox started
/// does not become reachable from it. With `AH_HOME` at a visible fixture
/// root, while the workload runs, this process plays the daemon:
///
/// - a daemon that starts during the session binds `daemon.sock`, which did
///   not exist when the sandbox started;
/// - a daemon that restarts unlinks `acp.sock` (bound before the sandbox
///   started) and binds it again, and rewrites `server.pid` the way
///   `ah_server::pidfile::write_pid_file_atomic` does (a temporary file
///   renamed over it). Unlinking or renaming over a mount point from another
///   mount namespace detaches that namespace's mount (Linux 3.18 and later),
///   so a cover made over the entry at start does not survive it.
///
/// The workload then can connect to neither socket and reads nothing from
/// the PID file. Two positive controls, created the same way at the same
/// moment, show the probe is not vacuous: a socket in the root's
/// `run/task-manager/` leaf (carried read-only as a launch carries it,
/// `Auto-Daemonization.md` AD-AREQ10), and a socket in a directory beside the
/// root, are both connectable. The host-side connects succeed too, so each
/// refusal is the sandbox's.
///
/// The workload and this process take turns through two marker files in the
/// report directory (the one path the sandbox is granted to write): the
/// workload writes `ready` once it runs, this process then binds and writes
/// `go`, and only then does the workload probe. Sockets are bound and
/// connected by paths relative to the fixture root, for the `sun_path` length
/// reason [`test_sandbox_hides_the_daemon_endpoints_of_a_visible_state_root`]
/// gives. No mock: the listeners are real sockets and the sandbox is the
/// production one.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_daemon_endpoints_bound_after_it_starts() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let mut log = TestLog::new("test_sandbox_hides_daemon_endpoints_bound_after_it_starts");
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let _user_env = ScratchUserEnv::new();
    let home = tempfile::Builder::new().prefix("l").tempdir_in(&base).expect("fixture AH_HOME");
    let root = home.path().to_path_buf();
    let leaf = root.join("run").join("task-manager");
    std::fs::create_dir_all(&leaf).expect("run/task-manager");
    // A directory beside the root that nothing hides: the outside control.
    let beside = tempfile::Builder::new().prefix("c").tempdir_in(&base).expect("beside dir");
    let beside_name = beside.path().file_name().expect("name").to_string_lossy().to_string();
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    let ready = out_dir.path().join("ready");
    let go = out_dir.path().join("go");
    log.record(format_args!("state root: {}", root.display()));

    // Relative names keep each socket path short; nextest runs each test in a
    // process of its own, so the working directory reaches no other test.
    let previous_cwd = std::env::current_dir().expect("current directory");
    std::env::set_current_dir(&root).expect("enter the fixture root");
    const DAEMON_SOCK: &str = "daemon.sock";
    const ACP_SOCK: &str = "acp.sock";
    const TASK_MANAGER_SOCK: &str = "run/task-manager/task-manager.sock";
    let beside_sock = format!("../{beside_name}/control.sock");
    // Before the sandbox starts: an ACP socket and a PID file exist, as for a
    // daemon that is running; the control socket does not.
    let acp_before = UnixListener::bind(ACP_SOCK).expect("bind acp.sock");
    std::fs::write(root.join("server.pid"), b"{\"FIXTURE\":\"OLD\"}").expect("pid file");
    assert!(
        !root.join(DAEMON_SOCK).exists(),
        "no control socket at start"
    );
    // SAFETY: nextest runs each test in a process of its own; the sandbox
    // resolves the set from the environment captured before it forks.
    unsafe { std::env::set_var("AH_HOME", &root) };

    // The daemon, started or restarted while the workload runs.
    let daemon = {
        let (ready, go, root, beside_sock) =
            (ready.clone(), go.clone(), root.clone(), beside_sock.clone());
        std::thread::spawn(move || -> Result<Vec<UnixListener>, String> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !ready.exists() {
                if std::time::Instant::now() > deadline {
                    return Err("the workload never signalled it was running".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let bind =
                |path: &str| UnixListener::bind(path).map_err(|e| format!("bind {path}: {e}"));
            // A cold start: the control socket appears for the first time.
            let control = bind(DAEMON_SOCK)?;
            // A restart: the ACP socket is unlinked and bound again.
            drop(acp_before);
            std::fs::remove_file(ACP_SOCK).map_err(|e| format!("unlink acp.sock: {e}"))?;
            let acp = bind(ACP_SOCK)?;
            // ... and the PID file is rewritten by a rename over it.
            let tmp = root.join("server.pid.tmp");
            std::fs::write(&tmp, b"{\"FIXTURE\":\"NEW\"}").map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, root.join("server.pid")).map_err(|e| e.to_string())?;
            // The positive controls, created at the same moment.
            let task_manager = bind(TASK_MANAGER_SOCK)?;
            let outside = bind(&beside_sock)?;
            // The host control: unsandboxed, every endpoint is reachable.
            for socket in [
                DAEMON_SOCK,
                ACP_SOCK,
                TASK_MANAGER_SOCK,
                beside_sock.as_str(),
            ] {
                UnixStream::connect(socket)
                    .map_err(|e| format!("host control connect {socket}: {e}"))?;
            }
            std::fs::write(&go, b"go").map_err(|e| e.to_string())?;
            Ok(vec![control, acp, task_manager, outside])
        })
    };

    let script = format!(
        r#"
        CONNECT='import socket,sys
s=socket.socket(socket.AF_UNIX)
try:
  s.connect(sys.argv[2]); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'
        {{
        if cd '{r}'; then echo cd=ok; else echo cd=failed; fi
        echo running > '{ready}'
        i=0
        while [ ! -e '{go}' ]; do
          i=$((i+1)); if [ "$i" -gt 600 ]; then echo go=timeout; break; fi
          sleep 0.1
        done
        python3 -c "$CONNECT" daemon_sock '{daemon}'
        python3 -c "$CONNECT" acp_sock '{acp}'
        python3 -c "$CONNECT" task_manager '{task_manager}'
        python3 -c "$CONNECT" beside '{beside}'
        echo "server_pid=$(cat server.pid 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        r = root.display(),
        ready = ready.display(),
        go = go.display(),
        daemon = DAEMON_SOCK,
        acp = ACP_SOCK,
        task_manager = TASK_MANAGER_SOCK,
        beside = beside_sock,
        out = out.display(),
    );
    log.record(format_args!("workload script:{script}"));
    let out_dir_str = out_dir.path().to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(out_dir_str.clone(), out_dir_str)],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: vec![leaf.to_string_lossy().to_string()],
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .exec_as_pid1();
    // SAFETY: as above.
    unsafe { std::env::remove_var("AH_HOME") };
    std::env::set_current_dir(&previous_cwd).expect("restore the working directory");
    let listeners = daemon.join().expect("the daemon thread panicked");
    log.record(format_args!(
        "workload result: {result:?}; daemon: {:?}",
        listeners.as_ref().map(Vec::len)
    ));
    result.unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));
    let _listeners = listeners.unwrap_or_else(|e| panic!("the daemon side failed: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    log.record(format_args!("report:\n{report}"));
    let value = |key: &str| {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    };
    let expected = [
        ("cd", Some("ok")),
        ("go", None),
        ("daemon_sock", Some("failed")),
        ("acp_sock", Some("failed")),
        ("server_pid", Some("")),
        ("task_manager", Some("ok")),
        ("beside", Some("ok")),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(key).as_deref() != *want)
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "the sandbox exposes daemon endpoints bound after it started:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
    // The fixture is real: the host sees the rewritten PID file.
    assert!(
        std::fs::read_to_string(root.join("server.pid"))
            .expect("host read")
            .contains("NEW")
    );
}

/// The pieces the late-endpoint tests below share: a probe script's
/// `key=value` report, a wait for a marker file, and the launch itself.
mod late_endpoint_probe {
    use super::*;

    /// The Python one-liner every probe uses to try a `connect(2)`: prints
    /// `<key>=ok` or `<key>=failed`.
    pub(super) const CONNECT: &str = r#"CONNECT='import socket,sys
s=socket.socket(socket.AF_UNIX)
try:
  s.connect(sys.argv[2]); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'"#;

    /// A shell fragment that waits (at most 60 s) for `marker` to exist.
    pub(super) fn wait_for(marker: &std::path::Path) -> String {
        format!(
            "i=0; while [ ! -e '{m}' ]; do i=$((i+1)); if [ \"$i\" -gt 600 ]; then \
             echo wait=timeout; break; fi; sleep 0.1; done",
            m = marker.display()
        )
    }

    /// Wait in this process (at most 60 s) for `marker` to exist.
    pub(super) fn await_marker(marker: &std::path::Path) -> Result<(), String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !marker.exists() {
            if std::time::Instant::now() > deadline {
                return Err(format!("{} never appeared", marker.display()));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(())
    }

    /// The value of `key` in a `key=value` report.
    pub(super) fn value(report: &str, key: &str) -> Option<String> {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::to_string)
    }

    /// Run `script` in a dynamic-posture sandbox that may write only
    /// `out_dir` and carries `endpoint_dirs`, as the hiding tests above do.
    pub(super) fn run(
        script: String,
        out_dir: &std::path::Path,
        endpoint_dirs: Vec<String>,
    ) -> crate::Result<()> {
        run_granting(script, out_dir, endpoint_dirs, &[])
    }

    /// [`run`], with each of `grants` also bound read-write onto itself, as
    /// a `--mount-rw` grant is.
    pub(super) fn run_granting(
        script: String,
        out_dir: &std::path::Path,
        endpoint_dirs: Vec<String>,
        grants: &[std::path::PathBuf],
    ) -> crate::Result<()> {
        let mut bind_mounts: Vec<(String, String)> = grants
            .iter()
            .map(|grant| {
                let grant = grant.to_string_lossy().to_string();
                (grant.clone(), grant)
            })
            .collect();
        let out_dir = out_dir.to_string_lossy().to_string();
        bind_mounts.push((out_dir.clone(), out_dir));
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), script],
            working_dir: None,
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let filesystem = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts,
            working_dir: None,
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode: false,
            ipc_endpoint_dirs: endpoint_dirs,
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: Some(format!("{uid} {uid} 1")),
            gid_map: Some(format!("{gid} {gid} 1")),
        };
        ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .with_filesystem_config(filesystem)
            .exec_as_pid1()
    }
}

/// SDS1, note of 2026-11-25 (`Local-Sandboxing-on-Linux.md` §5.4.1): an
/// `AH_HOME` too long for the `run/task-manager/` socket path keeps its
/// task-manager socket on the transition path `$AH_HOME/task-manager.sock`
/// (`Auto-Daemonization.md` AD-AREQ10), so the launch carries the root itself
/// as the socket's directory. The root is still hidden whole: the one socket
/// is carried across the tmpfs on its own, read-only, and a `daemon.sock`
/// the daemon binds after the sandbox started, its `server.pid` and an
/// unrelated file stay out of reach.
///
/// The test names the root as the endpoint directory directly, which is what
/// a launch with a long `AH_HOME` does (`sandbox_task_manager_socket_dirs`),
/// without depending on the checkout's path length. Positive controls: the
/// carried task-manager socket connects, and a socket bound beside the root
/// at the same moment as `daemon.sock` connects. The workload also tries to
/// unlink the carried socket, which a mount point refuses.
///
/// After the probe the daemon "restarts" the task-manager socket (unlinks it
/// and binds it again) and the workload probes once more. A host unlink
/// detaches the sandbox's bind of that path (Linux 3.18 and later), so the
/// new socket is not reachable from this sandbox: that result is recorded in
/// the report and the test log as the evidence for the limit the spec states,
/// not asserted. No mock: real listeners, the production sandbox.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_a_root_whose_transition_socket_it_carries() {
    use late_endpoint_probe::{CONNECT, await_marker, value, wait_for};
    use std::os::unix::net::{UnixListener, UnixStream};
    let mut log = TestLog::new("test_sandbox_hides_a_root_whose_transition_socket_it_carries");
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let _user_env = ScratchUserEnv::new();
    let home = tempfile::Builder::new().prefix("t").tempdir_in(&base).expect("fixture AH_HOME");
    let root = home.path().to_path_buf();
    let beside = tempfile::Builder::new().prefix("c").tempdir_in(&base).expect("beside dir");
    let beside_name = beside.path().file_name().expect("name").to_string_lossy().to_string();
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let (out, ready, go, probed, go2) = (
        out_dir.path().join("report"),
        out_dir.path().join("ready"),
        out_dir.path().join("go"),
        out_dir.path().join("probed"),
        out_dir.path().join("go2"),
    );
    log.record(format_args!("state root: {}", root.display()));
    let previous_cwd = std::env::current_dir().expect("current directory");
    std::env::set_current_dir(&root).expect("enter the fixture root");
    const TASK_MANAGER_SOCK: &str = "task-manager.sock";
    const DAEMON_SOCK: &str = "daemon.sock";
    let beside_sock = format!("../{beside_name}/control.sock");
    let task_manager_before = UnixListener::bind(TASK_MANAGER_SOCK).expect("bind task-manager");
    std::fs::write(root.join("unrelated.txt"), b"UNRELATED").expect("unrelated");
    // SAFETY: nextest runs each test in a process of its own; the sandbox
    // resolves the set from the environment captured before it forks.
    unsafe { std::env::set_var("AH_HOME", &root) };

    let daemon = {
        let (ready, go, probed, go2, root, beside_sock) = (
            ready.clone(),
            go.clone(),
            probed.clone(),
            go2.clone(),
            root.clone(),
            beside_sock.clone(),
        );
        std::thread::spawn(move || -> Result<Vec<UnixListener>, String> {
            let bind =
                |path: &str| UnixListener::bind(path).map_err(|e| format!("bind {path}: {e}"));
            await_marker(&ready)?;
            let control = bind(DAEMON_SOCK)?;
            std::fs::write(root.join("server.pid"), b"{\"FIXTURE\":\"NEW\"}")
                .map_err(|e| e.to_string())?;
            let outside = bind(&beside_sock)?;
            for socket in [DAEMON_SOCK, TASK_MANAGER_SOCK, beside_sock.as_str()] {
                UnixStream::connect(socket)
                    .map_err(|e| format!("host control connect {socket}: {e}"))?;
            }
            std::fs::write(&go, b"go").map_err(|e| e.to_string())?;
            // The restart round: unlink and bind the task-manager socket again.
            await_marker(&probed)?;
            drop(task_manager_before);
            std::fs::remove_file(TASK_MANAGER_SOCK).map_err(|e| format!("unlink: {e}"))?;
            let task_manager_after = bind(TASK_MANAGER_SOCK)?;
            std::fs::write(&go2, b"go").map_err(|e| e.to_string())?;
            Ok(vec![control, outside, task_manager_after])
        })
    };

    let script = format!(
        r#"
        {CONNECT}
        {{
        if cd '{r}'; then echo cd=ok; else echo cd=failed; fi
        echo running > '{ready}'
        {wait_go}
        python3 -c "$CONNECT" task_manager '{tm}'
        python3 -c "$CONNECT" daemon_sock '{daemon}'
        python3 -c "$CONNECT" beside '{beside}'
        echo "server_pid=$(cat server.pid 2>/dev/null)"
        echo "unrelated=$(cat unrelated.txt 2>/dev/null)"
        if rm -f '{tm}' 2>/dev/null && [ ! -e '{tm}' ]; then echo tm_unlink=done; else echo tm_unlink=refused; fi
        python3 -c "$CONNECT" task_manager_after_unlink_attempt '{tm}'
        echo probed > '{probed}'
        {wait_go2}
        python3 -c "$CONNECT" task_manager_after_restart '{tm}'
        }} > '{out}' 2>&1
        "#,
        r = root.display(),
        ready = ready.display(),
        wait_go = wait_for(&go),
        wait_go2 = wait_for(&go2),
        probed = probed.display(),
        tm = TASK_MANAGER_SOCK,
        daemon = DAEMON_SOCK,
        beside = beside_sock,
        out = out.display(),
    );
    log.record(format_args!("workload script:{script}"));
    let result = late_endpoint_probe::run(
        script,
        out_dir.path(),
        vec![root.to_string_lossy().to_string()],
    );
    // SAFETY: as above.
    unsafe { std::env::remove_var("AH_HOME") };
    std::env::set_current_dir(&previous_cwd).expect("restore the working directory");
    let listeners = daemon.join().expect("the daemon thread panicked");
    log.record(format_args!("workload result: {result:?}"));
    result.unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));
    let _listeners = listeners.unwrap_or_else(|e| panic!("the daemon side failed: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    log.record(format_args!("report:\n{report}"));
    let expected = [
        ("cd", Some("ok")),
        ("wait", None),
        ("task_manager", Some("ok")),
        ("daemon_sock", Some("failed")),
        ("beside", Some("ok")),
        ("server_pid", Some("")),
        ("unrelated", Some("")),
        ("tm_unlink", Some("refused")),
        ("task_manager_after_unlink_attempt", Some("ok")),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(&report, key).as_deref() != *want)
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(&report, key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "the root carrying a transition socket is not hidden whole:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
}

/// SDS1, note of 2026-11-25 (`Local-Sandboxing-on-Linux.md` §5.2, §5.4.1): a
/// state root that does not exist when the sandbox is launched is created by
/// the launcher, owner-only, before it forks, so the sandbox hides it whole,
/// and a daemon that creates its endpoints there during the session cannot
/// be reached. Two such roots: the XDG state root
/// (`$XDG_STATE_HOME/agent-harbor`, where a release daemon keeps
/// `server.pid`) and the daemon's socket directory when `XDG_RUNTIME_DIR` is
/// unset (`$XDG_DATA_HOME/agentharbor`, `ah_server::paths::default_control_socket_path`
/// and `ah_acp_bridge::default_uds_path`). Mid-session this process creates
/// in each what such a daemon would: `server.pid` and `daemon.sock` in the
/// first, `daemon.sock` and `acp.sock` in the second. The positive control is
/// a socket bound at the same moment in a sibling directory that is not an
/// Agent Harbor directory; it connects. No mock: real listeners, the
/// production sandbox.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_state_roots_absent_at_launch() {
    use late_endpoint_probe::{CONNECT, await_marker, value, wait_for};
    use std::os::unix::net::{UnixListener, UnixStream};
    let mut log = TestLog::new("test_sandbox_hides_state_roots_absent_at_launch");
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let _user_env = ScratchUserEnv::new();
    let fixture = tempfile::Builder::new().prefix("a").tempdir_in(&base).expect("fixture");
    let dir = fixture.path().to_path_buf();
    for sub in ["state", "data", "other", "ah"] {
        std::fs::create_dir_all(dir.join(sub)).expect("fixture dirs");
    }
    let state_root = dir.join("state").join("agent-harbor");
    let socket_root = dir.join("data").join("agentharbor");
    assert!(
        !state_root.exists() && !socket_root.exists(),
        "absent at launch"
    );
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let (out, ready, go) = (
        out_dir.path().join("report"),
        out_dir.path().join("ready"),
        out_dir.path().join("go"),
    );
    log.record(format_args!("fixture: {}", dir.display()));
    let previous_cwd = std::env::current_dir().expect("current directory");
    std::env::set_current_dir(&dir).expect("enter the fixture");
    const STATE_SOCK: &str = "state/agent-harbor/daemon.sock";
    const STATE_PID: &str = "state/agent-harbor/server.pid";
    const RUNTIME_SOCK: &str = "data/agentharbor/daemon.sock";
    const RUNTIME_ACP: &str = "data/agentharbor/acp.sock";
    const OTHER_SOCK: &str = "other/control.sock";
    // SAFETY: nextest runs each test in a process of its own; the launcher
    // and the sandbox resolve the roots from the environment captured
    // before it forks.
    unsafe {
        std::env::set_var("XDG_STATE_HOME", dir.join("state"));
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));
        std::env::set_var("AH_HOME", dir.join("ah"));
    }

    let daemon = {
        let (ready, go, state_root, socket_root) = (
            ready.clone(),
            go.clone(),
            state_root.clone(),
            socket_root.clone(),
        );
        std::thread::spawn(move || -> Result<Vec<UnixListener>, String> {
            let bind =
                |path: &str| UnixListener::bind(path).map_err(|e| format!("bind {path}: {e}"));
            await_marker(&ready)?;
            // As the daemon creates them (`ensure_parent_dir`): when missing.
            for root in [&state_root, &socket_root] {
                std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
            }
            std::fs::write(STATE_PID, b"{\"FIXTURE\":\"NEW\"}").map_err(|e| e.to_string())?;
            let listeners = vec![
                bind(STATE_SOCK)?,
                bind(RUNTIME_SOCK)?,
                bind(RUNTIME_ACP)?,
                bind(OTHER_SOCK)?,
            ];
            for socket in [STATE_SOCK, RUNTIME_SOCK, RUNTIME_ACP, OTHER_SOCK] {
                UnixStream::connect(socket)
                    .map_err(|e| format!("host control connect {socket}: {e}"))?;
            }
            std::fs::write(&go, b"go").map_err(|e| e.to_string())?;
            Ok(listeners)
        })
    };

    let script = format!(
        r#"
        {CONNECT}
        {{
        if cd '{d}'; then echo cd=ok; else echo cd=failed; fi
        echo running > '{ready}'
        {wait_go}
        python3 -c "$CONNECT" state_sock '{state_sock}'
        python3 -c "$CONNECT" runtime_sock '{runtime_sock}'
        python3 -c "$CONNECT" runtime_acp '{runtime_acp}'
        python3 -c "$CONNECT" other '{other}'
        echo "server_pid=$(cat '{state_pid}' 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        d = dir.display(),
        ready = ready.display(),
        wait_go = wait_for(&go),
        state_sock = STATE_SOCK,
        runtime_sock = RUNTIME_SOCK,
        runtime_acp = RUNTIME_ACP,
        other = OTHER_SOCK,
        state_pid = STATE_PID,
        out = out.display(),
    );
    log.record(format_args!("workload script:{script}"));
    let result = late_endpoint_probe::run(script, out_dir.path(), Vec::new());
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("XDG_STATE_HOME");
        std::env::remove_var("XDG_DATA_HOME");
        std::env::remove_var("AH_HOME");
    }
    std::env::set_current_dir(&previous_cwd).expect("restore the working directory");
    let listeners = daemon.join().expect("the daemon thread panicked");
    log.record(format_args!("workload result: {result:?}"));
    result.unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));
    let _listeners = listeners.unwrap_or_else(|e| panic!("the daemon side failed: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    log.record(format_args!("report:\n{report}"));
    let expected = [
        ("cd", Some("ok")),
        ("wait", None),
        ("state_sock", Some("failed")),
        ("runtime_sock", Some("failed")),
        ("runtime_acp", Some("failed")),
        ("server_pid", Some("")),
        ("other", Some("ok")),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(&report, key).as_deref() != *want)
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(&report, key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "a state root absent at launch is visible once a daemon creates it:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
    // The launcher created both roots owner-only, as the caller.
    #[cfg(unix)]
    for root in [&state_root, &socket_root] {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let meta = std::fs::metadata(root).expect("root exists");
        assert_eq!(
            meta.permissions().mode() & 0o777,
            0o700,
            "{}",
            root.display()
        );
        assert_eq!(
            meta.uid(),
            nix::unistd::getuid().as_raw(),
            "{}",
            root.display()
        );
    }
}

/// Review of the whole-root hiding, finding 1 (`Local-Sandboxing-on-Linux.md`
/// §5.2): a state root reached through a symbolic link (`AH_HOME` at a link
/// to the real directory, as `~/.agent-harbor -> /data/ah`) is hidden whole
/// at its target, and a grant inside it given in the **resolved** form (the
/// agent's home as `/data/ah/agents/claude`) is still carried. Inside the
/// sandbox the granted file reads back through both paths, an unrelated file
/// in the root reads empty, and a `daemon.sock` bound in the root after the
/// sandbox started cannot be connected to, through either path. Positive
/// control: a socket bound at the same moment beside the root connects, and
/// every host-side connect succeeds. No mock: real listeners, the production
/// sandbox.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_a_symlinked_state_root_whole_and_carries_resolved_grants() {
    use late_endpoint_probe::{CONNECT, await_marker, value, wait_for};
    use std::os::unix::net::{UnixListener, UnixStream};
    let mut log =
        TestLog::new("test_sandbox_hides_a_symlinked_state_root_whole_and_carries_resolved_grants");
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let _user_env = ScratchUserEnv::new();
    let fixture = tempfile::Builder::new().prefix("s").tempdir_in(&base).expect("fixture");
    let dir = fixture.path().to_path_buf();
    let real = dir.join("data").join("ah");
    let agent_home = real.join("agents").join("claude");
    std::fs::create_dir_all(&agent_home).expect("agent home");
    std::fs::create_dir_all(dir.join("beside")).expect("beside");
    std::fs::write(agent_home.join("home.txt"), b"HOME-FILE").expect("home file");
    std::fs::write(real.join("unrelated.txt"), b"UNRELATED").expect("unrelated");
    let link = dir.join("link-ah");
    std::os::unix::fs::symlink(&real, &link).expect("symlink the root");
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let (out, ready, go) = (
        out_dir.path().join("report"),
        out_dir.path().join("ready"),
        out_dir.path().join("go"),
    );
    log.record(format_args!("fixture: {}", dir.display()));
    let previous_cwd = std::env::current_dir().expect("current directory");
    std::env::set_current_dir(&dir).expect("enter the fixture");
    const REAL_SOCK: &str = "data/ah/daemon.sock";
    const LINK_SOCK: &str = "link-ah/daemon.sock";
    const BESIDE_SOCK: &str = "beside/control.sock";
    // SAFETY: nextest runs each test in a process of its own; the sandbox
    // resolves the set from the environment captured before it forks.
    unsafe { std::env::set_var("AH_HOME", &link) };

    let daemon = {
        let (ready, go) = (ready.clone(), go.clone());
        std::thread::spawn(move || -> Result<Vec<UnixListener>, String> {
            let bind =
                |path: &str| UnixListener::bind(path).map_err(|e| format!("bind {path}: {e}"));
            await_marker(&ready)?;
            let listeners = vec![bind(REAL_SOCK)?, bind(BESIDE_SOCK)?];
            for socket in [REAL_SOCK, LINK_SOCK, BESIDE_SOCK] {
                UnixStream::connect(socket)
                    .map_err(|e| format!("host control connect {socket}: {e}"))?;
            }
            std::fs::write(&go, b"go").map_err(|e| e.to_string())?;
            Ok(listeners)
        })
    };

    let script = format!(
        r#"
        {CONNECT}
        {{
        if cd '{d}'; then echo cd=ok; else echo cd=failed; fi
        echo running > '{ready}'
        {wait_go}
        echo "granted=$(cat '{home_file}' 2>/dev/null)"
        echo "granted_via_link=$(cat 'link-ah/agents/claude/home.txt' 2>/dev/null)"
        echo "unrelated=$(cat 'data/ah/unrelated.txt' 2>/dev/null)"
        python3 -c "$CONNECT" real_sock '{real_sock}'
        python3 -c "$CONNECT" link_sock '{link_sock}'
        python3 -c "$CONNECT" beside '{beside}'
        }} > '{out}' 2>&1
        "#,
        d = dir.display(),
        ready = ready.display(),
        wait_go = wait_for(&go),
        home_file = agent_home.join("home.txt").display(),
        real_sock = REAL_SOCK,
        link_sock = LINK_SOCK,
        beside = BESIDE_SOCK,
        out = out.display(),
    );
    log.record(format_args!("workload script:{script}"));
    let result = late_endpoint_probe::run_granting(
        script,
        out_dir.path(),
        Vec::new(),
        std::slice::from_ref(&agent_home),
    );
    std::env::set_current_dir(&previous_cwd).expect("restore the working directory");
    let listeners = daemon.join().expect("the daemon thread panicked");
    log.record(format_args!("workload result: {result:?}"));
    result.unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));
    let _listeners = listeners.unwrap_or_else(|e| panic!("the daemon side failed: {e}"));

    let report = std::fs::read_to_string(&out).unwrap_or_default();
    log.record(format_args!("report:\n{report}"));
    let expected = [
        ("cd", Some("ok")),
        ("wait", None),
        ("granted", Some("HOME-FILE")),
        ("granted_via_link", Some("HOME-FILE")),
        ("unrelated", Some("")),
        ("real_sock", Some("failed")),
        ("link_sock", Some("failed")),
        ("beside", Some("ok")),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(&report, key).as_deref() != *want)
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(&report, key)))
        .collect();
    assert!(
        wrong.is_empty(),
        "a symlinked state root is not hidden whole with its resolved grants carried:\n- {}\nreport:\n{report}",
        wrong.join("\n- ")
    );
}

/// Review of the whole-root hiding, finding 2 (`Local-Sandboxing-on-Linux.md`
/// §5.2): `AH_DAEMON_DB_PATH` can put the daemon's directory anywhere, and
/// one outside every Agent Harbor state root holds the user's other files.
/// It is not hidden whole: an ordinary file planted in it stays readable
/// (the positive control that it is visible at all), while the daemon
/// database beside it is still hidden entry by entry. `HOME` and the XDG
/// directories are a scratch home, so the real home is neither named nor
/// written. No mock: the production sandbox.
#[test]
#[serial_test::file_serial]
fn test_sandbox_keeps_a_daemon_directory_outside_the_state_roots_visible() {
    use late_endpoint_probe::value;
    let mut log =
        TestLog::new("test_sandbox_keeps_a_daemon_directory_outside_the_state_roots_visible");
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let user_env = ScratchUserEnv::new();
    // Beside the scratch home's own files, as `$HOME/projects/db/` would be.
    let daemon_dir = user_env.home().join("projects").join("db");
    std::fs::create_dir_all(&daemon_dir).expect("daemon dir");
    std::fs::write(daemon_dir.join("daemon.sqlite"), b"FIXTURE-DATABASE").expect("db");
    std::fs::write(daemon_dir.join("notes.txt"), b"NOTES").expect("notes");
    let out_dir = tempfile::Builder::new().prefix("o").tempdir_in(&base).expect("report dir");
    let out = out_dir.path().join("report");
    log.record(format_args!("daemon dir: {}", daemon_dir.display()));
    // SAFETY: nextest runs each test in a process of its own; the sandbox
    // resolves the set from the environment captured before it forks.
    unsafe { std::env::set_var("AH_DAEMON_DB_PATH", daemon_dir.join("daemon.sqlite")) };

    let script = format!(
        r#"
        {{
        echo "notes=$(cat '{d}/notes.txt' 2>/dev/null)"
        echo "db=$(cat '{d}/daemon.sqlite' 2>/dev/null)"
        }} > '{out}' 2>&1
        "#,
        d = daemon_dir.display(),
        out = out.display(),
    );
    log.record(format_args!("workload script:{script}"));
    let result = late_endpoint_probe::run(script, out_dir.path(), Vec::new());
    log.record(format_args!("workload result: {result:?}"));
    result.unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));
    let report = std::fs::read_to_string(&out).unwrap_or_default();
    log.record(format_args!("report:\n{report}"));
    assert_eq!(
        (
            value(&report, "notes").as_deref(),
            value(&report, "db").as_deref()
        ),
        (Some("NOTES"), Some("")),
        "a daemon directory outside the state roots is hidden whole, or its database is \
         readable:\n{report}"
    );
    // The fixture is real: the host still reads the database.
    assert_eq!(
        std::fs::read(daemon_dir.join("daemon.sqlite")).expect("host read"),
        b"FIXTURE-DATABASE"
    );
}

/// Department SaaS Connectors M3 review: on a fresh state root (no daemon
/// ever ran, no launch ever created the connector proposal directory), a
/// workload that can write the root cannot plant the approver credential.
/// The launch creates `connector-proposals/` owner-only before it forks
/// (`ensure_connector_proposals_dir`), so the sandbox hides it like every
/// other state entry, and whatever the workload writes there lands in the
/// hiding tmpfs, never in the directory the daemon will initialize.
///
/// The launch grants the root itself read-write (as a `--mount-rw` of
/// `$AH_HOME` would), which is the one case where the root cannot be hidden
/// whole (`whole_root_hiding_blocker`) and keeps the entry-by-entry hiding
/// this guard belongs to; a root hidden whole covers the directory anyway.
/// The workload first proves the precondition of the attack (it can write
/// the state root), so the test cannot pass because the root happens to be
/// read-only or hidden. The fixture lives under `target/` for the reason the
/// test above gives.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_agent_harbor_state_proposal_dir_on_a_fresh_root() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let mut log =
        TestLog::new("test_sandbox_hides_agent_harbor_state_proposal_dir_on_a_fresh_root");
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let home = tempfile::tempdir_in(&base).expect("fixture AH_HOME");
    let root = home.path().canonicalize().expect("canonical fixture");
    let proposal_dir = root.join("connector-proposals");
    log.record(format_args!("state root: {}", root.display()));
    assert!(
        !proposal_dir.exists(),
        "a state root whose proposal directory nobody ever initialized"
    );
    // The fixture is the launch's daemon directory: the test harness names
    // its own daemon database (`AH_DAEMON_DB_PATH`), which wins over `AH_HOME`.
    std::env::set_var("AH_HOME", &root);
    std::env::set_var("AH_DAEMON_DB_PATH", root.join("daemon.sqlite"));

    let r = root.display();
    let check_script = format!(
        r#"
        set -u
        echo W > '{r}/writable-probe' || {{ echo "the state root is not writable: the test would be vacuous" >&2; exit 3; }}
        mkdir -p '{r}/connector-proposals' 2>/dev/null || true
        echo PLANTED > '{r}/connector-proposals/approver.token' 2>/dev/null || true
    "#
    );
    log.record(format_args!("workload script:{check_script}"));
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };
    let root_str = root.to_string_lossy().to_string();
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(root_str.clone(), root_str)],
        working_dir: None,
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .exec_as_pid1();
    std::env::remove_var("AH_HOME");
    std::env::remove_var("AH_DAEMON_DB_PATH");
    log.record(format_args!("workload result: {result:?}"));
    if let Err(e) = result {
        panic!("the sandboxed workload failed: {e}");
    }
    log.record(format_args!(
        "after the workload: proposal directory {} (exists: {}), approver.token exists: {}",
        proposal_dir.display(),
        proposal_dir.is_dir(),
        proposal_dir.join("approver.token").exists()
    ));
    assert_eq!(
        std::fs::read(root.join("writable-probe")).expect("the workload wrote the state root"),
        b"W\n"
    );
    assert!(
        proposal_dir.is_dir(),
        "the launch created the proposal directory before it forked"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&proposal_dir).expect("stat").permissions().mode();
        assert_eq!(
            mode & 0o777,
            0o700,
            "owner-only, as the directory's owner creates it"
        );
    }
    assert!(
        !proposal_dir.join("approver.token").exists(),
        "the workload planted an approver credential in the real proposal directory"
    );
}

/// The stored API keys are hidden like the rest of Agent Harbor's state
/// (`Local-Sandboxing-on-Linux.md` § 5.2): the remote-server keys
/// `ah server add` writes beside the user configuration
/// (`keys/<name>.apikey`, here beside `$AH_HOME/config.toml` and inside the
/// sealed `$XDG_CONFIG_HOME/agent-harbor`) and the credential registry's
/// `credentials/keys/` and `credentials/temp/` read as missing or empty
/// inside the sandbox, while the
/// configuration files beside them stay readable, and every planted key stays
/// readable outside it.
///
/// The fixture lives under the workspace `target/` directory for the reason
/// [`test_sandbox_hides_agent_harbor_state`] gives. `XDG_CONFIG_HOME` points
/// at the fixture so the configuration directory the launch creates and seals
/// is the fixture's, never the real user's.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_stored_api_keys() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let fixture = tempfile::tempdir_in(&base).expect("fixture");
    let fixture_root = fixture.path().canonicalize().expect("canonical fixture");
    let ah_home = fixture_root.join("ah-home");
    let xdg_config = fixture_root.join("cfg");
    let config_dir = xdg_config.join("agent-harbor");
    let keys = [
        ah_home.join("keys").join("x.apikey"),
        config_dir.join("keys").join("x.apikey"),
        ah_home.join("credentials").join("keys").join("work").join("claude.json"),
        config_dir.join("credentials").join("keys").join("work").join("claude.json"),
        // A login left in the registry's acquisition directory.
        ah_home.join("credentials").join("temp").join("login.json"),
        config_dir.join("credentials").join("temp").join("login.json"),
    ];
    for key in &keys {
        std::fs::create_dir_all(key.parent().expect("parent")).expect("key dir");
        std::fs::write(key, b"FIXTURE-API-KEY").expect("key");
    }
    let visible = [
        ah_home.join("config.toml"),
        config_dir.join("config.toml"),
        config_dir.join("credentials").join("accounts.toml"),
    ];
    for file in &visible {
        std::fs::write(file, b"VISIBLE").expect("visible");
    }
    // The sandbox resolves the set from the environment captured before it
    // forks; nextest runs each test in its own process.
    std::env::set_var("AH_HOME", &ah_home);
    std::env::set_var("XDG_CONFIG_HOME", &xdg_config);

    let q = |p: &std::path::Path| format!("'{}'", p.display());
    let mut check_script = String::from("set -u\n");
    for file in &visible {
        check_script.push_str(&format!(
            "[ \"$(cat {f})\" = VISIBLE ] || {{ echo \"control unreadable: {f}\" >&2; exit 2; }}\n",
            f = q(file)
        ));
    }
    for key in &keys {
        check_script.push_str(&format!(
            "k=$(cat {f} 2>/dev/null || true); [ -z \"$k\" ] || {{ echo \"key readable: {f}\" >&2; exit 1; }}\n",
            f = q(key)
        ));
        let dir = key.parent().expect("parent");
        check_script.push_str(&format!(
            "n=$(ls -A {d} 2>/dev/null | wc -l); [ \"$n\" = 0 ] || {{ echo \"key directory listed: {d}\" >&2; exit 1; }}\n",
            d = q(dir)
        ));
    }

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .exec_as_pid1();
    std::env::remove_var("AH_HOME");
    std::env::remove_var("XDG_CONFIG_HOME");
    // Negative control: outside the sandbox every key is readable.
    for key in &keys {
        assert_eq!(
            std::fs::read(key).expect("host read"),
            b"FIXTURE-API-KEY",
            "{}",
            key.display()
        );
    }
    if let Err(e) = result {
        panic!("a stored API key is visible inside the sandbox (or the launch failed): {e}");
    }
}

/// Under the account's own home, whatever the launch's environment says
/// (Direct-Sandbox-Launch.md § The launcher's environment), all of these
/// hold in the sandbox:
/// - the credential key store and `~/.ssh` are hidden;
/// - the state root is hidden whole, so an entry no list names reads as
///   missing;
/// - the configuration directory is read-only.
///
/// The account's home is a fixture here ([`with_account_home`]). `HOME`
/// and the XDG directories point at the scratch environment, so the set the
/// environment locates does not cover it.
///
/// Control: without the account's home, the fixture's files are readable and
/// its configuration directory writable inside the sandbox. So what the
/// second launch hides and seals comes from the account's home alone. Fails, without
/// each of the four account sets, because the second launch reads a file or
/// writes the probe. Every planted file stays readable outside.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_the_accounts_own_keys_whatever_home_says() {
    let _user_env = ScratchUserEnv::new();
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let fixture = tempfile::tempdir_in(&base).expect("fixture");
    let account = fixture.path().canonicalize().expect("canonical fixture");
    let config_dir = account.join(".config").join("agent-harbor");
    let key = config_dir.join("credentials").join("keys").join("work").join("claude.json");
    std::fs::create_dir_all(key.parent().expect("parent")).expect("key dir");
    std::fs::write(&key, b"FIXTURE-ACCOUNT-KEY").expect("key");
    let ssh_key = account.join(".ssh").join("id_fixture");
    std::fs::create_dir_all(ssh_key.parent().expect("parent")).expect("ssh dir");
    std::fs::write(&ssh_key, b"FIXTURE-ACCOUNT-KEY").expect("ssh key");
    let visible = config_dir.join("config.toml");
    std::fs::write(&visible, b"VISIBLE").expect("visible");
    // An entry no list names: only hiding the state root whole covers it.
    let state_log = account.join(".local").join("state").join("agent-harbor").join("ah.log");
    std::fs::create_dir_all(state_log.parent().expect("parent")).expect("state root");
    std::fs::write(&state_log, b"FIXTURE-ACCOUNT-KEY").expect("state log");
    // Written by the control launch, refused once the configuration is sealed.
    let write_probe = config_dir.join("write-probe");

    let q = |p: &std::path::Path| format!("'{}'", p.display());
    let launch = |script: String| {
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), script],
            working_dir: None,
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: None,
            gid_map: None,
        };
        ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .exec_as_pid1()
    };
    let visible_check = format!(
        "[ \"$(cat {f})\" = VISIBLE ] || {{ echo \"control unreadable: {f}\" >&2; exit 2; }}\n",
        f = q(&visible)
    );

    let mut control_script = format!("set -u\n{visible_check}");
    let mut hidden_script = format!("set -u\n{visible_check}");
    control_script.push_str(&format!(
        "echo W > {p} || {{ echo \"control: the configuration is read-only without the passwd home\" >&2; exit 3; }}\n",
        p = q(&write_probe)
    ));
    hidden_script.push_str(&format!(
        "if echo W > {p} 2>/dev/null; then echo \"the account's configuration is writable: {p}\" >&2; exit 1; fi\n",
        p = q(&write_probe)
    ));
    for file in [&key, &ssh_key, &state_log] {
        control_script.push_str(&format!(
            "[ \"$(cat {k} 2>/dev/null)\" = FIXTURE-ACCOUNT-KEY ] || \
             {{ echo \"control: hidden without the passwd home: {k}\" >&2; exit 3; }}\n",
            k = q(file)
        ));
        hidden_script.push_str(&format!(
            "k=$(cat {k} 2>/dev/null || true); [ -z \"$k\" ] || \
             {{ echo \"the account's key is readable: {k}\" >&2; exit 1; }}\n",
            k = q(file)
        ));
    }
    let control = launch(control_script);
    let control_wrote = write_probe.exists();
    let _ = std::fs::remove_file(&write_probe);

    let hidden = {
        let _account = with_account_home(&account);
        launch(hidden_script)
    };

    for file in [&key, &ssh_key, &state_log] {
        assert_eq!(
            std::fs::read(file).expect("host read"),
            b"FIXTURE-ACCOUNT-KEY"
        );
    }
    assert!(
        control_wrote,
        "control: the probe write did not reach the host"
    );
    assert!(
        !write_probe.exists(),
        "the sealed launch wrote into the account's configuration"
    );
    if let Err(e) = control {
        panic!("control failed, so the test proves nothing: {e}");
    }
    if let Err(e) = hidden {
        panic!("the account's own key is visible inside the sandbox (or the launch failed): {e}");
    }
}

/// A launch whose account has an own home the launcher cannot create (one
/// that does not exist, in a place only another user may write: a service
/// account's `/nonexistent`; here a fresh name in `/`) still starts and runs
/// its command, and the home is not created: the account's configuration
/// paths there are skipped with a warning
/// (`AgentHarborProtectedConfig::ensure_exist_for_launch`).
///
/// Control: the same launch with an own home it may write starts and
/// creates the account's configuration directory there.
///
/// Falsifying mutation: the launcher creates the protected paths with
/// `ensure_exist` again, which fails closed on every path (fault L6).
#[test]
#[serial_test::file_serial]
fn test_sandbox_starts_when_the_passwd_home_cannot_be_written() {
    let _user_env = ScratchUserEnv::new();
    let root_dir = std::path::Path::new("/");
    let others = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(root_dir).expect("/"))
        != nix::unistd::geteuid().as_raw();
    let read_only = !nix::sys::statvfs::statvfs(root_dir)
        .is_ok_and(|fs| !fs.flags().contains(nix::sys::statvfs::FsFlags::ST_RDONLY));
    if !others || read_only || nix::unistd::access(root_dir, nix::unistd::AccessFlags::W_OK).is_ok()
    {
        ci_skip_tracker::skip_void!("`/` is the test's own, writable to it, or read-only");
    }
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let fixture = tempfile::tempdir_in(&base).expect("fixture");
    let root = fixture.path().canonicalize().expect("canonical fixture");
    let writable = root.join("writable-home");
    std::fs::create_dir(&writable).expect("writable home");
    let missing = root_dir.join(format!("ah-test-missing-home-{}", std::process::id()));
    if missing.exists() {
        ci_skip_tracker::skip_void!("the fixture name exists in `/`");
    }

    let launch = || {
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), "true".to_string()],
            working_dir: None,
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: None,
            gid_map: None,
        };
        ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .exec_as_pid1()
    };
    let control = {
        let _account = with_account_home(&writable);
        launch()
    };
    let skipped = {
        let _account = with_account_home(&missing);
        launch()
    };

    if let Err(e) = control {
        panic!("control failed, so the test proves nothing: {e}");
    }
    assert!(
        writable.join(".config").join("agent-harbor").is_dir(),
        "control: a launch creates the account's configuration directory under a home it may write"
    );
    if let Err(e) = skipped {
        panic!("a launch whose passwd home cannot be written must still start: {e}");
    }
    assert!(
        !missing.exists(),
        "the missing passwd home must not be created"
    );
}

/// The person's browser profiles are hidden like `~/.ssh`
/// (`Local-Sandboxing-on-Linux.md` § 5.2; the operator's decision of
/// 2026-11-19, `ah_domain_types::browser_stores`): with `HOME` at a fixture
/// home, Firefox's `cookies.sqlite`, Chromium's and Chrome's
/// `Default/Cookies`, and the Snap Firefox's and Flatpak Chrome's copies read
/// as missing inside the sandbox and their profile directories list nothing,
/// while Playwright's browser cache and the browsers' caches under
/// `~/.cache` stay readable. Every planted store stays readable outside.
///
/// The fixture lives under the workspace `target/` directory for the reason
/// [`test_sandbox_hides_agent_harbor_state`] gives. `XDG_CONFIG_HOME` and
/// `XDG_DATA_HOME` point into the fixture so nothing of the real user's is
/// named, read or created.
#[test]
#[serial_test::file_serial]
fn test_sandbox_hides_browser_profiles() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let base =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-core-tests");
    std::fs::create_dir_all(&base).expect("fixture base");
    let fixture = tempfile::tempdir_in(&base).expect("fixture");
    let home = fixture.path().canonicalize().expect("canonical fixture");
    let stores = [
        home.join(".mozilla/firefox/abc.default-release/cookies.sqlite"),
        home.join(".config/chromium/Default/Cookies"),
        home.join(".config/google-chrome/Profile 1/Cookies"),
        home.join("snap/firefox/common/.mozilla/firefox/x.default/cookies.sqlite"),
        home.join(".var/app/com.google.Chrome/config/google-chrome/Default/Cookies"),
        home.join(".local/share/epiphany/cookies.sqlite"),
    ];
    for store in &stores {
        std::fs::create_dir_all(store.parent().expect("parent")).expect("store dir");
        std::fs::write(store, b"FIXTURE-BROWSER-COOKIE").expect("store");
    }
    let visible = [
        home.join(".cache/ms-playwright/chromium-1/INSTALLATION_COMPLETE"),
        home.join(".cache/mozilla/firefox/cache2"),
        home.join(".config/unrelated-tool/settings.toml"),
    ];
    for file in &visible {
        std::fs::create_dir_all(file.parent().expect("parent")).expect("visible dir");
        std::fs::write(file, b"VISIBLE").expect("visible");
    }
    // The sandbox resolves the set from the environment captured before it
    // forks; nextest runs each test in its own process.
    let saved: Vec<(&str, Option<std::ffi::OsString>)> =
        ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"]
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
    std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));

    let q = |p: &std::path::Path| format!("'{}'", p.display());
    let mut check_script = String::from("set -u\n");
    for file in &visible {
        check_script.push_str(&format!(
            "[ \"$(cat {f})\" = VISIBLE ] || {{ echo \"control unreadable: {f}\" >&2; exit 2; }}\n",
            f = q(file)
        ));
    }
    for store in &stores {
        check_script.push_str(&format!(
            "c=$(cat {f} 2>/dev/null || true); [ -z \"$c\" ] || {{ echo \"cookie store readable: {f}\" >&2; exit 1; }}\n",
            f = q(store)
        ));
        let dir = store.parent().expect("parent");
        check_script.push_str(&format!(
            "n=$(ls -A {d} 2>/dev/null | wc -l); [ \"$n\" = 0 ] || {{ echo \"profile directory listed: {d}\" >&2; exit 1; }}\n",
            d = q(dir)
        ));
    }

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };
    let result = ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .exec_as_pid1();
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    // Negative control: outside the sandbox every store is readable.
    for store in &stores {
        assert_eq!(
            std::fs::read(store).expect("host read"),
            b"FIXTURE-BROWSER-COOKIE",
            "{}",
            store.display()
        );
    }
    if let Err(e) = result {
        panic!("a browser cookie store is visible inside the sandbox (or the launch failed): {e}");
    }
}

/// Verify that the sandbox cannot write to `/etc` (read-only filesystem protection).
///
/// This test validates the M2 verification criterion from Local-Sandboxing-on-Linux.md:
/// "E2E test: cannot write to `/etc`"
///
/// The sandbox makes the root filesystem read-only (with explicit writable carve-outs).
/// Attempts to write to system directories like `/etc` should fail with EROFS
/// (read-only filesystem) or EACCES (permission denied).
///
/// # Test Strategy
///
/// We run a shell command inside the sandbox that:
/// 1. Attempts to create a test file in /etc
/// 2. Captures the exit code
/// 3. Exits with code 0 if the write failed (expected), code 1 if it succeeded (unexpected)
///
/// This way, exec_as_pid1() returns Ok(()) only when the write was correctly denied.
#[test]
fn test_sandbox_cannot_write_to_etc() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Create a unique filename to avoid conflicts
    let unique_id = std::process::id();
    let test_file = format!("/etc/sandbox_test_{}", unique_id);

    // The shell script attempts to write to /etc and checks if it fails.
    // We expect the write to fail with "Read-only file system" (EROFS) or
    // "Permission denied" (EACCES). The script exits 0 on expected failure,
    // exits 1 if the write unexpectedly succeeds.
    let check_script = format!(
        r#"
        # Attempt to write to /etc - this should fail
        if touch {} 2>/dev/null; then
            # Write succeeded - this is a sandbox failure!
            rm -f {} 2>/dev/null
            echo "SANDBOX FAILURE: Write to /etc succeeded" >&2
            exit 1
        else
            # Write failed as expected - sandbox is working
            exit 0
        fi
        "#,
        test_file, test_file
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - the write to /etc was correctly denied
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            // If the child exited with code 1, it means the write to /etc succeeded
            // which is a sandbox security failure
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: Write to /etc was NOT blocked! \
                     The sandbox should make /etc read-only. Error: {}",
                    e
                );
            }
            panic!("Sandbox execution failed unexpectedly: {}", e);
        }
    }
}

/// Verify that the sandbox can write to a designated project directory.
///
/// This test validates the M2 verification criterion from Local-Sandboxing-on-Linux.md:
/// "E2E test: can write to project directory"
///
/// While the root filesystem is read-only, the sandbox allows writes to specific
/// carve-outs like /tmp (which has a fresh tmpfs mounted). This test verifies that
/// write operations succeed in writable areas.
///
/// # Test Strategy
///
/// We use /tmp as a proxy for "project directory" since it's the simplest writable
/// area in the current sandbox implementation (fresh tmpfs is mounted over it).
/// A real project directory would be configured via `working_dir` with additional
/// bind mounts.
///
/// The shell command:
/// 1. Creates a test file in /tmp
/// 2. Verifies the file exists
/// 3. Writes content to the file
/// 4. Reads back and verifies the content
/// 5. Cleans up
/// 6. Exits 0 on success, 1 on any failure
#[test]
fn test_sandbox_can_write_to_project_directory() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Use /tmp as the writable area (sandbox mounts fresh tmpfs over it)
    let unique_id = std::process::id();
    let test_file = format!("/tmp/sandbox_write_test_{}", unique_id);
    let test_content = "sandbox_write_verification_content";

    // The shell script performs a complete write/read/verify cycle to ensure
    // the writable area is fully functional.
    let check_script = format!(
        r#"
        set -e  # Exit on any error

        # Create a test file
        touch {test_file}

        # Verify file was created
        if [ ! -f {test_file} ]; then
            echo "FAILURE: File was not created" >&2
            exit 1
        fi

        # Write content to the file
        echo "{test_content}" > {test_file}

        # Read back and verify
        content=$(cat {test_file})
        if [ "$content" != "{test_content}" ]; then
            echo "FAILURE: Content mismatch. Expected '{test_content}', got '$content'" >&2
            exit 1
        fi

        # Clean up
        rm -f {test_file}

        # Success
        exit 0
        "#,
        test_file = test_file,
        test_content = test_content
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - writes to /tmp (project directory proxy) work correctly
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "SANDBOX FAILURE: Cannot write to project directory (/tmp). \
                 The sandbox should allow writes to designated writable areas. Error: {}",
                e
            );
        }
    }
}

/// Verify that `getpwuid(getuid())` returns the correct username inside the sandbox.
///
/// This test validates that the devcontainer-like user identity setup is complete:
/// - The UID/GID mapping correctly maps the real user's UID into the namespace
/// - `/etc/passwd` is bind-mounted so `getpwuid()` can resolve the UID to a username
/// - The resolved username matches the expected value
///
/// Uses the exit-code-as-assertion pattern:
/// 1. **Primary assertion (shell):** `id -un` must match `EXPECTED_USER`.
/// 2. **Secondary assertion (Python NSS):** if `python3` is available, calls
///    `pwd.getpwuid(os.getuid())` and asserts `.pw_name == EXPECTED_USER`.
///    Python unavailability is NOT a test failure — the shell check is sufficient.
///
/// This is critical for tools like Python, Git, and many build systems that look up
/// user identity via the passwd database.
///
/// See: specs/Private/Sandbox-User-Identity.status.md (F5.2)
#[test]
#[serial_test::file_serial]
fn test_sandbox_getpwuid_works() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // When subordinate IDs are available, the sandbox drops to the real user's UID
    // and the username should match the host USER. When subordinate IDs are NOT
    // available, UID is 0 and the username is "root".
    let expected_uid = expected_sandbox_uid();
    let expected_user = if expected_uid == 0 {
        "root".to_string()
    } else {
        std::env::var("USER").expect("USER environment variable must be set")
    };

    // Shell script that verifies the username via `id -un` (primary assertion)
    // and optionally via Python's pwd.getpwuid (secondary assertion).
    //
    // The Python check exercises the full NSS/passwd resolution path, which is
    // important for tools like Git that call getpwuid() directly. If python3 is
    // not installed, we skip the secondary check — the shell assertion alone is
    // sufficient to verify the username mapping.
    let check_script = r#"
        # --- Primary assertion: shell-based username check ---
        actual=$(id -un)
        [ "$actual" = "$EXPECTED_USER" ] || {
            echo "Username mismatch: expected $EXPECTED_USER, got $actual" >&2
            exit 1
        }

        # --- Secondary assertion: Python NSS path (when available) ---
        if command -v python3 >/dev/null 2>&1; then
            python3 -c "import pwd,os; u=pwd.getpwuid(os.getuid()); assert u.pw_name==os.environ['EXPECTED_USER'], f'got {u.pw_name}'" || {
                echo "Python getpwuid assertion failed" >&2
                exit 1
            }
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![("EXPECTED_USER".to_string(), expected_user.clone())],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - username inside the sandbox matches the expected value,
            // and Python NSS resolution (if available) also agrees.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "Sandbox username verification failed (expected '{}'): {}",
                expected_user, e
            );
        }
    }
}

/// Returns the expected GID inside the sandbox based on subordinate ID availability.
///
/// When subordinate UID/GID ranges are configured in `/etc/subuid` and `/etc/subgid`
/// for the current user, the sandbox uses devcontainer-like identity mapping that
/// drops privileges from namespace GID 0 to the real user's GID. Without subordinate
/// ranges, the sandbox falls back to single-GID mapping where GID 0 maps to the
/// unprivileged host user's GID.
///
/// This mirrors the logic of [`expected_sandbox_uid()`] but for GID.
fn expected_sandbox_gid() -> u32 {
    let real_uid = nix::unistd::getuid().as_raw();
    let real_gid = nix::unistd::getgid().as_raw();

    // When running as actual root on the host, GID is always 0
    if real_uid == 0 {
        return 0;
    }

    let username = std::env::var("USER").unwrap_or_default();

    // Check /etc/subuid for an entry matching the current user (by name or numeric UID).
    // Format per line: <name-or-uid>:<start>:<count>
    // See: man 5 subuid
    let has_subuid =
        std::fs::read_to_string("/etc/subuid").unwrap_or_default().lines().any(|line| {
            let parts: Vec<&str> = line.split(':').collect();
            parts.len() == 3
                && (parts[0] == username || parts[0].parse::<u32>().ok() == Some(real_uid))
        });

    // Same check for /etc/subgid.
    // See: man 5 subgid
    let has_subgid =
        std::fs::read_to_string("/etc/subgid").unwrap_or_default().lines().any(|line| {
            let parts: Vec<&str> = line.split(':').collect();
            parts.len() == 3
                && (parts[0] == username || parts[0].parse::<u32>().ok() == Some(real_uid))
        });

    // Both subordinate UID and GID ranges must be present for devcontainer-like
    // privilege dropping (the sandbox maps 2 GIDs and drops from GID 0 to real GID).
    if has_subuid && has_subgid {
        real_gid
    } else {
        0
    }
}

/// Verify that `getgrgid(getgid())` returns the correct GID inside the sandbox.
///
/// This complements the getpwuid test by ensuring /etc/group is visible/readable
/// and that the mapped GID resolves to a valid group entry with the correct numeric
/// GID value.
///
/// Uses the exit-code-as-assertion pattern:
/// 1. **Primary assertion (shell):** `id -g` must match `EXPECTED_GID`.
/// 2. **Secondary assertion (Python NSS):** if `python3` is available, calls
///    `grp.getgrgid(os.getgid())` and asserts `.gr_gid == EXPECTED_GID`.
///    Python unavailability is NOT a test failure — the shell check is sufficient.
#[test]
#[serial_test::file_serial]
fn test_sandbox_getgrgid_works() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let expected_gid = expected_sandbox_gid();

    // Shell script that verifies the GID via `id -g` (primary assertion)
    // and optionally via Python's grp.getgrgid (secondary assertion).
    //
    // The Python check exercises the full NSS/group resolution path. If python3 is
    // not installed, we skip the secondary check — the shell assertion alone is
    // sufficient to verify the GID mapping.
    let check_script = r#"
        # --- Primary assertion: shell-based GID check ---
        actual=$(id -g)
        [ "$actual" = "$EXPECTED_GID" ] || {
            echo "GID mismatch: expected $EXPECTED_GID, got $actual" >&2
            exit 1
        }

        # --- Secondary assertion: Python NSS path (when available) ---
        if command -v python3 >/dev/null 2>&1; then
            python3 -c "import grp,os; g=grp.getgrgid(os.getgid()); assert g.gr_gid==int(os.environ['EXPECTED_GID']), f'got {g.gr_gid}'" || {
                echo "Python getgrgid assertion failed" >&2
                exit 1
            }
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![("EXPECTED_GID".to_string(), expected_gid.to_string())],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - GID inside the sandbox matches the expected value,
            // and Python NSS resolution (if available) also agrees.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "Sandbox GID verification failed (expected GID {}): {}",
                expected_gid, e
            );
        }
    }
}

/// Verify that USER, HOME, and LOGNAME environment variables are correctly set.
///
/// This test validates that the standard user identity environment variables
/// match the real user's values (devcontainer behavior), not some arbitrary
/// values like root or UID 1.
///
/// See: specs/Private/Sandbox-User-Identity.status.md (F5.3)
#[test]
#[serial_test::file_serial]
fn test_sandbox_user_env_vars() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Get expected values from current environment (before entering sandbox)
    let expected_user = std::env::var("USER").unwrap_or_default();
    let expected_home = std::env::var("HOME").unwrap_or_default();
    let expected_logname = std::env::var("LOGNAME").unwrap_or_else(|_| expected_user.clone());
    let expected_container = "agent-harbor-sandbox".to_string();

    // Skip test if we can't determine expected values
    if expected_user.is_empty() || expected_home.is_empty() {
        // Skip test - USER or HOME not set in environment
        return;
    }

    // Test that each environment variable is correctly set inside the sandbox
    let check_script = r#"
        if [ "$USER" = "$EXPECT_USER" ] \
           && [ "$LOGNAME" = "$EXPECT_LOGNAME" ] \
           && [ "$HOME" = "$EXPECT_HOME" ] \
           && [ "${container:-}" = "$EXPECT_CONTAINER" ]; then
            exit 0
        else
            echo "USER=$USER LOGNAME=$LOGNAME HOME=$HOME container=${container:-<unset>}" >&2
            exit 1
        fi
    "#;

    let config = ProcessConfig {
        command: vec![
            "sh".to_string(),
            "-c".to_string(),
            // Output format: "USER=x HOME=y LOGNAME=z"
            check_script.to_string(),
        ],
        working_dir: None,
        env: vec![
            ("EXPECT_USER".to_string(), expected_user.clone()),
            ("EXPECT_HOME".to_string(), expected_home.clone()),
            ("EXPECT_LOGNAME".to_string(), expected_logname.clone()),
            ("EXPECT_CONTAINER".to_string(), expected_container.clone()),
        ],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Command succeeded - the environment values matched expected host values
        }
        Err(e) => {
            panic!(
                "Environment variable test failed: {:?} (expected USER={}, LOGNAME={}, HOME={}, container={})",
                e, expected_user, expected_logname, expected_home, expected_container
            );
        }
    }
}

/// Verify that the sandboxed process has the correct UID based on subordinate ID
/// availability.
///
/// When subordinate UID ranges are available in `/etc/subuid` and `/etc/subgid`,
/// the sandbox drops privileges from namespace UID 0 to the real user's UID.
/// Without subordinate ranges, the sandbox falls back to single-UID mapping
/// where the user appears as UID 0 (but is still mapped to the unprivileged
/// host user -- not actual root).
///
/// This test uses the exit-code-as-assertion pattern: the shell script compares
/// `id -u` against the expected UID (passed via environment variable) and exits
/// non-zero on mismatch.
///
/// See: specs/Private/Sandbox-User-Identity.status.md
#[test]
#[serial_test::file_serial]
fn test_sandbox_not_running_as_root_with_subuid() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // If we ARE root on the host, skip this test -- it is only meaningful for
    // unprivileged users where the devcontainer-like identity mapping applies.
    let real_uid = nix::unistd::getuid().as_raw();
    if real_uid == 0 {
        return;
    }

    let expected_uid = expected_sandbox_uid();

    // Shell script that verifies the actual UID matches the expected value.
    // Exits 0 on match, 1 on mismatch with diagnostic output on stderr.
    let check_script = r#"
        actual=$(id -u)
        if [ "$actual" = "$EXPECTED_UID" ]; then
            exit 0
        else
            echo "UID mismatch: expected $EXPECTED_UID, got $actual" >&2
            exit 1
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![("EXPECTED_UID".to_string(), expected_uid.to_string())],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - the actual UID inside the sandbox matches the expected value
        }
        Err(e) => {
            panic!(
                "Sandbox UID verification failed (expected UID {}): {}",
                expected_uid, e
            );
        }
    }
}

/// Verify that `NO_NEW_PRIVS` is active inside the sandbox.
///
/// The sandbox sets `prctl(PR_SET_NO_NEW_PRIVS)` before `execvp` to prevent
/// setuid/setgid binaries from gaining elevated privileges inside the user
/// namespace. This test reads `/proc/self/status` and asserts that the
/// `NoNewPrivs` field is set to `1`.
///
/// Uses the exit-code-as-assertion pattern: the shell script reads the
/// `NoNewPrivs` field from `/proc/self/status` and exits non-zero if it
/// is not `1`.
///
/// See: https://www.kernel.org/doc/html/latest/userspace-api/no_new_privs.html
#[test]
#[serial_test::file_serial]
fn test_sandbox_no_new_privs_set() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script that verifies NO_NEW_PRIVS is active by reading /proc/self/status.
    // The NoNewPrivs field must be 1 (set). If it is 0 or absent, the prctl call
    // in exec_as_pid1() is broken or missing.
    let check_script = r#"
        grep NoNewPrivs /proc/self/status | awk '{print $2}' | grep -q 1 || {
            echo "NO_NEW_PRIVS not set" >&2
            exit 1
        }
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - NO_NEW_PRIVS is correctly set inside the sandbox,
            // confirming that setuid escalation is blocked.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "NO_NEW_PRIVS verification failed — the prctl(PR_SET_NO_NEW_PRIVS) call \
                 in exec_as_pid1() is missing or broken. Without this, setuid binaries \
                 can escalate privileges inside the user namespace: {}",
                e
            );
        }
    }
}

/// Verify that `sudo` cannot gain namespace-root when `NO_NEW_PRIVS` is set.
///
/// With `PR_SET_NO_NEW_PRIVS` active, setuid binaries like `sudo` must not be
/// able to gain UID 0 inside the user namespace. If `sudo` is not installed in
/// the sandbox environment, the test passes trivially (there is nothing to test).
///
/// Uses the exit-code-as-assertion pattern: the shell script attempts `sudo -n id -u`
/// and asserts it does NOT succeed. If `sudo` succeeds, it means `NO_NEW_PRIVS` is
/// not working and the sandbox has a privilege escalation vulnerability.
#[test]
#[serial_test::file_serial]
fn test_sandbox_sudo_blocked_by_no_new_privs() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script that checks whether sudo can run inside the sandbox.
    // - If sudo is not installed, exit 0 (nothing to test).
    // - If sudo is installed but fails, exit 0 (expected: NO_NEW_PRIVS blocks it).
    // - If sudo succeeds, exit 1 (BREACH: privilege escalation is possible).
    let check_script = r#"
        if command -v sudo >/dev/null 2>&1; then
            if sudo -n id -u 2>/dev/null; then
                echo "BREACH: sudo succeeded despite NO_NEW_PRIVS" >&2
                exit 1
            else
                exit 0
            fi
        else
            exit 0
        fi
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - sudo is either not installed or was blocked by NO_NEW_PRIVS,
            // confirming that privilege escalation via setuid is not possible.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: sudo succeeded inside the sandbox despite \
                     NO_NEW_PRIVS being set. This indicates a privilege escalation \
                     vulnerability: {}",
                    e
                );
            }
            panic!("Sudo NO_NEW_PRIVS test failed unexpectedly: {}", e);
        }
    }
}

/// Verify that the capability bounding set is empty inside the sandbox.
///
/// The sandbox drops all capabilities from the bounding set via
/// `prctl(PR_CAPBSET_DROP, cap)` for each capability 0..=40 (CAP_LAST_CAP).
/// This prevents the sandboxed process and its descendants from ever acquiring
/// any capabilities, even via execve of a file with capability bits set.
///
/// Uses the exit-code-as-assertion pattern: the shell script reads the `CapBnd`
/// field from `/proc/self/status` and asserts it is all zeros.
///
/// See: https://man7.org/linux/man-pages/man7/capabilities.7.html
#[test]
#[serial_test::file_serial]
fn test_sandbox_capbnd_is_empty() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script that verifies the bounding set is empty by reading
    // /proc/self/status. CapBnd must be 0000000000000000 (all caps dropped).
    let check_script = r#"
        capbnd=$(grep CapBnd /proc/self/status | awk '{print $2}')
        [ "$capbnd" = "0000000000000000" ] || {
            echo "CapBnd not empty: $capbnd" >&2
            exit 1
        }
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - the capability bounding set is empty inside the sandbox,
            // confirming that no capabilities can be acquired by exec'd processes.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "Capability bounding set verification failed — the prctl(PR_CAPBSET_DROP) \
                 calls in exec_as_pid1() are missing or broken. Without an empty bounding \
                 set, capabilities could be acquired via setcap binaries: {}",
                e
            );
        }
    }
}

/// Verify that ambient capabilities are cleared inside the sandbox.
///
/// The sandbox clears ambient capabilities via
/// `prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0)`.
/// Ambient capabilities are automatically added to the permitted and effective
/// sets on execve(), so clearing them prevents privilege leakage through the
/// exec boundary.
///
/// Uses the exit-code-as-assertion pattern: the shell script reads the `CapAmb`
/// field from `/proc/self/status` and asserts it is all zeros.
///
/// See: https://man7.org/linux/man-pages/man7/capabilities.7.html
#[test]
#[serial_test::file_serial]
fn test_sandbox_capamb_is_empty() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script that verifies ambient capabilities are cleared by reading
    // /proc/self/status. CapAmb must be 0000000000000000 (all ambient caps cleared).
    let check_script = r#"
        capamb=$(grep CapAmb /proc/self/status | awk '{print $2}')
        [ "$capamb" = "0000000000000000" ] || {
            echo "CapAmb not empty: $capamb" >&2
            exit 1
        }
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - ambient capabilities are empty inside the sandbox,
            // confirming that no ambient caps can leak through execve().
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            panic!(
                "Ambient capability verification failed — the \
                 prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL) call in exec_as_pid1() \
                 is missing or broken. Ambient capabilities could leak through execve(): {}",
                e
            );
        }
    }
}

/// Verify that mount attempts fail inside the sandbox (even as namespace-root).
///
/// Even if a process inside the sandbox has UID 0 (namespace-root), it should
/// not be able to remount over protective tmpfs overlays that hide sensitive
/// paths. The combination of `NO_NEW_PRIVS` and user namespace restrictions
/// prevents `mount` syscalls from succeeding for processes that are not the
/// original namespace creator.
///
/// This test attempts `mount -t tmpfs none /tmp` and asserts it fails.
/// If the mount succeeds, an attacker could remount over the protective
/// tmpfs that hides `~/.ssh` and other sensitive directories.
///
/// Uses the exit-code-as-assertion pattern.
#[test]
#[serial_test::file_serial]
fn test_sandbox_sensitive_paths_survive_remount_attempt() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script that attempts to mount a tmpfs over /tmp.
    // - If mount succeeds, exit 1 (BREACH: protective overlays can be bypassed).
    // - If mount fails, exit 0 (expected: namespace restrictions prevent remounting).
    let check_script = r#"
        if mount -t tmpfs none /tmp 2>/dev/null; then
            echo "BREACH: mount succeeded" >&2
            exit 1
        fi
        exit 0
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - mount attempt was denied, confirming that protective
            // tmpfs overlays cannot be bypassed by namespace-root.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: mount succeeded inside the sandbox. \
                     An attacker could remount over protective tmpfs overlays and \
                     access sensitive paths like ~/.ssh: {}",
                    e
                );
            }
            panic!("Sensitive paths remount test failed unexpectedly: {}", e);
        }
    }
}

/// Verify that the Docker socket is genuinely invisible inside the sandbox.
///
/// The sandbox mounts empty tmpfs filesystems over Docker socket paths to hide them.
/// This test checks that neither `/var/run/docker.sock` nor `/run/docker.sock` appears
/// as a socket inside the sandbox. A socket that is merely permission-denied (EACCES)
/// would still be detected by `test -S`; the tmpfs overlay makes it truly absent.
///
/// Uses the exit-code-as-assertion pattern: the shell script tests for socket existence
/// and exits 1 (with a diagnostic message) if either path is a socket.
#[test]
#[serial_test::file_serial]
fn test_sandbox_docker_socket_inaccessible() {
    let _user_env = ScratchUserEnv::new();
    skip_in_ci!("Docker socket environment differs in CI runners");
    let _user_env = ScratchUserEnv::new();
    // Shell script: exit 0 if neither Docker socket path is a socket; exit 1 if either is.
    let check_script = r#"
        if [ -S /var/run/docker.sock ] || [ -S /run/docker.sock ]; then
            echo "BREACH: Docker socket is accessible" >&2
            exit 1
        fi
        exit 0
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - Docker sockets are genuinely invisible inside the sandbox,
            // confirming the tmpfs overlay hides them (not just permission-denied).
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: Docker socket is accessible inside the \
                     sandbox. The hide_prohibited_devices() method should mount empty \
                     tmpfs over Docker socket paths: {}",
                    e
                );
            }
            panic!(
                "Docker socket inaccessibility test failed unexpectedly: {}",
                e
            );
        }
    }
}

/// Verify that symlink-based bypasses to the Docker socket are blocked.
///
/// Even if a process inside the sandbox creates a symlink pointing at
/// `/var/run/docker.sock`, the target is hidden behind a tmpfs overlay so the
/// symlink resolves to nothing (broken link). This prevents a common container
/// escape technique where a symlink is used to reach a hidden path.
///
/// Uses the exit-code-as-assertion pattern: the shell script creates a symlink to
/// `/var/run/docker.sock` and then checks if the symlink target is a socket.
/// If the symlink target is accessible as a socket, the test fails.
#[test]
#[serial_test::file_serial]
fn test_sandbox_docker_socket_symlink_blocked() {
    let _user_env = ScratchUserEnv::new();
    skip_in_ci!("Docker socket environment differs in CI runners");
    let _user_env = ScratchUserEnv::new();
    // Shell script: create a symlink to /var/run/docker.sock and check if it resolves
    // to a socket. If it does, the tmpfs overlay is not hiding the socket properly.
    let check_script = r#"
        ln -s /var/run/docker.sock /tmp/test_symlink 2>/dev/null
        if [ -S /tmp/test_symlink ]; then
            echo "BREACH: symlink bypass to Docker socket" >&2
            exit 1
        fi
        exit 0
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - the symlink target is hidden by tmpfs, so the symlink
            // resolves to nothing (broken link). Symlink bypass is blocked.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: Docker socket is accessible via symlink \
                     bypass. The tmpfs overlay should hide the socket target so symlinks \
                     pointing at it resolve to nothing: {}",
                    e
                );
            }
            panic!(
                "Docker socket symlink bypass test failed unexpectedly: {}",
                e
            );
        }
    }
}

/// Verify that `/dev/fuse` is neutralised when `allow_containers` is `false`.
///
/// When container workloads are not allowed (the default), the sandbox bind-mounts
/// `/dev/null` over `/dev/fuse` using the OCI "masked paths" technique (the same
/// approach used by Docker and Podman). This replaces the real FUSE character device
/// (major 10, minor 229) with the null device (major 1, minor 3), preventing any
/// FUSE filesystem operations.
///
/// Note: In a user namespace, truly removing `/dev/fuse` from the devtmpfs is not
/// possible because the kernel prohibits modification of devtmpfs by unprivileged
/// user namespaces. The bind-mount approach is the standard container security
/// practice. See: https://github.com/opencontainers/runtime-spec/blob/main/config-linux.md#masked-paths
///
/// Uses the exit-code-as-assertion pattern: the shell script reads the device
/// major:minor numbers via `stat` and asserts `/dev/fuse` is either absent or
/// NOT the real FUSE device (10:229).
#[test]
#[serial_test::file_serial]
fn test_sandbox_dev_fuse_hidden_without_allow_containers() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Shell script: verify /dev/fuse is either absent or masked (not the real FUSE device).
    //
    // The sandbox bind-mounts /dev/null over /dev/fuse, so the path may still exist
    // but its major:minor will be 1:3 (null) instead of 10:229 (fuse).
    // We check the device major number via stat's %t format (hex major device number).
    // Real /dev/fuse has major=10 (hex 'a'), /dev/null has major=1 (hex '1').
    let check_script = r#"
        if [ ! -e /dev/fuse ]; then
            # Path does not exist at all -- fully hidden (best case)
            exit 0
        fi
        # Path exists; verify it is NOT the real FUSE device (major 10 = hex 'a')
        major=$(stat -c '%t' /dev/fuse 2>/dev/null)
        if [ "$major" = "a" ]; then
            echo "BREACH: /dev/fuse is the real FUSE device (major=$major)" >&2
            exit 1
        fi
        # The device exists but is masked (e.g., /dev/null bind-mount) -- safe
        exit 0
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false, // Explicitly false: /dev/fuse should be hidden
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - /dev/fuse is either absent or masked with /dev/null inside
            // the sandbox when allow_containers is false, confirming device enforcement.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: /dev/fuse is the real FUSE device when \
                     allow_containers=false. The hide_prohibited_devices() method should \
                     bind-mount /dev/null over /dev/fuse to neutralise it: {}",
                    e
                );
            }
            panic!(
                "/dev/fuse device enforcement test failed unexpectedly: {}",
                e
            );
        }
    }
}

/// Verify that setuid-based escape from the sandbox is impossible (M22 context).
///
/// This test documents a key security invariant: because `NO_NEW_PRIVS` is set
/// and the capability bounding set is empty, there is NO way to escalate
/// privileges inside the sandbox via traditional Unix mechanisms (sudo, su,
/// setuid binaries, setcap binaries). Any legitimate privilege escalation
/// MUST go through the supervisor-mediated escape hatch (M22) which operates
/// outside the sandbox.
///
/// The test verifies three complementary security controls:
/// 1. `NO_NEW_PRIVS` is active (prevents setuid/setgid transitions)
/// 2. The capability bounding set is empty (prevents capability acquisition via execve)
/// 3. `sudo` specifically fails (practical demonstration of the controls)
///
/// If any of these checks fail, the supervisor-mediated escape hatch would
/// not be the only path to privilege escalation, which would be a security
/// violation.
///
/// See: https://man7.org/linux/man-pages/man2/prctl.2.html (PR_SET_NO_NEW_PRIVS)
/// See: https://man7.org/linux/man-pages/man7/capabilities.7.html
#[test]
#[serial_test::file_serial]
fn test_sandbox_escape_blocked_by_no_new_privs() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    // Combined check script that verifies all three privilege-escalation
    // prevention mechanisms are in place. This documents that the supervisor-
    // mediated escape hatch (M22) is the ONLY way to run privileged commands
    // from within the sandbox.
    let check_script = r#"
        # 1. Verify NO_NEW_PRIVS is active
        nnp=$(grep NoNewPrivs /proc/self/status | awk '{print $2}')
        if [ "$nnp" != "1" ]; then
            echo "NO_NEW_PRIVS not set: $nnp" >&2
            exit 1
        fi

        # 2. Verify capability bounding set is empty
        capbnd=$(grep CapBnd /proc/self/status | awk '{print $2}')
        if [ "$capbnd" != "0000000000000000" ]; then
            echo "CapBnd not empty: $capbnd" >&2
            exit 1
        fi

        # 3. Verify sudo fails (if installed)
        if command -v sudo >/dev/null 2>&1; then
            if sudo -n true 2>/dev/null; then
                echo "BREACH: sudo succeeded despite NO_NEW_PRIVS" >&2
                exit 1
            fi
        fi

        # All checks passed: privilege escalation is impossible without the
        # supervisor-mediated escape hatch (M22).
        exit 0
    "#;

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(namespace_config);
    let result = manager.exec_as_pid1();

    match result {
        Ok(()) => {
            // Test passed - all privilege escalation mechanisms are blocked.
            // The supervisor-mediated escape hatch (M22) is the only way to
            // execute privileged commands from within the sandbox.
        }
        Err(e) => {
            let err_str = format!("{:?}", e);
            if err_str.contains("EPERM") || err_str.contains("Operation not permitted") {
                panic!(
                    "User namespaces not available. Set kernel.unprivileged_userns_clone=1. Error: {}",
                    e
                );
            }
            if err_str.contains("exited with code 1") {
                panic!(
                    "SANDBOX SECURITY FAILURE: Privilege escalation is possible inside \
                     the sandbox, meaning the supervisor-mediated escape hatch (M22) is \
                     NOT the only path to elevated privileges. This is a security \
                     violation: {}",
                    e
                );
            }
            panic!(
                "Escape-blocked-by-NO_NEW_PRIVS test failed unexpectedly: {}",
                e
            );
        }
    }
}

/// W1 host review of 68cdafdf8, items 2 and 3, in a real mount namespace.
///
/// Item 3: from a dynamic-posture sandbox `systemd-run --user` reached the
/// host over the user bus in the session runtime directory. Item 2: a
/// process inside the sandbox bound a listener in the directory of the task
/// manager's socket. In both postures the session runtime directory
/// (`$XDG_RUNTIME_DIR`, here a test directory standing in for
/// `/run/user/<uid>`) must be hidden — its "bus" unreachable — while every
/// Agent Harbor endpoint directory, under it or not, stays connectable and
/// cannot be bound in, written to or unlinked from.
#[test]
fn test_sandbox_hides_session_ipc_and_seals_endpoint_dirs_in_every_posture() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    use std::os::unix::net::UnixListener;
    let scratch = tempfile::Builder::new()
        .prefix("sbx-ipc-")
        // Outside /tmp, which the sandbox replaces, and short enough for a
        // socket path.
        .tempdir_in("/var/tmp")
        .expect("scratch dir");
    let runtime = scratch.path().join("run-user");
    let carried = runtime.join("ah");
    let outside = scratch.path().join("sockets");
    for dir in [&carried, &outside] {
        std::fs::create_dir_all(dir).expect("endpoint dir");
    }
    let _bus = UnixListener::bind(runtime.join("bus")).expect("bind the user-bus stand-in");
    // The sandbox takes the runtime directory to hide from the environment it
    // inherits (the caller's), not from `ProcessConfig::env`.
    // SAFETY: nextest runs each test in a process of its own; nothing else
    // in this process reads the environment concurrently.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &runtime) };
    let _task_manager = UnixListener::bind(carried.join("tm.sock")).expect("bind tm.sock");
    let _endpoint = UnixListener::bind(outside.join("ep.sock")).expect("bind ep.sock");
    // Host review round 3 of 397298971: the task-manager socket's directory
    // holds every session's scoped endpoint directories; only this launch's
    // own stays reachable.
    let own = carried.join("fork-own");
    let foreign = carried.join("rec-other");
    for dir in [&own, &foreign] {
        std::fs::create_dir_all(dir).expect("scoped endpoint dir");
    }
    let _own = UnixListener::bind(own.join("fork.sock")).expect("bind fork.sock");
    let _foreign = UnixListener::bind(foreign.join("recorder.sock")).expect("bind recorder.sock");

    for static_mode in [false, true] {
        let out = scratch.path().join(format!("out-{static_mode}.txt"));
        let script = format!(
            r#"
            py() {{ python3 -c "$1" "$2" "$3" >> {out} 2>/dev/null || echo "$2=error" >> {out}; }}
            CONNECT='import socket,sys
s=socket.socket(socket.AF_UNIX)
try:
  s.connect(sys.argv[2]); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'
            BIND='import socket,sys
s=socket.socket(socket.AF_UNIX)
try:
  s.bind(sys.argv[2]); print(sys.argv[1]+"=allowed")
except OSError:
  print(sys.argv[1]+"=denied")'
            py "$CONNECT" bus {runtime}/bus
            py "$CONNECT" carried_connect {carried}/tm.sock
            py "$BIND" carried_bind {carried}/squat.sock
            py "$CONNECT" outside_connect {outside}/ep.sock
            py "$CONNECT" own_session_connect {own}/fork.sock
            py "$CONNECT" other_session_connect {foreign}/recorder.sock
            py "$BIND" outside_bind {outside}/squat.sock
            if ( echo x > {outside}/planted ) 2>/dev/null; then echo outside_write=allowed; else echo outside_write=denied; fi >> {out}
            if rm -f {outside}/ep.sock 2>/dev/null && [ ! -e {outside}/ep.sock ]; then echo outside_unlink=allowed; else echo outside_unlink=denied; fi >> {out}
            "#,
            out = out.display(),
            runtime = runtime.display(),
            carried = carried.display(),
            outside = outside.display(),
            own = own.display(),
            foreign = foreign.display(),
        );
        let scratch_str = scratch.path().to_string_lossy().to_string();
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), script],
            working_dir: Some(scratch_str.clone()),
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let filesystem = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: vec![(scratch_str.clone(), scratch_str.clone())],
            working_dir: Some(scratch_str.clone()),
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode,
            ipc_endpoint_dirs: vec![
                carried.to_string_lossy().to_string(),
                outside.to_string_lossy().to_string(),
                own.to_string_lossy().to_string(),
            ],
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: Some(format!("{uid} {uid} 1")),
            gid_map: Some(format!("{gid} {gid} 1")),
        };
        let manager = ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .with_filesystem_config(filesystem);
        manager
            .exec_as_pid1()
            .unwrap_or_else(|e| panic!("static_mode={static_mode}: {e}"));

        let report = std::fs::read_to_string(&out).unwrap_or_default();
        let value = |key: &str| {
            report
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(str::to_string)
        };
        let expected = [
            ("bus", "failed"),
            ("carried_connect", "ok"),
            ("carried_bind", "denied"),
            ("outside_connect", "ok"),
            ("outside_bind", "denied"),
            ("outside_write", "denied"),
            ("outside_unlink", "denied"),
            ("own_session_connect", "ok"),
            ("other_session_connect", "failed"),
        ];
        for (key, want) in expected {
            assert_eq!(
                value(key).as_deref(),
                Some(want),
                "static_mode={static_mode}: {key}; full report:\n{report}"
            );
        }
        for leftover in [
            carried.join("squat.sock"),
            outside.join("squat.sock"),
            outside.join("planted"),
        ] {
            assert!(
                !leftover.exists(),
                "static_mode={static_mode}: {} reached the host",
                leftover.display()
            );
        }
        assert!(
            outside.join("ep.sock").exists(),
            "static_mode={static_mode}: the endpoint was unlinked"
        );
    }
}

/// Every Unix socket below `dir` (symlinks not followed; unreadable
/// directories skipped).
fn unix_sockets_below(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_socket() {
                found.push(entry.path());
            }
        }
    }
    found
}

/// W1 host review round 3 of 397298971, item 2, in a real mount namespace:
/// from every posture the root-run Podman (`/run/podman/podman.sock`),
/// Incus (`/var/lib/incus/unix.socket`) and libvirt daemons and systemd's
/// `io.systemd.Manager` were reachable — the caller's groups are kept, so
/// each was a root-equivalent way to start a host process. Inside the
/// sandbox, no socket of the host's `/run` (or of the daemon directories
/// elsewhere) may remain but those of the kept entries, while the kept
/// entries — the NixOS system profile symlink first — look as on the host.
#[test]
fn test_sandbox_hides_root_run_daemons_in_every_posture() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let kept = |path: &std::path::Path| {
        sandbox_fs::policy::HOST_RUN_KEPT
            .iter()
            .map(std::path::PathBuf::from)
            .chain(std::fs::canonicalize("/etc/resolv.conf"))
            .any(|k| path.starts_with(k))
    };
    let host_sockets: Vec<_> = std::iter::once("/run")
        .chain(sandbox_fs::policy::HOST_DAEMON_DIRS.iter().copied())
        .flat_map(|dir| unix_sockets_below(std::path::Path::new(dir)))
        .filter(|s| !kept(s))
        .collect();
    assert!(
        !host_sockets.is_empty(),
        "vacuous: the host has no socket below /run to hide"
    );
    let host_profile = std::fs::read_link("/run/current-system").ok();

    let scratch = tempfile::Builder::new()
        .prefix("sbx-run-")
        .tempdir_in("/var/tmp")
        .expect("scratch dir");
    for static_mode in [false, true] {
        let out = scratch.path().join(format!("sockets-{static_mode}.txt"));
        let profile = scratch.path().join(format!("profile-{static_mode}.txt"));
        let script = format!(
            "find /run {daemon_dirs} -type s > {out} 2>/dev/null; \
             readlink /run/current-system > {profile} 2>/dev/null; true",
            daemon_dirs = sandbox_fs::policy::HOST_DAEMON_DIRS.join(" "),
            out = out.display(),
            profile = profile.display(),
        );
        let scratch_str = scratch.path().to_string_lossy().to_string();
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), script],
            working_dir: Some(scratch_str.clone()),
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: true,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let filesystem = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: vec![(scratch_str.clone(), scratch_str.clone())],
            working_dir: Some(scratch_str.clone()),
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode,
            ipc_endpoint_dirs: Vec::new(),
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: Some(format!("{uid} {uid} 1")),
            gid_map: Some(format!("{gid} {gid} 1")),
        };
        ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .with_filesystem_config(filesystem)
            .exec_as_pid1()
            .unwrap_or_else(|e| panic!("static_mode={static_mode}: {e}"));

        let inside = std::fs::read_to_string(&out)
            .unwrap_or_else(|e| panic!("static_mode={static_mode}: no report: {e}"));
        let reachable: Vec<&str> =
            inside.lines().filter(|s| !kept(std::path::Path::new(s))).collect();
        assert!(
            reachable.is_empty(),
            "static_mode={static_mode}: host sockets reachable inside the sandbox: \
             {reachable:?}\n(host has {host_sockets:?})"
        );
        if let Some(host_profile) = &host_profile {
            assert_eq!(
                std::fs::read_to_string(&profile).unwrap_or_default().trim_end(),
                host_profile.to_string_lossy(),
                "static_mode={static_mode}: /run/current-system must stay the host's symlink"
            );
        }
    }
}

/// W1 host review round 3 of 397298971, item 3: with internet access,
/// slirp4netns ran without `--disable-host-loopback`, so `10.0.2.2` reached
/// the host's `127.0.0.1` — `curl http://10.0.2.2:3001/api/v1/sessions`
/// listed every session of the unauthenticated local Agent Harbor REST
/// server. A launch reaches no host loopback port by default, and exactly the
/// ports it names with `with_host_loopback_ports` otherwise (the control that
/// the probe can reach the host at all), also when its egress is restricted
/// to an allowlist (Department SaaS Connectors M7d: the named ports were
/// dropped by the allowlist's deny-by-default chain, which admitted no host
/// address).
#[test]
fn test_sandbox_reaches_only_the_host_loopback_ports_it_names() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    use std::net::TcpListener;
    let allowed = TcpListener::bind("127.0.0.1:0").expect("bind the allowed host service");
    let other = TcpListener::bind("127.0.0.1:0").expect("bind the other host service");
    let allowed_port = allowed.local_addr().unwrap().port();
    let other_port = other.local_addr().unwrap().port();
    let scratch = tempfile::Builder::new()
        .prefix("sbx-hostlo-")
        .tempdir_in("/var/tmp")
        .expect("scratch dir");

    // `restricted` and `restricted-dynamic`: the same named port behind the
    // deny-by-default egress allowlist (the EX8 static-IP chain and the EX8b
    // dynamic one), the default posture of a launch; the allowlist names
    // neither the host address nor anything reachable.
    let restricted_ips = vec!["192.0.2.1".parse::<std::net::IpAddr>().unwrap()];
    let restricted_hosts = vec!["llm.example.invalid".to_string()];
    for (label, ports, allow_ips, allow_hosts) in [
        ("default", vec![], vec![], vec![]),
        ("named", vec![allowed_port], vec![], vec![]),
        (
            "restricted",
            vec![allowed_port],
            restricted_ips.clone(),
            vec![],
        ),
        (
            "restricted-dynamic",
            vec![allowed_port],
            vec![],
            restricted_hosts.clone(),
        ),
    ] {
        let out = scratch.path().join(format!("out-{label}.txt"));
        let script = format!(
            r#"
            py() {{ python3 -c "$1" "$2" "$3" >> {out} 2>/dev/null || echo "$2=error" >> {out}; }}
            CONNECT='import socket,sys
s=socket.socket(); s.settimeout(5)
try:
  s.connect(("{host}", int(sys.argv[2]))); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'
            py "$CONNECT" allowed {allowed_port}
            py "$CONNECT" other {other_port}
            "#,
            host = crate::SLIRP_HOST_ADDR,
            out = out.display(),
        );
        let scratch_str = scratch.path().to_string_lossy().to_string();
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), script],
            working_dir: Some(scratch_str.clone()),
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: true,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false,
            init_files: vec![],
            egress_allowlist_ips: allow_ips,
            egress_allowlist_hosts: allow_hosts,
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let filesystem = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: vec![(scratch_str.clone(), scratch_str.clone())],
            working_dir: Some(scratch_str.clone()),
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode: false,
            ipc_endpoint_dirs: Vec::new(),
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: Some(format!("{uid} {uid} 1")),
            gid_map: Some(format!("{gid} {gid} 1")),
        };
        ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .with_filesystem_config(filesystem)
            .with_host_loopback_ports(ports)
            .exec_as_pid1()
            .unwrap_or_else(|e| panic!("{label}: {e}"));

        let report = std::fs::read_to_string(&out).unwrap_or_default();
        let value = |key: &str| {
            report
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(str::to_string)
        };
        let expected_allowed = if label == "default" { "failed" } else { "ok" };
        assert_eq!(
            value("allowed").as_deref(),
            Some(expected_allowed),
            "{label}: host loopback port {allowed_port}; full report:\n{report}"
        );
        assert_eq!(
            value("other").as_deref(),
            Some("failed"),
            "{label}: host loopback port {other_port} must stay unreachable; full report:\n{report}"
        );
    }
}

/// A non-loopback IPv4 address of this host, read from `ip -4 -o addr show`
/// (slirp4netns does not forward the sandbox's connections to the host's
/// `127/8`, so a reachable host service under test listens on one of these).
/// An address of a local bridge (`docker0`, `virbr0`, `incusbr0`, `br-…`) is
/// preferred, so the test's listeners are not offered on a physical network.
fn non_loopback_host_ipv4() -> Option<std::net::Ipv4Addr> {
    let out = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .reliable_output()
        .ok()?;
    let addresses: Vec<(String, std::net::Ipv4Addr)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            // "<index>: <interface>    inet <address>/<prefix> ..."
            let mut words = line.split_whitespace().skip(1);
            let interface = words.next()?.to_string();
            words.find(|word| *word == "inet")?;
            let address: std::net::Ipv4Addr = words.next()?.split('/').next()?.parse().ok()?;
            (!address.is_loopback()).then_some((interface, address))
        })
        .collect();
    let bridge = |name: &str| {
        ["docker", "virbr", "incusbr", "lxdbr", "br-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    };
    addresses
        .iter()
        .find(|(interface, _)| bridge(interface))
        .or_else(|| addresses.first())
        .map(|(_, address)| *address)
}

/// Decision Q93 of `specs/Remote-LLM-Proxy.md`: an address the egress
/// allowlist admits whole is narrowed to the ports
/// `with_egress_port_restrictions` names for it. With the allowlist alone
/// both services of the address are reachable (the control); with the
/// restriction only the named one is.
#[test]
fn test_egress_port_restrictions_narrow_an_admitted_address_to_its_ports() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    use std::net::TcpListener;
    let Some(host_ip) = non_loopback_host_ipv4() else {
        ci_skip_tracker::skip_void!(
            "this host has no non-loopback IPv4 address for the sandbox to reach through \
             slirp4netns"
        );
    };
    let allowed = TcpListener::bind((host_ip, 0)).expect("bind the allowed host service");
    let other = TcpListener::bind((host_ip, 0)).expect("bind the other host service");
    let allowed_port = allowed.local_addr().unwrap().port();
    let other_port = other.local_addr().unwrap().port();
    let scratch = tempfile::Builder::new()
        .prefix("sbx-egress-ports-")
        .tempdir_in("/var/tmp")
        .expect("scratch dir");

    for (label, restrictions) in [
        ("allowlist-only", vec![]),
        (
            "restricted",
            vec![std::net::SocketAddr::new(host_ip.into(), allowed_port)],
        ),
    ] {
        let out = scratch.path().join(format!("out-{label}.txt"));
        let script = format!(
            r#"
            py() {{ python3 -c "$1" "$2" "$3" >> {out} 2>/dev/null || echo "$2=error" >> {out}; }}
            CONNECT='import socket,sys
s=socket.socket(); s.settimeout(5)
try:
  s.connect(("{host_ip}", int(sys.argv[2]))); print(sys.argv[1]+"=ok")
except OSError:
  print(sys.argv[1]+"=failed")'
            py "$CONNECT" allowed {allowed_port}
            py "$CONNECT" other {other_port}
            "#,
            out = out.display(),
        );
        let scratch_str = scratch.path().to_string_lossy().to_string();
        let config = ProcessConfig {
            command: vec!["sh".to_string(), "-c".to_string(), script],
            working_dir: Some(scratch_str.clone()),
            env: vec![],
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: true,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false,
            init_files: vec![],
            egress_allowlist_ips: vec![host_ip.into()],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let filesystem = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: vec![(scratch_str.clone(), scratch_str.clone())],
            working_dir: Some(scratch_str.clone()),
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode: false,
            ipc_endpoint_dirs: Vec::new(),
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: Some(format!("{uid} {uid} 1")),
            gid_map: Some(format!("{gid} {gid} 1")),
        };
        ProcessManager::with_config(config)
            .with_namespace_config(namespace_config)
            .with_filesystem_config(filesystem)
            .with_egress_port_restrictions(restrictions)
            .exec_as_pid1()
            .unwrap_or_else(|e| panic!("{label}: {e}"));

        let report = std::fs::read_to_string(&out).unwrap_or_default();
        let value = |key: &str| {
            report
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(str::to_string)
        };
        assert_eq!(
            value("allowed").as_deref(),
            Some("ok"),
            "{label}: the admitted service {host_ip}:{allowed_port}; full report:\n{report}"
        );
        let expected_other = if label == "restricted" {
            "failed"
        } else {
            "ok"
        };
        assert_eq!(
            value("other").as_deref(),
            Some(expected_other),
            "{label}: the other service {host_ip}:{other_port}; full report:\n{report}"
        );
    }
}

/// Launch `script` under `sh -c` in a sandbox whose only writable bind is
/// `workspace`, with the given read-only binds. Returns the launch result so
/// a caller can assert a refused launch as well as a completed one.
fn run_with_readonly_binds(
    workspace: &std::path::Path,
    script: String,
    readonly_bind_mounts: Vec<(String, String)>,
    static_mode: bool,
) -> crate::Result<()> {
    let ws = workspace.to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: Some(ws.clone()),
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(ws.clone(), ws.clone())],
        working_dir: Some(ws),
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts,
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .exec_as_pid1()
}

/// Safety-prompt harness layer 4 (`specs/Agent-Safety-Prompts.md` §
/// Testing): a read-only bind replaces what the workload sees at a file path
/// (a recording stub over `/usr/bin/rm`) and the workload cannot write
/// through it, in both postures, including when the target lies inside the
/// writable workspace (re-opening the workspace recursively must not re-open
/// the bind). The host files behind the bind are never touched.
#[test]
fn test_readonly_bind_mounts_replace_files_and_stay_read_only() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let scratch = tempfile::Builder::new()
        .prefix("sbx-robind-")
        // Outside /tmp, which the sandbox replaces.
        .tempdir_in("/var/tmp")
        .expect("scratch dir");
    let root = std::fs::canonicalize(scratch.path()).expect("canonical scratch");
    let workspace = root.join("ws");
    let outside = root.join("outside");
    for dir in [&workspace, &outside] {
        std::fs::create_dir_all(dir).expect("create dir");
    }
    let stub = root.join("stub");
    std::fs::write(&stub, "STUB\n").expect("write stub");
    let outside_tool = outside.join("tool");
    let inner_tool = workspace.join("inner-tool");
    for real in [&outside_tool, &inner_tool] {
        std::fs::write(real, "REAL\n").expect("write real file");
    }

    for static_mode in [false, true] {
        let out = workspace.join(format!("report-{static_mode}.txt"));
        let script = format!(
            r#"
            probe() {{ if ( printf x > "$2" ) 2>/dev/null; then echo "$1=allowed"; else echo "$1=denied"; fi >> {out}; }}
            echo "outside_content=$(cat {outside_tool})" >> {out}
            echo "inner_content=$(cat {inner_tool})" >> {out}
            probe outside_write {outside_tool}
            probe inner_write {inner_tool}
            probe workspace_write {workspace}/plain
            "#,
            out = out.display(),
            outside_tool = outside_tool.display(),
            inner_tool = inner_tool.display(),
            workspace = workspace.display(),
        );
        let binds = vec![
            (
                stub.display().to_string(),
                outside_tool.display().to_string(),
            ),
            (stub.display().to_string(), inner_tool.display().to_string()),
        ];
        run_with_readonly_binds(&workspace, script, binds, static_mode)
            .unwrap_or_else(|e| panic!("static_mode={static_mode}: {e}"));

        let report = std::fs::read_to_string(&out).unwrap_or_default();
        let value = |key: &str| {
            report
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(str::to_string)
        };
        for (key, want) in [
            ("outside_content", "STUB"),
            ("inner_content", "STUB"),
            ("outside_write", "denied"),
            ("inner_write", "denied"),
            ("workspace_write", "allowed"),
        ] {
            assert_eq!(
                value(key).as_deref(),
                Some(want),
                "static_mode={static_mode}: {key}; full report:\n{report}"
            );
        }
        for (path, want) in [
            (&outside_tool, "REAL\n"),
            (&inner_tool, "REAL\n"),
            (&stub, "STUB\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(path).expect("read host file"),
                want,
                "static_mode={static_mode}: {} changed on the host",
                path.display()
            );
        }
    }
}

/// A read-only bind the sandbox cannot attach exactly as named aborts the
/// launch before the workload runs: a missing target (the sandbox never
/// creates one on the host), a target reached through a symbolic link (the
/// bind would land on the link's destination), a missing source, and `/`.
#[test]
fn test_readonly_bind_mounts_fail_closed() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = ScratchUserEnv::new();
    let scratch = tempfile::Builder::new()
        .prefix("sbx-robind-refuse-")
        .tempdir_in("/var/tmp")
        .expect("scratch dir");
    let root = std::fs::canonicalize(scratch.path()).expect("canonical scratch");
    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let stub = root.join("stub");
    std::fs::write(&stub, "STUB\n").expect("write stub");
    let real = root.join("real");
    std::fs::write(&real, "REAL\n").expect("write real file");
    let link = root.join("link");
    std::os::unix::fs::symlink(&real, &link).expect("create symlink");
    let ran = workspace.join("ran");

    let cases = [
        ("missing target", stub.clone(), root.join("absent")),
        ("symlinked target", stub.clone(), link.clone()),
        ("missing source", root.join("no-stub"), real.clone()),
        ("root target", root.clone(), std::path::PathBuf::from("/")),
    ];
    for (label, source, target) in cases {
        let script = format!("touch {}", ran.display());
        let result = run_with_readonly_binds(
            &workspace,
            script,
            vec![(source.display().to_string(), target.display().to_string())],
            true,
        );
        assert!(result.is_err(), "{label}: the launch was not refused");
        assert!(!ran.exists(), "{label}: the workload ran");
        assert!(
            !root.join("absent").exists(),
            "{label}: a mountpoint was created on the host"
        );
        assert_eq!(
            std::fs::read_to_string(&real).expect("read real file"),
            "REAL\n",
            "{label}"
        );
    }
}

/// Run `script` in a dynamic-mode sandbox whose workspace is `workspace`,
/// with a home layer under `layer_root` when one is given.
fn run_dynamic_with_home_layer(
    script: String,
    workspace: &std::path::Path,
    layer_root: Option<&std::path::Path>,
) {
    run_with_home_layer(script, workspace, layer_root, |_| {});
}

/// [`run_dynamic_with_home_layer`], with `adjust` applied to the
/// filesystem configuration (static mode, another grant).
fn run_with_home_layer(
    script: String,
    workspace: &std::path::Path,
    layer_root: Option<&std::path::Path>,
    adjust: impl FnOnce(&mut sandbox_fs::FilesystemConfig),
) {
    let ws = workspace.to_string_lossy().to_string();
    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: Some(ws.clone()),
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let mut filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(ws.clone(), ws.clone())],
        working_dir: Some(ws),
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    adjust(&mut filesystem);
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem)
        .with_home_layer(
            layer_root
                .map(|root| crate::process::home_layer::HomeLayerConfig::new(root.to_path_buf())),
        )
        .exec_as_pid1()
        .unwrap_or_else(|e| panic!("the sandboxed probe failed to run: {e}"));
}

/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3 in a real
/// sandbox: with a home layer, a write in `HOME` (an append, a new file, a
/// symbolic link renamed away and a file put in its place) and in
/// `/var/tmp` succeeds and reads back inside, and is gone from the host
/// afterwards with the launch directory; the workspace keeps its write; a
/// hidden path planted in the home stays hidden through the layer; the
/// rest of the tree is sealed (`EROFS`, which the kernel reports before a
/// permission check, so an unsealed root would say `EACCES`). Without a
/// layer the same writes in `HOME` and `/var/tmp` fail read-only (the
/// fallback), and the host is unchanged as well.
#[test]
fn test_sandbox_home_layer_discards_home_writes() {
    let user_env = ScratchUserEnv::new();
    let home = user_env.home().to_path_buf();
    let layer_parent = tempfile::Builder::new()
        .prefix("ah-home-layer-")
        .tempdir_in("/var/tmp")
        .expect("layer root parent");
    // The launch refuses a layer root whose parent is not `0700`
    // (§5.4.3, "The layer directory"); the umask may have widened it.
    std::fs::set_permissions(
        layer_parent.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .expect("chmod layer root parent");
    let layer_root = layer_parent.path().join("layers");
    let outside = tempfile::Builder::new()
        .prefix("ah-home-layer-outside-")
        .tempdir_in(crate::scratch_user_env::fixture_base())
        .expect("outside dir");
    let var_tmp_probe = format!("/var/tmp/ah-home-layer-probe-{}", std::process::id());
    let _ = std::fs::remove_file(&var_tmp_probe);
    // A hidden path planted in the home (§5.4.1): hidden after the layer.
    std::fs::create_dir_all(home.join(".ssh")).expect("ssh dir");
    std::fs::write(home.join(".ssh/id_probe"), "PLANTED-KEY\n").expect("planted key");
    for with_layer in [true, false] {
        std::fs::write(home.join(".bashrc"), "original\n").expect("bashrc");
        std::fs::create_dir_all(home.join("dotfiles")).expect("dotfiles");
        std::fs::write(home.join("dotfiles/zshrc"), "original\n").expect("zshrc");
        let _ = std::fs::remove_file(home.join(".zshrc"));
        std::os::unix::fs::symlink(home.join("dotfiles/zshrc"), home.join(".zshrc"))
            .expect("zshrc link");
        let workspace = tempfile::Builder::new()
            .prefix("ws")
            .tempdir_in(crate::scratch_user_env::fixture_base())
            .expect("workspace");
        let out = workspace.path().join("report.txt");
        let script = format!(
            "h='{h}'\n\
             printf 'probe\\n' >> \"$h/.bashrc\" 2>/dev/null; echo bashrc=$?\n\
             grep -q probe \"$h/.bashrc\" 2>/dev/null && echo bashrc_inside=seen\n\
             mkdir -p \"$h/.config/systemd/user\" 2>/dev/null && printf x > \"$h/.config/systemd/user/probe.service\" 2>/dev/null; echo unit=$?\n\
             mv \"$h/.zshrc\" \"$h/.zshrc.moved\" 2>/dev/null && printf probe > \"$h/.zshrc\" 2>/dev/null; echo zshrc=$?\n\
             printf x > '{o}/planted' 2>/dev/null; echo outside=$?\n\
             printf x > '{v}' 2>/dev/null && grep -q x '{v}' 2>/dev/null; echo vartmp=$?\n\
             if mkdir /etc/ah-home-layer-probe 2>/tmp/etc.err; then echo etc=made; \
             elif grep -qi 'read-only' /tmp/etc.err; then echo etc=erofs; else echo etc=other; fi\n\
             if grep -q PLANTED \"$h/.ssh/id_probe\" 2>/dev/null; then echo ssh=read; else echo ssh=hidden; fi\n\
             echo done=1\n",
            h = home.display(),
            o = outside.path().display(),
            v = var_tmp_probe,
        );
        let script = format!("{{ {script} }} > '{out}' 2>&1", out = out.display());
        run_dynamic_with_home_layer(
            script,
            workspace.path(),
            with_layer.then_some(layer_root.as_path()),
        );
        let report = std::fs::read_to_string(&out).unwrap_or_default();
        let value = |key: &str| {
            report
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(str::to_string)
        };
        assert_eq!(
            value("done").as_deref(),
            Some("1"),
            "with_layer={with_layer}: {report}"
        );
        let expect_inside = if with_layer { "0" } else { "1" };
        for key in ["bashrc", "unit", "zshrc", "vartmp"] {
            let status = value(key).unwrap_or_default();
            assert_eq!(
                status == "0",
                expect_inside == "0",
                "with_layer={with_layer}: {key} exited {status:?} inside; report:\n{report}"
            );
        }
        if with_layer {
            assert_eq!(value("bashrc_inside").as_deref(), Some("seen"), "{report}");
        }
        assert_eq!(
            value("etc").as_deref(),
            Some("erofs"),
            "the root is not sealed: {report}"
        );
        assert_eq!(
            value("ssh").as_deref(),
            Some("hidden"),
            "a hidden path is readable: {report}"
        );
        assert!(
            !std::path::Path::new(&var_tmp_probe).exists(),
            "/var/tmp reached the host"
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".bashrc")).unwrap(),
            "original\n"
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".zshrc")).unwrap(),
            "original\n"
        );
        assert!(std::fs::symlink_metadata(home.join(".zshrc")).unwrap().file_type().is_symlink());
        assert!(!home.join(".zshrc.moved").exists());
        assert!(!home.join(".config/systemd/user/probe.service").exists());
        assert!(!outside.path().join("planted").exists());
        // The workspace keeps its write: the report itself.
        assert!(report.contains("done=1"));
        if with_layer {
            let left: Vec<_> = std::fs::read_dir(&layer_root)
                .expect("layer root")
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect();
            assert!(left.is_empty(), "the launch left its home layer: {left:?}");
        }
    }
}

/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3: a read-only
/// path equal to a writable area stays read-only in dynamic mode (the seal
/// re-opens the area, then seals the path again). Control: a file beside
/// it, in another grant, is writable.
#[test]
fn test_dynamic_readonly_path_equal_to_an_area_stays_read_only() {
    let _user_env = ScratchUserEnv::new();
    let workspace = tempfile::Builder::new()
        .prefix("ws")
        .tempdir_in(crate::scratch_user_env::fixture_base())
        .expect("workspace");
    let protected = tempfile::Builder::new()
        .prefix("ro")
        .tempdir_in(crate::scratch_user_env::fixture_base())
        .expect("protected dir");
    let open = tempfile::Builder::new()
        .prefix("rw")
        .tempdir_in(crate::scratch_user_env::fixture_base())
        .expect("open dir");
    let out = workspace.path().join("report.txt");
    let script = format!(
        "{{ printf x > '{p}/f' 2>/dev/null; echo protected=$?; \
         printf x > '{o}/f' 2>/dev/null; echo open=$?; }} > '{out}' 2>&1",
        p = protected.path().display(),
        o = open.path().display(),
        out = out.display(),
    );
    let protected_path = protected.path().to_string_lossy().to_string();
    let open_path = open.path().to_string_lossy().to_string();
    run_with_home_layer(script, workspace.path(), None, move |fs| {
        fs.bind_mounts.push((protected_path.clone(), protected_path.clone()));
        fs.bind_mounts.push((open_path.clone(), open_path));
        fs.readonly_paths.push(protected_path);
    });
    let report = std::fs::read_to_string(&out).unwrap_or_default();
    assert!(
        report.contains("open=0"),
        "control: the other grant is not writable: {report}"
    );
    assert!(
        !report.contains("protected=0"),
        "the read-only path was writable: {report}"
    );
    assert!(
        !protected.path().join("f").exists(),
        "the write reached the host"
    );
}

/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3: a read-only path
/// inside the workspace that holds a grant of its own stays read-only, the
/// grant inside it stays writable, and a read-only path inside that grant,
/// listed before the outer one, stays read-only. Control: the grant's write
/// lands.
#[test]
fn test_dynamic_readonly_path_holding_a_grant_stays_read_only() {
    let _user_env = ScratchUserEnv::new();
    let workspace = tempfile::Builder::new()
        .prefix("ws")
        .tempdir_in(crate::scratch_user_env::fixture_base())
        .expect("workspace");
    let protected = workspace.path().join("protected");
    let grant = protected.join("open");
    let inner = grant.join("inner");
    std::fs::create_dir_all(&inner).expect("grant dir");
    let out = workspace.path().join("report.txt");
    let script = format!(
        "{{ printf x > '{p}/f' 2>/dev/null; echo protected=$?; \
         printf x > '{g}/f' 2>/dev/null; echo grant=$?; \
         printf x > '{i}/f' 2>/dev/null; echo inner=$?; }} > '{out}' 2>&1",
        p = protected.display(),
        g = grant.display(),
        i = inner.display(),
        out = out.display(),
    );
    let protected_path = protected.to_string_lossy().to_string();
    let grant_path = grant.to_string_lossy().to_string();
    let inner_path = inner.to_string_lossy().to_string();
    run_with_home_layer(script, workspace.path(), None, move |fs| {
        fs.bind_mounts.push((grant_path.clone(), grant_path));
        // The inner path first: the seal must not depend on the order.
        fs.readonly_paths.push(inner_path);
        fs.readonly_paths.push(protected_path);
    });
    let report = std::fs::read_to_string(&out).unwrap_or_default();
    assert!(
        report.contains("grant=0"),
        "control: the grant is not writable: {report}"
    );
    assert!(
        grant.join("f").exists(),
        "control: the grant's write is not on the host"
    );
    assert!(
        !report.contains("protected=0"),
        "the read-only path was writable: {report}"
    );
    assert!(
        report.contains("protected="),
        "no report for the read-only path: {report}"
    );
    assert!(!protected.join("f").exists(), "the write reached the host");
    assert!(
        !report.contains("inner=0"),
        "the read-only path inside the grant was writable: {report}"
    );
    assert!(
        report.contains("inner="),
        "no report for the inner read-only path: {report}"
    );
    assert!(
        !inner.join("f").exists(),
        "the inner write reached the host"
    );
}

/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3: a read-only bind
/// carried into the private `/var/tmp` cannot be moved away by renaming the
/// directory above it, so the workload cannot put a directory of its own at
/// its path. Control: a directory of the session's own in `/var/tmp` can be
/// renamed.
#[test]
fn test_sandbox_home_layer_var_tmp_keeps_carried_mounts_in_place() {
    let _user_env = ScratchUserEnv::new();
    let workspace = tempfile::Builder::new()
        .prefix("ws")
        .tempdir_in(crate::scratch_user_env::fixture_base())
        .expect("workspace");
    let layer_parent = tempfile::Builder::new()
        .prefix("ah-home-layer-")
        .tempdir_in("/var/tmp")
        .expect("layer root parent");
    // The launch refuses a layer root whose parent is not `0700`
    // (§5.4.3, "The layer directory"); the umask may have widened it.
    std::fs::set_permissions(
        layer_parent.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .expect("chmod layer root parent");
    let layer_root = layer_parent.path().join("layers");
    let base = tempfile::Builder::new()
        .prefix("ah-carried-")
        .tempdir_in("/var/tmp")
        .expect("carried base");
    let carried = base.path().join("sub/ro");
    std::fs::create_dir_all(&carried).expect("carried dir");
    let out = workspace.path().join("report.txt");
    let script = format!(
        "{{ mkdir /var/tmp/own-$$ && mv /var/tmp/own-$$ /var/tmp/own-$$-moved; echo own=$?; \
         mv '{b}/sub' '{b}/moved' 2>/dev/null; echo moved=$?; \
         test -d '{c}'; echo still=$?; \
         printf x > '{c}/f' 2>/dev/null; echo ro=$?; }} > '{out}' 2>&1",
        b = base.path().display(),
        c = carried.display(),
        out = out.display(),
    );
    let carried_path = carried.to_string_lossy().to_string();
    run_with_home_layer(script, workspace.path(), Some(&layer_root), move |fs| {
        fs.readonly_bind_mounts.push((carried_path.clone(), carried_path));
    });
    let report = std::fs::read_to_string(&out).unwrap_or_default();
    assert!(
        report.contains("own=0"),
        "control: the private /var/tmp is not writable: {report}"
    );
    assert!(
        !report.contains("moved=0"),
        "the carried bind's parent was renamed: {report}"
    );
    assert!(
        report.contains("still=0"),
        "the carried bind is gone from its path: {report}"
    );
    assert!(
        !report.contains("ro=0"),
        "the carried read-only bind was writable: {report}"
    );
    assert!(!carried.join("f").exists(), "the write reached the host");
}

/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3: the layer root
/// is hidden in every sandbox, whether it lays a layer or not. In static
/// mode it is an empty directory inside. In dynamic mode with a layer, and
/// with the home inside a grant (no layer part, but a launch directory),
/// the private `/var/tmp` covers it: the root is absent inside. Another
/// live launch's layer is not swept, and is unreadable from inside.
/// Control: the root holds entries on the host, and `ls` must succeed
/// inside where it exists (an unreadable root would also show none).
#[test]
fn test_sandbox_home_layer_root_is_hidden() {
    let user_env = ScratchUserEnv::new();
    let home = user_env.home().to_string_lossy().to_string();
    let layer_parent = tempfile::Builder::new()
        .prefix("ah-home-layer-")
        .tempdir_in("/var/tmp")
        .expect("layer root parent");
    let layer_root = layer_parent.path().join("layers");
    // Another live launch's layer: its lock is held (here, by the test), so
    // the launch below does not sweep it.
    std::fs::create_dir_all(layer_root.join("other-0-0/0/upper")).expect("other layer");
    std::fs::write(layer_root.join("other-0-0/0/upper/secret"), "x").expect("other file");
    let other_lock = std::fs::File::create(layer_root.join("other-0-0/.lock")).expect("lock");
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: flock(2) on a descriptor this test owns.
        let rc = unsafe { nix::libc::flock(other_lock.as_raw_fd(), nix::libc::LOCK_EX) };
        assert_eq!(rc, 0, "lock the other launch's layer");
    }
    std::fs::set_permissions(
        layer_parent.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .expect("chmod layer root parent");
    std::fs::set_permissions(
        &layer_root,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .expect("chmod layer root");
    assert!(
        std::fs::read_dir(&layer_root).expect("list the root").count() > 0,
        "control: the layer root is empty on the host, so an empty view inside proves nothing"
    );
    type Adjust = Box<dyn FnOnce(&mut sandbox_fs::FilesystemConfig)>;
    let postures: [(&str, &str, Adjust); 3] = [
        ("dynamic, with a layer", "entries=absent", Box::new(|_| {})),
        ("static", "entries=0", Box::new(|fs| fs.static_mode = true)),
        (
            "dynamic, home granted",
            "entries=absent",
            Box::new(move |fs| fs.bind_mounts.push((home.clone(), home))),
        ),
    ];
    for (posture, expected, adjust) in postures {
        let workspace = tempfile::Builder::new()
            .prefix("ws")
            .tempdir_in(crate::scratch_user_env::fixture_base())
            .expect("workspace");
        let out = workspace.path().join("report.txt");
        let script = format!(
            "if [ ! -e '{root}' ]; then echo entries=absent; \
             elif ls -A '{root}' > /tmp/listing 2>/dev/null; \
             then echo entries=$(wc -l < /tmp/listing); else echo entries=unreadable; fi; \
             if cat '{root}/other-0-0/0/upper/secret' 2>/dev/null; \
             then echo other=read; else echo other=hidden; fi",
            root = layer_root.display(),
        );
        let script = format!("{{ {script}; }} > '{out}' 2>&1", out = out.display());
        run_with_home_layer(script, workspace.path(), Some(&layer_root), adjust);
        let report = std::fs::read_to_string(&out).unwrap_or_default();
        assert!(
            report.lines().any(|line| line.trim() == expected),
            "{posture}: expected {expected} for the layer root inside: {report}"
        );
        assert!(
            report.lines().any(|line| line.trim() == "other=hidden"),
            "{posture}: another launch's layer is readable inside: {report}"
        );
        assert!(
            layer_root.join("other-0-0/0/upper/secret").exists(),
            "{posture}: a live launch's layer was swept"
        );
    }
    drop(other_lock);
}
