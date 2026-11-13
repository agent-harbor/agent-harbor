// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code uses eprintln! for diagnostic output.
#![allow(clippy::disallowed_methods)]

//! M7 browser-session capture & cross-executor migration tests.
//!
//! Two named tests from `Credential-Automation.milestones.org` §M7:
//!
//! * [`e2e_session_migrates_across_executors_and_authenticates`] — real Chromium
//!   (via Playwright, under Xvfb) establishes a session on "executor A", the
//!   Rust code captures it into a [`SessionBundle`], seals it with the vault
//!   AES-256-GCM envelope, "syncs" the sealed bytes, unseals on "executor B",
//!   injects into a fresh profile, and the protected page loads AUTHENTICATED.
//!   Self-skips (does not fail) where Playwright Chromium cannot launch.
//! * [`test_device_bound_session_flagged_non_migratable`] — a DBSC/device-bound
//!   session is detected, marked non-migratable, REFUSED for migration, routed
//!   to re-auth, and the dropped state is recorded. Pure logic; no browser.

use ah_process_output::ReliableWaitWithOutput;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use browser_credentials_migration::session::{
    DeviceBoundPolicy, Fingerprint, Migratability, MigrationRoute, SessionBundle, VerifyStatus,
    plan_migration,
};
use ci_skip_tracker::skip_void;

const SCRIPT_TIMEOUT: Duration = Duration::from_secs(90);

fn test_harness_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test-harness")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("could not find repo root")
        .to_path_buf()
}

fn npx_command(args: &[&str]) -> Command {
    let mut cmd = Command::new("npx");
    for arg in args {
        cmd.arg(arg);
    }
    cmd
}

fn find_node_command() -> Command {
    Command::new("node")
}

fn playwright_cli_path() -> PathBuf {
    repo_root().join("node_modules").join("playwright").join("cli.js")
}

fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    // No process-group equivalent is set on other platforms.
    #[cfg(not(unix))]
    let _ = command;
}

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

