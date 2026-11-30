// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Re-adding a name removed while the vault was locked drops its pending
//! removal (`specs/Credential-Minting-and-Sync.md` § Deleting an account across
//! devices, bullet "A locked vault"): the `mint`, `add` or `import` that stores
//! the name under the same agent removes its entry from `pending-removals.json`
//! as it stores the account, whether or not the vault is unlocked, so no later
//! unlocked pass can seal a tombstone over the re-added account.
//!
//! Regression tests for VP3, defect 1, of
//! `milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`: a mint
//! into a name removed while the vault was locked left the pending removal.
//!
//! # What runs for real
//!
//! The real `ah` binary against a temporary `AH_HOME`: a real vault created by
//! `ah credentials init`, accounts stored and sealed by `mint` / `add` /
//! `import`, and the pending removal written by a real `ah credentials remove`
//! run with the vault locked (no passphrase source and a stdin that is not a
//! terminal, so the unlock never prompts).
//!
//! # Mocks
//!
//! None. Every credential is an invented marker fed through a non-interactive
//! input the production code already reads: a Claude setup token on stdin
//! (`mint --from-stdin`) and an xAI API key in `XAI_API_KEY` (`add grok` and
//! `import grok` take it without running any agent login). Each test pins
//! `HOME`/`AH_HOME` to its own temporary directory and clears every vault
//! passphrase source of the calling environment.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableWaitWithOutput;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::tempdir;

const PASSPHRASE: &str = "pending-removal-readd-test-passphrase";
/// Invented tokens carrying the real `sk-ant-oat01-` prefix shape.
const TOKEN: &str = "sk-ant-oat01-INVENTED-PENDING-READD-0123456789abcdef";
const TOKEN_2: &str = "sk-ant-oat01-INVENTED-PENDING-READD-fedcba9876543210";
/// An invented xAI API key.
const XAI_KEY: &str = "xai-INVENTED-PENDING-READD-not-a-real-key";

/// How a command reaches the vault.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unlock {
    /// `AH_VAULT_PASSPHRASE` is set: the vault unlocks without a prompt.
    Passphrase,
    /// No passphrase source and stdin is not a terminal: the vault stays locked.
    Locked,
}

