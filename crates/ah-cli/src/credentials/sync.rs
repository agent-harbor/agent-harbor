// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials sync [--push|--pull|--status|--dry-run]` (milestone M4).
//!
//! Wires the [`ah_vault_sync_client`] sync protocol client into the existing
//! `ah credentials` group. It:
//!
//! 1. resolves the platform server the same way `ah login` does;
//! 2. loads the bearer token `ah login` stored in the
//!    [`SessionStore`](crate::login::session::SessionStore) for that server;
//! 3. opens the local [`ah_vault::Vault`] (unlocking it when a pull/verify needs
//!    plaintext), and runs the requested push/pull/status/dry-run pass;
//! 4. bridges the credential registry: a push first seals registry accounts
//!    that have no up-to-date object, and a pull writes the pulled accounts back
//!    into the registry (see [`crate::credentials::vault_bridge`]).
//!
//! The vault stays a pure blind-relay client: it only moves opaque ciphertext
//! and decrypts locally under the unlocked UMK, so the platform never sees
//! plaintext.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use ah_credentials::CredentialsConfig;
use ah_vault::Vault;
use ah_vault_sync_client::{SyncDirection, SyncReport, VaultSyncClient, VaultSyncTransport};
use anyhow::{Context, Result};
use serde_json::json;

use crate::config::ConfigResult;
use std::collections::{BTreeMap, BTreeSet};

use crate::credentials::adoption;
use crate::credentials::custodian_sync;
use crate::credentials::custody;
use crate::credentials::sync_policy;
use crate::credentials::vault_accounts;
use crate::credentials::vault_bridge;
use crate::credentials::vault_unlock;
use crate::login::session::SessionStore;

/// Parsed `ah credentials sync` arguments.
#[derive(Debug, Clone)]
pub struct SyncArgs {
    /// Upload local objects only.
    pub push: bool,
    /// Download remote objects only.
    pub pull: bool,
    /// Report versions without changing anything.
    pub status: bool,
    /// Preview the actions without changing anything.
    pub dry_run: bool,
    /// Platform server override.
    pub server: Option<String>,
    /// Vault passphrase (for pull/verify).
    pub passphrase: Option<String>,
    /// Emit JSON.
    pub json: bool,
    /// Hand rotating OAuth credentials over to the LLM proxy host; without
    /// one they are refused (decisions Q50, Q59).
    pub include_rotating: bool,
    /// `--account <ACCOUNT>`: limit the push direction to these registry
    /// accounts (`<agent>:<name>` or `<name>`; empty: every account).
    pub accounts: Vec<String>,
}

impl SyncArgs {
    /// Map the direction flags to a [`SyncDirection`] (default: both).
    fn direction(&self) -> SyncDirection {
        if self.push {
            SyncDirection::Push
        } else if self.pull {
            SyncDirection::Pull
        } else {
            SyncDirection::Both
        }
    }
}

/// Execute `ah credentials sync`. On the custodian (the store `serve-remote`
/// serves) each run that changes something is recorded in the store, as the
/// unattended sync's health (decision Q75, [`custodian_sync::record_run`]).
pub async fn run_sync_command(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    args: SyncArgs,
) -> Result<()> {
    let recorded =
        custodian_sync::is_custodian(credentials_config) && !args.status && !args.dry_run;
    let started_at = chrono::Utc::now();
    let result = run_sync(config, credentials_config, args).await;
    if recorded {
        custodian_sync::record_run(credentials_config, started_at, &result).await;
    }
    result.map(|_| ())
}

