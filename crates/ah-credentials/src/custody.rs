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
//!   In a file that holds several logins (OpenCode's `auth.json`, Amp's
//!   `secrets.json`) the copy is the entries that hold the token.
//! - [`adopt_custody`] takes custody in place of a login already stored in
//!   the proxy's store (decision Q80): it writes the holder record under the
//!   lock and never the key file; [`held_record_problems`] checks a holder
//!   record naming this device (one written by hand included).
//! - [`retire_copy`] retires one copy, never deleting anything: a whole file
//!   is renamed ([`retire_file`]); entries are retired by keeping the original
//!   file under the retired name and atomically rewriting the file without
//!   them ([`retire_entries`]), so the file's other logins stay.
//!   [`retire_account`]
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
    credential_file_path, load_registry, lock_account_credentials, read_account_credentials,
    save_registry, write_account_credentials_while_locked,
};
use crate::types::{Account, AccountStatus, AgentSoftware, HolderRecord};

/// Claude Code's login file in its secure-storage directory.
pub const CLAUDE_CREDENTIALS_FILE: &str = ".credentials.json";
/// The entry of Claude Code's `.credentials.json` that holds its claude.ai
/// login; the file's other entries (`mcpOAuth`) are other logins.
pub const CLAUDE_LOGIN_ENTRY: &str = "claudeAiOauth";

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
    /// The top-level keys of a file holding several logins (OpenCode's
    /// `auth.json`: `openai`, `xai`; Amp's `secrets.json`:
    /// `apiKey@<server>`, `oauth-refresh-token@<server>`) that make up this
    /// copy. Empty when the whole file is the login (a Codex or grok
    /// `auth.json`).
    pub entries: Vec<String>,
}

impl LoginCopy {
    /// A copy that is the whole file.
    pub fn whole_file(path: PathBuf, owner: CopyOwner) -> Self {
        Self {
            path,
            owner,
            entries: Vec::new(),
        }
    }
}

/// One copy per file of `copies`, in first-seen order: the entries of the
/// copies of one file are united (the two held logins of one OpenCode
/// `auth.json` are retired in one rewrite, so the retired original holds
/// both), and a whole-file copy covers any entries of the same file.
pub fn merge_copies(copies: impl IntoIterator<Item = LoginCopy>) -> Vec<LoginCopy> {
    let mut merged: Vec<LoginCopy> = Vec::new();
    for copy in copies {
        match merged.iter_mut().find(|known| known.path == copy.path) {
            Some(known) => {
                if known.entries.is_empty() || copy.entries.is_empty() {
                    known.entries.clear();
                } else {
                    for entry in copy.entries {
                        if !known.entries.contains(&entry) {
                            known.entries.push(entry);
                        }
                    }
                }
            }
            None => merged.push(copy),
        }
    }
    merged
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
/// Goose's `chatgpt_codex/tokens.json` and `xai_oauth/tokens.json` are
/// copies of the same logins too (decision Q57,
/// [`crate::goose_login::native_token_files`]).
///
/// Amp keeps its logins in `secrets.json` (`$XDG_DATA_HOME/amp`,
/// `~/.local/share/amp`; [`crate::amp_login::native_secret_files`]), one
/// pair of entries per server.
///
/// Claude Code keeps its claude.ai login in `.credentials.json` of its
/// secure-storage directory (`$CLAUDE_SECURESTORAGE_CONFIG_DIR`, else
/// `$CLAUDE_CONFIG_DIR`, else `~/.claude`; `~/.config/claude` is read by
/// `ah credentials import claude` too), under `claudeAiOauth`, beside other
/// logins of its own (`mcpOAuth`). On macOS it keeps it in the login
/// Keychain instead, which is not a file and is not listed here.
pub fn native_login_files(agent: AgentSoftware, home: Option<&Path>) -> Vec<PathBuf> {
    if agent == AgentSoftware::Amp {
        return crate::amp_login::native_secret_files(home);
    }
    if agent == AgentSoftware::Claude {
        let mut files: Vec<PathBuf> = ["CLAUDE_SECURESTORAGE_CONFIG_DIR", "CLAUDE_CONFIG_DIR"]
            .iter()
            .filter_map(|variable| std::env::var_os(variable).filter(|value| !value.is_empty()))
            .map(|dir| PathBuf::from(dir).join(CLAUDE_CREDENTIALS_FILE))
            .collect();
        if let Some(home) = home {
            files.push(home.join(".claude").join(CLAUDE_CREDENTIALS_FILE));
            files.push(home.join(".config/claude").join(CLAUDE_CREDENTIALS_FILE));
        }
        return files;
    }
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
    // Goose's ChatGPT and SuperGrok logins (decision Q57).
    files.extend(crate::goose_login::native_token_files(agent, home));
    files
}

/// The files among `candidates` that exist and hold the refresh token whose
/// SHA-256 is `refresh_token_sha256`, each once (by canonical path), with
/// the entries holding it when the file holds several logins.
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
        if let Some(entries) = entries_holding(agent, &payload, refresh_token_sha256) {
            copies.push(LoginCopy {
                path: path.clone(),
                owner: *owner,
                entries,
            });
        }
    }
    copies
}

