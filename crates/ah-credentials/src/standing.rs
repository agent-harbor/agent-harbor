// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The library API of an account's **standing record**
//! (`specs/Account-Onboarding.md` § "`ah accounts disable` and
//! `ah accounts enable`", the standing record; `MAS-AREQ8` of
//! `specs/Credentials-Management.md`). Every reader and writer of the record
//! goes through here: the `ah accounts disable|enable` verbs, the REST layer
//! and the automatic sources of milestone MRP16 alike.
//!
//! - [`standing_of`] reads an account's record (`active`, no source, when it
//!   has none: a registry written before the record existed reads
//!   unchanged).
//! - [`set_standing`] and [`clear_standing`] write it into the registry
//!   entry, idempotently: writing the state and detail the account already
//!   has changes nothing (no new `since`). [`enable_standing`] is the
//!   operator's `enable`, which refuses over a live automatic read
//!   ([`Error::LiveAutomaticRead`]) decided under the same registry lock as
//!   its write.
//! - [`share_standings`] exchanges the registry's records with the hub
//!   ([`StandingHub`]), which stores them in its database (`MAS-INV29`), and
//!   merges the hub's answer back. A hub that cannot be reached leaves the
//!   change applied here and answers [`Sharing::NotYetShared`] (the
//!   `ah accounts` exit code `3`); every later exchange sends every record
//!   again, so the change reaches the hub at the next contact.
//!
//! The record also travels in the account's vault object
//! ([`crate::RegistryAccountMeta::standing`]): sealing merges the registry's
//! record into the object ([`crate::RegistryVaultPayload::absorb_standing`],
//! [`crate::vault_account::account_with_standing`]), and the view of the
//! vault merges the object's into the registry
//! ([`apply_vault_standing`], run by [`crate::vault_account::project`]).
//! Every one of those sites applies the one rule, [`merge_standing`].

use std::time::Duration;

pub use ah_domain_types::account_standing::{
    ACCOUNT_STANDINGS_MAX_RECORDS, ACCOUNT_STANDINGS_PATH, AccountStanding, AccountStandingRecord,
    AccountStandingsExchange, MAX_STANDING_DETAIL_CHARS, StandingSource, StandingState,
    merge_standing,
};

use crate::config::CredentialsConfig;
use crate::error::{Error, Result};
use crate::storage::{
    check_registry_as_loaded, edit_registry_document, load_registry, registry_document_account_mut,
};
use crate::types::{Account, AccountStatus, AgentSoftware};
use crate::validation::is_stale_account;

/// The account's standing record; the default (`active`, no source) when it
/// has none.
pub fn standing_of(account: &Account) -> AccountStanding {
    account.standing.clone().unwrap_or_default()
}

/// The account id the hub keys a record by: `<agent>:<name>`, as the
/// account-limits tables do.
pub fn standing_account_id(agent: AgentSoftware, name: &str) -> String {
    ah_account_limits::account_id(agent, name)
}

/// `detail` as stored: trimmed, at most [`MAX_STANDING_DETAIL_CHARS`]
/// characters on one line, no control character, and nothing that looks
/// like a secret (the detail is shown on every surface that shows the
/// account and is carried to every device and the hub). Empty is allowed
/// and means no detail.
///
/// The secret check is the history masking's detector
/// ([`crate::secret_patterns::find_assigned_secret_spans`]): the known key
/// formats, long high-entropy tokens that are not hyphenated phrases, and
/// `password = …`-style assignments. Detection is best effort; it refuses
/// what it recognizes and is no licence to paste credentials.
pub fn normalize_standing_detail(detail: &str) -> Result<String> {
    let detail = crate::types::one_line_text(
        detail.trim(),
        "a standing detail",
        MAX_STANDING_DETAIL_CHARS,
    )?;
    if let Some(span) = crate::secret_patterns::find_assigned_secret_spans(&detail).first() {
        return Err(Error::Validation(format!(
            "a standing detail is shown everywhere and must not hold a secret; this one looks \
             like one ({})",
            span.detector
        )));
    }
    Ok(detail)
}