async fn run_sync(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    args: SyncArgs,
) -> Result<custodian_sync::SyncRunOutcome> {
    let credentials_dir = credentials_config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;

    // The vault must exist locally (i.e. the user has logged in / enrolled).
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "no vault on this device (run `ah login` first); credential sync requires an enrolled vault"
        );
    }

    let (server, transport) = sync_transport(args.server.as_deref(), config, &credentials_dir)?;
    let client = with_entry_merger(VaultSyncClient::new(transport), credentials_config);

    // `--account`: the registry accounts the push direction looks at, and the
    // vault objects it uploads (theirs only). Resolved before any preview, so
    // `--status` / `--dry-run` show what the limited push would upload, and a
    // name that matches no account fails before anything changes.
    let selection = adoption::AccountSelection::parse(&args.accounts)?;
    let previews_push =
        args.status || matches!(args.direction(), SyncDirection::Push | SyncDirection::Both);
    let upload_only: Option<BTreeSet<String>> = if previews_push && !selection.is_all() {
        let registry = ah_credentials::storage::load_registry(credentials_config)
            .await
            .context("load the credential registry")?;
        selection.ensure_all_match(&registry.accounts)?;
        Some(selection.object_ids(&registry.accounts))
    } else {
        None
    };

    // --status: read-only report against the current local/remote versions.
    if args.status {
        let mut report = client.dry_run(&vault, SyncDirection::Both).await?;
        let withheld = preview_withheld(
            &mut vault,
            credentials_config,
            args.passphrase.clone(),
            &mut report,
            true,
            upload_only.as_ref(),
        )
        .await?;
        print_report(&report, None, &[], &withheld, &server, args.json, "status")?;
        return Ok(custodian_sync::SyncRunOutcome::default());
    }

    // --dry-run: preview the actions in the requested direction.
    if args.dry_run {
        let mut report = client.dry_run(&vault, args.direction()).await?;
        let withheld = preview_withheld(
            &mut vault,
            credentials_config,
            args.passphrase.clone(),
            &mut report,
            matches!(args.direction(), SyncDirection::Push | SyncDirection::Both),
            upload_only.as_ref(),
        )
        .await?;
        print_report(&report, None, &[], &withheld, &server, args.json, "dry-run")?;
        return Ok(custodian_sync::SyncRunOutcome::default());
    }

    // A real sync needs an unlocked vault on both sides of the registry bridge:
    // a push first reconciles the credential registry into the vault (sealing
    // anything minted/refreshed since the last seal — that needs the UMK), and a
    // pull decrypts/verifies installed objects and materializes them back into
    // the registry. A pull cannot proceed without plaintext; a push can still
    // upload already-sealed objects, so there an unavailable passphrase only
    // skips the reconcile (with a warning) instead of failing.
    let direction = args.direction();
    let pulls = matches!(direction, SyncDirection::Pull | SyncDirection::Both);
    let pushes = matches!(direction, SyncDirection::Push | SyncDirection::Both);
    // Either path may unlock through the enrolled OS keystore; then there is no
    // passphrase in hand, and registry entries encrypted at rest are skipped
    // with a warning by the bridge (as when no passphrase is available).
    let unlocked = if pulls {
        Some(
            vault_unlock::unlock_vault(&mut vault, args.passphrase.clone())
                .context("the vault must be unlocked to pull + verify objects")?,
        )
    } else {
        vault_unlock::try_unlock_vault(
            &mut vault,
            args.passphrase.clone(),
            vault_unlock::PromptPolicy::IfTerminal,
        )
        .context("unlock vault for sync")?
    };
    let passphrase = unlocked.as_ref().and_then(|how| how.passphrase().map(str::to_string));

    let mut bridge = vault_bridge::BridgeReport::default();
    // A handover or an intake interrupted on this device is recovered first
    // (decision Q72's crash table, per credential).
    let mut recovered = vault_bridge::BridgeReport::default();
    if vault.is_unlocked() {
        let recovery = custody::recover_journals(&mut vault, credentials_config, Some(&client))
            .await
            .context("recover an interrupted handover")?;
        recovered.warnings = recovery.lines;
        recovered.uploaded = recovery.uploaded;
    }
    // Managed browser profiles this push could not seal. They are reported with
    // the rest of the bridge report, and make the command fail once the objects
    // that could be sealed have been uploaded.
    let mut skipped_profiles: Vec<String> = Vec::new();
    // Same for the enrolled hard factors the factor store could not be read for.
    let mut skipped_factors: Vec<String> = Vec::new();
    let mut adopted = adoption::AdoptionPass::default();
    if pushes {
        if vault.is_unlocked() {
            // On the LLM proxy's own store, `--include-rotating` adopts the
            // rotating logins already stored here (decision Q80).
            let mut skip = BTreeMap::new();
            if args.include_rotating {
                if let Some(device) =
                    ah_credentials::proxy_store::proxy_store_device(credentials_config)
                {
                    adopted = adoption::adopt_on_custodian(
                        config,
                        credentials_config,
                        &mut vault,
                        &client,
                        args.server.as_deref(),
                        &selection,
                        &device,
                    )
                    .await?;
                    skip.extend(adopted.skip.clone());
                }
            }
            let (handover_skip, handed_over, handover_uploaded) = hand_over_held_logins(
                config,
                credentials_config,
                &mut vault,
                &client,
                &args,
                &selection,
                &adopted.skip,
                passphrase.as_deref(),
            )
            .await?;
            for (key, reason) in handover_skip {
                skip.entry(key).or_insert(reason);
            }
            bridge = vault_bridge::reconcile_registry_into_vault_selected(
                &mut vault,
                credentials_config,
                passphrase.as_deref(),
                args.include_rotating,
                &skip,
                &|account| selection.selects(account),
            )
            .await
            .context("seal registry credentials into the vault before pushing")?;
            bridge.sealed.extend(handed_over);
            bridge.uploaded.extend(handover_uploaded);
            // The vault is the account registry (VAR-AREQ1): every credential
            // this device holds gets its entries, never its secret when it is
            // a single-holder login.
            let published = vault_accounts::publish(
                &mut vault,
                credentials_config,
                passphrase.as_deref(),
                &|account| {
                    selection.selects(account) && !skip.contains_key(&custody::key_of(account))
                },
                vault_accounts::PublishOptions {
                    relay: Some(&client),
                    // `--account` names the logins to claim explicitly (Q69).
                    explicit_claims: !selection.is_all(),
                    minted_by: None,
                },
            )
            .await
            .context("record this device's credentials in the vault")?;
            bridge.merge(published);
        } else {
            bridge.warnings.push(
                "vault is locked, so credentials added or refreshed since they were last sealed \
                 were not sealed; pass --passphrase or set AH_VAULT_PASSPHRASE to include them"
                    .to_string(),
            );
        }
    }
    // Browser profiles and factors are not accounts: a push limited by
    // `--account` leaves them alone.
    if pushes && vault.is_unlocked() && selection.is_all() {
        {
            let bp_report = agent_browser_profiles::resolve_base_dir()
                .map_err(|e| {
                    format!("browser profiles: cannot resolve the profiles directory: {e}")
                })
                .and_then(|profiles_dir| {
                    vault_bridge::reconcile_browser_profiles_into_vault(&mut vault, &profiles_dir)
                        .map_err(|e| format!("browser profiles: {e:#}"))
                });
            match bp_report {
                Ok(bp_report) => {
                    skipped_profiles.extend(bp_report.skipped.iter().cloned());
                    bridge.merge(bp_report);
                }
                Err(reason) => {
                    skipped_profiles.push(reason.clone());
                    bridge.skipped.push(reason);
                }
            }
            // Enrolled hard factors sync by default (they are what lets another
            // executor renew the soft credential unattended). A factor-store
            // failure is unexpected, so it fails the push like a skipped profile.
            match sync_policy::reconcile_factors_into_vault(
                &mut vault,
                credentials_config,
                passphrase.as_deref(),
            )
            .await
            {
                Ok(factor_report) => bridge.merge(factor_report),
                Err(e) => {
                    let reason = format!("hard factors: {e:#}");
                    skipped_factors.push(reason.clone());
                    bridge.skipped.push(reason);
                }
            }
        }
    }

    // What every personal agent-login object decrypted to before this pass —
    // lets materialization tell an untouched local entry from a locally changed
    // one. Taken after the reconcile, so the snapshot is the state being synced.
    let previous = if pulls && vault.is_unlocked() {
        vault_bridge::snapshot_registry_objects(&mut vault)?
    } else {
        Default::default()
    };

    let (report, withheld) = {
        bridge.merge(recovered);
        sync_pass(
            &client,
            &mut vault,
            direction,
            upload_only.as_ref(),
            &bridge.uploaded,
        )
        .await?
    };
    if withheld.locked && !withheld.ids.is_empty() {
        bridge.warnings.push(
            "vault is locked, so no agent login was uploaded (whether one is a rotating login, \
             which is never uploaded, is known only once its object is opened); pass \
             --passphrase or set AH_VAULT_PASSPHRASE to upload the others"
                .to_string(),
        );
    }
    // Each login adopted by this push is refreshed once, after the upload
    // replaced its sealed copy on the relay (decision Q80).
    let verification = if vault.is_unlocked() {
        adoption::verify_adopted(credentials_config, &mut adopted).await
    } else {
        Ok(())
    };

    // Service credentials (static keys) are sealed when they are added and are
    // read from the vault at launch, so the registry bridge never sees them;
    // record what the pass did with each so the report accounts for them too.
    for id in report.pushed.iter().filter(|id| id.starts_with("svc_")) {
        bridge.note(
            id.clone(),
            "static-key",
            sync_policy::OutcomeStatus::Synced,
            None,
        );
    }
    for id in report.pulled.iter().filter(|id| id.starts_with("svc_")) {
        bridge.note(
            id.clone(),
            "static-key",
            sync_policy::OutcomeStatus::Materialized,
            Some("held in the vault; read at launch".to_string()),
        );
    }

    if pulls && vault.is_unlocked() {
        let applied = apply_pulled_objects(
            &client,
            credentials_config,
            &mut vault,
            &report,
            &previous,
            passphrase.as_deref(),
        )
        .await?;
        bridge.merge(applied.bridge);
        if let Some(error) = applied.failure {
            vault.lock();
            print_report(
                &report,
                Some(&bridge),
                &adopted.outcomes,
                &withheld,
                &server,
                args.json,
                "sync",
            )?;
            return Err(error);
        }
        // On the proxy's store, a Google login pulled without its OAuth
        // client (pushed by a device that did not record it) gets the one of
        // the agent installed here, so the proxy can refresh it (Q51).
        crate::credentials::commands::record_missing_google_oauth_clients(
            credentials_config,
            passphrase.as_deref(),
        )
        .await;
    } else if vault.is_unlocked() {
        // A push alone: this device's own view follows what it published.
        let view = vault_accounts::refresh_view(&mut vault, credentials_config)
            .await
            .context("list the vault's accounts in the registry")?;
        bridge.listed.extend(view.listed);
    }
    vault.lock();
    // The custodian's sync also leaves the merged limits and load of its
    // accounts for the proxy, which never opens the vault (decision Q86).
    // A sync server that cannot be reached does not fail the vault's sync:
    // the view keeps its last `written_at`, and the proxy sees it age.
    let mut outcome = custodian_sync::SyncRunOutcome {
        unlocked_with: unlocked.as_ref().map(vault_unlock::UnlockedHow::source),
        limit_view: None,
    };
    if pulls && custodian_sync::is_custodian(credentials_config) {
        outcome.limit_view = Some(
            match custodian_sync::write_view(config, credentials_config).await {
                Ok(state) => state.to_string(),
                Err(error) => {
                    bridge.warnings.push(format!(
                        "the limit view for the LLM proxy was not updated: {error:#}"
                    ));
                    "sync_server_unreachable".to_string()
                }
            },
        );
    }
    // Every sync is a contact with the hub for the account standing records
    // (`specs/Account-Onboarding.md` § Synchronised): a record set while the
    // hub was unreachable is shared now. An unreachable hub does not fail the
    // vault's sync; the records stay applied here and are sent again.
    match crate::credentials::standing_hub::share(config, credentials_config).await {
        Ok(None | Some(ah_credentials::standing::Sharing::Shared { .. })) => {}
        Ok(Some(ah_credentials::standing::Sharing::NotYetShared { reason })) => {
            bridge.warnings.push(format!(
                "the account standings are applied on this device but not yet shared with the \
                 hub: {reason}"
            ));
        }
        Err(error) => bridge.warnings.push(format!(
            "the account standings were not shared with the hub: {error:#}"
        )),
    }

    print_report(
        &report,
        Some(&bridge),
        &adopted.outcomes,
        &withheld,
        &server,
        args.json,
        "sync",
    )?;
    ensure_no_skipped_profiles(&skipped_profiles)?;
    verification?;
    if !skipped_factors.is_empty() {
        anyhow::bail!(
            "hard factors were not pushed:\n  {}",
            skipped_factors.join("\n  ")
        );
    }
    Ok(outcome)
}

