// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adoption: taking custody, on the LLM proxy's own credential store, of a
//! rotating login that is already stored there
//! (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Adopting a login already
//! in the proxy's store, decision Q80).
//!
//! A login stored in the proxy's store before the store was marked (or
//! before decision Q59) is an ordinary account there, often with a copy
//! sealed for every device in the vault. Nothing serves it, and nothing took
//! custody of it: `add`, `import` and `pull` take custody only of a login
//! they store. `ah credentials push --include-rotating` is the request to give
//! a rotating login to the custodian; run on the custodian itself, it adopts
//! the login in place ([`adopt_on_custodian`]), and `--account` narrows it to
//! the named accounts ([`AccountSelection`]). This is the interface of the
//! proposed decision Q77 of `specs/Vault-Account-Registry.md`, writing
//! a holder record and, since decision Q92, a credential entry of the
//! account (`minted_by = "adoption"`) with the account entry derived from it.
//!
//! An adoption first checks, changing nothing, that no other copy is known:
//! no Agent Harbor session uses the account, the server's proxy registration
//! names no other holder, the vault object is not a holder tombstone of
//! another device, a deletion, or a team-shared copy, no handover of the
//! account is pending (locally or on the relay), and the relay has no object
//! of the account this store has not pulled. What it cannot check (a device
//! that pulled the sealed copy before decision Q60 may still use it) it asks
//! on a terminal; without one the login is refused and nothing changes.
//! Then: retire the other copies on this host (native ones only on
//! confirmation, Q19), write the holder record under the credential-file
//! lock ([`ah_credentials::custody::adopt_custody`], which never writes the key
//! file), and replace the sealed copy with a holder tombstone, which the push
//! uploads; the relay keeps one version per object, so that removes the
//! token's ciphertext from it. [`verify_adopted`] then refreshes each adopted
//! login once through the refresh journal.
//!
//! A crash between any two steps is recovered by running the command again:
//! before the holder record nothing changed but renamed copies; after it the
//! login is held, and an already-held login whose vault object is still a
//! sealed copy has the copy replaced. No step writes the key file, so no
//! crash loses the login, and the only holder record is this device's.
//!
//! An account that already has a holder record naming this device (written
//! by hand, by an earlier adoption or by any custody) is reported `already
//! held` and changed no further than that; its record is checked
//! ([`ah_credentials::custody::held_record_problems`]) and problems are
//! reported, never repaired. Nothing here prints a token.

#![allow(clippy::disallowed_methods)] // CLI prompts on stderr/stdin.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, IsTerminal as _, Write as _};

use ah_credentials::custody::{self, Adoption, HeldRecordProblem, LoginCopy};
use ah_credentials::held::{self, RefreshRequest};
use ah_credentials::storage::{load_registry, read_account_credentials};
use ah_credentials::{Account, AccountStatus, CredentialsConfig};
use ah_vault::{LocalObject, Vault};
use ah_vault_sync_client::VaultSyncClient;
use anyhow::{Context as _, Result, bail};
use serde::Serialize;

use crate::credentials::custody as cli_custody;
use crate::credentials::vault_bridge;

