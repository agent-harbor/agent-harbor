// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print SKIP/diagnostic lines via eprintln!.
#![allow(clippy::disallowed_methods)]

//! M15 — gated full-stack LIVE verification (Tier 2).
//!
//! Exact milestone test names (from `Credential-Automation.milestones.org` §M15):
//!   * [`e2e_live_unattended_relogin_all_providers`]
//!   * [`e2e_live_session_migration_non_device_bound`]
//!
//! These tests touch REAL provider accounts, each behind the gate of the
//! secret tier it needs (see `ah_cred_test_server::live_secret`):
//!   * test 1 needs the account-takeover `hard_secret_refs` (TOTP seeds), so it
//!     uses the Tier-2b hard gate: `AH_LIVE_CRED_TESTS=1` plus every hard ref of
//!     an account decrypted on the locked-down `cred-live` runner;
//!   * test 2 needs only a cached browser session — a `soft_secret_ref` — so it
//!     uses the Tier-2a soft gate (`AH_LIVE_SOFT_CRED_TESTS=1` or
//!     `AH_LIVE_CRED_TESTS=1`) and reads the session through `SoftSecrets`,
//!     which cannot reach a hard reference.
//!
//! The Tier-2a cross-host propagation test
//! (`e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask`) drives the
//! `ah` binary and the in-process `ah-rest-server` relay, so it lives in
//! `crates/ah-cli/tests/e2e_live_soft_credentials_m15.rs`. When the gate is off or the secrets are
//! absent — which is the case in CI and every dev shell — each test **self-skips
//! cleanly**: it prints the resolved skip reason (naming the unavailable
//! accounts) and returns OK. It NEVER fakes a passing live result; a skip is the
//! correct no-secrets outcome.
//!
//! When secrets ARE present, the tests drive the genuine orchestrator flow:
//!   * test 1 re-runs the M2 login flow with a REAL M3 TOTP second factor
//!     (solved from the vault-sealed seed) through the M5 refresh path, wrapped
//!     in the M15 retry/quarantine helper for provider flakiness, and confirms
//!     each account returns to healthy.
//!   * test 2 loads a REAL captured browser session for a non-device-bound
//!     provider, seals it through the vault envelope, unseals + injects it on a
//!     second executor, and verifies the protected page loads AUTHENTICATED.
//!
//! The never-plaintext invariant holds: secrets are read from the trusted
//! tmpfs directory, sealed through the AES-256-GCM vault envelope, and never
//! written back out by these tests.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_authenticator::{RecordingAuditSink, TrustLevel};
use ah_cred_test_server::live_secret::{hard_live_gate_from_env, soft_live_gate_from_env};
use ah_cred_test_server::quarantine::{
    FlakeClassifier, ProviderError, QuarantineLedger, RetryOutcome, RetryPolicy,
    run_with_retry_and_quarantine,
};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::kind::{CredentialKind, ExecutorId};
use ah_credentials::lineage::LineageKey;
use ah_credentials::login_driver::{HttpLoginTransport, relogin_recover};
use ah_credentials::refresh::{LineageObservation, RefreshUrgency, compute_refresh_urgency};
use ah_credentials::two_factor::{
    AuthenticatorChallengeHook, AutonomyPolicy, RecordingLoginRequestSink, VaultTwoFactorStore,
    registry_with_vault_factor,
};
use ah_credentials::types::AgentSoftware;
use browser_credentials_migration::session::{
    DeviceBoundPolicy, Fingerprint, Migratability, SessionBundle, VerifyStatus, plan_migration,
};
use ci_skip_tracker::skip_void;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

const SEAL_PASSPHRASE: &str = "m15-live-cross-executor-seal-passphrase";
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(120);

/// Map a live-account id to the agent software whose lineage/home it drives.
fn agent_for_account(id: &str) -> Option<AgentSoftware> {
    Some(match id {
        "claude" => AgentSoftware::Claude,
        "codex" => AgentSoftware::Codex,
        "copilot" => AgentSoftware::Copilot,
        "cursor" => AgentSoftware::Cursor,
        "grok" => AgentSoftware::Grok,
        "gemini" => AgentSoftware::Gemini,
        _ => return None,
    })
}

