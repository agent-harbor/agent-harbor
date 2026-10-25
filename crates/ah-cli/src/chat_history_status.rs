// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah chat-history status` (HBR7): whether history is syncing and what
//! needs attention.
//!
//! The output is specified in `specs/CLI/chat-history.md` § "ah chat-history
//! status" (the default view, "Needs attention", `--details` and the JSON),
//! and its data model in `specs/Chat-History-Sync-State.md` §7.1. In this
//! module a bare §7.1 is a section of that file.
//!
//! The work is split so that it can be tested without a store:
//! [`StatusData`] is everything the store and the profiles' `metadata.json`
//! say (read by `execute_status` in `chat_history_cmd.rs`), [`build_report`]
//! turns it into a [`StatusReport`] (the added JSON fields), and
//! [`render_text`] / [`render_details`] print it. Nothing here starts a
//! browser, contacts a provider or the vault, or decrypts a payload.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use agent_browser_profiles::SourceBrowserProfile;
use ah_local_db::chat_history::{
    AccountRekeyRecord, AccountSyncSummary, AccountThrottleRow, BackfillProfileStatus,
    ChatSessionCount, ChatStorageTotals, ConflictingConversation, SweepReason, SyncStatusBlock,
    email_of_account_key, parse_chat_timestamp,
};
use chrono::{DateTime, Local, Utc};
use serde::Serialize;

use crate::chat_history_staleness::{import_command, shell_quote};

/// The backfill providers, in the order every list of them is printed.
pub(crate) const PROVIDERS: [&str; 4] = ["chatgpt", "claude", "gemini", "grok"];

/// Most profiles a "Needs attention" line names before `and <m> more`.
const LISTED_PROFILES: usize = 6;

/// The remedy of conversations stored under two account emails: they come
/// from older releases, and `--details` lists them (`specs/CLI/chat-history.md`,
/// review note of 2026-10-23).
const OLDER_RELEASE_REMEDY: &str =
    "These come from an older release; see ah chat-history status --details";

/// The closing line of detail section 5 while it lists a group: the one-time
/// repair procedure for stores written by older releases. It is removed in
/// the revision that retires the procedure
/// (`specs/Chat-History-Attribution-Repair.md` §7).
const REPAIR_PROCEDURE_LINE: &str = "  Repair: the one-time procedure in specs/Chat-History-Attribution-Repair.md of the Agent Harbor repository";

/// The provider's display name.
pub(crate) fn display_name(provider: &str) -> &str {
    match provider {
        "chatgpt" => "ChatGPT",
        "claude" => "Claude",
        "gemini" => "Gemini",
        "grok" => "Grok",
        other => other,
    }
}

fn provider_rank(provider: &str) -> usize {
    PROVIDERS.iter().position(|p| *p == provider).unwrap_or(PROVIDERS.len())
}

/// What one managed profile's `metadata.json` on this device says (§7.1
/// "Profile attribution"; read-only, best effort).
#[derive(Debug, Clone, Default)]
pub(crate) struct ProfileMeta {
    /// `providerEmails`, lowercased.
    pub(crate) provider_emails: BTreeMap<String, String>,
    /// `sourceBrowserProfile`.
    pub(crate) source: Option<SourceBrowserProfile>,
}

impl ProfileMeta {
    /// Parse a `metadata.json` document. The top-level `email` is never read
    /// (Chat-History-Sync-State.md §4.1.1).
    pub(crate) fn from_json(value: &serde_json::Value) -> Self {
        let provider_emails = value
            .get("providerEmails")
            .and_then(|m| m.as_object())
            .map(|map| {
                map.iter()
                    .filter_map(|(provider, email)| {
                        let email = email.as_str()?.trim();
                        (!email.is_empty()).then(|| (provider.clone(), email.to_lowercase()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let source = value
            .get(agent_browser_profiles::SOURCE_BROWSER_PROFILE_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        Self {
            provider_emails,
            source,
        }
    }
}

/// Everything `status` reads, from the store and from `metadata.json`.
#[derive(Debug, Clone)]
pub(crate) struct StatusData {
    pub(crate) now: DateTime<Utc>,
    pub(crate) chat_counts: Vec<ChatSessionCount>,
    pub(crate) coding_sessions: u64,
    pub(crate) profiles: Vec<BackfillProfileStatus>,
    /// By profile name.
    pub(crate) metadata: BTreeMap<String, ProfileMeta>,
    pub(crate) account_sync: Vec<AccountSyncSummary>,
    /// `(provider, account_key)` of every `chat_sync_accounts` row.
    pub(crate) listed_accounts: BTreeSet<(String, String)>,
    pub(crate) throttles: Vec<AccountThrottleRow>,
    pub(crate) conflicts: Vec<ConflictingConversation>,
    /// The recorded automatic re-keys of email changes (`chat_account_rekeys`,
    /// Chat-History-Sync-State.md §4.1.2), newest first.
    pub(crate) rekeys: Vec<AccountRekeyRecord>,
    /// This device's host name (a source browser on another device takes the
    /// "re-import there" remedy).
    pub(crate) this_device: String,
    /// `ah desktop login-session` runs here (Linux only).
    pub(crate) login_session_available: bool,
}

// ===========================================================================
// The report (the JSON fields `status` adds)
// ===========================================================================

/// The per-account state counts (§7.1 "State counts").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StateCounts {
    pub(crate) up_to_date: u64,
    pub(crate) waiting: u64,
    pub(crate) empty: u64,
    pub(crate) failed: u64,
    pub(crate) unreadable: u64,
    pub(crate) not_yet_confirmed: u64,
}

/// Which entry of a provider block an account is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum AccountId {
    Email(String),
    /// Sessions (and rows) recorded without an email.
    NoAccount,
    /// Profiles no sweep or `metadata.json` attributes to an email.
    NotYetKnown,
}

impl AccountId {
    fn email(&self) -> Option<&str> {
        match self {
            Self::Email(email) => Some(email),
            Self::NoAccount | Self::NotYetKnown => None,
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Email(email) => email,
            Self::NoAccount => "(no account recorded)",
            Self::NotYetKnown => "(account not yet known)",
        }
    }
}

/// One account of a provider (`summary.accounts`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AccountEntry {
    pub(crate) provider: String,
    pub(crate) account_email: Option<String>,
    pub(crate) stored_conversations: u64,
    pub(crate) last_synced_at: Option<String>,
    pub(crate) profiles: Vec<String>,
    pub(crate) signed_in_profiles: u64,
    pub(crate) states: StateCounts,
    pub(crate) gone: u64,
    pub(crate) next_attempt_at: Option<String>,
    pub(crate) throttled_until: Option<String>,
    pub(crate) deferred_count: u64,
    pub(crate) confirmed: bool,
    #[serde(skip)]
    id: AccountId,
    /// Whether any sync row belongs to the account.
    #[serde(skip)]
    has_sync_rows: bool,
}

/// The newest successful sweep (`summary.lastSuccessfulSync`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LastSync {
    pub(crate) provider: String,
    pub(crate) account_email: Option<String>,
    pub(crate) profile_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusSummary {
    pub(crate) chat_conversations: u64,
    pub(crate) coding_sessions: u64,
    pub(crate) last_successful_sync_at: Option<String>,
    pub(crate) last_successful_sync: Option<LastSync>,
    pub(crate) accounts: Vec<AccountEntry>,
}

/// The browser a profile's cookies were imported from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BrowserRef {
    pub(crate) browser: String,
    pub(crate) profile: String,
}

/// One recorded `(provider, profile)` (`profiles`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProfileEntry {
    pub(crate) provider: String,
    pub(crate) profile_name: String,
    pub(crate) account_email: Option<String>,
    /// `sweep` (the newest sweep resolved it) or `metadata` (`providerEmails`).
    pub(crate) account_source: Option<&'static str>,
    pub(crate) browser: Option<BrowserRef>,
    pub(crate) last_outcome: Option<&'static str>,
    pub(crate) last_reason: Option<SweepReason>,
    pub(crate) last_outcome_at: Option<String>,
    pub(crate) last_success_at: Option<String>,
    pub(crate) timeout_secs: Option<u64>,
    pub(crate) throttled_until: Option<String>,
    pub(crate) deferred_count: u64,
    pub(crate) error_detail: Option<String>,
}

impl ProfileEntry {
    fn signed_in(&self) -> bool {
        matches!(self.last_outcome, Some("ok" | "partial" | "throttled"))
    }

    fn counted(&self) -> bool {
        self.last_outcome != Some("no-cookies")
    }
}

/// A profile as an attention entry names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProfileRef {
    pub(crate) profile_name: String,
    pub(crate) account_email: Option<String>,
    pub(crate) browser: Option<BrowserRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Remedy {
    pub(crate) text: String,
    /// The command line, with `<profile>` where it is one per profile.
    pub(crate) command: Option<String>,
}

/// One "Needs attention" group (`attention`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttentionGroup {
    pub(crate) kind: &'static str,
    /// `null` for the kinds grouped across providers (2 and 3).
    pub(crate) provider: Option<String>,
    pub(crate) count: u64,
    pub(crate) profiles: Vec<ProfileRef>,
    pub(crate) accounts: Vec<String>,
    pub(crate) until: Option<String>,
    pub(crate) timeout_secs: Option<u64>,
    pub(crate) remedy: Remedy,
    #[serde(skip)]
    first_line: String,
    #[serde(skip)]
    order: (u8, usize, String, u8, String),
}

/// The JSON fields `status` adds (`specs/CLI/chat-history.md` § "JSON").
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusReport {
    pub(crate) summary: StatusSummary,
    pub(crate) profiles: Vec<ProfileEntry>,
    pub(crate) attention: Vec<AttentionGroup>,
    pub(crate) conflicting_accounts: Vec<ConflictingConversation>,
    /// Detail section 8 and the JSON `accountRekeys`: never an attention entry.
    pub(crate) account_rekeys: Vec<AccountRekeyEntry>,
}

/// One recorded re-key, as `accountRekeys` lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AccountRekeyEntry {
    pub(crate) provider: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) rekeyed_at: String,
    pub(crate) profile_name: String,
    pub(crate) sessions_moved: u64,
    pub(crate) conversations_moved: u64,
    pub(crate) sessions_merged: u64,
}