/// Run `ah <args>` with `AH_HOME`/`HOME` isolated to `ah_home`, feeding `stdin`
/// through a pipe, with `env` set on top.
fn run_ah(
    ah_home: &Path,
    args: &[&str],
    stdin: &str,
    unlock: Unlock,
    env: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    command
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env("_AH_TEST_HOME", ah_home)
        .env(
            "AGENT_BROWSER_PROFILES_DIR",
            ah_home.join("browser-profiles"),
        )
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_VAULT_PASSPHRASE")
        .env_remove("AH_VAULT_PASSPHRASE_FILE")
        .env_remove("CREDENTIALS_DIRECTORY")
        .env_remove("XAI_API_KEY")
        .env_remove("GROK_CODE_XAI_API_KEY")
        .env_remove("AH_GROK_BINARY")
        .env("GROK_HOME", ah_home.join("grok-home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if unlock == Unlock::Passphrase {
        command.env("AH_VAULT_PASSPHRASE", PASSPHRASE);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn ah");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.reliable_wait_with_output().expect("wait ah")
}

/// Stdout and stderr, for a failure message. No test command prints a secret
/// (the mint tests assert it), so the output is safe to show.
fn text(output: &Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}\n--- stderr\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn must(output: Output, what: &str) -> Output {
    assert!(output.status.success(), "{what} failed: {}", text(&output));
    output
}

fn init_vault(ah_home: &Path) {
    must(
        run_ah(
            ah_home,
            &["credentials", "init", "--device-name", "pending-readd"],
            "",
            Unlock::Passphrase,
            &[],
        ),
        "credentials init",
    );
}

fn mint(ah_home: &Path, account: &str, token: &str, unlock: Unlock) -> Output {
    let output = must(
        run_ah(
            ah_home,
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                account,
                "--from-stdin",
            ],
            &format!("{token}\n"),
            unlock,
            &[],
        ),
        "mint",
    );
    let shown = text(&output);
    assert!(
        !shown.contains(TOKEN) && !shown.contains(TOKEN_2),
        "a minted token never reaches the output"
    );
    output
}

/// `ah credentials add grok <account>` or `ah credentials import grok
/// <account>` of the invented xAI API key.
fn store_grok_api_key(ah_home: &Path, verb: &str, account: &str, unlock: Unlock) -> Value {
    let output = must(
        run_ah(
            ah_home,
            &["credentials", "--json", verb, "grok", account],
            "",
            unlock,
            &[("XAI_API_KEY", XAI_KEY)],
        ),
        verb,
    );
    assert!(
        !text(&output).contains(XAI_KEY),
        "the key never reaches the output"
    );
    serde_json::from_slice(&output.stdout).expect("--json prints one document")
}

/// `ah credentials --json remove <account>` with the vault locked; asserts the
/// removal was recorded as pending.
fn remove_while_locked(ah_home: &Path, account: &str) {
    let output = must(
        run_ah(
            ah_home,
            &["credentials", "--json", "remove", account],
            "",
            Unlock::Locked,
            &[],
        ),
        "remove with the vault locked",
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("remove --json");
    assert_eq!(report["vault_removal"], "pending", "{report}");
}

/// The `(name, agent)` pairs `pending-removals.json` lists; empty when the
/// file is absent.
fn pending_removals(ah_home: &Path) -> Vec<(String, String)> {
    let path = ah_home.join("credentials").join("pending-removals.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let entries: Vec<Value> = serde_json::from_slice(&bytes).expect("the ledger is a JSON array");
    entries
        .iter()
        .map(|entry| {
            (
                entry["account"]["name"].as_str().expect("name").to_string(),
                // The registry's serde form (`Claude`); compared as the CLI
                // spells it.
                entry["account"]["agent"].as_str().expect("agent").to_ascii_lowercase(),
            )
        })
        .collect()
}

fn pending(name: &str, agent: &str) -> (String, String) {
    (name.to_string(), agent.to_string())
}

/// Seal a Claude account `name` by mint, then remove it with the vault locked,
/// leaving it in the pending ledger.
fn minted_then_removed_while_locked(ah_home: &Path, name: &str) {
    mint(ah_home, name, TOKEN, Unlock::Passphrase);
    assert!(
        ah_vault::Vault::open(ah_home.join("credentials"))
            .read_sealed_object(&ah_vault::object_id(name, "claude"))
            .expect("read the vault object")
            .is_some(),
        "the first mint seals the account, so its removal has something to propagate"
    );
    remove_while_locked(ah_home, name);
}

/// The reported defect: `mint` into a name removed while the vault was locked,
/// itself run with the vault still locked (the remote LLM proxy's store has no
/// non-interactive passphrase), must drop that name's pending removal and
/// only that one.
#[test]
fn test_mint_into_a_pending_removal_drops_it_with_the_vault_locked() {
    let home = tempdir().expect("tempdir");
    init_vault(home.path());
    minted_then_removed_while_locked(home.path(), "acct-a");
    minted_then_removed_while_locked(home.path(), "acct-b");
    assert_eq!(
        pending_removals(home.path()),
        vec![pending("acct-a", "claude"), pending("acct-b", "claude")],
        "both removals are pending"
    );

    mint(home.path(), "acct-a", TOKEN_2, Unlock::Locked);

    assert_eq!(
        pending_removals(home.path()),
        vec![pending("acct-b", "claude")],
        "the re-minted name's pending removal is dropped; the other is kept"
    );
}

/// The same with the vault unlocked for the mint: the entry is dropped by the
/// store itself, not left to the `created > deleted_at` check of a later pass.
#[test]
fn test_mint_into_a_pending_removal_drops_it_with_the_vault_unlocked() {
    let home = tempdir().expect("tempdir");
    init_vault(home.path());
    minted_then_removed_while_locked(home.path(), "acct-a");
    assert_eq!(
        pending_removals(home.path()),
        vec![pending("acct-a", "claude")]
    );

    mint(home.path(), "acct-a", TOKEN_2, Unlock::Passphrase);

    assert_eq!(
        pending_removals(home.path()),
        Vec::new(),
        "the re-minted name's pending removal is dropped"
    );
    assert!(
        !home.path().join("credentials").join("pending-removals.json").exists(),
        "an emptied ledger is removed"
    );
}

/// `add` and `import` re-add a name exactly as `mint` does: each drops the
/// name's pending removal with the vault locked. A pending removal of the same
/// name under another agent is kept, because it is another account.
#[test]
fn test_add_and_import_into_a_pending_removal_drop_it_with_the_vault_locked() {
    for verb in ["add", "import"] {
        let home = tempdir().expect("tempdir");
        init_vault(home.path());
        minted_then_removed_while_locked(home.path(), "shared");
        let stored = store_grok_api_key(home.path(), verb, "acct-g", Unlock::Passphrase);
        assert_eq!(
            stored["vault_object"],
            ah_vault::object_id("acct-g", "grok").as_str(),
            "{verb} seals an API key: {stored}"
        );
        remove_while_locked(home.path(), "acct-g");
        // A Grok account named like the pending Claude removal.
        assert_eq!(
            pending_removals(home.path()),
            vec![pending("shared", "claude"), pending("acct-g", "grok")],
            "{verb}: both removals are pending"
        );

        store_grok_api_key(home.path(), verb, "acct-g", Unlock::Locked);
        store_grok_api_key(home.path(), verb, "shared", Unlock::Locked);

        assert_eq!(
            pending_removals(home.path()),
            vec![pending("shared", "claude")],
            "{verb}: the re-added Grok name's pending removal is dropped; the Claude \
             removal of the same name under another agent is kept"
        );
    }
}

/// `ah accounts add` (the onboarding front door) re-adds a name as `add`
/// does: a pasted setup token stored into a name removed while the vault was
/// locked drops its pending removal, with the vault still locked.
#[test]
fn test_accounts_add_into_a_pending_removal_drops_it_with_the_vault_locked() {
    let home = tempdir().expect("tempdir");
    init_vault(home.path());
    minted_then_removed_while_locked(home.path(), "acct-a");
    assert_eq!(
        pending_removals(home.path()),
        vec![pending("acct-a", "claude")]
    );

    let output = must(
        run_ah(
            home.path(),
            &[
                "accounts",
                "add",
                "claude",
                "--method",
                "setup-token",
                "--label",
                "acct-a",
                "--key-stdin",
            ],
            &format!("{TOKEN_2}\n"),
            Unlock::Locked,
            &[],
        ),
        "accounts add",
    );
    assert!(
        !text(&output).contains(TOKEN_2),
        "the token never reaches the output"
    );

    assert_eq!(
        pending_removals(home.path()),
        Vec::new(),
        "the re-added name's pending removal is dropped"
    );
}
