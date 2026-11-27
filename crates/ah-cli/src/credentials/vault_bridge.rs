// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bridge between the local **credential registry** and the **vault**.
//!
//! Two stores hold credentials on a device:
//!
//! - the registry that every consumer reads — `accounts.toml` plus
//!   `keys/{account}/{agent}.{json,enc}` (written by `ah credentials
//!   mint/add/import`, read by `ah credentials list` and by `ah agent start
//!   --account`);
//! - the vault's sealed objects — `vault/objects/<id>.json` — which are the only
//!   thing `ah credentials push/pull` (via `ah-vault-sync-client`) moves through
//!   the blind relay.
//!
//! Without this module nothing crossed between them: a minted token was never
//! sealed, so `push` uploaded nothing, and a pulled object was never written
//! back into the registry, so the second device could not launch with it.
//!
//! - **Push side** — [`seal_account`] seals one registry entry as a
//!   [`RegistryVaultPayload`] under `object_id(account, agent)`; it is called
//!   right after `mint`/`add`/`import` store a credential, and
//!   [`reconcile_registry_into_vault`] runs it over the whole registry before a
//!   push so a credential refreshed locally since the last seal is uploaded.
//!   Sealing is content-addressed: an unchanged entry is not re-sealed, so the
//!   object version (and the relay's optimistic-concurrency counter) only moves
//!   when the credential really changed.
//! - **Pull side** — [`materialize_into_registry`] opens each pulled object,
//!   and creates or updates the registry entry, without clobbering a local entry
//!   that changed since the last sync unless the vault-sync conflict rules
//!   ([`ah_vault_sync_client::resolve`]) say the remote copy is fresher.
//!
//! Only personal agent-login objects (`acct_…`) whose plaintext is a
//! `ah-registry-credential/v1` envelope are materialized. Legacy raw payloads,
//! service secrets (`svc_…`), TOTP seeds and team-shared objects are left alone.

use std::collections::BTreeMap;
use std::path::Path;

use ah_credentials::storage::{
    credential_file_path, load_registry, read_account_credentials, save_registry,
    write_account_credentials,
};
use ah_credentials::validation::validate_account_name;
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, RegistryVaultPayload};
use ah_vault::{LocalObject, Vault, object_id};
use ah_vault_sync_client::{Candidate, Winner, resolve};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::credentials::sync_policy::{
    self, CredentialOutcome, DroppedReason, OutcomeStatus, SESSION_TIER, device_bound_reason,
    device_bound_refusal, registry_session_refusal,
};
use crate::credentials::vault_unlock;

/// What a bridge pass did, per account (`name/agent` labels; no secrets).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct BridgeReport {
    /// Registry entries newly sealed (or re-sealed because they changed).
    pub sealed: Vec<String>,
    /// Registry entries whose sealed object already matched.
    pub unchanged: Vec<String>,
    /// Pulled objects written into the registry.
    pub materialized: Vec<String>,
    /// Local entries removed because another device deleted the account
    /// (a deletion tombstone, Self-Hosted-Fleet G9c).
    pub removed: Vec<String>,
    /// Pulled objects not applied because the local entry is newer.
    pub kept_local: Vec<String>,
    /// Entries skipped, each with the reason.
    pub skipped: Vec<String>,
    /// Non-fatal advisories (e.g. a rotating OAuth credential was synced).
    pub warnings: Vec<String>,
    /// Credentials the sync policy refused outright (a device-bound session),
    /// as `label: reason`. Unlike `skipped` this is the policy working, not a
    /// failure, so it never makes a push exit non-zero.
    pub refused: Vec<String>,
    /// One entry per credential the pass looked at: its tier, what happened and
    /// why (see [`CredentialOutcome`]).
    pub outcomes: Vec<CredentialOutcome>,
    /// The credentials whose vault entries this pass sealed
    /// (`agent:name/<credential id>`; `specs/Vault-Account-Credentials.md`).
    pub published: Vec<String>,
    /// Accounts this device lists from the vault without a secret of them
    /// (metadata entries created by this pass, `agent:name`; decision Q68).
    pub listed: Vec<String>,
    /// Objects this pass uploaded at once, with their local version then: a
    /// claim's compare-and-set (Q69) and a handover's upload (Q72). The
    /// push that follows reports them as pushed and does not put them again
    /// unless they changed since.
    #[serde(skip)]
    pub uploaded: BTreeMap<String, u64>,
}

impl BridgeReport {
    pub fn merge(&mut self, other: BridgeReport) {
        self.sealed.extend(other.sealed);
        self.unchanged.extend(other.unchanged);
        self.materialized.extend(other.materialized);
        self.removed.extend(other.removed);
        self.kept_local.extend(other.kept_local);
        self.skipped.extend(other.skipped);
        self.warnings.extend(other.warnings);
        self.refused.extend(other.refused);
        self.outcomes.extend(other.outcomes);
        self.published.extend(other.published);
        self.listed.extend(other.listed);
        self.uploaded.extend(other.uploaded);
    }
}

/// The outcome of sealing one registry entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealOutcome {
    /// A new or changed object was sealed under this id.
    Sealed(String),
    /// The existing object already held this exact content.
    Unchanged(String),
}

/// The human label for an account in reports: `name/agent`.
pub fn account_label(name: &str, agent: &AgentSoftware) -> String {
    format!("{name}/{}", agent.cli_arg())
}

/// The vault object id a registry entry is sealed under. Single source of truth
/// for the `acct/{account}/{agent}` mapping on the CLI side.
pub fn registry_object_id(name: &str, agent: &AgentSoftware) -> String {
    object_id(name, agent.cli_arg())
}

/// The human label for an Agent Harbor managed browser profile in reports.
pub fn browser_profile_label(profile_name: &str) -> String {
    format!("{profile_name}/browser-profile")
}

/// The vault object id an Agent Harbor managed browser profile is sealed under.
pub fn browser_profile_object_id(profile_name: &str) -> String {
    object_id(profile_name, "browser-profile")
}

/// The advisory shown when a rotating OAuth credential is sealed for sync.
pub fn rotating_credential_warning(label: &str) -> String {
    format!(
        "{label} is a rotating OAuth credential (it carries a refresh token): if two machines \
         use it concurrently, the first refresh can invalidate the other copy (refresh-token \
         reuse detection). Prefer a long-lived token where the provider offers one."
    )
}

/// The notice `ah credentials import` prints when it keeps a rotating login
/// out of the vault.
pub fn rotating_import_kept_local_note(label: &str) -> String {
    format!(
        "{label} was not sealed into the vault: it stays on this device unless \
         `ah credentials push --include-rotating` hands it over to the LLM proxy host of this \
         vault (it is never sealed for every device)."
    )
}

/// The code of a rotating login `push --include-rotating` refuses because no
/// single custodian can take it (`specs/Remote-LLM-Proxy-Held-Login-Custody.md`
/// § Sync of held logins, decision Q50).
pub const ROTATING_LOGIN_HAS_NO_CUSTODIAN: &str = "rotating_login_has_no_custodian";

/// The reason reported for a [`ROTATING_LOGIN_HAS_NO_CUSTODIAN`] refusal.
pub fn rotating_login_without_custodian_reason() -> String {
    format!(
        "{ROTATING_LOGIN_HAS_NO_CUSTODIAN}: a rotating login is never sealed for every device \
         of the vault (two holders of one refresh token invalidate each other at the first \
         refresh); `--include-rotating` hands a Codex, grok, Claude Code or Amp subscription \
         login over to the LLM proxy host when the server's proxy registration names one of \
         this vault, and there is none, or the proxy cannot hold this login. Nothing was sealed \
         or uploaded for it; `ah credentials add` the login on the proxy host instead"
    )
}

/// The code of a single-holder login's sealed vault copy that `push`, `sync`
/// and `pull` never move between devices: a copy sealed for every device by
/// an `add` / `mint` before decision Q59 (or by an older release), which is
/// neither uploaded nor materialized (decision Q60).
pub const SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED: &str = "single_holder_login_not_distributed";

/// The reason a pulled sealed copy of a single-holder login is not
/// materialized ([`SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED`]).
pub fn single_holder_not_materialized_reason() -> String {
    format!(
        "{SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED}: the vault holds a copy of a rotating login sealed \
         for every device (by an older `add`, `mint` or `push`); it is never materialized, \
         because a second holder of one rotating refresh token invalidates the first at its \
         next refresh. Sign in on this device (`ah credentials add`) if it needs its own login"
    )
}

/// The code of an account envelope whose secret is a credential the vault
/// records as retired or removed, which no device materializes
/// ([`ah_credentials::vault_account::VaultSnapshot::inactive_carried_credential`]).
pub const CREDENTIAL_NOT_ACTIVE: &str = "credential_not_active";

/// The reason the secret of `credential` (whose effective state is `state`)
/// is not materialized ([`CREDENTIAL_NOT_ACTIVE`]), naming the way back: a
/// new credential minted into the account (Q85).
pub fn credential_not_active_reason(
    credential: &ah_credentials::vault_account::CredentialEntry,
    state: ah_credentials::vault_account::EntryState,
) -> String {
    let agent = credential.account.agent.cli_arg();
    format!(
        "{CREDENTIAL_NOT_ACTIVE}: its credential {} is {} in the vault, and a retired or removed \
         credential never becomes active again, so its secret is not written on this device; the \
         account is listed with no credential. Mint a new one into it (`ah credentials mint \
         --provider {agent} --account {}`)",
        credential.credential.label,
        state.as_str(),
        credential.account.name
    )
}

/// [`credential_not_active_reason`] for the live envelope `payload` when the
/// secret it carries is a credential the vault (unlocked) retired or
/// removed; `None` otherwise. Reads only that account's credential entries.
pub fn inactive_carried_credential_reason(
    vault: &mut Vault,
    payload: &RegistryVaultPayload,
) -> Result<Option<String>> {
    if payload.tombstone || payload.credential.is_null() {
        return Ok(None);
    }
    let snapshot = crate::credentials::vault_accounts::read_account_snapshot(vault, payload)?;
    Ok(snapshot
        .inactive_carried_credential(payload)
        .map(|(credential, state)| credential_not_active_reason(credential, state)))
}

/// The reason `push` keeps a single-holder login that has a sealed copy from
/// before decision Q59 ([`SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED`]).
pub fn single_holder_not_resealed_reason() -> String {
    format!(
        "{SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED}: a rotating login is never sealed or uploaded for \
         every device of the vault, even when an older `add` or `mint` sealed it; it stays on \
         this device unless the server's proxy registration names an LLM proxy host of this \
         vault that can hold it, to which `push` hands it over"
    )
}

/// The objects of the local vault that a push must not upload: every sealed
/// (non-tombstone) copy of a single-holder login
/// ([`RegistryVaultPayload::is_rotating`], decision Q59), whoever sealed it,
/// and every team-shared copy of one (`ah credentials share` refuses such a
/// login; a copy shared before that is withheld the same way). The holder
/// and deletion tombstones, the handover objects, the shareable logins, the
/// service secrets, the browser profiles and the factors are uploaded as
/// before.
///
/// Whether an agent login rotates is known only once its object is opened,
/// so with a locked vault every object that may be an agent login
/// ([`may_be_agent_login`]) is withheld (the next unlocked push uploads the
/// ones that may travel), while the browser profiles and the factors, which
/// the object id names, still travel; returns the ids and whether the vault
/// was locked.
pub fn withheld_from_upload(vault: &mut Vault) -> Result<(Vec<String>, bool)> {
    let ids: Vec<String> = vault
        .read_sync_state()?
        .objects
        .keys()
        .filter(|id| may_be_agent_login(id))
        .cloned()
        .collect();
    if !vault.is_unlocked() {
        return Ok((ids, true));
    }
    let mut withheld = Vec::new();
    for id in ids {
        // An object that does not open as a registry envelope (a browser
        // profile, a factor) is not a login and travels as before; one that
        // cannot be opened at all is withheld, as on a locked vault.
        let single_holder = match vault.read_object(&id) {
            Ok(Some(LocalObject::Shared(_))) => shared_single_holder_login(vault, &id),
            Ok(_) => match open_payload(vault, &id) {
                Ok(Some(payload)) => !payload.tombstone && payload.is_rotating(),
                Ok(None) => false,
                Err(_) => true,
            },
            Err(_) => true,
        };
        if single_holder {
            withheld.push(id);
        }
    }
    Ok((withheld, false))
}

/// Whether the vault object `id` may hold an agent login: an `acct_` id that
/// ends in `_<agent>` for an agent Agent Harbor knows
/// ([`registry_object_id`]). A browser profile (`…_browser-profile`) or a
/// factor (`…_2fa-<label>`) id does not, unless a factor's label itself ends
/// in `_<agent>`, which then errs on the side of withholding it.
fn may_be_agent_login(id: &str) -> bool {
    id.starts_with("acct_")
        && AgentSoftware::all()
            .iter()
            .any(|agent| id.strip_suffix(agent.cli_arg()).is_some_and(|rest| rest.ends_with('_')))
}

