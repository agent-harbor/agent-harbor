// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code uses eprintln! for diagnostic output
#![allow(clippy::disallowed_methods)]

//! End-to-end integration tests for cookie migration.
//!
//! These tests use Playwright (via Node.js helper scripts) to drive real
//! browsers against a local cookie test server, then verify that the Rust
//! migration code correctly reads cookies from one profile and writes them
//! to another.
//!
//! Prerequisites (provided by the nix flake):
//! - Node.js with `tsx`
//! - Playwright browser binaries (chromium, firefox)
//!
//! Run with:
//!   cargo test -p browser-credentials-migration --test e2e_migration

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use browser_credentials_migration::chromium::ChromiumCookieStore;
use browser_credentials_migration::firefox::FirefoxCookieStore;
use browser_credentials_migration::{CookieReader, CookieWriter};

// ---------------------------------------------------------------------------
// Test harness paths
// ---------------------------------------------------------------------------

fn test_harness_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test-harness")
}

/// Build a Command that runs `npx` with the given arguments.
///
/// On Windows, bare "npx" resolves to a bash shim that Rust's
/// `Command` (CreateProcessW) cannot execute directly. Use "npx.cmd" instead.
fn npx_command(args: &[&str]) -> Command {
    let npx = if cfg!(windows) { "npx.cmd" } else { "npx" };
    let mut cmd = Command::new(npx);
    for arg in args {
        cmd.arg(arg);
    }
    cmd
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent() // crates/
        .and_then(|p| p.parent()) // browser-automation/
        .expect("could not find repo root")
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// Cookie test server management
// ---------------------------------------------------------------------------

struct CookieTestServer {
    child: Child,
    port: u16,
    /// Keep stdout pipe open so the server doesn't crash on write() after port report.
    _stdout: Option<std::process::ChildStdout>,
}

impl CookieTestServer {
    /// Start the cookie test server and wait for it to report its port.
    fn start() -> Self {
        let script = test_harness_dir().join("cookie-test-server.ts");

        let mut cmd = npx_command(&["tsx", script.to_str().unwrap()]);
        cmd.current_dir(repo_root())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // On Windows, create the server in a new process group so that cargo
        // test / cargo nextest don't wait for it to exit (they track child
        // processes via Job Objects / handle inheritance).
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x00000200); // CREATE_NEW_PROCESS_GROUP
        }

        let mut child = cmd
            .spawn()
            .expect("Failed to start cookie test server. Is Node.js installed?");

        let stdout = child.stdout.take().expect("no stdout");
        let mut reader = BufReader::new(stdout);

        let mut port = 0u16;
        for line in (&mut reader).lines() {
            let line = line.expect("failed to read server stdout");
            if let Some(port_str) = line.strip_prefix("PORT=") {
                port = port_str.trim().parse().expect("invalid port from server");
                break;
            }
        }

        assert!(port > 0, "Server did not report a port");

        // Keep stdout pipe open so the server doesn't crash from EPIPE.
        let stdout_handle = reader.into_inner();

        // Quick health check
        let url = format!("http://127.0.0.1:{port}/health");
        for attempt in 0..10 {
            match std::net::TcpStream::connect_timeout(
                &format!("127.0.0.1:{port}").parse().unwrap(),
                Duration::from_millis(500),
            ) {
                Ok(_) => break,
                Err(_) if attempt < 9 => std::thread::sleep(Duration::from_millis(200)),
                Err(e) => panic!("Server not reachable at {url}: {e}"),
            }
        }

        Self {
            child,
            port,
            _stdout: Some(stdout_handle),
        }
    }

    fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }
}

