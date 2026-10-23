// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Taking custody of a rotating login and retiring its other copies
//! (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host and
//! § Retiring the other copies).
//!
//! The holder record ([`HolderRecord`]) is the whole model on the proxy host
//! ([`crate::held`] refreshes a held login); this module is the store side of
//! acquiring it and of retiring the copies it replaces:
//!
//! - [`commit_custody`] writes a login and its holder record under the
//!   account's credential-file lock and drops a refresh journal of an earlier
//!   login under the same name.
//! - [`find_copies`] finds the files that hold the same refresh token (by its
//!   SHA-256, never by comparing tokens in a message), among native files
//!   ([`native_login_files`]) and AH-managed agent homes the caller names.
//! - [`retire_file`] renames one copy (never deletes it); [`retire_account`]
//!   retires a registry entry: its key file renamed, `status = "retired"`,
//!   the holder record of the device that now holds the login.
//! - [`retired_key_files`] lists what `ah credentials remove` deletes for a
//!   retired account.
//!
//! The interactive part (asking per native file) is the CLI's; nothing here
//! prompts, and nothing here formats a token.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::config::CredentialsConfig;
use crate::held::{HeldLoginShape, remove_journal, sha256_hex};
use crate::storage::{
    credential_file_path, load_registry, lock_account_credentials, save_registry,
    write_account_credentials_while_locked,
};
use crate::types::{Account, AccountStatus, AgentSoftware, HolderRecord};

/// Suffix of a copy Agent Harbor owns, after `.` and before the timestamp.
pub const RETIRED_SUFFIX: &str = "retired-";
/// Suffix of a native copy moved aside on the operator's confirmation.
pub const RETIRED_BY_AH_SUFFIX: &str = "retired-by-agent-harbor-";

/// Who owns a copy, which decides how it may be retired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOwner {
    /// The agent's own native location (`~/.codex/auth.json`, ...): source
    /// only for Agent Harbor, moved only on the operator's confirmation.
    Native,
    /// A file in an AH-managed agent home: retired without asking.
    AgentHarbor,
}

/// A file that holds a copy of a login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCopy {
    /// The file.
    pub path: PathBuf,
    /// Who owns it.
    pub owner: CopyOwner,
}

/// SHA-256 of the refresh token of `payload`, a stored `agent` login whose
/// shape can be held (a Codex ChatGPT or Grok OIDC login).
pub fn refresh_token_sha256(agent: AgentSoftware, payload: &Value) -> Option<String> {
    let shape = HeldLoginShape::of(agent, payload)?;
    shape.refresh_token(payload).map(sha256_hex)
}

/// The agent's own native login files, in the order the agent and `ah
/// credentials import` read them: `$CODEX_HOME/auth.json`, then
/// `~/.codex/auth.json` (Grok: `$GROK_HOME`, `~/.grok`). `home` is the
/// user's home directory (`$HOME`, as `import` resolves it).
///
/// A Codex ChatGPT or grok OIDC login may also have been signed in by
/// OpenCode, with the same OAuth client (decision Q39): OpenCode's
/// `auth.json` (`$XDG_DATA_HOME/opencode`, `~/.local/share/opencode`;
/// [`crate::opencode_login::native_auth_files`]) is then another native copy
/// of it, so it is listed for both agents too.
pub fn native_login_files(agent: AgentSoftware, home: Option<&Path>) -> Vec<PathBuf> {
    let (variable, dir) = match agent {
        AgentSoftware::Codex => ("CODEX_HOME", ".codex"),
        AgentSoftware::Grok => ("GROK_HOME", ".grok"),
        _ => return Vec::new(),
    };
    let mut files = Vec::new();
    if let Some(custom) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
        files.push(PathBuf::from(custom).join("auth.json"));
    }
    if let Some(home) = home {
        files.push(home.join(dir).join("auth.json"));
    }
    files.extend(crate::opencode_login::native_auth_files(home));
    files
}

/// The files among `candidates` that exist and hold the refresh token whose
/// SHA-256 is `refresh_token_sha256`, each once (by canonical path).
pub fn find_copies(
    agent: AgentSoftware,
    refresh_token_sha256: &str,
    candidates: &[(PathBuf, CopyOwner)],
) -> Vec<LoginCopy> {
    let mut seen = Vec::new();
    let mut copies = Vec::new();
    for (path, owner) in candidates {
        let Ok(canonical) = std::fs::canonicalize(path) else {
            continue;
        };
        if seen.contains(&canonical) {
            continue;
        }
        seen.push(canonical);
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if refresh_token_sha256s_of_any(agent, &payload)
            .iter()
            .any(|sha| sha == refresh_token_sha256)
        {
            copies.push(LoginCopy {
                path: path.clone(),
                owner: *owner,
            });
        }
    }
    copies
}