/// Where a native or managed-home login file holds the refresh token whose
/// SHA-256 is `sha`: `Some(vec![])` when the file is the stored shape itself
/// (a Codex or grok `auth.json`), `Some(keys)` for the entries of a file
/// holding several logins (OpenCode's `auth.json`, which holds a ChatGPT
/// `openai` and a SuperGrok `xai` login at most,
/// [`crate::opencode_login::rotating_entries`]; Amp's `secrets.json`,
/// [`crate::amp_login::secret_entries_holding`]), `None` when it does not
/// hold it.
fn entries_holding(agent: AgentSoftware, payload: &Value, sha: &str) -> Option<Vec<String>> {
    // Claude Code's `.credentials.json` also holds its MCP servers' logins
    // (`mcpOAuth`): only the claude.ai login's entry is the copy (a file
    // holding nothing else is retired whole by `retire_entries`).
    if agent == AgentSoftware::Claude {
        return (refresh_token_sha256(agent, payload).as_deref() == Some(sha))
            .then(|| vec![CLAUDE_LOGIN_ENTRY.to_string()]);
    }
    if refresh_token_sha256(agent, payload).as_deref() == Some(sha) {
        return Some(Vec::new());
    }
    // Goose's `chatgpt_codex` / `xai_oauth` `tokens.json` (decision Q57):
    // the whole file is the login, its refresh token at the top level.
    if matches!(agent, AgentSoftware::Codex | AgentSoftware::Grok)
        && payload
            .get("refresh_token")
            .and_then(Value::as_str)
            .is_some_and(|refresh| sha256_hex(refresh) == sha)
    {
        return Some(Vec::new());
    }
    let mut entries: Vec<String> = crate::opencode_login::rotating_entries(payload)
        .into_iter()
        .filter(|(_, refresh)| sha256_hex(refresh) == sha)
        .map(|(provider, _)| provider.to_string())
        .collect();
    entries.extend(crate::amp_login::secret_entries_holding(payload, sha));
    (!entries.is_empty()).then_some(entries)
}

/// The UTC timestamp retired names carry (`20261022T090000Z`).
fn stamp(now: DateTime<Utc>) -> String {
    now.format("%Y%m%dT%H%M%SZ").to_string()
}

/// The name a retired copy of `path` gets: `<path>.<suffix><UTC timestamp>`
/// (`retired-` for a copy Agent Harbor owns, `retired-by-agent-harbor-` for
/// a native one), with a counter when that name is taken, so nothing is
/// overwritten.
fn retired_name(path: &Path, owner: CopyOwner) -> std::io::Result<PathBuf> {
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
    Ok(target)
}

/// Restrict `path` to its owner (mode `0600`).
fn make_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The name `path` would be retired under now ([`retired_name`]), for a
/// handover journal, which records it **before** the rename
/// (`specs/Vault-Account-Registry.md` § Handover keeps one holder and a
/// recoverable copy, decision Q72, step D3).
pub fn planned_retired_name(path: &Path, owner: CopyOwner) -> std::io::Result<PathBuf> {
    retired_name(path, owner)
}

/// Rename `path` to `target`, a name [`planned_retired_name`] chose, with
/// mode `0600`. Never deletes and never overwrites: an existing `target`
/// fails the rename.
pub fn retire_file_as(path: &Path, target: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(target).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("the retired name {} is taken", target.display()),
        ));
    }
    std::fs::rename(path, target)?;
    make_private(target)
}