/// Refusal: another device holds the login (its holder tombstone, or the
/// server's proxy registration naming another holder device).
pub const CREDENTIAL_HELD_ELSEWHERE: &str = "credential_held_elsewhere";
/// Refusal: a handover of the account has not been taken yet.
pub const HANDOVER_PENDING: &str = "handover_pending";
/// Refusal: the account's vault object is a team-shared copy.
pub const TEAM_SHARED_COPY: &str = "team_shared_copy";
/// Refusal: the relay has a newer object of the account than this store.
pub const VAULT_NOT_PULLED: &str = "vault_not_pulled";
/// Refusal: the account was removed on another device after it was stored.
pub const REMOVED_ON_ANOTHER_DEVICE: &str = "removed_on_another_device";
/// Refusal: an Agent Harbor session on this host uses the account.
pub const ACCOUNT_IN_USE: &str = "account_in_use";
/// Refusal: the account is encrypted at rest.
pub const ENCRYPTED_ACCOUNT: &str = "encrypted_account";
/// Refusal: the server's proxy registration could not be read.
pub const PROXY_REGISTRATION_UNREADABLE: &str = "proxy_registration_unreadable";
/// Refusal: the account's vault object cannot be opened with this vault.
pub const VAULT_OBJECT_UNREADABLE: &str = "vault_object_unreadable";
/// Refusal: the copy sealed for every device needs a confirmation on a
/// terminal, and there was none.
pub const ADOPTION_NOT_CONFIRMED: &str = "adoption_not_confirmed";
/// Refusal: the operator declined the confirmation.
pub const ADOPTION_DECLINED: &str = "adoption_declined";
/// Refusal: an entry whose holder record names another device.
pub const HOLDER_RECORD_NAMES_ANOTHER_DEVICE: &str = "holder_record_names_another_device";
/// Note: a holder record without the refresh-token hash (as one written by
/// hand usually is); other devices' `pull` then retires their registry copy
/// by name but cannot find a copy in an AH-managed agent home by its hash.
pub const REFRESH_TOKEN_HASH_MISSING: &str = "refresh_token_hash_missing";
/// Note: the vault object of an already held login was still a copy sealed
/// for every device (custody recorded by hand, or an adoption interrupted
/// after the holder record) and is now a holder tombstone.
pub const SEALED_COPY_REPLACED: &str = "sealed_copy_replaced";

// ---------------------------------------------------------------------------
// --account
// ---------------------------------------------------------------------------

/// The accounts `push` / `sync --account <ACCOUNT>` limit the run to: each
/// `<agent>:<name>` (one account), `<name>` (that name under every agent),
/// or `<agent>:<name>/<credential>` (the account, when the credential this
/// device holds of it is that one: hand over or claim one credential,
/// decision Q89). Empty means every account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountSelection {
    selectors: Vec<ah_credentials::vault_account::Selector>,
}

impl AccountSelection {
    /// Parse the `--account` values. An `<agent>:` prefix names an agent
    /// only when it is one (`ah credentials add <AGENT>` spelling); any other
    /// value is a name.
    pub fn parse(values: &[String]) -> Result<Self> {
        let mut selectors = Vec::new();
        for value in values {
            let value = value.trim();
            if value.is_empty() {
                bail!("--account needs an account name (`<agent>:<name>` or `<name>`)");
            }
            let selector = match ah_credentials::vault_account::Selector::parse(value) {
                Ok(selector) => selector,
                // A value that is no valid name (a prefix that is no agent,
                // `team:work`) names nothing, as it always did, rather than
                // failing: `ensure_all_match` reports it.
                Err(ah_credentials::vault_account::SelectorError::InvalidName { .. })
                    if !value.contains('/') =>
                {
                    ah_credentials::vault_account::Selector {
                        agent: None,
                        account: value.to_string(),
                        credential: None,
                    }
                }
                Err(error) => bail!("--account {error}"),
            };
            selectors.push(selector);
        }
        Ok(Self { selectors })
    }

    /// Whether no `--account` was given.
    pub fn is_all(&self) -> bool {
        self.selectors.is_empty()
    }

    /// Whether `selector` names `account` (by its own name: a push acts on
    /// this device's registry entries), and, for a credential selector,
    /// whether the credential this device holds of it is the one named.
    fn names(selector: &ah_credentials::vault_account::Selector, account: &Account) -> bool {
        selector.account == account.name
            && selector.agent.is_none_or(|agent| agent == account.agent)
            && (!selector.is_credential()
                || account
                    .credentials
                    .iter()
                    .filter(|credential| credential.key_path.is_some())
                    .any(|credential| selector.matches_credential(credential)))
    }

    /// Whether `account` is selected.
    pub fn selects(&self, account: &Account) -> bool {
        self.is_all() || self.selectors.iter().any(|selector| Self::names(selector, account))
    }