/// Whether the team-shared object `id` holds a single-holder login. A shared
/// object holds the raw credential (`ah credentials share`), so its agent is
/// read from the id and no kind was recorded. One this device cannot open
/// under its team's key counts as one, as an unopenable personal object does.
fn shared_single_holder_login(vault: &mut Vault, id: &str) -> bool {
    let Some(agent) = AgentSoftware::all()
        .iter()
        .copied()
        .find(|agent| id.strip_suffix(agent.cli_arg()).is_some_and(|rest| rest.ends_with('_')))
    else {
        return false;
    };
    let opened = vault.read_shared_object(id).ok().flatten().and_then(|object| {
        let team_key = vault.unwrap_team_key_as_identity(&object.team_id).ok()?;
        object.open(&team_key).ok()
    });
    match opened.and_then(|plaintext| serde_json::from_slice::<serde_json::Value>(&plaintext).ok())
    {
        Some(credential) => ah_credentials::held::is_single_holder_login(agent, None, &credential),
        None => true,
    }
}

/// Read a registry entry and build its envelope. `Err` carries a user-facing
/// skip reason (missing/undecryptable file), never secret material.
async fn registry_payload(
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> std::result::Result<RegistryVaultPayload, String> {
    let path = credential_file_path(config, &account.name, &account.agent, account.encrypted)
        .map_err(|e| format!("cannot resolve credential path: {e}"))?;
    if account.encrypted && passphrase.is_none() {
        return Err("encrypted at rest and no passphrase is available to read it".to_string());
    }
    let credential = read_account_credentials(config, account, passphrase).await.map_err(|e| {
        if account.encrypted {
            format!(
                "cannot decrypt {} with the vault passphrase ({e}); seal it by re-running \
                 `ah credentials push` with the registry passphrase",
                path.display()
            )
        } else {
            format!("cannot read {}: {e}", path.display())
        }
    })?;
    Ok(RegistryVaultPayload::from_account(
        account,
        credential,
        file_mtime(&path),
    ))
}

/// A file's mtime as UTC, when the platform reports one.
fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(modified))
}

/// Open the personal object `id` and parse it as a registry envelope.
/// `Ok(None)` when the object is absent, shared, or not an envelope.
pub(crate) fn open_payload(vault: &mut Vault, id: &str) -> Result<Option<RegistryVaultPayload>> {
    let Some(LocalObject::Personal(object)) = vault.read_object(id)? else {
        return Ok(None);
    };
    let plaintext = vault.open_sealed_object(&object).with_context(|| {
        format!("open vault object {id} (is this device enrolled in the same vault?)")
    })?;
    Ok(RegistryVaultPayload::parse(&plaintext))
}

/// Whether `(name, agent)` has a sealed copy in the vault that is not a
/// holder tombstone (a copy sealed for every device, which for a rotating
/// login is one from before decision Q59).
pub fn has_sealed_copy(vault: &mut Vault, name: &str, agent: &AgentSoftware) -> bool {
    matches!(open_payload(vault, &registry_object_id(name, agent)), Ok(Some(p)) if !p.tombstone)
}

/// Whether the object `id` opens under the UMK as a holder tombstone.
pub fn is_tombstone_object(vault: &mut Vault, id: &str) -> bool {
    matches!(open_payload(vault, id), Ok(Some(p)) if p.tombstone)
}

/// Seal `payload` under its object id unless the existing object already holds
/// the same content. Requires an unlocked vault.
///
/// A single-holder login ([`RegistryVaultPayload::is_rotating`]) is refused:
/// an object sealed under the UMK can be opened by every device of the vault,
/// and no caller may give a rotating refresh token a second holder (decision
/// Q59). Its one way between devices is the handover sealed to the custodian
/// (`custody::execute_handovers`), which does not come through here.
fn seal_payload(vault: &mut Vault, payload: &RegistryVaultPayload) -> Result<SealOutcome> {
    if !payload.tombstone && payload.is_rotating() {
        anyhow::bail!(
            "{}: a rotating login is never sealed for every device of the vault",
            account_label(&payload.account.name, &payload.account.agent)
        );
    }
    let id = registry_object_id(&payload.account.name, &payload.account.agent);
    let mut payload = payload.clone();
    if let Some(existing) = open_payload(vault, &id)? {
        // The standing record is merged, never overwritten: a record another
        // device sealed is kept unless the registry's wins the merge
        // (`ah_credentials::standing::merge_standing`).
        payload.absorb_standing(existing.account.standing.as_ref());
        // What the vault records of the account (`entry`, the two-level
        // model's revision, identity and primary credential) is not the
        // registry's to drop: it is compared as the vault has it, and kept
        // (with its revision advanced) when the secret changes.
        let mut comparable = payload.clone();
        comparable.entry = existing.entry.clone();
        if existing.same_content(&comparable) {
            return Ok(SealOutcome::Unchanged(id));
        }
        if !existing.tombstone {
            let device = vault.read_this_device().ok().map(|device| device.id);
            crate::credentials::vault_accounts::carry_entry(
                &existing,
                &mut payload,
                device.as_deref(),
            );
        }
    }
    let bytes = payload.to_bytes()?;
    let sealed = vault
        .seal_registry_credential(
            &payload.account.name,
            payload.account.agent.cli_arg(),
            &bytes,
        )
        .context("seal registry credential into the vault")?;
    Ok(SealOutcome::Sealed(sealed))
}

/// Seal one registry entry into the (unlocked) vault. `passphrase` decrypts an
/// encrypted-at-rest entry.
pub async fn seal_account(
    vault: &mut Vault,
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Result<SealOutcome> {
    let payload = registry_payload(config, account, passphrase)
        .await
        .map_err(|reason| anyhow::anyhow!("{reason}"))?;
    seal_payload(vault, &payload)
}

/// Seal every registry entry that has no up-to-date object, before a push.
///
/// Single-holder (rotating) logins (see [`RegistryVaultPayload::is_rotating`])
/// are never sealed here (decisions Q50, Q59): the caller has already handed
/// every login the LLM proxy can hold over to it and lists those in `skip`.
/// Of the rest, one with a sealed copy from an earlier `add` / `mint` is
/// refused with [`SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED`], one that
/// `include_rotating` asked to move is refused with
/// [`ROTATING_LOGIN_HAS_NO_CUSTODIAN`], and any other is skipped. Fanning a
/// rotating token out to every device breaks it the first time two devices
/// refresh.
pub async fn reconcile_registry_into_vault(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
    include_rotating: bool,
) -> Result<BridgeReport> {
    reconcile_registry_into_vault_except(
        vault,
        config,
        passphrase,
        include_rotating,
        &BTreeMap::new(),
    )
    .await
}

/// [`reconcile_registry_into_vault`], skipping the accounts in `skip`
/// (`(name, agent)` to the reason reported), which the caller has handled
/// or must not seal (a handed-over login, one whose proxy custody could not
/// be checked).
///
/// A held or retired account is never sealed
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins). For an account this
/// device holds, the vault object is made a holder tombstone if it is not
/// one yet (custody taken while the vault was locked), unless the record has
/// problems ([`ah_credentials::custody::held_record_problems`]: no key file,
/// no login the proxy can hold): a record written by hand must never turn
/// the one remaining copy of a login into a tombstone.
pub async fn reconcile_registry_into_vault_except(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
    include_rotating: bool,
    skip: &BTreeMap<(String, String), String>,
) -> Result<BridgeReport> {
    reconcile_registry_into_vault_selected(
        vault,
        config,
        passphrase,
        include_rotating,
        skip,
        &|_| true,
    )
    .await
}