/// The push side of single-holder custody (`specs/Remote-LLM-Proxy-Held-Login-Custody.md`
/// § How a login reaches the proxy host, § Sync of held logins), run before
/// the registry is sealed:
///
/// - only when this device has a Codex or Grok login that could be sealed is
///   the server's proxy registration read;
/// - a live copy of an account the proxy holds (within this vault) fails the
///   push with `credential_held_by_llm_proxy` before anything changes;
/// - when the registration names a proxy store of this vault on another
///   device, each Codex ChatGPT / Grok OIDC login that would be sealed is
///   handed over to it instead (sealed to that device, tombstone, copies
///   retired);
/// - when the registration cannot be read, those logins are not sealed.
///
/// Returns the accounts the reconcile must skip (with the reason) and the
/// labels handed over.
#[allow(clippy::too_many_arguments)]
async fn hand_over_held_logins(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    client: &VaultSyncClient,
    args: &SyncArgs,
    selection: &adoption::AccountSelection,
    adoption_skip: &BTreeMap<(String, String), String>,
    passphrase: Option<&str>,
) -> Result<(
    BTreeMap<(String, String), String>,
    Vec<String>,
    BTreeMap<String, u64>,
)> {
    let mut skip = BTreeMap::new();
    let mut registry = ah_credentials::storage::load_registry(credentials_config)
        .await
        .context("load the credential registry")?;
    registry.accounts.retain(|account| selection.selects(account));
    let this_device = ah_credentials::held::this_host_device_id(credentials_config);
    let mut candidates = Vec::new();
    for account in &registry.accounts {
        if !custody::holdable_agent(account.agent)
            || account.status == ah_credentials::AccountStatus::Retired
            || (account.holder.is_some()
                && !ah_credentials::held::is_held_by(account, this_device.as_deref()))
        {
            continue;
        }
        let holdable = ah_credentials::storage::read_account_credentials(
            credentials_config,
            account,
            passphrase,
        )
        .await
        .is_ok_and(|payload| custody::holdable_login(account.agent, &payload));
        if holdable {
            candidates.push(account.clone());
        }
    }
    if candidates.is_empty() {
        return Ok((skip, Vec::new(), BTreeMap::new()));
    }
    let registration = match custody::read_registration(args.server.as_deref(), config).await {
        Ok(Some(registration)) => registration,
        Ok(None) => return Ok((skip, Vec::new(), BTreeMap::new())),
        Err(error) => {
            for account in &candidates {
                if account.holder.is_none() {
                    skip.insert(
                        custody::key_of(account),
                        format!(
                            "rotating login not sealed: cannot read the LLM proxy registration \
                             to check who holds it ({error:#})"
                        ),
                    );
                }
            }
            return Ok((skip, Vec::new(), BTreeMap::new()));
        }
    };
    let roster = vault.read_devices().context("read the vault device roster")?;
    let view = custody::ProxyCustody::from_registration(
        &registration,
        ah_credentials::proxy_store::vault_fingerprint(credentials_config).as_deref(),
        this_device.as_deref(),
        |device| roster.contains(device),
    );
    // What the vault records of each login's account (Q76 per credential,
    // VAR-AREQ2): a copy of a credential another device holds is retired by
    // this push's publish, and this device's own credential of an account
    // the proxy also holds stays here; neither is a copy to refuse the push
    // for, and neither is handed over.
    let snapshot = vault_accounts::read_snapshot(vault)?;
    let mut verdicts: BTreeMap<(String, String), vault_accounts::LoginVerdict> = BTreeMap::new();
    if let Some(device) = this_device.as_deref() {
        for account in &candidates {
            if let Ok(payload) = ah_credentials::storage::read_account_credentials(
                credentials_config,
                account,
                passphrase,
            )
            .await
            {
                verdicts.insert(
                    custody::key_of(account),
                    vault_accounts::login_verdict(
                        &snapshot,
                        account,
                        &payload,
                        device,
                        view.handover_target.as_deref(),
                    ),
                );
            }
        }
    }
    let decided_by_the_vault = |account: &ah_credentials::Account| {
        matches!(
            verdicts.get(&custody::key_of(account)),
            Some(
                vault_accounts::LoginVerdict::CopyOf { .. }
                    | vault_accounts::LoginVerdict::Own { .. }
            )
        )
    };
    // An account the adoption pass refused (on the proxy store) is reported
    // there and never sealed or uploaded; it does not fail the push.
    let unreported: Vec<ah_credentials::Account> = registry
        .accounts
        .iter()
        .filter(|account| !adoption_skip.contains_key(&custody::key_of(account)))
        .filter(|account| !decided_by_the_vault(account))
        .cloned()
        .collect();
    custody::refuse_held_copies(&unreported, &view)?;
    let Some(target) = view.handover_target.clone() else {
        return Ok((skip, Vec::new(), BTreeMap::new()));
    };
    // A copy is never handed over; this device's own credential is not
    // handed over to a custodian that holds a credential of the account
    // already (each device keeps its own token family, VAR-AREQ2).
    let candidates: Vec<ah_credentials::Account> = candidates
        .into_iter()
        .filter(|account| match verdicts.get(&custody::key_of(account)) {
            Some(vault_accounts::LoginVerdict::CopyOf { .. }) => false,
            Some(vault_accounts::LoginVerdict::Own { target_holds: true }) => {
                if args.include_rotating {
                    tracing::warn!(
                        account = %custody::key_of(account).0,
                        "not handed over: the LLM proxy host holds a credential of the account \
                         already, and this release keeps one credential of an account per device"
                    );
                    eprintln!(
                        "  note: {}: not handed over to the LLM proxy host, which holds a \
                         credential of this account already (one credential of an account per \
                         device in this release); this device keeps its own",
                        vault_bridge::account_label(&account.name, &account.agent)
                    );
                }
                false
            }
            _ => true,
        })
        .collect();
    let opted_in: BTreeSet<(String, String)> = candidates
        .iter()
        .filter(|account| vault_bridge::has_sealed_copy(vault, &account.name, &account.agent))
        .map(custody::key_of)
        .collect();
    let (plan, skipped) = custody::plan_handovers(
        credentials_config,
        &candidates,
        this_device.as_deref(),
        args.include_rotating,
        |account| opted_in.contains(&custody::key_of(account)),
        passphrase,
    )
    .await?;
    skip.extend(skipped);
    for item in &plan {
        skip.insert(
            item.key(),
            format!("handed over to the LLM proxy host (device {target})"),
        );
    }
    let (handed_over, uploaded) =
        custody::execute_handovers(vault, credentials_config, plan, &target, Some(client)).await?;
    let handed_over = handed_over
        .into_iter()
        .map(|label| format!("{label} (handover to device {target})"))
        .collect();
    Ok((skip, handed_over, uploaded))
}

