// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah accounts enable <label> --from-vault [--dry-run]` and its
//! `ah credentials enable` alias (`specs/Account-Onboarding.md` § "Restore
//! from the vault (`enable --from-vault`)", milestone OB11): re-register an
//! account whose sealed account and credential objects are in this device's
//! vault but which no registry lists, without acquiring anything again.
//!
//! The order of the decision, each refusal changing nothing:
//!
//! 1. The vault must be unlocked: `AH_VAULT_PASSPHRASE` (or the other
//!    sources [`vault_unlock::try_unlock_vault`] reads without asking), or
//!    the prompt on a terminal; never a flag, and never a guess. A vault that
//!    stays locked is refused (`2`), `--dry-run` included.
//! 2. The account object the label names must be in the vault (`2`, naming
//!    `ah credentials pull`, the bulk path that fetches the vault's objects
//!    and registers every synced account through the same code). The label
//!    is `<agent>:<name>`, a name or an alias, as for the other verbs; a
//!    name is matched before an alias ([`matching_objects`]).
//! 3. A retired object (and a removed or merged one) is refused (`2`): a
//!    retired account comes back only through a new login.
//! 4. An existing registry entry of the same name whose identity, read from
//!    claims, differs from the object's is refused (`2`); an existing entry
//!    otherwise means there is nothing to restore (`0`, `changed: false`).
//! 5. `--dry-run` prints what would be registered and stops.
//! 6. Otherwise the account is registered by **the registration
//!    `ah credentials pull` runs**
//!    ([`vault_bridge::register_account_object`], then the registry's view
//!    of the vault, [`vault_accounts::refresh_view`]), so the restored entry
//!    is exactly what a pull leaves: the provider (agent), the credential
//!    kind and the credential are read from the sealed object. Its standing
//!    is then written through the library's one write path
//!    ([`set_standing`]: `active`, by `restore`, `restored from vault`),
//!    which appends the audit event; the record is sealed into the account's
//!    vault entry and shared with the hub as the verbs' are.
//!
//! No secret is printed: the reports name the account, the provider, the
//! kind and object ids only.

use ah_credentials::standing::{StandingChange, StandingSource, StandingState, set_standing};
use ah_credentials::vault_account::{AccountIdentity, EntryState, Selector, identity_of};
use ah_credentials::{AccountStatus, CredentialsConfig, RegistryVaultPayload};
use anyhow::Result;

use super::{
    Action, EXIT_REFUSED, EXIT_USAGE, exit_of, fail, report, seal_into_unlocked_vault,
    share_with_hub,
};
use crate::config::ConfigResult;
use crate::credentials::{vault_accounts, vault_bridge, vault_unlock};

/// The `detail` of a restored account's standing (spec § Restore).
pub const RESTORED_DETAIL: &str = "restored from vault";

/// Run `enable <label> --from-vault [--dry-run]`.
pub(super) async fn run_restore(
    cli: &ConfigResult,
    config: &CredentialsConfig,
    label: &str,
    dry_run: bool,
    json: bool,
) -> Result<()> {
    let selector = match Selector::parse(label) {
        Ok(selector) if !selector.is_credential() => selector,
        Ok(_) => {
            return Err(fail(
                json,
                label,
                EXIT_USAGE,
                format!(
                    "`{label}` names a credential; --from-vault restores an account \
                     (`<agent>:<name>` or `<name>`)"
                ),
            ));
        }
        Err(error) => return Err(fail(json, label, EXIT_USAGE, error.to_string())),
    };
    let dir = match config.storage_dir() {
        Ok(dir) => dir,
        Err(error) => {
            return Err(fail(
                json,
                label,
                EXIT_USAGE,
                format!("the credentials directory cannot be resolved: {error}"),
            ));
        }
    };
    let mut vault = ah_vault::Vault::open(&dir);
    if !vault.is_initialized() {
        return Err(fail(
            json,
            label,
            EXIT_REFUSED,
            format!(
                "this device has no vault, so there is no sealed object of `{label}` to restore \
                 (`ah login` or `ah credentials init` creates the vault, and `ah credentials \
                 pull` fetches its accounts); nothing was changed"
            ),
        ));
    }
    // Asked, never guessed: the prompt only on a terminal, else the vault
    // stays locked and the restore is refused.
    let unlocked = match vault_unlock::try_unlock_vault(
        &mut vault,
        None,
        vault_unlock::PromptPolicy::IfTerminal,
    ) {
        Ok(Some(how)) => how,
        Ok(None) => {
            return Err(fail(
                json,
                label,
                EXIT_REFUSED,
                "the vault is locked: --from-vault reads the sealed objects and needs it \
                 unlocked. Set AH_VAULT_PASSPHRASE, or run the command on a terminal to type the \
                 passphrase; nothing was changed"
                    .to_string(),
            ));
        }
        Err(error) => {
            return Err(fail(
                json,
                label,
                EXIT_REFUSED,
                format!("the vault did not unlock ({error:#}); nothing was changed"),
            ));
        }
    };
    let passphrase = unlocked.passphrase().map(str::to_string);
    let outcome = restore_unlocked(
        cli,
        config,
        &mut vault,
        label,
        &selector,
        passphrase.as_deref(),
        dry_run,
        json,
    )
    .await;
    vault.lock();
    outcome
}