/// A record a source wants written: everything but `since`, which the write
/// stamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingChange {
    /// The new state.
    pub state: StandingState,
    /// The detail (validated by [`normalize_standing_detail`]); empty for
    /// none.
    pub detail: String,
    /// Who sets it.
    pub source: StandingSource,
    /// For [`StandingSource::Operator`], `<device>/<os user>`; otherwise
    /// empty.
    pub actor: String,
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingWrite {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The record before the write.
    pub previous: AccountStanding,
    /// The record after it (the previous one when nothing changed).
    pub current: AccountStanding,
    /// Whether the record changed. A write of the state and detail the
    /// account already has is a no-op (spec § Idempotent): no new `since`,
    /// and no audit event.
    pub changed: bool,
    /// Why the change's `account.standing.changed` event could not be
    /// appended to the event log ([`append_standing_event`]), when it could
    /// not. The change itself is applied either way: the caller reports
    /// this, it does not undo the write.
    pub audit_error: Option<String>,
}

/// Write `change` as the standing of the account `(name, agent)` of
/// `config`'s registry, stamped `now_ms`.
///
/// The new record's `since` is `now_ms`, raised to one millisecond after
/// the record it replaces when the clock reads earlier (a skewed device
/// clock): a write must win the merge against the record it replaced on
/// every device, or the device that wrote it would show a state no other
/// device or the hub keeps.
///
/// Refused (the registry unchanged): an unknown account, including one
/// [`load_registry`]'s stale-account cleanup drops
/// ([`Error::AccountNotFound`]); a retired one, a detail
/// [`normalize_standing_detail`] refuses, and a registry [`load_registry`]
/// refuses ([`Error::Validation`]).
///
/// A real change appends one `account.standing.changed` event to the event
/// log ([`append_standing_event`], spec § Audit) after the registry is
/// written; a no-op and a refusal append nothing.
///
/// The read, the decision and the write happen under the registry lock
/// (`storage::edit_registry_document`), so a concurrent registry writer (another
/// `ah` process, the daemon) neither loses its update to this one nor
/// overwrites it with a stale copy. Only the account's `standing` table is
/// rewritten; every other byte of `accounts.toml` is kept, and a no-op or a
/// refusal writes nothing at all.
///
/// This write is unconditional: an operator's `ah accounts enable` goes
/// through [`enable_standing`] instead, whose refusal over a live automatic
/// read must be decided under the same lock as its write.
pub async fn set_standing(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    change: StandingChange,
    now_ms: i64,
) -> Result<StandingWrite> {
    // Refused before the registry is locked: the detail is the caller's.
    normalize_standing_detail(&change.detail)?;
    edit_standing(config, name, agent, now_ms, |_| Ok(Some(change))).await
}

/// `ah accounts enable` (spec § `enable`): put the account `(name, agent)`
/// back to `active` by the operator `actor`, stamped `now_ms`.
///
/// - An account that is already `active` is left alone, with or without
///   `force`, and whatever its detail says (a `forced over …` is kept until
///   the state changes again): `changed: false`, nothing written.
/// - While the record is a live automatic read ([`live_automatic_read`]: an
///   automatic source's non-`active` state within
///   [`LIVE_AUTOMATIC_READ_WINDOW`] of `now_ms`), the enable is refused with
///   [`Error::LiveAutomaticRead`], which names the read, and the registry is
///   left byte-for-byte unchanged, unless `force` is set; a forced enable
///   records the detail [`forced_over_detail`] of the overridden state.
/// - Otherwise the record becomes `active` with no detail.
///
/// The decision reads the record under the registry lock, the same lock
/// the write is made under (the one write path, [`set_standing`]'s): an
/// automatic source that writes between a caller's read and this call is
/// what the decision sees, so it is never overridden without `force`.
/// Every other refusal, and the audit event of a real change, are
/// [`set_standing`]'s.
pub async fn enable_standing(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    actor: String,
    force: bool,
    now_ms: i64,
) -> Result<StandingWrite> {
    edit_standing(config, name, agent, now_ms, |previous| {
        if previous.is_active() {
            return Ok(None);
        }
        let detail = match live_automatic_read(previous, now_ms) {
            Some(live) if !force => return Err(Error::LiveAutomaticRead(live)),
            Some(live) => forced_over_detail(live.state),
            None => String::new(),
        };
        Ok(Some(StandingChange {
            state: StandingState::Active,
            detail,
            source: StandingSource::Operator,
            actor,
        }))
    })
    .await
}

