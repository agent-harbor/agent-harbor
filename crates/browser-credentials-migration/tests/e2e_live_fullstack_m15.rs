// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print SKIP/diagnostic lines via eprintln!.
#![allow(clippy::disallowed_methods)]

//! M15 — gated full-stack LIVE verification: real cross-executor session
//! migration (Tier 2a).
//!
//! Exact milestone test name (from `Credential-Automation.milestones.org` §M15):
//!   * [`e2e_live_session_migration_non_device_bound`]
//!
//! The Tier-2b hard-credential recovery gate
//! (`e2e_live_unattended_relogin_all_providers`) moved to
//! `crates/ah-cli/tests/e2e_live_hard_recovery_m15.rs`: it drives the `ah`
//! binary (the production recovery path), which a test of this package cannot
//! name. The Tier-2a cross-host propagation test
//! (`e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask`) lives in
//! `crates/ah-cli/tests/e2e_live_soft_credentials_m15.rs` for the same reason.
//!
//! This test needs only a cached browser session — a `soft_secret_ref` — so it
//! uses the Tier-2a soft gate (`AH_LIVE_SOFT_CRED_TESTS=1` or
//! `AH_LIVE_CRED_TESTS=1`) and reads the session through `SoftSecrets`, which
//! cannot reach a hard reference. When the gate is off or the secret is absent
//! — which is the case in CI and every dev shell — it **self-skips cleanly**:
//! it prints the resolved skip reason and returns OK. It NEVER fakes a passing
//! live result; a skip is the correct no-secrets outcome.
//!
//! When the secret IS present, the test loads a REAL captured browser session
//! for a non-device-bound provider, seals it through the vault envelope,
//! unseals + injects it on a second executor, and verifies the protected page
//! loads AUTHENTICATED, wrapped in the M15 retry/quarantine helper for
//! provider flakiness.
//!
//! The never-plaintext invariant holds: secrets are read from the trusted
//! tmpfs directory, sealed through the vault envelope, and never written back
//! out by this test.

use ah_process_output::ReliableWaitWithOutput;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_cred_test_server::live_secret::soft_live_gate_from_env;
use ah_cred_test_server::quarantine::{
    FlakeClassifier, ProviderError, QuarantineLedger, RetryOutcome, RetryPolicy,
    run_with_retry_and_quarantine,
};
use browser_credentials_migration::session::{
    DeviceBoundPolicy, Fingerprint, Migratability, SessionBundle, VerifyStatus, plan_migration,
};
use ci_skip_tracker::skip_void;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

const SEAL_PASSPHRASE: &str = "m15-live-cross-executor-seal-passphrase";
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(120);

/// The per-account real provider verify URL. The endpoints live in the trusted
/// runner's environment (NOT in the repo), keyed by account id — e.g.
/// `AH_CRED_LIVE_CURSOR_VERIFY_URL`. Absent in CI/dev.
fn live_verify_url(id: &str) -> Option<String> {
    std::env::var(format!(
        "AH_CRED_LIVE_{}_VERIFY_URL",
        id.to_ascii_uppercase()
    ))
    .ok()
}

// ---------------------------------------------------------------------------
// Test 2 — real cross-executor session migration for a non-device-bound provider.
// ---------------------------------------------------------------------------