/// What a restore registers (or would): the `restore` object of `--json`.
struct Plan {
    object_id: String,
    account_id: String,
    provider: &'static str,
    credential_kind: Option<&'static str>,
    /// `credential` when the object carries a secret this device stores
    /// (a key file is written), `metadata` when the account is listed with
    /// its secrets on other devices (a holder's login).
    entry: &'static str,
    /// The credential objects (`cred_…`) of the account in the vault.
    credential_objects: usize,
}

impl Plan {
    fn of(object: &RegistryVaultPayload, credential_objects: usize) -> Self {
        let name = &object.account.name;
        let agent = object.account.agent;
        let carries_secret =
            !object.tombstone && !object.credential.is_null() && !object.is_rotating();
        Self {
            object_id: vault_bridge::registry_object_id(name, &agent),
            account_id: format!("{}:{name}", agent.cli_arg()),
            provider: agent.cli_arg(),
            credential_kind: object.account.credential_kind.map(|kind| kind.as_str()),
            entry: if carries_secret {
                "credential"
            } else {
                "metadata"
            },
            credential_objects,
        }
    }

    fn json(&self, dry_run: bool, registered: bool) -> serde_json::Value {
        serde_json::json!({
            "object": self.object_id,
            "provider": self.provider,
            "credentialKind": self.credential_kind,
            "entry": self.entry,
            "credentialObjects": self.credential_objects,
            "registered": registered,
            "dryRun": dry_run,
        })
    }

    fn line(&self) -> String {
        format!(
            "from the vault object {} (provider {}, kind {}, {} entry, {} credential object(s))",
            self.object_id,
            self.provider,
            self.credential_kind.unwrap_or("unclassified"),
            self.entry,
            self.credential_objects
        )
    }
}

/// The identity a sealed object states, read from claims: its credential's
/// own claims, else the identity its account entry records from claims.
/// `None` when neither names the provider account (a setup token, an API
/// key).
fn object_identity(object: &RegistryVaultPayload) -> Option<AccountIdentity> {
    let from_secret = identity_of(object.account.agent, &object.credential);
    if from_secret.is_known() {
        return Some(from_secret);
    }
    object
        .entry
        .as_ref()
        .and_then(|entry| entry.identity.clone())
        .filter(|identity| identity.is_known())
}

/// The identity of the registry entry `account`, read from claims: its
/// key file's own claims, else the identity this device's view of the vault
/// recorded for it. `None` when neither is known.
async fn registered_identity(
    config: &CredentialsConfig,
    account: &ah_credentials::Account,
    passphrase: Option<&str>,
) -> Option<AccountIdentity> {
    if let Ok(payload) =
        ah_credentials::storage::read_account_credentials(config, account, passphrase).await
    {
        let identity = identity_of(account.agent, &payload);
        if identity.is_known() {
            return Some(identity);
        }
    }
    account
        .vault
        .as_ref()
        .and_then(|view| view.identity.clone())
        .filter(|identity| identity.is_known())
}

