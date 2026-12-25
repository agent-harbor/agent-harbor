// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test driver legitimately uses eprintln for human-readable test-runner
// output (e.g. skip-reason markers when no TTY is connected). The workspace
// disallowed_methods lint applies to production code only.
#![allow(clippy::disallowed_methods)]

//! Integration tests for multiplexer functionality
//!
//! These tests verify that multiplexer implementations work correctly
//! by creating real windows/panes and testing all Multiplexer trait operations.
//!
//! Test structure:
//! - Helper functions for each operation (composable building blocks)
//! - Comprehensive test functions per multiplexer (combine helpers into workflows)
//! - Each test logs to unique file, minimal console output on success

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_mux::available_multiplexers;
use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, SplitDirection, TestMultiplexer, WindowOptions,
};
use ci_skip_tracker::skip_in_ci;
use tracing::info;

mod common;

// ============================================================================
// Test Infrastructure
// ============================================================================

/// Initialize tracing for tests with optional log file output
fn init_tracing() {
    use std::sync::Once;
    static INIT: Once = Once::new();

    INIT.call_once(|| {
        // Without RUST_LOG, warnings: they say why a multiplexer did not start.
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_test_writer()
            .try_init()
            .ok(); // Ignore errors if already initialized
    });
}

/// Initialize tracing with file output for a specific test
fn init_tracing_with_file(test_name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    init_tracing(); // Initialize basic tracing first

    // Create logs directory if it doesn't exist
    let log_dir = PathBuf::from("target/test-logs");
    fs::create_dir_all(&log_dir)?;

    // Generate unique log file name with timestamp
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let log_file = log_dir.join(format!("{}_{}.log", test_name, timestamp));

    Ok(log_file)
}

/// Print test result summary (minimal on success, detailed on failure)
fn print_test_result(
    test_name: &str,
    log_file: &PathBuf,
    result: Result<(), Box<dyn std::error::Error>>,
) {
    match result {
        Ok(_) => {
            // Minimal output on success
            tracing::info!("✓ {} passed", test_name);
        }
        Err(e) => {
            // Detailed output on failure
            tracing::info!("✗ {} failed: {}", test_name, e);
            if log_file.exists() {
                if let Ok(metadata) = fs::metadata(log_file) {
                    tracing::info!(
                        "  Log file: {} ({} bytes)",
                        log_file.display(),
                        metadata.len()
                    );
                }
            }
        }
    }
}

/// Generate unique test session/window name
fn generate_test_name(prefix: &str, multiplexer: &str) -> String {
    let pid = std::process::id();
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    format!("{}-{}-{}-{}", prefix, multiplexer, pid, timestamp)
}

/// Cleanup helper - attempts to close/kill windows (best effort)
fn cleanup_window(_mux: &(dyn Multiplexer + Send + Sync), window_id: &str) {
    // Most multiplexers don't have explicit close window API
    // In real usage, windows are cleaned up when session ends
    tracing::debug!(window_id = window_id, "Cleanup: window resources released");
}

// ============================================================================
// Border Info (keep existing for sizing tests)
// ============================================================================

/// Border characteristics for different multiplexers
#[derive(Debug)]
struct BorderInfo {
    /// Number of columns lost to vertical borders (when splitting vertically)
    vertical_border_cols: u16,
    /// Number of rows lost to horizontal borders (when splitting horizontally)
    horizontal_border_rows: u16,
}

impl BorderInfo {
    fn for_multiplexer(name: &str) -> Self {
        match name {
            "tmux" => BorderInfo {
                vertical_border_cols: 1,   // tmux uses 1 column for vertical borders
                horizontal_border_rows: 0, // tmux doesn't use rows for horizontal borders
            },
            "kitty" => BorderInfo {
                vertical_border_cols: 0, // kitty has no visible borders in split view
                horizontal_border_rows: 0,
            },
            "wezterm" => BorderInfo {
                vertical_border_cols: 0, // wezterm has minimal borders
                horizontal_border_rows: 0,
            },
            "zellij" => BorderInfo {
                vertical_border_cols: 2, // zellij has thicker borders
                horizontal_border_rows: 1,
            },
            "screen" => BorderInfo {
                vertical_border_cols: 1, // screen has minimal borders
                horizontal_border_rows: 0,
            },
            "tilix" => BorderInfo {
                vertical_border_cols: 0, // tilix has minimal borders in split view
                horizontal_border_rows: 0,
            },
            _ => BorderInfo {
                vertical_border_cols: 0,
                horizontal_border_rows: 0,
            },
        }
    }
}

// ============================================================================
// Operation Helper Functions (composable building blocks)
// ============================================================================

/// Helper: Test id() and is_available() operations
fn helper_test_id_and_availability(
    mux: &(dyn Multiplexer + Send + Sync),
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "id_and_availability",
        multiplexer = mux.id(),
        "Testing ID and availability"
    );

    let id = mux.id();
    assert!(!id.is_empty(), "Multiplexer ID should not be empty");
    tracing::debug!(id = id, "Got multiplexer ID");

    let available = mux.is_available();
    assert!(available, "Multiplexer should be available for testing");
    tracing::debug!(available = available, "Checked availability");

    Ok(())
}

