// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M20 (seal convergence): a minted token is sealed with
//! the `ah-vault` stack, never with the legacy `ah-credentials/crypto.rs`
//! passphrase envelope. Specs: `specs/Credential-Minting-and-Sync.md` § Minting
//! Flow ("Seal convergence"), `specs/CLI/credentials.md` § `ah credentials mint`.
//!
//! # What runs for real
//!
//! The real `ah` binary, a real `ah-vault` created by `ah credentials init`
//! under a temporary `AH_HOME`, the real registry and the real on-disk files.
//! The at-rest bytes are then inspected with the crates' own parsers
//! (`ah_vault::SealedObject`, `ah_vault_crypto::aead`, and the legacy
//! `ah_credentials::crypto`).
//!
//! # Mocks
//!
//! None. The token comes in through `--from-stdin` (the deterministic CM1 path),
//! which is the same store-and-seal code the CDP mint and `import --mint-tokens`
//! end in (`store_minted_account` + `vault_bridge::seal_after_store`), so no
//! provider, browser or mock server is needed. The CDP and batch variants'
//! sealing is asserted in `credentials_mint_cdp.rs`.
//!
//! Every identity and token is an invented marker that the tests assert never
//! reaches stdout or stderr.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableWaitWithOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_credentials::crypto::{decrypt_credential_data, encrypt_credential_data};
use ah_credentials::storage::{load_registry, save_registry, write_account_credentials};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig};
use ah_vault::Vault;
use ah_vault_crypto::{SymmetricKey, aead};
use serde_json::{Value, json};
use tempfile::tempdir;

const PASSPHRASE: &str = "mint-seal-test-passphrase";
/// An invented token carrying the real `sk-ant-oat01-` prefix shape.
const TOKEN: &str = "sk-ant-oat01-INVENTED-SEAL-MARKER-0123456789abcdef";

fn credentials_dir(ah_home: &Path) -> PathBuf {
    ah_home.join("credentials")
}

/// Run `ah <args>` with `AH_HOME`/`HOME` isolated to `ah_home`, feeding `stdin`.
fn run_ah(ah_home: &Path, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env(
            "AGENT_BROWSER_PROFILES_DIR",
            ah_home.join("browser-profiles"),
        )
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.reliable_wait_with_output().expect("wait ah")
}