/// The non-device-bound provider whose captured browser session we migrate. The
/// live registry stores Cursor's session under `cursor-browser-session`; Cursor
/// is password-based (NOT DBSC/device-bound), so its session is migratable.
const MIGRATION_ACCOUNT: &str = "cursor";
const MIGRATION_SESSION_REF: &str = "cursor-browser-session";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_live_session_migration_non_device_bound() {
    // The session is a SOFT credential: the soft gate suffices, and its
    // `SoftSecrets` read path cannot reach any hard reference.
    let gate = soft_live_gate_from_env();
    if !gate.run() {
        let msg = gate
            .skip_message()
            .unwrap_or_else(|| "SKIP live credential suite: gate disabled".to_string());
        eprintln!("{msg}");
        skip_void!(&msg);
    }

    // The non-device-bound migration target must itself be available.
    let session_ref = gate.secrets().and_then(|s| s.get(MIGRATION_SESSION_REF));
    let Some(session_ref) = session_ref else {
        let msg = format!(
            "SKIP live session migration: no live session for non-device-bound \
             provider '{MIGRATION_ACCOUNT}' ({MIGRATION_SESSION_REF} unavailable)"
        );
        eprintln!("{msg}");
        skip_void!(&msg);
    };

    // --- Live path (trusted runner only; never reached in CI/dev) ------------
    // Load the REAL captured storageState for the non-device-bound provider.
    let raw = gate
        .secrets()
        .expect("a running soft gate exposes its secrets")
        .read(session_ref)
        .expect("cursor-browser-session secret readable (reported present)");
    let storage_state: serde_json::Value =
        serde_json::from_str(raw.expose()).expect("captured session must be storageState JSON");

    // Executor A -> SessionBundle; must be migratable (non-device-bound).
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
        "the chosen provider must be non-device-bound (got {:?})",
        bundle.migratability
    );
    assert!(
        plan_migration(&bundle).allowed,
        "a migratable session must be allowed to inject"
    );

    // Seal -> "sync" -> unseal on executor B (real vault AES-256-GCM envelope).
    let sealed = bundle.seal(SEAL_PASSPHRASE).expect("seal bundle");
    let mut migrated =
        SessionBundle::unseal(&sealed, SEAL_PASSPHRASE).expect("unseal on executor B");

    // Inject on executor B + verify against the REAL provider, wrapped in the
    // retry/quarantine helper for provider flakiness.
    let verify_url = live_verify_url(MIGRATION_ACCOUNT)
        .expect("AH_CRED_LIVE_CURSOR_VERIFY_URL set on the trusted runner");
    let ss_json = serde_json::to_vec(&migrated.to_storage_state()).expect("serialize storageState");

    let retry = RetryPolicy::default();
    let mut ledger = QuarantineLedger::new();
    let classifier = FlakeClassifier::new();
    let outcome =
        run_with_retry_and_quarantine(MIGRATION_ACCOUNT, &retry, &mut ledger, |_attempt| {
            let ss_json = ss_json.clone();
            let verify_url = verify_url.clone();
            let classifier = classifier.clone();
            async move {
                match inject_and_verify(&ss_json, &verify_url) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(ProviderError::Hard(
                        "injected session did NOT authenticate on executor B".to_string(),
                    )),
                    Err(e) => Err(classifier.classify(format!("inject/verify: {e}"))),
                }
            }
        })
        .await;

    match outcome {
        RetryOutcome::Ok(()) => {
            migrated.record_verify(true);
            assert_eq!(migrated.provenance.verify_status, VerifyStatus::Verified);
            eprintln!(
                "M15 live session migration ({MIGRATION_ACCOUNT}): PASSED (authenticated on executor B)"
            );
        }
        RetryOutcome::Quarantined {
            flake_attempts,
            last_reason,
        } => {
            eprintln!(
                "SKIP-equivalent: {MIGRATION_ACCOUNT} session verify was flaky \
                 ({flake_attempts} attempts: {last_reason}); quarantined: {}",
                ledger.report()
            );
            // A quarantined provider is explicitly NOT a pass; but it is also not
            // a product failure. Record the migrated session as unverified so it
            // is discarded per the verify-fail-discard rule.
            migrated.record_verify(false);
            panic!(
                "live session migration could not be verified for {MIGRATION_ACCOUNT} \
                 (provider flakiness): {}",
                ledger.report()
            );
        }
        RetryOutcome::HardFailure(reason) => {
            migrated.record_verify(false);
            panic!("live session migration failed for {MIGRATION_ACCOUNT}: {reason}");
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal Playwright inject+verify harness (live path only).
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("could not find repo root")
        .to_path_buf()
}

fn test_harness_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test-harness")
}

fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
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
    let _ = pid;
    let _ = child.kill();
    let _ = child.wait();
}

/// Inject the (unsealed) storageState into a fresh Chromium profile via the
/// crate's `inject-session.ts` helper and verify it loads the protected page
/// AUTHENTICATED against the real provider verify URL. Returns the helper's
/// `authenticated` boolean.
fn inject_and_verify(storage_state_json: &[u8], verify_url: &str) -> std::io::Result<bool> {
    let ss_file = tempfile::NamedTempFile::new()?;
    std::fs::write(ss_file.path(), storage_state_json)?;

    let script = test_harness_dir().join("inject-session.ts");
    let mut command = Command::new("npx");
    command
        .arg("tsx")
        .arg(script)
        .arg("--browser")
        .arg("chromium")
        .arg("--storage-state")
        .arg(ss_file.path())
        .arg("--url")
        .arg(verify_url)
        .current_dir(repo_root());

    let output = command_output_with_timeout(command, SCRIPT_TIMEOUT)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.is_empty() {
        eprintln!("inject-session.ts stderr:\n{stderr}");
    }
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "inject-session.ts failed (status {:?})",
            output.status.code()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout.lines().last().unwrap_or_default();
    let result: serde_json::Value = serde_json::from_str(last)
        .map_err(|e| std::io::Error::other(format!("inject helper emitted non-JSON: {e}")))?;
    Ok(result.get("authenticated").and_then(|v| v.as_bool()).unwrap_or(false))
}