/// [`reconcile_registry_into_vault_except`] over the registry accounts
/// `select` accepts only (`push --account`); the others are not looked at.
pub async fn reconcile_registry_into_vault_selected(
    vault: &mut Vault,
    config: &CredentialsConfig,
    passphrase: Option<&str>,
    include_rotating: bool,
    skip: &BTreeMap<(String, String), String>,
    select: &(dyn Fn(&Account) -> bool + Sync),
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    // The retires (and removals of one credential) recorded while the vault
    // was locked (Q73), before the registry is read: they delete this
    // device's own secrets of what they retire.
    report
        .warnings
        .extend(crate::credentials::vault_accounts::apply_pending_lifecycle(vault, config).await?);
    let registry = load_registry(config).await.context("load the credential registry")?;
    // Removals made while the vault was locked become tombstones now.
    for label in apply_pending_removals(vault, config).await? {
        report.warnings.push(format!(
            "{label}: sealed the removal recorded while the vault was locked"
        ));
    }
    let this_device = ah_credentials::held::this_host_device_id(config);
    for account in registry.accounts.iter().filter(|account| select(account)) {
        // One credential per pass of this block, so its outcome (and tier) is
        // exact; `break 'item` ends the credential's decision.
        let mut one = BridgeReport::default();
        let mut tier = registry_tier(account);
        let label = account_label(&account.name, &account.agent);
        'item: {
            if let Some(reason) =
                skip.get(&(account.name.clone(), account.agent.cli_arg().to_string()))
            {
                one.skipped.push(format!("{label}: {reason}"));
                break 'item;
            }
            if account.is_metadata_entry() {
                // Listed from the vault; its secrets are on other devices.
                one.unchanged.push(label.clone());
                break 'item;
            }
            if account.status == ah_credentials::AccountStatus::Retired {
                one.skipped.push(format!(
                    "{label}: retired copy of a login another device holds; never synced"
                ));
                break 'item;
            }
            if let Some(holder) = &account.holder {
                if Some(holder.device.as_str()) == this_device.as_deref() {
                    let problems =
                        ah_credentials::custody::held_record_problems(config, account).await;
                    if !problems.is_empty() {
                        one.skipped.push(format!(
                            "{label}: held here, but its holder record has problems ({}); its \
                             vault object is left as it is",
                            problems
                                .iter()
                                .map(ah_credentials::custody::HeldRecordProblem::code)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                        break 'item;
                    }
                    let id = registry_object_id(&account.name, &account.agent);
                    let is_tombstone = open_payload(vault, &id)?.is_some_and(|p| p.tombstone);
                    if !is_tombstone {
                        let tombstone = RegistryVaultPayload::tombstone(account, holder.clone());
                        vault
                            .seal_registry_credential(
                                &account.name,
                                account.agent.cli_arg(),
                                &tombstone.to_bytes()?,
                            )
                            .context("seal a holder tombstone")?;
                    }
                }
                one.skipped.push(format!("{label}: held by the LLM proxy; never synced"));
                break 'item;
            }
            let payload = match sealable_payload(vault, config, account, passphrase).await? {
                Ok(payload) => payload,
                Err(reason) => {
                    one.skipped.push(format!("{label}: {reason}"));
                    break 'item;
                }
            };
            if payload.is_rotating() && account.credential_kind.is_none() {
                tier = "rotating-token".to_string();
            }
            // A device-bound (DBSC) session is refused unconditionally: no opt-in
            // flag and no earlier seal changes that.
            let refusal = registry_session_refusal(&payload.credential);
            if !refusal.is_empty() {
                one.refuse(
                    label.clone(),
                    tier.clone(),
                    device_bound_reason(&refusal),
                    refusal,
                );
                break 'item;
            }
            let id = registry_object_id(&account.name, &account.agent);
            // A single-holder (rotating) login is never sealed here, whatever
            // the store and whether or not an earlier `add` / `mint` sealed it
            // (decisions Q50, Q59): an object sealed under the UMK gives every
            // device of the vault a copy, and the first two holders that
            // refresh it invalidate each other. The one way it leaves this
            // device is the handover to the LLM proxy host, which runs before
            // this reconcile (the login is in `skip` then). What is left has
            // no custodian: a login `--include-rotating` asked to move, or one
            // an earlier release sealed for the fleet, is refused; any other
            // stays on this device. A sealed copy already in the vault is not
            // uploaded either (`withheld_from_upload`, decision Q60).
            if payload.is_rotating() {
                let sealed_before =
                    open_payload(vault, &id)?.is_some_and(|existing| !existing.tombstone);
                if sealed_before {
                    one.refuse(
                        label.clone(),
                        tier.clone(),
                        single_holder_not_resealed_reason(),
                        Vec::new(),
                    );
                } else if include_rotating {
                    one.refuse(
                        label.clone(),
                        tier.clone(),
                        rotating_login_without_custodian_reason(),
                        Vec::new(),
                    );
                } else {
                    one.skipped.push(format!(
                        "{label}: rotating login kept on this device (it is never sealed for \
                         every device; `--include-rotating` hands it over to the LLM proxy host)"
                    ));
                }
                break 'item;
            }
            match seal_payload(vault, &payload)? {
                SealOutcome::Sealed(_) => one.sealed.push(label),
                SealOutcome::Unchanged(_) => one.unchanged.push(label),
            }
        }
        one.derive_outcomes(&tier);
        report.merge(one);
    }
    Ok(report)
}

/// The envelope [`reconcile_registry_into_vault_selected`] builds for an
/// account it may seal (one that is not skipped, listed from the vault,
/// retired or held), before it decides by the envelope's kind; `Ok(Err(_))`
/// carries the reason it is skipped instead, without the account's label.
async fn sealable_payload(
    vault: &mut Vault,
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Result<std::result::Result<RegistryVaultPayload, String>> {
    // The account was removed on another device and this copy predates the
    // removal: sealing it would resurrect it. `pull` retires it. A copy
    // created after the removal (the name was re-added) seals over the
    // tombstone as usual.
    let id = registry_object_id(&account.name, &account.agent);
    if let Some(existing) = open_payload(vault, &id)? {
        if let Some(deleted_at) = existing.deleted_at.filter(|_| existing.tombstone) {
            if account.created <= deleted_at {
                return Ok(Err(
                    "removed on another device; not sealed (run `ah credentials \
                     pull` to retire this copy)"
                        .to_string(),
                ));
            }
        }
    }
    match credential_file_path(config, &account.name, &account.agent, account.encrypted) {
        Ok(path) if path.is_file() => {}
        _ => return Ok(Err("no credential file".to_string())),
    }
    Ok(registry_payload(config, account, passphrase).await)
}

/// Whether a push's [`reconcile_registry_into_vault_selected`] seals
/// `account`'s current login over its vault object as a login every device
/// may have (not a single-holder login, not a device-bound session), so the
/// push uploads the object whatever the vault holds for it now. A
/// `--dry-run` / `--status` preview, which seals nothing, asks this of an
/// object the vault's current copy would withhold: a name whose rotating
/// login sealed before Q59 was removed while the vault was locked and then
/// re-added with a shareable login (a setup token minted with the vault
/// locked) is uploaded by the real push, not withheld.
///
/// The conditions before [`sealable_payload`] are the reconcile's own: an
/// account listed from the vault, a retired copy and a held login are never
/// sealed. `passphrase` reads an entry encrypted at rest, as in the push.
pub async fn push_seals_as_shareable(
    vault: &mut Vault,
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Result<bool> {
    if account.is_metadata_entry()
        || account.status == ah_credentials::AccountStatus::Retired
        || account.holder.is_some()
    {
        return Ok(false);
    }
    Ok(
        match sealable_payload(vault, config, account, passphrase).await? {
            Ok(payload) => {
                !payload.is_rotating() && registry_session_refusal(&payload.credential).is_empty()
            }
            Err(_) => false,
        },
    )
}

/// The tier a registry account is reported under: its recorded
/// `credential_kind` (`long-lived-issued-token`, `rotating-token`, ...), or
/// `unclassified` when it has none.
fn registry_tier(account: &Account) -> String {
    account
        .credential_kind
        .and_then(|kind| serde_json::to_value(kind).ok())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unclassified".to_string())
}

/// Snapshot the decrypted envelopes of every personal agent-login object, taken
/// right before a pull. [`materialize_into_registry`] uses it to tell "the local
/// entry still equals what we last synced" (safe to replace) from "the local
/// entry changed since" (needs the freshness rules).
pub fn snapshot_registry_objects(
    vault: &mut Vault,
) -> Result<BTreeMap<String, RegistryVaultPayload>> {
    let mut snapshot = BTreeMap::new();
    let ids: Vec<String> = vault
        .read_sync_state()?
        .objects
        .keys()
        .filter(|id| id.starts_with("acct_"))
        .cloned()
        .collect();
    for id in ids {
        // A snapshot is best-effort context: an object that cannot be opened
        // simply has no "previous" content, which only makes materialization
        // more conservative.
        if let Ok(Some(payload)) = open_payload(vault, &id) {
            snapshot.insert(id, payload);
        }
    }
    Ok(snapshot)
}

/// Write `payload`'s credential into the registry as `account` (creating or
/// replacing the key file) and persist the account entry.
async fn write_registry_entry(
    config: &CredentialsConfig,
    account: Account,
    payload: &RegistryVaultPayload,
    passphrase: Option<&str>,
) -> Result<()> {
    let kdf = if account.encrypted {
        Some(config.kdf_params()?)
    } else {
        None
    };
    // Key file first, registry second: a crash in between leaves an orphan key
    // file (harmless, overwritten next time) rather than a registry entry that
    // points at nothing.
    write_account_credentials(config, &account, &payload.credential, passphrase, kdf)
        .await
        .context("write materialized credential")?;
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    registry
        .accounts
        .retain(|a| !(a.name == account.name && a.agent == account.agent));
    registry.accounts.push(account);
    save_registry(config, &registry).await.context("save the credential registry")?;
    Ok(())
}

/// Materialize the pulled objects `ids` into the registry.
///
/// Per object (only `acct_…` personal envelopes):
///
/// 1. no local entry → create it (aliases already taken locally are dropped);
/// 2. local entry has the same content → nothing to do;
/// 3. local entry equals the pre-pull `previous` snapshot → the local copy did
///    not change since the last sync, so the pulled copy replaces it;
/// 4. otherwise both sides changed → [`ah_vault_sync_client::resolve`]
///    (`last_refresh` → expiry → mtime) decides; a fresher local entry is kept
///    and will be re-sealed and pushed by the next `push`.
///
/// `passphrase` (the vault passphrase) reads and writes encrypted-at-rest
/// entries; without it such entries are skipped, never overwritten blindly.
pub async fn materialize_into_registry(
    vault: &mut Vault,
    config: &CredentialsConfig,
    ids: &[String],
    previous: &BTreeMap<String, RegistryVaultPayload>,
    passphrase: Option<&str>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    for id in ids.iter().filter(|id| id.starts_with("acct_")) {
        let mut one =
            register_account_object(vault, config, id, previous.get(id), passphrase).await?;
        let tier = pulled_tier(vault, id);
        one.derive_outcomes(&tier);
        report.merge(one);
    }
    Ok(report)
}

/// The tier a pulled object is reported under, read from its (already sealed
/// and verified) envelope: the profile session tier, the registry
/// `credential_kind`, or `unclassified` when the object is not an envelope.
fn pulled_tier(vault: &mut Vault, id: &str) -> String {
    if let Ok(Some(payload)) = open_payload(vault, id) {
        if payload.account.credential_kind.is_none() && payload.is_rotating() {
            return "rotating-token".to_string();
        }
        return payload
            .account
            .credential_kind
            .and_then(|kind| serde_json::to_value(kind).ok())
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "unclassified".to_string());
    }
    if matches!(open_browser_profile_payload(vault, id), Ok(Some(_))) {
        return SESSION_TIER.to_string();
    }
    "unclassified".to_string()
}

/// Register the sealed account object `id` of `vault` (unlocked) in this
/// device's registry: the one registration of an account from its vault
/// object, shared by `ah credentials pull` (through
/// [`materialize_into_registry`], once per pulled object) and by
/// `ah accounts enable --from-vault` (`specs/Account-Onboarding.md`
/// § Restore from the vault), so a restored account is left exactly as a
/// pull leaves it.
///
/// With no local entry of the account, a live envelope becomes a new entry
/// whose name, agent (the provider), credential kind, aliases (those not
/// already taken here), at-rest encryption and standing are the sealed
/// object's ([`RegistryVaultPayload::to_account`]), and its credential is
/// written to the key file first and the registry second. A deletion
/// tombstone removes this device's copy, a holder tombstone retires local
/// copies, a sealed copy of a single-holder login is refused (Q60), so is
/// an envelope whose secret is a credential the vault retired or removed
/// ([`CREDENTIAL_NOT_ACTIVE`]), and an
/// existing local entry is reconciled by the freshness rules of
/// [`materialize_into_registry`]. `previous` is the object's pre-pull
/// snapshot, when the caller has one. Every outcome is in the returned
/// report; only an I/O failure of the registry is an error.
pub async fn register_account_object(
    vault: &mut Vault,
    config: &CredentialsConfig,
    id: &str,
    previous: Option<&RegistryVaultPayload>,
    passphrase: Option<&str>,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let remote = match open_payload(vault, id) {
        Ok(Some(payload)) => payload,
        Ok(None) => {
            // An enrolled hard factor (TOTP seed, soft passkey).
            if let Ok(Some(factor)) = sync_policy::open_factor_payload(vault, id) {
                return sync_policy::materialize_factor(config, id, &factor, passphrase).await;
            }
            if let Ok(Some(bp_payload)) = open_browser_profile_payload(vault, id) {
                match agent_browser_profiles::resolve_base_dir() {
                    Ok(base_dir) => {
                        return materialize_browser_profile_in_dir(&base_dir, &bp_payload, id);
                    }
                    Err(e) => {
                        report.skipped.push(format!("{id}: resolve browser profiles dir: {e}"));
                        return Ok(report);
                    }
                }
            }
            report.skipped.push(format!(
                "{id}: not a registry credential envelope (legacy or non-account object)"
            ));
            return Ok(report);
        }
        Err(e) => {
            report.skipped.push(format!("{id}: {e:#}"));
            return Ok(report);
        }
    };
    let meta = &remote.account;
    let label = account_label(&meta.name, &meta.agent);

    // The envelope must belong under the id it was delivered as; otherwise a
    // relay (or a buggy writer) could plant one account's object under
    // another's id and have it materialize as that account.
    if registry_object_id(&meta.name, &meta.agent) != id {
        report.skipped.push(format!(
            "{id}: envelope names {label}, which does not map to this object id"
        ));
        return Ok(report);
    }
    if let Err(e) = validate_account_name(&meta.name) {
        report.skipped.push(format!("{label}: invalid account name ({e})"));
        return Ok(report);
    }

    let registry = load_registry(config).await.context("load the credential registry")?;
    let local = registry.find_account_by_name_and_agent(&meta.name, &meta.agent).cloned();

    // A deletion tombstone (Self-Hosted-Fleet G9c): the operator removed the
    // account on another device. It is never materialized as a credential; it
    // removes this device's copy, unless that copy was created after the
    // removal (the name was re-added here).
    if remote.is_deletion() {
        // An entry of the two-level model whose account is still active
        // (`active, no credential`: its last credential was retired or
        // removed, `specs/Vault-Account-Credentials.md` § The account entry)
        // is not a removal here, and neither is the tombstone of an account
        // merged into another (Q82 rule 5): its credentials moved, and a key
        // file of one stays where it is. What the vault says per credential
        // is applied by the lifecycle pass and the view.
        let merged = remote.entry.as_ref().is_some_and(|meta| meta.merged_into.is_some());
        if merged || remote.lifecycle_state() == ah_credentials::vault_account::EntryState::Active {
            report.unchanged.push(label);
            return Ok(report);
        }
        return apply_deletion(config, &remote, local.as_ref(), label).await;
    }

    // A holder tombstone (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins)
    // is never materialized: it retires the local copies of the account on
    // every device except the holder.
    if remote.tombstone {
        // An account entry of the two-level model decides per credential
        // (`specs/Vault-Account-Credentials.md` § When the vault and the
        // secrets disagree); an older release's holder tombstone as before.
        let (retired, warnings) = if remote.entry.is_some() {
            crate::credentials::vault_accounts::apply_held_entry(vault, config, &remote, previous)
                .await
        } else {
            crate::credentials::custody::apply_tombstone(config, &remote).await
        }
        .with_context(|| format!("retire the local copies of {label}"))?;
        if retired.is_empty() {
            report.unchanged.push(label);
        }
        report.skipped.extend(retired);
        report.warnings.extend(warnings);
        return Ok(report);
    }
    // A sealed copy of a single-holder (rotating) login, which an older `add`,
    // `mint` or `push` sealed for every device, is never materialized
    // (decision Q60): this device would become a second holder of the
    // refresh token. A local entry of the same account is left as it is.
    if remote.is_rotating() {
        let tier = pulled_tier(vault, id);
        report.refuse(
            label,
            tier,
            single_holder_not_materialized_reason(),
            Vec::new(),
        );
        return Ok(report);
    }
    // A live envelope whose secret is a credential the vault retired or
    // removed (the account entry and its credential entries disagree:
    // `VaultSnapshot::inactive_carried_credential`) is never materialized: a
    // retired credential never becomes active again
    // (`specs/Vault-Account-Credentials-Operations.md` § Retire and remove at
    // both levels). The registry's view lists the account without a secret.
    if let Some(reason) = inactive_carried_credential_reason(vault, &remote)? {
        let tier = pulled_tier(vault, id);
        report.refuse(label, tier, reason, Vec::new());
        return Ok(report);
    }
    if let Some(local) = &local {
        if local.status == ah_credentials::AccountStatus::Retired
            || local.holder.is_some()
            || local.is_metadata_entry()
        {
            report.skipped.push(format!(
                "{label}: the local entry is held by the LLM proxy or retired; a pulled copy is \
                 not applied over it (`ah credentials remove` a retired copy first)"
            ));
            return Ok(report);
        }
    }

    let Some(local) = local else {
        // New account on this device.
        let mut account = remote.to_account();
        let taken: Vec<String> = account
            .aliases
            .iter()
            .filter(|alias| registry.is_identifier_taken(alias))
            .cloned()
            .collect();
        if !taken.is_empty() {
            account.aliases.retain(|alias| !taken.contains(alias));
            report.warnings.push(format!(
                "{label}: dropped aliases already used on this device: {}",
                taken.join(", ")
            ));
        }
        if account.encrypted && passphrase.is_none() {
            report.skipped.push(format!(
                "{label}: origin stores it encrypted at rest and no vault passphrase is available"
            ));
            return Ok(report);
        }
        write_registry_entry(config, account, &remote, passphrase).await?;
        report.materialized.push(label);
        return Ok(report);
    };

    let local_payload = match registry_payload(config, &local, passphrase).await {
        // The registry carries no `entry`; it is the vault's, so the local
        // copy is compared as if it had the pulled one.
        Ok(mut payload) => {
            payload.entry = remote.entry.clone();
            Some(payload)
        }
        // The local key file is missing/unreadable: the registry entry is
        // stale, so the pulled credential repairs it.
        Err(_) if !local_key_file_present(config, &local) => None,
        Err(reason) => {
            report.skipped.push(format!("{label}: {reason}"));
            return Ok(report);
        }
    };

    if let Some(local_payload) = &local_payload {
        if local_payload.same_content(&remote) {
            report.unchanged.push(label);
            return Ok(report);
        }
        let local_unchanged_since_sync = previous
            .map(|prev| {
                let mut prev = prev.clone();
                prev.entry = local_payload.entry.clone();
                prev.same_content(local_payload)
            })
            .unwrap_or(false);
        if !local_unchanged_since_sync {
            let local_bytes = local_payload.to_bytes()?;
            let remote_bytes = remote.to_bytes()?;
            let local_path =
                credential_file_path(config, &local.name, &local.agent, local.encrypted)?;
            let local_cand =
                Candidate::new(local_bytes, file_mtime(&local_path).map(|t| t.timestamp()));
            let remote_cand = Candidate::new(remote_bytes, None);
            if resolve(&local_cand, &remote_cand) == Winner::Local {
                report.kept_local.push(label);
                return Ok(report);
            }
        }
    }

    // Apply the pulled copy onto the existing entry. The local at-rest
    // encryption choice is kept (it is this device's policy); identity-level
    // metadata follows the origin.
    let mut account = local.clone();
    if account.encrypted && passphrase.is_none() {
        report.skipped.push(format!(
            "{label}: local entry is encrypted at rest and no vault passphrase is available"
        ));
        return Ok(report);
    }
    if remote.account.credential_kind.is_some() {
        account.credential_kind = remote.account.credential_kind;
    }
    account.status = remote.account.status.clone();
    for alias in &remote.account.aliases {
        let owned_elsewhere = registry
            .accounts
            .iter()
            .any(|a| !(a.name == local.name && a.agent == local.agent) && a.has_alias(alias));
        if !account.has_alias(alias) && !owned_elsewhere && alias != &account.name {
            account.add_alias(alias.clone());
        }
    }
    write_registry_entry(config, account, &remote, passphrase).await?;
    report.materialized.push(label);
    Ok(report)
}

// =============================================================================
// Deleting an account across devices (Self-Hosted-Fleet G9c)
// =============================================================================

/// File, under the credentials directory, that records removals made while the
/// vault could not be unlocked. It holds account metadata (the registry's own
/// non-secret fields) and the removal time, never a credential.
const PENDING_REMOVALS_FILE: &str = "pending-removals.json";

/// One removal waiting for an unlocked vault to be sealed as a tombstone.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PendingRemoval {
    account: Account,
    deleted_at: DateTime<Utc>,
}

/// What recording an account's removal in the vault did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalSync {
    /// The account was never sealed into the vault (no other device can hold
    /// it from this one), so there is nothing to propagate.
    NotSynced,
    /// A deletion tombstone is sealed; the next push uploads it and a pull on
    /// another device removes its copy.
    Tombstoned,
    /// The vault could not be unlocked here; the removal is recorded and is
    /// sealed by the next unlocked `push`/`sync` or background sync pass. The
    /// string says why.
    Pending(String),
    /// A holder tombstone (a proxy host holds this login) already stands for
    /// the account and is kept: custody outranks a plain removal.
    HolderKept,
}