/// The local objects a [`sync_pass`] did not upload, or a `--dry-run` /
/// `--status` preview would not
/// ([`vault_bridge::withheld_from_upload`]).
#[derive(Default)]
pub struct Withheld {
    /// Their ids.
    pub ids: Vec<String>,
    /// Whether the vault was locked, so every object that may be an agent
    /// login was withheld without its kind being read: the report then says
    /// so instead of calling them rotating logins.
    pub locked: bool,
}

/// One sync pass in `direction`, as [`VaultSyncClient::sync_once`], except
/// that the push never uploads a sealed copy of a single-holder (rotating)
/// login, whoever sealed it and whatever the store, the LLM proxy's own
/// included (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held
/// logins, decisions Q59 and Q60). Such a login moves only as a handover
/// object sealed to the custodian, which is uploaded like any other object.
/// The pull is unchanged: what it installs is materialized (or refused) by
/// [`vault_bridge::materialize_into_registry`].
/// `only` (`push --account`) limits the upload to the objects of those
/// account object ids ([`adoption::AccountSelection::selects_object`]).
pub async fn sync_pass(
    client: &VaultSyncClient,
    vault: &mut Vault,
    direction: SyncDirection,
    only: Option<&BTreeSet<String>>,
    already_uploaded: &BTreeMap<String, u64>,
) -> Result<(SyncReport, Withheld)> {
    let mut report = SyncReport::default();
    let mut withheld = Withheld::default();
    if matches!(direction, SyncDirection::Push | SyncDirection::Both) {
        let (ids, locked) = vault_bridge::withheld_from_upload(vault)?;
        let to_push: Vec<String> = vault
            .read_sync_state()?
            .objects
            .keys()
            .filter(|id| !ids.contains(id))
            .filter(|id| {
                only.is_none_or(|only| adoption::AccountSelection::selects_object(only, id))
            })
            .cloned()
            .collect();
        // What this pass already uploaded at once (a claim, a handover) is
        // reported as pushed, and put again only when it changed since.
        let state = vault.read_sync_state()?;
        let (done, to_push): (Vec<String>, Vec<String>) = to_push.into_iter().partition(|id| {
            already_uploaded.get(id).is_some_and(|version| {
                state.objects.get(id).is_some_and(|object| object.version == *version)
            })
        });
        report.pushed.extend(done);
        let to_push = without_stored_handovers(client, vault, to_push).await?;
        client.push_objects(vault, &to_push, &mut report).await?;
        let ids = ids
            .into_iter()
            .filter(|id| {
                only.is_none_or(|only| adoption::AccountSelection::selects_object(only, id))
            })
            .collect();
        withheld = Withheld { ids, locked };
    }
    if matches!(direction, SyncDirection::Pull | SyncDirection::Both) {
        client.pull(vault, &mut report).await?;
    }
    Ok((report, withheld))
}