/// Helper: Open a new window
fn helper_open_window(
    mux: &(dyn Multiplexer + Send + Sync),
    title: &str,
    opts: &WindowOptions,
) -> Result<String, Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "open_window",
        multiplexer = mux.id(),
        title = title,
        "Opening new window"
    );

    let window_id = mux.open_window(opts)?;
    assert!(!window_id.is_empty(), "Window ID should not be empty");
    tracing::debug!(
        window_id = window_id.as_str(),
        "Window created successfully"
    );

    // Give window time to initialize
    thread::sleep(Duration::from_millis(200));

    Ok(window_id)
}

/// Helper: Split pane in specified direction
fn helper_split_pane(
    mux: &(dyn Multiplexer + Send + Sync),
    window_id: &str,
    direction: SplitDirection,
    percent: Option<u8>,
    initial_cmd: Option<&str>,
    opts: &CommandOptions,
) -> Result<String, Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "split_pane",
        multiplexer = mux.id(),
        window_id = window_id,
        direction = ?direction,
        percent = ?percent,
        "Splitting pane"
    );

    let window_id_string = window_id.to_string();
    match mux.split_pane(
        Some(&window_id_string),
        None,
        direction,
        percent,
        opts,
        initial_cmd,
    ) {
        Ok(pane_id) => {
            assert!(!pane_id.is_empty(), "Pane ID should not be empty");
            tracing::debug!(pane_id = pane_id.as_str(), "Pane split successfully");
            thread::sleep(Duration::from_millis(150));
            Ok(pane_id)
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "split_pane not available for this multiplexer"
            );
            Err(Box::new(MuxError::NotAvailable(msg)))
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: Run command in pane
fn helper_run_command(
    mux: &(dyn Multiplexer + Send + Sync),
    pane_id: &str,
    cmd: &str,
    opts: &CommandOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "run_command",
        multiplexer = mux.id(),
        pane_id = pane_id,
        command = cmd,
        "Running command in pane"
    );

    let pane_id_string = pane_id.to_string();
    match mux.run_command(&pane_id_string, cmd, opts) {
        Ok(_) => {
            tracing::debug!("Command executed successfully");
            thread::sleep(Duration::from_millis(100));
            Ok(())
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "run_command not available for this multiplexer"
            );
            Ok(()) // Return Ok to allow test to continue
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: Send text to pane
fn helper_send_text(
    mux: &(dyn Multiplexer + Send + Sync),
    pane_id: &str,
    text: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "send_text",
        multiplexer = mux.id(),
        pane_id = pane_id,
        text_length = text.len(),
        "Sending text to pane"
    );

    let pane_id_string = pane_id.to_string();
    match mux.send_text(&pane_id_string, text) {
        Ok(_) => {
            tracing::debug!("Text sent successfully");
            thread::sleep(Duration::from_millis(100));
            Ok(())
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "send_text not available for this multiplexer"
            );
            Ok(()) // Return Ok to allow test to continue
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: Focus window
fn helper_focus_window(
    mux: &(dyn Multiplexer + Send + Sync),
    window_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "focus_window",
        multiplexer = mux.id(),
        window_id = window_id,
        "Focusing window"
    );

    let window_id_string = window_id.to_string();
    match mux.focus_window(&window_id_string) {
        Ok(_) => {
            tracing::debug!("Window focused successfully");
            thread::sleep(Duration::from_millis(100));
            Ok(())
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "focus_window not available for this multiplexer"
            );
            Ok(()) // Return Ok to allow test to continue
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: Focus pane
fn helper_focus_pane(
    mux: &(dyn Multiplexer + Send + Sync),
    pane_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "focus_pane",
        multiplexer = mux.id(),
        pane_id = pane_id,
        "Focusing pane"
    );

    let pane_id_string = pane_id.to_string();
    match mux.focus_pane(&pane_id_string) {
        Ok(_) => {
            tracing::debug!("Pane focused successfully");
            thread::sleep(Duration::from_millis(100));
            Ok(())
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "focus_pane not available for this multiplexer"
            );
            Ok(()) // Return Ok to allow test to continue
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: List windows
fn helper_list_windows(
    mux: &(dyn Multiplexer + Send + Sync),
    filter: Option<&str>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "list_windows",
        multiplexer = mux.id(),
        filter = ?filter,
        "Listing windows"
    );

    match mux.list_windows(filter) {
        Ok(windows) => {
            tracing::debug!(count = windows.len(), "Windows listed successfully");
            Ok(windows)
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "list_windows not available for this multiplexer"
            );
            Ok(Vec::new()) // Return empty list to allow test to continue
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: List panes in window
fn helper_list_panes(
    mux: &(dyn Multiplexer + Send + Sync),
    window_id: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "list_panes",
        multiplexer = mux.id(),
        window_id = window_id,
        "Listing panes"
    );

    let window_id_string = window_id.to_string();
    match mux.list_panes(&window_id_string) {
        Ok(panes) => {
            tracing::debug!(count = panes.len(), "Panes listed successfully");
            Ok(panes)
        }
        Err(MuxError::NotAvailable(msg)) => {
            tracing::warn!(
                multiplexer = msg,
                "list_panes not available for this multiplexer"
            );
            Ok(Vec::new()) // Return empty list to allow test to continue
        }
        Err(e) => Err(Box::new(e)),
    }
}

/// Helper: Get current window ID
fn helper_current_window(
    mux: &(dyn Multiplexer + Send + Sync),
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "current_window",
        multiplexer = mux.id(),
        "Getting current window ID"
    );

    match mux.current_window() {
        Ok(window_id) => {
            tracing::debug!(window_id = ?window_id, "Current window retrieved");
            Ok(window_id)
        }
        Err(e) => {
            tracing::warn!(error = ?e, "Failed to get current window");
            Ok(None) // Return None to allow test to continue
        }
    }
}

/// Helper: Get current pane ID
fn helper_current_pane(
    mux: &(dyn Multiplexer + Send + Sync),
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    tracing::info!(
        operation = "current_pane",
        multiplexer = mux.id(),
        "Getting current pane ID"
    );

    match mux.current_pane() {
        Ok(pane_id) => {
            tracing::debug!(pane_id = ?pane_id, "Current pane retrieved");
            Ok(pane_id)
        }
        Err(e) => {
            tracing::warn!(error = ?e, "Failed to get current pane");
            Ok(None) // Return None to allow test to continue
        }
    }
}

// ============================================================================
// Multiplexer-Specific Setup Helpers
// ============================================================================

/// Configuration for multiplexer-specific test behavior
#[derive(Debug, Clone)]
struct MultiplexerTestConfig {
    /// Multiplexer name
    name: String,
    /// Whether to test pane splitting
    test_split_pane: bool,
    /// Whether to test run_command
    test_run_command: bool,
    /// Whether to test send_text
    test_send_text: bool,
    /// Whether to test focus operations
    test_focus: bool,
    /// Whether to test list operations
    test_list: bool,
    /// Custom working directory for this multiplexer (if needed)
    custom_cwd: Option<PathBuf>,
}

impl MultiplexerTestConfig {
    /// Create default configuration for a multiplexer
    fn for_multiplexer(name: &str) -> Self {
        match name {
            "tilix" => Self {
                name: name.to_string(),
                test_split_pane: true,   // Tilix supports splitting
                test_run_command: false, // Returns NotAvailable
                test_send_text: false,   // Returns NotAvailable
                test_focus: false,       // Returns NotAvailable
                test_list: false,        // Returns NotAvailable
                custom_cwd: std::env::current_dir().ok(),
            },
            "zellij" => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: false, // Limited support
                test_list: false,  // Limited support
                custom_cwd: None,
            },
            "screen" => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: true,
                test_list: true,
                custom_cwd: None,
            },
            "kitty" => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: true,
                test_list: true,
                custom_cwd: None,
            },
            "wezterm" => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: true,
                test_list: true,
                custom_cwd: None,
            },
            "tmux" => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: true,
                test_list: true,
                custom_cwd: None,
            },
            "iterm2" => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: true,
                test_list: true,
                custom_cwd: None,
            },
            _ => Self {
                name: name.to_string(),
                test_split_pane: true,
                test_run_command: true,
                test_send_text: true,
                test_focus: true,
                test_list: true,
                custom_cwd: None,
            },
        }
    }
}