// ===========================================================================
// Helpers
// ===========================================================================

/// `at` as RFC 3339 UTC with whole seconds, or as stored when it does not parse.
fn utc(at: &str) -> String {
    parse_chat_timestamp(at)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| at.to_string())
}

fn later(a: Option<String>, b: Option<&str>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let newer = match (parse_chat_timestamp(&a), parse_chat_timestamp(b)) {
                (Some(x), Some(y)) => y > x,
                _ => b > a.as_str(),
            };
            Some(if newer { b.to_string() } else { a })
        }
        (a, None) => a,
        (None, Some(b)) => Some(b.to_string()),
    }
}

/// Whether `at` is after `now`.
fn is_future(at: &str, now: DateTime<Utc>) -> bool {
    parse_chat_timestamp(at).is_some_and(|t| t > now)
}

/// A time as the text output prints it: local, `HH:MM` today, else
/// `YYYY-MM-DD HH:MM`.
pub(crate) fn local_time(at: &str, now: DateTime<Utc>) -> String {
    let Some(at) = parse_chat_timestamp(at) else {
        return at.to_string();
    };
    let at = at.with_timezone(&Local);
    if at.date_naive() == now.with_timezone(&Local).date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// Compare with runs of digits taken as numbers (`profile-3` before
/// `profile-12`), then bytewise.
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    fn chunks(s: &str) -> Vec<(bool, &str)> {
        let mut out = Vec::new();
        let mut start = 0;
        let bytes = s.as_bytes();
        while start < bytes.len() {
            let digit = bytes[start].is_ascii_digit();
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() == digit {
                end += 1;
            }
            out.push((digit, &s[start..end]));
            start = end;
        }
        out
    }
    let (ca, cb) = (chunks(a), chunks(b));
    for ((da, sa), (db, sb)) in ca.iter().zip(cb.iter()) {
        let ord = if *da && *db {
            let (ta, tb) = (sa.trim_start_matches('0'), sb.trim_start_matches('0'));
            ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
        } else {
            sa.cmp(sb)
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    ca.len().cmp(&cb.len()).then_with(|| a.cmp(b))
}

/// `<n> <singular|plural>`.
fn count(n: u64, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

/// A profile as attention lines show it: `<email> (<browser>, <name>)`,
/// `<name> (<browser>)` or `<name>`.
fn profile_label(profile: &ProfileRef) -> String {
    let browser = profile.browser.as_ref().map(|b| format!("{} \"{}\"", b.browser, b.profile));
    match (&profile.account_email, browser) {
        (Some(email), Some(browser)) => format!("{email} ({browser}, {})", profile.profile_name),
        (Some(email), None) => format!("{email} ({})", profile.profile_name),
        (None, Some(browser)) => format!("{} ({browser})", profile.profile_name),
        (None, None) => profile.profile_name.clone(),
    }
}

/// Sort by email (profiles without one last), then by name in natural order.
fn sort_profiles(profiles: &mut [ProfileRef]) {
    profiles.sort_by(|a, b| match (&a.account_email, &b.account_email) {
        (Some(x), Some(y)) => x.cmp(y).then_with(|| natural_cmp(&a.profile_name, &b.profile_name)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => natural_cmp(&a.profile_name, &b.profile_name),
    });
}

/// At most six labels, then `and <m> more`.
fn listed(labels: &[String]) -> String {
    if labels.len() <= LISTED_PROFILES {
        return labels.join(", ");
    }
    format!(
        "{} and {} more",
        labels[..LISTED_PROFILES].join(", "),
        labels.len() - LISTED_PROFILES
    )
}

fn names(profiles: &[ProfileRef]) -> Vec<String> {
    profiles.iter().map(|p| p.profile_name.clone()).collect()
}

// ===========================================================================
// Building the report
// ===========================================================================

/// The state counts and dates of one account's sync rows.
fn states_of(summary: Option<&AccountSyncSummary>) -> (StateCounts, u64, Option<String>) {
    match summary {
        Some(s) => (
            StateCounts {
                up_to_date: s.up_to_date,
                waiting: s.waiting,
                empty: s.empty,
                failed: s.failed,
                unreadable: s.unreadable,
                not_yet_confirmed: s.not_yet_confirmed,
            },
            s.gone,
            s.next_attempt_at.clone(),
        ),
        None => (StateCounts::default(), 0, None),
    }
}

/// The recorded `(provider, profile)` rows as `profiles` entries.
fn profile_entries(data: &StatusData) -> Vec<ProfileEntry> {
    let mut out: Vec<ProfileEntry> = data
        .profiles
        .iter()
        .filter(|p| PROVIDERS.contains(&p.provider.as_str()))
        .map(|p| {
            let meta = data.metadata.get(&p.profile_name);
            let swept = p.last_account_email.as_deref().map(str::trim).filter(|e| !e.is_empty());
            let recorded = meta.and_then(|m| m.provider_emails.get(&p.provider));
            let (account_email, account_source) = match (swept, recorded) {
                (Some(email), _) => (Some(email.to_lowercase()), Some("sweep")),
                (None, Some(email)) => (Some(email.clone()), Some("metadata")),
                (None, None) => (None, None),
            };
            let reason = p.effective_reason();
            ProfileEntry {
                provider: p.provider.clone(),
                profile_name: p.profile_name.clone(),
                account_email,
                account_source,
                browser: meta.and_then(|m| m.source.as_ref()).map(|s| BrowserRef {
                    browser: s.browser_id.clone(),
                    profile: s.display_name.clone(),
                }),
                last_outcome: p.effective_outcome(),
                last_reason: reason,
                last_outcome_at: p.last_outcome_at.as_deref().map(utc),
                last_success_at: p.last_success_at.as_deref().map(utc),
                timeout_secs: p.last_timeout_secs,
                throttled_until: p.throttled_until.as_deref().map(utc),
                deferred_count: p.deferred_count,
                error_detail: p.last_error_detail.clone(),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        provider_rank(&a.provider)
            .cmp(&provider_rank(&b.provider))
            .then_with(|| natural_cmp(&a.profile_name, &b.profile_name))
    });
    out
}

/// The accounts of every provider (§7.1 "Accounts"), in block order.
fn account_entries(data: &StatusData, profiles: &[ProfileEntry]) -> Vec<AccountEntry> {
    let mut stored: BTreeMap<(String, AccountId), u64> = BTreeMap::new();
    let mut ids: BTreeSet<(String, AccountId)> = BTreeSet::new();
    for c in &data.chat_counts {
        let id = c.account_email.clone().map_or(AccountId::NoAccount, AccountId::Email);
        *stored.entry((c.provider.clone(), id.clone())).or_default() += c.sessions;
        ids.insert((c.provider.clone(), id));
    }
    let sync_id = |key: &str| {
        email_of_account_key(key).map_or(AccountId::NoAccount, |e| AccountId::Email(e.to_string()))
    };
    let mut sync: BTreeMap<(String, AccountId), &AccountSyncSummary> = BTreeMap::new();
    for s in &data.account_sync {
        let id = sync_id(&s.account_key);
        ids.insert((s.provider.clone(), id.clone()));
        sync.insert((s.provider.clone(), id), s);
    }
    for (provider, key) in &data.listed_accounts {
        if PROVIDERS.contains(&provider.as_str()) {
            ids.insert((provider.clone(), sync_id(key)));
        }
    }
    let attributed =
        |p: &ProfileEntry| p.account_email.clone().map_or(AccountId::NotYetKnown, AccountId::Email);
    for p in profiles.iter().filter(|p| p.counted()) {
        ids.insert((p.provider.clone(), attributed(p)));
    }
    let mut out = Vec::new();
    for (provider, id) in ids {
        if !PROVIDERS.contains(&provider.as_str()) {
            continue;
        }
        let mine: Vec<&ProfileEntry> = profiles
            .iter()
            .filter(|p| p.provider == provider && p.counted() && attributed(p) == id)
            .collect();
        let mut profile_names: Vec<String> = mine.iter().map(|p| p.profile_name.clone()).collect();
        profile_names.sort_by(|a, b| natural_cmp(a, b));
        let summary = sync.get(&(provider.clone(), id.clone())).copied();
        let (states, gone, next_attempt_at) = states_of(summary);
        let last_success =
            mine.iter().fold(None, |acc, p| later(acc, p.last_success_at.as_deref()));
        let last_synced_at = last_success
            .or_else(|| summary.and_then(|s| s.newest_fetched_at.clone()))
            .map(|at| utc(&at));
        let (throttled_until, deferred_count) = match id.email() {
            Some(email) => data
                .throttles
                .iter()
                .find(|t| {
                    t.provider == provider
                        && email_of_account_key(&t.account_key) == Some(email)
                        && t.throttled_until.as_deref().is_some_and(|u| is_future(u, data.now))
                })
                .map_or((None, 0), |t| {
                    (t.throttled_until.as_deref().map(utc), t.deferred_count)
                }),
            None => (None, 0),
        };
        let confirmed = match id.email() {
            Some(email) => {
                data.listed_accounts.contains(&(provider.clone(), format!("email:{email}")))
                    || data.profiles.iter().any(|p| {
                        p.provider == provider
                            && p.last_account_email
                                .as_deref()
                                .is_some_and(|e| e.trim().eq_ignore_ascii_case(email))
                    })
            }
            None => false,
        };
        out.push(AccountEntry {
            stored_conversations: stored.get(&(provider.clone(), id.clone())).copied().unwrap_or(0),
            account_email: id.email().map(str::to_string),
            last_synced_at,
            signed_in_profiles: mine.iter().filter(|p| p.signed_in()).count() as u64,
            profiles: profile_names,
            states,
            gone,
            next_attempt_at: next_attempt_at.map(|at| utc(&at)),
            throttled_until,
            deferred_count,
            confirmed,
            has_sync_rows: summary.is_some(),
            id,
            provider,
        });
    }
    out.sort_by(|a, b| {
        provider_rank(&a.provider)
            .cmp(&provider_rank(&b.provider))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// How a profile signs in again (`specs/CLI/chat-history.md`, "The sign-in
/// remedy").
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SignIn {
    /// `ah desktop login-session` (Linux).
    LoginSession,
    /// Re-import from the source browser on this device.
    Reimport,
    /// Re-import on the device that holds the source browser.
    ReimportOn(String),
    /// Import from a browser, chosen interactively (not Linux, no source).
    ImportInteractive,
}

fn sign_in_form(data: &StatusData, meta: Option<&ProfileMeta>) -> SignIn {
    match meta.and_then(|m| m.source.as_ref()) {
        Some(source) => match source.device.as_deref().map(str::trim) {
            Some(device) if !device.is_empty() && device != data.this_device => {
                SignIn::ReimportOn(device.to_string())
            }
            _ => SignIn::Reimport,
        },
        None if data.login_session_available => SignIn::LoginSession,
        None => SignIn::ImportInteractive,
    }
}

/// The sign-in command of a group: literal for one profile, with
/// `<profile>` (and the source placeholders) for two or more.
fn sign_in_command(
    form: &SignIn,
    provider: &str,
    group: &[ProfileRef],
    data: &StatusData,
) -> String {
    let one = (group.len() == 1).then(|| &group[0]);
    match form {
        SignIn::LoginSession => format!(
            "ah desktop login-session --service {provider} --profile {}",
            one.map_or("<profile>".to_string(), |p| shell_quote(&p.profile_name))
        ),
        SignIn::ImportInteractive => format!(
            "ah browser-profiles import-cookies --profile {}",
            one.map_or("<profile>".to_string(), |p| shell_quote(&p.profile_name))
        ),
        SignIn::Reimport | SignIn::ReimportOn(_) => {
            match one.and_then(|p| {
                data.metadata
                    .get(&p.profile_name)
                    .and_then(|m| m.source.as_ref())
                    .map(|s| (p, s))
            }) {
                Some((p, source)) => import_command(&p.profile_name, source),
                None => "ah browser-profiles import-cookies --profile <profile> --from \
                         \"<browser>:<source profile>\""
                    .to_string(),
            }
        }
    }
}

/// The remedy line of a sign-in group of kind 4 (`signed-out`) or 5
/// (`account-unknown`).
fn sign_in_remedy(
    kind5: bool,
    form: &SignIn,
    provider: &str,
    group: &[ProfileRef],
    data: &StatusData,
) -> Remedy {
    let command = sign_in_command(form, provider, group, data);
    let many = group.len() > 1;
    let lead = match (form, kind5, many) {
        (SignIn::LoginSession, false, true) => "Sign in to each: ".to_string(),
        (SignIn::LoginSession, false, false) => "Sign in: ".to_string(),
        (SignIn::LoginSession, true, _) => {
            "Run the backfill again; if it persists, sign in again: ".to_string()
        }
        (SignIn::Reimport, false, true) => "Re-import each from its browser: ".to_string(),
        (SignIn::Reimport, false, false) => "Re-import from its browser: ".to_string(),
        (SignIn::Reimport, true, _) => {
            "Run the backfill again; if it persists, re-import from its browser: ".to_string()
        }
        (SignIn::ReimportOn(device), false, _) => format!("Re-import on {device}: "),
        (SignIn::ReimportOn(device), true, _) => {
            format!("Run the backfill again; if it persists, re-import on {device}: ")
        }
        (SignIn::ImportInteractive, false, true) => "Import each from a browser: ".to_string(),
        (SignIn::ImportInteractive, false, false) => "Import from a browser: ".to_string(),
        (SignIn::ImportInteractive, true, _) => {
            "Run the backfill again; if it persists, import from a browser: ".to_string()
        }
    };
    let tail = match form {
        SignIn::ReimportOn(_) => ", then ah credentials push there and ah credentials pull here",
        _ => "",
    };
    Remedy {
        text: format!("{lead}{command}{tail}"),
        command: Some(command),
    }
}

/// The attention kinds of the reasons (the table's numbers).
fn kind_number(kind: &str) -> u8 {
    match kind {
        "account-email-changed" => 1,
        "conflicting-accounts" => 2,
        "unconfirmed-account" => 3,
        "signed-out" => 4,
        "account-unknown" => 5,
        "browser-unreachable" => 6,
        "timed-out" => 7,
        "listing-failed" => 8,
        "store-error" => 9,
        "host-error" => 10,
        "unreadable" => 11,
        "throttled" => 12,
        _ => 13,
    }
}

#[allow(clippy::too_many_arguments)]
fn group(
    kind: &'static str,
    provider: Option<&str>,
    count: u64,
    profiles: Vec<ProfileRef>,
    accounts: Vec<String>,
    until: Option<String>,
    timeout_secs: Option<u64>,
    first_line: String,
    remedy: Remedy,
    sub: u8,
) -> AttentionGroup {
    let first_email = profiles
        .iter()
        .find_map(|p| p.account_email.clone())
        .or_else(|| accounts.first().cloned())
        .unwrap_or_default();
    let order = (
        kind_number(kind),
        provider.map_or(0, provider_rank),
        first_email,
        sub,
        first_line.clone(),
    );
    AttentionGroup {
        kind,
        provider: provider.map(str::to_string),
        count,
        profiles,
        accounts,
        until,
        timeout_secs,
        remedy,
        first_line,
        order,
    }
}

fn profile_ref(p: &ProfileEntry) -> ProfileRef {
    ProfileRef {
        profile_name: p.profile_name.clone(),
        account_email: p.account_email.clone(),
        browser: p.browser.clone(),
    }
}

/// `<n> <Provider> profile is` / `profiles are`.
fn profiles_are(n: usize, provider: &str) -> String {
    let p = display_name(provider);
    if n == 1 {
        format!("1 {p} profile is")
    } else {
        format!("{n} {p} profiles are")
    }
}

/// `<n> <Provider> profile:` / `profiles:`.
fn profiles_colon(n: usize, provider: &str) -> String {
    format!(
        "{}:",
        count(
            n as u64,
            &format!("{} profile", display_name(provider)),
            &format!("{} profiles", display_name(provider))
        )
    )
}

/// The "Needs attention" groups, in the table's order.
fn attention_groups(
    data: &StatusData,
    profiles: &[ProfileEntry],
    accounts: &[AccountEntry],
) -> Vec<AttentionGroup> {
    let mut groups = Vec::new();

    // 3. Unconfirmed accounts that hold sessions, by email across providers.
    let unconfirmed: BTreeSet<(String, String)> = accounts
        .iter()
        .filter(|a| !a.confirmed && a.stored_conversations > 0)
        .filter_map(|a| a.account_email.clone().map(|e| (a.provider.clone(), e)))
        .collect();
    let mut by_email: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
    for a in accounts {
        if let Some(email) = &a.account_email {
            if unconfirmed.contains(&(a.provider.clone(), email.clone())) {
                by_email
                    .entry(email.clone())
                    .or_default()
                    .push((a.provider.clone(), a.stored_conversations));
            }
        }
    }
    for (email, per_provider) in by_email {
        let total: u64 = per_provider.iter().map(|(_, n)| n).sum();
        let mut via: Vec<String> = data
            .chat_counts
            .iter()
            .filter(|c| {
                c.account_email.as_deref() == Some(email.as_str())
                    && unconfirmed.contains(&(c.provider.clone(), email.clone()))
            })
            .map(|c| c.profile_name.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        via.sort_by(|a, b| natural_cmp(a, b));
        let breakdown = per_provider
            .iter()
            .map(|(p, n)| format!("{} {n}", display_name(p)))
            .collect::<Vec<_>>()
            .join(", ");
        let first_line = format!(
            "{} stored under {email}, which no backfill has confirmed ({breakdown}; recorded via {})",
            if total == 1 {
                "1 conversation is".to_string()
            } else {
                format!("{total} conversations are")
            },
            listed(&via)
        );
        let command = format!(
            "ah chat-history list --browser-profile {}",
            shell_quote(&email)
        );
        groups.push(group(
            "unconfirmed-account",
            None,
            total,
            Vec::new(),
            vec![email],
            None,
            None,
            first_line,
            Remedy {
                text: format!("If you don't recognise it: {command}"),
                command: Some(command),
            },
            0,
        ));
    }

    // 2. Conversations under two emails, by email set across providers; a
    // conversation with a session under an unconfirmed email is in kind 3.
    let mut by_set: BTreeMap<Vec<String>, BTreeMap<String, u64>> = BTreeMap::new();
    for conflict in &data.conflicts {
        let emails = conflict.emails();
        if emails
            .iter()
            .any(|e| unconfirmed.contains(&(conflict.provider.clone(), e.clone())))
        {
            continue;
        }
        *by_set
            .entry(emails.into_iter().collect())
            .or_default()
            .entry(conflict.provider.clone())
            .or_default() += 1;
    }
    for (emails, per_provider) in by_set {
        let total: u64 = per_provider.values().sum();
        let mut providers: Vec<(&String, &u64)> = per_provider.iter().collect();
        providers.sort_by_key(|(p, _)| provider_rank(p));
        let breakdown = providers
            .iter()
            .map(|(p, n)| format!("{} {n}", display_name(p)))
            .collect::<Vec<_>>()
            .join(", ");
        let first_line = format!(
            "{} stored under two account emails ({breakdown}): {}",
            if total == 1 {
                "1 conversation is".to_string()
            } else {
                format!("{total} conversations are")
            },
            emails.join(", ")
        );
        groups.push(group(
            "conflicting-accounts",
            None,
            total,
            Vec::new(),
            emails,
            None,
            None,
            first_line,
            Remedy {
                text: OLDER_RELEASE_REMEDY.to_string(),
                command: Some("ah chat-history status --details".to_string()),
            },
            0,
        ));
    }

    // Profile kinds, per provider.
    for provider in PROVIDERS {
        let of = |reason: SweepReason| -> Vec<&ProfileEntry> {
            profiles
                .iter()
                .filter(|p| p.provider == provider && p.last_reason == Some(reason))
                .collect()
        };

        // 1. An email change: grouped by (old, new).
        let mut changes: BTreeMap<(Option<String>, Option<String>), Vec<ProfileRef>> =
            BTreeMap::new();
        for p in of(SweepReason::AccountEmailChanged) {
            let new = p.account_email.clone().filter(|_| p.account_source == Some("sweep"));
            let old = data
                .metadata
                .get(&p.profile_name)
                .and_then(|m| m.provider_emails.get(provider))
                .filter(|old| Some(*old) != new.as_ref())
                .cloned();
            changes.entry((old, new)).or_default().push(profile_ref(p));
        }
        for ((old, new), mut members) in changes {
            sort_profiles(&mut members);
            let who = listed(&names(&members));
            let new_label = new.clone().unwrap_or_else(|| "another email".to_string());
            let first_line = match &old {
                Some(old) => format!(
                    "{} account {old} now reports the email {new_label} ({who}); nothing is synced for it",
                    display_name(provider)
                ),
                None => format!(
                    "A {} account now reports the email {new_label} ({who}); nothing is synced for it",
                    display_name(provider)
                ),
            };
            let accounts = old.iter().chain(new.iter()).cloned().collect();
            groups.push(group(
                "account-email-changed",
                Some(provider),
                members.len() as u64,
                members,
                accounts,
                None,
                None,
                first_line,
                Remedy {
                    // The match was ambiguous, so §4.1.2 did not re-key it.
                    text: format!(
                        "It could not be moved to {new_label} automatically: the store's records of this account are ambiguous; see ah chat-history status --details"
                    ),
                    command: Some("ah chat-history status --details".to_string()),
                },
                0,
            ));
        }

        // 4 and 5. Signed out, or signed in to an account the provider did
        // not name: one group per sign-in form.
        for (kind, reason) in [
            ("signed-out", SweepReason::SignedOut),
            ("account-unknown", SweepReason::AccountUnknown),
        ] {
            let mut forms: BTreeMap<SignIn, Vec<ProfileRef>> = BTreeMap::new();
            for p in of(reason) {
                forms
                    .entry(sign_in_form(data, data.metadata.get(&p.profile_name)))
                    .or_default()
                    .push(profile_ref(p));
            }
            for (sub, (form, mut members)) in forms.into_iter().enumerate() {
                sort_profiles(&mut members);
                let labels: Vec<String> = members.iter().map(profile_label).collect();
                let first_line = if kind == "signed-out" {
                    format!(
                        "{} signed out: {}",
                        profiles_are(members.len(), provider),
                        listed(&labels)
                    )
                } else {
                    format!(
                        "{} signed in, but the provider did not name the account: {}",
                        profiles_are(members.len(), provider),
                        listed(&labels)
                    )
                };
                let remedy =
                    sign_in_remedy(kind == "account-unknown", &form, provider, &members, data);
                groups.push(group(
                    kind,
                    Some(provider),
                    members.len() as u64,
                    members,
                    Vec::new(),
                    None,
                    None,
                    first_line,
                    remedy,
                    u8::try_from(sub).unwrap_or(u8::MAX),
                ));
            }
        }

        // 6 to 10. Retries: one group per remedy command.
        for (kind, reason) in [
            ("browser-unreachable", SweepReason::BrowserUnreachable),
            ("timed-out", SweepReason::TimedOut),
            ("listing-failed", SweepReason::ListingFailed),
            ("store-error", SweepReason::StoreError),
            ("host-error", SweepReason::HostError),
        ] {
            // `timed-out` takes `--timeout <2 × limit>`, so its limit splits
            // groups; the others share one remedy whatever their limit.
            let mut by_limit: BTreeMap<Option<u64>, Vec<&ProfileEntry>> = BTreeMap::new();
            for p in of(reason) {
                let key = if reason == SweepReason::TimedOut {
                    p.timeout_secs
                } else {
                    None
                };
                by_limit.entry(key).or_default().push(p);
            }
            for (_, entries) in by_limit {
                let limit = entries.iter().filter_map(|p| p.timeout_secs).max();
                let mut members: Vec<ProfileRef> = entries.iter().map(|p| profile_ref(p)).collect();
                sort_profiles(&mut members);
                let labels: Vec<String> = members.iter().map(profile_label).collect();
                let list = names(&members).join(",");
                let lead = profiles_colon(members.len(), provider);
                let (what, remedy) = match reason {
                    SweepReason::BrowserUnreachable => {
                        let command = format!(
                            "ah chat-history backfill --service {provider} --browser-profile {list}"
                        );
                        (
                            format!(
                                "couldn't start or connect to the browser{}",
                                limit.map(|s| format!(" ({s}s limit)")).unwrap_or_default()
                            ),
                            Remedy {
                                text: format!("Retry: {command}; if it persists: ah health"),
                                command: Some(command),
                            },
                        )
                    }
                    SweepReason::TimedOut => {
                        let command = format!(
                            "ah chat-history backfill --service {provider} --browser-profile {list}{}",
                            limit
                                .map(|s| format!(" --timeout {}", s.saturating_mul(2)))
                                .unwrap_or_default()
                        );
                        (
                            match limit {
                                Some(s) => format!("the backfill did not finish within {s}s"),
                                None => "the backfill did not finish in time".to_string(),
                            },
                            Remedy {
                                text: format!("Retry with more time: {command}"),
                                command: Some(command),
                            },
                        )
                    }
                    SweepReason::ListingFailed => {
                        let command = format!(
                            "ah chat-history backfill --service {provider} --browser-profile {list}"
                        );
                        (
                            "the provider did not return the conversation list".to_string(),
                            Remedy {
                                text: format!("Retry later: {command}"),
                                command: Some(command),
                            },
                        )
                    }
                    _ => (
                        if reason == SweepReason::StoreError {
                            "the history store could not be read or written".to_string()
                        } else {
                            "the backfill failed".to_string()
                        },
                        Remedy {
                            text: "See ah chat-history status --details".to_string(),
                            command: Some("ah chat-history status --details".to_string()),
                        },
                    ),
                };
                let first_line = format!("{lead} {what}: {}", listed(&labels));
                groups.push(group(
                    kind,
                    Some(provider),
                    members.len() as u64,
                    members,
                    Vec::new(),
                    None,
                    limit,
                    first_line,
                    remedy,
                    0,
                ));
            }
        }

        // 11. Unreadable conversations, over the provider's accounts.
        let unreadable: Vec<&AccountEntry> = accounts
            .iter()
            .filter(|a| a.provider == provider && a.states.unreadable > 0)
            .collect();
        if !unreadable.is_empty() {
            let total: u64 = unreadable.iter().map(|a| a.states.unreadable).sum();
            let emails: Vec<String> = unreadable.iter().map(|a| a.id.label().to_string()).collect();
            let command =
                format!("ah chat-history backfill --service {provider} --retry-unreadable");
            let first_line = format!(
                "{} of {} could not be read after 5 attempts",
                count(
                    total,
                    &format!("{} conversation", display_name(provider)),
                    &format!("{} conversations", display_name(provider))
                ),
                emails.join(", ")
            );
            groups.push(group(
                "unreadable",
                Some(provider),
                total,
                Vec::new(),
                unreadable.iter().filter_map(|a| a.account_email.clone()).collect(),
                None,
                None,
                first_line,
                Remedy {
                    text: format!("Try them again: {command}"),
                    command: Some(command),
                },
                0,
            ));
        }

        // 12. Throttled accounts whose window is still open.
        let mut throttled: BTreeMap<Option<String>, Vec<&ProfileEntry>> = BTreeMap::new();
        for p in of(SweepReason::Throttled) {
            throttled.entry(p.account_email.clone()).or_default().push(p);
        }
        for (email, members) in throttled {
            let account = accounts.iter().find(|a| {
                a.provider == provider && a.account_email == email && a.throttled_until.is_some()
            });
            let until = account.and_then(|a| a.throttled_until.clone()).or_else(|| {
                members
                    .iter()
                    .filter_map(|p| p.throttled_until.clone())
                    .filter(|u| is_future(u, data.now))
                    .max()
            });
            let Some(until) = until else {
                // The window has passed: the next backfill resumes.
                continue;
            };
            let deferred = account.map_or_else(
                || members.iter().map(|p| p.deferred_count).sum(),
                |a| a.deferred_count,
            );
            let mut refs: Vec<ProfileRef> = members.iter().map(|p| profile_ref(p)).collect();
            sort_profiles(&mut refs);
            let at = local_time(&until, data.now);
            let first_line = format!(
                "{} account {} is rate-limited until {at} ({}); {} deferred",
                display_name(provider),
                email.as_deref().unwrap_or("(account not yet known)"),
                listed(&names(&refs)),
                count(deferred, "conversation", "conversations")
            );
            groups.push(group(
                "throttled",
                Some(provider),
                refs.len() as u64,
                refs,
                email.into_iter().collect(),
                Some(until),
                None,
                first_line,
                Remedy {
                    text: format!("Nothing to do: the next backfill after {at} resumes"),
                    command: None,
                },
                0,
            ));
        }
    }

    groups.sort_by(|a, b| a.order.cmp(&b.order));
    groups
}

/// Build the report from what the store and the profiles say.
pub(crate) fn build_report(data: &StatusData) -> StatusReport {
    let profiles = profile_entries(data);
    let accounts = account_entries(data, &profiles);
    let attention = attention_groups(data, &profiles, &accounts);
    let last = profiles.iter().filter(|p| p.last_success_at.is_some()).max_by(|a, b| {
        let at = |p: &ProfileEntry| p.last_success_at.as_deref().and_then(parse_chat_timestamp);
        at(a).cmp(&at(b))
    });
    StatusReport {
        summary: StatusSummary {
            chat_conversations: data.chat_counts.iter().map(|c| c.sessions).sum(),
            coding_sessions: data.coding_sessions,
            last_successful_sync_at: last.and_then(|p| p.last_success_at.clone()),
            last_successful_sync: last.map(|p| LastSync {
                provider: p.provider.clone(),
                account_email: p.account_email.clone(),
                profile_name: p.profile_name.clone(),
            }),
            accounts,
        },
        profiles,
        attention,
        conflicting_accounts: data.conflicts.clone(),
        account_rekeys: data
            .rekeys
            .iter()
            .map(|r| AccountRekeyEntry {
                provider: r.provider.clone(),
                from: r.from_email().to_string(),
                to: r.to_email().to_string(),
                rekeyed_at: utc(&r.rekeyed_at),
                profile_name: r.profile_name.clone(),
                sessions_moved: r.sessions_moved,
                conversations_moved: r.conversations_moved,
                sessions_merged: r.sessions_merged,
            })
            .collect(),
    }
}

// ===========================================================================
// Text
// ===========================================================================

/// The default view (header, provider blocks, "Needs attention").
pub(crate) fn render_text(report: &StatusReport, data: &StatusData) -> String {
    let now = data.now;
    let mut out = String::new();
    let summary = &report.summary;
    let accounts: BTreeSet<(String, Option<String>)> = data
        .chat_counts
        .iter()
        .filter(|c| c.sessions > 0)
        .map(|c| (c.provider.clone(), c.account_email.clone()))
        .collect();
    out.push_str(&format!(
        "Chat history: {} from {}",
        count(summary.chat_conversations, "conversation", "conversations"),
        count(accounts.len() as u64, "account", "accounts")
    ));
    if summary.coding_sessions > 0 {
        out.push_str(&format!(
            ", {}",
            count(summary.coding_sessions, "coding session", "coding sessions")
        ));
    }
    out.push('\n');
    match (
        &summary.last_successful_sync_at,
        &summary.last_successful_sync,
    ) {
        (Some(at), Some(last)) => out.push_str(&format!(
            "Last successful sync: {} ({}, {})\n",
            local_time(at, now),
            display_name(&last.provider),
            last.account_email.as_deref().unwrap_or(&last.profile_name)
        )),
        _ => out.push_str("Last successful sync: never\n"),
    }

    for provider in PROVIDERS {
        let entries: Vec<&AccountEntry> =
            summary.accounts.iter().filter(|a| a.provider == provider).collect();
        if entries.is_empty() {
            continue;
        }
        out.push('\n');
        out.push_str(display_name(provider));
        out.push('\n');
        for a in entries {
            out.push_str(&format!(
                "  {}   {}   {}\n",
                a.id.label(),
                count(a.stored_conversations, "conversation", "conversations"),
                a.last_synced_at.as_deref().map_or("last synced: unknown".to_string(), |at| {
                    format!("last synced {}", local_time(at, now))
                })
            ));
            let mut parts = Vec::new();
            if a.profiles.is_empty() {
                parts.push("no profile signed in to it".to_string());
            } else {
                parts.push(format!(
                    "signed in on {} of {}",
                    a.signed_in_profiles,
                    count(a.profiles.len() as u64, "profile", "profiles")
                ));
            }
            if a.has_sync_rows {
                let s = &a.states;
                if s.up_to_date > 0 {
                    parts.push(format!("{} up to date", s.up_to_date));
                }
                if s.waiting > 0 {
                    parts.push(format!("{} waiting to be read", s.waiting));
                }
                if s.empty > 0 {
                    parts.push(format!("{} empty", s.empty));
                }
                if s.failed > 0 {
                    parts.push(match &a.next_attempt_at {
                        Some(next) => {
                            format!(
                                "{} failed, retrying after {}",
                                s.failed,
                                local_time(next, now)
                            )
                        }
                        None => format!("{} failed", s.failed),
                    });
                }
                if s.unreadable > 0 {
                    parts.push(format!("{} unreadable", s.unreadable));
                }
                if s.not_yet_confirmed > 0 {
                    parts.push(format!(
                        "{} not yet confirmed by a listing",
                        s.not_yet_confirmed
                    ));
                }
                if a.gone > 0 {
                    parts.push(format!("{} deleted at the provider (kept here)", a.gone));
                }
            }
            out.push_str(&format!("    {}\n", parts.join(" · ")));
            if let Some(until) = &a.throttled_until {
                out.push_str(&format!(
                    "    rate-limited until {}; {} deferred\n",
                    local_time(until, now),
                    count(a.deferred_count, "conversation", "conversations")
                ));
            }
        }
    }

    out.push('\n');
    if report.attention.is_empty() {
        out.push_str("Nothing needs attention.\n");
    } else {
        out.push_str(&format!("Needs attention ({})\n", report.attention.len()));
        for (i, g) in report.attention.iter().enumerate() {
            let number = format!("{}. ", i + 1);
            out.push_str(&format!("  {number}{}\n", g.first_line));
            out.push_str(&format!(
                "  {}{}\n",
                " ".repeat(number.len()),
                g.remedy.text
            ));
        }
    }
    out
}

/// How the detail view names each block's account context: `default`, or
/// `account <n>` (ChatGPT) / `workspace <n>` (Claude organizations), numbered
/// per account, never the context id itself; rows no listing has named are
/// `not yet seen in a listing`.
pub(crate) fn sync_context_labels(blocks: &[SyncStatusBlock]) -> Vec<String> {
    let mut numbered: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for block in blocks {
        if let Some(context) = block.account_context.as_deref().filter(|c| *c != "default") {
            let entry =
                numbered.entry((block.provider.clone(), block.account.clone())).or_default();
            if !entry.iter().any(|c| c == context) {
                entry.push(context.to_string());
            }
        }
    }
    blocks
        .iter()
        .map(|block| match block.account_context.as_deref() {
            None => "not yet seen in a listing".to_string(),
            Some("default") => "default".to_string(),
            Some(context) => {
                let n = numbered
                    .get(&(block.provider.clone(), block.account.clone()))
                    .and_then(|contexts| contexts.iter().position(|c| c == context))
                    .map_or(0, |i| i + 1);
                let kind = if block.provider == "claude" {
                    "workspace"
                } else {
                    "account"
                };
                format!("{kind} {n}")
            }
        })
        .collect()
}

/// The store internals `--details` prints after the default view.
pub(crate) struct DetailData<'a> {
    pub(crate) storage: &'a [ChatStorageTotals],
    pub(crate) fts_documents: Option<usize>,
    pub(crate) fts_covered_up_to: Option<&'a str>,
    pub(crate) sync_blocks: &'a [SyncStatusBlock],
    pub(crate) merged_duplicates:
        &'a BTreeMap<String, ah_local_db::chat_history::ProviderMergeCounts>,
}

/// The detail view: its sections, in order (the eighth only when a re-key is
/// recorded).
pub(crate) fn render_details(
    report: &StatusReport,
    data: &StatusData,
    d: &DetailData<'_>,
) -> String {
    let now = data.now;
    let mut out = String::from("Details\n");

    out.push_str("\nStorage\n");
    let total: u64 = d.storage.iter().map(|t| t.sessions).sum();
    let unc: u64 = d.storage.iter().map(|t| t.payload_uncompressed_bytes).sum();
    let stored: u64 = d.storage.iter().map(|t| t.payload_compressed_bytes).sum();
    out.push_str(&format!("  Total sessions: {total}\n"));
    out.push_str(&format!(
        "  Payload bytes: {unc} uncompressed, {stored} stored (zstd + AEAD)\n"
    ));
    for t in d.storage {
        out.push_str(&format!(
            "  {:<8} payload {} / {}   raw source ({} of {} sessions) {} / {}\n",
            t.provider,
            t.payload_uncompressed_bytes,
            t.payload_compressed_bytes,
            t.sessions_with_source,
            t.sessions,
            t.source_uncompressed_bytes,
            t.source_compressed_bytes
        ));
    }

    out.push_str("\nSearch snapshot\n");
    match (d.fts_documents, d.fts_covered_up_to) {
        (Some(n), Some(at)) => {
            out.push_str(&format!("  {n} documents, covering updates up to {at}\n"));
        }
        (Some(n), None) => out.push_str(&format!("  {n} documents\n")),
        _ => out.push_str("  none (rebuilt by the next backfill)\n"),
    }

    out.push_str("\nSweeps\n");
    if report.profiles.is_empty() {
        out.push_str("  none recorded\n");
    }
    for p in &report.profiles {
        let label = profile_label(&profile_ref(p));
        let label = if p.account_email.is_some() || p.browser.is_some() {
            label
        } else {
            p.profile_name.clone()
        };
        let mut line = format!(
            "  {:<8} {label}: {}",
            display_name(&p.provider),
            p.last_outcome.unwrap_or("unknown")
        );
        if let Some(reason) = p.last_reason {
            line.push_str(&format!(" ({})", reason.as_str()));
        }
        if let Some(secs) = p.timeout_secs {
            line.push_str(&format!(", {secs}s limit"));
        }
        if let Some(at) = &p.last_outcome_at {
            line.push_str(&format!(", ended {}", local_time(at, now)));
        }
        line.push_str(&format!(
            "; last successful: {}",
            p.last_success_at
                .as_deref()
                .map_or("never".to_string(), |at| local_time(at, now))
        ));
        if let Some(until) = p.throttled_until.as_deref().filter(|u| is_future(u, now)) {
            line.push_str(&format!("; throttled until {}", local_time(until, now)));
        }
        if p.deferred_count > 0 {
            line.push_str(&format!("; {} deferred", p.deferred_count));
        }
        if let Some(detail) = &p.error_detail {
            line.push_str(&format!("; error: {detail}"));
        }
        out.push_str(&line);
        out.push('\n');
    }

    out.push_str("\nSync rows\n");
    if d.sync_blocks.is_empty() {
        out.push_str("  none\n");
    }
    for (block, context) in d.sync_blocks.iter().zip(sync_context_labels(d.sync_blocks)) {
        let account = email_of_account_key(&block.account).unwrap_or("(no account recorded)");
        let states = block
            .by_state
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(state, n)| format!("{state}={n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut line = format!(
            "  {:<8} {account}  {context}  known={}",
            display_name(&block.provider),
            block.listed
        );
        if !states.is_empty() {
            line.push(' ');
            line.push_str(&states);
        }
        if block.gone > 0 {
            line.push_str(&format!(" gone={}", block.gone));
        }
        if let Some(at) = &block.last_complete_listing_at {
            line.push_str(&format!(" last complete listing {}", local_time(at, now)));
        }
        if block.listing_trusted == Some(false) {
            line.push_str(" listing order untrusted");
        }
        out.push_str(&line);
        out.push('\n');
    }

    out.push_str("\nConversations under two account emails\n");
    if report.conflicting_accounts.is_empty() {
        out.push_str("  none\n");
    }
    for c in &report.conflicting_accounts {
        let sessions = c
            .sessions
            .iter()
            .map(|s| {
                format!(
                    "{} ({}, {}, {})",
                    s.session_id,
                    s.account_email.as_deref().unwrap_or("no email"),
                    s.profile_name,
                    s.updated_at
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        out.push_str(&format!(
            "  {:<8} {}: {sessions}\n",
            display_name(&c.provider),
            c.provider_conversation_id
        ));
    }
    if !report.conflicting_accounts.is_empty() {
        // Removed with the procedure (Chat-History-Attribution-Repair.md §7).
        out.push_str(REPAIR_PROCEDURE_LINE);
        out.push('\n');
    }

    out.push_str("\nOpen-time maintenance\n");
    if d.merged_duplicates.is_empty() {
        out.push_str("  no duplicate sessions merged at this open\n");
    }
    for (provider, counts) in d.merged_duplicates {
        out.push_str(&format!(
            "  {:<8} merged {} groups of duplicate sessions ({} rows removed)\n",
            display_name(provider),
            counts.groups_merged,
            counts.rows_removed
        ));
    }

    let legacy: Vec<&BackfillProfileStatus> =
        data.profiles.iter().filter(|p| p.has_legacy_values()).collect();
    if !legacy.is_empty() {
        out.push_str(
            "\nLegacy backfill cursors (written by releases before HBR6; no longer updated)\n",
        );
        for p in legacy {
            let mut line = format!(
                "  {:<8} {}: tail reached once={} failures before HBR6={}",
                p.provider,
                p.profile_name,
                if p.legacy_backfill_complete {
                    "yes"
                } else {
                    "no"
                },
                p.legacy_consecutive_failures
            );
            if let Some(at) = &p.legacy_last_sync_started_at {
                line.push_str(&format!(" last_sync_started_at={at}"));
            }
            if let Some(error) = &p.legacy_last_error {
                line.push_str(&format!(
                    " last_error={}",
                    error.lines().next().unwrap_or("")
                ));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }

    // 8. The recorded re-keys of email changes, newest first; omitted when
    // there are none.
    if !report.account_rekeys.is_empty() {
        out.push_str("\nAccount email changes\n");
        for r in &report.account_rekeys {
            out.push_str(&format!(
                "  {} {} -> {} at {} (via {}): moved {}, {}, merged {}\n",
                display_name(&r.provider),
                r.from,
                r.to,
                local_time(&r.rekeyed_at, now),
                r.profile_name,
                count(r.conversations_moved, "conversation", "conversations"),
                count(r.sessions_moved, "session", "sessions"),
                r.sessions_merged
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn natural_order_compares_digit_runs_as_numbers() {
        let mut names = vec![
            "profile-12",
            "profile-3",
            "default",
            "profile-15",
            "profile-4",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            [
                "default",
                "profile-3",
                "profile-4",
                "profile-12",
                "profile-15"
            ]
        );
        // Equal numbers fall back to the bytes, so the order stays total.
        assert_eq!(natural_cmp("a01", "a1"), Ordering::Less);
        assert_eq!(natural_cmp("profile-2", "profile-10"), Ordering::Less);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn profile_lists_stop_after_six() {
        let labels: Vec<String> = (1..=8).map(|i| format!("p{i}")).collect();
        assert_eq!(listed(&labels[..2]), "p1, p2");
        assert_eq!(listed(&labels[..6]), "p1, p2, p3, p4, p5, p6");
        assert_eq!(listed(&labels), "p1, p2, p3, p4, p5, p6 and 2 more");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn profile_labels_put_the_email_first() {
        let browser = Some(BrowserRef {
            browser: "Google Chrome".to_string(),
            profile: "Work".to_string(),
        });
        let label = |email: Option<&str>, browser: Option<BrowserRef>| {
            profile_label(&ProfileRef {
                profile_name: "profile-2".to_string(),
                account_email: email.map(str::to_string),
                browser,
            })
        };
        assert_eq!(
            label(Some("avery@example.test"), browser.clone()),
            "avery@example.test (Google Chrome \"Work\", profile-2)"
        );
        assert_eq!(
            label(Some("avery@example.test"), None),
            "avery@example.test (profile-2)"
        );
        assert_eq!(label(None, browser), "profile-2 (Google Chrome \"Work\")");
        assert_eq!(label(None, None), "profile-2");
    }
}