/// `ids` without the handover objects the relay already stores at this
/// device's version. A handover object is sealed to its target device, not
/// under the UMK alone: putting it again would meet the relay's version and
/// open it to resolve the conflict, which only its target can (the open
/// fails). Such an object was pulled, or uploaded by an earlier run that was
/// interrupted before it finished (Q72's crash table); only a handover
/// written here and not stored yet, or a tombstone over one, is uploaded.
pub(crate) async fn without_stored_handovers(
    client: &VaultSyncClient,
    vault: &mut Vault,
    ids: Vec<String>,
) -> Result<Vec<String>> {
    if !ids.iter().any(|id| ah_vault::handover_target(id).is_some()) {
        return Ok(ids);
    }
    let relay: BTreeMap<String, i64> = client
        .transport()
        .list_objects()
        .await?
        .objects
        .into_iter()
        .map(|object| (object.object_id, object.version))
        .collect();
    let state = vault.read_sync_state()?;
    Ok(ids
        .into_iter()
        .filter(|id| {
            ah_vault::handover_target(id).is_none()
                || vault_bridge::is_tombstone_object(vault, id)
                || state.objects.get(id).is_none_or(|object| {
                    relay.get(id).is_none_or(|version| *version < object.version as i64)
                })
        })
        .collect())
}

/// Remove from a `--dry-run` / `--status` preview the objects a real push
/// would not upload, and return them. The vault is unlocked for it only
/// without a prompt (an explicit passphrase, `AH_VAULT_PASSPHRASE`, the
/// passphrase file or the OS keystore); a locked vault withholds every object
/// that may be an agent login, as the real push does, and the result says
/// it was locked ([`Withheld::locked`]): their kinds were never read.
/// With the vault unlocked, an object whose current copy is a single-holder
/// login is not withheld when the real push seals the registry's shareable
/// login over it before uploading
/// ([`vault_bridge::push_seals_as_shareable`]): it is shown as pushed when
/// the preview covers the push direction (`pushes`).
/// `only` (`--account`) limits the upload as [`sync_pass`] does: objects of
/// other accounts are not shown as pushed, withheld, in conflict or
/// unchanged ([`VaultSyncClient::dry_run`] fills those lists from the push
/// direction only); what would be pulled is shown as without `--account`.
async fn preview_withheld(
    vault: &mut Vault,
    credentials_config: &CredentialsConfig,
    passphrase: Option<String>,
    report: &mut SyncReport,
    pushes: bool,
    only: Option<&BTreeSet<String>>,
) -> Result<Withheld> {
    let unlocked =
        vault_unlock::try_unlock_vault(vault, passphrase, vault_unlock::PromptPolicy::Never)
            .ok()
            .flatten();
    // Whether the kinds below are read or only guessed from the ids; taken
    // before the vault is locked again.
    let locked = !vault.is_unlocked();
    let preview = previewed_withheld(
        vault,
        credentials_config,
        unlocked.as_ref().and_then(vault_unlock::UnlockedHow::passphrase),
    )
    .await;
    vault.lock();
    let (ids, resealed) = preview?;
    let selected =
        |id: &String| only.is_none_or(|only| adoption::AccountSelection::selects_object(only, id));
    // A resealed object gets a new version, so the push uploads it even when
    // the relay already has its current copy.
    let shown_pushed = |id: &String| pushes && resealed.contains(id);
    report.unchanged.retain(|id| !(ids.contains(id) || shown_pushed(id)));
    if pushes {
        for id in &resealed {
            if !report.pushed.contains(id) && !report.conflicts.contains(id) {
                report.pushed.push(id.clone());
            }
        }
    }
    // Every list the push direction fills is limited by `--account`: a
    // conflict is an object the push would upload and resolve, and an
    // unchanged one an object it compared. `pulled` is left as it is (the
    // pull direction is not limited).
    report.pushed.retain(|id| !ids.contains(id) && selected(id));
    report.conflicts.retain(|id| !ids.contains(id) && selected(id));
    report.unchanged.retain(selected);
    Ok(Withheld {
        ids: ids.into_iter().filter(selected).collect(),
        locked,
    })
}

/// The objects [`vault_bridge::withheld_from_upload`] withholds as the vault
/// holds them now, without those a real push reseals with a shareable login
/// first, and the ids of the latter. With the vault locked nothing is
/// resealed (the real push does not reconcile then).
async fn previewed_withheld(
    vault: &mut Vault,
    credentials_config: &CredentialsConfig,
    passphrase: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let (ids, locked) = vault_bridge::withheld_from_upload(vault)?;
    if locked || ids.is_empty() {
        return Ok((ids, Vec::new()));
    }
    let registry = ah_credentials::storage::load_registry(credentials_config)
        .await
        .context("load the credential registry")?;
    let mut withheld = Vec::new();
    let mut resealed = Vec::new();
    for id in ids {
        let account = registry
            .accounts
            .iter()
            .find(|account| vault_bridge::registry_object_id(&account.name, &account.agent) == id);
        let reseals = match account {
            Some(account) => {
                vault_bridge::push_seals_as_shareable(
                    vault,
                    credentials_config,
                    account,
                    passphrase,
                )
                .await?
            }
            None => false,
        };
        if reseals {
            resealed.push(id);
        } else {
            withheld.push(id);
        }
    }
    Ok((withheld, resealed))
}

/// What the pull side of custody did.
#[derive(Default)]
struct HandoverReport {
    taken: Vec<String>,
    skipped: Vec<String>,
    warnings: Vec<String>,
    failure: Option<anyhow::Error>,
}

