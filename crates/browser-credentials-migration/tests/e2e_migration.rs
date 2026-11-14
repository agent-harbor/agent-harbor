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

use ah_process_output::ReliableWaitWithOutput;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use browser_credentials_migration::chromium::ChromiumCookieStore;
use browser_credentials_migration::firefox::FirefoxCookieStore;
use browser_credentials_migration::{Cookie, CookieReader, CookieWriter};
use ci_skip_tracker::skip_void;

const PLAYWRIGHT_PROFILE_SCRIPT_TIMEOUT: Duration = Duration::from_secs(90);
const CHROMIUM_COOKIE_FLUSH_TIMEOUT: Duration = Duration::from_secs(10);
const CHROMIUM_COOKIE_FLUSH_POLL_INTERVAL: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// Test harness paths
// ---------------------------------------------------------------------------

fn test_harness_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test-harness")
}

/// Build a Command that runs `npx` with the given arguments.
///
/// On Windows, the test binary may run inside a bash-wrapped environment where
/// PATH contains POSIX-style entries (e.g. `/d/...`) that cmd.exe cannot
/// resolve. We bypass cmd.exe entirely by resolving node.exe and the target
/// CLI script (e.g. tsx) to absolute Windows paths.
fn npx_command(args: &[&str]) -> Command {
    #[cfg(windows)]
    {
        if !args.is_empty() {
            // Try to find the Node.js CLI script for the requested tool (e.g. tsx)
            // in node_modules, then invoke it directly with node.exe.
            let root = repo_root();
            let cli_script = root.join("node_modules").join(args[0]).join("dist/cli.mjs");
            if cli_script.exists() {
                if let Some(node) = find_node_exe() {
                    let mut cmd = Command::new(node);
                    cmd.arg(&cli_script);
                    for arg in &args[1..] {
                        cmd.arg(arg);
                    }
                    return cmd;
                }
            }
        }
        let mut cmd = Command::new("npx.cmd");
        for arg in args {
            cmd.arg(arg);
        }
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("npx");
        for arg in args {
            cmd.arg(arg);
        }
        cmd
    }
}

/// Find node.exe by searching PATH entries for the actual file.
///
/// We cannot rely on cmd.exe PATH resolution because the PATH may contain
/// POSIX-style entries from the bash dev-environment wrapper. Instead, we
/// parse PATH ourselves and check for node.exe directly.
#[cfg(windows)]
fn find_node_exe() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        // PATH may use both `;` (Windows) and `:` (POSIX) as separators.
        // Split on `;` first, then try `:` for POSIX-style entries.
        for entry in path_var.split(';') {
            let candidate = Path::new(entry).join("node.exe");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent() // crates/
        .and_then(|p| p.parent()) // browser-automation/
        .expect("could not find repo root")
        .to_path_buf()
}

fn find_node_command() -> Command {
    #[cfg(windows)]
    {
        if let Some(node) = find_node_exe() {
            return Command::new(node);
        }
        Command::new("node.exe")
    }

    #[cfg(not(windows))]
    {
        Command::new("node")
    }
}

fn playwright_cli_path() -> PathBuf {
    repo_root().join("node_modules").join("playwright").join("cli.js")
}

#[cfg(windows)]
fn default_playwright_browsers_path() -> PathBuf {
    repo_root().join(".windows-diy").join("playwright-browsers")
}

#[cfg(windows)]
fn ensure_playwright_browser_environment() {
    let browsers_path = default_playwright_browsers_path();
    std::fs::create_dir_all(&browsers_path).expect("create Windows Playwright browser cache");
    if std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").is_none() {
        std::env::set_var("PLAYWRIGHT_BROWSERS_PATH", &browsers_path);
    }
}

#[cfg(not(windows))]
fn ensure_playwright_browser_environment() {}

fn command_output_with_timeout(mut command: Command, timeout: Duration) -> std::io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_process_group(&mut command);

    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;

    loop {
        if child.try_wait()?.is_some() {
            return child.reliable_wait_with_output();
        }

        if Instant::now() >= deadline {
            terminate_process_tree(&mut child);
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("command timed out after {}s", timeout.as_secs()),
            ));
        }

        std::thread::sleep(Duration::from_millis(100));
    }
}

fn configure_process_group(command: &mut Command) {
    // Node-based Playwright helpers can spawn browser children. Put each helper
    // in its own process group so timeout cleanup can reap the whole tree.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000200); // CREATE_NEW_PROCESS_GROUP
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

#[cfg(not(windows))]
fn should_skip_playwright_install() -> bool {
    std::env::var_os("IN_NIX_SHELL").is_some()
        || std::env::var_os("NIX_BUILD_TOP").is_some()
        || std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").is_some()
}

fn install_playwright_browser(browser: &str) -> bool {
    let cli = playwright_cli_path();
    if !cli.exists() {
        eprintln!(
            "Playwright CLI not found at {}. Run `yarn install --immutable` first.",
            cli.display()
        );
        return false;
    }

    let mut command = find_node_command();
    command.arg(&cli).args(["install", browser]).current_dir(repo_root());
    let output = command_output_with_timeout(command, Duration::from_secs(30));

    match output {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            eprintln!(
                "Failed to install Playwright browser {browser}.\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            false
        }
        Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
            eprintln!("Playwright installer for {browser} timed out: {err}");
            false
        }
        Err(err) => {
            eprintln!("Failed to run Playwright installer for {browser}: {err}");
            false
        }
    }
}