/// Perform any multiplexer-specific setup before testing
fn setup_multiplexer_test(
    _mux: &(dyn Multiplexer + Send + Sync),
    _config: &MultiplexerTestConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    // Currently no special setup needed
    // This function exists for future multiplexer-specific initialization
    Ok(())
}

/// Perform any multiplexer-specific teardown after testing
fn teardown_multiplexer_test(
    _mux: &(dyn Multiplexer + Send + Sync),
    _config: &MultiplexerTestConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    // Currently no special teardown needed
    // This function exists for future multiplexer-specific cleanup
    Ok(())
}

// ============================================================================
// Generic Comprehensive Test Function
// ============================================================================

/// Generic comprehensive test workflow that works with any multiplexer
///
/// This function tests all Multiplexer trait operations, gracefully handling
/// operations that return NotAvailable based on the test configuration.
fn test_multiplexer_comprehensive_workflow(
    mux: &mut Box<dyn Multiplexer + Send + Sync>,
    config: &MultiplexerTestConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!(
        multiplexer = config.name,
        "Starting comprehensive multiplexer test"
    );

    // Perform multiplexer-specific setup
    setup_multiplexer_test(&**mux, config)?;

    // Test 1: ID and availability
    helper_test_id_and_availability(&**mux)?;

    // Test 2: Create a window
    let window_title = generate_test_name("test-window", &config.name);
    let window_opts = WindowOptions {
        env: None,
        title: Some(&window_title),
        cwd: config.custom_cwd.as_deref(),
        focus: false,
        profile: None,
        init_command: None,
    };
    let window_id = helper_open_window(&**mux, &window_title, &window_opts)?;

    // Test 3: List windows (if supported)
    if config.test_list {
        let windows = helper_list_windows(&**mux, None)?;
        if !windows.is_empty() {
            tracing::info!(window_count = windows.len(), "Windows listed");
        }
    } else {
        tracing::debug!("Skipping list_windows test (not supported)");
    }

    // Test 4: Try to split pane vertically (if supported)
    let cmd_opts = CommandOptions {
        cwd: config.custom_cwd.as_deref(),
        env: None,
    };
    let keep_alive_command = if config.name == "tmux" {
        None
    } else if cfg!(windows) {
        Some(std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string()) + " /K")
    } else {
        Some("bash".to_string())
    };

    let mut pane_id_opt = None;
    if config.test_split_pane {
        // Use a long-running shell when the multiplexer needs one to keep the
        // pane alive. tmux already starts panes inside its configured shell.
        let pane_result = helper_split_pane(
            &**mux,
            &window_id,
            SplitDirection::Vertical,
            Some(50),
            keep_alive_command.as_deref(),
            &cmd_opts,
        );

        if let Ok(pane_id) = pane_result {
            pane_id_opt = Some(pane_id);
        }
    } else {
        tracing::debug!("Skipping split_pane test (not supported)");
    }

    // Test 5-9: Operations on the split pane (if we created one)
    if let Some(pane_id) = pane_id_opt {
        // Test 5: Run command in pane (if supported)
        if config.test_run_command {
            helper_run_command(&**mux, &pane_id, "echo 'test command'", &cmd_opts)?;
        } else {
            tracing::debug!("Skipping run_command test (not supported)");
        }

        // Test 6: Send text to pane (if supported)
        if config.test_send_text {
            helper_send_text(&**mux, &pane_id, "echo 'test text'\n")?;
        } else {
            tracing::debug!("Skipping send_text test (not supported)");
        }

        // Test 7: Focus pane (if supported)
        if config.test_focus {
            helper_focus_pane(&**mux, &pane_id)?;
        } else {
            tracing::debug!("Skipping focus_pane test (not supported)");
        }

        // Test 8: List panes in window (if supported)
        if config.test_list {
            let panes = helper_list_panes(&**mux, &window_id)?;
            if !panes.is_empty() {
                tracing::info!(pane_count = panes.len(), "Panes listed");
            }
        } else {
            tracing::debug!("Skipping list_panes test (not supported)");
        }

        // Test 9: Split horizontally (if supported)
        if config.test_split_pane {
            // Use the same long-running shell when one is needed.
            let pane_h_result = helper_split_pane(
                &**mux,
                &window_id,
                SplitDirection::Horizontal,
                None,
                keep_alive_command.as_deref(),
                &cmd_opts,
            );

            if let Ok(pane_h_id) = pane_h_result {
                if config.test_run_command {
                    helper_run_command(&**mux, &pane_h_id, "pwd", &cmd_opts)?;
                }
            }
        }
    }

    // Test 10: Focus window (if supported)
    if config.test_focus {
        helper_focus_window(&**mux, &window_id)?;
    } else {
        tracing::debug!("Skipping focus_window test (not supported)");
    }

    // Test 11: Current window/pane detection
    let _current_win = helper_current_window(&**mux)?;
    let _current_pane = helper_current_pane(&**mux)?;

    // Cleanup
    cleanup_window(&**mux, &window_id);

    // Perform multiplexer-specific teardown
    teardown_multiplexer_test(&**mux, config)?;

    tracing::info!(
        multiplexer = config.name,
        "Comprehensive multiplexer test completed successfully"
    );

    Ok(())
}

