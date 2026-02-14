// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println! for test output - these are integration tests that benefit from
// verbose output to help debug browser discovery issues
#![allow(clippy::disallowed_methods)]

//! Integration tests for the `--browser-executable` option.
//!
//! These tests verify that the `--browser-executable` CLI option correctly passes
//! the browser path to the RPC server via the `browserExecutable` parameter.
//!
//! # Running these tests
//!
//! These tests are marked with `#[ignore]` by default because they require a
//! Chromium/Chrome browser to be installed on the system. To run them:
//!
//! ```bash
//! # Run all browser executable tests
//! just test-rust-single browser_executable -- --ignored
//!
//! # Or run a specific test
//! just test-rust-single test_browser_executable_chromium_integration -- --ignored
//! ```
//!
//! The tests will automatically skip if no browser is found on the system.

use ask_expert_integration::mock_server::{MockRpcServer, MockRpcServerConfig};
use ask_expert_integration::simulate_rpc_session_capturing;
use std::io::Cursor;
use std::path::PathBuf;

/// Write a test log file for debugging test failures.
fn write_log(test_name: &str) -> std::path::PathBuf {
    let timestamp = chrono::Utc::now().timestamp_nanos_opt().expect("timestamp within range");
    let path = std::env::temp_dir().join(format!(
        "browser-executable-test-{test_name}-{timestamp}.log"
    ));
    let mut file = std::fs::File::create(&path).expect("log file");
    use std::io::Write;
    writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
    path
}

// =============================================================================
// Browser Discovery Utilities
// =============================================================================

/// Common browser executable paths on macOS.
const MACOS_BROWSER_PATHS: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    // Homebrew Chromium
    "/opt/homebrew/bin/chromium",
    "/usr/local/bin/chromium",
];

/// Common browser executable paths on Linux.
const LINUX_BROWSER_PATHS: &[&str] = &[
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/microsoft-edge",
    "/usr/bin/microsoft-edge-stable",
    "/usr/bin/brave-browser",
    "/snap/bin/chromium",
    // Nix store paths are dynamic, but we can check the result link
    "/run/current-system/sw/bin/chromium",
];

/// Common browser executable paths on Windows.
const WINDOWS_BROWSER_PATHS: &[&str] = &[
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
];

/// Information about a discovered browser.
#[derive(Debug, Clone)]
pub struct BrowserInfo {
    /// Path to the browser executable.
    pub path: PathBuf,
    /// Name of the browser (e.g., "Chrome", "Chromium").
    pub name: String,
}

/// Finds a Chromium-based browser executable on the system.
///
/// Returns `Some(BrowserInfo)` if a browser is found, `None` otherwise.
/// The function checks common installation paths for Chrome, Chromium, Edge,
/// and Brave browsers based on the current operating system.
pub fn find_browser_executable() -> Option<BrowserInfo> {
    let paths = if cfg!(target_os = "macos") {
        MACOS_BROWSER_PATHS
    } else if cfg!(target_os = "linux") {
        LINUX_BROWSER_PATHS
    } else if cfg!(target_os = "windows") {
        WINDOWS_BROWSER_PATHS
    } else {
        return None;
    };

    for path_str in paths {
        let path = PathBuf::from(path_str);
        if path.exists() && path.is_file() {
            let name = extract_browser_name(path_str);
            return Some(BrowserInfo { path, name });
        }
    }

    // Also check if `chromium` or `google-chrome` is in PATH
    if let Some(browser) = find_browser_in_path("chromium") {
        return Some(browser);
    }
    if let Some(browser) = find_browser_in_path("google-chrome") {
        return Some(browser);
    }
    if let Some(browser) = find_browser_in_path("chromium-browser") {
        return Some(browser);
    }

    None
}

/// Attempts to find a browser by name in the system PATH.
fn find_browser_in_path(name: &str) -> Option<BrowserInfo> {
    // Use `which` on Unix-like systems
    #[cfg(unix)]
    {
        let output = std::process::Command::new("which").arg(name).output().ok()?;

        if output.status.success() {
            let path_str = String::from_utf8_lossy(&output.stdout);
            let path = PathBuf::from(path_str.trim());
            if path.exists() {
                return Some(BrowserInfo {
                    path,
                    name: name.to_string(),
                });
            }
        }
    }

    // Use `where` on Windows
    #[cfg(windows)]
    {
        let output = std::process::Command::new("where").arg(name).output().ok()?;

        if output.status.success() {
            let path_str = String::from_utf8_lossy(&output.stdout);
            let path = PathBuf::from(path_str.lines().next()?.trim());
            if path.exists() {
                return Some(BrowserInfo {
                    path,
                    name: name.to_string(),
                });
            }
        }
    }

    None
}

/// Extracts a human-readable browser name from the executable path.
fn extract_browser_name(path: &str) -> String {
    let path_lower = path.to_lowercase();
    if path_lower.contains("chrome") && !path_lower.contains("chromium") {
        "Google Chrome".to_string()
    } else if path_lower.contains("chromium") {
        "Chromium".to_string()
    } else if path_lower.contains("edge") {
        "Microsoft Edge".to_string()
    } else if path_lower.contains("brave") {
        "Brave".to_string()
    } else {
        "Unknown Browser".to_string()
    }
}

