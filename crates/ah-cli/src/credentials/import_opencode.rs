// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials import opencode` (`specs/Remote-LLM-Proxy-Coverage.md`
//! G5, decision Q39; `specs/CLI/credentials.md`).
//!
//! OpenCode keeps every provider login in one `auth.json`
//! ([`ah_credentials::opencode_login`]). The import reads it (or
//! `OPENCODE_AUTH_CONTENT` when that holds JSON, as OpenCode does) and
//! stores **one account per login it can serve**:
//!
//! - Zen and Go keys, the Copilot login and OpenAI / Anthropic / Google keys
//!   become `opencode` accounts, stored and sealed for sync like any static
//!   key;
//! - the ChatGPT login becomes a held **Codex** login and the SuperGrok login
//!   a held **grok** login, taken into custody on the remote LLM proxy's
//!   credential store exactly as a Codex or grok import is: the other copies
//!   are retired (OpenCode's own `auth.json` only after a per-file
//!   confirmation on a terminal), and the held login serves `codex`/`grok`
//!   and `opencode` sessions alike. Elsewhere these rotating logins are not
//!   imported: a second refresher of the same login next to OpenCode's own
//!   would trip the provider's reuse detection.
//!
//! Custody retires only the `openai` and `xai` entries of OpenCode's
//! `auth.json`: the file is rewritten without them, keeping OpenCode's other
//! logins, and its original is kept under the retired name
//! ([`ah_credentials::custody::retire_entries`]).
//!
//! The account names are `<name>-<kind>` (`work-zen`, `work-chatgpt`, ...),
//! or `<name>` alone when there is exactly one login to import. Every name
//! is checked before anything is written, including against the accounts
//! of the other agents serving OpenCode sessions (a held Codex or grok
//! login and an OpenCode account of one name would shadow each other). The
//! rotating logins are taken into custody before any static account is
//! written, so a failed custody leaves no account behind. Nothing here
//! prints a token.

#![allow(clippy::disallowed_methods)] // CLI output on stdout/stderr.

use std::path::PathBuf;

use ah_credentials::opencode_login::{self, OpencodeEntry, OpencodeLogin};
use ah_credentials::storage::{credential_file_path, write_account_credentials};
use ah_credentials::validation::validate_account_name;
use ah_credentials::{Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig};
use anyhow::{Context as _, Result};
use chrono::Utc;
use serde_json::{Value, json};

use crate::credentials::{custody, vault_bridge};

/// Where the logins were read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginSource {
    /// `OPENCODE_AUTH_CONTENT`.
    Environment,
    /// An `auth.json` file.
    File(PathBuf),
}

impl LoginSource {
    fn describe(&self) -> String {
        match self {
            Self::Environment => opencode_login::AUTH_CONTENT_ENV.to_string(),
            Self::File(path) => path.display().to_string(),
        }
    }
}

/// Read OpenCode's logins as OpenCode does: `OPENCODE_AUTH_CONTENT` when it
/// holds JSON, else the first `auth.json` that exists
/// ([`opencode_login::native_auth_files`]).
pub fn read_logins(auth_content: Option<&str>, files: &[PathBuf]) -> Result<(LoginSource, Value)> {
    if let Some(content) = auth_content.filter(|content| !content.trim().is_empty()) {
        if let Ok(value) = serde_json::from_str::<Value>(content) {
            return Ok((LoginSource::Environment, value));
        }
    }
    for file in files {
        let bytes = match std::fs::read(file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", file.display()));
            }
        };
        // The parse error is dropped on purpose: it can quote the file.
        let value = serde_json::from_slice::<Value>(&bytes)
            .map_err(|_| anyhow::anyhow!("{} is not valid JSON", file.display()))?;
        return Ok((LoginSource::File(file.clone()), value));
    }
    anyhow::bail!(
        "no OpenCode logins found: {} is not set and none of these exist: {}\n\
         Hint: sign in with `opencode auth login` (or `/connect` in OpenCode) first.",
        opencode_login::AUTH_CONTENT_ENV,
        files
            .iter()
            .map(|file| file.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// One account the import stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedAccount {
    /// The account name.
    pub name: String,
    /// The OpenCode provider id the login came from.
    pub provider: String,
    /// The login.
    pub login: OpencodeLogin,
}

/// What the import stores and what it leaves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    /// The accounts to store, in `auth.json` order (sorted by provider id).
    pub accounts: Vec<PlannedAccount>,
    /// `(provider id, reason)` of every entry not imported.
    pub skipped: Vec<(String, String)>,
}