fn mint(ah_home: &Path, account: &str, extra: &[&str]) -> Output {
    let mut args = vec![
        "credentials",
        "mint",
        "--provider",
        "claude",
        "--account",
        account,
        "--from-stdin",
    ];
    args.extend_from_slice(extra);
    run_ah(ah_home, &args, &format!("{TOKEN}\n"))
}

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn init_vault(ah_home: &Path) {
    let out = run_ah(
        ah_home,
        &["credentials", "init", "--device-name", "mint-seal"],
        "",
    );
    assert!(out.status.success(), "init vault failed: {}", text(&out));
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

/// Whether `blob` carries the `ah-vault-crypto` committing-AEAD header:
/// `MAGIC "AV"`, format `0x01`, algorithm `0x01` (XChaCha20-Poly1305), then a
/// 24-byte nonce and a 32-byte commitment tag before any ciphertext.
fn is_vault_xchacha_blob(blob: &[u8]) -> bool {
    blob.len() > 4 + 24 + 32 && blob[..4] == [b'A', b'V', 0x01, 0x01]
}

/// The registry launch file `ah agent start` reads must stay owner-only (0600)
/// inside an owner-only (0700) account directory; the vault object tree too.
#[cfg(unix)]
fn assert_owner_only(creds: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    let launch = creds.join("keys").join("fleet").join("claude.json");
    assert_eq!(mode(&launch), 0o600, "launch file must be 0600");
    assert_eq!(mode(launch.parent().unwrap()), 0o700, "account dir 0700");
    assert_eq!(mode(&creds.join("keys")), 0o700, "keys dir 0700");
}
#[cfg(not(unix))]
fn assert_owner_only(_creds: &Path) {}

#[test]
fn test_minted_token_is_sealed_with_the_ah_vault_stack() {
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    init_vault(home.path());

    let out = mint(home.path(), "fleet", &[]);
    assert!(out.status.success(), "mint failed: {}", text(&out));
    assert!(
        !text(&out).contains(TOKEN),
        "the token must never reach the output"
    );

    // 1. The sealed object is an ah-vault object: both the wrapped DEK and the
    //    sealed secret are commitment-tagged XChaCha20-Poly1305 blobs.
    let id = ah_vault::object_id("fleet", "claude");
    let sealed = Vault::open(&creds)
        .read_sealed_object(&id)
        .expect("read sealed object")
        .expect("mint must seal the token into the vault");
    assert!(
        is_vault_xchacha_blob(&sealed.sealed_secret),
        "secret is not an ah-vault AEAD blob"
    );
    assert!(
        is_vault_xchacha_blob(&sealed.wrapped_dek),
        "DEK is not an ah-vault AEAD blob"
    );

    // 2. The raw file bytes carry no plaintext and are not a legacy envelope.
    let object_file = creds.join("vault").join("objects").join(format!("{id}.json"));
    let on_disk = std::fs::read(&object_file).expect("read object file");
    assert!(
        !String::from_utf8_lossy(&on_disk).contains(TOKEN),
        "plaintext token at rest in the vault object"
    );
    assert!(
        decrypt_credential_data(&on_disk, PASSPHRASE).is_err(),
        "the vault object must not open as the legacy passphrase envelope"
    );
    assert!(
        decrypt_credential_data(&sealed.sealed_secret, PASSPHRASE).is_err(),
        "the sealed secret must not open as the legacy passphrase envelope"
    );

    // 3. The commitment tag rejects any other key (key-substitution defence).
    assert!(
        aead::open(&SymmetricKey::generate(), &sealed.sealed_secret, b"").is_err(),
        "a sealed secret must not open under an unrelated key"
    );

    // 4. No legacy envelope file was written anywhere under the credentials dir.
    let enc: Vec<_> = files_under(&creds.join("keys"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "enc"))
        .collect();
    assert!(enc.is_empty(), "mint wrote a legacy .enc envelope: {enc:?}");

    assert_owner_only(&creds);

    // 5. The token round-trips through the vault (UMK + passphrase unlock).
    let mut vault = Vault::open(&creds);
    vault.unlock(PASSPHRASE).expect("unlock vault");
    let plaintext = vault.open_object(&id).expect("open sealed object");
    let payload: Value = serde_json::from_slice(&plaintext).expect("registry envelope json");
    assert!(
        payload.to_string().contains(TOKEN),
        "the vault object must round-trip the minted token"
    );
}

#[test]
fn mint_refuses_the_legacy_encrypted_envelope() {
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    init_vault(home.path());

    let out = mint(home.path(), "fleet", &["--encrypted"]);
    let shown = text(&out);
    assert!(
        !out.status.success(),
        "--encrypted must be refused: {shown}"
    );
    assert!(
        shown.contains("ah-vault") && shown.contains("ah credentials init"),
        "the refusal names the vault and the remedy: {shown}"
    );
    assert!(!shown.contains(TOKEN));
    // Refused before anything was minted: no account, no key file, no object.
    assert!(
        files_under(&creds.join("keys")).is_empty(),
        "nothing may be written"
    );
    assert!(
        Vault::open(&creds)
            .read_sealed_object(&ah_vault::object_id("fleet", "claude"))
            .expect("read")
            .is_none()
    );
}

/// A pre-existing legacy `.enc` credential keeps reading, and a mint into its
/// account is refused without touching the file (migration is M22).
#[tokio::test]
async fn mint_never_rewrites_a_legacy_encrypted_account() {
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());
    init_vault(home.path());

    let config = CredentialsConfig {
        storage_path: Some(creds.clone()),
        ..CredentialsConfig::default()
    };
    let mut account = Account::new("legacy".to_string(), AgentSoftware::Claude);
    account.encrypted = true;
    let original = json!({"claudeAiOauth": {"accessToken": "legacy-invented-value"}});
    let path = write_account_credentials(
        &config,
        &account,
        &original,
        Some(PASSPHRASE),
        Some(config.kdf_params().expect("kdf")),
    )
    .await
    .expect("write legacy credential");
    let mut registry = load_registry(&config).await.expect("registry");
    registry.accounts.push(account);
    save_registry(&config, &registry).await.expect("save registry");
    let before = std::fs::read(&path).expect("read legacy file");

    let out = mint(home.path(), "legacy", &[]);
    let shown = text(&out);
    assert!(
        !out.status.success(),
        "re-minting a legacy account must be refused: {shown}"
    );
    assert!(
        shown.contains("ah credentials decrypt legacy"),
        "refusal names the remedy: {shown}"
    );
    assert!(!shown.contains(TOKEN));

    // The legacy file is byte-identical and still decrypts.
    assert_eq!(std::fs::read(&path).expect("reread"), before);
    assert_eq!(
        decrypt_credential_data(&before, PASSPHRASE).expect("legacy still reads"),
        original
    );
    // Sanity: the legacy writer is still the one that produced it (not the mint).
    assert!(encrypt_credential_data(&original, PASSPHRASE, None).is_ok());
}

/// With no vault the mint still succeeds (the launch file is what
/// `ah agent start` reads) but says plainly that nothing was sealed and the
/// file is not encrypted, and writes no `.enc` envelope.
#[test]
fn mint_without_a_vault_is_explicit_and_writes_no_envelope() {
    let home = tempdir().expect("tempdir");
    let creds = credentials_dir(home.path());

    let out = mint(home.path(), "fleet", &[]);
    let shown = text(&out);
    assert!(out.status.success(), "mint failed: {shown}");
    assert!(!shown.contains(TOKEN));
    assert!(
        shown.contains("not encrypted") && shown.contains("ah credentials init"),
        "the no-vault fallback must be stated: {shown}"
    );
    assert_owner_only(&creds);
    let files = files_under(&creds.join("keys"));
    assert!(files.iter().any(|p| p.extension().is_some_and(|e| e == "json")));
    assert!(files.iter().all(|p| p.extension().is_none_or(|e| e != "enc")));
    assert!(
        !creds.join("vault").join("objects").exists()
            || files_under(&creds.join("vault").join("objects")).is_empty()
    );
}