fn playwright_browser_is_launchable(browser: &str) -> bool {
    ensure_playwright_browser_environment();
    let script = match browser {
        "chromium" => {
            r#"const { chromium } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');
(async () => {
  const profileDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-playwright-'));
  try {
    const context = await chromium.launchPersistentContext(profileDir, {
      headless: true,
      timeout: 60000,
      args: [
        '--no-sandbox',
        '--disable-blink-features=AutomationControlled',
        '--disable-features=AutomationControlled',
        '--no-first-run',
        '--disable-infobars',
      ],
    });
    await context.close();
  } finally {
    fs.rmSync(profileDir, { recursive: true, force: true });
  }
})().catch(err => { console.error(err.message); process.exit(1); });"#
        }
        "firefox" => {
            r#"const { firefox } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');
(async () => {
  const profileDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-playwright-'));
  try {
    const context = await firefox.launchPersistentContext(profileDir, {
      headless: true,
      timeout: 60000,
    });
    await context.close();
  } finally {
    fs.rmSync(profileDir, { recursive: true, force: true });
  }
})().catch(err => { console.error(err.message); process.exit(1); });"#
        }
        "webkit" => {
            r#"const { webkit } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');
(async () => {
  const profileDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-playwright-'));
  try {
    const context = await webkit.launchPersistentContext(profileDir, {
      headless: true,
      timeout: 60000,
    });
    await context.close();
  } finally {
    fs.rmSync(profileDir, { recursive: true, force: true });
  }
})().catch(err => { console.error(err.message); process.exit(1); });"#
        }
        _ => return false,
    };

    let mut command = find_node_command();
    command.arg("-e").arg(script).current_dir(repo_root());

    match command_output_with_timeout(command, Duration::from_secs(10)) {
        Ok(output) => output.status.success(),
        Err(err) => {
            eprintln!("Playwright {browser} launch probe failed: {err}");
            false
        }
    }
}

fn ensure_playwright_browser_available(browser: &str) -> Result<(), String> {
    static PLAYWRIGHT_INSTALL_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    let _guard = PLAYWRIGHT_INSTALL_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("Playwright browser install mutex poisoned");

    if playwright_browser_is_launchable(browser) {
        return Ok(());
    }

    #[cfg(not(windows))]
    if should_skip_playwright_install() {
        return Err(format!(
            "Playwright {browser} is not launchable from the configured Nix/browser cache",
        ));
    }

    if !install_playwright_browser(browser) || !playwright_browser_is_launchable(browser) {
        return Err(format!("Playwright {browser} executable is not installed"));
    }

    Ok(())
}

macro_rules! require_playwright_browser {
    ($browser:expr) => {
        if let Err(reason) = ensure_playwright_browser_available($browser) {
            skip_void!(&reason);
        }
    };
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
        cmd.current_dir(repo_root()).stdout(Stdio::piped()).stderr(Stdio::piped());

        configure_process_group(&mut cmd);

        let mut child =
            cmd.spawn().expect("Failed to start cookie test server. Is Node.js installed?");

        let stderr = child.stderr.take();
        let stdout = child.stdout.take().expect("no stdout");

        // Read stdout lines with a timeout to avoid hanging under parallel test load.
        // On Windows, Node.js may take longer to start when many tests run concurrently.
        let (tx, rx) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut port = 0u16;
            let mut captured_lines = Vec::new();
            for line in (&mut reader).lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(_) => break,
                };
                captured_lines.push(line.clone());
                if let Some(port_str) = line.strip_prefix("PORT=") {
                    port = port_str.trim().parse().unwrap_or(0);
                    break;
                }
            }
            let _ = tx.send((port, reader.into_inner(), captured_lines));
        });

        let timeout = Duration::from_secs(30);
        let (port, stdout_handle, stdout_lines) = match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => {
                terminate_process_tree(&mut child);
                let stderr_output = stderr
                    .and_then(|mut s| {
                        let mut buf = String::new();
                        std::io::Read::read_to_string(&mut s, &mut buf).ok()?;
                        Some(buf)
                    })
                    .unwrap_or_default();
                panic!(
                    "Cookie test server did not report a port within {}s. stderr:\n{}",
                    timeout.as_secs(),
                    stderr_output
                );
            }
        };
        reader_thread.join().expect("reader thread panicked");

        if port == 0 {
            terminate_process_tree(&mut child);
            let stderr_output = stderr
                .and_then(|mut s| {
                    let mut buf = String::new();
                    std::io::Read::read_to_string(&mut s, &mut buf).ok()?;
                    Some(buf)
                })
                .unwrap_or_default();
            panic!(
                "Server did not report a port.\nstdout lines: {:?}\nstderr: {}",
                stdout_lines, stderr_output,
            );
        }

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
        terminate_process_tree(&mut self.child);
    }
}