/// What one [`run_background_pass`] did.
pub struct BackgroundPassReport {
    /// The object-level sync outcome (pushed / pulled / conflicts).
    pub sync: SyncReport,
    /// What materializing the pulled objects did, when the vault was unlocked.
    pub bridge: vault_bridge::BridgeReport,
}

/// One pass of the daemon's background credential sync (Self-Hosted-Fleet G9a):
/// seal the removals recorded while the vault was locked, sync both ways, and
/// materialize what was pulled into the registry, exactly as `ah credentials
/// pull` does ([`apply_pulled_objects`]), including the deletion tombstones
/// other devices uploaded.
///
/// With the vault unlocked, a pass leaves a pulled account launchable with
/// `ah agent start --account` without anyone running `ah credentials pull`.
/// With it locked (no passphrase, keystore or passphrase file the daemon can
/// use without a prompt) the pass only pulls: it installs the opaque ciphertext,
/// and materialization waits for a pass that can open it.
///
/// The registry → vault reconcile of a `push` is deliberately NOT run here:
/// sealing registry entries is the operator's explicit act (`push`, or the seal
/// `mint`/`add`/`import` do), and the daemon must not start fanning a login out
/// that the sync policy or a proxy's custody keeps local.
pub async fn run_background_pass(
    client: &VaultSyncClient,
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    passphrase: Option<&str>,
) -> Result<BackgroundPassReport> {
    let unlocked = vault.is_unlocked();
    if unlocked {
        vault_bridge::apply_pending_removals(vault, credentials_config).await?;
        vault_accounts::apply_pending_lifecycle(vault, credentials_config).await?;
    }
    let recovered = if unlocked {
        custody::recover_journals(vault, credentials_config, Some(client))
            .await
            .context("recover an interrupted handover")?
            .uploaded
    } else {
        BTreeMap::new()
    };
    let previous = if unlocked {
        vault_bridge::snapshot_registry_objects(vault)?
    } else {
        Default::default()
    };
    // A locked vault only pulls: a push that meets a version conflict has to open
    // the local object to resolve it, which a locked vault cannot do (the pass
    // would fail before it pulled anything).
    let direction = if unlocked {
        SyncDirection::Both
    } else {
        SyncDirection::Pull
    };
    // The daemon never uploads a single-holder login's sealed copy either
    // (decisions Q59, Q60): the same pass as `ah credentials sync`.
    let (sync, _withheld) = sync_pass(client, vault, direction, None, &recovered).await?;
    let mut bridge = vault_bridge::BridgeReport::default();
    if unlocked {
        // Re-apply EVERY registry envelope the vault holds, not only the objects
        // this pass pulled: the sync ledger advances when an object is installed,
        // before it is materialized, so an object whose materialization failed
        // once would otherwise never be tried again
        // (issues/2026-10-20-a-pull-that-fails-to-materialize-...). Materializing
        // an envelope that already matches the registry is a no-op.
        let mut to_apply = sync.clone();
        for id in previous.keys() {
            if !to_apply.pulled.contains(id) {
                to_apply.pulled.push(id.clone());
            }
        }
        let applied = apply_pulled_objects(
            client,
            credentials_config,
            vault,
            &to_apply,
            &previous,
            passphrase,
        )
        .await?;
        bridge.merge(applied.bridge);
        if let Some(error) = applied.failure {
            return Err(error);
        }
    }
    Ok(BackgroundPassReport { sync, bridge })
}

/// What [`apply_pulled_objects`] did with the objects a pull installed.
pub(crate) struct PullApplication {
    /// The registry / profile / factor outcomes, and the handovers taken.
    pub bridge: vault_bridge::BridgeReport,
    /// A failure of the custody step that must end the pass in an error after
    /// the report is printed; the outcomes above still stand.
    pub failure: Option<anyhow::Error>,
}

/// Apply the objects a pull installed to this device: materialize account
/// logins, managed browser profiles and hard factors, apply deletion
/// tombstones, and take custody of handover objects addressed here.
///
/// The one implementation behind `ah credentials sync|pull` and the daemon's
/// background sync (Self-Hosted-Fleet G9a), so both leave the registry in the
/// same state. `vault` must be unlocked (the objects are opened under the UMK)
/// and `previous` is the pre-pull snapshot of
/// [`vault_bridge::snapshot_registry_objects`], which tells a local entry that
/// is unchanged since the last sync from one edited here.
pub(crate) async fn apply_pulled_objects(
    client: &VaultSyncClient,
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    report: &SyncReport,
    previous: &BTreeMap<String, ah_credentials::RegistryVaultPayload>,
    passphrase: Option<&str>,
) -> Result<PullApplication> {
    let mut to_materialize = report.pulled.clone();
    // An unchanged browser-profile object is materialized again only when its
    // profile is missing on this device; an existing local profile may hold
    // newer cookies than the vault copy.
    if let Ok(profiles_dir) = agent_browser_profiles::resolve_base_dir() {
        for id in &report.unchanged {
            if vault_bridge::browser_profile_missing_locally(vault, &profiles_dir, id) {
                to_materialize.push(id.clone());
            }
        }
    }
    // What the vault says per credential comes first (Q71, Q73, Q89): the
    // secrets of credentials retired or removed are deleted here, and a copy
    // of a credential another device holds is retired.
    let lifecycle = vault_accounts::apply_lifecycle(vault, credentials_config)
        .await
        .context("apply the vault's retirements and removals")?;
    let mut bridge = vault_bridge::materialize_into_registry(
        vault,
        credentials_config,
        &to_materialize,
        previous,
        passphrase,
    )
    .await
    .context("materialize pulled credentials into the registry")?;
    bridge.merge(lifecycle);

    let handovers = take_handovers(client, credentials_config, vault, &report.pulled).await?;
    bridge.materialized.extend(handovers.taken);
    bridge.skipped.extend(handovers.skipped);
    bridge.warnings.extend(handovers.warnings);
    // A handing device whose handover the target took drops its journal.
    let recovered = custody::recover_journals(vault, credentials_config, Some(client))
        .await
        .context("recover an interrupted handover")?;
    bridge.warnings.extend(recovered.lines);
    // The registry as a view of the vault (decision Q67): every account the
    // vault lists, metadata entries included, with its credentials.
    let view = vault_accounts::refresh_view(vault, credentials_config)
        .await
        .context("list the vault's accounts in the registry")?;
    bridge.listed.extend(view.listed);
    Ok(PullApplication {
        bridge,
        failure: handovers.failure,
    })
}

