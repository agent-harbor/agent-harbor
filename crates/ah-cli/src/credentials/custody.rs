// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Single-holder custody of rotating logins through the existing credential
//! commands (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy
//! host, § Retiring the other copies, § Sync of held logins; decision Q18 as
//! revised).
//!
//! There is no custody subcommand. On the remote LLM proxy's credential
//! store (its `llm-proxy-store.json` names this host's vault device,
//! [`ah_credentials::proxy_store`]):
//!
//! - `ah credentials add` / `import` of a Codex ChatGPT or Grok OIDC login
//!   take custody ([`take_custody`]) instead of sealing the login for sync;
//! - `ah credentials pull` takes custody of a handover object addressed to
//!   this device ([`take_handover`]).
//!
//! On a device of the same vault, `ah credentials push` hands such a login
//! over ([`plan_handovers`] / [`execute_handovers`]) when the server's proxy
//! registration names that store, and refuses to push a live copy of an
//! account the proxy holds ([`refuse_held_copies`]).
//!
//! Retiring renames, never deletes. A copy in the agent's own native files
//! is moved only after the operator confirms it on a terminal
//! ([`confirm_native_copies`]); without a terminal the command stops before
//! anything is changed. Nothing here prints a token.

#![allow(clippy::disallowed_methods)] // CLI prompts on stderr/stdin.

use std::collections::BTreeSet;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;

use ah_credentials::custody::{self, CopyOwner, LoginCopy};
use ah_credentials::held::{self, HeldFailure, HeldLoginShape, RefreshEndpoints, RefreshRequest};
use ah_credentials::storage::{load_registry, lock_account_credentials, read_account_credentials};
use ah_credentials::vault_account::handover::{
    INTAKE_JOURNAL_FORMAT, IntakeJournal, IntakeStep, write_intake_journal,
};
use ah_credentials::vault_account::{CredentialEntry, CredentialStatus};
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialsConfig, HolderRecord, RegistryVaultPayload,
};
use ah_rest_api_contract::LlmProxyRegistration;
use ah_vault::Vault;
use anyhow::{Context as _, Result, bail};
use serde_json::Value;

use crate::credentials::vault_bridge;

/// The CLI error code of a refused local use or push of a held login
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins, Q23).
pub const CREDENTIAL_HELD_BY_LLM_PROXY: &str = "credential_held_by_llm_proxy";

/// Whether holding is defined for logins of `agent` at all.
pub fn holdable_agent(agent: AgentSoftware) -> bool {
    matches!(
        agent,
        AgentSoftware::Codex | AgentSoftware::Grok | AgentSoftware::Amp | AgentSoftware::Claude
    )
}

/// Whether `payload` is a login the proxy can hold.
pub fn holdable_login(agent: AgentSoftware, payload: &Value) -> bool {
    HeldLoginShape::of(agent, payload).is_some()
}

/// The native credential file of `agent` inside an AH-managed agent home,
/// relative to the home.
fn managed_home_relative(agent: AgentSoftware) -> Option<&'static str> {
    match agent {
        AgentSoftware::Codex => Some(".codex/auth.json"),
        AgentSoftware::Grok => Some(".grok/auth.json"),
        AgentSoftware::Opencode => Some(".local/share/opencode/auth.json"),
        AgentSoftware::Amp => Some(".local/share/amp/secrets.json"),
        AgentSoftware::Claude => Some(".claude/.credentials.json"),
        _ => None,
    }
}

/// The AH-managed agent home login file of `agent`
/// (`$AH_HOME/agents/<agent>/<native path>`), if `AH_HOME` resolves.
pub fn managed_home_file(agent: AgentSoftware) -> Option<PathBuf> {
    let root = crate::agent::start::ah_managed_state_root().ok()?;
    Some(root.join("agents").join(agent.cli_arg()).join(managed_home_relative(agent)?))
}

/// Every place a copy of an `agent` login may live on this host: the native
/// files (`$CODEX_HOME`, `~/.codex`; Grok alike; OpenCode's `auth.json` for
/// both, decision Q39) and the AH-managed homes (the agent's own, and
/// OpenCode's).
pub fn copy_candidates(agent: AgentSoftware) -> Vec<(PathBuf, CopyOwner)> {
    let mut candidates: Vec<(PathBuf, CopyOwner)> =
        custody::native_login_files(agent, dirs::home_dir().as_deref())
            .into_iter()
            .map(|path| (path, CopyOwner::Native))
            .collect();
    if let Some(managed) = managed_home_file(agent) {
        candidates.push((managed, CopyOwner::AgentHarbor));
    }
    if matches!(agent, AgentSoftware::Codex | AgentSoftware::Grok) {
        if let Some(managed) = managed_home_file(AgentSoftware::Opencode) {
            candidates.push((managed, CopyOwner::AgentHarbor));
        }
    }
    candidates
}

/// The copies of a login (refresh-token hash `sha`) on this host.
pub fn find_local_copies(agent: AgentSoftware, sha: &str) -> Vec<LoginCopy> {
    custody::find_copies(agent, sha, &copy_candidates(agent))
}