/// The refresh-token hashes of a native or managed-home login file. A Codex
/// `auth.json` is the stored shape itself; so is a Grok `auth.json`. An
/// OpenCode `auth.json` holds a ChatGPT (`openai`) and a SuperGrok (`xai`)
/// login at most ([`crate::opencode_login::rotating_refresh_tokens`]).
fn refresh_token_sha256s_of_any(agent: AgentSoftware, payload: &Value) -> Vec<String> {
    let mut hashes: Vec<String> = refresh_token_sha256(agent, payload).into_iter().collect();
    hashes.extend(
        crate::opencode_login::rotating_refresh_tokens(payload)
            .into_iter()
            .map(sha256_hex),
    );
    hashes
}

/// The UTC timestamp retired names carry (`20261022T090000Z`).
fn stamp(now: DateTime<Utc>) -> String {
    now.format("%Y%m%dT%H%M%SZ").to_string()
}

/// Retire one copy: rename `path` to `<path>.<suffix><UTC timestamp>` with
/// mode `0600` (`retired-` for a copy Agent Harbor owns,
/// `retired-by-agent-harbor-` for a native one). Never deletes. A name that
/// is taken gets a counter, so nothing is overwritten.
pub fn retire_file(path: &Path, owner: CopyOwner) -> std::io::Result<PathBuf> {
    let suffix = match owner {
        CopyOwner::Native => RETIRED_BY_AH_SUFFIX,
        CopyOwner::AgentHarbor => RETIRED_SUFFIX,
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("a copy to retire has no file name"))?
        .to_string_lossy()
        .to_string();
    let base = format!("{file_name}.{suffix}{}", stamp(Utc::now()));
    let mut target = path.with_file_name(&base);
    let mut counter = 1;
    while std::fs::symlink_metadata(&target).is_ok() {
        target = path.with_file_name(format!("{base}-{counter}"));
        counter += 1;
    }
    std::fs::rename(path, &target)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(target)
}

/// Store `payload` as the held login `account` on this device (`device`,
/// its vault device id), under the account's credential-file lock: the key
/// file is written in plaintext, a refresh journal of an earlier login under
/// this name is removed (a stale answer must never be merged over the new
/// login), and the entry is saved with a fresh holder record and `status =
/// "active"`. Refuses an encrypted account and a login that is not a Codex
/// ChatGPT or Grok OIDC login. Returns the saved entry.
pub async fn commit_custody(
    config: &CredentialsConfig,
    mut account: Account,
    payload: &Value,
    device: &str,
) -> crate::Result<Account> {
    if account.encrypted {
        return Err(crate::Error::Validation(format!(
            "{}:{} is encrypted at rest; the LLM proxy cannot open an encrypted account, so it \
             cannot hold it (`ah credentials decrypt` it first)",
            account.agent.cli_arg(),
            account.name
        )));
    }
    let Some(sha) = refresh_token_sha256(account.agent, payload) else {
        return Err(crate::Error::Validation(format!(
            "{}:{} is not a login the LLM proxy can hold (only Codex ChatGPT logins and \
             `grok login` OIDC logins are)",
            account.agent.cli_arg(),
            account.name
        )));
    };
    let lock = lock_account_credentials(config, &account).await?;
    write_account_credentials_while_locked(config, &account, payload, None, None).await?;
    remove_journal(config, &account).await?;
    let mut registry = load_registry(config).await?;
    account.holder = Some(HolderRecord::new(device, sha));
    account.status = AccountStatus::Active;
    account.credential_kind = Some(crate::kind::CredentialKind::RotatingToken);
    registry
        .accounts
        .retain(|entry| !(entry.name == account.name && entry.agent == account.agent));
    registry.accounts.push(account.clone());
    save_registry(config, &registry).await?;
    drop(lock);
    Ok(account)
}

/// Retire the registry entry `account` (a copy of a login that `holder.device`
/// now holds): under its credential-file lock, rename its key file (plain or
/// encrypted) to `.retired-<UTC timestamp>`, then save the entry with
/// `status = "retired"` and `holder`. The entry stays until `ah credentials
/// remove`. Returns the renamed files.
pub async fn retire_account(
    config: &CredentialsConfig,
    account: &Account,
    holder: HolderRecord,
) -> crate::Result<Vec<PathBuf>> {
    let lock = lock_account_credentials(config, account).await?;
    let renamed = retire_account_while_locked(config, account, holder).await?;
    drop(lock);
    Ok(renamed)
}