/// Plan the import of `entries`: which logins become accounts, under which
/// names (`base` is the operator's name, or the generated one when
/// `named` is false), and why the others are skipped. Rotating logins are
/// imported only on the remote LLM proxy's store (`proxy_store`).
pub fn plan_import(
    entries: Vec<OpencodeEntry>,
    base: &str,
    named: bool,
    proxy_store: bool,
) -> ImportPlan {
    let mut plan = ImportPlan::default();
    let mut logins: Vec<(String, OpencodeLogin)> = Vec::new();
    for entry in entries {
        match entry.login {
            Err(reason) => plan.skipped.push((entry.provider, reason)),
            Ok(login) if is_placeholder(&login) => plan.skipped.push((
                entry.provider,
                format!(
                    "a remote LLM proxy placeholder (`{}`), not a credential: the proxy host holds \
                     the real login",
                    ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN
                ),
            )),
            Ok(login) if login.rotates() && !proxy_store => plan.skipped.push((
                entry.provider,
                format!(
                    "the {} login rotates its refresh token, so it is imported only on the \
                     remote LLM proxy host, which takes it into custody and retires OpenCode's \
                     copy; a second copy next to OpenCode's own would be revoked by the \
                     provider's reuse detection",
                    login.name_suffix()
                ),
            )),
            Ok(login) => logins.push((entry.provider, login)),
        }
    }
    let single = named && logins.len() == 1;
    plan.accounts = logins
        .into_iter()
        .map(|(provider, login)| PlannedAccount {
            name: if single {
                base.to_string()
            } else {
                format!("{base}-{}", login.name_suffix())
            },
            provider,
            login,
        })
        .collect();
    plan
}

/// Whether `login` carries the remote proxy's placeholder instead of a
/// credential (a device's OpenCode running through the proxy).
fn is_placeholder(login: &OpencodeLogin) -> bool {
    let placeholder = ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN;
    match login {
        OpencodeLogin::GatewayKey { key, .. } | OpencodeLogin::ProviderKey { key, .. } => {
            key == placeholder
        }
        OpencodeLogin::ChatGpt { refresh, .. } | OpencodeLogin::SuperGrok { refresh, .. } => {
            refresh == placeholder
        }
        OpencodeLogin::Copilot { token } => token == placeholder,
    }
}

