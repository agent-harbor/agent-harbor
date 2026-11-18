// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah accounts disable|enable` and their `ah credentials` aliases
//! (`specs/Account-Onboarding.md` § "`ah accounts disable` and `ah accounts
//! enable`", milestone OB10; `specs/CLI/credentials.md` § "ah credentials
//! disable / enable"): take an account out of use with a recorded reason, and
//! put it back.
//!
//! One implementation serves both command groups. It is glue over the
//! library API of the standing record (`ah_credentials::standing`): the
//! record is written with `set_standing` (`disable`) or `enable_standing`
//! (`enable`, which decides its refusal over a live automatic read under the
//! registry lock it writes under), each of which also appends the audit
//! event for a real change; it is sealed into the account's vault entry
//! through the one vault write path of the record
//! ([`crate::credentials::vault_accounts::publish_standing`]) and shared with
//! the hub through the one exchange
//! ([`crate::credentials::standing_hub::share`]). Nothing here touches a
//! credential file, a credential object of the vault or a bound session:
//! `disable` only records, and the selection exclusion (milestone MRP16)
//! acts on the record.
//!
//! `enable --from-vault` (milestone OB11, [`restore`]) re-registers an
//! account whose sealed objects are in this device's vault and in no
//! registry, through the registration `ah credentials pull` runs
//! ([`crate::credentials::vault_bridge::register_account_object`]), then
//! writes its standing through the same library write as the verbs.
//!
//! **Exit codes** (spec § Exit codes): `0` done or already so; `1` a usage
//! error (a state that is not a reason, a detail that is refused, a flag
//! that does not combine with another) or an unknown account; `2` refused
//! (a retired account, an `enable` over a live automatic read without
//! `--force`, and for `--from-vault` a missing, retired or
//! identity-mismatched object or a locked vault); `3` applied on this
//! device but not yet shared with the hub. A command that fails returns a
//! [`StandingExit`], which `main` turns into the status after the message
//! is printed here.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

mod restore;

use ah_credentials::CredentialsConfig;
use ah_credentials::registry::AccountRegistry;
use ah_credentials::standing::{
    Sharing, StandingChange, StandingSource, StandingState, StandingWrite, describe_standing,
    enable_standing, forced_over_detail, normalize_standing_detail, set_standing, standing_json,
    standing_of,
};
use ah_credentials::types::AccountStatus;
use anyhow::Result;
use clap::Args;

use crate::config::ConfigResult;

/// Exit status: a usage error or an unknown account.
pub const EXIT_USAGE: i32 = 1;
/// Exit status: refused.
pub const EXIT_REFUSED: i32 = 2;
/// Exit status: applied on this device, not yet shared with the hub.
pub const EXIT_NOT_SHARED: i32 = 3;

/// The exit status of a `disable` or `enable` that did not end with `0`;
/// its message is already printed.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct StandingExit {
    /// The exit status.
    pub code: i32,
    /// What happened, without any secret.
    pub message: String,
}

/// `ah accounts disable` / `ah credentials disable`. Its own struct, so that
/// clap builds it in a frame of its own (see [`super::commands::NoteArgs`]).
#[derive(Debug, Clone, Args)]
pub struct DisableArgs {
    /// The account: `<agent>:<name>`, a registry name or an alias.
    pub label: String,
    /// The reason, a standing state: `suspended`, `payment_expired`,
    /// `disabled` or `credential_revoked`.
    #[arg(long, value_name = "STATE", default_value = "disabled")]
    pub reason: String,
    /// One secret-free line (at most 500 characters) saying why, shown
    /// wherever the account is shown ("card expired, owner renews by the
    /// 20th"). Never a secret: a value that looks like one is refused.
    #[arg(long, value_name = "TEXT")]
    pub detail: Option<String>,
    /// Print one JSON object and nothing else on stdout.
    #[arg(long)]
    pub json: bool,
}