impl RemovalSync {
    /// A stable machine word (`--json`) and a sentence for the operator.
    pub fn describe(&self) -> (&'static str, String) {
        match self {
            Self::NotSynced => (
                "not-synced",
                "This account was never synced, so no other device holds it from here.".to_string(),
            ),
            Self::Tombstoned => (
                "tombstoned",
                "Recorded the removal in the vault; the next push or background sync removes the \
                 account on your other devices."
                    .to_string(),
            ),
            Self::Pending(reason) => (
                "pending",
                format!("The removal is recorded but not yet in the vault: {reason}."),
            ),
            Self::HolderKept => (
                "holder-kept",
                "The LLM proxy host holds this login, and its custody record is kept.".to_string(),
            ),
        }
    }
}

fn pending_removals_path(config: &CredentialsConfig) -> Result<std::path::PathBuf> {
    Ok(config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?
        .join(PENDING_REMOVALS_FILE))
}

fn read_pending_removals(config: &CredentialsConfig) -> Result<Vec<PendingRemoval>> {
    let path = pending_removals_path(config)?;
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse the pending removals {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("read the pending removals {}", path.display())),
    }
}

fn write_pending_removals(config: &CredentialsConfig, pending: &[PendingRemoval]) -> Result<()> {
    let path = pending_removals_path(config)?;
    if pending.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("remove {}", path.display())),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(pending).context("encode the pending removals")?;
    // Written next to its destination and renamed, so a crash leaves the old
    // ledger rather than half a new one.
    let tmp = path.with_extension("json.tmp");
    // A leftover temp file from a crash could carry looser permissions.
    let _ = std::fs::remove_file(&tmp);
    // Owner-only from the first byte (not chmod after the write): the ledger is
    // account metadata, but it is not for other users of the machine.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    {
        use std::io::Write as _;
        let mut file = options.open(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        file.write_all(&bytes).with_context(|| format!("write {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("replace {}", path.display()))
}

/// Seal the deletion tombstone of `account` into the (unlocked) vault. A
/// holder tombstone already standing for the account is kept; a deletion
/// tombstone already standing is left alone (no version churn).
fn seal_deletion_tombstone(
    vault: &mut Vault,
    account: &Account,
    deleted_at: DateTime<Utc>,
) -> Result<RemovalSync> {
    let id = registry_object_id(&account.name, &account.agent);
    if let Some(existing) = open_payload(vault, &id)? {
        if existing.tombstone && !existing.is_deletion() {
            // An account entry of the vault account registry: this device's
            // own credentials of it are removed, and the account with them
            // when no other device holds one
            // (`specs/Vault-Account-Credentials-Operations.md` § Retire and
            // remove at both levels). An older release's holder tombstone is
            // kept, as before: custody outranks a plain removal.
            if existing.entry.is_some()
                && crate::credentials::vault_accounts::remove_own_credentials(
                    vault, &existing, deleted_at,
                )?
            {
                return Ok(RemovalSync::Tombstoned);
            }
            return Ok(RemovalSync::HolderKept);
        }
        if existing.is_deletion() {
            return Ok(RemovalSync::Tombstoned);
        }
    }
    let tombstone = RegistryVaultPayload::deletion_tombstone(account, deleted_at);
    vault
        .seal_registry_credential(
            &account.name,
            account.agent.cli_arg(),
            &tombstone.to_bytes()?,
        )
        .context("seal a deletion tombstone")?;
    Ok(RemovalSync::Tombstoned)
}

/// Record, in the vault, that the operator removed `account` from this
/// device's registry: the other half of `ah credentials remove`.
///
/// Only an account this vault already sealed (a live object under its id, or
/// one the sync ledger knows) gets a tombstone: an account the sync policy
/// never sealed (a rotating login that was not opted in, a refused
/// device-bound session) has nothing to propagate, and a skipped or refused
/// credential never becomes a deletion. With the vault locked and no
/// non-interactive unlock available the removal is recorded in the pending
/// ledger instead, so a locked vault cannot lose it
/// ([`apply_pending_removals`]).
pub async fn sync_removal(config: &CredentialsConfig, account: &Account) -> Result<RemovalSync> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return Ok(RemovalSync::NotSynced);
    }
    let id = registry_object_id(&account.name, &account.agent);
    if !vault.read_sync_state()?.objects.contains_key(&id) {
        return Ok(RemovalSync::NotSynced);
    }
    let deleted_at = Utc::now();
    let unlocked =
        vault_unlock::try_unlock_vault(&mut vault, None, vault_unlock::PromptPolicy::IfTerminal);
    if !matches!(unlocked, Ok(Some(_))) {
        let mut pending = read_pending_removals(config)?;
        pending.retain(|p| !(p.account.name == account.name && p.account.agent == account.agent));
        pending.push(PendingRemoval {
            account: account.clone(),
            deleted_at,
        });
        write_pending_removals(config, &pending)?;
        return Ok(RemovalSync::Pending(
            "the vault is locked; unlock it (`ah credentials unlock`) and the next push or \
             background sync seals the removal"
                .to_string(),
        ));
    }
    let outcome = seal_deletion_tombstone(&mut vault, account, deleted_at)?;
    // The registry stays a view of the vault (decision Q67, VAR-AREQ1): an
    // account the vault still lists (its credentials held by other devices,
    // as after removing a retired copy) is listed again at once, as a
    // metadata entry, not only after the next pull.
    let view = crate::credentials::vault_accounts::refresh_view(&mut vault, config).await;
    vault.lock();
    view.context("list the vault's accounts in the registry")?;
    Ok(outcome)
}

/// Drop the pending removal of `account_name` under `agent`, if one is
/// recorded: the operator has just stored that name again (`mint`, `add`,
/// `import`, or a proxy store taking the login into custody). Every path that
/// stores a re-added account calls this after the account is in the registry,
/// with or without an unlocked vault, so no later unlocked pass can seal a
/// tombstone over the account (`specs/Credential-Minting-and-Sync.md` §
/// Deleting an account across devices, "A locked vault"). The
/// `created > deleted_at` check of [`apply_pending_removals`] stays as a second
/// guard; it alone misses a name re-minted into an entry that kept its old
/// `created`.
///
/// Called after the store and not before it, so a failed store never loses a
/// removal; an error here is returned so the operator sees that the removal is
/// still pending although the account was stored. Returns whether an entry
/// was dropped.
pub fn drop_pending_removal(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &AgentSoftware,
) -> Result<bool> {
    // A ledger that cannot be read (unparseable, unreadable) or rewritten is
    // reported, never skipped: the account is stored either way, and the
    // message says the removal may still be sealed over it.
    let still_pending = || {
        format!(
            "{} is stored, but its earlier removal is still pending in {PENDING_REMOVALS_FILE}",
            account_label(account_name, agent)
        )
    };
    let mut pending = read_pending_removals(config).with_context(still_pending)?;
    let before = pending.len();
    pending.retain(|p| !(p.account.name == account_name && p.account.agent == *agent));
    if pending.len() == before {
        return Ok(false);
    }
    write_pending_removals(config, &pending).with_context(still_pending)?;
    Ok(true)
}

/// Seal the removals recorded while the vault was locked. Called with an
/// unlocked `vault` at the start of a push reconcile and of a background sync
/// pass. Returns the labels sealed. A removal whose name was re-added since is
/// dropped from the ledger without a tombstone (the account is back).
pub async fn apply_pending_removals(
    vault: &mut Vault,
    config: &CredentialsConfig,
) -> Result<Vec<String>> {
    let pending = read_pending_removals(config)?;
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let registry = load_registry(config).await.context("load the credential registry")?;
    let mut applied = Vec::new();
    for removal in &pending {
        let readded = registry
            .find_account_by_name_and_agent(&removal.account.name, &removal.account.agent)
            .is_some_and(|current| current.created > removal.deleted_at);
        if !readded {
            seal_deletion_tombstone(vault, &removal.account, removal.deleted_at)?;
            applied.push(account_label(&removal.account.name, &removal.account.agent));
        }
    }
    write_pending_removals(config, &[])?;
    Ok(applied)
}

/// Remove `account` from this device's registry and delete its credential
/// files. Used by a pull that applies another device's deletion tombstone;
/// `ah credentials remove` removes the registry entry through its own registry
/// handle and shares [`remove_credential_files`].
pub async fn remove_local_account(config: &CredentialsConfig, account: &Account) -> Result<()> {
    let mut registry = load_registry(config).await.context("load the credential registry")?;
    registry.remove_account_by_name_and_agent(&account.name, &account.agent);
    save_registry(config, &registry).await.context("save the credential registry")?;
    remove_credential_files(config, account).await
}

/// Delete `account`'s credential files (both the plain and the encrypted
/// variant) and its key directory once empty.
pub async fn remove_credential_files(config: &CredentialsConfig, account: &Account) -> Result<()> {
    for encrypted in [true, false] {
        let path = credential_file_path(config, &account.name, &account.agent, encrypted)?;
        if path.exists() {
            let _ = tokio::fs::remove_file(&path).await;
        }
        if let Some(parent) = path.parent() {
            // Only succeeds when the account's directory is empty.
            let _ = tokio::fs::remove_dir(parent).await;
        }
    }
    Ok(())
}