/// `ah credentials import opencode [name]`.
pub async fn import_opencode(
    name: Option<String>,
    encrypted: bool,
    passphrase: Option<&str>,
    vault_passphrase: Option<String>,
    config: &CredentialsConfig,
    json_output: bool,
) -> Result<()> {
    let auth_content = std::env::var(opencode_login::AUTH_CONTENT_ENV).ok();
    let files = opencode_login::native_auth_files(dirs::home_dir().as_deref());
    let (source, auth) = read_logins(auth_content.as_deref(), &files)?;
    let proxy_device = ah_credentials::proxy_store::proxy_store_device(config);
    let named = name.is_some();
    let base = name.unwrap_or_else(|| format!("opencode-{}", Utc::now().format("%Y%m%d%H%M%S")));
    let plan = plan_import(
        opencode_login::parse_auth_json(&auth),
        &base,
        named,
        proxy_device.is_some(),
    );
    for (provider, reason) in &plan.skipped {
        eprintln!("Skipped OpenCode's `{provider}` login: {reason}");
    }
    if plan.accounts.is_empty() {
        anyhow::bail!(
            "{} holds no OpenCode login Agent Harbor can serve (see the skipped logins above)",
            source.describe()
        );
    }
    if proxy_device.is_some() && encrypted {
        anyhow::bail!(
            "this host's credential store is served by the remote LLM proxy, which cannot open an \
             encrypted account; omit --encrypted"
        );
    }

    // Every name first: nothing is written when one is taken, or when it
    // would shadow (or be shadowed by) an account of another agent serving
    // the same sessions (decision Q39: a capture session names its account
    // by name only).
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    let existing = registry.all_accounts().await;
    for planned in &plan.accounts {
        let agent = planned.login.account_agent();
        validate_account_name(&planned.name)
            .map_err(|error| anyhow::anyhow!("Invalid account name '{}': {error}", planned.name))?;
        if !registry.is_name_available_for_agent(&planned.name, &agent).await {
            anyhow::bail!(
                "Account '{}' already exists for {} agent (nothing was imported)",
                planned.name,
                agent.cli_arg()
            );
        }
        if let Some(other) = ah_credentials::held::family_name_conflict(
            &existing,
            &planned.name,
            agent,
            planned.login.rotates(),
        ) {
            anyhow::bail!(
                "Account '{}' already exists for {} agent, and both would serve OpenCode \
                 sessions, which name their account by name only; pass another NAME (nothing \
                 was imported)",
                planned.name,
                other.agent.cli_arg()
            );
        }
        if registry.is_alias_taken(&planned.name).await {
            anyhow::bail!(
                "'{}' is already used as an alias (nothing was imported)",
                planned.name
            );
        }
    }

    // The copies of the rotating logins, confirmed (native ones on a
    // terminal) before anything is stored.
    let now = Utc::now();
    let mut held_copies = Vec::new();
    for planned in plan.accounts.iter().filter(|planned| planned.login.rotates()) {
        let agent = planned.login.account_agent();
        let payload = planned.login.stored_payload(now);
        let sha = ah_credentials::custody::refresh_token_sha256(agent, &payload)
            .context("a rotating OpenCode login has a refresh token")?;
        held_copies.extend(custody::find_local_copies(agent, &sha));
    }
    // One file can hold both rotating logins: it is rewritten once, without
    // both entries, and its retired original holds both.
    let held_copies = ah_credentials::custody::merge_copies(held_copies);
    custody::confirm_native_copies(&held_copies, "ah credentials import opencode")?;

    // Rotating logins first (custody on the proxy's store, planned only
    // there): a failure here leaves no static account written. The copies
    // are retired once, before the first custody commit, as `take_custody`
    // does for a single login; the static accounts are then written through
    // a registry reloaded after the custody commits.
    let mut reported = Vec::new();
    let mut retired = if held_copies.is_empty() {
        Vec::new()
    } else {
        custody::retire_copies(&held_copies)?
    };
    let device = proxy_device.unwrap_or_default();
    for planned in plan.accounts.iter().filter(|planned| planned.login.rotates()) {
        let agent = planned.login.account_agent();
        let payload = planned.login.stored_payload(now);
        let mut account = Account::new(planned.name.clone(), agent);
        account.status = AccountStatus::Active;
        account.last_used = Utc::now();
        account.credential_kind =
            crate::credentials::acquisition_service::recorded_login_kind(&agent, &payload);
        let (held, mut report) = custody::take_custody(
            config,
            account,
            &payload,
            &device,
            &[],
            vault_passphrase.clone(),
            ah_credentials::vault_account::MintedBy::Import,
        )
        .await?;
        report.retired = std::mem::take(&mut retired);
        let file = credential_file_path(config, &held.name, &held.agent, false)
            .context("credential path")?;
        reported.push(Reported {
            account: held,
            provider: planned.provider.clone(),
            file,
            held: Some(report),
            seal: None,
        });
    }

    // Static logins, through a registry that sees the custody commits.
    registry.load().await?;
    for planned in plan.accounts.iter().filter(|planned| !planned.login.rotates()) {
        let payload = planned.login.stored_payload(now);
        let mut account = Account::new(planned.name.clone(), AgentSoftware::Opencode);
        account.encrypted = encrypted;
        account.status = AccountStatus::Active;
        account.last_used = Utc::now();
        registry.add_account(account.clone()).await?;
        registry.save().await?;
        // The name is stored again: a removal of it recorded while the vault
        // was locked must not be sealed over the imported account.
        vault_bridge::drop_pending_removal(config, &account.name, &account.agent)?;
        let kdf = if encrypted {
            Some(config.kdf_params()?)
        } else {
            None
        };
        let file = write_account_credentials(config, &account, &payload, passphrase, kdf).await?;
        let seal = vault_bridge::seal_after_store(
            config,
            &account.name,
            &account.agent,
            vault_passphrase.clone(),
            passphrase,
        )
        .await;
        reported.push(Reported {
            account,
            provider: planned.provider.clone(),
            file,
            held: None,
            seal: Some(seal),
        });
    }

    report_import(&source, &reported, &plan.skipped, json_output)
}

/// One stored account, for the report.
struct Reported {
    account: Account,
    provider: String,
    file: PathBuf,
    held: Option<custody::CustodyReport>,
    seal: Option<vault_bridge::SealAfterStore>,
}