fn terminate_process_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_millis(100));
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Probe whether Playwright Chromium can actually launch in this environment.
fn chromium_launchable() -> bool {
    let script = r#"const { chromium } = require('playwright');
const fs = require('fs'); const os = require('os'); const path = require('path');
(async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-m7-probe-'));
  try {
    const ctx = await chromium.launchPersistentContext(dir, { headless: true, timeout: 60000, args: ['--no-sandbox'] });
    await ctx.close();
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
})().catch(e => { console.error(e.message); process.exit(1); });"#;
    let mut command = find_node_command();
    command.arg("-e").arg(script).current_dir(repo_root());
    match command_output_with_timeout(command, Duration::from_secs(20)) {
        Ok(output) => output.status.success(),
        Err(err) => {
            eprintln!("Chromium launch probe failed: {err}");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Session cookie/app test server (reuses the crate's cookie-test-server.ts)
// ---------------------------------------------------------------------------

struct SessionTestServer {
    child: Child,
    port: u16,
    _stdout: Option<std::process::ChildStdout>,
}

impl SessionTestServer {
    fn start() -> Self {
        let script = test_harness_dir().join("cookie-test-server.ts");
        let mut cmd = npx_command(&["tsx", script.to_str().unwrap()]);
        cmd.current_dir(repo_root()).stdout(Stdio::piped()).stderr(Stdio::piped());
        configure_process_group(&mut cmd);
        let mut child =
            cmd.spawn().expect("Failed to start cookie test server. Is Node.js installed?");
        let stdout = child.stdout.take().expect("no stdout");

        let (tx, rx) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut port = 0u16;
            for line in (&mut reader).lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(_) => break,
                };
                if let Some(rest) = line.strip_prefix("PORT=") {
                    port = rest.trim().parse().unwrap_or(0);
                    break;
                }
            }
            let _ = tx.send((port, reader.into_inner()));
        });

        let (port, stdout_handle) = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(result) => result,
            Err(_) => {
                terminate_process_tree(&mut child);
                panic!("session test server did not report a port within 30s");
            }
        };
        reader_thread.join().expect("reader thread panicked");
        if port == 0 {
            terminate_process_tree(&mut child);
            panic!("session test server reported no port");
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

impl Drop for SessionTestServer {
    fn drop(&mut self) {
        terminate_process_tree(&mut self.child);
    }
}

/// Run a test-harness tsx helper and return the LAST stdout line (the JSON).
fn run_helper(script: &str, args: &[&str]) -> Option<String> {
    let script_path = test_harness_dir().join(script);
    let mut full = vec!["tsx", script_path.to_str().unwrap()];
    full.extend_from_slice(args);
    let mut command = npx_command(&full);
    command.current_dir(repo_root());
    let output = match command_output_with_timeout(command, SCRIPT_TIMEOUT) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("{script} timed out: {err}");
            return None;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    eprintln!("{script} stderr:\n{stderr}");
    if !output.status.success() {
        eprintln!("{script} failed (status {:?})", output.status.code());
        return None;
    }
    stdout.lines().last().map(|s| s.to_string())
}

const SEAL_PASSPHRASE: &str = "m7-cross-executor-seal-passphrase";

// ---------------------------------------------------------------------------
// Test 1: cross-executor migration (real Chromium; self-skips if unavailable)
// ---------------------------------------------------------------------------

#[test]
fn e2e_session_migrates_across_executors_and_authenticates() {
    if playwright_cli_path().exists() && !chromium_launchable() {
        skip_void!("Playwright Chromium is not launchable in this environment");
    }
    if !playwright_cli_path().exists() {
        skip_void!("Playwright is not installed (node_modules/playwright missing)");
    }

    let server = SessionTestServer::start();
    let profile_a = tempfile::tempdir().unwrap();

    // Executor A: establish + capture the session.
    let captured = match run_helper(
        "capture-session.ts",
        &[
            "--browser",
            "chromium",
            "--profile",
            profile_a.path().to_str().unwrap(),
            "--url",
            &server.url(),
        ],
    ) {
        Some(json) => json,
        None => skip_void!("capture-session helper could not run (Chromium unavailable)"),
    };
    let storage_state: serde_json::Value =
        serde_json::from_str(&captured).expect("capture must emit storageState JSON");

    let bundle = SessionBundle::from_storage_state(
        &storage_state,
        "executor-a",
        Fingerprint::default(),
        &DeviceBoundPolicy::default(),
    )
    .expect("normalize storageState into a SessionBundle");

    assert_eq!(
        bundle.migratability,
        Migratability::Migratable,
        "a plain localhost session must be migratable"
    );
    assert!(
        bundle.cookies.iter().any(|c| c.name == "ah_session_tok"),
        "the session cookie must be captured; got {:?}",
        bundle.cookies.iter().map(|c| &c.name).collect::<Vec<_>>()
    );
    let decision = plan_migration(&bundle);
    assert!(
        decision.allowed,
        "migratable session must be allowed to inject"
    );

    // Seal → "sync" → unseal on executor B (real vault AES-256-GCM envelope).
    let sealed = bundle.seal(SEAL_PASSPHRASE).expect("seal bundle");
    assert!(
        !String::from_utf8_lossy(&sealed).contains("ah_session_tok"),
        "sealed bytes must not expose cleartext cookie names"
    );
    let mut migrated =
        SessionBundle::unseal(&sealed, SEAL_PASSPHRASE).expect("unseal on executor B");

    // Executor B: inject into a fresh profile + verifyLogin against the mock.
    let ss_file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        ss_file.path(),
        serde_json::to_vec(&migrated.to_storage_state()).unwrap(),
    )
    .unwrap();

    let injected = match run_helper(
        "inject-session.ts",
        &[
            "--browser",
            "chromium",
            "--storage-state",
            ss_file.path().to_str().unwrap(),
            "--url",
            &server.url(),
        ],
    ) {
        Some(json) => json,
        None => skip_void!("inject-session helper could not run (Chromium unavailable)"),
    };
    let result: serde_json::Value =
        serde_json::from_str(&injected).expect("inject must emit verify JSON");

    let authenticated = result.get("authenticated").and_then(|v| v.as_bool()).unwrap_or(false);
    // Enforce the verify-fail-discard rule: only a passing verifyLogin keeps the
    // migrated session.
    migrated.record_verify(authenticated);
    assert!(
        authenticated,
        "the injected session must load the protected page AUTHENTICATED; got {result}"
    );
    assert_eq!(migrated.provenance.verify_status, VerifyStatus::Verified);

    eprintln!("M7 cross-executor migration: PASSED (authenticated on executor B)");
}

// ---------------------------------------------------------------------------
// Test 2 (the crux): device-bound sessions are detected, refused, recorded.
// ---------------------------------------------------------------------------

#[test]
fn test_device_bound_session_flagged_non_migratable() {
    let policy = DeviceBoundPolicy::default();

    // (a) A DBSC-default-on provider origin (Google/Gemini): device-bound by
    // policy. Detection runs through the real capture-normalization path.
    let google_state = serde_json::json!({
        "cookies": [
            {"name": "SID", "value": "secret", "domain": ".google.com", "path": "/", "expires": 9999999999.0},
            {"name": "SAPISID", "value": "secret2", "domain": ".google.com", "path": "/", "expires": 9999999999.0}
        ],
        "origins": [
            {"origin": "https://accounts.google.com", "localStorage": []},
            {"origin": "https://gemini.google.com", "localStorage": []}
        ]
    });
    let google = SessionBundle::from_storage_state(
        &google_state,
        "executor-a",
        Fingerprint::default(),
        &policy,
    )
    .expect("normalize google storageState");

    assert_eq!(
        google.migratability,
        Migratability::DeviceBound,
        "a Google/Gemini session is DBSC-default-on and must be device-bound"
    );
    let decision = plan_migration(&google);
    assert!(!decision.allowed, "device-bound migration must be REFUSED");
    assert_eq!(
        decision.route,
        MigrationRoute::ReauthOnTarget,
        "a refused device-bound session must be routed to re-auth on the target"
    );
    assert!(
        !google.dropped.is_empty(),
        "the device-bound (dropped) state must be RECORDED, not silently dropped"
    );
    assert!(
        google.dropped.iter().any(|d| d.reason.to_lowercase().contains("dbsc")),
        "the recorded reason must name DBSC; got {:?}",
        google.dropped
    );

    // A refused bundle must still refuse after a seal/unseal round trip (the
    // verdict travels with the sealed object, so a sync cannot launder it).
    let sealed = google.seal(SEAL_PASSPHRASE).expect("seal device-bound bundle");
    let reloaded = SessionBundle::unseal(&sealed, SEAL_PASSPHRASE).expect("unseal");
    assert_eq!(reloaded.migratability, Migratability::DeviceBound);
    assert!(!plan_migration(&reloaded).allowed);
    assert!(
        !reloaded.dropped.is_empty(),
        "dropped state survives sealing/sync"
    );

    // (b) An explicit DBSC session-cookie marker on an otherwise-arbitrary
    // origin is also detected (not only the policy list).
    let marker_state = serde_json::json!({
        "cookies": [
            {"name": "__Secure-DBSC-session", "value": "bound", "domain": "app.example.com", "path": "/", "expires": 9999999999.0}
        ],
        "origins": [{"origin": "https://app.example.com", "localStorage": []}]
    });
    let marker = SessionBundle::from_storage_state(
        &marker_state,
        "executor-a",
        Fingerprint::default(),
        &policy,
    )
    .expect("normalize DBSC-marker storageState");
    assert_eq!(marker.migratability, Migratability::DeviceBound);
    assert!(!plan_migration(&marker).allowed);

    // (c) Contrast: a plain session on a non-DBSC origin IS migratable, proving
    // the refusal is specific to device-bound sessions, not a blanket refusal.
    let plain_state = serde_json::json!({
        "cookies": [
            {"name": "ah_session_tok", "value": "authenticated", "domain": "app.example.com", "path": "/", "expires": 9999999999.0}
        ],
        "origins": [{"origin": "https://app.example.com", "localStorage": []}]
    });
    let plain = SessionBundle::from_storage_state(
        &plain_state,
        "executor-a",
        Fingerprint::default(),
        &policy,
    )
    .expect("normalize plain storageState");
    assert_eq!(plain.migratability, Migratability::Migratable);
    assert!(plan_migration(&plain).allowed);
}