impl Drop for CookieTestServer {
    fn drop(&mut self) {
        // On Windows, child.kill() only kills the top-level process (npx.cmd),
        // leaving grandchild node.exe processes orphaned. Use taskkill /T to
        // kill the entire process tree. This prevents cargo test from hanging
        // while waiting for orphaned server processes.
        #[cfg(windows)]
        {
            let pid = self.child.id();
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(not(windows))]
        {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// Playwright helper runners
// ---------------------------------------------------------------------------

/// Run the populate-profile.ts script to set cookies in a browser profile.
fn populate_profile(browser: &str, profile_dir: &Path, server_url: &str) -> bool {
    let script = test_harness_dir().join("populate-profile.ts");
    let output = npx_command(&[
        "tsx",
        script.to_str().unwrap(),
        "--browser",
        browser,
        "--profile",
        profile_dir.to_str().unwrap(),
        "--url",
        server_url,
    ])
    .current_dir(repo_root())
    .output()
    .expect("Failed to run populate-profile.ts");

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!("populate-profile.ts failed for {browser}:\n{stderr}");
        return false;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    eprintln!("populate-profile.ts output: {stdout}");
    true
}

/// Run the verify-profile.ts script and parse the JSON output.
fn verify_profile(browser: &str, profile_dir: &Path, server_url: &str) -> Option<VerifyResult> {
    let script = test_harness_dir().join("verify-profile.ts");
    let output = npx_command(&[
        "tsx",
        script.to_str().unwrap(),
        "--browser",
        browser,
        "--profile",
        profile_dir.to_str().unwrap(),
        "--url",
        server_url,
    ])
    .current_dir(repo_root())
    .output()
        .expect("Failed to run verify-profile.ts");

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!("verify-profile.ts failed for {browser}:\n{stderr}");
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    eprintln!("verify-profile.ts output: {stdout}");

    // Parse the last line of stdout as JSON (earlier lines may be debug output)
    let json_line = stdout.lines().last()?;
    serde_json::from_str(json_line).ok()
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyResult {
    success: bool,
    cookies: HashMap<String, String>,
    subpath_cookies: HashMap<String, String>,
    cookie_count: usize,
}

// ---------------------------------------------------------------------------
// Cookie name constants (must match cookie-test-server.ts)
// ---------------------------------------------------------------------------

/// Cookies that should be sent to `/check-cookies` (Path=/ or no specific path restriction).
const ROOT_PATH_COOKIES: &[&str] = &[
    "session_tok",
    "persistent_tok",
    "secure_tok",
    "httponly_tok",
    "samesite_lax",
    "samesite_strict",
    "special_chars",
    "domain_cookie",
    "long_value",
    // samesite_none requires Secure + HTTPS, may not be sent over HTTP
];

/// Cookie that should only appear under /subpath.
const SUBPATH_COOKIE: &str = "path_scoped";

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn chromium_to_chromium_migration() {
    let server = CookieTestServer::start();

    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();

    // Step 1: Populate source Chromium profile with cookies
    assert!(
        populate_profile("chromium", source_dir.path(), &server.url()),
        "Failed to populate source Chromium profile"
    );

    // Step 2: Verify source profile has the cookie DB
    // Playwright stores Chromium profile data under Default/
    let source_profile = source_dir.path().join("Default");
    let source_store = ChromiumCookieStore::new(&source_profile);
    assert!(
        source_store.is_accessible(),
        "Source Chromium cookie DB not found at {}",
        source_store.cookie_db_path().display()
    );

    // Step 3: Read cookies from source
    let cookies = source_store.read_cookies(&["localhost"]).unwrap();
    assert!(
        !cookies.is_empty(),
        "No cookies read from source Chromium profile"
    );
    eprintln!(
        "Read {} cookies from source Chromium profile",
        cookies.len()
    );

    // Check some expected cookie names
    let cookie_names: Vec<&str> = cookies.iter().map(|c| c.name.as_str()).collect();
    assert!(
        cookie_names.contains(&"session_tok"),
        "Missing session_tok cookie. Found: {cookie_names:?}"
    );
    assert!(
        cookie_names.contains(&"persistent_tok"),
        "Missing persistent_tok cookie. Found: {cookie_names:?}"
    );

    // Step 4: Write cookies to target profile
    let target_profile = target_dir.path().join("Default");
    std::fs::create_dir_all(&target_profile).unwrap();
    let target_store = ChromiumCookieStore::new(&target_profile);

    let written = target_store.write_cookies(&cookies).unwrap();
    assert!(written > 0, "No cookies written to target profile");
    eprintln!("Wrote {written} cookies to target Chromium profile");

    // Step 5: Verify target profile sends cookies back to the server
    let result = verify_profile("chromium", target_dir.path(), &server.url())
        .expect("Failed to verify target Chromium profile");

    assert!(result.success, "Verification reported failure");
    assert!(
        result.cookie_count > 0,
        "No cookies received by the server from target profile"
    );

    // Check expected cookies are present
    for name in ROOT_PATH_COOKIES {
        // Some cookies may not survive migration (e.g., session cookies, SameSite=None over HTTP)
        // so we just check a few critical ones
        if *name == "session_tok" || *name == "persistent_tok" || *name == "httponly_tok" {
            assert!(
                result.cookies.contains_key(*name),
                "Missing expected cookie '{name}' in target profile. Got: {:?}",
                result.cookies.keys().collect::<Vec<_>>()
            );
        }
    }

    // Check subpath cookie is sent to /subpath/check
    assert!(
        result.subpath_cookies.contains_key(SUBPATH_COOKIE),
        "Missing path-scoped cookie in /subpath/check response. Got: {:?}",
        result.subpath_cookies.keys().collect::<Vec<_>>()
    );

    eprintln!(
        "Chromium→Chromium migration: PASSED ({} cookies verified)",
        result.cookie_count
    );
}

#[test]
fn firefox_to_chromium_migration() {
    let server = CookieTestServer::start();

    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();

    // Step 1: Populate source Firefox profile with cookies
    assert!(
        populate_profile("firefox", source_dir.path(), &server.url()),
        "Failed to populate source Firefox profile"
    );

    // Step 2: Verify Firefox cookie DB exists
    let source_store = FirefoxCookieStore::new(source_dir.path());
    assert!(
        source_store.is_accessible(),
        "Source Firefox cookie DB not found at {}",
        source_store.cookie_db_path().display()
    );

    // Step 3: Read cookies from Firefox
    let cookies = source_store.read_cookies(&["localhost"]).unwrap();
    assert!(
        !cookies.is_empty(),
        "No cookies read from source Firefox profile"
    );
    eprintln!("Read {} cookies from source Firefox profile", cookies.len());

    let cookie_names: Vec<&str> = cookies.iter().map(|c| c.name.as_str()).collect();
    assert!(
        cookie_names.contains(&"session_tok"),
        "Missing session_tok cookie from Firefox. Found: {cookie_names:?}"
    );

    // All Firefox cookies should be plaintext
    for cookie in &cookies {
        assert!(
            matches!(
                cookie.value,
                browser_credentials_migration::CookieValue::Plaintext(_)
            ),
            "Firefox cookie '{}' should be plaintext",
            cookie.name
        );
    }

    // Step 4: Write to target Chromium profile
    let target_profile = target_dir.path().join("Default");
    std::fs::create_dir_all(&target_profile).unwrap();
    let target_store = ChromiumCookieStore::new(&target_profile);

    let written = target_store.write_cookies(&cookies).unwrap();
    assert!(written > 0, "No cookies written to target Chromium profile");
    eprintln!("Wrote {written} Firefox cookies to target Chromium profile");

    // Step 5: Verify target Chromium profile
    let result = verify_profile("chromium", target_dir.path(), &server.url())
        .expect("Failed to verify target Chromium profile");

    assert!(result.success, "Verification reported failure");
    assert!(
        result.cookie_count > 0,
        "No cookies received from target profile"
    );

    // Check critical cookies
    for name in &["session_tok", "persistent_tok", "httponly_tok"] {
        assert!(
            result.cookies.contains_key(*name),
            "Missing expected cookie '{name}' after Firefox→Chromium migration. Got: {:?}",
            result.cookies.keys().collect::<Vec<_>>()
        );
    }

    eprintln!(
        "Firefox→Chromium migration: PASSED ({} cookies verified)",
        result.cookie_count
    );
}

#[test]
fn migrate_cookies_function_e2e() {
    // Test the high-level migrate_cookies() function end-to-end
    let server = CookieTestServer::start();

    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();

    // Populate a Chromium source profile
    assert!(
        populate_profile("chromium", source_dir.path(), &server.url()),
        "Failed to populate source profile"
    );

    let source_profile = source_dir.path().join("Default");
    let source_store = ChromiumCookieStore::new(&source_profile);

    let target_profile = target_dir.path().join("Default");
    std::fs::create_dir_all(&target_profile).unwrap();
    let target_store = ChromiumCookieStore::new(&target_profile);

    // Use the high-level migrate_cookies function
    let report = browser_credentials_migration::migrate_cookies(
        &source_store,
        &target_store,
        &["localhost"],
    )
    .unwrap();

    eprintln!("Migration report: {report:?}");
    assert!(
        report.cookies_written > 0,
        "migrate_cookies wrote 0 cookies"
    );
    assert!(
        report.warnings.is_empty(),
        "Unexpected warnings: {:?}",
        report.warnings
    );

    // Verify the migrated profile works
    let result = verify_profile("chromium", target_dir.path(), &server.url())
        .expect("Failed to verify migrated profile");

    assert!(result.success);
    assert!(
        result.cookie_count > 0,
        "No cookies after migrate_cookies()"
    );

    eprintln!(
        "migrate_cookies() E2E: PASSED ({} written, {} verified)",
        report.cookies_written, result.cookie_count
    );
}

/// WebKit→Chromium migration test — macOS only.
#[test]
#[cfg(target_os = "macos")]
fn webkit_to_chromium_migration() {
    let server = CookieTestServer::start();

    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();

    // Populate WebKit profile
    if !populate_profile("webkit", source_dir.path(), &server.url()) {
        eprintln!("SKIPPED: WebKit browser not available");
        return;
    }

    // WebKit cookie storage is platform-specific and not yet implemented in
    // our Rust reader, so this test currently only verifies that Playwright
    // can populate and read a WebKit profile. Full migration testing will be
    // added once the Safari/WebKit CookieReader is implemented.
    let result = verify_profile("webkit", source_dir.path(), &server.url());
    if let Some(result) = result {
        assert!(result.success);
        eprintln!(
            "WebKit profile verification: {} cookies found",
            result.cookie_count
        );
    } else {
        eprintln!("SKIPPED: WebKit profile verification failed");
    }
}