/// [`retire_account`] for a caller that already holds `account`'s
/// credential-file lock (a handover, which must seal and retire the same
/// token with no refresh in between).
pub async fn retire_account_while_locked(
    config: &CredentialsConfig,
    account: &Account,
    holder: HolderRecord,
) -> crate::Result<Vec<PathBuf>> {
    let mut renamed = Vec::new();
    for encrypted in [false, true] {
        let path = credential_file_path(config, &account.name, &account.agent, encrypted)?;
        if path.is_file() {
            renamed.push(retire_file(&path, CopyOwner::AgentHarbor)?);
        }
    }
    let _ = remove_journal(config, account).await;
    let mut registry = load_registry(config).await?;
    if let Some(entry) = registry
        .accounts
        .iter_mut()
        .find(|entry| entry.name == account.name && entry.agent == account.agent)
    {
        entry.status = AccountStatus::Retired;
        entry.holder = Some(holder);
    }
    save_registry(config, &registry).await?;
    Ok(renamed)
}

/// The retired key files of `account` (`keys/<name>/<agent>.json.retired-*`
/// and the `.enc` equivalent), which `ah credentials remove` deletes.
pub fn retired_key_files(config: &CredentialsConfig, account: &Account) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for encrypted in [false, true] {
        let Ok(path) = credential_file_path(config, &account.name, &account.agent, encrypted)
        else {
            continue;
        };
        files.extend(retired_siblings(&path, RETIRED_SUFFIX));
    }
    files
}

/// The files next to `path` named `<file name>.<suffix>...`.
pub fn retired_siblings(path: &Path, suffix: &str) -> Vec<PathBuf> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}.{suffix}", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AccountRegistry;
    use serde_json::json;

    fn codex(refresh: &str) -> Value {
        json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": "h.e.s",
                "access_token": "h.e.s",
                "refresh_token": refresh,
                "account_id": "fake-account",
            },
        })
    }

    #[tokio::test]
    async fn custody_writes_the_holder_and_drops_a_stale_journal() {
        let dir = tempfile::tempdir().unwrap();
        let config = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let account = Account::new("work".into(), AgentSoftware::Codex);
        save_registry(&config, &AccountRegistry::new()).await.unwrap();
        let journal = crate::held::journal_path(&config, &account).unwrap();
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        std::fs::write(&journal, b"{\"state\":\"sent\"}").unwrap();
        let held = commit_custody(&config, account.clone(), &codex("fake-rt-1"), "dev1")
            .await
            .unwrap();
        let holder = held.holder.unwrap();
        assert_eq!(holder.device, "dev1");
        assert_eq!(
            holder.handed_over_refresh_token_sha256,
            sha256_hex("fake-rt-1")
        );
        assert!(
            !journal.exists(),
            "the journal of an earlier login is dropped"
        );

        let mut encrypted = account.clone();
        encrypted.encrypted = true;
        assert!(commit_custody(&config, encrypted, &codex("x"), "dev1").await.is_err());
        let api_key = json!({ "OPENAI_API_KEY": "sk-fake" });
        assert!(commit_custody(&config, account.clone(), &api_key, "dev1").await.is_err());

        // Retiring renames the key file and marks the entry.
        let renamed = retire_account(
            &config,
            &account,
            HolderRecord::new("dev2", sha256_hex("fake-rt-1")),
        )
        .await
        .unwrap();
        assert_eq!(renamed.len(), 1);
        assert!(
            !credential_file_path(&config, "work", &AgentSoftware::Codex, false)
                .unwrap()
                .exists()
        );
        assert_eq!(retired_key_files(&config, &account), renamed);
        let entry = load_registry(&config).await.unwrap().accounts.pop().unwrap();
        assert_eq!(entry.status, AccountStatus::Retired);
        assert_eq!(entry.holder.unwrap().device, "dev2");
    }

    #[test]
    fn copies_are_found_by_refresh_token_hash_and_retired_by_rename() {
        let dir = tempfile::tempdir().unwrap();
        let same = dir.path().join("a.json");
        let other = dir.path().join("b.json");
        std::fs::write(&same, codex("fake-rt-1").to_string()).unwrap();
        std::fs::write(&other, codex("fake-rt-2").to_string()).unwrap();
        let candidates = vec![
            (same.clone(), CopyOwner::Native),
            (other.clone(), CopyOwner::AgentHarbor),
            (same.clone(), CopyOwner::Native),
            (dir.path().join("missing.json"), CopyOwner::Native),
        ];
        let copies = find_copies(AgentSoftware::Codex, &sha256_hex("fake-rt-1"), &candidates);
        assert_eq!(
            copies,
            vec![LoginCopy {
                path: same.clone(),
                owner: CopyOwner::Native
            }]
        );
        let moved = retire_file(&same, CopyOwner::Native).unwrap();
        assert!(!same.exists());
        assert!(moved.to_string_lossy().contains(".retired-by-agent-harbor-"));
        std::fs::write(&same, b"{}").unwrap();
        let moved_again = retire_file(&same, CopyOwner::Native).unwrap();
        assert_ne!(
            moved, moved_again,
            "an existing retired name is never overwritten"
        );
    }
}