/// The one write path of the record: under the registry lock, find the
/// account `(name, agent)` (refusing what [`set_standing`] documents),
/// let `decide` turn its current record into the change to write (`None`
/// leaves it alone; an error refuses, writing nothing), and write that
/// change unless it is a no-op. A real change then appends its audit event.
async fn edit_standing(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    now_ms: i64,
    decide: impl FnOnce(&AccountStanding) -> Result<Option<StandingChange>>,
) -> Result<StandingWrite> {
    let not_found = || Error::AccountNotFound(format!("{}:{name}", agent.cli_arg()));
    let edited = edit_registry_document(config, |registry, document| {
        // Refuse what `load_registry` refuses, and treat an account its
        // stale-account cleanup drops as absent: a record written to it
        // could never be read back (`standing_of` reads loaded registries).
        check_registry_as_loaded(registry)?;
        let index = registry
            .accounts
            .iter()
            .position(|account| {
                account.name == name && account.agent == agent && !is_stale_account(account)
            })
            .ok_or_else(not_found)?;
        let account = &registry.accounts[index];
        if account.status == AccountStatus::Retired {
            return Err(Error::Validation(format!(
                "{}:{name} is retired; a retired account has no standing to change (it comes \
                 back only through a new login)",
                agent.cli_arg()
            )));
        }
        let account_id = standing_account_id(agent, name);
        let previous = standing_of(account);
        let unchanged = |previous: AccountStanding| StandingWrite {
            account_id: account_id.clone(),
            current: previous.clone(),
            previous,
            changed: false,
            audit_error: None,
        };
        let Some(change) = decide(&previous)? else {
            return Ok(unchanged(previous));
        };
        let detail = normalize_standing_detail(&change.detail)?;
        if previous.state == change.state && previous.detail == detail {
            return Ok(unchanged(previous));
        }
        let current = AccountStanding {
            state: change.state,
            detail,
            since_ms: now_ms.max(previous.since_ms.saturating_add(1)),
            source: Some(change.source),
            actor: change.actor,
        };
        write_standing(document, index, &current)?;
        Ok(StandingWrite {
            account_id,
            previous,
            current,
            changed: true,
            audit_error: None,
        })
    })
    .await?;
    // No registry file: no account to write.
    let mut write = edited.unwrap_or_else(|| Err(not_found()))?;
    if write.changed {
        // Appended after the registry lock is released: the event log is not
        // the registry, and a slow disk must not hold every registry writer.
        let event = StandingChangedEvent::of(&write, now_ms);
        write.audit_error =
            append_standing_event(config, &event).await.err().map(|error| error.to_string());
    }
    Ok(write)
}

/// The file of the account event log in the credentials directory: one JSON
/// object per line, appended (spec § Audit).
pub const ACCOUNT_EVENTS_FILE: &str = "account-events.jsonl";

/// The `event` of a standing change.
pub const STANDING_CHANGED_EVENT: &str = "account.standing.changed";

/// One line of the event log for a standing change (spec § Audit): who
/// changed which account from which state to which, and when. It never
/// carries the detail text: the log is kept longer and read more widely than
/// the record, and a detail is free text an operator typed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StandingChangedEvent {
    /// Always [`STANDING_CHANGED_EVENT`].
    pub event: String,
    /// `<agent>:<name>`.
    pub account: String,
    /// The state before the change.
    pub from: StandingState,
    /// The state after it (the same as `from` when only the detail changed:
    /// the one history line of a replaced record).
    pub to: StandingState,
    /// Who made the change.
    pub source: Option<StandingSource>,
    /// For [`StandingSource::Operator`], `<device>/<os user>`; otherwise
    /// empty.
    pub actor: String,
    /// When the change was written (Unix milliseconds, the writer's clock).
    pub at: i64,
}

impl StandingChangedEvent {
    /// The event of `write`, written at `at_ms`.
    pub fn of(write: &StandingWrite, at_ms: i64) -> Self {
        Self {
            event: STANDING_CHANGED_EVENT.to_string(),
            account: write.account_id.clone(),
            from: write.previous.state,
            to: write.current.state,
            source: write.current.source,
            actor: write.current.actor.clone(),
            at: at_ms,
        }
    }
}

/// The event log of `config`'s credentials directory.
pub fn account_events_path(config: &CredentialsConfig) -> Result<std::path::PathBuf> {
    Ok(config.storage_dir()?.join(ACCOUNT_EVENTS_FILE))
}