/// Take custody of every handover object addressed to this device that is
/// not a tombstone yet, upload the tombstones that replace it at once, and
/// report pulled handovers addressed to other devices (never opened).
async fn take_handovers(
    client: &VaultSyncClient,
    credentials_config: &CredentialsConfig,
    vault: &mut Vault,
    pulled: &[String],
) -> Result<HandoverReport> {
    let mut report = HandoverReport::default();
    let this_device = ah_credentials::held::this_host_device_id(credentials_config);
    for id in pulled {
        if let Some(target) = ah_vault::handover_target(id) {
            if Some(target) != this_device.as_deref() {
                report.skipped.push(format!(
                    "{id}: handover addressed to another device; not opened"
                ));
            }
        }
    }
    let Some(device) = this_device else {
        return Ok(report);
    };
    let ids: Vec<String> = vault
        .read_sync_state()?
        .objects
        .keys()
        .filter(|id| ah_vault::handover_target(id) == Some(device.as_str()))
        .cloned()
        .collect();
    let mut upload = Vec::new();
    let mut taken = Vec::new();
    for id in ids {
        if vault_bridge::is_tombstone_object(vault, &id) {
            continue;
        }
        match custody::take_handover(vault, credentials_config, &id, &device).await {
            Ok(custody::HandoverOutcome::Deferred { warning }) => report.warnings.push(warning),
            Ok(custody::HandoverOutcome::Discarded {
                warning,
                upload: ids,
            }) => {
                upload.extend(ids);
                report.warnings.push(warning);
            }
            Ok(custody::HandoverOutcome::Taken {
                account,
                upload: ids,
                report: custody_report,
            }) => {
                upload.extend(ids);
                taken.push((account.name.clone(), account.agent));
                let label = vault_bridge::account_label(&account.name, &account.agent);
                for (from, to) in &custody_report.retired {
                    report.skipped.push(format!(
                        "{label}: retired {} -> {}",
                        from.display(),
                        to.display()
                    ));
                }
                report.taken.push(format!("{label} (taken into custody by the LLM proxy)"));
                if let Some(failure) = custody_report.refresh_failure {
                    if failure.is_permanent() {
                        report.failure = Some(anyhow::anyhow!(
                            "{}: {}",
                            failure.code(),
                            failure.message(account.agent, &account.name)
                        ));
                    } else {
                        report.warnings.push(format!(
                            "{label}: the verification refresh did not complete ({}); the proxy \
                             retries it on the next request",
                            failure.code()
                        ));
                    }
                }
            }
            Err(error) => report.failure = Some(error.context(format!("take the handover {id}"))),
        }
    }
    if !upload.is_empty() {
        let mut uploaded = SyncReport::default();
        client
            .push_objects(vault, &upload, &mut uploaded)
            .await
            .context("upload the tombstones that replace the handover")?;
        // T3 done: the entries and tombstones are uploaded.
        custody::finish_intakes(credentials_config, &taken).await;
    }
    Ok(report)
}

/// Fail a push that left managed browser profiles behind, naming each one and
/// its reason. The report has already been printed, and the profiles that could
/// be sealed were uploaded; the non-zero exit tells scripts that the vault does
/// not hold every profile on this device.
fn ensure_no_skipped_profiles(skipped_profiles: &[String]) -> Result<()> {
    if skipped_profiles.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "{} browser profile(s) were not pushed:\n  {}",
        skipped_profiles.len(),
        skipped_profiles.join("\n  ")
    )
}

/// `client` with the merge policy of the vault's account, credential and
/// status objects ([`vault_accounts::EntryMerger`]; decisions Q71, Q88),
/// when this store is a vault device (its id stamps merged versions).
pub(crate) fn with_entry_merger(
    client: VaultSyncClient,
    credentials_config: &CredentialsConfig,
) -> VaultSyncClient {
    match ah_credentials::held::this_host_device_id(credentials_config) {
        Some(device) => client.with_merger(vault_accounts::EntryMerger::new(device)),
        None => client,
    }
}

/// Resolve the vault relay to talk to and authenticate a transport for it,
/// returning `(base_url, transport)`.
///
/// A `[servers.<name>]` catalog entry wins: an OSS `api_key` entry
/// authenticates with `Authorization: ApiKey <key>` (no `ah login` session
/// needed); otherwise fall back to the platform JWT that `ah login` stored in
/// the SessionStore under `credentials_dir`. Shared by `ah credentials sync`
/// and the backfill's stale-session check
/// ([`crate::chat_history_staleness`]).
pub(crate) fn sync_transport(
    server_arg: Option<&str>,
    config: &ConfigResult,
    credentials_dir: &std::path::Path,
) -> Result<(String, VaultSyncTransport)> {
    let (server, api_key) = resolve_sync_target(server_arg, config)?;
    let transport = match &api_key {
        Some(key) => VaultSyncTransport::from_url_api_key(&server, key.clone())
            .with_context(|| format!("invalid server url: {server}"))?,
        None => {
            let session_path = SessionStore::path_in(credentials_dir);
            let store = SessionStore::load(&session_path)?;
            let entry = store.get(&server).ok_or_else(|| {
                anyhow::anyhow!(
                    "no session for {server}; run `ah login --server {server}` first, or \
                     register an OSS server with `ah servers add <name> <url> --api-key <key>`"
                )
            })?;
            VaultSyncTransport::from_url(&server, entry.access_token.clone())
                .with_context(|| format!("invalid platform server url: {server}"))?
        }
    };
    Ok((server, transport))
}

/// Resolve the sync target to `(base_url, api_key)`.
///
/// A `[servers.<name>]` catalog entry (written by `ah servers add`) takes
/// precedence: an `api_key` entry returns its key (from `api_key_file` when set,
/// else the inline `api_key`) so the transport uses the OSS
/// `Authorization: ApiKey <key>` scheme; an `oauth2`/`header` entry returns its
/// URL with no key (the SessionStore JWT path). A raw URL or an unknown name
/// falls through to [`crate::login::resolve_server`].
pub(crate) fn resolve_sync_target(
    server_arg: Option<&str>,
    config: &ConfigResult,
) -> Result<(String, Option<String>)> {
    resolve_sync_target_with(
        server_arg,
        config,
        crate::server_catalog::CatalogRead::MigrateInlineKeys,
    )
}