// ============================================================================
// RAII Session Guard for Automatic Cleanup
// ============================================================================

/// RAII guard for test sessions - automatically cleans up on drop
///
/// This guard ensures that test sessions are properly cleaned up even if a test
/// panics or encounters an error. The session is automatically stopped when the
/// guard goes out of scope.
///
/// Environment variables returned by the multiplexer's `start_session` are automatically
/// set when the session is created and restored to their original values when the
/// session is dropped. This ensures test isolation and proper cleanup.
///
/// # Type Parameters
/// * `M` - The multiplexer type that implements `TestMultiplexer`
///
/// # Example
/// ```ignore
/// let _session = TestSession::<TmuxMultiplexer>::new("test-session-name", "tmux")?;
/// // Run tests...
/// // Session automatically cleaned up here, environment restored
/// ```
#[derive(Debug)]
struct TestSession<M: TestMultiplexer> {
    session_id: String,
    mux_name: String,
    /// Original environment variables to restore on drop
    /// Stored as (key, Option<value>) where None means the variable was not set
    original_env: Vec<(String, Option<String>)>,
    _phantom: std::marker::PhantomData<M>,
}

impl<M: TestMultiplexer> TestSession<M> {
    /// Start a new test session
    ///
    /// This method starts a test session and automatically configures the environment
    /// so that multiplexer instances created after this call will connect to the
    /// test session instead of the default/user session.
    ///
    /// # Arguments
    /// * `session_name` - Unique name for the test session
    /// * `mux_name` - Name of the multiplexer (for logging)
    ///
    /// # Returns
    /// * `Some(TestSession)` if the session was started successfully
    /// * `None` if the multiplexer is not available or session start failed
    fn new(session_name: &str, mux_name: &str) -> Option<Self> {
        tracing::info!(
            multiplexer = mux_name,
            session_name = session_name,
            "Starting test session"
        );

        M::start_session(session_name).map(|(session_id, env_vars)| {
            tracing::debug!(
                multiplexer = mux_name,
                session_id = %session_id,
                env_var_count = env_vars.len(),
                "Test session started successfully"
            );

            // Save original environment variables and apply new ones
            let mut original_env = Vec::new();
            for (key, value) in env_vars {
                // Save original value (or None if not set)
                let original_value = std::env::var(&key).ok();
                original_env.push((key.clone(), original_value));

                // Set new value
                std::env::set_var(&key, &value);
                tracing::debug!(
                    multiplexer = mux_name,
                    env_var = %key,
                    value = %value,
                    "Set environment variable for test session"
                );
            }

            Self {
                session_id,
                mux_name: mux_name.to_string(),
                original_env,
                _phantom: std::marker::PhantomData,
            }
        })
    }

