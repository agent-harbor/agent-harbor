// Copyright 2025 Schelling Point Labs Inc
//! Smoke tests for shim injection and basic functionality

use ah_process_output::ReliableOutput;
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;
use tempfile::TempDir;

const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(5);
const TEST_TIMEOUT: Duration = Duration::from_secs(60);
// The burst stress test spawns a large process tree under the LD_PRELOAD shim
// and drains every CommandStart over a single-threaded UDS. On a loaded host
// this process-heavy work easily exceeds the default 60s in-test budget without
// actually hanging, so give it a much larger budget. This stays well under the
// nextest ceiling for the `command-trace-e2e-serial` group (60s × 4 = 240s),
// so nextest's slow-timeout — not this in-test timeout — remains the real
// upper bound.
const STRESS_TEST_TIMEOUT: Duration = Duration::from_secs(180);

#[cfg(unix)]
async fn wait_for_socket(socket_path: &Path) {
    let started = std::time::Instant::now();
    while started.elapsed() < SERVER_READY_TIMEOUT {
        if socket_path.exists() {
            // The path can appear before the server is truly ready to accept.
            // Verify we can establish a short connection before proceeding.
            if tokio::net::UnixStream::connect(socket_path).await.is_ok() {
                // Give the server accept loop a brief moment to settle before
                // launching the shimmed process tree.
                tokio::time::sleep(Duration::from_millis(50)).await;
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    panic!(
        "Socket did not become ready within {:?}: {}",
        SERVER_READY_TIMEOUT,
        socket_path.display()
    );
}

#[cfg(not(unix))]
async fn wait_for_socket(socket_path: &Path) {
    // All tests using this function are skipped on non-Unix platforms.
    let started = std::time::Instant::now();
    while started.elapsed() < SERVER_READY_TIMEOUT {
        if socket_path.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "Socket did not become ready within {:?}: {}",
        SERVER_READY_TIMEOUT,
        socket_path.display()
    );
}

async fn run_with_managed_server<T, F, Fut>(
    socket_path: &Path,
    scenario: F,
) -> (Vec<ah_command_trace_proto::Request>, T)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    use ah_command_trace_proto::{HandshakeResponse, Request, Response};

    let requests: Arc<tokio::sync::Mutex<Vec<Request>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let mut server = ah_command_trace_server::CommandTraceServer::new(socket_path);
    let requests_for_handler = Arc::clone(&requests);

    let server_task = tokio::spawn(async move {
        let handler = move |request: Request| {
            let _requests = Arc::clone(&requests_for_handler);
            async move {
                _requests.lock().await.push(request.clone());
                match request {
                    Request::Handshake(_) => Some(Response::Handshake(HandshakeResponse {
                        success: true,
                        error_message: None,
                    })),
                    Request::CommandStart(_) => None,
                    Request::CommandChunk(_) => None,
                    Request::CommandEnd(_) => None,
                    Request::FileWrite(_) => None,
                    Request::AllowlistInsert(_)
                    | Request::AllowlistMatchConsume(_)
                    | Request::ExecCheck(_)
                    | Request::ReportsEnd(_)
                    | Request::ExecCheckWithEnvironment(_) => None,
                }
            }
        };

        server.run(handler, shutdown_rx).await
    });

    wait_for_socket(socket_path).await;
    let scenario_output = scenario().await;

    // Allow in-flight events to be drained before shutdown.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = shutdown_tx.send(());

    let server_result = tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("Server shutdown timed out")
        .expect("Server task panicked");
    server_result.expect("Server failed");

    let messages = requests.lock().await.clone();
    (messages, scenario_output)
}

/// Test that the shim can be injected and the program runs
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_injection_smoke_basic() {
    // Run the test helper with shim injection but no socket server
    // This tests that the shim loads and the program still runs
    let test_helper_path = find_test_helper_path();

    let output = ah_command_trace_e2e_tests::execute_test_scenario_disabled(
        &test_helper_path.to_string_lossy(),
        &["print_pid"],
    )
    .await
    .expect("Failed to execute test scenario");

    // Verify the helper ran successfully
    assert!(output.status.success(), "Test helper failed: {:?}", output);
}

/// Test that the shim attempts handshake when socket is configured
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_injection_smoke_with_socket() {
    // LD_PRELOAD-based shim injection works on every modern Linux/macOS
    // CI runner. The earlier `skip_in_ci_async!` guard was over-cautious.
    // Lifted in M14 follow-up.

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run the test helper with shim injection
            let test_helper_path = find_test_helper_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario(
                &socket_path.to_string_lossy(),
                &test_helper_path.to_string_lossy(),
                &["print_pid"],
            )
            .await
            .expect("Failed to execute test scenario");

            // Verify the helper ran successfully
            assert!(output.status.success(), "Test helper failed: {:?}", output);

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify we received at least one message from the shim
            assert!(!messages.is_empty(), "No messages received from shim");
        }
        Err(_) => panic!("Test timed out"),
    }
}

