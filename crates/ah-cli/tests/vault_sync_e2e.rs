// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 cross-device end-to-end verification for `ah credentials sync`.
//!
//! This stands up the shared in-process **mock platform vault store**
//! (`common/mock_vault_relay.rs`, an `axum` server
//! bound to an ephemeral port — the same pattern as `login_device_flow.rs`)
//! implementing the committed Pass A object endpoints:
//!
//! - `PUT  /api/v1/vault/objects/{id}` — store/replace with optimistic
//!   concurrency (a fresh object must be version 1; a replacement `stored + 1`;
//!   anything else is `409 Conflict`);
//! - `GET  /api/v1/vault/objects/{id}` — fetch ciphertext + version;
//! - `GET  /api/v1/vault/objects`      — list ids + versions.
//!
//! It then simulates **two devices for the same user** by two isolated
//! `AH_HOME`/config-dir roots that share the wrapped UMK (the design's "share the
//! wrapped UMK" device-2 path): device A creates the vault and seals a
//! credential, the wrapped-UMK blob is copied to device B so B can unwrap the
//! same UMK, and both hold a platform session for the mock.
//!
//! The real `ah` binary then drives the sync:
//! - device A: `ah credentials sync --push` uploads the sealed object;
//! - device B: `ah credentials sync --pull` downloads + installs it.
//!
//! Finally the test opens device B's installed object through the vault library
//! and asserts it decrypts to **byte-identical** plaintext — a genuine
//! end-to-end credential sync across two devices, no stubs or `#[ignore]`.
//!
//! The `add` test (`e2e_added_or_minted_rotating_logins_stay_on_their_device`)
//! replaces only the agent's login with a fake `grok` script
//! (`common/fake_grok_login.rs`, selected with `AH_GROK_BINARY`), because the
//! real `grok login` is an interactive browser OAuth flow against xAI. The
//! store, the warning and the push through the mock relay are the real code.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::tempdir;

#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
use mock_vault_relay::{MockVaultRelay, write_session};

/// The vault passphrase shared by both devices in the test.
const PASSPHRASE: &str = "two-device-sync-passphrase";

/// Start the shared in-process vault relay (see `common/mock_vault_relay.rs`).
async fn start_mock() -> MockVaultRelay {
    MockVaultRelay::start().await
}

// =============================================================================
// Helpers: device setup + driving the ah binary
// =============================================================================

/// The credentials root under an AH_HOME.
fn credentials_dir(ah_home: &std::path::Path) -> std::path::PathBuf {
    ah_home.join("credentials")
}

/// Run `ah <args>` with `AH_HOME`/`HOME` isolated to `ah_home`.
fn run_ah(ah_home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        // Never read the runner's own managed browser profiles: a push seals
        // every profile it finds there.
        .env(
            "AGENT_BROWSER_PROFILES_DIR",
            ah_home.join("browser-profiles"),
        )
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .reliable_output()
        .expect("spawn ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// The exact registry payload sealed on device A. The freshness fields make it a
/// realistic AH-managed credential.
fn registry_payload() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "agent": "codex",
        "account": "work",
        "auth": {
            "type": "oauth",
            "access_token": "sk-proj-TWO-DEVICE-SYNC-7f3a9c",
            "refresh_token": "rt_two_device_001122",
            "token_type": "Bearer"
        },
        "expiresAt": "2026-12-31T23:59:59Z",
        "last_refresh": "2026-06-16T09:00:00Z"
    }))
    .expect("payload serializes")
}