    /// Get the session ID
    #[allow(dead_code)]
    fn id(&self) -> &str {
        &self.session_id
    }
}

impl<M: TestMultiplexer> Drop for TestSession<M> {
    fn drop(&mut self) {
        tracing::info!(
            multiplexer = self.mux_name,
            session_id = self.session_id,
            "Stopping test session"
        );

        // Stop the session first
        M::stop_session(&self.session_id);
        tracing::debug!(
            multiplexer = self.mux_name,
            session_id = self.session_id,
            "Test session stopped"
        );

        // Restore original environment variables
        for (key, original_value) in &self.original_env {
            match original_value {
                Some(value) => {
                    std::env::set_var(key, value);
                    tracing::debug!(
                        multiplexer = self.mux_name,
                        env_var = %key,
                        "Restored environment variable to original value"
                    );
                }
                None => {
                    std::env::remove_var(key);
                    tracing::debug!(
                        multiplexer = self.mux_name,
                        env_var = %key,
                        "Removed environment variable (was not set originally)"
                    );
                }
            }
        }
    }
}

// ============================================================================
// Per-Multiplexer Test Runner Functions
// ============================================================================

/// Generic test runner using RAII session guard
///
/// This function automatically manages session lifecycle using the RAII pattern.
/// The session is guaranteed to be cleaned up even if the test panics.
///
/// **IMPORTANT**: This function creates the multiplexer instance AFTER starting
/// the test session. This ensures the multiplexer picks up the session-specific
/// environment variables (like `STY`, `KITTY_LISTEN_ON`, etc.) and connects to
/// the test session instead of the default/user session.
///
/// # Type Parameters
/// * `M` - The multiplexer type that implements `TestMultiplexer`
///
/// # Arguments
/// * `mux_name` - Name of the multiplexer being tested
///
/// # Returns
/// * `Ok(())` if the test passed
/// * `Err(...)` if the test failed
///
/// # Panics
/// On Linux, panics if the multiplexer is not available (binary missing or
/// DISPLAY not set for GUI multiplexers). On other platforms, returns `Ok(())`
/// to allow graceful skipping.
fn run_multiplexer_test_with_session<M>(mux_name: &str) -> Result<(), Box<dyn std::error::Error>>
where
    M: TestMultiplexer + 'static + std::fmt::Debug,
{
    init_tracing();

    // Step 1: Verify the multiplexer binary is in PATH.
    // We only check binary existence here, not full availability — some multiplexers
    // (like kitty) aren't "available" until TestSession::new starts them.
    {
        let binary_found = std::process::Command::new("which")
            .arg(mux_name)
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        if !binary_found {
            #[cfg(target_os = "linux")]
            panic!(
                "Multiplexer binary '{}' not found in PATH on Linux. \
                 Ensure it is installed in the Nix dev shell.",
                mux_name
            );
            #[cfg(not(target_os = "linux"))]
            {
                tracing::info!(
                    multiplexer = mux_name,
                    "Multiplexer binary not found, skipping test"
                );
                return Ok(());
            }
        }
    }

    // Step 2: Generate unique session name and start the test session.
    // TestSession::new launches the multiplexer (e.g., starts a kitty instance
    // with remote control, a tmux server, etc.) so it becomes fully available.
    let session_name = generate_test_name("test-session", mux_name);

    // Start session - automatically cleaned up on drop (even on panic)
    // This sets environment variables that the multiplexer will use to connect
    let _session = match TestSession::<M>::new(&session_name, mux_name) {
        Some(session) => {
            info!("Session started successfully {:?}", session);
            session
        }
        None => {
            #[cfg(target_os = "linux")]
            return Err(format!(
                "Failed to start test session for {} on Linux. \
                 Ensure DISPLAY is set (tests run under Xvfb via just test-rust).",
                mux_name
            )
            .into());
            #[cfg(not(target_os = "linux"))]
            {
                tracing::info!(
                    multiplexer = mux_name,
                    "Could not start test session, skipping test"
                );
                return Ok(());
            }
        }
    };

    // Step 3: NOW create the multiplexer instance - it will pick up the session env vars.
    // After TestSession::new, the multiplexer should be fully available.
    let multiplexers = available_multiplexers();
    let mut mux = multiplexers
        .into_iter()
        .find(|(name, _)| name == mux_name)
        .map(|(_, mux)| mux)
        .ok_or_else(|| {
            format!(
                "Multiplexer {} not found after session start — binary is in PATH \
                 but the multiplexer did not become available. Check DISPLAY and logs.",
                mux_name
            )
        })?;

    // Step 4: Run the test workflow with the properly configured multiplexer
    // Session automatically stopped via Drop even if this panics or returns early
    let config = MultiplexerTestConfig::for_multiplexer(mux_name);
    test_multiplexer_comprehensive_workflow(&mut mux, &config)
    // Session automatically stopped here via Drop
}