    /// Fail, naming them, when a selector matches no account of `accounts`
    /// (a typo must not turn into a push of nothing that reports success).
    pub fn ensure_all_match(&self, accounts: &[Account]) -> Result<()> {
        let missing: Vec<String> = self
            .selectors
            .iter()
            .filter(|selector| !accounts.iter().any(|account| Self::names(selector, account)))
            .map(ah_credentials::vault_account::Selector::display)
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        bail!(
            "--account {}: no such account in this credential store, or no such credential of it \
             on this device (`ah credentials list` lists them); nothing was pushed",
            missing.join(", ")
        )
    }

    /// The vault object ids that belong to the selected accounts of
    /// `accounts`: each account object, for the upload filter. A handover
    /// object belongs to the account its id carries
    /// ([`Self::selects_object`]).
    pub fn object_ids(&self, accounts: &[Account]) -> BTreeSet<String> {
        accounts
            .iter()
            .filter(|account| self.selects(account))
            .map(|account| vault_bridge::registry_object_id(&account.name, &account.agent))
            .collect()
    }

    /// Whether the vault object `id` belongs to one of `account_ids` (the
    /// account object itself, a handover of it, or one of its credential
    /// entries and status objects).
    pub fn selects_object(account_ids: &BTreeSet<String>, id: &str) -> bool {
        account_ids.contains(id)
            || ah_vault::handover_account_object_id(id).is_some_and(|of| account_ids.contains(of))
            || credential_object_account_id(id).is_some_and(|of| account_ids.contains(&of))
    }
}

/// The account object id a credential entry or status object id belongs
/// to: `cred_<name>_<agent>_<id>` (or `credstatus_…`) is the account object
/// `acct_<name>_<agent>` with a credential id (`c-` and 12 hex digits),
/// whose fixed shape makes the split unambiguous.
fn credential_object_account_id(id: &str) -> Option<String> {
    let rest = id
        .strip_prefix(ah_vault::CREDENTIAL_STATUS_PREFIX)
        .or_else(|| id.strip_prefix(ah_vault::CREDENTIAL_PREFIX))?;
    let (account, credential) = rest.rsplit_once('_')?;
    ah_credentials::vault_account::is_credential_id(credential).then(|| format!("acct_{account}"))
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// What adoption did with one account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdoptionStatus {
    /// Custody was taken now.
    Adopted,
    /// The account already had a holder record naming this device.
    AlreadyHeld,
    /// Nothing was changed for this account; `reason` says why.
    Refused,
}

/// One account's adoption outcome (JSON `adoption[]` of `push --json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdoptionOutcome {
    /// `name/agent`.
    pub label: String,
    /// What happened.
    pub outcome: AdoptionStatus,
    /// The refusal code, for [`AdoptionStatus::Refused`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A sentence for the operator.
    pub message: String,
    /// What keeps an already held login from being served
    /// ([`HeldRecordProblem::code`]); reported, never repaired.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    /// Informational codes ([`SEALED_COPY_REPLACED`],
    /// [`REFRESH_TOKEN_HASH_MISSING`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The vault object replaced by a holder tombstone, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tombstone: Option<String>,
    /// The verification refresh's failure code, if it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_failure: Option<String>,
}

impl AdoptionOutcome {
    fn new(account: &Account, outcome: AdoptionStatus, message: impl Into<String>) -> Self {
        Self {
            label: vault_bridge::account_label(&account.name, &account.agent),
            outcome,
            reason: None,
            message: message.into(),
            problems: Vec::new(),
            notes: Vec::new(),
            tombstone: None,
            verification_failure: None,
        }
    }

    fn refused(account: &Account, code: &str, message: impl Into<String>) -> Self {
        let mut outcome = Self::new(account, AdoptionStatus::Refused, message);
        outcome.reason = Some(code.to_string());
        outcome
    }
}

/// What one adoption pass did.
#[derive(Debug, Default)]
pub struct AdoptionPass {
    /// One outcome per account looked at.
    pub outcomes: Vec<AdoptionOutcome>,
    /// The accounts the registry reconcile must leave alone, with the reason
    /// reported for them (refused adoptions, records with problems).
    pub skip: BTreeMap<(String, String), String>,
    /// The accounts adopted now, for [`verify_adopted`].
    pub adopted: Vec<Account>,
}

// ---------------------------------------------------------------------------
// The pass
// ---------------------------------------------------------------------------