/// `ah accounts enable` / `ah credentials enable`.
#[derive(Debug, Clone, Args)]
pub struct EnableArgs {
    /// The account: `<agent>:<name>`, a registry name or an alias.
    pub label: String,
    /// Enable over a live automatic read of the provider (the usage body, a
    /// `403`, the second channel) that still says the account may not be
    /// used; recorded as `forced over <state>`. Not with --from-vault.
    #[arg(long)]
    pub force: bool,
    /// Re-register an account whose sealed objects are in this device's
    /// vault but in no registry, from those objects (nothing is acquired
    /// again), as `active` by `restore`. Needs the vault unlocked: the
    /// passphrase comes from `AH_VAULT_PASSPHRASE` or the prompt on a
    /// terminal, never from a flag.
    #[arg(long)]
    pub from_vault: bool,
    /// With --from-vault: print what would be registered and change
    /// nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Print one JSON object and nothing else on stdout.
    #[arg(long)]
    pub json: bool,
}

/// What the operator asked for.
#[derive(Debug, Clone)]
enum Request {
    Disable {
        reason: StandingState,
        detail: String,
    },
    Enable {
        force: bool,
    },
}

impl Request {
    fn verb(&self) -> &'static str {
        match self {
            Self::Disable { .. } => "disable",
            Self::Enable { .. } => "enable",
        }
    }
}

/// Run `disable`. `json` is the command's `--json` or the group's.
pub async fn run_disable(
    cli: &ConfigResult,
    config: &CredentialsConfig,
    args: DisableArgs,
    json: bool,
) -> Result<()> {
    let json = json || args.json;
    let request = match disable_request(&args) {
        Ok(request) => request,
        Err(message) => return Err(fail(json, &args.label, EXIT_USAGE, message)),
    };
    run(cli, config, &args.label, request, json).await
}

/// Run `enable`. `json` is the command's `--json` or the group's.
pub async fn run_enable(
    cli: &ConfigResult,
    config: &CredentialsConfig,
    args: EnableArgs,
    json: bool,
) -> Result<()> {
    let json = json || args.json;
    if let Err(message) = enable_combination(&args) {
        return Err(fail(json, &args.label, EXIT_USAGE, message));
    }
    if args.from_vault {
        return restore::run_restore(cli, config, &args.label, args.dry_run, json).await;
    }
    run(
        cli,
        config,
        &args.label,
        Request::Enable { force: args.force },
        json,
    )
    .await
}

/// Refuse the flags of `enable` that do not combine (a usage error, `1`):
/// `--force` overrides a live automatic read, which a restore never meets
/// (it writes `active` by `restore` unconditionally, and an account it
/// registers has no record of this device's yet), and `--dry-run` previews
/// only a restore.
fn enable_combination(args: &EnableArgs) -> std::result::Result<(), String> {
    if args.from_vault && args.force {
        return Err(
            "--force does not combine with --from-vault: a restore overrides no automatic read; \
             nothing was changed"
                .to_string(),
        );
    }
    if args.dry_run && !args.from_vault {
        return Err(
            "--dry-run previews a restore and needs --from-vault; nothing was changed".to_string(),
        );
    }
    Ok(())
}