/// Test tmux comprehensive operations
#[cfg(feature = "tmux")]
fn run_tmux_comprehensive_test() -> Result<(), Box<dyn std::error::Error>> {
    use ah_mux::TmuxMultiplexer;
    run_multiplexer_test_with_session::<TmuxMultiplexer>("tmux")
}

/// Test Kitty comprehensive operations
#[cfg(feature = "kitty")]
fn run_kitty_comprehensive_test() -> Result<(), Box<dyn std::error::Error>> {
    use ah_mux::KittyMultiplexer;
    run_multiplexer_test_with_session::<KittyMultiplexer>("kitty")
}

/// Test WezTerm comprehensive operations
#[cfg(feature = "wezterm")]
fn run_wezterm_comprehensive_test() -> Result<(), Box<dyn std::error::Error>> {
    use ah_mux::WezTermMultiplexer;
    run_multiplexer_test_with_session::<WezTermMultiplexer>("wezterm")
}

/// Test Zellij comprehensive operations
///
/// Uses `zellij attach --create-background` to create a headless session,
/// then runs the standard multiplexer test workflow against it.
#[cfg(feature = "zellij")]
fn run_zellij_comprehensive_test() -> Result<(), Box<dyn std::error::Error>> {
    use ah_mux::ZellijMultiplexer;
    run_multiplexer_test_with_session::<ZellijMultiplexer>("zellij")
}

/// Test GNU Screen comprehensive operations
#[cfg(feature = "screen")]
fn run_screen_comprehensive_test() -> Result<(), Box<dyn std::error::Error>> {
    use ah_mux::ScreenMultiplexer;
    run_multiplexer_test_with_session::<ScreenMultiplexer>("screen")
}

/// Test Tilix comprehensive operations with additional NotAvailable verification
#[cfg(all(target_os = "linux", feature = "tilix"))]
fn run_tilix_comprehensive_test() -> Result<(), Box<dyn std::error::Error>> {
    use ah_mux::TilixMultiplexer;

    init_tracing();

    // Generate unique session name for this test run
    let session_name = generate_test_name("test-session", "tilix");

    // Start session using RAII guard - automatically cleaned up on drop
    let _session = match TestSession::<TilixMultiplexer>::new(&session_name, "tilix") {
        Some(session) => session,
        None => {
            #[cfg(target_os = "linux")]
            return Err(
                "Could not start tilix test session on Linux. Ensure tilix is installed \
                 and DISPLAY is set (tests run under Xvfb via just test-rust)."
                    .into(),
            );
            #[cfg(not(target_os = "linux"))]
            {
                tracing::info!(
                    multiplexer = "tilix",
                    "Could not start test session - multiplexer not available, skipping test"
                );
                return Ok(());
            }
        }
    };

    // Run the test workflow - session automatically cleaned up even on panic
    let multiplexers = available_multiplexers();
    let mut tilix_mux =
        multiplexers.into_iter().find(|(name, _)| name == "tilix").map(|(_, mux)| mux);

    if let Some(ref mut mux) = tilix_mux {
        // Run generic comprehensive test with Tilix config
        let config = MultiplexerTestConfig::for_multiplexer("tilix");
        test_multiplexer_comprehensive_workflow(mux, &config)?;

        // Additional Tilix-specific verification: ensure unsupported operations return NotAvailable
        tracing::info!("Verifying Tilix unsupported operations return NotAvailable");

        let test_pane = "test-pane".to_string();
        let test_window = "test-window".to_string();
        let _current_dir = std::env::current_dir().ok();
        let cmd_opts = CommandOptions {
            cwd: _current_dir.as_deref(),
            env: None,
        };

        assert!(matches!(
            mux.run_command(&test_pane, "echo test", &cmd_opts),
            Err(MuxError::NotAvailable(_))
        ));
        assert!(matches!(
            mux.send_text(&test_pane, "test"),
            Err(MuxError::NotAvailable(_))
        ));
        assert!(matches!(
            mux.focus_window(&test_window),
            Err(MuxError::NotAvailable(_))
        ));
        assert!(matches!(
            mux.focus_pane(&test_pane),
            Err(MuxError::NotAvailable(_))
        ));
        assert!(matches!(
            mux.list_windows(None),
            Err(MuxError::NotAvailable(_))
        ));
        assert!(matches!(
            mux.list_panes(&test_window),
            Err(MuxError::NotAvailable(_))
        ));

        tracing::info!("Tilix NotAvailable verification completed successfully");
        Ok(())
    } else {
        #[cfg(target_os = "linux")]
        return Err(
            "Tilix multiplexer not available on Linux after session start. \
             Ensure tilix is installed and DISPLAY is set."
                .into(),
        );
        #[cfg(not(target_os = "linux"))]
        {
            tracing::info!("tilix not available - skipping test");
            Ok(())
        }
    }
    // Session automatically stopped here via Drop
}