/// [`resolve_sync_target`], reading the catalog as `read` says. The daemon
/// resolves the same target with [`crate::server_catalog::CatalogRead::ReadOnly`]:
/// it never migrates an inline key or writes the user configuration.
pub(crate) fn resolve_sync_target_with(
    server_arg: Option<&str>,
    config: &ConfigResult,
    read: crate::server_catalog::CatalogRead,
) -> Result<(String, Option<String>)> {
    let catalog =
        crate::server_catalog::load_user_catalog_with(&config.paths.user, read).unwrap_or_default();
    if let Some(name) = server_arg {
        if let Some(entry) = catalog.get(name) {
            // `api_key_file` (preferred) then inline `api_key`; other modes
            // resolve to no key without touching any file.
            let api_key = entry
                .resolve_api_key()
                .map_err(|err| anyhow::anyhow!("server '{name}': {err}"))?;
            return Ok((entry.url.clone(), api_key));
        }
        if let Some((catalog_name, entry)) = catalog
            .iter()
            .find(|(_, entry)| entry.url.trim_end_matches('/') == name.trim_end_matches('/'))
        {
            let api_key = entry
                .resolve_api_key()
                .map_err(|err| anyhow::anyhow!("server '{catalog_name}': {err}"))?;
            return Ok((entry.url.clone(), api_key));
        }
    }
    let url = match read {
        crate::server_catalog::CatalogRead::MigrateInlineKeys => {
            crate::login::resolve_server(server_arg, config)?
        }
        crate::server_catalog::CatalogRead::ReadOnly => {
            crate::login::resolve_server_read_only(server_arg, config)?
        }
    };
    if let Some((catalog_name, entry)) = catalog
        .iter()
        .find(|(_, entry)| entry.url.trim_end_matches('/') == url.trim_end_matches('/'))
    {
        let api_key = entry
            .resolve_api_key()
            .map_err(|err| anyhow::anyhow!("server '{catalog_name}': {err}"))?;
        return Ok((entry.url.clone(), api_key));
    }
    Ok((url, None))
}

/// Print a [`SyncReport`] (plus the registry-bridge summary, when a real sync
/// ran) as human text or JSON. `withheld` lists the local objects the push
/// did not upload (single-holder logins, decision Q59), and whether the vault
/// was locked, so that they are only objects that may be agent logins: the
/// JSON report carries that as `withheld_locked`, and the text names the
/// locked vault rather than calling them rotating logins.
fn print_report(
    report: &SyncReport,
    bridge: Option<&vault_bridge::BridgeReport>,
    adoption: &[adoption::AdoptionOutcome],
    withheld: &Withheld,
    server: &str,
    json: bool,
    action: &str,
) -> Result<()> {
    if json {
        let mut value = json!({
            "action": action,
            "server": server,
            "pushed": report.pushed,
            "pulled": report.pulled,
            "conflicts": report.conflicts,
            "unchanged": report.unchanged,
            "withheld": withheld.ids,
            "withheld_locked": withheld.locked,
        });
        if let Some(bridge) = bridge {
            value["registry"] = serde_json::to_value(bridge)?;
        }
        if !adoption.is_empty() {
            value["adoption"] = serde_json::to_value(adoption)?;
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("{action} against {server}:");
        println!(
            "  pushed: {}  pulled: {}  conflicts: {}  unchanged: {}",
            report.pushed.len(),
            report.pulled.len(),
            report.conflicts.len(),
            report.unchanged.len()
        );
        if !report.conflicts.is_empty() {
            println!(
                "  conflicts resolved (last-writer-wins): {}",
                report.conflicts.join(", ")
            );
        }
        if withheld.locked && !withheld.ids.is_empty() {
            println!(
                "  not uploaded (the vault is locked, so whether each is a rotating login, which \
                 is never uploaded for every device, is not known; pass --passphrase, or set \
                 AH_VAULT_PASSPHRASE or AH_VAULT_PASSPHRASE_FILE, to read their kinds): {}",
                withheld.ids.join(", ")
            );
        } else if !withheld.ids.is_empty() {
            println!(
                "  not uploaded (rotating logins are never uploaded for every device): {}",
                withheld.ids.join(", ")
            );
        }
        if !adoption.is_empty() {
            println!("  adoption by the LLM proxy on this host:");
            for outcome in adoption {
                let word = match outcome.outcome {
                    adoption::AdoptionStatus::Adopted => "adopted",
                    adoption::AdoptionStatus::AlreadyHeld => "already held",
                    adoption::AdoptionStatus::Refused => "REFUSED",
                };
                print!("    {word:<12} {}", outcome.label);
                if let Some(reason) = &outcome.reason {
                    print!(" ({reason})");
                }
                println!(" - {}", outcome.message);
            }
        }
        if let Some(bridge) = bridge {
            for (label, items) in [
                ("sealed from registry", &bridge.sealed),
                ("added to registry", &bridge.materialized),
                ("kept newer local entry", &bridge.kept_local),
                ("recorded in the vault", &bridge.published),
                (
                    "listed from the vault (secret on another device)",
                    &bridge.listed,
                ),
            ] {
                if !items.is_empty() {
                    println!("  {label}: {}", items.join(", "));
                }
            }
            if !bridge.outcomes.is_empty() {
                println!("  per-credential outcomes:");
                for outcome in &bridge.outcomes {
                    print!(
                        "    {:<12} {} [{}]",
                        status_word(outcome.status),
                        outcome.label,
                        outcome.tier
                    );
                    if let Some(reason) = &outcome.reason {
                        print!(" - {reason}");
                    }
                    println!();
                    for dropped in &outcome.dropped {
                        println!(
                            "                 dropped {} {}: {}",
                            dropped.kind, dropped.what, dropped.reason
                        );
                    }
                }
            }
            for skipped in &bridge.skipped {
                eprintln!("  skipped {skipped}");
            }
            for warning in &bridge.warnings {
                eprintln!("  warning: {warning}");
            }
        }
    }
    Ok(())
}

/// The word the text report prints for an outcome (the JSON uses the
/// kebab-case serde name of the same status).
fn status_word(status: sync_policy::OutcomeStatus) -> &'static str {
    use sync_policy::OutcomeStatus::*;
    match status {
        Synced => "synced",
        Unchanged => "unchanged",
        Materialized => "materialized",
        KeptLocal => "kept-local",
        Removed => "removed",
        Skipped => "skipped",
        Refused => "REFUSED",
    }
}