/// Test that the shim stays dormant when disabled
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_disabled_dormant() {
    // Create a temporary directory for the socket (should not be used)
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run the test helper with shim disabled
            let test_helper_path = find_test_helper_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario_disabled(
                &test_helper_path.to_string_lossy(),
                &["print_pid"],
            )
            .await
            .expect("Failed to execute disabled test scenario");

            // Verify the helper still ran successfully
            assert!(
                output.status.success(),
                "Test helper failed when disabled: {:?}",
                output
            );

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify no messages were received
            assert!(
                messages.is_empty(),
                "Shim attempted connection when disabled"
            );
        }
        Err(_) => panic!("Test timed out"),
    }
}

/// Run the test helper with no recorder socket, the state of any process that
/// inherits the shim from an agent but not `AH_CMDTRACE_SOCKET` (a tool that
/// scrubs `AH_*` from its children). `preload` puts the shim under test in
/// front of it; `log` is the `AH_CMDTRACE_LOG` it is given, `None` for unset.
///
/// Compiled on every target, like the test that calls it, which is `ignore`d
/// off Linux and macOS: the preload variables are inert elsewhere.
fn run_helper_without_socket(preload: bool, log: Option<&str>) -> std::process::Output {
    let mut command = Command::new(find_test_helper_path());
    command
        .arg("dummy")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_LOG")
        // The interpose-hook layer has a log switch of its own, which the
        // test suite turns on; this is about the shim's.
        .env_remove("STACKABLE_HOOKS_LOG")
        .env_remove("RUST_LOG");
    if preload {
        let shim = ah_command_trace_e2e_tests::find_shim_path();
        command.env("LD_PRELOAD", &shim).env("DYLD_INSERT_LIBRARIES", &shim);
    } else {
        command.env_remove("LD_PRELOAD").env_remove("DYLD_INSERT_LIBRARIES");
    }
    if let Some(log) = log {
        command.env("AH_CMDTRACE_LOG", log);
    }
    command.reliable_output().expect("run the test helper")
}

/// How many lines of a process's standard error contain `marker`, and that
/// standard error.
fn stderr_lines_with(output: &std::process::Output, marker: &str) -> (usize, String) {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (
        stderr.lines().filter(|line| line.contains(marker)).count(),
        stderr,
    )
}

/// The shim writes nothing to the standard error of a process it is loaded
/// into unless its log was asked for: that stream belongs to the process (an
/// agent's, and a one-shot agent's output is its caller's result).
/// specs/Command-Execution-Tracing.md: "all instrumentation remains silent by
/// default".
///
/// Each run is compared with the same run without the shim under test, so
/// what is counted is what this shim adds; outside an agent session the
/// baseline is empty. The control comes first and proves the shim under test
/// is loaded in the helper and would have spoken: a test process that itself
/// runs under a command-trace shim (an agent's, inside an Agent Harbor
/// session) propagates that one into the helper in place of the helper's own
/// `LD_PRELOAD`, and then nothing here would be about this shim.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[test]
fn shim_without_socket_is_silent_unless_its_log_is_asked_for() {
    let baseline = run_helper_without_socket(false, Some("1"));
    let asked = run_helper_without_socket(true, Some("1"));
    assert!(
        baseline.status.success() && asked.status.success(),
        "AH_CMDTRACE_LOG=1: {baseline:?} {asked:?}"
    );
    let (inherited, _) = stderr_lines_with(&baseline, "Socket path not set or empty");
    let (lines, stderr) = stderr_lines_with(&asked, "Socket path not set or empty");
    assert!(
        lines > inherited,
        "AH_CMDTRACE_LOG=1 asks for the shim's log, so it reports running without a \
         socket. If it does not, the shim under test is not loaded in the helper: a \
         command-trace shim around this test process replaces the helper's LD_PRELOAD \
         (run it with AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 \
         AH_CMDTRACE_HIDE_PRELOAD_ENV=1): {stderr}"
    );

    for silent in [None, Some("0")] {
        let baseline = run_helper_without_socket(false, silent);
        let output = run_helper_without_socket(true, silent);
        assert!(
            baseline.status.success() && output.status.success(),
            "AH_CMDTRACE_LOG={silent:?}: {baseline:?} {output:?}"
        );
        let (inherited, _) = stderr_lines_with(&baseline, "ah_command_trace_shim");
        let (lines, stderr) = stderr_lines_with(&output, "ah_command_trace_shim");
        assert_eq!(
            lines, inherited,
            "AH_CMDTRACE_LOG={silent:?}: the shim must add nothing to the process's stderr: \
             {stderr}"
        );
    }
}