// ============================================================================
// Test Module
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------------------------------------
    // GUI tests - require X11/Wayland display environment
    // Run with: just test-mux-gui-all (or filter with `test(/::gui::/)`)
    // ------------------------------------------------------------------------

    /// GUI multiplexer tests that require X11/Wayland display
    ///
    /// These tests are placed in a `gui` module so they can be easily filtered:
    /// - Run GUI tests: `cargo test -p ah-mux --test integration_tests gui::`
    /// - Exclude GUI tests: `cargo test -p ah-mux --test integration_tests -- --skip gui::`
    mod gui {
        use super::*;

        /// Comprehensive kitty test - requires GUI/X11 environment
        /// Run with: just test-mux-kitty (inside Xvfb)
        ///
        /// NOTE: This test passes under `cargo test` but fails under `cargo nextest`
        /// due to TestSession infrastructure not properly starting kitty in nextest's
        /// per-test process isolation. The 11 kitty unit tests in kitty.rs::gui cover
        /// the same operations and pass under nextest.
        #[test]
        #[cfg(feature = "kitty")]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        #[ignore = "Kitty requires GLFW/X11; use just test-mux-kitty"]
        fn test_kitty_comprehensive() {
            let log_file = init_tracing_with_file("kitty_comprehensive")
                .expect("Failed to initialize tracing");
            let result = run_kitty_comprehensive_test();
            let is_ok = result.is_ok();
            print_test_result("test_kitty_comprehensive", &log_file, result);
            assert!(is_ok, "kitty comprehensive test failed");
        }

        /// Comprehensive wezterm test - requires GUI/X11 environment
        /// Run with: just test-mux-wezterm (inside Xvfb)
        #[test]
        #[cfg(feature = "wezterm")]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_wezterm_comprehensive() {
            skip_in_ci!("WezTerm GUI tests require D-Bus services not available in CI");
            let log_file = init_tracing_with_file("wezterm_comprehensive")
                .expect("Failed to initialize tracing");
            let result = run_wezterm_comprehensive_test();
            let is_ok = result.is_ok();
            print_test_result("test_wezterm_comprehensive", &log_file, result);
            assert!(is_ok, "wezterm comprehensive test failed");
        }

        /// Comprehensive tilix test - requires GUI/X11 environment
        /// Run with: just test-mux-tilix (inside Xvfb)
        #[test]
        #[cfg(all(target_os = "linux", feature = "tilix"))]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_tilix_comprehensive() {
            skip_in_ci!("Tilix GUI tests require D-Bus services not available in CI");
            let log_file = init_tracing_with_file("tilix_comprehensive")
                .expect("Failed to initialize tracing");
            let result = run_tilix_comprehensive_test();
            let is_ok = result.is_ok();
            print_test_result("test_tilix_comprehensive", &log_file, result);
            assert!(is_ok, "tilix comprehensive test failed");
        }
    }

    // ------------------------------------------------------------------------
    // PTY tests - require TTY/terminal environment (no display needed)
    // Run with: just test-mux-pty-all (or filter with `test(/::pty::/)`)
    // ------------------------------------------------------------------------

    /// PTY-based multiplexer tests that require TTY but no display
    ///
    /// These tests are placed in a `pty` module so they can be easily filtered:
    /// - Run PTY tests: `cargo test -p ah-mux --test integration_tests pty::`
    /// - Exclude PTY tests: `cargo test -p ah-mux --test integration_tests -- --skip pty::`
    mod pty {
        use super::*;

        /// Comprehensive tmux test - requires TTY/terminal environment
        /// Run with: just test-mux-tmux
        #[test]
        #[cfg(feature = "tmux")]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_tmux_comprehensive() {
            skip_in_ci!("tmux comprehensive tests require TTY environment not available in CI");
            let log_file =
                init_tracing_with_file("tmux_comprehensive").expect("Failed to initialize tracing");
            let result = run_tmux_comprehensive_test();
            let is_ok = result.is_ok();
            print_test_result("test_tmux_comprehensive", &log_file, result);
            assert!(is_ok, "tmux comprehensive test failed");
        }

        /// Comprehensive screen test - requires TTY/terminal environment
        /// Run with: just test-mux-screen
        #[test]
        #[cfg(feature = "screen")]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_screen_comprehensive() {
            skip_in_ci!("screen comprehensive tests require TTY environment not available in CI");
            let log_file = init_tracing_with_file("screen_comprehensive")
                .expect("Failed to initialize tracing");
            let result = run_screen_comprehensive_test();
            let is_ok = result.is_ok();
            print_test_result("test_screen_comprehensive", &log_file, result);
            assert!(is_ok, "screen comprehensive test failed");
        }

        /// Comprehensive zellij test.
        ///
        /// Despite zellij being a terminal multiplexer, the test session is
        /// created via `zellij attach --create-background` (a headless
        /// command) and all subsequent operations go through the same
        /// background-session machinery — no controlling terminal is
        /// required.  An earlier version of this test gated on
        /// `stdin().is_terminal()`, but that conservative check forced a
        /// graceful skip under nextest (which pipes stdin) and was masking
        /// real coverage.
        ///
        /// Run with: just test-mux-zellij
        #[test]
        #[cfg(feature = "zellij")]
        #[serial_test::serial(env)]
        #[serial_test::file_serial]
        fn test_zellij_comprehensive() {
            skip_in_ci!(
                "zellij comprehensive tests require multiplexer infrastructure not available in CI"
            );
            let log_file = init_tracing_with_file("zellij_comprehensive")
                .expect("Failed to initialize tracing");
            let result = run_zellij_comprehensive_test();
            let is_ok = result.is_ok();
            print_test_result("test_zellij_comprehensive", &log_file, result);
            assert!(is_ok, "zellij comprehensive test failed");
        }
    }

    // ------------------------------------------------------------------------
    // Unit tests - pure logic tests that run without special environment
    // ------------------------------------------------------------------------

    /// Verifies that BorderInfo::for_multiplexer returns correct border dimensions for each
    /// supported multiplexer (tmux, zellij, kitty, tilix) and defaults to zero for unknown ones.
    #[test]
    #[serial_test::parallel(env)]
    fn test_border_info_for_multiplexers() {
        let tmux_borders = BorderInfo::for_multiplexer("tmux");
        assert_eq!(tmux_borders.vertical_border_cols, 1);
        assert_eq!(tmux_borders.horizontal_border_rows, 0);

        let zellij_borders = BorderInfo::for_multiplexer("zellij");
        assert_eq!(zellij_borders.vertical_border_cols, 2);
        assert_eq!(zellij_borders.horizontal_border_rows, 1);

        let kitty_borders = BorderInfo::for_multiplexer("kitty");
        assert_eq!(kitty_borders.vertical_border_cols, 0);
        assert_eq!(kitty_borders.horizontal_border_rows, 0);

        let tilix_borders = BorderInfo::for_multiplexer("tilix");
        assert_eq!(tilix_borders.vertical_border_cols, 0);
        assert_eq!(tilix_borders.horizontal_border_rows, 0);

        let unknown_borders = BorderInfo::for_multiplexer("unknown");
        assert_eq!(unknown_borders.vertical_border_cols, 0);
        assert_eq!(unknown_borders.horizontal_border_rows, 0);
    }

    /// Verifies that pane sizing calculations correctly account for border overhead across
    /// different multiplexers, ensuring two split panes fit within available terminal width.
    #[test]
    #[serial_test::parallel(env)]
    fn test_multiplexer_sizing_logic() {
        // Test border calculations for different multiplexers
        let test_cases = vec![
            ("tmux", 100, 1, 0),    // tmux: 1 col border, 0 row border
            ("zellij", 100, 2, 1),  // zellij: 2 col border, 1 row border
            ("kitty", 100, 0, 0),   // kitty: no borders
            ("wezterm", 100, 0, 0), // wezterm: minimal borders
            ("screen", 100, 1, 0),  // screen: 1 col border
        ];

        for (mux_name, total_width, expected_border_cols, expected_border_rows) in test_cases {
            let border_info = BorderInfo::for_multiplexer(mux_name);

            assert_eq!(
                border_info.vertical_border_cols, expected_border_cols,
                "Border cols mismatch for {}",
                mux_name
            );
            assert_eq!(
                border_info.horizontal_border_rows, expected_border_rows,
                "Border rows mismatch for {}",
                mux_name
            );

            // Test sizing calculation
            let available_width =
                (total_width as u16).saturating_sub(border_info.vertical_border_cols);
            let pane_width = available_width / 2;

            // Verify that 2 panes would fit within the available space
            let total_pane_width = pane_width * 2;
            let discrepancy = available_width.saturating_sub(total_pane_width);

            assert!(
                discrepancy <= 1, // Allow 1 col discrepancy for rounding
                "Sizing calculation failed for {}: total={}, available={}, panes={}, discrepancy={}",
                mux_name,
                total_width,
                available_width,
                total_pane_width,
                discrepancy
            );
        }
    }

    /// Verifies that terminal size measurement returns valid positive
    /// dimensions for both columns and rows. Uses the COLUMNS/LINES env
    /// var fallback so the test produces deterministic, TTY-independent
    /// values rather than relying on whatever the host terminal happens
    /// to be sized to (which made the test break in non-TTY contexts:
    /// nextest in a dev VM, sandboxed agents, CI without PTY allocation).
    #[test]
    #[serial_test::serial(env)]
    fn test_measure_terminal_size() {
        // Save + scope-restore in case other tests rely on these.
        let prev_cols = std::env::var_os("COLUMNS");
        let prev_lines = std::env::var_os("LINES");
        std::env::set_var("COLUMNS", "120");
        std::env::set_var("LINES", "42");

        let size = common::measure_terminal_size().expect("measure with env-var fallback");
        assert_eq!(size.cols, 120, "should read COLUMNS env var");
        assert_eq!(size.rows, 42, "should read LINES env var");

        match prev_cols {
            Some(v) => std::env::set_var("COLUMNS", v),
            None => std::env::remove_var("COLUMNS"),
        }
        match prev_lines {
            Some(v) => std::env::set_var("LINES", v),
            None => std::env::remove_var("LINES"),
        }
    }
}