/// Append `event` as one line to the event log ([`ACCOUNT_EVENTS_FILE`]),
/// creating it (mode `0600` on Unix: it names accounts and devices) when it
/// does not exist. One `write` of the whole line to a file opened for
/// appending, so concurrent writers never interleave within a line.
pub async fn append_standing_event(
    config: &CredentialsConfig,
    event: &StandingChangedEvent,
) -> Result<()> {
    let path = account_events_path(config)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    tokio::task::spawn_blocking(move || -> Result<()> {
        use std::io::Write as _;
        // The log lives in the credentials directory itself, which this can
        // be the first to create: owner-only, like every credential directory
        // (`create_dir_with_permissions`; audit-mgr #638).
        if let Some(parent) = path.parent() {
            crate::storage::create_dir_with_permissions_blocking(parent, 0o700)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options.open(&path)?.write_all(&line)?;
        Ok(())
    })
    .await
    .map_err(|error| Error::Config(format!("append to the account event log: {error}")))?
}

/// How recent an automatic read must be for `ah accounts enable` to refuse
/// to clear it without `--force` ("within one health window", spec
/// § `enable`). One hour: the proxy re-checks an account its provider
/// refuses once an hour by default
/// ([`crate::account_health::DEFAULT_RECHECK_INTERVAL`]), so a read older
/// than that has not been confirmed by the latest check and no longer
/// stands for what the provider says now.
pub const LIVE_AUTOMATIC_READ_WINDOW: Duration = Duration::from_secs(60 * 60);

/// An automatic read that still says the account may not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveAutomaticRead {
    /// What it says.
    pub state: StandingState,
    /// Which automatic source said it.
    pub source: StandingSource,
    /// When (Unix ms).
    pub since_ms: i64,
}

/// The automatic read `ah accounts enable` must not override without
/// `--force` (spec § `enable`): the record's source is an automatic one
/// ([`StandingSource::is_automatic`]), its state is one that says the
/// account may not be used (`suspended`, `payment_expired`, `disabled` or
/// `credential_revoked`, [`StandingState::OPERATOR_REASONS`]), and its
/// `since` is within [`LIVE_AUTOMATIC_READ_WINDOW`] of `now_ms` (a `since`
/// ahead of the clock, a skewed proxy clock, counts as live).
///
/// An automatic `unknown` is not such a read: the source could not say
/// why, so it says nothing the operator's `enable` would override, and
/// `active` is the state `enable` writes.
pub fn live_automatic_read(standing: &AccountStanding, now_ms: i64) -> Option<LiveAutomaticRead> {
    let source = standing.source.filter(|source| source.is_automatic())?;
    if !StandingState::OPERATOR_REASONS.contains(&standing.state) {
        return None;
    }
    let window_ms = i64::try_from(LIVE_AUTOMATIC_READ_WINDOW.as_millis()).unwrap_or(i64::MAX);
    (now_ms.saturating_sub(standing.since_ms) <= window_ms).then_some(LiveAutomaticRead {
        state: standing.state,
        source,
        since_ms: standing.since_ms,
    })
}

/// The detail `ah accounts enable --force` records over `state` (spec
/// § `enable`).
pub fn forced_over_detail(state: StandingState) -> String {
    format!("forced over {state}")
}

/// `standing` as one line, as every surface that shows an account prints it
/// (spec § Shown): `payment_expired since Nov 14, by operator: card expired`.
/// The date is UTC, with the year when it is not `now_ms`'s; a record with
/// no `since` (the default) is its state alone.
pub fn describe_standing(standing: &AccountStanding, now_ms: i64) -> String {
    use chrono::{Datelike as _, TimeZone as _};
    let mut text = standing.state.as_str().to_string();
    if standing.since_ms > 0 {
        if let Some(since) = chrono::Utc.timestamp_millis_opt(standing.since_ms).single() {
            let this_year = chrono::Utc.timestamp_millis_opt(now_ms).single().map(|now| now.year());
            let date = if this_year == Some(since.year()) {
                since.format("%b %-d").to_string()
            } else {
                since.format("%b %-d %Y").to_string()
            };
            text.push_str(&format!(" since {date}"));
        }
    }
    if let Some(source) = standing.source {
        text.push_str(&format!(", by {source}"));
    }
    if !standing.detail.is_empty() {
        text.push_str(&format!(": {}", standing.detail));
    }
    text
}

/// `standing` as the `standing` object of every `--json` surface (spec
/// § Shown): `state`, `detail`, `since_ms`, `source` and `actor`, each
/// present, `null` when the record has none.
pub fn standing_json(standing: &AccountStanding) -> serde_json::Value {
    let text = |value: &str| (!value.is_empty()).then(|| value.to_string());
    serde_json::json!({
        "state": standing.state.as_str(),
        "detail": text(&standing.detail),
        "since_ms": (standing.since_ms > 0).then_some(standing.since_ms),
        "source": standing.source.map(StandingSource::as_str),
        "actor": text(&standing.actor),
    })
}

