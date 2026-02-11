// Copyright 2025 Schelling Point Labs Inc
//! Smoke tests for shim injection and basic functionality

use ci_skip_tracker::skip_in_ci_async;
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
            let requests = Arc::clone(&requests_for_handler);
            async move {
                requests.lock().await.push(request.clone());
                match request {
                    Request::Handshake(_) => Some(Response::Handshake(HandshakeResponse {
                        success: true,
                        error_message: None,
                    })),
                    Request::CommandStart(_) => None,
                    Request::CommandChunk(_) => None,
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
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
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
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
async fn shim_injection_smoke_with_socket() {
    // Skip in CI environments where shim injection may not work
    skip_in_ci_async!("shim injection not available in CI environment");

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");
    let _ = writeln!(
        io::stderr(),
        "[shim_injection_smoke_with_socket] socket_path={}",
        socket_path.display()
    );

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
        Err(_) => {
            let messages = server.get_requests().await;
            let _ = writeln!(
                io::stderr(),
                "[shim_injection_smoke_with_socket] timeout, received_requests={}",
                messages.len()
            );
            panic!("Test timed out");
        }
    }
}

/// Test that the shim stays dormant when disabled
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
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

/// Test that the shim tears down cleanly when the target exits immediately
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
async fn shim_teardown_clean_exit() {
    // Skip in CI environments where shim injection may not work
    skip_in_ci_async!("shim injection not available in CI environment");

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
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
async fn shim_teardown_underscore_exit() {
    // Skip in CI environments where shim injection may not work
    skip_in_ci_async!("shim injection not available in CI environment");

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
        .env("AH_CMDTRACE_ENABLED", "0")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_LOG")
        .output()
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
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
async fn shim_records_spawn_tree() {
    // Skip in CI environments where shim injection may not work
    skip_in_ci_async!("shim injection not available in CI environment");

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
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
async fn shim_stress_test_burst_subprocesses() {
    // Skip in CI environments where shim injection may not work
    skip_in_ci_async!("shim injection not available in CI environment");

    // Create a temporary directory for the socket
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let socket_path = temp_dir.path().join("test_socket");

    let result = tokio::time::timeout(TEST_TIMEOUT, async {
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

            // Verify we received a reasonable number of CommandStart messages.
            // The stress test currently launches 20 short-lived subprocesses.
            let expected_min = 20usize;
            let _ = writeln!(
                io::stderr(),
                "Received {} CommandStart messages",
                command_starts.len()
            );
            assert!(
                command_starts.len() >= expected_min,
                "Expected at least {expected_min} CommandStart messages, got {}",
                command_starts.len()
            );
        }
        Err(_) => panic!("Test timed out"),
    }
}

/// Test that the shim can capture processes launched by shells and interpreters
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    ignore
)]
#[tokio::test]
#[serial]
async fn shim_shell_and_interpreter_coverage() {
    // Skip in CI environments where shim injection may not work
    skip_in_ci_async!("shim injection not available in CI environment");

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
        let candidate = candidate.to_ascii_lowercase();
        if candidate == "sh"
            || candidate == "cmd.exe"
            || candidate == "cmd"
            || candidate == "powershell.exe"
            || candidate == "powershell"
            || candidate == "pwsh.exe"
            || candidate == "pwsh"
        {
            return true;
        }
        if candidate.rsplit('/').next() == Some("sh") {
            return true;
        }
        if candidate.rsplit('\\').next() == Some("cmd.exe")
            || candidate.rsplit('\\').next() == Some("powershell.exe")
            || candidate.rsplit('\\').next() == Some("pwsh.exe")
        {
            return true;
        }
        false
    }

    if matches_shell(executable) {
        return true;
    }

    args.iter().any(|arg| matches_shell(arg))
}