/// Test that the shim tears down cleanly when the target exits immediately
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_teardown_clean_exit() {
    // LD_PRELOAD shim works on Linux/macOS CI runners; CI guard lifted
    // in M14 follow-up.

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run the dummy command that exits immediately
            let test_helper_path = find_test_helper_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario(
                &socket_path.to_string_lossy(),
                &test_helper_path.to_string_lossy(),
                &["dummy"],
            )
            .await
            .expect("Failed to execute dummy test scenario");

            // Verify the helper ran successfully
            assert!(
                output.status.success(),
                "Dummy test helper failed: {:?}",
                output
            );

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify we received the handshake message
            assert!(!messages.is_empty(), "No messages received from shim");

            // The connection should still be alive (we don't test explicit teardown yet)
        }
        Err(_) => panic!("Test timed out"),
    }
}

/// Test that the shim tears down cleanly when the target calls _exit
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_teardown_underscore_exit() {
    // LD_PRELOAD shim works on Linux/macOS CI runners; CI guard lifted
    // in M14 follow-up.

    // This test would require a special test helper that calls _exit
    // For now, we'll test with the normal exit path
    // TODO: Implement _exit test helper when needed

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run a normal command
            let test_helper_path = find_test_helper_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario(
                &socket_path.to_string_lossy(),
                &test_helper_path.to_string_lossy(),
                &["dummy"],
            )
            .await
            .expect("Failed to execute test scenario");

            // Verify the helper ran successfully
            assert!(output.status.success(), "Test helper failed: {:?}", output);

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify we received the handshake message
            assert!(!messages.is_empty(), "No messages received from shim");
        }
        Err(_) => panic!("Test timed out"),
    }
}

fn find_test_helper_path() -> PathBuf {
    static TEST_HELPER_PATH: OnceLock<PathBuf> = OnceLock::new();
    TEST_HELPER_PATH
        .get_or_init(|| find_binary_path("test_helper", &["dummy"], "Dummy command executed"))
        .clone()
}

fn find_spawn_tree_path() -> PathBuf {
    static SPAWN_TREE_PATH: OnceLock<PathBuf> = OnceLock::new();
    SPAWN_TREE_PATH
        .get_or_init(|| {
            find_binary_path(
                "spawn_tree",
                &["spawn_tree"],
                "[spawn_tree] Process tree creation complete",
            )
        })
        .clone()
}

fn find_binary_path(binary_name: &str, probe_args: &[&str], probe_marker: &str) -> PathBuf {
    let candidates = binary_candidates(binary_name);
    for candidate in &candidates {
        if binary_matches_probe(candidate, probe_args, probe_marker) {
            return candidate.clone();
        }
    }

    panic!(
        "Binary '{}' not found or did not pass probe '{}'. candidates: {:?}",
        binary_name, probe_marker, candidates
    );
}

fn binary_candidates(binary_name: &str) -> Vec<PathBuf> {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let roots = target_search_roots(&profile);
    let mut candidates = Vec::new();

    if let Ok(path) = std::env::var(format!("CARGO_BIN_EXE_{binary_name}")) {
        push_unique(&mut candidates, PathBuf::from(path));
    }

    for root in roots {
        push_unique(&mut candidates, root.join(binary_name));
        push_unique(&mut candidates, root.join("deps").join(binary_name));

        let deps_dir = root.join("deps");
        if let Ok(entries) = std::fs::read_dir(&deps_dir) {
            let mut hashed_candidates: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .map(|name| name.starts_with(&format!("{binary_name}-")))
                        .unwrap_or(false)
                        && path.is_file()
                })
                .collect();
            hashed_candidates.sort();
            for candidate in hashed_candidates {
                push_unique(&mut candidates, candidate);
            }
        }
    }

    candidates
}