/// The `disable` request of `args`, or the usage error. The reason is
/// parsed here, not by clap, so that a state that is not a reason exits
/// with `1` and names the reasons (clap's usage errors exit with `2`).
fn disable_request(args: &DisableArgs) -> std::result::Result<Request, String> {
    let reasons = StandingState::OPERATOR_REASONS
        .iter()
        .map(|state| state.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let reason = match StandingState::parse(args.reason.trim()) {
        Some(state) if StandingState::OPERATOR_REASONS.contains(&state) => state,
        Some(state) => {
            return Err(format!(
                "`--reason {state}` is not a reason to disable an account ({}); the reasons are \
                 {reasons}",
                if state.is_active() {
                    "`enable` puts an account back"
                } else {
                    "`unknown` is what an automatic source records when it cannot say why"
                }
            ));
        }
        None => {
            return Err(format!(
                "`--reason` takes a standing state; the reasons are {reasons}"
            ));
        }
    };
    // The library's refusal names the rule and never echoes the value.
    let detail = normalize_standing_detail(args.detail.as_deref().unwrap_or(""))
        .map_err(|error| format!("--detail refused: {error}; nothing was changed"))?;
    Ok(Request::Disable { reason, detail })
}

/// The actor of an operator's change (spec § The standing record):
/// `<device name>/<OS user>`. The device name is the one a login enrolls
/// (`AH_DEVICE_NAME`, else the host name); the OS user is `USER` (or
/// `USERNAME` on Windows). Display metadata, never an identity.
fn operator_actor() -> String {
    let device = ah_device_id::resolve_device_name(None);
    let user = ["USER", "USERNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "unknown-user".to_string());
    format!("{device}/{}", user.trim())
}

/// Where the record went beyond this device's registry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum VaultOutcome {
    /// This store is not a device of a vault: the record lives in the
    /// registry (and the hub) only.
    NoVault,
    /// The vault could not be unlocked without a prompt: the next unlocked
    /// push or sync seals the record (`vault_accounts::publish`).
    Locked,
    /// The account has no entry in the vault yet: the publish that records
    /// it seals the record with it.
    NotInVault,
    /// Sealed into the account's vault entry; uploaded by the next push or
    /// sync.
    Sealed,
    /// The entry already carried it.
    Unchanged,
    /// The vault could not be written; the record is in the registry and is
    /// sealed by the next push or sync.
    Failed(String),
}

impl VaultOutcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::NoVault => "no_vault",
            Self::Locked => "locked",
            Self::NotInVault => "not_in_vault",
            Self::Sealed => "sealed",
            Self::Unchanged => "unchanged",
            Self::Failed(_) => "failed",
        }
    }

    /// A line for the operator, when there is something to say.
    fn note(&self) -> Option<String> {
        match self {
            Self::NoVault | Self::Unchanged => None,
            Self::Sealed => Some(
                "sealed into the account's vault entry; uploaded by the next `ah credentials \
                 sync`"
                    .to_string(),
            ),
            Self::Locked => Some(
                "the vault is locked: the record is sealed into it by the next unlocked `ah \
                 credentials sync`"
                    .to_string(),
            ),
            Self::NotInVault => Some(
                "the account is not in the vault yet: the record is sealed with it when it is \
                 recorded there"
                    .to_string(),
            ),
            Self::Failed(error) => Some(format!(
                "the record was not sealed into the vault ({error}); the next `ah credentials \
                 sync` seals it"
            )),
        }
    }
}

/// Seal the account's record into its vault entry, when this store is an
/// enrolled device and the vault opens without a prompt that has no
/// terminal (`AH_VAULT_PASSPHRASE`, the OS keystore, or the prompt on a
/// terminal, as `ah credentials retire` asks).
async fn seal_into_vault(config: &CredentialsConfig, account_id: &str) -> VaultOutcome {
    use crate::credentials::vault_unlock;
    let Ok(dir) = config.storage_dir() else {
        return VaultOutcome::NoVault;
    };
    let mut vault = ah_vault::Vault::open(&dir);
    if !vault.is_initialized() || ah_credentials::held::this_host_device_id(config).is_none() {
        return VaultOutcome::NoVault;
    }
    match vault_unlock::try_unlock_vault(&mut vault, None, vault_unlock::PromptPolicy::IfTerminal) {
        Ok(Some(_)) => {}
        Ok(None) => return VaultOutcome::Locked,
        Err(error) => return VaultOutcome::Failed(format!("{error:#}")),
    }
    let outcome = seal_into_unlocked_vault(&mut vault, config, account_id).await;
    vault.lock();
    outcome
}

/// [`seal_into_vault`] into a vault the caller has unlocked (a restore,
/// which unlocked it to read the sealed objects, so the operator is not
/// asked twice).
async fn seal_into_unlocked_vault(
    vault: &mut ah_vault::Vault,
    config: &CredentialsConfig,
    account_id: &str,
) -> VaultOutcome {
    let select = |account: &ah_credentials::Account| {
        format!("{}:{}", account.agent.cli_arg(), account.name) == account_id
    };
    let outcome =
        crate::credentials::vault_accounts::publish_standing(vault, config, &select).await;
    match outcome {
        Ok(None) => VaultOutcome::NoVault,
        Ok(Some(seal)) if !seal.sealed.is_empty() => VaultOutcome::Sealed,
        Ok(Some(seal)) if !seal.not_in_vault.is_empty() => VaultOutcome::NotInVault,
        // No record to seal means the default record, which the entry
        // already reads as.
        Ok(Some(_)) => VaultOutcome::Unchanged,
        Err(error) => VaultOutcome::Failed(format!("{error:#}")),
    }
}

/// Whether the record reached the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HubOutcome {
    /// No hub is configured (`credentials.account-limits.sync-server`):
    /// nothing to share, and no exit `3` (spec § Where the record lives).
    NoHub,
    /// The hub stored it.
    Shared,
    /// Applied here, not yet shared: sent again at the next contact.
    NotYetShared(String),
    /// No change was made, so no hub was contacted.
    NotContacted,
}