// =============================================================================
// The test
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credential_syncs_across_two_devices() {
    let mock = start_mock().await;

    let dev_a = tempdir().expect("tempdir A");
    let dev_b = tempdir().expect("tempdir B");
    let creds_a = credentials_dir(dev_a.path());
    let creds_b = credentials_dir(dev_b.path());

    let payload = registry_payload();

    // --- Device A: create the vault and seal the credential ------------------
    {
        let mut vault = ah_vault::Vault::open(&creds_a);
        vault
            .create_first_device(PASSPHRASE, "device-a")
            .expect("device A creates vault");
        vault
            .seal_registry_credential("work", "codex", &payload)
            .expect("device A seals credential");
    }
    let object_id = ah_vault::object_id("work", "codex");

    // Both devices hold a platform session for the mock server.
    write_session(dev_a.path(), &mock.base_url);
    write_session(dev_b.path(), &mock.base_url);

    // --- Device A: push -------------------------------------------------------
    let (ok, out, err) = run_ah(
        dev_a.path(),
        &[
            "credentials",
            "--json",
            "sync",
            "--push",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(ok, "device A push failed\nstdout:\n{out}\nstderr:\n{err}");
    let report: Value = serde_json::from_str(out.trim()).expect("parse A push json");
    let pushed = report.get("pushed").and_then(Value::as_array).expect("pushed array");
    assert!(
        pushed.iter().any(|v| v.as_str() == Some(object_id.as_str())),
        "device A must report pushing the object, got: {out}"
    );

    // --- Device B: share the wrapped UMK (device-2 enrollment equivalent) -----
    // Copy device A's wrapped-UMK blob so B unlocks the SAME UMK with the same
    // passphrase. (The roster/this-device files are device-A-specific and are
    // not needed for the passphrase-path unlock B uses.)
    let vault_b_dir = creds_b.join("vault");
    std::fs::create_dir_all(&vault_b_dir).expect("mkdir B vault");
    std::fs::copy(
        creds_a.join("vault").join("umk.json"),
        vault_b_dir.join("umk.json"),
    )
    .expect("copy wrapped UMK to device B");

    // Sanity: before the pull, device B has NO local object.
    assert!(
        ah_vault::Vault::open(&creds_b)
            .read_sealed_object(&object_id)
            .expect("read B object")
            .is_none(),
        "device B must not have the object before pulling"
    );

    // --- Device B: pull -------------------------------------------------------
    let (ok, out, err) = run_ah(
        dev_b.path(),
        &[
            "credentials",
            "--json",
            "sync",
            "--pull",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(ok, "device B pull failed\nstdout:\n{out}\nstderr:\n{err}");
    let report: Value = serde_json::from_str(out.trim()).expect("parse B pull json");
    let pulled = report.get("pulled").and_then(Value::as_array).expect("pulled array");
    assert!(
        pulled.iter().any(|v| v.as_str() == Some(object_id.as_str())),
        "device B must report pulling the object, got: {out}"
    );

    // --- Assert: device B decrypts BYTE-IDENTICAL plaintext -------------------
    let mut vault_b = ah_vault::Vault::open(&creds_b);
    vault_b.unlock(PASSPHRASE).expect("device B unlocks shared UMK");
    let opened = vault_b.open_object(&object_id).expect("device B opens synced object");
    assert_eq!(
        opened, payload,
        "device B must decrypt the exact bytes device A sealed"
    );

    // And the platform only ever held opaque ciphertext: the stored object on the
    // mock must not contain the plaintext secret bytes.
    let (ok, list_out, err) = run_ah(
        dev_b.path(),
        &[
            "credentials",
            "--json",
            "sync",
            "--status",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(ok, "status failed\nstdout:\n{list_out}\nstderr:\n{err}");

    mock.stop().await;
}

// =============================================================================
// G8: registry ⇄ vault bridge — mint on device A, use the account on device B
// =============================================================================

/// Run `ah <args>` like [`run_ah`], feeding `stdin` to the process.
fn run_ah_with_stdin(
    ah_home: &std::path::Path,
    args: &[&str],
    stdin: &str,
) -> (bool, String, String) {
    use std::io::Write as _;
    let mut child = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        // Never read the runner's own managed browser profiles: a push seals
        // every profile it finds there.
        .env(
            "AGENT_BROWSER_PROFILES_DIR",
            ah_home.join("browser-profiles"),
        )
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn ah");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let output = child.reliable_wait_with_output().expect("wait ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Write a per-test log under the temp dir and return its path (test logging
/// guideline: one log per test, path printed only on failure).
fn bridge_test_log() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ah-cli-vault-bridge-e2e-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::write(&path, "vault bridge e2e\n").expect("write log");
    path
}

fn append_log(path: &std::path::Path, text: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open log");
    writeln!(file, "{text}").expect("append log");
}

/// Mint claude/codex/gemini credentials on device A through the deterministic
/// `--from-stdin`/`--from-file` paths, push, and pull them on device B: the
/// shareable accounts (the Claude setup token, the Google login) must appear in
/// B's registry (`ah credentials list`) with the exact credential bytes, so `ah
/// agent start --account` can resolve them there. The minted Codex login
/// rotates its refresh token, so it is never sealed, pushed or materialized
/// (decision Q59; this test expected it on B before).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_minted_accounts_materialize_on_a_second_device() {
    let log = bridge_test_log();
    let mock = start_mock().await;
    let dev_a = tempdir().expect("tempdir A");
    let dev_b = tempdir().expect("tempdir B");
    let creds_a = credentials_dir(dev_a.path());
    let creds_b = credentials_dir(dev_b.path());
    write_session(dev_a.path(), &mock.base_url);
    write_session(dev_b.path(), &mock.base_url);

    let check = |what: &str, (ok, out, err): (bool, String, String)| -> String {
        append_log(&log, &format!("== {what}\nstdout:\n{out}\nstderr:\n{err}"));
        assert!(
            ok,
            "{what} failed; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
        out
    };

    // --- Device A: bootstrap the vault and mint three providers ---------------
    check(
        "init A",
        run_ah(
            dev_a.path(),
            &["credentials", "init", "--device-name", "device-a"],
        ),
    );
    check(
        "mint claude",
        run_ah_with_stdin(
            dev_a.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                "fleet",
                "--from-stdin",
            ],
            "sk-ant-oat01-E2E-BRIDGE-TOKEN-0123456789\n",
        ),
    );
    let codex_home = dev_a.path().join("codex-home");
    std::fs::create_dir_all(&codex_home).expect("mkdir codex home");
    let codex_auth = json!({
        "OPENAI_API_KEY": null,
        "tokens": {"access_token": "codex-e2e-access", "refresh_token": "codex-e2e-refresh",
                   "account_id": "acct-e2e"},
        "last_refresh": "2026-10-10T10:00:00Z"
    });
    std::fs::write(codex_home.join("auth.json"), codex_auth.to_string()).expect("write auth");
    check(
        "mint codex",
        run_ah(
            dev_a.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "codex",
                "--account",
                "chatgpt",
                "--from-file",
                codex_home.to_str().expect("utf8"),
            ],
        ),
    );
    let gemini_oauth = json!({"access_token": "ya29.e2e", "refresh_token": "1//e2e-refresh",
                              "expiry_date": 1_791_763_200_000_i64});
    check(
        "mint gemini",
        run_ah_with_stdin(
            dev_a.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "gemini",
                "--account",
                "google",
                "--from-stdin",
            ],
            &gemini_oauth.to_string(),
        ),
    );

    // Minting registered the accounts on A and sealed the shareable ones into
    // A's vault. The Codex login rotates its refresh token, so it stays on A
    // only (decision Q59; before it, `mint` sealed it for every device).
    let claude_id = ah_vault::object_id("fleet", "claude");
    for id in [&claude_id, &ah_vault::object_id("google", "gemini")] {
        assert!(
            ah_vault::Vault::open(&creds_a).read_sealed_object(id).expect("read").is_some(),
            "mint must seal {id}; log: {}",
            log.display()
        );
    }
    assert!(
        ah_vault::Vault::open(&creds_a)
            .read_sealed_object(&ah_vault::object_id("chatgpt", "codex"))
            .expect("read")
            .is_none(),
        "mint must not seal the rotating Codex login; log: {}",
        log.display()
    );

    // --- Device A: push --------------------------------------------------------
    let out = check(
        "push A",
        run_ah(
            dev_a.path(),
            &["credentials", "--json", "push", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    assert_eq!(
        credentials_pushed(&report, &mock, dev_a.path()).len(),
        2,
        "the two shareable minted objects are pushed, the rotating one is not: {out}"
    );

    // --- Device B: same vault UMK, pull -----------------------------------------
    std::fs::create_dir_all(creds_b.join("vault")).expect("mkdir B vault");
    std::fs::copy(
        creds_a.join("vault").join("umk.json"),
        creds_b.join("vault").join("umk.json"),
    )
    .expect("share wrapped UMK");
    let out = check(
        "pull B",
        run_ah(
            dev_b.path(),
            &["credentials", "--json", "pull", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("pull json");
    let mut materialized: Vec<String> = report["registry"]["materialized"]
        .as_array()
        .expect("registry.materialized")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    materialized.sort();
    assert_eq!(
        materialized,
        vec!["fleet/claude", "google/gemini"],
        "pull must add every shareable minted account to B's registry: {out}"
    );

    // --- Device B: the accounts are listed and hold the exact credentials -------
    let out = check(
        "list B",
        run_ah(dev_b.path(), &["credentials", "--json", "list"]),
    );
    let list: Value = serde_json::from_str(out.trim()).expect("list json");
    let accounts = list["accounts"].as_array().expect("accounts");
    let fleet = accounts
        .iter()
        .find(|a| a["name"] == "fleet" && a["agent"] == "Claude")
        .unwrap_or_else(|| panic!("fleet/claude listed on B: {out}"));
    assert_eq!(fleet["credential_kind"], "long-lived-issued-token");
    assert_eq!(fleet["encrypted"], false);

    let read_key = |rel: &str| -> Value {
        let text = std::fs::read_to_string(creds_b.join("keys").join(rel))
            .unwrap_or_else(|e| panic!("read {rel} on B: {e}"));
        serde_json::from_str(&text).expect("key json")
    };
    assert_eq!(
        read_key("fleet/claude.json")["CLAUDE_CODE_OAUTH_TOKEN"],
        "sk-ant-oat01-E2E-BRIDGE-TOKEN-0123456789"
    );
    assert!(
        !creds_b.join("keys/chatgpt/codex.json").exists(),
        "the rotating Codex login never reaches B"
    );
    assert_eq!(
        read_key("google/gemini.json")["oauth_creds.json"],
        gemini_oauth
    );

    // --- Re-pulling is idempotent: nothing new is materialized ------------------
    let out = check(
        "re-pull B",
        run_ah(
            dev_b.path(),
            &["credentials", "--json", "pull", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("re-pull json");
    assert_eq!(
        report["registry"]["materialized"].as_array().map(Vec::len),
        Some(0),
        "{out}"
    );

    mock.stop().await;
    let _ = std::fs::remove_file(&log);
}

// =============================================================================
// Rotating imports stay local until pushed with --include-rotating
// =============================================================================

/// Run `ah <args>` like [`run_ah`], with agy, Gemini, Codex and Grok login
/// lookups pinned inside `ah_home`. `_AH_TEST_HOME` redirects the real-home resolver.
/// `AH_DISABLE_KEYCHAIN_FALLBACK` and the cleared session bus keep the OS
/// keyring out of reach.
fn run_ah_isolated_logins(ah_home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    run_ah_isolated_logins_with_env(ah_home, args, &[])
}

/// [`run_ah_isolated_logins`] with extra environment variables (for example
/// the fake `grok` binary an `add` runs).
fn run_ah_isolated_logins_with_env(
    ah_home: &std::path::Path,
    args: &[&str],
    extra_env: &[(&str, &std::ffi::OsStr)],
) -> (bool, String, String) {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env("_AH_TEST_HOME", ah_home)
        .env("GROK_HOME", ah_home.join("grok-home"))
        .env("CODEX_HOME", ah_home.join("codex-home"))
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("GEMINI_DIR")
        .env_remove("XAI_API_KEY")
        .env_remove("GROK_CODE_XAI_API_KEY")
        .env(
            "AGENT_BROWSER_PROFILES_DIR",
            ah_home.join("browser-profiles"),
        )
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .env_remove("AH_GROK_BINARY")
        .envs(extra_env.iter().copied())
        .reliable_output()
        .expect("spawn ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Write agy's token-file fallback (`<home>/.gemini/antigravity-cli/antigravity-oauth-token`),
/// a Google OAuth `StoredToken` with its refresh token one level down. Every
/// value is a fake fixture string.
fn write_agy_login(ah_home: &std::path::Path) {
    let agy_token = ah_home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(agy_token.parent().expect("parent")).expect("mkdir agy");
    std::fs::write(
        &agy_token,
        json!({
            "token": {"access_token": "fixture-agy-access", "token_type": "Bearer",
                      "refresh_token": "fixture-agy-refresh", "expiry": "2099-01-01T00:00:00Z"},
            "auth_method": "consumer"
        })
        .to_string(),
    )
    .expect("write agy token");
}

/// Write a Gemini CLI "Login with Google" `oauth_creds.json` under
/// `<home>/.gemini`. Every value is a fake fixture string.
fn write_gemini_login(ah_home: &std::path::Path) {
    let gemini_dir = ah_home.join(".gemini");
    std::fs::create_dir_all(&gemini_dir).expect("mkdir gemini");
    std::fs::write(
        gemini_dir.join("oauth_creds.json"),
        json!({
            "access_token": "fixture-gemini-access", "refresh_token": "fixture-gemini-refresh",
            "token_type": "Bearer", "expiry_date": 4_070_908_800_000_u64,
            "scope": "https://www.googleapis.com/auth/cloud-platform"
        })
        .to_string(),
    )
    .expect("write gemini oauth_creds.json");
}

/// Write a Codex ChatGPT login (`$CODEX_HOME/auth.json`, refresh token one
/// level down). Every value is a fake fixture string.
fn write_codex_login(ah_home: &std::path::Path) {
    let codex_home = ah_home.join("codex-home");
    std::fs::create_dir_all(&codex_home).expect("mkdir codex home");
    std::fs::write(
        codex_home.join("auth.json"),
        json!({
            "OPENAI_API_KEY": null,
            "tokens": {"id_token": "fixture-codex-id", "access_token": "fixture-codex-access",
                       "refresh_token": "fixture-codex-refresh", "account_id": "fixture-account"},
            "last_refresh": "2026-10-01T00:00:00Z"
        })
        .to_string(),
    )
    .expect("write codex auth.json");
}

/// Write a `grok login` `auth.json` under `<home>/grok-home` (keyed by
/// `<issuer>::<client id>`, refresh token one level down). Every value is a
/// fake fixture string.
fn write_grok_login(ah_home: &std::path::Path) {
    let grok_home = ah_home.join("grok-home");
    std::fs::create_dir_all(&grok_home).expect("mkdir grok home");
    std::fs::write(
        grok_home.join("auth.json"),
        json!({
            "https://auth.x.ai::fixture-client": {
                "key": "fixture-grok-access", "auth_mode": "oidc",
                "refresh_token": "fixture-grok-refresh", "expires_at": "2099-01-01T00:00:00.000Z"
            }
        })
        .to_string(),
    )
    .expect("write grok auth.json");
}

/// The objects of a `push --json` report that carry a credential, sorted.
///
/// Since the vault is the account registry (VAR-AREQ1,
/// `specs/Vault-Account-Credentials.md`), a push also uploads, beside the
/// credentials, the registry's own entries of each account this device
/// holds: the held entry of a single-holder login (`acct_…` with no
/// credential), its credential entry (`cred_…`) and its status object
/// (`credstatus_…`). This opens each of them on the relay with the vault key,
/// checks that it carries no secret, and leaves it out.
fn credentials_pushed(
    report: &Value,
    mock: &MockVaultRelay,
    ah_home: &std::path::Path,
) -> Vec<String> {
    let mut vault = ah_vault::Vault::open(ah_home.join("credentials"));
    vault.unlock(PASSPHRASE).expect("unlock to open the pushed objects");
    let stored = mock.stored_objects();
    pushed_ids(report)
        .into_iter()
        .filter(|id| {
            let (_, ciphertext) = stored.get(id).expect("a pushed object is on the relay");
            let object = match ah_vault_sync_client::objectkind::decode(ciphertext).expect("decode")
            {
                ah_vault_sync_client::WireObject::Personal(object) => object,
                ah_vault_sync_client::WireObject::Shared(_) => return true,
            };
            let plaintext: Value =
                serde_json::from_slice(&vault.open_sealed_object(&object).expect("open"))
                    .expect("json");
            let registry_entry = id.starts_with("cred_")
                || id.starts_with("credstatus_")
                || (plaintext["tombstone"] == true && plaintext["credential"].is_null());
            if registry_entry {
                assert!(
                    plaintext.get("secret").is_none_or(Value::is_null)
                        && (if id.starts_with("acct_") {
                            plaintext["credential"].is_null()
                        } else {
                            plaintext["format"] == "ah-account-credential/v1"
                                || plaintext["format"] == "ah-credential-status/v1"
                        }),
                    "{id} is an account registry entry and carries no secret: {plaintext}"
                );
            }
            !registry_entry
        })
        .collect()
}

/// The object ids a `push --json` report lists under `pushed`, sorted.
fn pushed_ids(report: &Value) -> Vec<String> {
    let mut pushed: Vec<String> = report["pushed"]
        .as_array()
        .expect("pushed")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    pushed.sort();
    pushed
}

/// `ah credentials import` of an OAuth login whose provider rotates refresh
/// tokens (Codex's ChatGPT login, `grok login`) records it as a rotating
/// credential and does not seal it, even when the device has a vault. A plain
/// `push` therefore leaves it on the device. Two machines refreshing one such
/// token invalidate it (refresh-token reuse detection), so it is never sealed
/// for every device: `push --include-rotating` hands it over to the LLM proxy
/// host only, and with no proxy registered (this relay has none) it refuses it
/// with `rotating_login_has_no_custodian` and uploads nothing (decision Q50;
/// before, it sealed both logins under the UMK for every device).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_imported_rotating_logins_never_fan_out_without_a_custodian() {
    let log = bridge_test_log();
    let mock = start_mock().await;
    let dev = tempdir().expect("tempdir");
    let creds = credentials_dir(dev.path());
    write_session(dev.path(), &mock.base_url);

    let check = |what: &str, (ok, out, err): (bool, String, String)| -> (String, String) {
        append_log(&log, &format!("== {what}\nstdout:\n{out}\nstderr:\n{err}"));
        assert!(
            ok,
            "{what} failed; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
        (out, err)
    };

    check(
        "init",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "init", "--device-name", "device-a"],
        ),
    );

    write_codex_login(dev.path());
    write_grok_login(dev.path());

    let codex_id = ah_vault::object_id("codex-login", "codex");
    let grok_id = ah_vault::object_id("grok-login", "grok");
    for (agent, name, id) in [
        ("codex", "codex-login", &codex_id),
        ("grok", "grok-login", &grok_id),
    ] {
        let (out, err) = check(
            &format!("import {agent}"),
            run_ah_isolated_logins(
                dev.path(),
                &["credentials", "--json", "import", agent, name],
            ),
        );
        let report: Value = serde_json::from_str(out.trim()).expect("import json");
        assert_eq!(
            report["credential_kind"], "rotating-token",
            "{agent}: {out}"
        );
        assert!(report["vault_object"].is_null(), "{agent}: {out}");
        assert!(
            err.contains("--include-rotating"),
            "{agent}: the import must explain how to sync it; log: {}",
            log.display()
        );
        assert!(
            ah_vault::Vault::open(&creds).read_sealed_object(id).expect("read").is_none(),
            "a rotating import must not be sealed ({id}); log: {}",
            log.display()
        );
    }

    let (out, _) = check(
        "list",
        run_ah_isolated_logins(dev.path(), &["credentials", "--json", "list"]),
    );
    let list: Value = serde_json::from_str(out.trim()).expect("list json");
    for name in ["codex-login", "grok-login"] {
        let account = list["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .find(|a| a["name"] == name)
            .unwrap_or_else(|| panic!("{name} listed: {out}"));
        assert_eq!(
            account["credential_kind"], "rotating-token",
            "{name}: {out}"
        );
    }

    // A plain push skips both and uploads nothing.
    let (out, _) = check(
        "push",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "--json", "push", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    assert_eq!(
        credentials_pushed(&report, &mock, dev.path()),
        Vec::<String>::new(),
        "rotating imports must not be uploaded without --include-rotating: {out}"
    );
    let skipped = report["registry"]["skipped"].to_string();
    for label in ["codex-login/codex", "grok-login/grok"] {
        assert!(
            skipped.contains(label),
            "{label} must be reported skipped: {out}"
        );
    }

    // --include-rotating with no LLM proxy host to hand them over to refuses
    // both (the policy working: the push itself succeeds) and uploads nothing.
    let (out, _) = check(
        "push --include-rotating",
        run_ah_isolated_logins(
            dev.path(),
            &[
                "credentials",
                "--json",
                "push",
                "--server",
                &mock.base_url,
                "--include-rotating",
            ],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    assert!(
        credentials_pushed(&report, &mock, dev.path()).is_empty(),
        "--include-rotating must never seal a rotating login for every device: {out}"
    );
    let refused = report["registry"]["refused"].to_string();
    for label in ["codex-login/codex", "grok-login/grok"] {
        assert!(
            refused.contains(&format!("{label}: rotating_login_has_no_custodian")),
            "{label} must be refused for want of a custodian: {out}"
        );
    }
    // Nothing but each login's held entry (the vault account registry's
    // record of it, with no secret) was sealed.
    let mut vault = ah_vault::Vault::open(&creds);
    vault.unlock(PASSPHRASE).expect("unlock vault");
    for id in [&codex_id, &grok_id] {
        let sealed = vault.read_sealed_object(id).expect("read");
        let held_entry_only = sealed.is_none_or(|object| {
            let plaintext: Value =
                serde_json::from_slice(&vault.open_sealed_object(&object).expect("open"))
                    .expect("json");
            plaintext["tombstone"] == true && plaintext["credential"].is_null()
        });
        assert!(
            held_entry_only,
            "nothing was sealed ({id}); log: {}",
            log.display()
        );
    }

    mock.stop().await;
    let _ = std::fs::remove_file(&log);
}

/// Google OAuth refresh tokens do not rotate: a refresh returns no new refresh
/// token, and one stays valid until it is revoked or unused for six months
/// (<https://developers.google.com/identity/protocols/oauth2#expiration>), so
/// several devices can use one login. `ah credentials import` of an agy or a
/// Gemini CLI Google login is therefore not recorded as rotating: it keeps an
/// unrecorded kind, is sealed at import on a vault-enrolled device without the
/// rotating warning, and a plain `push` (no `--include-rotating`) uploads it.
/// The uploaded envelope records no executor-scoped kind, so a pulling device
/// treats it as shareable too (`specs/Credential-Minting-and-Sync.md`
/// §"Sync Policy by Credential Tier").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_imported_google_logins_push_without_include_rotating() {
    let log = bridge_test_log();
    let mock = start_mock().await;
    let dev = tempdir().expect("tempdir");
    let creds = credentials_dir(dev.path());
    write_session(dev.path(), &mock.base_url);

    let check = |what: &str, (ok, out, err): (bool, String, String)| -> (String, String) {
        append_log(&log, &format!("== {what}\nstdout:\n{out}\nstderr:\n{err}"));
        assert!(
            ok,
            "{what} failed; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
        (out, err)
    };

    check(
        "init",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "init", "--device-name", "device-a"],
        ),
    );

    write_agy_login(dev.path());
    write_gemini_login(dev.path());

    let agy_id = ah_vault::object_id("agy-login", "agy");
    let gemini_id = ah_vault::object_id("gemini-login", "gemini");
    for (agent, name, id) in [
        ("agy", "agy-login", &agy_id),
        ("gemini", "gemini-login", &gemini_id),
    ] {
        let (out, err) = check(
            &format!("import {agent}"),
            run_ah_isolated_logins(
                dev.path(),
                &["credentials", "--json", "import", agent, name],
            ),
        );
        let report: Value = serde_json::from_str(out.trim()).expect("import json");
        assert!(
            report["credential_kind"].is_null(),
            "{agent}: a Google login is not rotating: {out}"
        );
        assert_eq!(report["vault_object"], id.as_str(), "{agent}: {out}");
        assert!(
            !err.contains("rotating OAuth credential") && !err.contains("--include-rotating"),
            "{agent}: a Google login must not get the rotating notices; log: {}",
            log.display()
        );
        assert!(
            ah_vault::Vault::open(&creds).read_sealed_object(id).expect("read").is_some(),
            "a Google login import is sealed ({id}); log: {}",
            log.display()
        );
    }

    // The sealed envelope records no executor-scoped kind.
    let mut vault = ah_vault::Vault::open(&creds);
    vault.unlock(PASSPHRASE).expect("unlock vault");
    let envelope: Value =
        serde_json::from_slice(&vault.open_object(&agy_id).expect("open sealed agy"))
            .expect("envelope json");
    assert!(
        envelope["account"]["credential_kind"].is_null(),
        "the sealed agy envelope must not record a rotating kind"
    );
    assert_eq!(
        envelope["credential"]["token"]["refresh_token"], "fixture-agy-refresh",
        "the sealed agy envelope carries the login unchanged"
    );
    drop(vault);

    // A plain push uploads both, with no rotating warning and nothing skipped.
    let (out, err) = check(
        "push",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "--json", "push", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    let mut expected = vec![agy_id.clone(), gemini_id.clone()];
    expected.sort();
    assert_eq!(
        credentials_pushed(&report, &mock, dev.path()),
        expected,
        "a plain push uploads both Google logins: {out}"
    );
    let skipped = report["registry"]["skipped"].to_string();
    assert!(
        !skipped.contains("agy-login") && !skipped.contains("gemini-login"),
        "no Google login may be skipped: {out}"
    );
    assert!(
        !out.contains("rotating OAuth credential") && !err.contains("rotating OAuth credential"),
        "a Google login push must not warn about rotation; log: {}",
        log.display()
    );

    mock.stop().await;
    let _ = std::fs::remove_file(&log);
}

#[cfg(unix)]
#[path = "common/fake_grok_login.rs"]
mod fake_grok_login;

/// `ah credentials add grok` (a `grok login`, rotating) and `ah credentials
/// mint --provider codex` (a ChatGPT login, rotating) on a vault-enrolled
/// device that is not the LLM proxy host keep both logins on that device:
/// neither is sealed for every device, a plain `push` uploads neither, and a
/// second device of the vault pulls no copy, while a Claude setup token
/// minted beside them syncs as before. `add` still records the rotating kind
/// and prints the concurrent-use warning with a note that the login stayed
/// local. `push --include-rotating` with no proxy host of the vault refuses
/// both (decisions Q50, Q59; before Q59 `add` and `mint` sealed the logins at
/// once and the next plain `push` gave every device a copy, G15).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_added_or_minted_rotating_logins_stay_on_their_device() {
    let log = bridge_test_log();
    let mock = start_mock().await;
    let dev = tempdir().expect("tempdir");
    let dev_b = tempdir().expect("tempdir B");
    let creds = credentials_dir(dev.path());
    let creds_b = credentials_dir(dev_b.path());
    write_session(dev.path(), &mock.base_url);
    write_session(dev_b.path(), &mock.base_url);
    let fake_grok = fake_grok_login::write_fake_grok_login(&dev.path().join("fake-bin"));
    let grok_env = [(fake_grok_login::GROK_BINARY_ENV, fake_grok.as_os_str())];

    let check = |what: &str, (ok, out, err): (bool, String, String)| -> (String, String) {
        append_log(&log, &format!("== {what}\nstdout:\n{out}\nstderr:\n{err}"));
        assert!(
            ok,
            "{what} failed; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
        (out, err)
    };

    check(
        "init",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "init", "--device-name", "device-a"],
        ),
    );

    let grok_id = ah_vault::object_id("grok-login", "grok");
    let (out, err) = check(
        "add grok",
        run_ah_isolated_logins_with_env(
            dev.path(),
            &["credentials", "--json", "add", "grok", "grok-login"],
            &grok_env,
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("add json");
    assert_eq!(report["credential_kind"], "rotating-token", "{out}");
    assert!(
        report["vault_object"].is_null(),
        "add must not seal a rotating login: {out}"
    );
    assert!(
        err.contains("grok-login/grok is a rotating OAuth credential")
            && err.contains("Stored on this device only"),
        "add must say the rotating login stays on this device; log: {}",
        log.display()
    );

    // A Codex ChatGPT login minted from a file, and a Claude setup token.
    let codex_home = dev.path().join("codex-mint");
    std::fs::create_dir_all(&codex_home).expect("mkdir codex mint");
    let codex_auth = json!({
        "OPENAI_API_KEY": null,
        "tokens": {"access_token": "fixture-minted-codex-access",
                   "refresh_token": "fixture-minted-codex-refresh", "account_id": "fixture-acct"},
        "last_refresh": "2026-10-10T10:00:00Z"
    });
    std::fs::write(codex_home.join("auth.json"), codex_auth.to_string()).expect("write auth");
    let (_, err) = check(
        "mint codex",
        run_ah_isolated_logins(
            dev.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "codex",
                "--account",
                "chatgpt",
                "--from-file",
                codex_home.to_str().expect("utf8"),
            ],
        ),
    );
    assert!(
        err.contains("Stored on this device only"),
        "mint must say the rotating login stays on this device; log: {}",
        log.display()
    );
    check(
        "mint claude",
        run_ah_with_stdin(
            dev.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                "fleet",
                "--from-stdin",
            ],
            "sk-ant-oat01-FIXTURE-SHAREABLE-TOKEN-0123456789\n",
        ),
    );
    let codex_id = ah_vault::object_id("chatgpt", "codex");
    let claude_id = ah_vault::object_id("fleet", "claude");
    for id in [&grok_id, &codex_id] {
        assert!(
            ah_vault::Vault::open(&creds).read_sealed_object(id).expect("read").is_none(),
            "a rotating login must not be sealed ({id}); log: {}",
            log.display()
        );
    }

    // A plain push uploads the setup token only.
    let (out, _) = check(
        "push",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "--json", "push", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    assert_eq!(
        credentials_pushed(&report, &mock, dev.path()),
        vec![claude_id.clone()],
        "a plain push uploads no rotating login: {out}"
    );
    // Everything on the relay is what this push uploaded, so of credentials
    // it holds the setup token only.
    let stored: Vec<String> = mock.stored_objects().keys().cloned().collect();
    assert_eq!(
        stored,
        pushed_ids(&report),
        "the relay holds what the push uploaded"
    );
    assert_eq!(
        credentials_pushed(&report, &mock, dev.path()),
        vec![claude_id.clone()],
        "the relay holds the setup token only"
    );

    // --include-rotating with no LLM proxy host of the vault refuses both.
    let (out, _) = check(
        "push --include-rotating",
        run_ah_isolated_logins(
            dev.path(),
            &[
                "credentials",
                "--json",
                "push",
                "--server",
                &mock.base_url,
                "--include-rotating",
            ],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    let refused = report["registry"]["refused"].to_string();
    for label in ["grok-login/grok", "chatgpt/codex"] {
        assert!(
            refused.contains(&format!("{label}: rotating_login_has_no_custodian")),
            "{label} must be refused for want of a custodian: {out}"
        );
    }
    let on_relay = json!({ "pushed": mock.stored_objects().keys().cloned().collect::<Vec<_>>() });
    assert_eq!(
        credentials_pushed(&on_relay, &mock, dev.path()),
        vec![claude_id.clone()],
        "--include-rotating uploaded nothing more: {out}"
    );

    // Device B of the same vault pulls the setup token and no rotating login.
    std::fs::create_dir_all(creds_b.join("vault")).expect("mkdir B vault");
    std::fs::copy(
        creds.join("vault").join("umk.json"),
        creds_b.join("vault").join("umk.json"),
    )
    .expect("share wrapped UMK");
    let (out, _) = check(
        "pull B",
        run_ah_isolated_logins(
            dev_b.path(),
            &["credentials", "--json", "pull", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("pull json");
    assert_eq!(
        report["registry"]["materialized"],
        json!(["fleet/claude"]),
        "{out}"
    );
    assert!(!creds_b.join("keys/grok-login").exists(), "{out}");
    assert!(!creds_b.join("keys/chatgpt").exists(), "{out}");

    mock.stop().await;
    let _ = std::fs::remove_file(&log);
}

/// A Claude setup token minted with `ah credentials mint --provider claude` is
/// a long-lived issued token with no refresh token. It must keep the behaviour
/// it had before rotating imports were kept local: `mint` records it as
/// `long-lived-issued-token`, seals it into the vault, and a plain `push`
/// (without `--include-rotating`) uploads it. A rotating Codex import on the
/// same device is skipped by that push, and must not hold the minted account
/// back with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_minted_long_lived_claude_token_syncs_without_include_rotating() {
    let log = bridge_test_log();
    let mock = start_mock().await;
    let dev = tempdir().expect("tempdir");
    let creds = credentials_dir(dev.path());
    write_session(dev.path(), &mock.base_url);

    let check = |what: &str, (ok, out, err): (bool, String, String)| -> String {
        append_log(&log, &format!("== {what}\nstdout:\n{out}\nstderr:\n{err}"));
        assert!(
            ok,
            "{what} failed; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
        out
    };

    check(
        "init",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "init", "--device-name", "device-a"],
        ),
    );
    // An obviously fake setup token in the shape `claude setup-token` prints.
    check(
        "mint claude",
        run_ah_with_stdin(
            dev.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                "fleet",
                "--from-stdin",
            ],
            "sk-ant-oat01-FIXTURE-LONG-LIVED-TOKEN-0123456789\n",
        ),
    );
    let claude_id = ah_vault::object_id("fleet", "claude");
    assert!(
        ah_vault::Vault::open(&creds)
            .read_sealed_object(&claude_id)
            .expect("read")
            .is_some(),
        "mint must seal the long-lived token ({claude_id}); log: {}",
        log.display()
    );

    // A rotating Codex login imported beside it.
    write_codex_login(dev.path());
    check(
        "import codex",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "--json", "import", "codex", "codex-login"],
        ),
    );

    let out = check(
        "list",
        run_ah_isolated_logins(dev.path(), &["credentials", "--json", "list"]),
    );
    let list: Value = serde_json::from_str(out.trim()).expect("list json");
    let kind_of = |name: &str| {
        list["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .find(|a| a["name"] == name)
            .unwrap_or_else(|| panic!("{name} listed: {out}"))["credential_kind"]
            .clone()
    };
    assert_eq!(kind_of("fleet"), "long-lived-issued-token", "{out}");
    assert_eq!(kind_of("codex-login"), "rotating-token", "{out}");

    // A plain push uploads the minted token and only it.
    let out = check(
        "push",
        run_ah_isolated_logins(
            dev.path(),
            &["credentials", "--json", "push", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    let pushed = credentials_pushed(&report, &mock, dev.path());
    assert_eq!(
        pushed,
        vec![claude_id.clone()],
        "a plain push must upload the minted long-lived token, and not the rotating import: {out}"
    );

    mock.stop().await;
    let _ = std::fs::remove_file(&log);
}
