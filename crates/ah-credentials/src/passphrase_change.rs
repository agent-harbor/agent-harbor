// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry's part of a vault passphrase change (CRED-AREQ12;
//! `specs/Credential-Automation.md` § The Vault Passphrase on a Device →
//! Changing the passphrase).
//!
//! Besides the vault's own wrappings (`ah_vault::Vault::passphrase_change_items`),
//! the passphrase encrypts files of the registry under `keys/`: the enrolled
//! 2FA factors (`keys/<account>/two-factor/<label>.enc`) and the credentials
//! encrypted at rest (`keys/<account>/<agent>.enc` and the executor-scoped
//! `.enc` files). [`plan_reencryption`] finds every such file, re-encrypts
//! under the new passphrase each one the current passphrase opens, and lists
//! the others, which stay as they are. Nothing is written here: the new
//! contents go to `ah_vault::ChangeLock::commit` with the vault's items, so
//! the whole change takes effect at once.
//!
//! [`recover_interrupted_change`] is what the registry's readers of
//! passphrase-encrypted files call first, so that a change a process left
//! half done is finished or rolled back before such a file is opened.

use std::path::{Path, PathBuf};

use ah_vault::passphrase_change::{REPLACED_SUFFIX, STAGED_SUFFIX};
use ah_vault::{Recovery, StagedItem};
use zeroize::Zeroizing;

use crate::config::CredentialsConfig;
use crate::crypto::reencrypt_credential_data;
use crate::error::{Error, Result};

/// Name of the directory (under `keys/<account>/`) of an account's factors.
const FACTOR_DIR: &str = "two-factor";

/// What a passphrase-encrypted file of the registry holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncryptedFileKind {
    /// An enrolled 2FA factor (`keys/<account>/two-factor/<label>.enc`).
    Factor,
    /// A registry credential encrypted at rest (every other `.enc` under
    /// `keys/`).
    Credential,
}

/// A passphrase-encrypted file of the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedFile {
    /// Its path.
    pub path: PathBuf,
    /// Its path relative to the credentials directory, with `/` separators.
    pub relative: String,
    /// What it holds.
    pub kind: EncryptedFileKind,
}

/// The registry's part of a passphrase change.
#[derive(Debug, Default)]
pub struct ReencryptionPlan {
    /// The new contents of the files the current passphrase opens.
    pub items: Vec<StagedItem>,
    /// How many of them are 2FA factors.
    pub factors: usize,
    /// How many of them are encrypted credentials.
    pub credentials: usize,
    /// The files the current passphrase does not open; they are left as they
    /// are and reported.
    pub left_unchanged: Vec<EncryptedFile>,
}

/// Every passphrase-encrypted file under `keys/` of the store at
/// `storage_dir`, sorted by path: regular files named `*.enc`. Symbolic links
/// are not followed, neither to a file nor into a directory; a missing
/// `keys/` has none.
pub fn encrypted_files(storage_dir: &Path) -> Result<Vec<EncryptedFile>> {
    let mut found = Vec::new();
    let keys = storage_dir.join("keys");
    collect_encrypted_files(storage_dir, &keys, &mut found)?;
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

fn collect_encrypted_files(
    storage_dir: &Path,
    dir: &Path,
    found: &mut Vec<EncryptedFile>,
) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::Io(e)),
    };
    for entry in entries {
        let entry = entry?;
        // `file_type` does not follow a symlink.
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            collect_encrypted_files(storage_dir, &path, found)?;
            continue;
        }
        let is_enc = path.extension().is_some_and(|extension| extension == "enc");
        if !file_type.is_file() || !is_enc {
            continue;
        }
        let relative = path
            .strip_prefix(storage_dir)
            .map_err(|_| Error::Io(std::io::Error::other("a key file outside the store")))?
            .to_string_lossy()
            .replace('\\', "/");
        let in_factor_dir =
            path.parent().and_then(Path::file_name).is_some_and(|name| name == FACTOR_DIR);
        found.push(EncryptedFile {
            path,
            relative,
            kind: if in_factor_dir {
                EncryptedFileKind::Factor
            } else {
                EncryptedFileKind::Credential
            },
        });
    }
    Ok(())
}

/// Re-encrypt, from `current` to `new`, every passphrase-encrypted file of
/// the store at `storage_dir` that `current` opens, keeping each one's
/// Argon2id cost (fresh salt). Nothing is written. A file that cannot be
/// read is an error; one `current` does not open is listed in
/// [`ReencryptionPlan::left_unchanged`].
pub fn plan_reencryption(storage_dir: &Path, current: &str, new: &str) -> Result<ReencryptionPlan> {
    let mut plan = ReencryptionPlan::default();
    for file in encrypted_files(storage_dir)? {
        let bytes = Zeroizing::new(std::fs::read(&file.path)?);
        match reencrypt_credential_data(&bytes, current, new)? {
            Some(contents) => {
                match file.kind {
                    EncryptedFileKind::Factor => plan.factors += 1,
                    EncryptedFileKind::Credential => plan.credentials += 1,
                }
                plan.items.push(StagedItem {
                    path: file.path,
                    contents: Zeroizing::new(contents),
                });
            }
            None => plan.left_unchanged.push(file),
        }
    }
    Ok(plan)
}