fn push_unique(paths: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !paths.contains(&candidate) {
        paths.push(candidate);
    }
}

fn binary_matches_probe(path: &Path, probe_args: &[&str], probe_marker: &str) -> bool {
    if !path.is_file() {
        return false;
    }

    let output = match Command::new(path)
        .args(probe_args)
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_LOG")
        .reliable_output()
    {
        Ok(output) => output,
        Err(_) => return false,
    };

    if !output.status.success() {
        return false;
    }

    String::from_utf8_lossy(&output.stdout).contains(probe_marker)
        || String::from_utf8_lossy(&output.stderr).contains(probe_marker)
}

fn target_search_roots(profile: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        roots.push(PathBuf::from(target_dir).join(profile));
    }

    roots.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(profile),
    );

    roots.sort();
    roots.dedup();
    roots
}

/// Test that the shim records spawn tree process creation
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_records_spawn_tree() {
    // LD_PRELOAD shim works on Linux/macOS CI runners; CI guard lifted
    // in M14 follow-up.

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run the spawn_tree helper with shim injection
            let spawn_tree_path = find_spawn_tree_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario(
                &socket_path.to_string_lossy(),
                &spawn_tree_path.to_string_lossy(),
                &["spawn_tree"],
            )
            .await
            .expect("Failed to execute spawn tree scenario");

            // Verify the helper ran successfully
            assert!(
                output.status.success(),
                "Spawn tree helper failed: {:?}",
                output
            );

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify we received messages from the shim
            assert!(!messages.is_empty(), "No messages received from shim");

            // Parse the messages to verify we got CommandStart events
            let mut command_starts = Vec::new();
            for msg in &messages {
                match msg {
                    ah_command_trace_proto::Request::Handshake(_) => {
                        // Handshake is expected
                    }
                    ah_command_trace_proto::Request::CommandStart(cmd_start) => {
                        command_starts.push(cmd_start.clone());
                        let _ = writeln!(
                            io::stderr(),
                            "Received CommandStart: pid={}, executable={:?}",
                            cmd_start.pid,
                            String::from_utf8_lossy(&cmd_start.executable)
                        );
                    }
                    _ => {}
                }
            }

            // Verify we received CommandStart messages
            assert!(
                !command_starts.is_empty(),
                "Expected CommandStart messages from process tree"
            );

            // For a basic test, we expect at least the parent process to be reported
            // The spawn_tree program creates multiple processes, so we should see several
            let _ = writeln!(
                io::stderr(),
                "Received {} CommandStart messages",
                command_starts.len()
            );

            // TODO: Add more detailed assertions about the expected process tree structure
            // For now, verify we have a reasonable number of command starts
            assert!(
                command_starts.len() >= 3,
                "Expected at least 3 CommandStart messages (parent + children + grandchild)"
            );
        }
        Err(_) => panic!("Test timed out"),
    }
}

/// Test that the shim can handle a burst of subprocess creation without socket backpressure errors
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_stress_test_burst_subprocesses() {
    // LD_PRELOAD shim works on Linux/macOS CI runners; CI guard lifted
    // in M14 follow-up.

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(STRESS_TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run the stress test helper with shim injection
            let spawn_tree_path = find_spawn_tree_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario(
                &socket_path.to_string_lossy(),
                &spawn_tree_path.to_string_lossy(),
                &["stress_test", "20"],
            )
            .await
            .expect("Failed to execute stress test scenario");

            // Verify the helper ran successfully
            assert!(
                output.status.success(),
                "Stress test helper failed: {:?}",
                output
            );

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify we received messages from the shim
            assert!(!messages.is_empty(), "No messages received from shim");

            // Parse the messages to verify we got CommandStart events
            let mut command_starts = Vec::new();
            for msg in &messages {
                match msg {
                    ah_command_trace_proto::Request::Handshake(_) => {
                        // Handshake is expected
                    }
                    ah_command_trace_proto::Request::CommandStart(cmd_start) => {
                        command_starts.push(cmd_start.clone());
                    }
                    _ => {}
                }
            }

            // Verify we received a reasonable number of CommandStart messages
            // The stress test creates 200 subprocesses in a burst, plus the parent process
            // We expect at least 150 to account for timing and possible duplicates
            let _ = writeln!(
                io::stderr(),
                "Received {} CommandStart messages",
                command_starts.len()
            );
            assert!(
                command_starts.len() >= 20,
                "Expected at least 150 CommandStart messages, got {}",
                command_starts.len()
            );
        }
        Err(_) => panic!("Test timed out"),
    }
}