/// Replace the `standing` table of the `index`-th account of an
/// `accounts.toml` document with `standing`, for an
/// [`edit_registry_document`] edit. Fails without touching the document when
/// the entry is missing or not a table.
fn write_standing(
    document: &mut toml_edit::Document,
    index: usize,
    standing: &AccountStanding,
) -> Result<()> {
    let item = standing_item(standing)?;
    let account = registry_document_account_mut(document, index).ok_or_else(|| {
        Error::Config(format!(
            "accounts.toml: account entry {index} is not a table; its standing cannot be written"
        ))
    })?;
    account.insert("standing", item);
    Ok(())
}

/// `standing` as the `[accounts.standing]` table a typed save writes: the
/// serde serialization (field order and spellings included), re-read as
/// format-preserving values. The table is built fresh rather than taken
/// from the parsed text, because a parsed table carries its position in
/// *that* text, and `toml_edit` orders tables by position when it prints a
/// document: a fresh table has none and prints right after its account.
fn standing_item(standing: &AccountStanding) -> Result<toml_edit::Item> {
    let text = toml::to_string(standing)?;
    let parsed: toml_edit::Document = text
        .parse()
        .map_err(|error| Error::Config(format!("re-read a standing record: {error}")))?;
    let mut table = toml_edit::Table::new();
    for (key, item) in parsed.iter() {
        let value = item.clone().into_value().map_err(|_| {
            Error::Config(format!("a standing record's `{key}` is not a TOML value"))
        })?;
        table.insert(key, toml_edit::Item::Value(value));
    }
    Ok(toml_edit::Item::Table(table))
}

/// Put the account `(name, agent)` back to `active`, with no detail, from
/// `source` (an `active` answer from the provider after `since`),
/// unconditionally. An active account is left alone. The operator's
/// `ah accounts enable` is [`enable_standing`], which refuses over a live
/// automatic read.
pub async fn clear_standing(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    source: StandingSource,
    actor: String,
    now_ms: i64,
) -> Result<StandingWrite> {
    set_standing(
        config,
        name,
        agent,
        StandingChange {
            state: StandingState::Active,
            detail: String::new(),
            source,
            actor,
        },
        now_ms,
    )
    .await
}

/// Merge the record a vault object carries into `account` (the registry
/// side of the vault view, [`crate::vault_account::project`]). Returns
/// whether the account's record changed.
pub fn apply_vault_standing(account: &mut Account, vault: Option<&AccountStanding>) -> bool {
    let merged = merge_standing(account.standing.as_ref(), vault);
    let changed = merged != account.standing;
    account.standing = merged;
    changed
}

/// Why an exchange with the hub did not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HubUnavailable(pub String);

/// The hub's side of [`share_standings`]: one exchange, the device's
/// records in, every record the hub stores after merging them out. The
/// production transport is [`HttpStandingHub`]; a caller with its own REST
/// client (and credential renewal) implements it over that.
#[async_trait::async_trait]
pub trait StandingHub: Send + Sync {
    /// `POST /api/v1/account-limits/standings`.
    async fn exchange(
        &self,
        outgoing: &AccountStandingsExchange,
    ) -> std::result::Result<AccountStandingsExchange, HubUnavailable>;
}

/// Whether the registry's records reached the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sharing {
    /// The hub stored them; `updated` names the accounts whose record the
    /// hub's answer changed here (`<agent>:<name>`).
    Shared {
        /// Accounts whose record changed from the hub's answer.
        updated: Vec<String>,
    },
    /// The hub could not be reached or refused: the records stay applied
    /// on this device and are sent again at the next exchange. `ah accounts
    /// disable|enable` exit with `3` on it.
    NotYetShared {
        /// Why, without any credential.
        reason: String,
    },
}