/// Ask, per native file, whether to move it aside. Copies Agent Harbor owns
/// need no confirmation. Without a terminal, or when any file is declined,
/// fails naming every native file and changing nothing.
pub fn confirm_native_copies(copies: &[LoginCopy], what: &str) -> Result<()> {
    let merged = custody::merge_copies(copies.iter().cloned());
    let native: Vec<&LoginCopy> =
        merged.iter().filter(|copy| copy.owner == CopyOwner::Native).collect();
    if native.is_empty() {
        return Ok(());
    }
    let list = native
        .iter()
        .map(|copy| {
            if copy.entries.is_empty() {
                format!("  {}", copy.path.display())
            } else {
                format!(
                    "  {} (entries {})",
                    copy.path.display(),
                    copy.entries.join(", ")
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let advice = "Move them away by hand and run the command again, or run it on a terminal to \
                  confirm each file. Never retire a Codex copy with `codex logout`: it revokes the \
                  login at the provider.";
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        bail!(
            "{what}: these files hold another copy of the login, and they are the agent's own \
             files, which Agent Harbor moves only after a confirmation on a terminal (nothing was \
             changed):\n{list}\n{advice}"
        );
    }
    let stdin = std::io::stdin();
    for copy in native {
        if copy.entries.is_empty() {
            eprint!(
                "{} holds another copy of this login. Move it to {}.{}<timestamp>? [y/N] ",
                copy.path.display(),
                copy.path.display(),
                custody::RETIRED_BY_AH_SUFFIX
            );
        } else {
            eprint!(
                "{} holds another copy of this login (entries {}). Remove those entries, keeping \
                 the file's other logins and the original file as {}.{}<timestamp>? [y/N] ",
                copy.path.display(),
                copy.entries.join(", "),
                copy.path.display(),
                custody::RETIRED_BY_AH_SUFFIX
            );
        }
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        stdin.lock().read_line(&mut answer).context("read the confirmation")?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            bail!(
                "{what}: declined for {}; nothing was changed.\n{advice}",
                copy.path.display()
            );
        }
    }
    Ok(())
}

/// Retire every copy (after [`confirm_native_copies`]), one file at a time
/// ([`custody::merge_copies`]): a whole file is renamed; a file holding
/// several logins (OpenCode's `auth.json`, Amp's `secrets.json`) keeps its
/// other logins and its original is kept under the retired name
/// ([`custody::retire_copy`]). Returns `(from, retired original)`.
pub fn retire_copies(copies: &[LoginCopy]) -> Result<Vec<(PathBuf, PathBuf)>> {
    custody::merge_copies(copies.iter().cloned())
        .iter()
        .map(|copy| {
            custody::retire_copy(copy)
                .map(|to| (copy.path.clone(), to))
                .with_context(|| format!("retire {}", copy.path.display()))
        })
        .collect()
}

/// The endpoints a custody's verification refresh uses: the agents' real
/// token endpoints, overridable only as the agents' own are
/// (`CODEX_REFRESH_TOKEN_URL_OVERRIDE`; `GROK_OIDC_ISSUER`, else
/// `GROK_OAUTH2_ISSUER`; an extra root CA from `CODEX_CA_CERTIFICATE`, else
/// `SSL_CERT_FILE`).
pub fn custody_refresh_endpoints() -> Result<RefreshEndpoints> {
    let ca_file = ["CODEX_CA_CERTIFICATE", "SSL_CERT_FILE"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()));
    let ca = match ca_file {
        Some(path) => Some(
            std::fs::read(&path)
                .with_context(|| format!("read the CA file {}", PathBuf::from(&path).display()))?,
        ),
        None => None,
    };
    let mut endpoints = RefreshEndpoints::new(ca.as_deref())?;
    if let Some(url) = env_value("CODEX_REFRESH_TOKEN_URL_OVERRIDE") {
        // Codex's override names the token URL itself; the endpoints take
        // the base the `/oauth/token` path is appended to.
        let base = url.trim_end_matches('/').trim_end_matches("/oauth/token").to_string();
        endpoints = endpoints.with_override("auth.openai.com", &base)?;
    }
    if let Some(issuer) = env_value("GROK_OIDC_ISSUER").or_else(|| env_value("GROK_OAUTH2_ISSUER"))
    {
        endpoints = endpoints.with_override("auth.x.ai", issuer.trim_end_matches('/'))?;
    }
    Ok(endpoints)
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// What taking custody did, for the command's report (no secrets).
#[derive(Debug, Default)]
pub struct CustodyReport {
    /// Files renamed `(from, to)`.
    pub retired: Vec<(PathBuf, PathBuf)>,
    /// The vault object replaced by a tombstone, when a vault could be
    /// unlocked.
    pub tombstone: Option<String>,
    /// Why no tombstone was written now (the next `push` writes it).
    pub tombstone_note: Option<String>,
    /// The verification refresh's failure, if it failed.
    pub refresh_failure: Option<HeldFailure>,
}

/// Seal the holder tombstone of `account` under its account object id.
pub fn write_tombstone(
    vault: &mut Vault,
    account: &Account,
    holder: HolderRecord,
) -> Result<String> {
    let tombstone = RegistryVaultPayload::tombstone(account, holder);
    vault
        .seal_registry_credential(
            &account.name,
            account.agent.cli_arg(),
            &tombstone.to_bytes()?,
        )
        .context("seal the holder tombstone")
}

/// Take custody of `payload` as `account` on this proxy store (`device` is
/// this host's vault device): retire the other copies on this host (native
/// ones only after confirmation; `copies` were found by the caller before
/// anything was stored), commit the login and its holder record, replace the
/// vault object with a tombstone, and refresh once so a dead login fails
/// here (§ How a login reaches the proxy host, "Taking custody").
pub async fn take_custody(
    config: &CredentialsConfig,
    account: Account,
    payload: &Value,
    device: &str,
    copies: &[LoginCopy],
    vault_passphrase: Option<String>,
    minted_by: ah_credentials::vault_account::MintedBy,
) -> Result<(Account, CustodyReport)> {
    let mut report = CustodyReport {
        retired: retire_copies(copies)?,
        ..Default::default()
    };
    let held = custody::commit_custody(config, account, payload, device)
        .await
        .context("store the held login")?;
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the held login.
    crate::credentials::vault_bridge::drop_pending_removal(config, &held.name, &held.agent)?;
    let (tombstone, tombstone_note) =
        record_held_in_vault(config, &held, vault_passphrase, minted_by).await?;
    report.tombstone = tombstone;
    report.tombstone_note = tombstone_note;

    let endpoints = custody_refresh_endpoints()?;
    if let Err(failure) = held::refresh_held_login(
        config,
        &held,
        &endpoints,
        &RefreshRequest {
            expected_refresh_token_sha256: None,
            force: true,
        },
    )
    .await
    {
        report.refresh_failure = Some(failure);
    }
    Ok((held, report))
}

/// Record the held login `held` (just committed on this device) in the vault,
/// when this device has one and it can be unlocked: the login becomes a
/// credential of the account held here, whose account entry replaces the
/// account's vault object, or the older release's holder tombstone when the
/// vault cannot record it. Returns the object id written, or the note saying
/// why nothing was written now (the next `ah credentials push` does it).
pub async fn record_held_in_vault(
    config: &CredentialsConfig,
    held: &Account,
    vault_passphrase: Option<String>,
    minted_by: ah_credentials::vault_account::MintedBy,
) -> Result<(Option<String>, Option<String>)> {
    let holder = held.holder.clone().expect("custody writes a holder record");
    let mut tombstone = None;
    let mut tombstone_note = None;

    let credentials_dir = config.storage_dir().context("resolve the credentials directory")?;
    let mut vault = Vault::open(&credentials_dir);
    if vault.is_initialized() {
        match crate::credentials::vault_unlock::try_unlock_vault(
            &mut vault,
            vault_passphrase,
            crate::credentials::vault_unlock::PromptPolicy::IfTerminal,
        ) {
            Ok(Some(_)) => {
                // The login is recorded as a credential of the account
                // (`serves = "llm-proxy"`, Q92), with the account entry
                // derived from it, which replaces the account's vault
                // object; the next push uploads both. A login the vault
                // cannot record keeps the older release's holder tombstone,
                // so no copy sealed for every device stays.
                let id =
                    crate::credentials::vault_bridge::registry_object_id(&held.name, &held.agent);
                crate::credentials::vault_accounts::publish(
                    &mut vault,
                    config,
                    None,
                    &|candidate: &Account| {
                        candidate.name == held.name && candidate.agent == held.agent
                    },
                    crate::credentials::vault_accounts::PublishOptions {
                        relay: None,
                        explicit_claims: false,
                        minted_by: Some(minted_by),
                    },
                )
                .await
                .context("record the held login in the vault")?;
                let recorded = crate::credentials::vault_bridge::open_payload(&mut vault, &id)
                    .ok()
                    .flatten()
                    .is_some_and(|entry| entry.tombstone && entry.entry.is_some());
                tombstone = Some(if recorded {
                    id
                } else {
                    write_tombstone(&mut vault, held, holder)?
                });
                vault.lock();
            }
            Ok(None) => {
                tombstone_note = Some(
                    "the vault is locked, so the account's vault object was not replaced with a \
                     tombstone yet; the next `ah credentials push` does it"
                        .to_string(),
                );
            }
            Err(error) => {
                tombstone_note = Some(format!(
                    "cannot unlock the vault ({error:#}); the next `ah credentials push` writes \
                     the tombstone"
                ));
            }
        }
    }
    Ok((tombstone, tombstone_note))
}

/// Print a custody report on stderr; fail when the verification refresh was
/// rejected (the login stays held, with the recorded failure).
pub fn finish_custody_report(account: &Account, report: &CustodyReport) -> Result<()> {
    let label = format!("{}:{}", account.agent.cli_arg(), account.name);
    eprintln!("  {label} is held by the remote LLM proxy on this host; it is never synced.");
    for (from, to) in &report.retired {
        eprintln!("  Retired {} -> {}", from.display(), to.display());
    }
    if let Some(id) = &report.tombstone {
        eprintln!("  Vault object {id} is now a tombstone (no credential).");
    }
    if let Some(note) = &report.tombstone_note {
        eprintln!("  Note: {note}");
    }
    match &report.refresh_failure {
        None => Ok(()),
        Some(failure) if !failure.is_permanent() => {
            eprintln!(
                "  Warning: the verification refresh did not complete ({}); the proxy retries it \
                 on the next request.",
                failure.code()
            );
            Ok(())
        }
        Some(failure) => bail!(
            "{}: {}",
            failure.code(),
            failure.message(account.agent, &account.name)
        ),
    }
}

/// Whether the account `account` has an Agent Harbor session running on this
/// device (the daemon's session registry counts it live).
pub async fn account_in_use(account: &Account) -> bool {
    let affinity = crate::agent::session_affinity::LaunchAccountAffinity::open(
        crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path().as_deref(),
        None,
    )
    .await;
    let counts = affinity.live_session_counts(None).await;
    counts.get(&account.name).copied().unwrap_or(0) > 0
}

// ---------------------------------------------------------------------------
// Push: handover and refusal
// ---------------------------------------------------------------------------

/// The server's view of the proxy store, as far as this device is concerned.
#[derive(Debug, Clone, Default)]
pub struct ProxyCustody {
    /// The registered proxy store's device, when it is a device of this
    /// vault other than this one (the handover target).
    pub handover_target: Option<String>,
    /// `(agent, account)` the proxy holds, when the proxy's vault is this
    /// device's vault.
    pub held: BTreeSet<(String, String)>,
}

impl ProxyCustody {
    /// Derive this device's view from `registration`: names and the
    /// handover target count only within this device's own vault
    /// (`vault_fingerprint`), so another user's same-named account is never
    /// refused (§ Sync of held logins).
    pub fn from_registration(
        registration: &LlmProxyRegistration,
        own_fingerprint: Option<&str>,
        this_device: Option<&str>,
        roster_contains: impl Fn(&str) -> bool,
    ) -> Self {
        let same_vault = matches!(
            (registration.vault_fingerprint.as_deref(), own_fingerprint),
            (Some(theirs), Some(ours)) if theirs == ours
        );
        if !same_vault {
            return Self::default();
        }
        let handover_target = registration
            .vault_device
            .clone()
            .filter(|device| Some(device.as_str()) != this_device && roster_contains(device));
        let held = registration
            .held_accounts
            .iter()
            .map(|entry| (entry.agent.clone(), entry.account.clone()))
            .collect();
        Self {
            handover_target,
            held,
        }
    }
}

/// Read the proxy registration of `server` (`None` when no proxy has
/// registered).
pub async fn read_registration(
    server: Option<&str>,
    config: &crate::config::ConfigResult,
) -> Result<Option<LlmProxyRegistration>> {
    let (_, target) = crate::servers_proxy::resolve_target(server, config)?;
    target
        .get_json_optional("/api/v1/llm-proxy/registration")
        .await
        .context("read the LLM proxy registration")
}

/// Fail with [`CREDENTIAL_HELD_BY_LLM_PROXY`] when this device still has a
/// live copy (not retired, not held here) of an account the proxy holds.
pub fn refuse_held_copies(accounts: &[Account], custody_view: &ProxyCustody) -> Result<()> {
    let stale: Vec<String> = accounts
        .iter()
        .filter(|account| account.status != AccountStatus::Retired && account.holder.is_none())
        .filter(|account| {
            custody_view
                .held
                .contains(&(account.agent.cli_arg().to_string(), account.name.clone()))
        })
        .map(|account| format!("{}:{}", account.agent.cli_arg(), account.name))
        .collect();
    if stale.is_empty() {
        return Ok(());
    }
    bail!(
        "{CREDENTIAL_HELD_BY_LLM_PROXY}: {} held by the remote LLM proxy, and this device still \
         has a copy, which must not be uploaded. Nothing was pushed. Run `ah credentials pull` to \
         retire the copy (it is renamed, not deleted; `ah credentials remove` deletes it).",
        stale.join(", ")
    )
}

/// One login this push hands over.
#[derive(Debug)]
pub struct PlannedHandover {
    account: Account,
    payload: Value,
    sha: String,
    copies: Vec<LoginCopy>,
}

impl PlannedHandover {
    /// `(name, agent)` of the account.
    pub fn key(&self) -> (String, String) {
        key_of(&self.account)
    }
}

/// `(name, agent)` of `account`, the key of a skip list.
pub fn key_of(account: &Account) -> (String, String) {
    (account.name.clone(), account.agent.cli_arg().to_string())
}

/// Choose the logins to hand over to `target` and check that every one can
/// be (no session using it, every native copy confirmed) before anything is
/// changed. `opted_in(account)` says whether the account already has a
/// (non-tombstone) vault object. Returns the plan and the skip reasons.
pub async fn plan_handovers(
    config: &CredentialsConfig,
    accounts: &[Account],
    this_device: Option<&str>,
    include_rotating: bool,
    opted_in: impl Fn(&Account) -> bool,
    passphrase: Option<&str>,
) -> Result<(Vec<PlannedHandover>, Vec<((String, String), String)>)> {
    let mut plan = Vec::new();
    let mut skipped = Vec::new();
    for account in accounts {
        if !holdable_agent(account.agent) || account.status == AccountStatus::Retired {
            continue;
        }
        let held_here = held::is_held_by(account, this_device);
        if account.holder.is_some() && !held_here {
            continue;
        }
        let label = vault_bridge::account_label(&account.name, &account.agent);
        let payload = match read_account_credentials(config, account, passphrase).await {
            Ok(payload) => payload,
            Err(_) => continue,
        };
        if !holdable_login(account.agent, &payload) {
            continue;
        }
        if !(include_rotating || opted_in(account)) {
            skipped.push((
                key_of(account),
                "rotating login not handed over to the LLM proxy host (pass \
                 --include-rotating to hand it over)"
                    .to_string(),
            ));
            continue;
        }
        if account.encrypted {
            skipped.push((
                key_of(account),
                "encrypted at rest; the LLM proxy cannot hold an encrypted account \
                 (`ah credentials decrypt` it, then push again)"
                    .to_string(),
            ));
            continue;
        }
        if account_in_use(account).await {
            bail!(
                "{label} is used by an Agent Harbor session running on this device; stop it \
                 before handing the login over (the agent holds the token and could refresh it). \
                 Nothing was pushed."
            );
        }
        let sha = custody::refresh_token_sha256(account.agent, &payload)
            .expect("a holdable login has a refresh token");
        let copies = find_local_copies(account.agent, &sha);
        plan.push(PlannedHandover {
            account: account.clone(),
            payload,
            sha,
            copies,
        });
    }
    let all_copies: Vec<LoginCopy> = plan.iter().flat_map(|p| p.copies.clone()).collect();
    confirm_native_copies(&all_copies, "ah credentials push")?;
    Ok((plan, skipped))
}

/// Execute a confirmed plan, one credential at a time, under the journal of
/// `specs/Vault-Account-Registry.md` § Handover keeps one holder and a
/// recoverable copy (decision Q72, per credential Q92): D2 write the
/// handover journal, D3 retire the copies (the key file under the name the
/// journal recorded first), D4 seal the handover object from the retired
/// file and the credential entry `handover-pending` to `target`, D5 upload
/// the handover object, then the entries (`client`; without one the push
/// that follows uploads them). Returns the account labels handed over.
pub async fn execute_handovers(
    vault: &mut Vault,
    config: &CredentialsConfig,
    plan: Vec<PlannedHandover>,
    target: &str,
    client: Option<&ah_vault_sync_client::VaultSyncClient>,
) -> Result<(Vec<String>, std::collections::BTreeMap<String, u64>)> {
    use ah_credentials::vault_account::handover::{
        HANDOVER_JOURNAL_FORMAT, HandoverJournal, HandoverStep, write_handover_journal,
    };
    let mut done = Vec::new();
    let mut uploaded_objects = std::collections::BTreeMap::new();
    for item in plan {
        let account = &item.account;
        let label = vault_bridge::account_label(&account.name, &account.agent);
        // A login this host holds (moving custody to another proxy host) may
        // have a refresh journal: recover it first, so the token that moves
        // is the current one (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login
        // reaches the proxy host, "Moving custody"). A failure is not fatal
        // here: what matters is that no journal is left, checked under the
        // lock below.
        if account.holder.is_some() {
            let endpoints = custody_refresh_endpoints()?;
            let _ = held::refresh_held_login(
                config,
                account,
                &endpoints,
                &RefreshRequest {
                    expected_refresh_token_sha256: None,
                    force: false,
                },
            )
            .await;
        }
        // The credential-file lock is held from the read to the retirement,
        // so no refresh can rotate the token between sealing it for the
        // target and retiring this copy; the target would otherwise receive
        // a spent token and its first refresh would trip reuse detection.
        let lock = lock_account_credentials(config, account).await?;
        if account.holder.is_some() && held::read_journal(config, account).await?.is_some() {
            drop(lock);
            bail!(
                "{label}: a refresh of the held login is unfinished; let the proxy complete it \
                 (or run `ah credentials reauth`) and push again. Nothing more was pushed."
            );
        }
        let payload = read_account_credentials(config, account, None).await.unwrap_or(item.payload);
        let sha = custody::refresh_token_sha256(account.agent, &payload).unwrap_or(item.sha);
        let identity = ah_credentials::vault_account::identity_of(account.agent, &payload);
        // A store that is not a device of the vault keeps no journal: it records
        // no credential, so nothing would ever close the journal; its handover
        // is the older release's (the holder tombstone).
        let device = held::this_host_device_id(config);
        let journaled = device.is_some();
        let device = device.unwrap_or_default();
        let snapshot = crate::credentials::vault_accounts::read_snapshot(vault)?;
        let credential_id = crate::credentials::vault_accounts::handover_credential_id(
            &snapshot, account, &device, &sha,
        );
        let key_file = ah_credentials::storage::credential_file_path(
            config,
            &account.name,
            &account.agent,
            false,
        )?;
        let retired_key_file = custody::planned_retired_name(&key_file, CopyOwner::AgentHarbor)?;
        let mut journal = HandoverJournal {
            format: HANDOVER_JOURNAL_FORMAT.to_string(),
            credential_id: credential_id.clone(),
            target: target.to_string(),
            started_at: chrono::Utc::now(),
            refresh_token_sha256: sha.clone(),
            step: HandoverStep::Started,
            retired_key_file: retired_key_file
                .file_name()
                .map(|name| name.to_string_lossy().to_string()),
        };
        // D2: the journal, before anything changes.
        if journaled {
            write_handover_journal(config, &account.name, account.agent, &journal).await?;
        }
        // D3: the copies retired, the key file under the recorded name.
        let holder = HolderRecord::new(target, sha.clone());
        retire_copies(&item.copies)?;
        custody::retire_account_while_locked_as(config, account, holder.clone(), &retired_key_file)
            .await
            .with_context(|| format!("retire this device's copy of {label}"))?;
        drop(lock);
        // D4: the handover object and the pending credential entry.
        let objects = seal_handover_and_pending(
            vault,
            config,
            account,
            &payload,
            target,
            &credential_id,
            &sha,
            &identity,
        )
        .with_context(|| format!("seal the handover of {label}"))?;
        journal.step = HandoverStep::Sealed;
        if journaled {
            write_handover_journal(config, &account.name, account.agent, &journal).await?;
        }
        // D5: the handover object, then the entries.
        if let Some(client) = client {
            let mut uploaded = ah_vault_sync_client::SyncReport::default();
            if client.push_objects(vault, &objects, &mut uploaded).await.is_ok() {
                let state = vault.read_sync_state()?;
                for id in &objects {
                    if let Some(object) = state.objects.get(id) {
                        uploaded_objects.insert(id.clone(), object.version);
                    }
                }
                journal.step = HandoverStep::Uploaded;
                if journaled {
                    write_handover_journal(config, &account.name, account.agent, &journal).await?;
                }
            }
        }
        done.push(label);
    }
    Ok((done, uploaded_objects))
}

/// D4 of a handover: seal the handover object of `payload` to `target` and
/// the credential entry `handover-pending` to it (with the account entry
/// re-derived). Returns the object ids in upload order: the handover object
/// first, then the entries.
#[allow(clippy::too_many_arguments)]
fn seal_handover_and_pending(
    vault: &mut Vault,
    config: &CredentialsConfig,
    account: &Account,
    payload: &Value,
    target: &str,
    credential_id: &str,
    sha: &str,
    identity: &ah_credentials::vault_account::AccountIdentity,
) -> Result<Vec<String>> {
    let mut envelope = RegistryVaultPayload::from_account(account, payload.clone(), None);
    envelope.account.status = AccountStatus::Active;
    envelope.handover_to = Some(target.to_string());
    let handover = vault
        .seal_handover(
            target,
            &account.name,
            account.agent.cli_arg(),
            &envelope.to_bytes()?,
        )
        .context("seal the handover object")?;
    let mut objects = vec![handover];
    match crate::credentials::vault_accounts::record_handover_pending(
        vault,
        config,
        account,
        credential_id,
        target,
        sha,
        identity,
    )? {
        Some(ids) => objects.extend(ids),
        // A store that is not a device of the vault: the older release's
        // holder tombstone, naming the target.
        None => objects.push(write_tombstone(
            vault,
            account,
            HolderRecord::new(target, sha),
        )?),
    }
    Ok(objects)
}

/// What [`recover_journals`] did.
#[derive(Debug, Default)]
pub struct JournalRecovery {
    /// Lines for the report.
    pub lines: Vec<String>,
    /// Objects uploaded at once, with their local version then.
    pub uploaded: std::collections::BTreeMap<String, u64>,
}

/// Recover every handover and intake journal of this store (decision Q72's
/// crash table, per credential): run at the start of every `push`, `pull`,
/// `sync` and background pass, with the vault unlocked. `client`, when
/// given, uploads what a recovery seals.
pub async fn recover_journals(
    vault: &mut Vault,
    config: &CredentialsConfig,
    client: Option<&ah_vault_sync_client::VaultSyncClient>,
) -> Result<JournalRecovery> {
    use ah_credentials::vault_account::handover::{
        HandoverRecovery, HandoverStep, IntakeRecovery, handover_recovery, intake_recovery,
        journaled_accounts, read_handover_journal, read_intake_journal, remove_handover_journal,
        remove_intake_journal, write_handover_journal,
    };
    let mut lines = Vec::new();
    let mut uploaded_objects = std::collections::BTreeMap::new();
    let Some(device) = held::this_host_device_id(config) else {
        return Ok(JournalRecovery::default());
    };
    for (name, agent) in journaled_accounts(config) {
        let label = vault_bridge::account_label(&name, &agent);
        let snapshot = crate::credentials::vault_accounts::read_snapshot(vault)?;
        if let Some(mut journal) = read_handover_journal(config, &name, agent).await? {
            let key_file =
                ah_credentials::storage::credential_file_path(config, &name, &agent, false)?;
            let retired = journal
                .retired_key_file
                .as_deref()
                .and_then(|file| key_file.parent().map(|dir| dir.join(file)));
            let holder = snapshot
                .credentials
                .iter()
                .find(|credential| {
                    credential.account.agent == agent
                        && credential.credential.id == journal.credential_id
                })
                .and_then(|credential| credential.holder.clone());
            match handover_recovery(
                &journal,
                &device,
                key_file.is_file(),
                retired.as_ref().is_some_and(|path| path.is_file()),
                holder.as_ref(),
            ) {
                HandoverRecovery::Drop => {
                    remove_handover_journal(config, &name, agent).await?;
                    lines.push(format!(
                        "{label}: an interrupted handover had changed nothing; the next push \
                         starts it over"
                    ));
                }
                HandoverRecovery::Reseal { .. } => {
                    let retired = retired.expect("a reseal names its retired file");
                    let payload: Value = serde_json::from_slice(
                        &tokio::fs::read(&retired)
                            .await
                            .with_context(|| format!("read {}", retired.display()))?,
                    )
                    .with_context(|| format!("parse {}", retired.display()))?;
                    let registry = load_registry(config).await?;
                    let account = registry
                        .find_account_by_name_and_agent(&name, &agent)
                        .cloned()
                        .unwrap_or_else(|| Account::new(name.clone(), agent));
                    let identity = ah_credentials::vault_account::identity_of(agent, &payload);
                    let objects = seal_handover_and_pending(
                        vault,
                        config,
                        &account,
                        &payload,
                        &journal.target,
                        &journal.credential_id,
                        &journal.refresh_token_sha256,
                        &identity,
                    )?;
                    journal.step = HandoverStep::Sealed;
                    write_handover_journal(config, &name, agent, &journal).await?;
                    upload_and_mark(
                        vault,
                        config,
                        client,
                        &name,
                        agent,
                        &mut journal,
                        &objects,
                        &mut uploaded_objects,
                    )
                    .await?;
                    lines.push(format!(
                        "{label}: an interrupted handover was resealed from the retired copy and \
                         uploaded"
                    ));
                }
                HandoverRecovery::Upload => {
                    let objects = vec![
                        ah_vault::handover_object_id(&journal.target, &name, agent.cli_arg()),
                        ah_credentials::vault_account::credential_entry_id(
                            &name,
                            agent,
                            &journal.credential_id,
                        ),
                        vault_bridge::registry_object_id(&name, &agent),
                    ];
                    upload_and_mark(
                        vault,
                        config,
                        client,
                        &name,
                        agent,
                        &mut journal,
                        &objects,
                        &mut uploaded_objects,
                    )
                    .await?;
                }
                HandoverRecovery::Done => {
                    remove_handover_journal(config, &name, agent).await?;
                }
                HandoverRecovery::Wait => {}
                HandoverRecovery::Anomaly => lines.push(format!(
                    "{label}: a handover journal names neither the key file nor its retired copy; \
                     it is kept, and nothing is guessed about the login (`ah credentials list` \
                     shows where the vault says it is)"
                )),
            }
        }
        if let Some(journal) = read_intake_journal(config, &name, agent).await? {
            let holder = snapshot
                .credentials
                .iter()
                .find(|credential| {
                    credential.account.agent == agent
                        && credential.credential.id == journal.credential_id
                })
                .and_then(|credential| credential.holder.clone());
            let tombstoned = vault_bridge::is_tombstone_object(vault, &journal.object_id)
                || !vault.read_sync_state()?.objects.contains_key(&journal.object_id);
            match intake_recovery(&journal, &device, holder.as_ref(), tombstoned) {
                IntakeRecovery::Reopen => {
                    // T1: nothing was stored; the handover object is taken
                    // again by this pass (or is gone).
                    remove_intake_journal(config, &name, agent).await?;
                }
                IntakeRecovery::Publish => {
                    let mut objects = publish_taken(vault, config, &name, agent).await?;
                    if !vault_bridge::is_tombstone_object(vault, &journal.object_id)
                        && vault.read_sync_state()?.objects.contains_key(&journal.object_id)
                    {
                        let registry = load_registry(config).await?;
                        if let Some(held) = registry.find_account_by_name_and_agent(&name, &agent) {
                            if let Some(record) = held.holder.clone() {
                                let tombstone = RegistryVaultPayload::tombstone(held, record);
                                vault
                                    .seal_personal_with_id(
                                        &journal.object_id,
                                        &tombstone.to_bytes()?,
                                    )
                                    .context("replace the taken handover with a tombstone")?;
                                objects.push(journal.object_id.clone());
                            }
                        }
                    }
                    if let Some(client) = client {
                        let mut uploaded = ah_vault_sync_client::SyncReport::default();
                        client.push_objects(vault, &objects, &mut uploaded).await?;
                        let state = vault.read_sync_state()?;
                        for id in &objects {
                            if let Some(object) = state.objects.get(id) {
                                uploaded_objects.insert(id.clone(), object.version);
                            }
                        }
                        remove_intake_journal(config, &name, agent).await?;
                    }
                    lines.push(format!(
                        "{label}: an interrupted intake is completed: this device holds it"
                    ));
                }
                IntakeRecovery::Done => remove_intake_journal(config, &name, agent).await?,
            }
        }
    }
    Ok(JournalRecovery {
        lines,
        uploaded: uploaded_objects,
    })
}

/// Upload `objects` (a handover's, in order) and mark the journal
/// `uploaded`; without a client the push that follows uploads them.
#[allow(clippy::too_many_arguments)]
async fn upload_and_mark(
    vault: &mut Vault,
    config: &CredentialsConfig,
    client: Option<&ah_vault_sync_client::VaultSyncClient>,
    name: &str,
    agent: AgentSoftware,
    journal: &mut ah_credentials::vault_account::handover::HandoverJournal,
    objects: &[String],
    uploaded_objects: &mut std::collections::BTreeMap<String, u64>,
) -> Result<()> {
    let Some(client) = client else {
        return Ok(());
    };
    let present: Vec<String> = {
        let state = vault.read_sync_state()?;
        objects.iter().filter(|id| state.objects.contains_key(*id)).cloned().collect()
    };
    // A run interrupted after the handover object was stored has nothing to
    // put again for it (and could not resolve the conflict a second put
    // meets: the object opens only on its target).
    let present =
        crate::credentials::sync::without_stored_handovers(client, vault, present).await?;
    let mut uploaded = ah_vault_sync_client::SyncReport::default();
    client.push_objects(vault, &present, &mut uploaded).await?;
    let state = vault.read_sync_state()?;
    for id in &present {
        if let Some(object) = state.objects.get(id) {
            uploaded_objects.insert(id.clone(), object.version);
        }
    }
    journal.step = ah_credentials::vault_account::handover::HandoverStep::Uploaded;
    ah_credentials::vault_account::handover::write_handover_journal(config, name, agent, journal)
        .await?;
    Ok(())
}

/// T3 of a handover: record the credential this device took as held here
/// (`custody = "held"`, `since` now, `handover_from` kept), with its status
/// object and the account entry. Returns the object ids sealed.
async fn publish_taken(
    vault: &mut Vault,
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> Result<Vec<String>> {
    let wanted = (name.to_string(), agent);
    crate::credentials::vault_accounts::publish(
        vault,
        config,
        None,
        &|candidate: &Account| candidate.name == wanted.0 && candidate.agent == wanted.1,
        crate::credentials::vault_accounts::PublishOptions {
            relay: None,
            explicit_claims: false,
            minted_by: Some(ah_credentials::vault_account::MintedBy::Handover),
        },
    )
    .await?;
    let snapshot = crate::credentials::vault_accounts::read_snapshot(vault)?;
    let mut objects: Vec<String> = snapshot
        .credentials
        .iter()
        .filter(|credential| credential.account.name == name && credential.account.agent == agent)
        .map(CredentialEntry::object_id)
        .collect();
    objects.extend(
        snapshot
            .statuses
            .iter()
            .filter(|status| status.account.name == name && status.account.agent == agent)
            .map(CredentialStatus::object_id),
    );
    objects.push(vault_bridge::registry_object_id(name, &agent));
    Ok(objects)
}

// ---------------------------------------------------------------------------
// Pull: tombstones and handovers
// ---------------------------------------------------------------------------

/// Apply a pulled tombstone: on every device except the holder, retire the
/// local registry copy and the AH-managed home copy carrying the handed-over
/// token; report native copies. Returns `(retired, warnings)`.
pub async fn apply_tombstone(
    config: &CredentialsConfig,
    tombstone: &RegistryVaultPayload,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut retired = Vec::new();
    let mut warnings = Vec::new();
    let Some(holder) = tombstone.holder.clone() else {
        return Ok((retired, warnings));
    };
    let this_device = held::this_host_device_id(config);
    if this_device.as_deref() == Some(holder.device.as_str()) {
        return Ok((retired, warnings));
    }
    let meta = &tombstone.account;
    let label = vault_bridge::account_label(&meta.name, &meta.agent);
    let registry = load_registry(config).await?;
    if let Some(local) = registry.find_account_by_name_and_agent(&meta.name, &meta.agent) {
        if local.status != AccountStatus::Retired {
            let renamed = custody::retire_account(config, local, holder.clone()).await?;
            retired.push(format!(
                "{label}: held by the LLM proxy (device {}); local copy retired ({} file(s) \
                 renamed; `ah credentials remove` deletes it)",
                holder.device,
                renamed.len()
            ));
        }
    }
    if !holder.handed_over_refresh_token_sha256.is_empty() {
        for copy in find_local_copies(meta.agent, &holder.handed_over_refresh_token_sha256) {
            match copy.owner {
                CopyOwner::AgentHarbor => {
                    let to = custody::retire_copy(&copy)?;
                    retired.push(format!("{label}: retired {}", to.display()));
                }
                CopyOwner::Native => warnings.push(format!(
                    "{label}: {} holds a copy of a login the LLM proxy holds; move it away \
                     (never with `codex logout`, which revokes the login at the provider)",
                    copy.path.display()
                )),
            }
        }
    }
    Ok((retired, warnings))
}

/// Take custody of the handover object `id` addressed to this device: open
/// it, store the login with its holder record (retiring local copies), and
/// replace both the handover object and the account object with tombstones.
/// Returns what happened and the ids to upload at once.
pub async fn take_handover(
    vault: &mut Vault,
    config: &CredentialsConfig,
    id: &str,
    device: &str,
) -> Result<HandoverOutcome> {
    let plaintext = vault.open_handover(id).context(
        "open a handover addressed to this device (unlock the vault with its passphrase)",
    )?;
    let envelope = RegistryVaultPayload::parse(&plaintext)
        .context("the handover object is not a registry credential envelope")?;
    let meta = &envelope.account;
    let expected = ah_vault::handover_object_id(device, &meta.name, meta.agent.cli_arg());
    if expected != id || envelope.handover_to.as_deref() != Some(device) {
        bail!("{id}: the handover names another account or device; not taken");
    }
    // A login this host already holds is never replaced by a handover. No
    // device can legitimately hand over an account the proxy holds (its push
    // is refused with `credential_held_by_llm_proxy`, and moving custody
    // retires the holder's entry first), so such a handover is a stale or
    // replayed object (the relay does not authenticate versions). Taking it
    // would overwrite the current token with a spent one, whose refresh
    // trips reuse detection and revokes the whole login. The handover is
    // replaced by a tombstone so it is not considered again.
    let registry = load_registry(config).await?;
    if let Some(current) = registry.find_account_by_name_and_agent(&meta.name, &meta.agent) {
        // Another credential of the account is on this device already. This
        // release keeps one credential of an account per device, at the
        // account's key path (`specs/Vault-Account-Credentials.md`,
        // implementation note 1 of phase 2): the handover is left untaken,
        // never written over the other credential's key file, and the
        // operator decides which one this device keeps.
        let key_here = !current.is_metadata_entry()
            && current.status != AccountStatus::Retired
            && [false, true].iter().any(|encrypted| {
                ah_credentials::storage::credential_file_path(
                    config,
                    &meta.name,
                    &meta.agent,
                    *encrypted,
                )
                .is_ok_and(|path| path.is_file())
            });
        if key_here {
            let sha =
                custody::refresh_token_sha256(meta.agent, &envelope.credential).unwrap_or_default();
            if let crate::credentials::vault_accounts::HandoverRecord::Pending(credential_id) =
                crate::credentials::vault_accounts::handover_record(
                    vault, &meta.name, meta.agent, device, &sha,
                )?
            {
                let own: Vec<&str> = current
                    .credentials
                    .iter()
                    .filter(|credential| credential.key_path.is_some() && !credential.id.is_empty())
                    .map(|credential| credential.id.as_str())
                    .collect();
                if !credential_id.is_empty()
                    && !own.is_empty()
                    && !own.contains(&credential_id.as_str())
                {
                    let label = vault_bridge::account_label(&meta.name, &meta.agent);
                    return Ok(HandoverOutcome::Deferred {
                        warning: format!(
                            "{id}: this device already holds another credential of {label}, and \
                             this release keeps one credential of an account per device; the \
                             handover of credential {credential_id} is not taken (nothing was \
                             overwritten). Remove one of the two (`ah credentials remove \
                             {label}/<credential>`) and pull again"
                        ),
                    });
                }
            }
        }
        if current.status != AccountStatus::Retired && held::is_held_by(current, Some(device)) {
            let holder = current.holder.clone().expect("a held account has a holder record");
            let tombstone = RegistryVaultPayload::tombstone(current, holder);
            vault
                .seal_personal_with_id(id, &tombstone.to_bytes()?)
                .context("replace the stale handover with a tombstone")?;
            return Ok(HandoverOutcome::Discarded {
                warning: format!(
                    "{id}: {} is already held on this host; the handover is stale and was \
                     discarded (the held login is unchanged)",
                    vault_bridge::account_label(&meta.name, &meta.agent)
                ),
                upload: vec![id.to_string()],
            });
        }
    }
    let mut account = envelope.to_account();
    account.encrypted = false;
    account.status = AccountStatus::Active;
    let sha = custody::refresh_token_sha256(meta.agent, &envelope.credential)
        .context("the handed-over login is not a Codex ChatGPT or Grok OIDC login")?;
    // The vault's record of this handover (Q92): the credential entry the
    // handing device wrote, pending to this device. An entry of this model
    // without it is not acted on yet (the handing device uploads it next);
    // a handover from an older release has none and is taken as before.
    let label = vault_bridge::account_label(&meta.name, &meta.agent);
    let credential_id = match crate::credentials::vault_accounts::handover_record(
        vault, &meta.name, meta.agent, device, &sha,
    )? {
        crate::credentials::vault_accounts::HandoverRecord::Pending(credential_id) => credential_id,
        crate::credentials::vault_accounts::HandoverRecord::Legacy => String::new(),
        crate::credentials::vault_accounts::HandoverRecord::NotYet => {
            return Ok(HandoverOutcome::Deferred {
                warning: format!(
                    "{id}: the credential entry of this handover of {label} has not reached this \
                     device yet; a later pull takes it"
                ),
            });
        }
    };
    // T1: the intake journal, before anything is stored.
    let mut intake = IntakeJournal {
        format: INTAKE_JOURNAL_FORMAT.to_string(),
        object_id: id.to_string(),
        credential_id: credential_id.clone(),
        handover_from: String::new(),
        refresh_token_sha256: sha.clone(),
        step: IntakeStep::Opened,
    };
    write_intake_journal(config, &meta.name, meta.agent, &intake).await?;
    // T2: this device's other copies retired; the key file and the holder
    // record written. From here the proxy serves it.
    let copies: Vec<LoginCopy> = find_local_copies(meta.agent, &sha)
        .into_iter()
        .filter(|copy| copy.owner == CopyOwner::AgentHarbor)
        .collect();
    let mut report = CustodyReport {
        retired: retire_copies(&copies)?,
        ..Default::default()
    };
    if !credential_id.is_empty() {
        account.credentials = vec![ah_credentials::vault_account::LocalCredential {
            id: credential_id.clone(),
            key_path: Some(format!("keys/{}/{}.json", meta.name, meta.agent.cli_arg())),
            in_vault: true,
            ..Default::default()
        }];
    }
    let held = custody::commit_custody(config, account, &envelope.credential, device).await?;
    intake.step = IntakeStep::Stored;
    write_intake_journal(config, &meta.name, meta.agent, &intake).await?;
    // T3: the credential entry `held` here (its `since` now, `handover_from`
    // kept) and a tombstone over the handover object.
    let mut upload = publish_taken(vault, config, &meta.name, meta.agent).await?;
    let recorded = vault_bridge::open_payload(
        vault,
        &vault_bridge::registry_object_id(&meta.name, &meta.agent),
    )
    .ok()
    .flatten()
    .is_some_and(|entry| entry.tombstone && entry.entry.is_some());
    let holder = held.holder.clone().expect("custody writes a holder record");
    let tombstone = RegistryVaultPayload::tombstone(&held, holder.clone());
    let account_id = if recorded {
        vault_bridge::registry_object_id(&meta.name, &meta.agent)
    } else {
        // The vault could not record it: the older release's holder
        // tombstone keeps every device from materializing it.
        write_tombstone(vault, &held, holder)?
    };
    vault
        .seal_personal_with_id(id, &tombstone.to_bytes()?)
        .context("replace the handover with a tombstone")?;
    upload.retain(|object| *object != account_id);
    upload.push(account_id.clone());
    upload.push(id.to_string());
    report.tombstone = Some(account_id);
    // T4: one refresh through the refresh journal.
    let endpoints = custody_refresh_endpoints()?;
    if let Err(failure) = held::refresh_held_login(
        config,
        &held,
        &endpoints,
        &RefreshRequest {
            expected_refresh_token_sha256: None,
            force: true,
        },
    )
    .await
    {
        report.refresh_failure = Some(failure);
    }
    Ok(HandoverOutcome::Taken {
        account: Box::new(held),
        upload,
        report: Box::new(report),
    })
}

/// Remove the intake journals of the handovers taken, once their entries
/// and tombstones are uploaded (Q72, T3).
pub async fn finish_intakes(config: &CredentialsConfig, taken: &[(String, AgentSoftware)]) {
    for (name, agent) in taken {
        let _ =
            ah_credentials::vault_account::handover::remove_intake_journal(config, name, *agent)
                .await;
    }
}

/// What [`take_handover`] did with a handover object.
#[derive(Debug)]
pub enum HandoverOutcome {
    /// The login was taken into custody.
    Taken {
        /// The held account.
        account: Box<Account>,
        /// The objects to upload at once (the entries and the tombstones).
        upload: Vec<String>,
        /// What custody did.
        report: Box<CustodyReport>,
    },
    /// A stale handover of a login this host already holds was replaced by
    /// a tombstone without touching the held login.
    Discarded {
        /// Why, for the pull report.
        warning: String,
        /// The objects to upload at once (the handover's tombstone).
        upload: Vec<String>,
    },
    /// Not taken yet: the vault records the account in the two-level model,
    /// but the credential entry pending to this device has not reached it.
    Deferred {
        /// Why, for the pull report.
        warning: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{LlmProxyHeldAccount, LlmProxyHeldState, LlmProxyNameConstraints};
    use chrono::Utc;

    fn registration(fingerprint: &str, device: &str) -> LlmProxyRegistration {
        LlmProxyRegistration {
            url: "https://proxy.example.test".into(),
            sha256: "0".repeat(64),
            not_after: Utc::now(),
            rotated_at: Utc::now(),
            name_constraints: LlmProxyNameConstraints::default(),
            updated_at: Utc::now(),
            vault_device: Some(device.into()),
            vault_fingerprint: Some(fingerprint.into()),
            held_accounts: vec![LlmProxyHeldAccount {
                agent: "codex".into(),
                account: "work".into(),
                holder_device: device.into(),
                since: Utc::now(),
                state: LlmProxyHeldState::Ok,
                state_changed_at: Utc::now(),
            }],
            custodian: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn held_accounts_of_another_vault_are_never_matched() {
        let reg = registration("aa", "dev-proxy");
        let same = ProxyCustody::from_registration(&reg, Some("aa"), Some("dev-me"), |_| true);
        assert_eq!(same.handover_target.as_deref(), Some("dev-proxy"));
        assert!(same.held.contains(&("codex".into(), "work".into())));
        let other = ProxyCustody::from_registration(&reg, Some("bb"), Some("dev-me"), |_| true);
        assert!(other.handover_target.is_none() && other.held.is_empty());
        // The proxy host itself, or a device not in this vault's roster, is
        // no handover target.
        let itself = ProxyCustody::from_registration(&reg, Some("aa"), Some("dev-proxy"), |_| true);
        assert!(itself.handover_target.is_none());
        let unknown = ProxyCustody::from_registration(&reg, Some("aa"), Some("dev-me"), |_| false);
        assert!(unknown.handover_target.is_none());

        let mut copy = Account::new("work".into(), AgentSoftware::Codex);
        assert!(refuse_held_copies(std::slice::from_ref(&copy), &same).is_err());
        assert!(refuse_held_copies(std::slice::from_ref(&copy), &other).is_ok());
        copy.status = AccountStatus::Retired;
        assert!(refuse_held_copies(std::slice::from_ref(&copy), &same).is_ok());
    }
}