/// An account that may be adopted, with what the checks found.
struct Candidate {
    account: Account,
    sha: String,
    /// The vault object is a copy sealed for every device.
    sealed_copy: bool,
    copies: Vec<LoginCopy>,
}

/// Adopt, on this proxy store (`device` is its vault device, the store
/// marker's), every selected single-holder login the proxy can hold that has
/// no holder record, and report the ones already held. `vault` is unlocked;
/// `client` reaches the relay the push uploads to.
pub async fn adopt_on_custodian(
    config: &crate::config::ConfigResult,
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    client: &VaultSyncClient,
    server: Option<&str>,
    selection: &AccountSelection,
    device: &str,
) -> Result<AdoptionPass> {
    let mut pass = AdoptionPass::default();
    let registry = load_registry(credentials_config)
        .await
        .context("load the credential registry")?;
    let mut candidates = Vec::new();
    for account in registry.accounts.iter().filter(|account| selection.selects(account)) {
        if let Some(holder) = &account.holder {
            if holder.device == device {
                pass.outcomes.push(
                    already_held(credentials_config, vault, client, account, &mut pass.skip)
                        .await?,
                );
            } else if account.status != AccountStatus::Retired {
                pass.outcomes.push(AdoptionOutcome::refused(
                    account,
                    HOLDER_RECORD_NAMES_ANOTHER_DEVICE,
                    format!(
                        "its holder record names device {}, not this one; nothing was changed",
                        holder.device
                    ),
                ));
            }
            continue;
        }
        if account.status == AccountStatus::Retired || !cli_custody::holdable_agent(account.agent) {
            continue;
        }
        if account.encrypted {
            pass.outcomes.push(AdoptionOutcome::refused(
                account,
                ENCRYPTED_ACCOUNT,
                "encrypted at rest; the LLM proxy cannot open an encrypted account (`ah \
                 credentials decrypt` it, then push again)",
            ));
            continue;
        }
        let Ok(payload) = read_account_credentials(credentials_config, account, None).await else {
            continue;
        };
        if !held::is_single_holder_login(account.agent, account.credential_kind, &payload) {
            continue;
        }
        // A single-holder login the proxy cannot hold stays with the
        // reconcile, which refuses it (`rotating_login_has_no_custodian`).
        let Some(sha) = custody::refresh_token_sha256(account.agent, &payload) else {
            continue;
        };
        candidates.push(Candidate {
            account: account.clone(),
            sha,
            sealed_copy: false,
            copies: Vec::new(),
        });
    }
    if candidates.is_empty() {
        record_skips(&mut pass);
        return Ok(pass);
    }

    // What the server and the relay know, read once.
    let registration = cli_custody::read_registration(server, config).await;
    let fingerprint = ah_credentials::proxy_store::vault_fingerprint(credentials_config);
    let remote: BTreeMap<String, i64> = client
        .transport()
        .list_objects()
        .await
        .context("list the relay's vault objects")?
        .objects
        .into_iter()
        .map(|object| (object.object_id, object.version))
        .collect();
    let local_versions: BTreeMap<String, i64> = vault
        .read_sync_state()?
        .objects
        .iter()
        .map(|(id, state)| (id.clone(), state.version as i64))
        .collect();
    let newer_on_relay = |id: &str| {
        remote
            .get(id)
            .is_some_and(|version| *version > local_versions.get(id).copied().unwrap_or(0))
    };

    let mut accepted = Vec::new();
    for mut candidate in candidates {
        let account = &candidate.account;
        let id = vault_bridge::registry_object_id(&account.name, &account.agent);
        let refusal = 'check: {
            if cli_custody::account_in_use(account).await {
                break 'check Some((
                    ACCOUNT_IN_USE,
                    "an Agent Harbor session on this host uses the account; stop it first (the \
                     agent holds the token and could refresh it)"
                        .to_string(),
                ));
            }
            match &registration {
                Err(error) => {
                    break 'check Some((
                        PROXY_REGISTRATION_UNREADABLE,
                        format!(
                            "cannot read the LLM proxy registration to check who holds it \
                             ({error:#})"
                        ),
                    ));
                }
                Ok(Some(registration))
                    if registration.vault_fingerprint.is_some()
                        && registration.vault_fingerprint == fingerprint =>
                {
                    if let Some(entry) = registration.held_accounts.iter().find(|entry| {
                        entry.agent == account.agent.cli_arg()
                            && entry.account == account.name
                            && entry.holder_device != device
                    }) {
                        break 'check Some((
                            CREDENTIAL_HELD_ELSEWHERE,
                            format!(
                                "the server's LLM proxy registration says device {} holds it",
                                entry.holder_device
                            ),
                        ));
                    }
                }
                Ok(_) => {}
            }
            let handovers: BTreeSet<&str> = remote
                .keys()
                .map(String::as_str)
                .chain(local_versions.keys().map(String::as_str))
                .filter(|object| ah_vault::handover_account_object_id(object) == Some(id.as_str()))
                .collect();
            if let Some(pending) = handovers.into_iter().find(|handover| {
                newer_on_relay(handover)
                    || (local_versions.contains_key(*handover)
                        && !vault_bridge::is_tombstone_object(vault, handover))
            }) {
                break 'check Some((
                    HANDOVER_PENDING,
                    format!(
                        "the handover {pending} of this account has not been taken; run `ah \
                         credentials pull` (it takes a handover addressed to this host) and push \
                         again"
                    ),
                ));
            }
            if newer_on_relay(&id) {
                break 'check Some((
                    VAULT_NOT_PULLED,
                    format!(
                        "the relay has a newer {id} than this store; run `ah credentials pull` \
                         and push again"
                    ),
                ));
            }
            match vault.read_object(&id) {
                Ok(None) => {}
                Ok(Some(LocalObject::Shared(_))) => {
                    break 'check Some((
                        TEAM_SHARED_COPY,
                        "the vault holds a team-shared copy of it, which every member of the team \
                         can open; `ah credentials unshare` it first"
                            .to_string(),
                    ));
                }
                Ok(Some(LocalObject::Personal(_))) => {
                    match vault_bridge::open_payload(vault, &id) {
                        Ok(Some(existing)) if existing.tombstone => {
                            if let Some(holder) = existing.holder.as_ref() {
                                if holder.device != device {
                                    break 'check Some((
                                        CREDENTIAL_HELD_ELSEWHERE,
                                        format!(
                                            "its vault object is a holder tombstone naming device {}",
                                            holder.device
                                        ),
                                    ));
                                }
                            } else if existing
                                .deleted_at
                                .is_some_and(|deleted_at| account.created <= deleted_at)
                            {
                                break 'check Some((
                                REMOVED_ON_ANOTHER_DEVICE,
                                "the account was removed on another device after it was stored \
                                 here; `ah credentials remove` it or sign in again"
                                    .to_string(),
                            ));
                            }
                        }
                        Ok(Some(_)) => candidate.sealed_copy = true,
                        Ok(None) => {}
                        Err(error) => {
                            break 'check Some((
                                VAULT_OBJECT_UNREADABLE,
                                format!("cannot open its vault object ({error:#})"),
                            ));
                        }
                    }
                }
                Err(error) => {
                    break 'check Some((
                        VAULT_OBJECT_UNREADABLE,
                        format!("cannot read its vault object ({error:#})"),
                    ));
                }
            }
            None
        };
        match refusal {
            Some((code, message)) => pass.outcomes.push(AdoptionOutcome::refused(
                account,
                code,
                format!("{message}; nothing was changed"),
            )),
            None => {
                candidate.copies = cli_custody::find_local_copies(account.agent, &candidate.sha);
                accepted.push(candidate);
            }
        }
    }

    // What the checks cannot see: a device that pulled the sealed copy
    // before decision Q60 may still hold it. Asked per account, on a terminal
    // only.
    let mut confirmed = Vec::new();
    for candidate in accepted {
        if !candidate.sealed_copy {
            confirmed.push(candidate);
            continue;
        }
        match confirm_sealed_copy(&candidate.account)? {
            Confirmation::Yes => confirmed.push(candidate),
            Confirmation::NoTerminal => pass.outcomes.push(AdoptionOutcome::refused(
                &candidate.account,
                ADOPTION_NOT_CONFIRMED,
                "the vault holds a copy of this login sealed for every device, and a device that \
                 pulled it before decision Q60 may still use it; adopting it needs a confirmation \
                 on a terminal. Nothing was changed",
            )),
            Confirmation::Declined => pass.outcomes.push(AdoptionOutcome::refused(
                &candidate.account,
                ADOPTION_DECLINED,
                "declined; nothing was changed",
            )),
        }
    }
    // The agent's own files on this host are moved only on confirmation
    // (Q19); without a terminal this stops the command before any change.
    let all_copies: Vec<LoginCopy> =
        confirmed.iter().flat_map(|candidate| candidate.copies.clone()).collect();
    cli_custody::confirm_native_copies(&all_copies, "ah credentials push --include-rotating")?;

    for candidate in confirmed {
        let account = &candidate.account;
        let label = vault_bridge::account_label(&account.name, &account.agent);
        let retired = cli_custody::retire_copies(&candidate.copies)?;
        let held = match custody::adopt_custody(credentials_config, account, device)
            .await
            .with_context(|| format!("adopt {label}"))?
        {
            Adoption::Adopted(held) => held,
            // Another process held it between the checks and now.
            Adoption::AlreadyHeld(current) => {
                pass.outcomes.push(
                    already_held(credentials_config, vault, client, &current, &mut pass.skip)
                        .await?,
                );
                continue;
            }
        };
        let tombstone = record_adopted(credentials_config, vault, client, &held).await?;
        let mut message = format!(
            "held by the LLM proxy on this host (device {device}); the vault object {tombstone} \
             is the account's entry, with no secret"
        );
        if candidate.sealed_copy {
            message.push_str(", replacing the copy sealed for every device");
        }
        for (from, to) in &retired {
            message.push_str(&format!("; retired {} -> {}", from.display(), to.display()));
        }
        let mut outcome = AdoptionOutcome::new(&held, AdoptionStatus::Adopted, message);
        outcome.tombstone = Some(tombstone);
        pass.outcomes.push(outcome);
        pass.adopted.push(held);
    }
    record_skips(&mut pass);
    Ok(pass)
}