/// Apply a pulled deletion tombstone to this device's copy of the account.
///
/// The copy is removed unless it is held by the LLM proxy or retired (custody
/// outranks a removal), or was created after the removal (the name was re-added
/// here, which the next push seals over the tombstone). No local copy is
/// already the outcome and is reported unchanged.
async fn apply_deletion(
    config: &CredentialsConfig,
    tombstone: &RegistryVaultPayload,
    local: Option<&Account>,
    label: String,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    let Some(deleted_at) = tombstone.deleted_at else {
        return Ok(report);
    };
    match local {
        None => report.unchanged.push(label),
        // A metadata entry is the vault's view, which the projection after
        // the pull unlists (decision Q67); it has no file to delete.
        Some(local) if local.is_metadata_entry() => report.unchanged.push(label),
        Some(local)
            if local.holder.is_some() || local.status == ah_credentials::AccountStatus::Retired =>
        {
            report.skipped.push(format!(
                "{label}: removed on another device, but this entry is held by the LLM proxy or \
                 retired; it is kept (`ah credentials remove` it to confirm)"
            ));
        }
        Some(local) if local.created > deleted_at => report.kept_local.push(label),
        Some(local) => {
            remove_local_account(config, local)
                .await
                .with_context(|| format!("remove {label}, deleted on another device"))?;
            report.removed.push(label);
        }
    }
    Ok(report)
}

// =============================================================================
// Encrypted-at-rest accounts launch through the unlocked vault (G9b)
// =============================================================================

/// Read an account's credential for a launch.
///
/// A plaintext registry entry is read as always. An entry the registry records
/// as **encrypted at rest** cannot be read without its passphrase, and a launch
/// has none. The vault holds the same credential sealed under the UMK, so the
/// launch reads it from there when the vault can be unlocked without a prompt
/// (`AH_VAULT_PASSPHRASE`, the passphrase file or the OS keystore). When it
/// cannot, the error names the remedy instead of the bare "passphrase
/// required". Nothing here prints or logs a credential.
pub async fn read_account_credentials_for_launch(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<serde_json::Value> {
    if account.encrypted {
        match read_through_vault(config, account) {
            Ok(Some(credential)) => return Ok(credential),
            Ok(None) => {}
            Err(reason) => {
                // The registry read below fails with the plain reason; add
                // why the vault could not stand in for the passphrase.
                let error = match read_account_credentials(config, account, None).await {
                    Ok(credential) => return Ok(credential),
                    Err(error) => error,
                };
                // Keep the typed error in the chain: the launch classifies it.
                return Err(anyhow::Error::new(error).context(format!(
                    "the vault could not provide it either ({reason}); unlock the vault \
                     (`ah credentials unlock`, or set AH_VAULT_PASSPHRASE) and launch again"
                )));
            }
        }
    }
    Ok(read_account_credentials(config, account, None).await?)
}

/// The credential of `account` from the vault object that holds it. `Ok(None)`
/// when this device has no vault or the vault holds no live copy (the registry
/// read then reports its own error); `Err(reason)` when the vault exists but
/// cannot be unlocked here without a prompt.
fn read_through_vault(
    config: &CredentialsConfig,
    account: &Account,
) -> std::result::Result<Option<serde_json::Value>, String> {
    let credentials_dir = config.storage_dir().map_err(|e| e.to_string())?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return Ok(None);
    }
    let id = registry_object_id(&account.name, &account.agent);
    if vault.read_object(&id).map_err(|e| e.to_string())?.is_none() {
        return Ok(None);
    }
    match vault_unlock::try_unlock_vault(&mut vault, None, vault_unlock::PromptPolicy::Never) {
        Ok(Some(_)) => {}
        Ok(None) => return Err("the vault is locked".to_string()),
        Err(e) => return Err(format!("{e:#}")),
    }
    let payload = open_payload(&mut vault, &id).map_err(|e| format!("{e:#}"))?;
    vault.lock();
    Ok(payload.filter(|p| !p.tombstone).map(|p| p.credential))
}

fn local_key_file_present(config: &CredentialsConfig, account: &Account) -> bool {
    credential_file_path(config, &account.name, &account.agent, account.encrypted)
        .map(|p| p.is_file())
        .unwrap_or(false)
}

/// Why a credential that was just stored was (or was not) sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealAfterStore {
    /// Sealed (or already up to date) under this object id.
    Sealed(String),
    /// No vault exists on this device (`ah credentials init` creates one).
    NoVault,
    /// A vault exists but could not be unlocked / sealed; the reason says why.
    NotSealed(String),
    /// The credential is a single-holder (rotating) login, which is never
    /// sealed for every device (decision Q59): it stays on this device.
    KeptLocal,
}

/// Seal a registry entry that `mint`/`add`/`import` just stored, if this device
/// has a vault. Never fails the store itself: the credential is already safely
/// in the registry, and the next `ah credentials push` reconciles anything that
/// could not be sealed here.
///
/// A single-holder (rotating) login is never sealed: it is
/// [`SealAfterStore::KeptLocal`] on every store, with or without a vault
/// (decision Q59). The vault is not opened for it, so no passphrase prompt
/// is shown. When the registry entry cannot be read here, the seal is
/// attempted and [`seal_account`] refuses a rotating login itself.
///
/// `vault_passphrase` unlocks the vault; `registry_passphrase` decrypts the
/// entry when it is encrypted at rest (defaults to the vault passphrase).
pub async fn seal_after_store(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &AgentSoftware,
    vault_passphrase: Option<String>,
    registry_passphrase: Option<&str>,
) -> SealAfterStore {
    let credentials_dir = match config.storage_dir() {
        Ok(dir) => dir,
        Err(e) => return SealAfterStore::NotSealed(format!("resolve credentials dir: {e}")),
    };
    if let Ok(registry) = load_registry(config).await {
        if let Some(account) = registry.find_account_by_name_and_agent(account_name, agent) {
            let registry_pass = registry_passphrase.or(vault_passphrase.as_deref());
            if registry_payload(config, account, registry_pass)
                .await
                .is_ok_and(|payload| payload.is_rotating())
            {
                return SealAfterStore::KeptLocal;
            }
        }
    }
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return SealAfterStore::NoVault;
    }
    // Never block a non-interactive caller: prompt only on a terminal. An
    // enrolled OS keystore unlocks without any prompt.
    let unlocked = match vault_unlock::try_unlock_vault(
        &mut vault,
        vault_passphrase,
        vault_unlock::PromptPolicy::IfTerminal,
    ) {
        Ok(Some(how)) => how,
        Ok(None) => {
            return SealAfterStore::NotSealed(
                "vault is locked (pass --vault-passphrase, set AH_VAULT_PASSPHRASE, or enroll \
                 the os-keychain unlock method)"
                    .to_string(),
            );
        }
        Err(e) => return SealAfterStore::NotSealed(format!("unlock vault: {e:#}")),
    };
    let registry = match load_registry(config).await {
        Ok(registry) => registry,
        Err(e) => return SealAfterStore::NotSealed(format!("load registry: {e}")),
    };
    let Some(account) = registry.find_account_by_name_and_agent(account_name, agent).cloned()
    else {
        return SealAfterStore::NotSealed(format!(
            "{} is not in the registry",
            account_label(account_name, agent)
        ));
    };
    // An entry encrypted at rest needs a passphrase; after an OS-keystore
    // unlock only an explicit registry passphrase can provide one.
    let registry_pass = registry_passphrase.or(unlocked.passphrase());
    let outcome = seal_account(&mut vault, config, &account, registry_pass).await;
    vault.lock();
    match outcome {
        Ok(SealOutcome::Sealed(id) | SealOutcome::Unchanged(id)) => SealAfterStore::Sealed(id),
        Err(e) => SealAfterStore::NotSealed(format!("{e:#}")),
    }
}

/// Render a [`SealAfterStore`] as the one-line note mint/add/import show on
/// stderr.
pub fn seal_after_store_note(outcome: &SealAfterStore) -> String {
    match outcome {
        SealAfterStore::Sealed(id) => format!(
            "Sealed into the vault as object {id}; `ah credentials push --server <name>` uploads it."
        ),
        SealAfterStore::NoVault => "No vault on this device, so the credential was not sealed for \
             sync. Run `ah credentials init` and then `ah credentials push` to sync it."
            .to_string(),
        SealAfterStore::NotSealed(reason) => format!(
            "Stored, but not sealed into the vault ({reason}). `ah credentials push` seals it later."
        ),
        SealAfterStore::KeptLocal => "Stored on this device only: a rotating login is never \
             sealed for every device of the vault (two holders of one refresh token invalidate \
             each other). `ah credentials push --include-rotating` hands it over to the LLM proxy \
             host of this vault, when there is one."
            .to_string(),
    }
}

/// Format tag for an Agent Harbor managed browser profile sealed in the vault.
pub const BROWSER_PROFILE_VAULT_PAYLOAD_FORMAT: &str = "ah-browser-profile-session/v1";

/// Why a managed browser profile directory produced no [`BrowserProfileVaultPayload`].
///
/// [`reconcile_browser_profiles_into_vault`] reports the two cases differently:
/// a profile that holds no cookies has nothing to push (an advisory), while an
/// unreadable or invalid profile is one the user expected to sync and did not
/// (a skip, which makes `ah credentials push` fail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserProfilePayloadError {
    /// The profile has no Chromium cookie database, or an empty one.
    NoCookies(String),
    /// The profile's metadata or cookie database cannot be read or is invalid.
    Unreadable(String),
}

impl std::fmt::Display for BrowserProfilePayloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoCookies(reason) | Self::Unreadable(reason) => f.write_str(reason),
        }
    }
}

/// Sealed plaintext envelope for an Agent Harbor managed browser profile (`<profile>/metadata.json`
/// plus normalized cookies from `<profile>/browsers/chromium/Default/Cookies`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BrowserProfileVaultPayload {
    /// Always [`BROWSER_PROFILE_VAULT_PAYLOAD_FORMAT`].
    pub format: String,
    /// Profile name (`<base_dir>/<profile_name>`).
    pub profile_name: String,
    /// Profile metadata (`metadata.json`).
    pub metadata: agent_browser_profiles::ProfileMetadata,
    /// Normalized cookies stored in the profile's Chromium cookie database.
    pub cookies: Vec<browser_credentials_migration::Cookie>,
    /// Freshness mirror for `ah_vault_sync_client::conflict::resolve`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<String>,
    /// Soonest persistent cookie expiry mirror for `ah_vault_sync_client::conflict::resolve`.
    #[serde(default, rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl BrowserProfileVaultPayload {
    /// Build a vault payload from an on-disk Agent Harbor browser profile directory.
    pub fn from_profile_dir(
        profile_dir: &Path,
    ) -> std::result::Result<Self, BrowserProfilePayloadError> {
        let discovered = agent_browser_profiles::load_profile(profile_dir).map_err(|e| {
            BrowserProfilePayloadError::Unreadable(format!("cannot load profile metadata: {e}"))
        })?;
        let default_chromium = profile_dir.join("browsers").join("chromium").join("Default");
        let root_chromium = profile_dir.join("browsers").join("chromium");
        let default_store =
            browser_credentials_migration::chromium::ChromiumCookieStore::new(&default_chromium);
        let root_store =
            browser_credentials_migration::chromium::ChromiumCookieStore::new(&root_chromium);
        if !default_store.cookie_db_path().exists() && !root_store.cookie_db_path().exists() {
            return Err(BrowserProfilePayloadError::NoCookies(
                "no Chromium Cookies database in profile".to_string(),
            ));
        }

        let cookie_rank = |c: &browser_credentials_migration::Cookie| -> (bool, i64, i64, i64) {
            let has_plaintext = matches!(
                &c.value,
                browser_credentials_migration::CookieValue::Plaintext(v) if !v.is_empty()
            );
            let exp = match c.expires {
                browser_credentials_migration::CookieExpiry::AtUnixSeconds(ts) => ts,
                browser_credentials_migration::CookieExpiry::Session => 0,
            };
            (has_plaintext, exp, c.last_accessed, c.created)
        };

        let mut merged: std::collections::BTreeMap<
            (String, String, String),
            browser_credentials_migration::Cookie,
        > = std::collections::BTreeMap::new();
        for store in [&default_store, &root_store] {
            if !store.cookie_db_path().exists() {
                continue;
            }
            let store_cookies = store.read_all_cookies_decrypted().map_err(|e| {
                BrowserProfilePayloadError::Unreadable(format!("cannot read cookies: {e}"))
            })?;
            for cookie in store_cookies {
                let key = (
                    cookie.domain.clone(),
                    cookie.name.clone(),
                    cookie.path.clone(),
                );
                let replace = match merged.get(&key) {
                    None => true,
                    Some(existing) => cookie_rank(&cookie) >= cookie_rank(existing),
                };
                if replace {
                    merged.insert(key, cookie);
                }
            }
        }

        let cookies: Vec<browser_credentials_migration::Cookie> = merged.into_values().collect();
        if cookies.is_empty() {
            return Err(BrowserProfilePayloadError::NoCookies(
                "profile cookie database is empty".to_string(),
            ));
        }

        let now = Utc::now().timestamp();
        let expires_at = cookies
            .iter()
            .filter_map(|c| match c.expires {
                browser_credentials_migration::CookieExpiry::AtUnixSeconds(ts) if ts > now => {
                    chrono::TimeZone::timestamp_opt(&Utc, ts, 0).single()
                }
                _ => None,
            })
            .min()
            .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        let last_refresh = Some(
            discovered
                .metadata
                .updated_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        );

        Ok(Self {
            format: BROWSER_PROFILE_VAULT_PAYLOAD_FORMAT.to_string(),
            profile_name: discovered.name,
            metadata: discovered.metadata,
            cookies,
            last_refresh,
            expires_at,
        })
    }

    /// Parse sealed plaintext as a [`BrowserProfileVaultPayload`].
    pub fn parse(plaintext: &[u8]) -> Option<Self> {
        let payload: Self = serde_json::from_slice(plaintext).ok()?;
        (payload.format == BROWSER_PROFILE_VAULT_PAYLOAD_FORMAT).then_some(payload)
    }

    /// Serialize to bytes for sealing.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Content-addressed equality check (ignores derived timestamps).
    pub fn same_content(&self, other: &Self) -> bool {
        self.profile_name == other.profile_name
            && self.metadata.login_expectations == other.metadata.login_expectations
            && self.metadata.platform_bindings == other.metadata.platform_bindings
            && self.cookies == other.cookies
    }
}