impl HubOutcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::NoHub => "no_hub",
            Self::Shared => "shared",
            Self::NotYetShared(_) => "not_yet_shared",
            Self::NotContacted => "not_contacted",
        }
    }
}

async fn share_with_hub(cli: &ConfigResult, config: &CredentialsConfig) -> HubOutcome {
    match crate::credentials::standing_hub::share(cli, config).await {
        Ok(None) => HubOutcome::NoHub,
        Ok(Some(Sharing::Shared { .. })) => HubOutcome::Shared,
        Ok(Some(Sharing::NotYetShared { reason })) => HubOutcome::NotYetShared(reason),
        Err(error) => HubOutcome::NotYetShared(format!("{error:#}")),
    }
}

/// Print `message` as the command's failure (on stderr; with `--json` also
/// as the one object on stdout) and return the exit.
fn fail(json: bool, label: &str, code: i32, message: String) -> anyhow::Error {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "account": label,
                "changed": false,
                "error": { "code": code, "message": message },
            })
        );
    }
    eprintln!("Error: {message}");
    StandingExit { code, message }.into()
}

async fn run(
    cli: &ConfigResult,
    config: &CredentialsConfig,
    label: &str,
    request: Request,
    json: bool,
) -> Result<()> {
    let registry = AccountRegistry::new(config.clone());
    if let Err(error) = registry.load().await {
        return Err(fail(
            json,
            label,
            EXIT_USAGE,
            format!("the account registry cannot be read: {error}"),
        ));
    }
    let account =
        match crate::credentials::commands::one_registry_account(&registry, label, "a standing")
            .await
        {
            Ok(account) => account,
            Err(error) => return Err(fail(json, label, EXIT_USAGE, format!("{error:#}"))),
        };
    let account_id = format!("{}:{}", account.agent.cli_arg(), account.name);
    if account.status == AccountStatus::Retired {
        return Err(fail(
            json,
            &account_id,
            EXIT_REFUSED,
            format!(
                "{account_id} is retired; a retired account has no standing to change (it comes \
                 back only through a new login); nothing was changed"
            ),
        ));
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    // The library decides under the registry lock it writes under: the
    // no-op of an enable of an active account and the refusal over a live
    // automatic read (`enable_standing`) are decided on the record as it is
    // when it is written, never on the copy loaded above, which an
    // automatic source may have replaced since.
    let written = match &request {
        Request::Disable { reason, detail } => {
            set_standing(
                config,
                &account.name,
                account.agent,
                StandingChange {
                    state: *reason,
                    detail: detail.clone(),
                    source: StandingSource::Operator,
                    actor: operator_actor(),
                },
                now_ms,
            )
            .await
        }
        Request::Enable { force } => {
            enable_standing(
                config,
                &account.name,
                account.agent,
                operator_actor(),
                *force,
                now_ms,
            )
            .await
        }
    };
    let write = match written {
        Ok(write) => write,
        Err(ah_credentials::Error::LiveAutomaticRead(live)) => {
            return Err(fail(
                json,
                &account_id,
                EXIT_REFUSED,
                format!(
                    "{account_id}: the provider's latest automatic read ({} at {}) still says \
                     {}; `enable` would be undone by the next read. Pass --force to enable it \
                     anyway (recorded as `{}`); nothing was changed",
                    live.source,
                    utc_time(live.since_ms),
                    live.state,
                    forced_over_detail(live.state)
                ),
            ));
        }
        Err(error @ ah_credentials::Error::AccountNotFound(_)) => {
            return Err(fail(json, &account_id, EXIT_USAGE, error.to_string()));
        }
        Err(error) => {
            return Err(fail(
                json,
                &account_id,
                EXIT_REFUSED,
                format!("{error}; nothing was changed"),
            ));
        }
    };
    if let Some(error) = &write.audit_error {
        eprintln!("warning: the change is applied, but its audit event was not recorded: {error}");
    }
    // A no-op changes nothing, here or anywhere else (spec § Idempotent).
    let (vault, hub) = if write.changed {
        (
            seal_into_vault(config, &account_id).await,
            share_with_hub(cli, config).await,
        )
    } else {
        (VaultOutcome::Unchanged, HubOutcome::NotContacted)
    };
    let action = Action {
        verb: request.verb(),
        done: match request {
            Request::Disable { .. } => "Disabled",
            Request::Enable { .. } => "Enabled",
        },
        restore: None,
    };
    report(&action, &write, &vault, &hub, now_ms, json);
    exit_of(&account_id, hub)
}

/// The command's result after its report is printed: `3` when the change
/// was applied here and not yet shared with the hub, else done.
fn exit_of(account_id: &str, hub: HubOutcome) -> Result<()> {
    match hub {
        HubOutcome::NotYetShared(reason) => Err(StandingExit {
            code: EXIT_NOT_SHARED,
            message: format!(
                "{account_id}: applied on this device but not yet shared with the hub ({reason})"
            ),
        }
        .into()),
        _ => Ok(()),
    }
}

/// What a report says the command did.
struct Action {
    /// The `action` of the `--json` object (`disable`, `enable`, `restore`).
    verb: &'static str,
    /// The text report's first word for a change (`Disabled`, ...).
    done: &'static str,
    /// A restore's `restore` object (`--json`) and its text line.
    restore: Option<(serde_json::Value, String)>,
}

/// `at_ms` as `2026-11-14 09:12 UTC`.
fn utc_time(at_ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Utc.timestamp_millis_opt(at_ms).single().map_or_else(
        || at_ms.to_string(),
        |at| at.format("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// Print what the command did: one JSON object on stdout with `--json`
/// (notes on stderr), else lines on stdout.
fn report(
    action: &Action,
    write: &StandingWrite,
    vault: &VaultOutcome,
    hub: &HubOutcome,
    now_ms: i64,
    json: bool,
) {
    let not_shared = match hub {
        HubOutcome::NotYetShared(reason) => Some(format!(
            "not yet shared with the hub ({reason}); it is shared at the next contact (`ah \
             credentials sync`, or the next disable or enable)"
        )),
        _ => None,
    };
    if json {
        let mut object = serde_json::json!({
            "account": write.account_id,
            "action": action.verb,
            "changed": write.changed,
            "standing": standing_json(&write.current),
            "previous": standing_json(&write.previous),
            "vault": vault.as_str(),
            "hub": hub.as_str(),
        });
        if let Some((restore, _)) = &action.restore {
            object["restore"] = restore.clone();
        }
        println!("{object}");
        for note in vault.note().into_iter().chain(not_shared) {
            eprintln!("{note}");
        }
        return;
    }
    let line = describe_standing(&write.current, now_ms);
    if write.changed {
        println!("{} {}: {line}", action.done, write.account_id);
    } else {
        println!(
            "{} is already {line}; nothing was changed",
            write.account_id
        );
    }
    if let Some((_, text)) = &action.restore {
        println!("  {text}");
    }
    for note in vault.note().into_iter().chain(not_shared) {
        println!("  {note}");
    }
}

/// The standing of `account` as `--json` surfaces add it (spec § Shown).
pub fn account_standing_json(account: &ah_credentials::Account) -> serde_json::Value {
    standing_json(&standing_of(account))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disable(reason: &str, detail: Option<&str>) -> std::result::Result<Request, String> {
        disable_request(&DisableArgs {
            label: "claude:work".to_string(),
            reason: reason.to_string(),
            detail: detail.map(str::to_string),
            json: false,
        })
    }

    #[test]
    fn only_the_four_reasons_disable() {
        let _log = ah_credentials::test_utils::TestLog::new("standing_cmd_reasons");
        for reason in [
            "suspended",
            "payment_expired",
            "disabled",
            "credential_revoked",
        ] {
            match disable(reason, Some("card expired")) {
                Ok(Request::Disable {
                    reason: state,
                    detail,
                }) => {
                    assert_eq!(state.as_str(), reason);
                    assert_eq!(detail, "card expired");
                }
                other => panic!("{reason}: {other:?}"),
            }
        }
        for refused in ["active", "unknown", "paused", ""] {
            let error = disable(refused, None).expect_err(refused);
            assert!(error.contains("the reasons are suspended"), "{error}");
        }
        let error = disable("disabled", Some("use password = hunter2now")).expect_err("secret");
        assert!(error.contains("must not hold a secret"), "{error}");
        assert!(!error.contains("hunter2"), "never echoed: {error}");
    }
}
