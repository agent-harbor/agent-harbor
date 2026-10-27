// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Storage of operator-provided TOTP factors for a Codex account (CXR M6).
//!
//! Stores and lists operator-supplied seeds in the vault, which syncs them with the
//! account. It never generates or submits a code and never reaches a provider page.
//! The format and validation live in `ah_credentials::codex_factor`.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout.

use std::path::Path;

use ah_credentials::codex_factor::{
    CodexFactorError, CodexTotpDoc, FactorEntry, FactorIndex, INDEX_SERVICE, seed_service,
    validate_label, validate_seed,
};
use std::io::Write;

use ah_credentials::CredentialsConfig;
use ah_vault::Vault;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::json;

use crate::credentials::codex_refresh::account_is_codex;
use crate::credentials::commands::TwofaCommands;
use crate::credentials::vault_unlock::resolve_vault_passphrase;

/// Opens and unlocks the vault in `credentials_dir`.
fn unlock(credentials_dir: &Path, passphrase: &str) -> Result<Vault> {
    let mut vault = Vault::open(credentials_dir.to_path_buf());
    if !vault.is_initialized() {
        bail!("no vault on this device (run `ah login` first)");
    }
    vault.unlock(passphrase).context("unlock the vault for factor storage")?;
    Ok(vault)
}

/// Reads the sealed index, or an empty one when none exists yet.
fn read_index(vault: &mut Vault, account: &str) -> Result<FactorIndex> {
    let present = vault
        .read_sealed_object(&ah_vault::svc_object_id(account, INDEX_SERVICE))
        .context("read the factor index")?
        .is_some();
    if !present {
        return Ok(FactorIndex::new(account));
    }
    let bytes = vault
        .open_service_credential(account, INDEX_SERVICE)
        .context("open the factor index")?;
    Ok(FactorIndex::from_bytes(&bytes, account)?)
}

fn write_index(vault: &mut Vault, account: &str, index: &FactorIndex) -> Result<()> {
    let bytes = serde_json::to_vec(index)?;
    vault
        .seal_service_credential(account, INDEX_SERVICE, &bytes)
        .context("seal the factor index")?;
    Ok(())
}

/// Enrols an operator-provided TOTP seed under `label` for `account`.
///
/// The seed is validated and sealed, and the index is updated. The seed is never
/// printed. A duplicate label is refused before anything is written.
pub fn add_factor(
    credentials_dir: &Path,
    passphrase: &str,
    account: &str,
    label: &str,
    raw_seed: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    validate_label(label)?;
    let seed = validate_seed(raw_seed)?;
    let mut vault = unlock(credentials_dir, passphrase)?;
    let mut index = read_index(&mut vault, account)?;
    index.add(label, now)?;

    let doc = CodexTotpDoc::new(account, label, seed, now);
    let bytes = serde_json::to_vec(&doc)?;
    vault
        .seal_service_credential(account, &seed_service(label), &bytes)
        .context("seal the TOTP seed")?;
    write_index(&mut vault, account, &index)?;
    vault.lock();
    Ok(())
}

/// Lists the enrolled factors of `account`. Reads only the index, so no seed is opened.
pub fn list_factors(
    credentials_dir: &Path,
    passphrase: &str,
    account: &str,
) -> Result<Vec<FactorEntry>> {
    let mut vault = unlock(credentials_dir, passphrase)?;
    let index = read_index(&mut vault, account)?;
    vault.lock();
    Ok(index.entries)
}

/// Removes the factor `label` from `account`. The index entry goes first, so a failure
/// after that leaves an orphan seed that is no longer listed, never a listed factor
/// whose seed is gone.
pub fn remove_factor(
    credentials_dir: &Path,
    passphrase: &str,
    account: &str,
    label: &str,
) -> Result<()> {
    validate_label(label)?;
    let mut vault = unlock(credentials_dir, passphrase)?;
    let mut index = read_index(&mut vault, account)?;
    index.remove(label).map_err(|e| match e {
        CodexFactorError::NotFound(l) => anyhow::anyhow!("no factor {l:?} for account {account:?}"),
        other => other.into(),
    })?;
    write_index(&mut vault, account, &index)?;
    vault
        .remove_service_credential(account, &seed_service(label))
        .context("remove the TOTP seed")?;
    vault.lock();
    Ok(())
}

/// Handles a `2fa` subcommand for a Codex account, returning `Ok(false)` for any other
/// account so the existing paths run unchanged.
///
/// For Codex: the seed comes from stdin, never from the environment; `--secret` still
/// works but warns, and is scheduled for removal (O5). Passkeys are refused (O3).
pub async fn dispatch(
    config: &CredentialsConfig,
    command: &TwofaCommands,
    json: bool,
) -> Result<bool> {
    let account = match command {
        TwofaCommands::AddTotp { account, .. }
        | TwofaCommands::AddPasskey { account, .. }
        | TwofaCommands::List { account }
        | TwofaCommands::Remove { account, .. } => account,
    };
    if !account_is_codex(config, account).await? {
        return Ok(false);
    }
    let dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;

    match command {
        TwofaCommands::AddTotp {
            label,
            secret,
            vault_passphrase,
            ..
        } => {
            let seed = match secret {
                Some(s) => {
                    eprintln!(
                        "warning: --secret puts the seed in argv and shell history. It is deprecated \
                         and will be removed in a later release; pipe the seed on stdin instead."
                    );
                    s.clone()
                }
                None => read_seed_line()?,
            };
            let passphrase = resolve_vault_passphrase(vault_passphrase.clone())?;
            add_factor(&dir, &passphrase, account, label, &seed, Utc::now())?;
            if json {
                println!(
                    "{}",
                    json!({ "account": account, "label": label, "outcome": "sealed" })
                );
            } else {
                println!("sealed TOTP factor {label:?} for {account}");
            }
        }
        TwofaCommands::AddPasskey { .. } => bail!(
            "passkeys are deferred for Codex accounts (CXR O3); add a TOTP factor with `2fa add-totp`"
        ),
        TwofaCommands::List { .. } => {
            let passphrase = resolve_vault_passphrase(None)?;
            let entries = list_factors(&dir, &passphrase, account)?;
            if json {
                let items: Vec<_> = entries
                    .iter()
                    .map(|e| json!({ "label": e.label, "kind": "totp", "created_at": e.created_at.to_rfc3339() }))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if entries.is_empty() {
                println!("no factors for {account}");
            } else {
                for e in &entries {
                    println!("{}  totp  enrolled {}", e.label, e.created_at.to_rfc3339());
                }
            }
        }
        TwofaCommands::Remove { label, .. } => {
            let passphrase = resolve_vault_passphrase(None)?;
            remove_factor(&dir, &passphrase, account, label)?;
            if json {
                println!(
                    "{}",
                    json!({ "account": account, "label": label, "removed": true })
                );
            } else {
                println!("removed TOTP factor {label:?} from {account}");
            }
        }
    }
    Ok(true)
}

/// Reads one line of seed from stdin. There is no hidden-input prompt in this codebase,
/// so on a terminal the seed is echoed; piping it in avoids that.
fn read_seed_line() -> Result<String> {
    eprint!("TOTP seed (Base32): ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}