/// The outcome of an account whose holder record names this device: its
/// problems, and, when it has none and its vault object is still a copy
/// sealed for every device, that copy replaced by its holder tombstone (an
/// interrupted adoption, or custody recorded by hand).
async fn already_held(
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    client: &VaultSyncClient,
    account: &Account,
    skip: &mut BTreeMap<(String, String), String>,
) -> Result<AdoptionOutcome> {
    let holder = account.holder.clone().expect("an already held account has a holder record");
    let problems = custody::held_record_problems(credentials_config, account).await;
    let mut outcome =
        AdoptionOutcome::new(account, AdoptionStatus::AlreadyHeld, "already held here");
    if holder.handed_over_refresh_token_sha256.is_empty() {
        outcome.notes.push(REFRESH_TOKEN_HASH_MISSING.to_string());
    }
    if !problems.is_empty() {
        outcome.problems = problems.iter().map(|problem| problem.code().to_string()).collect();
        outcome.message = format!(
            "already held here, but {}; nothing was changed",
            problems.iter().map(HeldRecordProblem::message).collect::<Vec<_>>().join("; ")
        );
        skip.insert(
            cli_custody::key_of(account),
            format!(
                "held here, but its holder record has problems ({}); nothing was changed",
                outcome.problems.join(", ")
            ),
        );
        return Ok(outcome);
    }
    if vault_bridge::has_sealed_copy(vault, &account.name, &account.agent) {
        let id = record_adopted(credentials_config, vault, client, account).await?;
        outcome.notes.push(SEALED_COPY_REPLACED.to_string());
        outcome.tombstone = Some(id);
        outcome.message = "already held here; its copy sealed for every device is now the \
                           account's entry, with no secret"
            .to_string();
    }
    Ok(outcome)
}