/// Open the local vault object `id` as a [`BrowserProfileVaultPayload`]:
/// `Ok(None)` when there is no such personal object or it holds something
/// else. The copy this device last pushed or pulled; the stale-session check
/// of `ah chat-history backfill` falls back to it when the relay is unreachable.
pub(crate) fn open_browser_profile_payload(
    vault: &mut Vault,
    id: &str,
) -> Result<Option<BrowserProfileVaultPayload>> {
    let Some(LocalObject::Personal(object)) = vault.read_object(id)? else {
        return Ok(None);
    };
    let plaintext = vault.open_sealed_object(&object).with_context(|| {
        format!("open vault object {id} (is this device enrolled in the same vault?)")
    })?;
    Ok(BrowserProfileVaultPayload::parse(&plaintext))
}

/// Seal one Agent Harbor managed browser profile directory into the unlocked vault.
pub fn seal_browser_profile(vault: &mut Vault, profile_dir: &Path) -> Result<SealOutcome> {
    let payload = BrowserProfileVaultPayload::from_profile_dir(profile_dir)
        .map_err(|reason| anyhow::anyhow!("{reason}"))?;
    let id = browser_profile_object_id(&payload.profile_name);
    if let Some(existing) = open_browser_profile_payload(vault, &id)? {
        if existing.same_content(&payload) {
            return Ok(SealOutcome::Unchanged(id));
        }
    }
    let bytes = payload.to_bytes()?;
    let sealed = vault
        .seal_registry_credential(&payload.profile_name, "browser-profile", &bytes)
        .context("seal browser profile into the vault")?;
    Ok(SealOutcome::Sealed(sealed))
}