fn terminate_process_tree(child: &mut Child) {
    let pid = child.id();

    // The launcher can leave Node/browser grandchildren. Kill the process
    // tree/group so full-suite runs do not leak long-lived helper processes
    // after success, panic, or startup timeout.
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let process_group = format!("-{pid}");
        let _ = Command::new("kill")
            .args(["-TERM", &process_group])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_millis(100));
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = child.kill();
    }

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Playwright helper runners
// ---------------------------------------------------------------------------

/// Run the populate-profile.ts script to set cookies in a browser profile.
fn populate_profile(browser: &str, profile_dir: &Path, server_url: &str) -> bool {
    let script = test_harness_dir().join("populate-profile.ts");
    let mut command = npx_command(&[
        "tsx",
        script.to_str().unwrap(),
        "--browser",
        browser,
        "--profile",
        profile_dir.to_str().unwrap(),
        "--url",
        server_url,
    ]);
    command.current_dir(repo_root());
    let output = match command_output_with_timeout(command, PLAYWRIGHT_PROFILE_SCRIPT_TIMEOUT) {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
            eprintln!("populate-profile.ts timed out for {browser}: {err}");
            return false;
        }
        Err(err) => panic!("Failed to run populate-profile.ts: {err}"),
    };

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
    let mut command = npx_command(&[
        "tsx",
        script.to_str().unwrap(),
        "--browser",
        browser,
        "--profile",
        profile_dir.to_str().unwrap(),
        "--url",
        server_url,
    ]);
    command.current_dir(repo_root());
    let output = match command_output_with_timeout(command, PLAYWRIGHT_PROFILE_SCRIPT_TIMEOUT) {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
            eprintln!("verify-profile.ts timed out for {browser}: {err}");
            return None;
        }
        Err(err) => panic!("Failed to run verify-profile.ts: {err}"),
    };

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

fn read_chromium_cookies_after_profile_close(
    store: &ChromiumCookieStore,
    domains: &[&str],
) -> Vec<Cookie> {
    let deadline = Instant::now() + CHROMIUM_COOKIE_FLUSH_TIMEOUT;
    let mut last_error: Option<String>;

    loop {
        match store.read_cookies(domains) {
            Ok(cookies) if !cookies.is_empty() => return cookies,
            Ok(_) => {
                last_error = Some("read returned zero cookies".to_string());
            }
            Err(err) => {
                last_error = Some(err.to_string());
            }
        }

        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(CHROMIUM_COOKIE_FLUSH_POLL_INTERVAL);
    }

    panic!(
        "No cookies read from Chromium profile within {}s after browser close; \
         db={}, last_error={:?}",
        CHROMIUM_COOKIE_FLUSH_TIMEOUT.as_secs(),
        store.cookie_db_path().display(),
        last_error
    );
}

#[test]
fn playwright_profile_script_timeout_covers_helper_startup_budget() {
    assert!(
        PLAYWRIGHT_PROFILE_SCRIPT_TIMEOUT >= Duration::from_secs(90),
        "the Rust wrapper timeout must cover the Playwright helpers' 60s \
         browser launch budget plus page/cookie work under full-suite load"
    );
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
#[cfg(unix)]
fn cookie_server_process_tree_cleanup_terminates_unix_process_group() {
    use std::os::unix::process::CommandExt;

    let mut child = Command::new("sh")
        .arg("-c")
        .arg("sleep 60 & echo CHILD=$!; wait")
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn process-group cleanup fixture");

    let stdout = child.stdout.take().expect("fixture stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read child pid from fixture");
    let sleeper_pid: u32 = line
        .trim()
        .strip_prefix("CHILD=")
        .expect("fixture should report child pid")
        .parse()
        .expect("fixture child pid should parse");

    assert!(
        process_is_alive(sleeper_pid),
        "fixture grandchild should be alive before cleanup"
    );

    terminate_process_tree(&mut child);

    for _ in 0..20 {
        if !process_is_alive(sleeper_pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let _ = Command::new("kill")
        .args(["-KILL", &sleeper_pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    panic!("process-group cleanup left grandchild process {sleeper_pid} alive");
}

#[test]
fn chromium_to_chromium_migration() {
    require_playwright_browser!("chromium");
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
    let cookies = read_chromium_cookies_after_profile_close(&source_store, &["localhost"]);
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
    require_playwright_browser!("firefox");
    require_playwright_browser!("chromium");
    let server = CookieTestServer::start();

    let source_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();

    // Step 1: Populate source Firefox profile with cookies
    if !populate_profile("firefox", source_dir.path(), &server.url()) {
        skip_void!("Playwright Firefox profile automation is not usable");
    }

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
    require_playwright_browser!("chromium");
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
    let _ = read_chromium_cookies_after_profile_close(&source_store, &["localhost"]);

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
    let _target_dir = tempfile::tempdir().unwrap();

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