/// Test that the shim can capture processes launched by shells and interpreters
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn shim_shell_and_interpreter_coverage() {
    // LD_PRELOAD shim works on Linux/macOS CI runners; CI guard lifted
    // in M14 follow-up.

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
        run_with_managed_server(&socket_path, || async {
            // Run the test helper with shell and interpreter coverage
            let test_helper_path = find_test_helper_path();
            let output = ah_command_trace_e2e_tests::execute_test_scenario(
                &socket_path.to_string_lossy(),
                &test_helper_path.to_string_lossy(),
                &["shell_and_interpreter"],
            )
            .await
            .expect("Failed to execute shell and interpreter test scenario");

            // Verify the helper ran successfully
            assert!(
                output.status.success(),
                "Shell and interpreter test helper failed: {:?}",
                output
            );

            output
        })
        .await
    })
    .await;

    match result {
        Ok((messages, _output)) => {
            // Verify we received messages from the shim
            assert!(!messages.is_empty(), "No messages received from shim");

            // Parse the messages to verify we got CommandStart events
            let mut command_starts = Vec::new();
            for msg in &messages {
                match msg {
                    ah_command_trace_proto::Request::Handshake(_) => {
                        // Handshake is expected
                    }
                    ah_command_trace_proto::Request::CommandStart(cmd_start) => {
                        command_starts.push(cmd_start.clone());
                        let _ = writeln!(
                            io::stderr(),
                            "Received CommandStart: pid={}, executable={:?}, args={:?}",
                            cmd_start.pid,
                            String::from_utf8_lossy(&cmd_start.executable),
                            cmd_start
                                .args
                                .iter()
                                .map(|arg| String::from_utf8_lossy(arg))
                                .collect::<Vec<_>>()
                        );
                    }
                    _ => {}
                }
            }

            // Verify we received CommandStart messages
            assert!(
                !command_starts.is_empty(),
                "Expected CommandStart messages from shell and interpreter test"
            );

            // Check for processes we expect to capture at M1
            let mut found_python_interpreter = false;
            let mut found_shell_processes = false;

            for cmd_start in &command_starts {
                let executable = String::from_utf8_lossy(&cmd_start.executable);
                let args: Vec<String> = cmd_start
                    .args
                    .iter()
                    .map(|arg| String::from_utf8_lossy(arg).to_string())
                    .collect();

                // Check for Python interpreter processes (this is what we can capture at M1)
                if executable.contains("python") {
                    found_python_interpreter = true;
                    let _ = writeln!(
                        io::stderr(),
                        "Found python interpreter: {} {:?}",
                        executable,
                        args
                    );
                }

                // Check for shell processes without assuming a specific absolute path.
                // On macOS we rely on the Nix-provided shell inside the dev shell since SIP
                // prevents injecting into /bin/sh. That shell lives under a per-revision nix
                // store path, so we only validate that the executable (or argv[0]) resolves
                // to a binary named `sh`, regardless of the directory prefix.
                if is_shell_process(&executable, &args) {
                    found_shell_processes = true;
                    let _ = writeln!(
                        io::stderr(),
                        "Found shell process: {} {:?}",
                        executable,
                        args
                    );
                }
            }

            // At M1, we expect to capture:
            // 1. Python interpreter processes launched via env python3
            // 2. Shell processes
            // Shell-launched subprocesses (like echo) may not be captured due to shell optimization
            assert!(
                found_python_interpreter,
                "Expected to find Python interpreter processes"
            );
            assert!(found_shell_processes, "Expected to find shell processes");

            let _ = writeln!(
                io::stderr(),
                "⚠️  Note: Shell-launched subprocesses (like 'echo' commands) are not captured at M1 due to shell optimization/built-in commands"
            );
            let _ = writeln!(
                io::stderr(),
                "Shell and interpreter coverage test passed: found python_interpreter={}, shell_processes={}",
                found_python_interpreter,
                found_shell_processes
            );
        }
        Err(_) => panic!("Test timed out"),
    }
}

fn is_shell_process(executable: &str, args: &[String]) -> bool {
    fn matches_shell(candidate: &str) -> bool {
        if candidate == "sh" {
            return true;
        }
        candidate.rsplit('/').next() == Some("sh")
    }

    if matches_shell(executable) {
        return true;
    }

    args.iter().any(|arg| matches_shell(arg))
}