/// Record the login `held` adopted on this custodian as a credential of the
/// account of its identity, with `serves = "llm-proxy"` and `minted_by =
/// "adoption"`, and the account entry derived from it (decisions Q80, Q92:
/// what adoption writes is a credential entry, no longer today's holder
/// tombstone). The account entry replaces a copy sealed for every device;
/// it is uploaded by the push, the credential entry at once (a claim, Q69).
///
/// When the vault cannot record it (the publish withholds it, naming why),
/// the older release's holder tombstone is written instead, so that a copy
/// sealed for every device never stays on the relay. Returns the account
/// object id.
async fn record_adopted(
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    client: &VaultSyncClient,
    held: &Account,
) -> Result<String> {
    let id = vault_bridge::registry_object_id(&held.name, &held.agent);
    let report = crate::credentials::vault_accounts::publish(
        vault,
        credentials_config,
        None,
        &|account: &Account| account.name == held.name && account.agent == held.agent,
        crate::credentials::vault_accounts::PublishOptions {
            relay: Some(client),
            explicit_claims: false,
            minted_by: Some(ah_credentials::vault_account::MintedBy::Adoption),
        },
    )
    .await
    .context("record the adopted login in the vault")?;
    let recorded = vault_bridge::open_payload(vault, &id)
        .ok()
        .flatten()
        .is_some_and(|entry| entry.tombstone && entry.entry.is_some());
    if !recorded {
        let holder = held.holder.clone().expect("adoption writes a holder record");
        cli_custody::write_tombstone(vault, held, holder)?;
        for warning in report.warnings {
            tracing::warn!("{warning}");
        }
    }
    Ok(id)
}