/// Exchange every non-default record of `config`'s registry with `hub` and
/// merge the hub's answer into the registry ([`merge_standing`]). Sending
/// every record each time is what makes a change made while the hub was
/// unreachable reach it at the next contact, and what restores a hub whose
/// database lost a row.
///
/// A record the hub answers for an account this registry does not list is
/// ignored, and so is one whose detail [`normalize_standing_detail`]
/// refuses (the hub validates what it stores, but the answer is read as
/// untrusted).
///
/// The registry lock is not held across the exchange (a slow or stalled hub
/// would make every other registry writer time out): the records are read,
/// the exchange runs unlocked, and the answer is merged under the lock
/// (`storage::edit_registry_document`) into the registry as it is then, so a write
/// made meanwhile is merged with, not lost.
pub async fn share_standings(config: &CredentialsConfig, hub: &dyn StandingHub) -> Result<Sharing> {
    let registry = load_registry(config).await?;
    let records: Vec<AccountStandingRecord> = registry
        .accounts
        .iter()
        .filter_map(|account| {
            let standing = account.standing.clone().filter(|standing| !standing.is_default())?;
            Some(AccountStandingRecord {
                account_id: standing_account_id(account.agent, &account.name),
                standing,
            })
        })
        .collect();
    let answer = match hub.exchange(&AccountStandingsExchange { records }).await {
        Ok(answer) => answer,
        Err(HubUnavailable(reason)) => return Ok(Sharing::NotYetShared { reason }),
    };
    let storable: Vec<&AccountStandingRecord> = answer
        .records
        .iter()
        .filter(|record| {
            let storable = normalize_standing_detail(&record.standing.detail)
                .is_ok_and(|detail| detail == record.standing.detail);
            if !storable {
                tracing::warn!(
                    account = %record.account_id,
                    "the hub answered a standing whose detail is not storable; ignored"
                );
            }
            storable
        })
        .collect();
    if storable.is_empty() {
        return Ok(Sharing::Shared {
            updated: Vec::new(),
        });
    }
    let edited = edit_registry_document(config, |registry, document| {
        // As in `set_standing`: refuse what `load_registry` refuses, and skip
        // the accounts its cleanup drops (they were not shared either).
        check_registry_as_loaded(registry)?;
        let mut updated = Vec::new();
        for (index, account) in registry.accounts.iter().enumerate() {
            if is_stale_account(account) {
                continue;
            }
            let account_id = standing_account_id(account.agent, &account.name);
            let merged = storable
                .iter()
                .filter(|record| record.account_id == account_id)
                .fold(account.standing.clone(), |merged, record| {
                    merge_standing(merged.as_ref(), Some(&record.standing))
                });
            if merged == account.standing {
                continue;
            }
            if let Some(merged) = &merged {
                write_standing(document, index, merged)?;
                updated.push(account_id);
            }
        }
        Ok::<_, Error>(updated)
    })
    .await?;
    // No registry file: nothing to merge into.
    let updated = edited.transpose()?.unwrap_or_default();
    Ok(Sharing::Shared { updated })
}

/// How long one exchange with the hub may take.
pub const HUB_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

/// [`StandingHub`] over HTTP: `POST {base}/api/v1/account-limits/standings`
/// with the hub's credential as the `Authorization` header value (`ApiKey
/// …` or `Bearer …`, as the account-limits sync uses).
#[derive(Clone)]
pub struct HttpStandingHub {
    http: reqwest::Client,
    url: url::Url,
    authorization: Option<String>,
}