/// Retire one copy: rename `path` to its retired name ([`retired_name`])
/// with mode `0600`. Never deletes.
pub fn retire_file(path: &Path, owner: CopyOwner) -> std::io::Result<PathBuf> {
    let target = retired_name(path, owner)?;
    std::fs::rename(path, &target)?;
    make_private(&target)?;
    Ok(target)
}

/// Retire `copy`: the whole file ([`retire_file`]) or its entries
/// ([`retire_entries`]). Returns where the retired original now is.
pub fn retire_copy(copy: &LoginCopy) -> std::io::Result<PathBuf> {
    if copy.entries.is_empty() {
        retire_file(&copy.path, copy.owner)
    } else {
        retire_entries(&copy.path, &copy.entries, copy.owner)
    }
}

/// Retire the top-level `entries` of the JSON-object file `path` (a file
/// holding several logins), keeping its other entries in place. The
/// original file is kept, unchanged, under its retired name
/// ([`retired_name`], mode `0600`; a hard link to it, else a copy); `path`
/// is then atomically replaced (a private temporary file in the same
/// directory, renamed over it) by the object without `entries`, with mode
/// `0600`. When no other entry would remain, the file is renamed whole
/// ([`retire_file`]). Never deletes. Fails with `path` unchanged when the
/// file is not a JSON object or changes while being retired (the retired
/// original then stays beside it).
pub fn retire_entries(
    path: &Path,
    entries: &[String],
    owner: CopyOwner,
) -> std::io::Result<PathBuf> {
    let original = std::fs::read(path)?;
    // The parse error is dropped on purpose: it can quote the file.
    let mut object = match serde_json::from_slice::<Value>(&original) {
        Ok(Value::Object(object)) => object,
        _ => {
            return Err(std::io::Error::other(
                "the login file to retire entries from is not a JSON object",
            ));
        }
    };
    for entry in entries {
        object.remove(entry);
    }
    if object.is_empty() {
        return retire_file(path, owner);
    }
    let rewritten = serde_json::to_vec_pretty(&Value::Object(object))
        .map_err(|_| std::io::Error::other("serialize the remaining logins"))?;

    let target = retired_name(path, owner)?;
    if std::fs::hard_link(path, &target).is_err() {
        std::fs::copy(path, &target)?;
    }
    make_private(&target)?;

    let temp = path.with_file_name(format!(
        ".{}.{}.{:016x}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        rand::random::<u64>()
    ));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(&rewritten)?;
        file.sync_all()?;
        // The agent may have rewritten its file since it was read; its new
        // logins must not be lost to this rewrite.
        if std::fs::read(path)? != original {
            return Err(std::io::Error::other(
                "the login file changed while its entries were being retired; run the command \
                 again",
            ));
        }
        std::fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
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

/// What [`adopt_custody`] found or did.
#[derive(Debug, Clone, PartialEq)]
pub enum Adoption {
    /// The holder record naming this device was written; the entry as saved.
    Adopted(Account),
    /// The entry already had a holder record (written by hand, by an earlier
    /// adoption, or by any other custody); nothing was changed.
    AlreadyHeld(Account),
}

/// Take custody **in place** of the login `account` already stored in this
/// store (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Adopting a login
/// already in the proxy's store, decision Q80): under the account's
/// credential-file lock, re-read the entry and its key file and save the
/// entry with a holder record naming `device`, `status = "active"`.
///
/// Unlike [`commit_custody`] it never writes the key file: the login is the
/// one already stored, read under the lock, so a concurrent writer can never
/// be overwritten by an older copy, and a crash at any point leaves the key
/// file as it was. A refresh journal is kept, not dropped: it can only belong
/// to the login stored under this name, and the next refresh of the now held
/// login recovers it ([`crate::held::refresh_held_login`]).
///
/// An entry that already has a holder record is returned unchanged
/// ([`Adoption::AlreadyHeld`]), whatever device it names. Refuses an
/// encrypted account, a missing entry or key file, and a login that is not a
/// shape the proxy can hold.
pub async fn adopt_custody(
    config: &CredentialsConfig,
    account: &Account,
    device: &str,
) -> crate::Result<Adoption> {
    let label = format!("{}:{}", account.agent.cli_arg(), account.name);
    let lock = lock_account_credentials(config, account).await?;
    let mut registry = load_registry(config).await?;
    let Some(entry) = registry
        .accounts
        .iter_mut()
        .find(|entry| entry.name == account.name && entry.agent == account.agent)
    else {
        return Err(crate::Error::AccountNotFound(label));
    };
    if entry.holder.is_some() {
        return Ok(Adoption::AlreadyHeld(entry.clone()));
    }
    if entry.encrypted {
        return Err(crate::Error::Validation(format!(
            "{label} is encrypted at rest; the LLM proxy cannot open an encrypted account, so it \
             cannot hold it (`ah credentials decrypt` it first)"
        )));
    }
    let payload = read_account_credentials(config, entry, None).await?;
    let Some(sha) = refresh_token_sha256(entry.agent, &payload) else {
        return Err(crate::Error::Validation(format!(
            "{label} is not a login the LLM proxy can hold"
        )));
    };
    entry.holder = Some(HolderRecord::new(device, sha));
    entry.status = AccountStatus::Active;
    entry.credential_kind = Some(crate::kind::CredentialKind::RotatingToken);
    let adopted = entry.clone();
    save_registry(config, &registry).await?;
    drop(lock);
    Ok(Adoption::Adopted(adopted))
}

/// Something wrong with a holder record naming this device (one written by
/// hand, or by any custody), as [`held_record_problems`] reports it. Nothing
/// is repaired: the record and the key file are the operator's, and a wrong
/// repair could destroy the one copy of a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldRecordProblem {
    /// The entry is marked retired although its record names this device.
    Retired,
    /// The entry is encrypted at rest, which the proxy cannot open.
    Encrypted,
    /// No key file holds the login.
    KeyFileMissing,
    /// The key file cannot be read as JSON.
    KeyFileUnreadable,
    /// The key file holds no login of a shape the proxy can hold.
    NotHoldable,
}