/// Every refused adoption is left alone by the reconcile too, which would
/// otherwise report it again under a code that does not say why.
fn record_skips(pass: &mut AdoptionPass) {
    for outcome in &pass.outcomes {
        if outcome.outcome != AdoptionStatus::Refused {
            continue;
        }
        let Some((name, agent)) = outcome.label.rsplit_once('/') else {
            continue;
        };
        pass.skip.insert(
            (name.to_string(), agent.to_string()),
            format!(
                "not adopted: {}: {}",
                outcome.reason.as_deref().unwrap_or_default(),
                outcome.message
            ),
        );
    }
}

/// The operator's answer to the adoption prompt.
enum Confirmation {
    Yes,
    Declined,
    NoTerminal,
}

/// Ask on the terminal whether to adopt `account`, whose vault object is a
/// copy sealed for every device.
fn confirm_sealed_copy(account: &Account) -> Result<Confirmation> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Ok(Confirmation::NoTerminal);
    }
    let label = format!("{}:{}", account.agent.cli_arg(), account.name);
    eprintln!(
        "{label}: the vault holds a copy of this login sealed for every device. A device that \
         pulled it before Agent Harbor stopped materializing such copies may still hold it, and \
         this host cannot see that copy: whichever of the two refreshes second presents a spent \
         token, and the provider then revokes the login. After adopting, run `ah credentials \
         pull` on every device (it retires a copy it has) and stop any agent there that still \
         uses this login. Never retire a Codex copy with `codex logout`: it revokes the login."
    );
    eprint!(
        "Adopt {label} on this host, replacing the vault's sealed copy with a holder tombstone? \
         [y/N] "
    );
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .context("read the confirmation")?;
    Ok(
        if matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            Confirmation::Yes
        } else {
            Confirmation::Declined
        },
    )
}