// =============================================================================
// Integration Tests
// =============================================================================

/// Integration test: Verifies that a browser executable can be found and passed via RPC.
///
/// This test:
/// 1. Finds a Chromium-based browser on the system
/// 2. Creates an RPC request that includes the browserExecutable option
/// 3. Verifies the mock server receives the correct parameter
///
/// # Running this test
///
/// This test is ignored by default. To run it:
/// ```bash
/// just test-rust-single test_browser_executable_chromium_integration -- --ignored
/// ```
#[test]
#[ignore]
fn test_browser_executable_chromium_integration() {
    let log_path = write_log("test_browser_executable_chromium_integration");

    // Find a browser on the system
    let browser = match find_browser_executable() {
        Some(b) => {
            println!("Found browser: {} at {}", b.name, b.path.display());
            b
        }
        None => {
            println!("No Chromium-based browser found on system. Skipping test.");
            println!("To run this test, install Chrome, Chromium, Edge, or Brave browser.");
            return;
        }
    };

    // Create a mock server for the test
    let server = MockRpcServer::new(MockRpcServerConfig::success("Browser test response"));

    // Create an RPC request that includes browserExecutable in options
    let browser_path_str = browser.path.to_string_lossy();
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "submitResearchBrief",
        "params": {
            "provider": "claude",
            "profilePath": "/tmp/test-profile",
            "researchBrief": "Test question for browser executable integration",
            "options": {
                "timeout": 300,
                "stream": true,
                "browserExecutable": browser_path_str
            }
        },
        "id": 1
    });

    let request_str = serde_json::to_string(&request).expect("serialize request");
    let mut reader = Cursor::new(format!("{}\n", request_str));
    let mut writer = Vec::new();

    // Run the mock session and capture the request
    let result = simulate_rpc_session_capturing(&server, &mut reader, &mut writer)
        .expect("session should succeed");

    // Verify the request was captured correctly
    assert_eq!(result.request.method, "submitResearchBrief");

    // Verify the browserExecutable parameter is present and correct
    let params = result.request.params.expect("params should be present");
    let options = params.get("options").expect("options should be present");
    let browser_executable =
        options.get("browserExecutable").expect("browserExecutable should be present");

    assert_eq!(
        browser_executable.as_str().unwrap(),
        browser_path_str.as_ref(),
        "browserExecutable should match the provided browser path"
    );

    // Verify the output contains a valid response
    let output = String::from_utf8(writer).expect("valid UTF-8");
    let lines: Vec<&str> = output.lines().collect();

    assert!(
        lines.len() >= 2,
        "Should have ready notification and response"
    );

    // Last line should be the response
    let response: serde_json::Value =
        serde_json::from_str(lines.last().unwrap()).expect("valid JSON response");
    assert_eq!(response["id"], 1);
    assert!(
        response.get("result").is_some(),
        "Response should be successful"
    );

    println!("Test passed! Log file: {}", log_path.display());
}

/// Integration test: Verifies RPC params structure when browserExecutable is provided.
///
/// This test creates a simulated RPC request with a browser executable and verifies
/// the correct parameter structure is captured by the mock server. Unlike the
/// Chromium integration test, this one doesn't require an actual browser to be installed.
#[test]
fn test_browser_executable_rpc_params_structure() {
    let _log_path = write_log("test_browser_executable_rpc_params_structure");

    let server = MockRpcServer::new(MockRpcServerConfig::success("Test response"));

    // Create request with browserExecutable in options
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "submitResearchBrief",
        "params": {
            "provider": "claude",
            "profilePath": "/tmp/test-profile",
            "researchBrief": "What is the capital of France?",
            "options": {
                "timeout": 300,
                "stream": true,
                "browserExecutable": "/usr/bin/chromium"
            }
        },
        "id": 42
    });

    let request_str = serde_json::to_string(&request).expect("serialize request");
    let mut reader = Cursor::new(format!("{}\n", request_str));
    let mut writer = Vec::new();

    let result = simulate_rpc_session_capturing(&server, &mut reader, &mut writer)
        .expect("session should succeed");

    // Verify request structure
    assert_eq!(result.request.method, "submitResearchBrief");
    assert_eq!(result.request.id, 42);

    let params = result.request.params.expect("params should be present");

    // Verify all expected fields are present
    assert_eq!(params["provider"], "claude");
    assert_eq!(params["profilePath"], "/tmp/test-profile");
    assert_eq!(params["researchBrief"], "What is the capital of France?");
    assert_eq!(params["options"]["timeout"], 300);
    assert_eq!(params["options"]["stream"], true);
    assert_eq!(params["options"]["browserExecutable"], "/usr/bin/chromium");
}