/// Print what was imported (one JSON document with `--json`) and fail when
/// a held login's verification refresh was rejected.
fn report_import(
    source: &LoginSource,
    reported: &[Reported],
    skipped: &[(String, String)],
    json_output: bool,
) -> Result<()> {
    if json_output {
        let accounts: Vec<Value> = reported
            .iter()
            .map(|entry| {
                json!({
                    "account": entry.account.name,
                    "agent": entry.account.agent.cli_arg(),
                    "opencode_provider": entry.provider,
                    "encrypted": entry.account.encrypted,
                    "credential_file": entry.file.display().to_string(),
                    "held": entry.held.is_some(),
                    "vault_object": match (&entry.seal, &entry.held) {
                        (Some(vault_bridge::SealAfterStore::Sealed(id)), _) => Some(id.clone()),
                        (_, Some(report)) => report.tombstone.clone(),
                        _ => None,
                    },
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "imported",
                "agent": "opencode",
                "source": source.describe(),
                "accounts": accounts,
                "skipped": skipped
                    .iter()
                    .map(|(provider, reason)| json!({ "provider": provider, "reason": reason }))
                    .collect::<Vec<_>>(),
            }))?
        );
    } else {
        for entry in reported {
            println!(
                "Imported OpenCode's `{}` login as {} account {} at {}",
                entry.provider,
                entry.account.agent.cli_arg(),
                entry.account.name,
                entry.file.display()
            );
            if let Some(seal) = &entry.seal {
                eprintln!("  {}", vault_bridge::seal_after_store_note(seal));
            }
        }
    }
    if matches!(source, LoginSource::Environment) && reported.iter().any(|e| e.held.is_some()) {
        eprintln!(
            "  Note: the logins were read from {}; whatever sets it holds another copy of the \
             held login(s). Stop setting it: the proxy host is now the only holder.",
            opencode_login::AUTH_CONTENT_ENV
        );
    }
    let mut failure = None;
    for entry in reported {
        if let Some(report) = &entry.held {
            if let Err(error) = custody::finish_custody_report(&entry.account, report) {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<OpencodeEntry> {
        opencode_login::parse_auth_json(&json!({
            "opencode": { "type": "api", "key": "fake-zen" },
            "openai": { "type": "oauth", "refresh": "fake-r", "access": "fake-a", "expires": 1 },
            "xai": { "type": "oauth", "refresh": "fake-xr", "access": "fake-xa", "expires": 1 },
            "github-copilot": { "type": "oauth", "refresh": "gho_x", "access": "gho_x", "expires": 0 },
            "opencode-go": { "type": "api", "key": "ah-proxy-managed" },
            "openrouter": { "type": "api", "key": "fake-or" },
        }))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_proxy_store_imports_every_servable_login_under_suffixed_names() {
        let plan = plan_import(entries(), "work", true, true);
        let names: Vec<(&str, AgentSoftware)> = plan
            .accounts
            .iter()
            .map(|planned| (planned.name.as_str(), planned.login.account_agent()))
            .collect();
        assert_eq!(
            names,
            vec![
                // In `auth.json` provider-id order.
                ("work-copilot", AgentSoftware::Opencode),
                ("work-chatgpt", AgentSoftware::Codex),
                ("work-zen", AgentSoftware::Opencode),
                ("work-supergrok", AgentSoftware::Grok),
            ]
        );
        let skipped: Vec<&str> =
            plan.skipped.iter().map(|(provider, _)| provider.as_str()).collect();
        // The placeholder is never imported; OpenRouter keys are not served.
        assert_eq!(skipped, vec!["opencode-go", "openrouter"]);
        assert!(plan.skipped[0].1.contains("placeholder"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn elsewhere_rotating_logins_are_skipped_and_a_single_login_keeps_its_name() {
        let plan = plan_import(entries(), "work", true, false);
        let names: Vec<&str> = plan.accounts.iter().map(|planned| planned.name.as_str()).collect();
        assert_eq!(names, vec!["work-copilot", "work-zen"]);
        assert!(
            plan.skipped
                .iter()
                .any(|(provider, reason)| provider == "openai" && reason.contains("proxy host"))
        );

        let single = opencode_login::parse_auth_json(&json!({
            "opencode": { "type": "api", "key": "fake-zen" },
        }));
        let plan = plan_import(single.clone(), "work", true, false);
        assert_eq!(plan.accounts[0].name, "work");
        // A generated base name keeps the suffix.
        let plan = plan_import(single, "opencode-20261023", false, false);
        assert_eq!(plan.accounts[0].name, "opencode-20261023-zen");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn logins_are_read_from_the_environment_first_then_the_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("missing/auth.json");
        let file = temp.path().join("auth.json");
        std::fs::write(&file, r#"{"opencode":{"type":"api","key":"fake-file"}}"#).expect("write");
        let files = vec![missing.clone(), file.clone()];

        let (source, value) = read_logins(
            Some(r#"{"opencode":{"type":"api","key":"fake-env"}}"#),
            &files,
        )
        .expect("env");
        assert_eq!(source, LoginSource::Environment);
        assert_eq!(value["opencode"]["key"], "fake-env");
        // Invalid JSON in the variable is ignored, as OpenCode ignores it.
        let (source, value) = read_logins(Some("not json"), &files).expect("file");
        assert_eq!(source, LoginSource::File(file.clone()));
        assert_eq!(value["opencode"]["key"], "fake-file");

        assert!(read_logins(None, std::slice::from_ref(&missing)).is_err());
        std::fs::write(&file, "fake-secret not json").expect("write");
        let error = read_logins(None, &files).expect_err("invalid");
        assert!(!format!("{error:#}").contains("fake-secret"));
    }
}