impl HeldRecordProblem {
    /// The stable code reported in JSON.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Retired => "held_record_retired",
            Self::Encrypted => "held_record_encrypted",
            Self::KeyFileMissing => "held_record_key_file_missing",
            Self::KeyFileUnreadable => "held_record_key_file_unreadable",
            Self::NotHoldable => "held_record_not_holdable",
        }
    }

    /// What it means, for the operator.
    pub fn message(&self) -> &'static str {
        match self {
            Self::Retired => {
                "the entry is retired although its holder record names this device; the proxy \
                 does not serve it"
            }
            Self::Encrypted => "the entry is encrypted at rest; the proxy cannot open it",
            Self::KeyFileMissing => {
                "no key file holds the login, so the proxy has nothing to serve; the vault \
                 object is left as it is"
            }
            Self::KeyFileUnreadable => {
                "the key file cannot be read as a login; the vault object is left as it is"
            }
            Self::NotHoldable => {
                "the key file holds no login the proxy can hold (a Codex ChatGPT, grok OIDC, \
                 Amp OAuth or Claude Code claude.ai login); the vault object is left as it is"
            }
        }
    }
}

/// The problems of `account`'s holder record, which names this device: what
/// keeps the proxy from serving it. Empty for a sound record. Reads the key
/// file; changes nothing.
pub async fn held_record_problems(
    config: &CredentialsConfig,
    account: &Account,
) -> Vec<HeldRecordProblem> {
    let mut problems = Vec::new();
    if account.status == AccountStatus::Retired {
        problems.push(HeldRecordProblem::Retired);
    }
    if account.encrypted {
        problems.push(HeldRecordProblem::Encrypted);
        return problems;
    }
    let present = credential_file_path(config, &account.name, &account.agent, false)
        .is_ok_and(|path| path.is_file());
    if !present {
        problems.push(HeldRecordProblem::KeyFileMissing);
        return problems;
    }
    match read_account_credentials(config, account, None).await {
        Ok(payload) if refresh_token_sha256(account.agent, &payload).is_some() => {}
        Ok(_) => problems.push(HeldRecordProblem::NotHoldable),
        Err(_) => problems.push(HeldRecordProblem::KeyFileUnreadable),
    }
    problems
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

/// [`retire_account_while_locked`] for a handover, whose journal recorded
/// the name the key file is retired under before the rename (decision Q72,
/// step D3): the plain key file is renamed to `retired_key_file`.
pub async fn retire_account_while_locked_as(
    config: &CredentialsConfig,
    account: &Account,
    holder: HolderRecord,
    retired_key_file: &Path,
) -> crate::Result<Vec<PathBuf>> {
    let mut renamed = Vec::new();
    let plain = credential_file_path(config, &account.name, &account.agent, false)?;
    if plain.is_file() {
        retire_file_as(&plain, retired_key_file)?;
        renamed.push(retired_key_file.to_path_buf());
    }
    let encrypted = credential_file_path(config, &account.name, &account.agent, true)?;
    if encrypted.is_file() {
        renamed.push(retire_file(&encrypted, CopyOwner::AgentHarbor)?);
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

    /// Decision Q80: adopting a login already in the store writes only the
    /// holder record, never the key file, keeps a refresh journal for the
    /// next refresh to recover, leaves an entry that already has a holder
    /// record (a hand-written one) unchanged, and refuses what the proxy
    /// cannot hold.
    #[tokio::test]
    async fn adoption_writes_only_the_holder_record() {
        let dir = tempfile::tempdir().unwrap();
        let config = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let account = Account::new("work".into(), AgentSoftware::Codex);
        let mut registry = AccountRegistry::new();
        registry.accounts.push(account.clone());
        save_registry(&config, &registry).await.unwrap();
        crate::storage::write_account_credentials(
            &config,
            &account,
            &codex("fake-rt-adopt"),
            None,
            None,
        )
        .await
        .unwrap();
        let key = credential_file_path(&config, "work", &AgentSoftware::Codex, false).unwrap();
        let key_before = std::fs::read(&key).unwrap();
        let journal = crate::held::journal_path(&config, &account).unwrap();
        std::fs::write(&journal, b"{\"state\":\"sent\"}").unwrap();

        let Adoption::Adopted(held) = adopt_custody(&config, &account, "dev1").await.unwrap()
        else {
            panic!("an unheld login is adopted");
        };
        let holder = held.holder.clone().unwrap();
        assert_eq!(holder.device, "dev1");
        assert_eq!(
            holder.handed_over_refresh_token_sha256,
            sha256_hex("fake-rt-adopt")
        );
        assert_eq!(
            std::fs::read(&key).unwrap(),
            key_before,
            "the key file is untouched"
        );
        assert!(journal.exists(), "the journal is kept for the next refresh");
        assert!(held_record_problems(&config, &held).await.is_empty());

        // Again: already held, nothing changes.
        let registry_before = std::fs::read(config.accounts_file().unwrap()).unwrap();
        assert!(matches!(
            adopt_custody(&config, &account, "dev1").await.unwrap(),
            Adoption::AlreadyHeld(_)
        ));
        assert_eq!(
            std::fs::read(config.accounts_file().unwrap()).unwrap(),
            registry_before
        );

        // A hand-written record without the key file is reported, not fixed.
        std::fs::remove_file(&key).unwrap();
        assert_eq!(
            held_record_problems(&config, &held).await,
            vec![HeldRecordProblem::KeyFileMissing]
        );
        std::fs::write(&key, b"{\"OPENAI_API_KEY\":\"sk-fake\"}").unwrap();
        assert_eq!(
            held_record_problems(&config, &held).await,
            vec![HeldRecordProblem::NotHoldable]
        );

        // An API key and an encrypted entry are refused, a missing entry too.
        let api = Account::new("api".into(), AgentSoftware::Codex);
        let mut registry = load_registry(&config).await.unwrap();
        registry.accounts.push(api.clone());
        let mut sealed = Account::new("sealed".into(), AgentSoftware::Codex);
        sealed.encrypted = true;
        registry.accounts.push(sealed.clone());
        save_registry(&config, &registry).await.unwrap();
        crate::storage::write_account_credentials(
            &config,
            &api,
            &json!({ "OPENAI_API_KEY": "sk-fake" }),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(adopt_custody(&config, &api, "dev1").await.is_err());
        assert!(adopt_custody(&config, &sealed, "dev1").await.is_err());
        let missing = Account::new("missing".into(), AgentSoftware::Grok);
        assert!(adopt_custody(&config, &missing, "dev1").await.is_err());
        let registry = load_registry(&config).await.unwrap();
        assert!(
            registry
                .accounts
                .iter()
                .filter(|entry| entry.name != "work")
                .all(|entry| entry.holder.is_none()),
            "a refused adoption writes no record"
        );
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
            vec![LoginCopy::whole_file(same.clone(), CopyOwner::Native)]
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

    /// Decision Q57: Goose's `chatgpt_codex` and `xai_oauth` `tokens.json`
    /// are copies of a held Codex or grok login (the whole file), found by
    /// the refresh token's hash at the top level and listed among the native
    /// files.
    #[test]
    fn goose_token_files_are_copies_of_held_logins() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".config/goose");
        let chatgpt = crate::goose_login::tokens_file(&config, "chatgpt_codex");
        let xai = crate::goose_login::tokens_file(&config, "xai_oauth");
        for (file, refresh) in [(&chatgpt, "fake-goose-rt-1"), (&xai, "fake-goose-rt-2")] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(
                file,
                json!({
                    "access_token": "a",
                    "refresh_token": refresh,
                    "expires_at": "2026-10-25T10:00:00Z",
                })
                .to_string(),
            )
            .unwrap();
        }
        let candidates = vec![
            (chatgpt.clone(), CopyOwner::Native),
            (xai.clone(), CopyOwner::Native),
        ];
        assert_eq!(
            find_copies(
                AgentSoftware::Codex,
                &sha256_hex("fake-goose-rt-1"),
                &candidates
            ),
            vec![LoginCopy::whole_file(chatgpt.clone(), CopyOwner::Native)]
        );
        assert_eq!(
            find_copies(
                AgentSoftware::Grok,
                &sha256_hex("fake-goose-rt-2"),
                &candidates
            ),
            vec![LoginCopy::whole_file(xai.clone(), CopyOwner::Native)]
        );
        // Another agent's login is never matched by a top-level token.
        assert!(
            find_copies(
                AgentSoftware::Claude,
                &sha256_hex("fake-goose-rt-1"),
                &candidates
            )
            .is_empty()
        );
        assert!(
            crate::goose_login::native_token_files(AgentSoftware::Codex, Some(dir.path()))
                .iter()
                .any(|file| file.ends_with(".config/goose/chatgpt_codex/tokens.json"))
        );
        assert!(
            crate::goose_login::native_token_files(AgentSoftware::Claude, Some(dir.path()))
                .is_empty()
        );
    }

    /// The review of G5: custody of OpenCode's ChatGPT and SuperGrok logins
    /// retires their entries only; OpenCode's other logins stay in
    /// `auth.json` (mode `0600`), and the original file is kept whole under
    /// the retired name.
    #[test]
    fn entries_of_a_multi_login_file_are_retired_keeping_the_other_logins() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let original = serde_json::to_vec_pretty(&json!({
            "openai": { "type": "oauth", "refresh": "fake-chatgpt-rt", "access": "a", "expires": 1 },
            "xai": { "type": "oauth", "refresh": "fake-xai-rt", "access": "a", "expires": 1 },
            "openrouter": { "type": "api", "key": "fake-openrouter" },
            "opencode": { "type": "api", "key": "fake-zen" },
        }))
        .unwrap();
        std::fs::write(&file, &original).unwrap();
        let candidates = vec![(file.clone(), CopyOwner::Native)];

        // Each held login is found as its own entry of the file.
        let chatgpt = find_copies(
            AgentSoftware::Codex,
            &sha256_hex("fake-chatgpt-rt"),
            &candidates,
        );
        let xai = find_copies(AgentSoftware::Grok, &sha256_hex("fake-xai-rt"), &candidates);
        assert_eq!(chatgpt[0].entries, vec!["openai".to_string()]);
        assert_eq!(xai[0].entries, vec!["xai".to_string()]);
        // One file, one rewrite.
        let merged = merge_copies(chatgpt.into_iter().chain(xai));
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].entries,
            vec!["openai".to_string(), "xai".to_string()]
        );

        let retired = retire_copy(&merged[0]).unwrap();
        assert!(
            retired.to_string_lossy().contains(".retired-by-agent-harbor-"),
            "{}",
            retired.display()
        );
        assert_eq!(
            std::fs::read(&retired).unwrap(),
            original,
            "the original is kept"
        );
        let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let mut keys: Vec<&String> = kept.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["opencode", "openrouter"]);
        assert_eq!(kept["opencode"]["key"], "fake-zen");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for path in [&file, &retired] {
                let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{}", path.display());
            }
        }
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);

        // A file left with no other entry is renamed whole.
        let only = dir.path().join("only.json");
        std::fs::write(
            &only,
            json!({ "xai": { "type": "oauth", "refresh": "r" } }).to_string(),
        )
        .unwrap();
        let moved = retire_entries(&only, &["xai".to_string()], CopyOwner::AgentHarbor).unwrap();
        assert!(!only.exists());
        assert!(moved.to_string_lossy().contains(".retired-"));
        // A file that is not a JSON object is left alone.
        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, b"fake-secret not json").unwrap();
        assert!(retire_entries(&broken, &["xai".to_string()], CopyOwner::Native).is_err());
        assert_eq!(std::fs::read(&broken).unwrap(), b"fake-secret not json");
    }

    /// G6: Amp's `secrets.json` holds one pair of entries per server; the
    /// held login's pair is found by its refresh token and retired alone.
    #[test]
    fn the_held_amp_login_is_retired_from_secrets_json_by_entry() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secrets.json");
        std::fs::write(
            &file,
            json!({
                "apiKey@https://ampcode.com/": "fake-access",
                "oauth-refresh-token@https://ampcode.com/": "fake-amp-rt",
                "apiKey@https://amp.example.test/": "sgamp_user_fakekey0001",
            })
            .to_string(),
        )
        .unwrap();
        let copies = find_copies(
            AgentSoftware::Amp,
            &sha256_hex("fake-amp-rt"),
            &[(file.clone(), CopyOwner::Native)],
        );
        assert_eq!(copies.len(), 1);
        let mut entries = copies[0].entries.clone();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                "apiKey@https://ampcode.com/".to_string(),
                "oauth-refresh-token@https://ampcode.com/".to_string()
            ]
        );
        retire_copy(&copies[0]).unwrap();
        let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            kept,
            json!({ "apiKey@https://amp.example.test/": "sgamp_user_fakekey0001" })
        );
        assert_eq!(
            native_login_files(AgentSoftware::Amp, Some(Path::new("/home/fake")))
                .last()
                .map(|path| path.ends_with(".local/share/amp/secrets.json")),
            Some(true)
        );
    }
    /// G2 (Q40): Claude Code's `.credentials.json` also holds its MCP
    /// servers' logins; only the held claude.ai login's entry is retired,
    /// and a file holding nothing else is renamed whole.
    #[test]
    fn the_held_claude_login_is_retired_from_credentials_json_by_entry() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".credentials.json");
        let login = json!({
            "accessToken": "sk-ant-oat01-fake-access",
            "refreshToken": "sk-ant-ort01-fake-refresh",
            "expiresAt": 1_900_000_000_000_i64,
        });
        std::fs::write(
            &file,
            json!({
                "claudeAiOauth": login,
                "mcpOAuth": { "fake-server": { "accessToken": "fake-mcp" } },
            })
            .to_string(),
        )
        .unwrap();
        let sha = sha256_hex("sk-ant-ort01-fake-refresh");
        let copies = find_copies(
            AgentSoftware::Claude,
            &sha,
            &[(file.clone(), CopyOwner::Native)],
        );
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].entries, vec![CLAUDE_LOGIN_ENTRY.to_string()]);
        assert!(
            find_copies(
                AgentSoftware::Claude,
                &sha256_hex("other"),
                &[(file.clone(), CopyOwner::Native)]
            )
            .is_empty()
        );
        retire_copy(&copies[0]).unwrap();
        let kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            kept,
            json!({ "mcpOAuth": { "fake-server": { "accessToken": "fake-mcp" } } })
        );

        let only = dir.path().join("only").join(".credentials.json");
        std::fs::create_dir_all(only.parent().unwrap()).unwrap();
        std::fs::write(&only, json!({ "claudeAiOauth": login }).to_string()).unwrap();
        let copies = find_copies(
            AgentSoftware::Claude,
            &sha,
            &[(only.clone(), CopyOwner::Native)],
        );
        retire_copy(&copies[0]).unwrap();
        assert!(
            !only.exists(),
            "a file holding only the login is renamed whole"
        );

        let files = native_login_files(AgentSoftware::Claude, Some(Path::new("/home/fake")));
        assert!(files.contains(&PathBuf::from("/home/fake/.claude/.credentials.json")));
        assert!(files.contains(&PathBuf::from(
            "/home/fake/.config/claude/.credentials.json"
        )));
    }
}