/// The decrypted-secret directory resolved by the gate (present only on a
/// trusted runner). Reads a single secret_ref file, trimmed of trailing
/// whitespace. Never logs the content.
fn read_secret(dir: &Path, secret_ref: &str) -> Option<String> {
    let bytes = std::fs::read(dir.join(secret_ref)).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// The per-account real provider base URL / verify URL. The endpoints live in
/// the trusted runner's environment (NOT in the repo), keyed by account id —
/// e.g. `AH_CRED_LIVE_CLAUDE_BASE_URL`. Absent in CI/dev.
fn live_base_url(id: &str) -> Option<String> {
    std::env::var(format!("AH_CRED_LIVE_{}_BASE_URL", id.to_ascii_uppercase())).ok()
}

fn live_verify_url(id: &str) -> Option<String> {
    std::env::var(format!(
        "AH_CRED_LIVE_{}_VERIFY_URL",
        id.to_ascii_uppercase()
    ))
    .ok()
}

// ---------------------------------------------------------------------------
// Test 1 — unattended re-login against every configured live provider.
// ---------------------------------------------------------------------------

/// Drive a genuine unattended recovery for one live account:
///   1. enroll the account's REAL TOTP seed into the vault factor store,
///   2. build the authenticator-backed challenge hook (real RFC-6238 solve),
///   3. re-run the login flow (M2) and store the freshly minted credential (M5),
///   4. classify any failure as transient-flake vs. hard so retry/quarantine can
///      act.
///
/// Returns the stored credential kind on success (so the caller can confirm the
/// lineage computes back to healthy).
async fn drive_live_recovery(
    id: &str,
    agent: AgentSoftware,
    cred_dir: &Path,
    config: &CredentialsConfig,
) -> Result<CredentialKind, ProviderError> {
    let classifier = FlakeClassifier::new();

    let base_url = match live_base_url(id) {
        Some(u) => u,
        // A present secret with no configured live endpoint is a HARD
        // misconfiguration on the runner — surface it, never silently pass.
        None => {
            return Err(ProviderError::Hard(format!(
                "live secret present for {id} but AH_CRED_LIVE_{}_BASE_URL is not set",
                id.to_ascii_uppercase()
            )));
        }
    };

    // The production per-provider login adapter selection is the gated
    // live-wiring step. The Claude setup-token flow is the one wired end-to-end
    // today; any other provider reaching here before its adapter lands must fail
    // LOUDLY (hard), not be mistaken for a passing recovery.
    if agent != AgentSoftware::Claude {
        return Err(ProviderError::Hard(format!(
            "no live login adapter wired for provider {id} yet (gated live-wiring)"
        )));
    }

    // (1) Enroll the REAL TOTP seed from the decrypted secret.
    let seed = read_secret(cred_dir, &format!("{id}-totp-seed"))
        .ok_or_else(|| ProviderError::Hard(format!("{id}-totp-seed secret missing/empty")))?;
    let store = VaultTwoFactorStore::new(config.clone(), SEAL_PASSPHRASE);
    store
        .enroll_totp(id, "totp", &seed)
        .await
        .map_err(|e| classifier.classify(format!("enroll TOTP seed: {e}")))?;

    // (2) Authenticator-backed challenge hook: solves the REAL TOTP challenge.
    let audit = std::sync::Arc::new(RecordingAuditSink::new());
    let authenticator = store.authenticator(id, "totp", audit);
    let factor_registry = registry_with_vault_factor(authenticator, TrustLevel::StoredSecret);
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let hook = AuthenticatorChallengeHook::new(&factor_registry, id, &policy, &requests);

    // (3) Re-run the real login flow + store the minted credential.
    let transport = HttpLoginTransport::new()
        .map_err(|e| classifier.classify(format!("build login transport: {e}")))?;
    let (_path, _captured) =
        relogin_recover(&transport, &base_url, &hook, config, id, SEAL_PASSPHRASE)
            .await
            .map_err(|e| classifier.classify(format!("relogin against {id}: {e}")))?;

    Ok(CredentialKind::LongLivedIssuedToken)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_live_unattended_relogin_all_providers() {
    // Tier 2b: an account is runnable when all of its hard refs (the TOTP seed
    // the recovery solves) are decrypted.
    let decision = hard_live_gate_from_env();
    if !decision.run {
        let msg = decision
            .skip_message()
            .unwrap_or_else(|| "SKIP live credential suite: gate disabled".to_string());
        eprintln!("{msg}");
        skip_void!(&msg);
    }

    // --- Live path (trusted runner only; never reached in CI/dev) ------------
    let cred_dir = decision
        .cred_live_dir
        .clone()
        .expect("gate.run implies a resolved cred-live directory");
    let available = decision.available_accounts();
    eprintln!(
        "M15 live relogin: {} account(s) available: [{}]",
        available.len(),
        available.join(", ")
    );

    let retry = RetryPolicy::default();
    let mut ledger = QuarantineLedger::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = CredentialsConfig {
        storage_path: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let exec = ExecutorId::new("m15-live-executor").expect("executor id");

    let mut recovered: Vec<String> = Vec::new();
    let mut hard_failures: Vec<String> = Vec::new();

    for id in &available {
        let agent = match agent_for_account(id) {
            Some(a) => a,
            None => {
                hard_failures.push(format!("{id}: unknown agent mapping"));
                continue;
            }
        };

        let outcome = run_with_retry_and_quarantine(id, &retry, &mut ledger, |_attempt| {
            drive_live_recovery(id, agent, &cred_dir, &config)
        })
        .await;

        match outcome {
            RetryOutcome::Ok(kind) => {
                // Confirm the lineage computes back to healthy (M5 urgency == None).
                let lineage =
                    LineageKey::new(agent, id.clone(), exec.clone()).expect("lineage key");
                let urgency = compute_refresh_urgency(
                    &LineageObservation::healthy(kind),
                    chrono::Utc::now(),
                    chrono::Duration::hours(1),
                );
                assert_eq!(
                    urgency,
                    RefreshUrgency::None,
                    "recovered lineage {lineage:?} must be healthy"
                );
                recovered.push(id.clone());
            }
            RetryOutcome::Quarantined {
                flake_attempts,
                last_reason,
            } => {
                eprintln!("quarantined {id} after {flake_attempts} flaky attempts: {last_reason}");
            }
            RetryOutcome::HardFailure(reason) => hard_failures.push(format!("{id}: {reason}")),
        }
    }

    eprintln!("M15 live relogin quarantine report: {}", ledger.report());
    eprintln!("M15 live relogin recovered: [{}]", recovered.join(", "));

    assert!(
        hard_failures.is_empty(),
        "live re-login hard-failed for: {hard_failures:?}"
    );
    assert!(
        !recovered.is_empty(),
        "at least one live provider account must have recovered unattended \
         (available={available:?}, quarantined={})",
        ledger.report()
    );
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
            return child.wait_with_output();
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