/// Refresh each login adopted by this pass once through the refresh journal
/// (§ How a login reaches the proxy host, "Taking custody", step 6), after
/// the push uploaded the tombstones, recording a failure in its outcome.
/// Returns an error naming the logins whose refresh was rejected (they stay
/// held with the recorded failure; `ah credentials reauth` fixes them).
pub async fn verify_adopted(
    credentials_config: &CredentialsConfig,
    pass: &mut AdoptionPass,
) -> Result<()> {
    if pass.adopted.is_empty() {
        return Ok(());
    }
    let endpoints = cli_custody::custody_refresh_endpoints()?;
    let mut rejected = Vec::new();
    for account in &pass.adopted {
        let Err(failure) = held::refresh_held_login(
            credentials_config,
            account,
            &endpoints,
            &RefreshRequest {
                expected_refresh_token_sha256: None,
                force: true,
            },
        )
        .await
        else {
            continue;
        };
        let label = vault_bridge::account_label(&account.name, &account.agent);
        if let Some(outcome) = pass.outcomes.iter_mut().find(|outcome| outcome.label == label) {
            outcome.verification_failure = Some(failure.code().to_string());
        }
        if failure.is_permanent() {
            rejected.push(format!(
                "{}: {}",
                failure.code(),
                failure.message(account.agent, &account.name)
            ));
        } else {
            eprintln!(
                "  Warning: {label}: the verification refresh did not complete ({}); the proxy \
                 retries it on the next request.",
                failure.code()
            );
        }
    }
    if rejected.is_empty() {
        return Ok(());
    }
    // The adoption itself is complete: the login stays held here with its
    // key file as it was (adoption never writes it), so the operator's next
    // step is the one each failure names, not a rerun of the push.
    bail!(
        "adopted, but the provider rejected the verification refresh; the login stays held by \
         the LLM proxy on this host with its key file unchanged, and copies retired on this \
         host are kept under their `.retired-*` names:\n{}",
        rejected.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::AgentSoftware;

    /// `--account <agent>:<name>/<credential>` (Q89) selects the account
    /// when the credential this device holds of it is the one named.
    #[test]
    #[serial_test::parallel(env)]
    fn account_selection_takes_a_credential_selector() {
        let mut work = Account::new("work".into(), AgentSoftware::Codex);
        work.credentials = vec![ah_credentials::vault_account::LocalCredential {
            id: "c-0123456789ab".into(),
            label: "laptop".into(),
            key_path: Some("keys/work/codex.json".into()),
            ..Default::default()
        }];
        for value in [
            "codex:work/laptop",
            "codex:work/c-0123456789ab",
            "work/laptop",
        ] {
            let selection = AccountSelection::parse(&[value.to_string()]).unwrap();
            assert!(selection.selects(&work), "{value}");
        }
        let other = AccountSelection::parse(&["codex:work/desk".to_string()]).unwrap();
        assert!(!other.selects(&work));
        assert!(other.ensure_all_match(std::slice::from_ref(&work)).is_err());
        assert!(AccountSelection::parse(&["codex:work/".to_string()]).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn account_selection_matches_agent_and_name() {
        let selection =
            AccountSelection::parse(&["codex:work".to_string(), "shared".to_string()]).unwrap();
        let work_codex = Account::new("work".into(), AgentSoftware::Codex);
        let work_grok = Account::new("work".into(), AgentSoftware::Grok);
        let shared_grok = Account::new("shared".into(), AgentSoftware::Grok);
        assert!(selection.selects(&work_codex));
        assert!(!selection.selects(&work_grok));
        assert!(selection.selects(&shared_grok));
        assert!(AccountSelection::default().selects(&work_grok));
        // A prefix that is no agent is part of the name.
        let odd = AccountSelection::parse(&["team:work".to_string()]).unwrap();
        assert!(!odd.selects(&work_codex));
        assert!(AccountSelection::parse(&[" ".to_string()]).is_err());

        let accounts = vec![work_codex.clone(), shared_grok.clone()];
        assert!(selection.ensure_all_match(&accounts).is_ok());
        let typo = AccountSelection::parse(&["codex:wrok".to_string()]).unwrap();
        let error = typo.ensure_all_match(&accounts).unwrap_err().to_string();
        assert!(error.contains("codex:wrok"), "{error}");

        let ids = selection.object_ids(&accounts);
        let work_id = vault_bridge::registry_object_id("work", &AgentSoftware::Codex);
        assert!(AccountSelection::selects_object(&ids, &work_id));
        assert!(AccountSelection::selects_object(
            &ids,
            &ah_vault::handover_object_id("dev-proxy", "work", "codex")
        ));
        assert!(!AccountSelection::selects_object(
            &ids,
            &vault_bridge::registry_object_id("work", &AgentSoftware::Grok)
        ));
        assert!(!AccountSelection::selects_object(
            &ids,
            "acct_other_browser-profile"
        ));
    }
}