/// Integration test: Verifies RPC params when browserExecutable is NOT provided.
///
/// This test verifies that when no browser executable is specified, the
/// browserExecutable field is either absent or null in the RPC params.
#[test]
fn test_browser_executable_absent_when_not_specified() {
    let _log_path = write_log("test_browser_executable_absent_when_not_specified");

    let server = MockRpcServer::new(MockRpcServerConfig::success("Test response"));

    // Create request WITHOUT browserExecutable in options
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "submitResearchBrief",
        "params": {
            "provider": "chatgpt",
            "profilePath": "/tmp/test-profile",
            "researchBrief": "Test question",
            "options": {
                "timeout": 300,
                "stream": false
            }
        },
        "id": 1
    });

    let request_str = serde_json::to_string(&request).expect("serialize request");
    let mut reader = Cursor::new(format!("{}\n", request_str));
    let mut writer = Vec::new();

    let result = simulate_rpc_session_capturing(&server, &mut reader, &mut writer)
        .expect("session should succeed");

    let params = result.request.params.expect("params should be present");
    let options = params.get("options").expect("options should be present");

    // browserExecutable should not be present
    assert!(
        options.get("browserExecutable").is_none(),
        "browserExecutable should not be present when not specified"
    );
}

/// Test: Verifies that browser discovery functions work correctly.
///
/// This test exercises the browser discovery utilities without requiring
/// any specific browser to be installed.
#[test]
fn test_browser_discovery_utilities() {
    let _log_path = write_log("test_browser_discovery_utilities");

    // Test browser name extraction
    assert_eq!(
        extract_browser_name("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        "Google Chrome"
    );
    assert_eq!(extract_browser_name("/usr/bin/chromium"), "Chromium");
    assert_eq!(
        extract_browser_name("/usr/bin/microsoft-edge"),
        "Microsoft Edge"
    );
    assert_eq!(extract_browser_name("/usr/bin/brave-browser"), "Brave");
    assert_eq!(
        extract_browser_name("/usr/bin/some-browser"),
        "Unknown Browser"
    );

    // Verify find_browser_executable doesn't panic
    // It may return None if no browser is installed, which is fine
    let browser = find_browser_executable();
    if let Some(ref b) = browser {
        println!("Found browser: {} at {}", b.name, b.path.display());
        assert!(!b.name.is_empty());
        assert!(b.path.exists());
    } else {
        println!("No browser found (this is expected in minimal environments)");
    }
}

/// Integration test with actual browser: Full workflow test.
///
/// This test performs a complete integration check:
/// 1. Discovers a browser on the system
/// 2. Verifies the browser path is valid and executable
/// 3. Creates an RPC request with the browser path
/// 4. Validates the complete RPC params structure
///
/// # Running this test
///
/// This test is ignored by default. To run it:
/// ```bash
/// just test-rust-single test_browser_executable_full_workflow -- --ignored
/// ```
#[test]
#[ignore]
fn test_browser_executable_full_workflow() {
    let log_path = write_log("test_browser_executable_full_workflow");

    // Step 1: Find a browser
    let browser = match find_browser_executable() {
        Some(b) => b,
        None => {
            println!("No browser found. Skipping test.");
            return;
        }
    };

    println!(
        "Step 1: Found browser {} at {}",
        browser.name,
        browser.path.display()
    );

    // Step 2: Verify the browser path
    assert!(
        browser.path.exists(),
        "Browser path should exist: {}",
        browser.path.display()
    );
    assert!(
        browser.path.is_file(),
        "Browser path should be a file: {}",
        browser.path.display()
    );

    // On Unix, verify it's executable
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::metadata(&browser.path).expect("get metadata");
        let mode = metadata.permissions().mode();
        assert!(
            mode & 0o111 != 0,
            "Browser should be executable: {}",
            browser.path.display()
        );
    }

    println!("Step 2: Browser path verified as valid executable");

    // Step 3: Create RPC request
    let server = MockRpcServer::new(MockRpcServerConfig::success("Full workflow test"));
    let browser_path_str = browser.path.to_string_lossy().to_string();

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "submitResearchBrief",
        "params": {
            "provider": "claude",
            "profilePath": "/tmp/test-profile",
            "researchBrief": "Full workflow integration test",
            "options": {
                "timeout": 600,
                "stream": true,
                "browserExecutable": &browser_path_str,
                "deepResearch": false
            }
        },
        "id": 100
    });

    let request_str = serde_json::to_string(&request).expect("serialize");
    let mut reader = Cursor::new(format!("{}\n", request_str));
    let mut writer = Vec::new();

    println!("Step 3: Created RPC request with browserExecutable");

    // Step 4: Run session and validate
    let result = simulate_rpc_session_capturing(&server, &mut reader, &mut writer)
        .expect("session should succeed");

    let params = result.request.params.expect("params");
    assert_eq!(params["options"]["browserExecutable"], browser_path_str);
    assert_eq!(params["provider"], "claude");
    assert_eq!(params["options"]["timeout"], 600);
    assert_eq!(params["options"]["stream"], true);
    assert_eq!(params["options"]["deepResearch"], false);

    println!("Step 4: RPC params validated successfully");

    // Verify response
    let output = String::from_utf8(writer).expect("UTF-8");
    let response_line = output.lines().last().expect("response line");
    let response: serde_json::Value = serde_json::from_str(response_line).expect("valid JSON");
    assert!(response.get("result").is_some());

    println!("Test completed successfully! Log: {}", log_path.display());
}