/// Finish or roll back a vault passphrase change a process interrupted on
/// the store `config` resolves, before a passphrase-encrypted file of it is
/// read (`ah_vault::recover_interrupted_change`; one `lstat` when there is
/// nothing to do).
pub fn recover_interrupted_change(config: &CredentialsConfig) -> Result<Recovery> {
    let storage_dir = config.storage_dir()?;
    ah_vault::recover_interrupted_change(&storage_dir).map_err(|error| {
        Error::Io(std::io::Error::other(format!(
            "finish an interrupted vault passphrase change: {error}"
        )))
    })
}

/// Whether `path` is a file a passphrase change leaves while it runs
/// (`<file>.passphrase-new`, `<file>.passphrase-old`).
pub fn is_change_leftover(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(STAGED_SUFFIX) || name.ends_with(REPLACED_SUFFIX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{KdfParams, decrypt_credential_data, encrypt_credential_data};

    /// Cheap Argon2id parameters, so the test does not spend seconds per file.
    fn cheap() -> KdfParams {
        KdfParams::new(8 * 1024, 1, 1, None).expect("params")
    }

    fn write_enc(path: &Path, value: &serde_json::Value, passphrase: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let bytes = encrypt_credential_data(value, passphrase, Some(cheap())).expect("encrypt");
        std::fs::write(path, bytes).expect("write");
    }

    /// The files the current passphrase opens are re-encrypted under the new
    /// one (keeping their cost), counted by kind; the others are listed and
    /// not touched; plaintext `.json`, sidecars, symlinks and change leftovers
    /// are not considered.
    #[test]
    fn the_plan_reencrypts_what_the_current_passphrase_opens_and_lists_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path();
        let keys = store.join("keys");
        let factor = keys.join("alice/two-factor/totp.enc");
        let credential = keys.join("alice/claude.enc");
        let scoped = keys.join("alice/executors/e1/codex.enc");
        let foreign = keys.join("bob/claude.enc");
        write_enc(&factor, &serde_json::json!({"seed": "S"}), "old");
        write_enc(&credential, &serde_json::json!({"token": "T"}), "old");
        write_enc(&scoped, &serde_json::json!({"token": "U"}), "old");
        write_enc(
            &foreign,
            &serde_json::json!({"token": "B"}),
            "someone else's",
        );
        std::fs::write(keys.join("alice/plain.json"), b"{}").expect("plain");
        std::fs::write(keys.join("alice/two-factor/totp.meta.json"), b"{}").expect("meta");
        std::fs::write(keys.join("alice/junk.enc"), b"not an envelope").expect("junk");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&credential, keys.join("alice/link.enc")).expect("symlink");

        let plan = plan_reencryption(store, "old", "new").expect("plan");
        assert_eq!(plan.factors, 1);
        assert_eq!(plan.credentials, 2);
        let rewritten: Vec<&Path> = plan.items.iter().map(|item| item.path.as_path()).collect();
        assert_eq!(
            rewritten,
            vec![credential.as_path(), scoped.as_path(), factor.as_path()]
        );
        for item in &plan.items {
            assert!(decrypt_credential_data(&item.contents, "new").is_ok());
            assert!(decrypt_credential_data(&item.contents, "old").is_err());
            let envelope: serde_json::Value =
                serde_json::from_slice(&item.contents).expect("envelope");
            assert_eq!(envelope["kdf"]["memory_kib"], 8 * 1024, "the cost is kept");
        }
        let left: Vec<&str> = plan.left_unchanged.iter().map(|f| f.relative.as_str()).collect();
        assert_eq!(left, vec!["keys/alice/junk.enc", "keys/bob/claude.enc"]);
        // Nothing was written.
        assert!(decrypt_credential_data(&std::fs::read(&credential).expect("read"), "old").is_ok());
    }

    #[test]
    fn a_store_without_keys_has_nothing_to_reencrypt() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plan = plan_reencryption(dir.path(), "old", "new").expect("plan");
        assert!(plan.items.is_empty() && plan.left_unchanged.is_empty());
    }

    #[test]
    fn change_leftovers_are_recognised() {
        assert!(is_change_leftover(Path::new("keys/a/b.enc.passphrase-new")));
        assert!(is_change_leftover(Path::new(
            "vault/umk.json.passphrase-old"
        )));
        assert!(!is_change_leftover(Path::new("keys/a/b.enc")));
    }
}