/// The account objects of `objects` that `selector` names, as the verbs'
/// `<label>` names a registry entry (`<agent>:<name>`, a name or an alias):
/// the objects of that name, else, when no object has it, those that carry
/// it as an alias. A name is preferred so that an alias one object took
/// from another account's name cannot make that account ambiguous.
fn matching_objects<'a>(
    objects: &'a [RegistryVaultPayload],
    selector: &Selector,
) -> Vec<&'a RegistryVaultPayload> {
    let of_agent = |object: &&RegistryVaultPayload| {
        selector.agent.is_none_or(|agent| agent == object.account.agent)
    };
    let by_name: Vec<&RegistryVaultPayload> = objects
        .iter()
        .filter(of_agent)
        .filter(|object| object.account.name == selector.account)
        .collect();
    if !by_name.is_empty() {
        return by_name;
    }
    objects
        .iter()
        .filter(of_agent)
        .filter(|object| object.account.aliases.contains(&selector.account))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn restore_unlocked(
    cli: &ConfigResult,
    config: &CredentialsConfig,
    vault: &mut ah_vault::Vault,
    label: &str,
    selector: &Selector,
    passphrase: Option<&str>,
    dry_run: bool,
    json: bool,
) -> Result<()> {
    let snapshot = match vault_accounts::read_snapshot(vault) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return Err(fail(
                json,
                label,
                EXIT_REFUSED,
                format!("the vault's objects cannot be read ({error:#}); nothing was changed"),
            ));
        }
    };
    let candidates = matching_objects(&snapshot.accounts, selector);
    let object = match candidates.as_slice() {
        [object] => (*object).clone(),
        [] => {
            return Err(fail(
                json,
                label,
                EXIT_REFUSED,
                format!(
                    "this device's vault holds no account object of `{label}`; nothing was \
                     changed. If another device sealed it, `ah credentials pull` fetches the \
                     vault's objects and registers every synced account"
                ),
            ));
        }
        several => {
            let agents = several
                .iter()
                .map(|object| object.account.agent.cli_arg())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(fail(
                json,
                label,
                EXIT_USAGE,
                format!(
                    "`{label}` names {} accounts in the vault ({agents}); name the agent \
                     (`<agent>:<name>`)",
                    several.len()
                ),
            ));
        }
    };
    let plan = Plan::of(&object, snapshot.credentials_of(&object).len());
    let account_id = plan.account_id.clone();
    let name = object.account.name.clone();
    let agent = object.account.agent;

    // A retired account comes back only through a new login; a removed one
    // (an operator's removal, or an account merged into another) is gone.
    let state = object.lifecycle_state();
    if state == EntryState::Retired || object.account.status == AccountStatus::Retired {
        return Err(fail(
            json,
            &account_id,
            EXIT_REFUSED,
            format!(
                "the vault records {account_id} as retired; a retired account comes back only \
                 through a new login under its name, not from the vault; nothing was changed"
            ),
        ));
    }
    if state == EntryState::Removed {
        let why = match object.entry.as_ref().and_then(|entry| entry.merged_into.as_deref()) {
            Some(target) => format!("it was merged into {}:{target}", agent.cli_arg()),
            None => "it was removed".to_string(),
        };
        return Err(fail(
            json,
            &account_id,
            EXIT_REFUSED,
            format!(
                "the vault records {account_id} as removed ({why}); there is nothing to restore; \
                 nothing was changed"
            ),
        ));
    }

    let registry = match ah_credentials::storage::load_registry(config).await {
        Ok(registry) => registry,
        Err(error) => {
            return Err(fail(
                json,
                &account_id,
                EXIT_USAGE,
                format!("the account registry cannot be read: {error}"),
            ));
        }
    };
    if let Some(existing) = registry.find_account_by_name_and_agent(&name, &agent) {
        let sealed = object_identity(&object);
        let local = registered_identity(config, existing, passphrase).await;
        if let (Some(sealed), Some(local)) = (&sealed, &local) {
            if sealed.conflicts_with(local) {
                return Err(fail(
                    json,
                    &account_id,
                    EXIT_REFUSED,
                    format!(
                        "the registry already lists {account_id} as a different provider \
                         account than the vault's object (their identities, read from the \
                         credentials' claims, differ); the restore would replace one account \
                         with another. Remove or rename the registry's entry first; nothing \
                         was changed"
                    ),
                ));
            }
        }
        // Listed already: nothing to restore (spec § Restore, idempotent).
        let current = ah_credentials::standing::standing_of(existing);
        let write = ah_credentials::standing::StandingWrite {
            account_id: account_id.clone(),
            previous: current.clone(),
            current,
            changed: false,
            audit_error: None,
        };
        let action = Action {
            verb: "restore",
            done: "Restored",
            restore: Some((
                plan.json(dry_run, false),
                format!(
                    "already in the registry; nothing to restore (`ah accounts enable {account_id}` \
                     changes its standing)"
                ),
            )),
        };
        report(
            &action,
            &write,
            &super::VaultOutcome::Unchanged,
            &super::HubOutcome::NotContacted,
            chrono::Utc::now().timestamp_millis(),
            json,
        );
        return Ok(());
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let restored = ah_credentials::AccountStanding {
        state: StandingState::Active,
        detail: RESTORED_DETAIL.to_string(),
        since_ms: now_ms,
        source: Some(StandingSource::Restore),
        actor: String::new(),
    };
    if dry_run {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "account": account_id,
                    "action": "restore",
                    "changed": false,
                    "standing": ah_credentials::standing::standing_json(&restored),
                    "previous": serde_json::Value::Null,
                    "vault": "unchanged",
                    "hub": "not_contacted",
                    "restore": plan.json(true, false),
                })
            );
        } else {
            println!(
                "Would restore {account_id} {}, as {}; nothing was changed (--dry-run)",
                plan.line(),
                ah_credentials::standing::describe_standing(&restored, now_ms)
            );
        }
        return Ok(());
    }

    // The registration `ah credentials pull` runs, for this one object.
    let registration = match vault_bridge::register_account_object(
        vault,
        config,
        &plan.object_id,
        None,
        passphrase,
    )
    .await
    {
        Ok(registration) => registration,
        Err(error) => {
            return Err(fail(
                json,
                &account_id,
                EXIT_REFUSED,
                format!("{account_id} could not be registered: {error:#}"),
            ));
        }
    };
    if let Err(error) = vault_accounts::refresh_view(vault, config).await {
        return Err(fail(
            json,
            &account_id,
            EXIT_REFUSED,
            format!("{account_id}: the registry's view of the vault was not written: {error:#}"),
        ));
    }
    let listed = ah_credentials::storage::load_registry(config)
        .await
        .ok()
        .is_some_and(|registry| registry.find_account_by_name_and_agent(&name, &agent).is_some());
    if !listed {
        let mut reasons: Vec<String> = registration.skipped.clone();
        reasons.extend(registration.refused.iter().cloned());
        if reasons.is_empty() {
            reasons.push("the vault's object registers no entry on this device".to_string());
        }
        return Err(fail(
            json,
            &account_id,
            EXIT_REFUSED,
            format!(
                "{account_id} was not registered: {}; its standing was not written",
                reasons.join("; ")
            ),
        ));
    }
    for warning in &registration.warnings {
        eprintln!("warning: {warning}");
    }

    let written = set_standing(
        config,
        &name,
        agent,
        StandingChange {
            state: StandingState::Active,
            detail: RESTORED_DETAIL.to_string(),
            source: StandingSource::Restore,
            // The record's actor is the operator's only (spec § The standing
            // record); a restore's is empty.
            actor: String::new(),
        },
        now_ms,
    )
    .await;
    let write = match written {
        Ok(write) => write,
        Err(error) => {
            return Err(fail(
                json,
                &account_id,
                EXIT_REFUSED,
                format!(
                    "{account_id} is registered, but its standing was not written ({error}); run \
                     `ah accounts enable {account_id}`"
                ),
            ));
        }
    };
    if let Some(error) = &write.audit_error {
        eprintln!("warning: the change is applied, but its audit event was not recorded: {error}");
    }
    let (vault_outcome, hub) = if write.changed {
        (
            seal_into_unlocked_vault(vault, config, &account_id).await,
            share_with_hub(cli, config).await,
        )
    } else {
        (
            super::VaultOutcome::Unchanged,
            super::HubOutcome::NotContacted,
        )
    };
    let action = Action {
        verb: "restore",
        done: "Restored",
        restore: Some((
            plan.json(false, true),
            format!("registered {}", plan.line()),
        )),
    };
    report(&action, &write, &vault_outcome, &hub, now_ms, json);
    exit_of(&account_id, hub)
}