/// Reconcile all Agent Harbor managed browser profiles under `base_dir` into the
/// unlocked vault before a push.
///
/// Every directory under `base_dir` that carries a `metadata.json` is a managed
/// profile, and each one lands in exactly one bucket of the returned report, so
/// none is dropped silently:
///
/// - `sealed` / `unchanged` — the profile's cookies are (now) in the vault;
/// - `warnings` — the profile holds no cookies, so there is nothing to push;
/// - `skipped` — the profile could not be pushed, as
///   `"<name>/browser-profile: <reason>"`. The reasons are: unreadable or
///   invalid metadata, a `metadata.json` naming another profile than its
///   directory, an unreadable cookie database, a vault object id already used
///   by another profile name ([`ah_vault::object_id`] maps `@` and `_` alike),
///   an existing vault object this device cannot open, or a sealing failure.
///
/// `ah credentials push` exits non-zero when `skipped` is non-empty. An `Err` is
/// returned only when `base_dir` itself cannot be listed.
pub fn reconcile_browser_profiles_into_vault(
    vault: &mut Vault,
    base_dir: &Path,
) -> Result<BridgeReport> {
    let mut report = BridgeReport::default();
    if !base_dir.is_dir() {
        return Ok(report);
    }
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(base_dir)
        .with_context(|| format!("read browser profiles dir {}", base_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.join("metadata.json").is_file())
        .collect();
    entries.sort();

    // Vault object id -> the profile name that claimed it in this pass.
    let mut claimed: BTreeMap<String, String> = BTreeMap::new();
    for profile_dir in entries {
        let dir_name = profile_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let label = browser_profile_label(&dir_name);
        match reconcile_one_browser_profile(vault, &profile_dir, &dir_name, &mut claimed) {
            ProfileReconcile::Sealed => {
                report.sealed.push(label.clone());
                report.note(label, SESSION_TIER, OutcomeStatus::Synced, None);
            }
            ProfileReconcile::Unchanged => {
                report.unchanged.push(label.clone());
                report.note(label, SESSION_TIER, OutcomeStatus::Unchanged, None);
            }
            ProfileReconcile::NothingToPush(reason) => {
                report.warnings.push(format!("{label}: nothing to push ({reason})"));
                report.note(
                    label,
                    SESSION_TIER,
                    OutcomeStatus::Skipped,
                    Some(format!("nothing to push ({reason})")),
                );
            }
            ProfileReconcile::Refused(dropped) => {
                report.refuse(label, SESSION_TIER, device_bound_reason(&dropped), dropped);
            }
            ProfileReconcile::Skipped(reason) => {
                report.skipped.push(format!("{label}: {reason}"));
                report.note(label, SESSION_TIER, OutcomeStatus::Skipped, Some(reason));
            }
        }
    }
    Ok(report)
}

/// The outcome of reconciling one managed browser profile directory.
enum ProfileReconcile {
    Sealed,
    Unchanged,
    NothingToPush(String),
    /// A device-bound (DBSC) session: refused by policy, with the dropped items.
    Refused(Vec<DroppedReason>),
    Skipped(String),
}

/// Reconcile the profile in `profile_dir` (named `dir_name`) into the vault.
/// `claimed` records the object ids earlier profiles of the same pass sealed.
fn reconcile_one_browser_profile(
    vault: &mut Vault,
    profile_dir: &Path,
    dir_name: &str,
    claimed: &mut BTreeMap<String, String>,
) -> ProfileReconcile {
    use ProfileReconcile::{NothingToPush, Refused, Sealed, Skipped, Unchanged};

    let payload = match BrowserProfileVaultPayload::from_profile_dir(profile_dir) {
        Ok(payload) => payload,
        Err(BrowserProfilePayloadError::NoCookies(reason)) => return NothingToPush(reason),
        Err(BrowserProfilePayloadError::Unreadable(reason)) => return Skipped(reason),
    };
    // A pull materializes the profile under the name its metadata carries, so a
    // mismatch would move it to another directory on every other device.
    if payload.profile_name != dir_name {
        return Skipped(format!(
            "metadata.json names profile '{}', but its directory is '{dir_name}'",
            payload.profile_name
        ));
    }
    // Structural policy: a device-bound session never leaves the device, however
    // it got into the profile (a hand-made profile, an old import).
    let dropped = profile_device_bound_refusal(&payload);
    if !dropped.is_empty() {
        return Refused(dropped);
    }
    let id = browser_profile_object_id(&payload.profile_name);
    if let Some(other) = claimed.get(&id) {
        return Skipped(format!(
            "its vault object id {id} is already used by profile '{other}'; rename one of them"
        ));
    }
    claimed.insert(id.clone(), payload.profile_name.clone());

    match open_browser_profile_payload(vault, &id) {
        // Another device sealed a different profile whose name maps to this id;
        // sealing over it would replace that profile everywhere.
        Ok(Some(existing)) if existing.profile_name != payload.profile_name => {
            return Skipped(format!(
                "its vault object id {id} already holds profile '{}'; rename one of them",
                existing.profile_name
            ));
        }
        Ok(Some(existing)) if existing.same_content(&payload) => return Unchanged,
        Ok(_) => {}
        Err(e) => return Skipped(format!("cannot open its existing vault object: {e:#}")),
    }
    let bytes = match payload.to_bytes() {
        Ok(bytes) => bytes,
        Err(e) => return Skipped(format!("cannot serialize the profile: {e:#}")),
    };
    match vault.seal_registry_credential(&payload.profile_name, "browser-profile", &bytes) {
        Ok(_) => Sealed,
        Err(e) => Skipped(format!("cannot seal it into the vault: {e:#}")),
    }
}

/// The dropped items that make `payload`'s cookie jar device-bound (empty when
/// the session may be synced). See [`device_bound_refusal`].
fn profile_device_bound_refusal(payload: &BrowserProfileVaultPayload) -> Vec<DroppedReason> {
    device_bound_refusal(payload.cookies.iter().map(|c| (c.domain.clone(), c.name.clone())))
}

/// Whether vault object `id` holds a managed browser profile that has no
/// directory under `base_dir` on this device yet.
///
/// The profile name is read from the sealed envelope rather than recovered from
/// `id`: the id is sanitized (`alice@example.test` becomes `alice_example.test`),
/// so it does not spell the directory name of an email-named profile. Any
/// object that is not a browser profile, or that cannot be opened, is reported
/// as not missing; [`materialize_into_registry`] reports unreadable objects
/// when they are pulled.
pub fn browser_profile_missing_locally(vault: &mut Vault, base_dir: &Path, id: &str) -> bool {
    if !(id.starts_with("acct_") && id.ends_with("_browser-profile")) {
        return false;
    }
    let Ok(Some(payload)) = open_browser_profile_payload(vault, id) else {
        return false;
    };
    agent_browser_profiles::validate_profile_name(&payload.profile_name).is_ok()
        && !base_dir.join(&payload.profile_name).join("metadata.json").exists()
}

/// Materialize a pulled [`BrowserProfileVaultPayload`] into `base_dir/<profile_name>/`.
pub fn materialize_browser_profile_in_dir(
    base_dir: &Path,
    remote: &BrowserProfileVaultPayload,
    id: &str,
) -> Result<BridgeReport> {
    use browser_credentials_migration::CookieWriter;

    let mut report = BridgeReport::default();
    let label = browser_profile_label(&remote.profile_name);
    if browser_profile_object_id(&remote.profile_name) != id {
        report.skipped.push(format!(
            "{id}: browser profile envelope names {label}, which does not map to this object id"
        ));
        return Ok(report);
    }
    if let Err(e) = agent_browser_profiles::validate_profile_name(&remote.profile_name) {
        report.skipped.push(format!("{label}: invalid profile name ({e})"));
        return Ok(report);
    }

    // The pull side of the structural rule: a relay or an older device may deliver
    // a device-bound session; it is never written into a profile.
    let dropped = profile_device_bound_refusal(remote);
    if !dropped.is_empty() {
        report.refuse(label, SESSION_TIER, device_bound_reason(&dropped), dropped);
        return Ok(report);
    }

    let profile_dir = base_dir.join(&remote.profile_name);
    if let Ok(local) = BrowserProfileVaultPayload::from_profile_dir(&profile_dir) {
        if local.same_content(remote) {
            report.unchanged.push(label);
            return Ok(report);
        }
    }

    let chromium_root = profile_dir.join("browsers").join("chromium");
    let chromium_default = chromium_root.join("Default");
    std::fs::create_dir_all(&chromium_default)
        .with_context(|| format!("create {}", chromium_default.display()))?;

    let mut metadata = remote.metadata.clone();
    metadata.profile_name = remote.profile_name.clone();
    metadata
        .write_to(profile_dir.join("metadata.json"))
        .with_context(|| format!("write {}/metadata.json", profile_dir.display()))?;

    let default_store =
        browser_credentials_migration::chromium::ChromiumCookieStore::new(&chromium_default);
    default_store
        .write_cookies(&remote.cookies)
        .with_context(|| format!("write cookies to {}", chromium_default.display()))?;

    let root_store =
        browser_credentials_migration::chromium::ChromiumCookieStore::new(&chromium_root);
    let _ = root_store.write_cookies(&remote.cookies);

    report.materialized.push(label);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::test_utils::TestLog;
    use ah_credentials::types::AccountRegistry as RegistryFile;
    use ah_credentials::{CredentialKind, RegistryVaultPayload};
    use serde_json::{Value, json};

    const PASS: &str = "bridge-test-passphrase";

    /// One simulated device: its own credentials dir (registry + vault).
    struct Device {
        _dir: tempfile::TempDir,
        config: CredentialsConfig,
    }

    impl Device {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = CredentialsConfig {
                storage_path: Some(dir.path().join("credentials")),
                ..CredentialsConfig::default()
            };
            Self { _dir: dir, config }
        }

        fn dir(&self) -> std::path::PathBuf {
            self.config.storage_dir().expect("storage dir")
        }

        fn vault(&self) -> Vault {
            let mut vault = Vault::open(self.dir());
            vault.unlock(PASS).expect("unlock");
            vault
        }

        async fn store(&self, account: &Account, credential: &Value) {
            let pass = account.encrypted.then_some(PASS);
            let kdf = account.encrypted.then(|| self.config.kdf_params().expect("kdf"));
            write_account_credentials(&self.config, account, credential, pass, kdf)
                .await
                .expect("write credential");
            let mut registry = load_registry(&self.config).await.expect("load");
            registry
                .accounts
                .retain(|a| !(a.name == account.name && a.agent == account.agent));
            registry.accounts.push(account.clone());
            save_registry(&self.config, &registry).await.expect("save");
        }

        async fn registry(&self) -> RegistryFile {
            load_registry(&self.config).await.expect("load registry")
        }

        async fn credential(&self, name: &str, agent: AgentSoftware) -> Value {
            let registry = self.registry().await;
            let account = registry.find_account_by_name_and_agent(name, &agent).expect("account");
            read_account_credentials(&self.config, account, Some(PASS)).await.expect("read")
        }
    }

    /// Device A creates the vault; device B shares its wrapped UMK — the
    /// same-UMK second-device state the vault_sync e2e uses.
    fn two_devices() -> (Device, Device) {
        let a = Device::new();
        let b = Device::new();
        Vault::open(a.dir()).create(PASS).expect("create vault");
        let vault_b = b.dir().join("vault");
        std::fs::create_dir_all(&vault_b).expect("mkdir");
        std::fs::copy(a.dir().join("vault/umk.json"), vault_b.join("umk.json")).expect("copy umk");
        (a, b)
    }

    /// What a pull does to device B: install A's sealed object verbatim.
    fn transfer(from: &Device, to: &Device, id: &str) {
        let object = Vault::open(from.dir())
            .read_sealed_object(id)
            .expect("read")
            .expect("object exists");
        let version = Vault::open(from.dir())
            .read_sync_state()
            .expect("state")
            .get(id)
            .map(|s| s.version)
            .unwrap_or(1);
        Vault::open(to.dir()).write_sealed_object(&object, version).expect("install");
    }

    fn setup_token_account() -> (Account, Value) {
        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        account.add_alias("w".to_string());
        account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
        let credential = json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-bridge-test",
            "token_kind": "setup-token",
            "expires_at": "2027-10-12T00:00:00Z",
        });
        (account, credential)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sealed_registry_entry_materializes_on_a_second_device() {
        let log = TestLog::new("vault_bridge_round_trip");
        let (a, b) = two_devices();
        let (account, credential) = setup_token_account();
        a.store(&account, &credential).await;

        let mut vault_a = a.vault();
        let id = match seal_account(&mut vault_a, &a.config, &account, None).await.unwrap() {
            SealOutcome::Sealed(id) => id,
            other => panic!("expected a seal, got {other:?}"),
        };
        assert_eq!(id, registry_object_id("work", &AgentSoftware::Claude));
        // Content-addressed: sealing the same entry again is a no-op and does
        // not bump the object version.
        let version = vault_a.read_sync_state().unwrap().get(&id).unwrap().version;
        assert_eq!(
            seal_account(&mut vault_a, &a.config, &account, None).await.unwrap(),
            SealOutcome::Unchanged(id.clone())
        );
        assert_eq!(
            vault_a.read_sync_state().unwrap().get(&id).unwrap().version,
            version
        );

        transfer(&a, &b, &id);
        let mut vault_b = b.vault();
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            Some(PASS),
        )
        .await
        .unwrap();
        log.append(format!("{report:?}"));
        assert_eq!(report.materialized, vec!["work/claude"]);

        let registry = b.registry().await;
        let recreated = registry
            .find_account_by_name_and_agent("work", &AgentSoftware::Claude)
            .expect("account recreated on device B");
        assert_eq!(recreated.aliases, vec!["w"]);
        assert_eq!(
            recreated.credential_kind,
            Some(CredentialKind::LongLivedIssuedToken)
        );
        assert!(!recreated.encrypted);
        assert_eq!(
            b.credential("work", AgentSoftware::Claude).await,
            credential
        );

        // A second materialize of the same object is a no-op.
        let again = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            Some(PASS),
        )
        .await
        .unwrap();
        assert_eq!(again.unchanged, vec!["work/claude"]);
        assert!(again.materialized.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn encrypted_at_rest_preference_round_trips() {
        let _log = TestLog::new("vault_bridge_encrypted");
        let (a, b) = two_devices();
        let (mut account, credential) = setup_token_account();
        account.encrypted = true;
        a.store(&account, &credential).await;

        let mut vault_a = a.vault();
        // Without a passphrase the encrypted entry cannot be read, so the
        // reconcile skips it rather than sealing ciphertext.
        let locked = reconcile_registry_into_vault(&mut vault_a, &a.config, None, false)
            .await
            .unwrap();
        assert!(locked.sealed.is_empty());
        assert_eq!(locked.skipped.len(), 1, "{locked:?}");

        let report = reconcile_registry_into_vault(&mut vault_a, &a.config, Some(PASS), false)
            .await
            .unwrap();
        assert_eq!(report.sealed, vec!["work/claude"]);

        let id = registry_object_id("work", &AgentSoftware::Claude);
        // The sealed plaintext is the decrypted canonical JSON, so any device
        // holding the UMK can use it.
        let sealed = RegistryVaultPayload::parse(&vault_a.open_object(&id).unwrap()).unwrap();
        assert_eq!(sealed.credential, credential);
        assert!(sealed.account.encrypted);

        transfer(&a, &b, &id);
        let mut vault_b = b.vault();
        materialize_into_registry(&mut vault_b, &b.config, &[id], &BTreeMap::new(), Some(PASS))
            .await
            .unwrap();
        let registry = b.registry().await;
        let recreated =
            registry.find_account_by_name_and_agent("work", &AgentSoftware::Claude).unwrap();
        assert!(
            recreated.encrypted,
            "device B keeps the origin's at-rest encryption"
        );
        assert!(
            credential_file_path(&b.config, "work", &AgentSoftware::Claude, true)
                .unwrap()
                .is_file()
        );
        assert_eq!(
            b.credential("work", AgentSoftware::Claude).await,
            credential
        );
    }

    /// An agy (Google) login: its refresh token does not rotate, so it is
    /// shareable and syncs (a rotating login is never sealed or
    /// materialized, decisions Q59 and Q60). Every value is a fake fixture.
    fn google_credential(token: &str, last_refresh: &str) -> Value {
        json!({
            "auth_method": "consumer",
            "token": {"access_token": token, "refresh_token": format!("rt-{token}")},
            "last_refresh": last_refresh,
        })
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_newer_local_entry_is_not_clobbered_by_an_older_pull() {
        let log = TestLog::new("vault_bridge_conflict");
        let (a, b) = two_devices();
        let account = Account::new("dev".to_string(), AgentSoftware::AntiGravity);
        let id = registry_object_id("dev", &AgentSoftware::AntiGravity);

        // Origin's copy was refreshed on Oct 1; device B refreshed its own copy
        // on Oct 5, independently.
        a.store(
            &account,
            &google_credential("origin", "2026-10-01T00:00:00Z"),
        )
        .await;
        b.store(
            &account,
            &google_credential("local", "2026-10-05T00:00:00Z"),
        )
        .await;
        let mut vault_a = a.vault();
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        transfer(&a, &b, &id);

        let mut vault_b = b.vault();
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
        log.append(format!("older pull: {report:?}"));
        assert_eq!(report.kept_local, vec!["dev/agy"]);
        assert_eq!(
            b.credential("dev", AgentSoftware::AntiGravity).await["token"]["access_token"],
            "local"
        );

        // The origin refreshes again (Oct 9): now the pulled copy is fresher.
        a.store(
            &account,
            &google_credential("origin2", "2026-10-09T00:00:00Z"),
        )
        .await;
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        transfer(&a, &b, &id);
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
        log.append(format!("newer pull: {report:?}"));
        assert_eq!(report.materialized, vec!["dev/agy"]);
        assert_eq!(
            b.credential("dev", AgentSoftware::AntiGravity).await["token"]["access_token"],
            "origin2"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_untouched_local_entry_takes_the_pulled_copy() {
        let _log = TestLog::new("vault_bridge_untouched_local");
        let (a, b) = two_devices();
        let (account, _) = setup_token_account();
        let old = json!({"CLAUDE_CODE_OAUTH_TOKEN": "old", "token_kind": "setup-token"});
        let new = json!({"CLAUDE_CODE_OAUTH_TOKEN": "new", "token_kind": "setup-token"});
        let id = registry_object_id("work", &AgentSoftware::Claude);

        // B already materialized `old` from the last sync (so its pre-pull
        // snapshot is `old`); B's file is *newer* on disk than A's re-mint is
        // irrelevant — B did not change the credential, so the pull applies.
        a.store(&account, &old).await;
        let mut vault_a = a.vault();
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        transfer(&a, &b, &id);
        let mut vault_b = b.vault();
        materialize_into_registry(
            &mut vault_b,
            &b.config,
            std::slice::from_ref(&id),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();

        a.store(&account, &new).await;
        seal_account(&mut vault_a, &a.config, &account, None).await.unwrap();
        let previous = snapshot_registry_objects(&mut vault_b).unwrap();
        assert!(previous.contains_key(&id));
        transfer(&a, &b, &id);
        // Make B's file look newest so only the snapshot rule can justify the
        // replacement.
        let b_path =
            credential_file_path(&b.config, "work", &AgentSoftware::Claude, false).unwrap();
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&b_path)
            .unwrap()
            .set_modified(future)
            .unwrap();

        let report = materialize_into_registry(&mut vault_b, &b.config, &[id], &previous, None)
            .await
            .unwrap();
        assert_eq!(report.materialized, vec!["work/claude"], "{report:?}");
        assert_eq!(
            b.credential("work", AgentSoftware::Claude).await["CLAUDE_CODE_OAUTH_TOKEN"],
            "new"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn reconcile_never_fans_out_a_rotating_credential_that_was_not_opted_in() {
        let log = TestLog::new("vault_bridge_rotating_opt_in");
        let (a, _b) = two_devices();
        let imported = Account::new("personal".to_string(), AgentSoftware::Claude);
        a.store(
            &imported,
            &json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r"}}),
        )
        .await;
        let (static_account, static_credential) = setup_token_account();
        a.store(&static_account, &static_credential).await;

        let mut vault = a.vault();
        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, false).await.unwrap();
        log.append(format!("{report:?}"));
        assert_eq!(report.sealed, vec!["work/claude"]);
        assert!(report.skipped.iter().any(|s| s.starts_with("personal/claude: rotating")));

        // Decision Q50, regression: `--include-rotating` with no custodian to
        // hand the login over to (the caller hands over first and lists those
        // in `skip`) used to seal it under the UMK, giving every device a copy
        // of one rotating refresh token. It is refused, and nothing is sealed.
        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, true).await.unwrap();
        log.append(format!("{report:?}"));
        assert!(report.sealed.is_empty(), "{report:?}");
        assert_eq!(report.unchanged, vec!["work/claude"]);
        assert!(
            report.refused.iter().any(|r| r.starts_with("personal/claude: ")
                && r.contains(ROTATING_LOGIN_HAS_NO_CUSTODIAN)),
            "{report:?}"
        );
        let outcome = report
            .outcomes
            .iter()
            .find(|o| o.label == "personal/claude")
            .expect("an outcome for the refused login");
        assert_eq!(outcome.status, OutcomeStatus::Refused);
        assert!(
            vault
                .read_object(&registry_object_id("personal", &AgentSoftware::Claude))
                .unwrap()
                .is_none(),
            "the rotating login was not sealed"
        );

        // Decision Q59, regression: a copy an older `add` / `mint` sealed for
        // every device used to opt the login in, so a later refresh was
        // re-sealed by every plain push. It is refused instead, the old
        // object is left unchanged (and never uploaded, `withheld_from_upload`),
        // and `seal_account` itself refuses to seal the login.
        let old_copy = RegistryVaultPayload::from_account(
            &imported,
            json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r"}}),
            None,
        );
        let id = registry_object_id("personal", &AgentSoftware::Claude);
        vault
            .seal_registry_credential("personal", "claude", &old_copy.to_bytes().unwrap())
            .unwrap();
        a.store(
            &imported,
            &json!({"claudeAiOauth": {"accessToken": "a2", "refreshToken": "r2"}}),
        )
        .await;
        for include_rotating in [false, true] {
            let report =
                reconcile_registry_into_vault(&mut vault, &a.config, None, include_rotating)
                    .await
                    .unwrap();
            log.append(format!("{report:?}"));
            assert!(report.sealed.is_empty(), "{report:?}");
            assert!(
                report.refused.iter().any(|r| r.starts_with("personal/claude: ")
                    && r.contains(SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED)),
                "{report:?}"
            );
            let sealed = open_payload(&mut vault, &id).unwrap().expect("the old copy");
            assert_eq!(
                sealed.credential["claudeAiOauth"]["refreshToken"], "r",
                "the refreshed login was not sealed over the old copy"
            );
        }
        assert!(
            seal_account(&mut vault, &a.config, &imported, None).await.is_err(),
            "seal_account refuses a rotating login"
        );
        let (withheld, locked) = withheld_from_upload(&mut vault).unwrap();
        assert!(!locked);
        assert_eq!(
            withheld,
            vec![id],
            "the old copy is withheld; the setup token is not"
        );
    }

    /// Decisions Q59 and Q60, regression: a sealed copy of a rotating login
    /// (sealed for every device by an older `add`, `mint` or `push`) used to
    /// materialize on every device that pulled it, making each a second
    /// holder of the refresh token. It is refused and no registry entry or
    /// key file is written; a shareable login in the same pull still
    /// materializes. The OpenCode ChatGPT family member (refresh token under
    /// `refresh`, decision Q39) is covered as well.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_pulled_rotating_login_is_never_materialized() {
        let log = TestLog::new("vault_bridge_rotating_pull_refused");
        let (a, b) = two_devices();
        let mut vault_a = a.vault();
        let codex = Account::new("chatgpt".to_string(), AgentSoftware::Codex);
        let opencode = Account::new("oc".to_string(), AgentSoftware::Opencode);
        let mut ids = Vec::new();
        for (account, credential) in [
            (
                &codex,
                json!({"tokens": {"access_token": "a", "refresh_token": "r"}}),
            ),
            (
                &opencode,
                json!({"openai": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}}),
            ),
        ] {
            let old = RegistryVaultPayload::from_account(account, credential, None);
            ids.push(
                vault_a
                    .seal_registry_credential(
                        &account.name,
                        account.agent.cli_arg(),
                        &old.to_bytes().unwrap(),
                    )
                    .unwrap(),
            );
        }
        let (static_account, static_credential) = setup_token_account();
        a.store(&static_account, &static_credential).await;
        let SealOutcome::Sealed(static_id) =
            seal_account(&mut vault_a, &a.config, &static_account, None).await.unwrap()
        else {
            panic!("the setup token is sealed");
        };
        ids.push(static_id.clone());
        for id in &ids {
            transfer(&a, &b, id);
        }

        let mut vault_b = b.vault();
        let report =
            materialize_into_registry(&mut vault_b, &b.config, &ids, &BTreeMap::new(), None)
                .await
                .unwrap();
        log.append(format!("{report:?}"));
        assert_eq!(report.materialized, vec!["work/claude"], "{report:?}");
        for label in ["chatgpt/codex", "oc/opencode"] {
            assert!(
                report.refused.iter().any(|r| r.starts_with(&format!("{label}: "))
                    && r.contains(SINGLE_HOLDER_LOGIN_NOT_DISTRIBUTED)),
                "{label} refused: {report:?}"
            );
            let outcome = report.outcomes.iter().find(|o| o.label == label).expect("an outcome");
            assert_eq!(outcome.status, OutcomeStatus::Refused);
        }
        let registry = b.registry().await;
        assert!(
            registry
                .find_account_by_name_and_agent("chatgpt", &AgentSoftware::Codex)
                .is_none()
                && registry
                    .find_account_by_name_and_agent("oc", &AgentSoftware::Opencode)
                    .is_none(),
            "no rotating login was added to B's registry"
        );
        assert!(
            !credential_file_path(&b.config, "chatgpt", &AgentSoftware::Codex, false)
                .unwrap()
                .exists()
        );
        // Device B's push withholds the installed copies too.
        let (mut withheld, _) = withheld_from_upload(&mut vault_b).unwrap();
        withheld.sort();
        let mut expected = ids[..2].to_vec();
        expected.sort();
        assert_eq!(withheld, expected);
        // A locked vault withholds every agent login (their kind is unknown).
        vault_b.lock();
        let (withheld, locked) = withheld_from_upload(&mut vault_b).unwrap();
        assert!(locked);
        assert_eq!(withheld.len(), 3);
    }

    /// Decision Q50, regression: a tombstone is not an opt-in. A rotating
    /// login stored again under the name of a removed (or handed-over)
    /// account finds the account's tombstone under its object id; taking that
    /// for "already has a vault object" sealed the new login under the UMK
    /// for every device, even on a plain `push`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_tombstone_does_not_opt_a_rotating_login_into_sync() {
        let log = TestLog::new("vault_bridge_rotating_over_tombstone");
        let (a, _b) = two_devices();
        let account = Account::new("personal".to_string(), AgentSoftware::Claude);
        let mut vault = a.vault();
        // The account was removed before this login was stored again.
        seal_deletion_tombstone(
            &mut vault,
            &account,
            account.created - chrono::Duration::seconds(60),
        )
        .unwrap();
        a.store(
            &account,
            &json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": "r"}}),
        )
        .await;
        let id = registry_object_id("personal", &AgentSoftware::Claude);
        let still_a_tombstone =
            |vault: &mut Vault| open_payload(vault, &id).unwrap().is_some_and(|p| p.tombstone);

        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, false).await.unwrap();
        log.append(format!("{report:?}"));
        assert!(report.sealed.is_empty(), "{report:?}");
        assert!(
            report.skipped.iter().any(|s| s.starts_with("personal/claude: rotating")),
            "{report:?}"
        );
        assert!(
            still_a_tombstone(&mut vault),
            "nothing sealed over the tombstone"
        );

        let report =
            reconcile_registry_into_vault(&mut vault, &a.config, None, true).await.unwrap();
        log.append(format!("{report:?}"));
        assert!(report.sealed.is_empty(), "{report:?}");
        assert!(
            report.refused.iter().any(|r| r.starts_with("personal/claude: ")
                && r.contains(ROTATING_LOGIN_HAS_NO_CUSTODIAN)),
            "{report:?}"
        );
        assert!(
            still_a_tombstone(&mut vault),
            "nothing sealed over the tombstone"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn legacy_and_misdirected_objects_are_never_materialized() {
        let _log = TestLog::new("vault_bridge_legacy");
        let (a, b) = two_devices();
        let mut vault_a = a.vault();
        // A legacy raw payload (pre-bridge objects) under a valid account id.
        vault_a
            .seal_registry_credential("legacy", "codex", br#"{"agent":"codex","auth":{}}"#)
            .unwrap();
        // An envelope for `work/claude` planted under another account's id.
        let (account, credential) = setup_token_account();
        let envelope = RegistryVaultPayload::from_account(&account, credential, None);
        vault_a
            .seal_registry_credential("victim", "claude", &envelope.to_bytes().unwrap())
            .unwrap();
        let legacy = registry_object_id("legacy", &AgentSoftware::Codex);
        let victim = registry_object_id("victim", &AgentSoftware::Claude);
        transfer(&a, &b, &legacy);
        transfer(&a, &b, &victim);

        let mut vault_b = b.vault();
        let report = materialize_into_registry(
            &mut vault_b,
            &b.config,
            &[legacy, victim, "svc_figma-pat_figma".to_string()],
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
        assert!(report.materialized.is_empty(), "{report:?}");
        assert_eq!(report.skipped.len(), 2, "{report:?}");
        assert!(b.registry().await.accounts.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sealed_browser_profile_materializes_on_a_second_device() {
        use browser_credentials_migration::CookieWriter;

        let _log = TestLog::new("vault_bridge_browser_profile_round_trip");
        let (a, b) = two_devices();
        let profiles_a = tempfile::tempdir().expect("profiles_a");
        let profiles_b = tempfile::tempdir().expect("profiles_b");

        let profile_dir_a = profiles_a.path().join("work-web");
        let chromium_dir_a = profile_dir_a.join("browsers/chromium/Default");
        std::fs::create_dir_all(&chromium_dir_a).unwrap();
        let metadata = agent_browser_profiles::ProfileMetadata {
            schema_version: 2,
            profile_name: "work-web".to_string(),
            description: Some("Synced browser profile".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["test".to_string()],
            login_expectations: vec![agent_browser_profiles::LoginExpectation {
                origins: vec!["https://claude.ai".to_string()],
                username: None,
            }],
            ..Default::default()
        };
        metadata.write_to(profile_dir_a.join("metadata.json")).unwrap();

        let store_a =
            browser_credentials_migration::chromium::ChromiumCookieStore::new(&chromium_dir_a);
        store_a
            .write_cookies(&[browser_credentials_migration::Cookie {
                domain: ".claude.ai".to_string(),
                name: "sessionKey".to_string(),
                path: "/".to_string(),
                value: browser_credentials_migration::CookieValue::Plaintext(
                    "sk-ant-sid01-test".to_string(),
                ),
                expires: browser_credentials_migration::CookieExpiry::AtUnixSeconds(
                    Utc::now().timestamp() + 86400,
                ),
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: Utc::now().timestamp(),
                last_accessed: Utc::now().timestamp(),
            }])
            .unwrap();

        let mut vault_a = a.vault();
        let reconcile_report =
            reconcile_browser_profiles_into_vault(&mut vault_a, profiles_a.path()).unwrap();
        assert_eq!(reconcile_report.sealed, vec!["work-web/browser-profile"]);

        // Re-reconciling unchanged profile does not re-seal.
        let again = reconcile_browser_profiles_into_vault(&mut vault_a, profiles_a.path()).unwrap();
        assert_eq!(again.unchanged, vec!["work-web/browser-profile"]);

        let id = browser_profile_object_id("work-web");
        transfer(&a, &b, &id);

        let mut vault_b = b.vault();
        let opened = open_browser_profile_payload(&mut vault_b, &id)
            .unwrap()
            .expect("browser profile payload");
        let mat_report =
            materialize_browser_profile_in_dir(profiles_b.path(), &opened, &id).unwrap();
        assert_eq!(mat_report.materialized, vec!["work-web/browser-profile"]);

        let profile_dir_b = profiles_b.path().join("work-web");
        assert!(profile_dir_b.join("metadata.json").is_file());
        let check = agent_browser_profiles_utils::cookie_check::verify_profile_cookies(
            &profile_dir_b,
            &["Claude"],
        );
        assert!(
            check.iter().any(|(svc, status)| svc == "Claude" && status.is_authenticated()),
            "materialized profile must verify as authenticated for Claude: {check:?}"
        );
    }

    /// Only an object id that may hold an agent login is withheld by a push
    /// from a locked vault (decision Q60): a browser profile and a factor are
    /// named by their id and still travel.
    #[test]
    #[serial_test::parallel(env)]
    fn only_ids_that_may_hold_an_agent_login_are_withheld_when_locked() {
        for agent in AgentSoftware::all() {
            assert!(
                may_be_agent_login(&registry_object_id("work", agent)),
                "{agent:?}"
            );
        }
        assert!(!may_be_agent_login(&browser_profile_object_id("work-web")));
        assert!(!may_be_agent_login(
            &crate::credentials::sync_policy::factor_object_id("work", "totp")
        ));
        assert!(!may_be_agent_login("svc_openai_default"));
        assert!(!may_be_agent_login(&ah_vault::handover_object_id(
            "dev", "work", "codex"
        )));
        // `cloud-codex` and `cursor-cli` are not mistaken for `codex` / `cursor`.
        assert!(may_be_agent_login(&registry_object_id(
            "x",
            &AgentSoftware::CloudCodex
        )));
        assert!(!may_be_agent_login("acct_work_browser-codex"));
    }

    /// Decision Q61, regression: a team-shared copy of a rotating login (shared
    /// before `share` refused one) was uploaded by every push, so every member
    /// of the team got the refresh token. It is withheld now; a shared API key
    /// still travels.
    #[test]
    #[serial_test::parallel(env)]
    fn a_shared_rotating_login_is_withheld_from_the_upload() {
        let device = Device::new();
        let mut vault = Vault::open(device.dir());
        vault.create_first_device(PASS, "device-a").expect("create vault");
        let x25519 = vault.identity_x25519_public().expect("x25519");
        vault.create_team("eng", &[("alice".to_string(), x25519)]).expect("team");
        let team_key = vault.unwrap_team_key_as_identity("eng").expect("team key");
        // Fake test values only.
        let rotating = json!({"tokens": {"access_token": "a", "refresh_token": "r"}});
        let key = json!({"OPENAI_API_KEY": "sk-fake-shared-key"});
        let rotating_id = vault
            .seal_shared_credential(
                "eng",
                &team_key,
                "chatgpt",
                "codex",
                &serde_json::to_vec(&rotating).unwrap(),
            )
            .expect("seal the rotating copy");
        let key_id = vault
            .seal_shared_credential(
                "eng",
                &team_key,
                "key",
                "codex",
                &serde_json::to_vec(&key).unwrap(),
            )
            .expect("seal the key");
        let (withheld, locked) = withheld_from_upload(&mut vault).unwrap();
        assert!(!locked);
        assert_eq!(withheld, vec![rotating_id], "the key {key_id} travels");
    }
}