impl std::fmt::Debug for HttpStandingHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpStandingHub")
            .field("url", &self.url.as_str())
            .field(
                "authorization",
                &self.authorization.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl HttpStandingHub {
    /// A hub at `base_url` (scheme, host and port; the route is appended),
    /// authenticated by `authorization`.
    pub fn new(base_url: &url::Url, authorization: Option<String>) -> Result<Self> {
        let url = base_url
            .join(&format!("/api/v1{ACCOUNT_STANDINGS_PATH}"))
            .map_err(|error| Error::Config(format!("the hub's standing route: {error}")))?;
        let http = reqwest::Client::builder()
            .timeout(HUB_EXCHANGE_TIMEOUT)
            .build()
            .map_err(|error| Error::Config(format!("an HTTP client for the hub: {error}")))?;
        Ok(Self {
            http,
            url,
            authorization,
        })
    }
}

#[async_trait::async_trait]
impl StandingHub for HttpStandingHub {
    async fn exchange(
        &self,
        outgoing: &AccountStandingsExchange,
    ) -> std::result::Result<AccountStandingsExchange, HubUnavailable> {
        let mut request = self.http.post(self.url.clone()).json(outgoing);
        if let Some(authorization) = &self.authorization {
            request = request.header(reqwest::header::AUTHORIZATION, authorization);
        }
        // The errors name the hub and the status, never the credential.
        let response = request
            .send()
            .await
            .map_err(|error| HubUnavailable(format!("the hub did not answer ({error})")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(HubUnavailable(format!("the hub answered {status}")));
        }
        response
            .json::<AccountStandingsExchange>()
            .await
            .map_err(|error| HubUnavailable(format!("the hub's answer did not parse ({error})")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;

    #[test]
    fn a_detail_is_one_short_secret_free_line() {
        let log = TestLog::new("standing_detail_validation");
        assert_eq!(normalize_standing_detail("").unwrap(), "");
        assert_eq!(
            normalize_standing_detail("  card expired, owner renews by the 20th ").unwrap(),
            "card expired, owner renews by the 20th"
        );
        let long = "x".repeat(MAX_STANDING_DETAIL_CHARS);
        assert_eq!(normalize_standing_detail(&long).unwrap(), long);
        let too_long = "y".repeat(MAX_STANDING_DETAIL_CHARS + 1);
        let error = normalize_standing_detail(&too_long).unwrap_err().to_string();
        log.append(&error);
        assert!(error.contains("at most 500"), "{error}");
        for bad in ["two\nlines", "tab\there", "bell\u{7}"] {
            let error = normalize_standing_detail(bad).unwrap_err().to_string();
            assert!(error.contains("one line"), "{bad:?}: {error}");
        }
        // Generated fixtures in the shapes of real keys; none is a secret.
        for secret in [
            "key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "use password = hunter2now",
            "token ghp_0123456789abcdefghijABCDEFGHIJ012345",
        ] {
            let error = normalize_standing_detail(secret).unwrap_err().to_string();
            log.append(&error);
            assert!(
                error.contains("must not hold a secret"),
                "{secret}: {error}"
            );
            assert!(
                !error.contains("hunter2"),
                "the refusal never echoes the value"
            );
        }
        // Ordinary prose, hyphenated phrases and dates are not secrets.
        for prose in [
            "payment method expired",
            "suspended-by-provider-billing-review-pending-until-2026-11-20",
            "renew at https://claude.ai/settings/billing",
        ] {
            assert_eq!(normalize_standing_detail(prose).unwrap(), prose);
        }
    }

    #[test]
    fn standing_of_an_account_without_a_record_is_active() {
        let _log = TestLog::new("standing_of_default");
        let account = Account::new("work".to_string(), AgentSoftware::Claude);
        let standing = standing_of(&account);
        assert!(standing.is_active());
        assert_eq!(standing.source, None);
        assert!(standing.is_default());
    }

    #[test]
    fn a_live_automatic_read_is_recent_automatic_and_not_active() {
        let _log = TestLog::new("standing_live_automatic_read");
        let hour = 60 * 60 * 1000;
        let now = 10 * hour;
        let suspended = |source, since_ms| AccountStanding {
            state: StandingState::Suspended,
            detail: String::new(),
            since_ms,
            source: Some(source),
            actor: String::new(),
        };
        for source in [
            StandingSource::UsageBody,
            StandingSource::Fault403,
            StandingSource::SecondChannel,
        ] {
            let live = live_automatic_read(&suspended(source, now - hour), now)
                .expect("a read one window old is live");
            assert_eq!(live.source, source);
            assert_eq!(live.state, StandingState::Suspended);
            assert_eq!(live.since_ms, now - hour);
            // A clock ahead of ours is live; one older than the window is not.
            assert!(live_automatic_read(&suspended(source, now + 5), now).is_some());
            assert!(live_automatic_read(&suspended(source, now - hour - 1), now).is_none());
        }
        // The operator's and the restore's records are never automatic.
        for source in [StandingSource::Operator, StandingSource::Restore] {
            assert!(live_automatic_read(&suspended(source, now), now).is_none());
        }
        let active = AccountStanding {
            state: StandingState::Active,
            ..suspended(StandingSource::UsageBody, now)
        };
        assert!(live_automatic_read(&active, now).is_none());
        assert!(live_automatic_read(&AccountStanding::default(), now).is_none());
        // Every refusing state is live; an automatic `unknown` is not (the
        // source could not say why, so `enable` proceeds without --force).
        for state in StandingState::OPERATOR_REASONS {
            let read = AccountStanding {
                state,
                ..suspended(StandingSource::UsageBody, now)
            };
            assert!(live_automatic_read(&read, now).is_some(), "{state}");
        }
        for source in [
            StandingSource::UsageBody,
            StandingSource::Fault403,
            StandingSource::SecondChannel,
        ] {
            let unknown = AccountStanding {
                state: StandingState::Unknown,
                ..suspended(source, now)
            };
            assert!(live_automatic_read(&unknown, now).is_none(), "{source}");
        }
    }

    #[test]
    fn a_standing_is_described_on_one_line() {
        let _log = TestLog::new("standing_describe");
        // 2026-11-14 09:00 UTC and a "now" two days later.
        let since = 1_794_646_800_000;
        let now = since + 2 * 24 * 60 * 60 * 1000;
        let record = AccountStanding {
            state: StandingState::PaymentExpired,
            detail: "card expired".to_string(),
            since_ms: since,
            source: Some(StandingSource::Operator),
            actor: "laptop/ops".to_string(),
        };
        assert_eq!(
            describe_standing(&record, now),
            "payment_expired since Nov 14, by operator: card expired"
        );
        assert_eq!(
            describe_standing(&record, now + 365 * 24 * 60 * 60 * 1000),
            "payment_expired since Nov 14 2026, by operator: card expired"
        );
        assert_eq!(
            describe_standing(&AccountStanding::default(), now),
            "active"
        );
        let json = standing_json(&record);
        assert_eq!(
            json,
            serde_json::json!({
                "state": "payment_expired",
                "detail": "card expired",
                "since_ms": since,
                "source": "operator",
                "actor": "laptop/ops",
            })
        );
        let json = standing_json(&AccountStanding::default());
        assert_eq!(json["state"], "active");
        for key in ["detail", "since_ms", "source", "actor"] {
            assert!(json[key].is_null(), "{key}: {json}");
        }
    }

    #[test]
    fn applying_a_vault_record_merges_it() {
        let _log = TestLog::new("standing_apply_vault");
        let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
        let suspended = AccountStanding {
            state: StandingState::Suspended,
            detail: String::new(),
            since_ms: 10,
            source: Some(StandingSource::Fault403),
            actor: String::new(),
        };
        assert!(apply_vault_standing(&mut account, Some(&suspended)));
        assert_eq!(account.standing.as_ref(), Some(&suspended));
        // An older active record does not win; applying again is a no-op.
        let older = AccountStanding {
            state: StandingState::Active,
            since_ms: 5,
            source: Some(StandingSource::Operator),
            ..AccountStanding::default()
        };
        assert!(!apply_vault_standing(&mut account, Some(&older)));
        assert!(!apply_vault_standing(&mut account, Some(&suspended)));
        assert!(!apply_vault_standing(&mut account, None));
        assert_eq!(account.standing.as_ref(), Some(&suspended));
    }

    /// The account event log lives in the credentials directory itself, so an
    /// event can be the first write into a store that does not exist yet. The
    /// directory it creates is owner-only even under the most permissive
    /// umask, where a default-mode `create_dir_all` left it 0777 (audit-mgr
    /// #638), and the log is 0600.
    #[cfg(unix)]
    #[test]
    fn the_first_event_creates_an_owner_only_credentials_dir_under_a_permissive_umask() {
        let log = TestLog::new("standing_event_log_creates_private_dir");
        crate::umask_test::run_under_umask(
            &log,
            "standing::tests::the_first_event_creates_an_owner_only_credentials_dir_under_a_permissive_umask",
            crate::umask_test::PERMISSIVE,
            || {
                use crate::umask_test::mode_of;
                use std::os::unix::fs::PermissionsExt as _;

                let home = tempfile::tempdir().unwrap();
                std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let config = CredentialsConfig {
                    ah_home_override: Some(home.path().to_path_buf()),
                    ..CredentialsConfig::default()
                };
                let event = StandingChangedEvent {
                    event: STANDING_CHANGED_EVENT.to_string(),
                    account: "codex:work".to_string(),
                    from: StandingState::Active,
                    to: StandingState::Disabled,
                    source: Some(StandingSource::Operator),
                    actor: "device/user".to_string(),
                    at: 0,
                };
                let runtime =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(append_standing_event(&config, &event)).unwrap();

                let dir_mode = mode_of(&config.storage_dir().unwrap());
                let log_mode = mode_of(&account_events_path(&config).unwrap());
                log.append(format!(
                    "credentials directory {dir_mode:o}, event log {log_mode:o}"
                ));
                assert_eq!(dir_mode, 0o700, "the credentials directory is {dir_mode:o}");
                assert_eq!(log_mode, 0o600, "the event log is {log_mode:o}");
            },
        );
    }
}
