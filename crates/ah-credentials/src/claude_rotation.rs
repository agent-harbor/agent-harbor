// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rotating the active Claude login of one configuration directory
//! (milestone AL38 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The decidable half of `ah accounts rotate`, with no I/O: where the login
//! of a given configuration directory lives, which environment variables
//! would outrank whatever is written there, how a new login is merged into
//! the stored document, and which account the policy picks. The command in
//! `ah-cli` does the reading and writing; everything judged is here, so it is
//! tested without a Keychain, a daemon or a home directory.
//!
//! Not to be confused with [`crate::rotation`], which is the round-robin
//! *index* the selection policy keeps between launches. This module rotates
//! the credential a configuration directory presents.
//!
//! **Nothing here models selection.** [`pick_claude_account`] calls
//! [`crate::selection::score_account`] — the Multi-Account Selection Policy
//! of `specs/Credentials-Management.md`, whose weekly-pressure and
//! five-hour-risk terms read the account-limits store — and reports what it
//! returned, with the readings that explain the choice. The hard exclusions
//! (inactive, expired, in back-off, at the concurrency cap) are that
//! function's own, and the held-limit rule (`AccountLimits::limited_until`)
//! is the one `select_assignments` applies. A change of policy is a change
//! there, not here.
//!
//! An account whose 5-hour limit is `absent` (a verified Ultra account,
//! rule AL48-SEL of `specs/Credentials-Management.md`, milestone AL52) is
//! ranked on its weekly terms, and its readings name that state instead of
//! the superseded 5-hour share.

use std::path::{Path, PathBuf};

use ah_account_limits::FiveHourLimitState;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::account_limits::AccountLimits;
use crate::selection::{AccountCandidate, PolicyWeights, score_account};

/// The Keychain service Claude Code stores the login of the **default**
/// configuration directory under
/// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § Store).
pub const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// The member of the stored document that holds the claude.ai login. Every
/// other member — `mcpOAuth` above all — belongs to the user and is kept.
pub const CLAUDE_OAUTH_MEMBER: &str = "claudeAiOauth";

/// The file Claude Code keeps the login in, inside a configuration directory.
pub const CLAUDE_CREDENTIALS_FILE: &str = ".credentials.json";

/// The environment variables that outrank a stored login
/// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § Precedence). With any of
/// them set, a rotation is written and then ignored, so the command says so.
///
/// `ANTHROPIC_API_KEY` outranks only in `--print` by that spec; it is listed
/// because the operator cannot tell from the variable alone which mode an
/// instance runs in, and a warning that is occasionally unnecessary beats a
/// rotation that silently does nothing.
pub const OVERRIDING_ENV_VARS: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
];

/// Which of [`OVERRIDING_ENV_VARS`] are set to something non-empty, in that
/// order. `read` is the environment, injected so the rule is testable.
pub fn overriding_env_vars(read: impl Fn(&str) -> Option<String>) -> Vec<&'static str> {
    OVERRIDING_ENV_VARS
        .iter()
        .copied()
        .filter(|name| read(name).is_some_and(|value| !value.trim().is_empty()))
        .collect()
}

/// Where the login of one configuration directory lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeLoginStore {
    /// The directory itself (what `CLAUDE_CONFIG_DIR` would name).
    pub home: PathBuf,
    /// The file, which is the store on Linux and the documented fallback on
    /// macOS (`keychain-with-plaintext-fallback`).
    pub file: PathBuf,
    /// The Keychain services to try, most specific first. Claude Code
    /// suffixes the service with the directory's hash when a variable names
    /// the directory, so a non-default directory has one candidate and the
    /// default has two: its suffixed name and the plain one. The command
    /// writes whichever already exists, settling the ambiguity by
    /// observation rather than by guess.
    pub keychain_services: Vec<String>,
}

/// The first eight hex digits of the SHA-256 of `dir`, the suffix Claude Code
/// names a configuration directory's Keychain item with.
///
/// The digest is over the path as given, which is how Claude Code reads the
/// variable; a caller that wants a canonical path's suffix canonicalizes
/// first.
pub fn keychain_dir_suffix(dir: &Path) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(dir.to_string_lossy().as_bytes());
    hex::encode(digest)[..8].to_string()
}

/// The login store of `home`, where `default_home` is this user's
/// `~/.claude` (the directory Claude Code uses when no variable names one).
pub fn claude_login_store(home: &Path, default_home: Option<&Path>) -> ClaudeLoginStore {
    let suffixed = format!("{CLAUDE_KEYCHAIN_SERVICE}-{}", keychain_dir_suffix(home));
    let is_default = default_home.is_some_and(|default| default == home);
    let keychain_services = if is_default {
        // Claude Code suffixes when a variable names the directory, and this
        // command acts as if `CLAUDE_CONFIG_DIR` named it — but an instance
        // started without the variable wrote the plain item. Both are
        // candidates; the existing one wins.
        vec![suffixed, CLAUDE_KEYCHAIN_SERVICE.to_string()]
    } else {
        vec![suffixed]
    };
    ClaudeLoginStore {
        home: home.to_path_buf(),
        file: home.join(CLAUDE_CREDENTIALS_FILE),
        keychain_services,
    }
}

/// The stored document with `oauth` as its claude.ai login, every other
/// member of `existing` kept.
///
/// `mcpOAuth` and anything else Claude Code keeps beside the login are the
/// user's and survive a rotation; losing them would sign the user out of
/// their MCP servers to change a Claude account.
pub fn with_claude_oauth(existing: Option<&Value>, oauth: &Value) -> Value {
    let mut document = match existing.and_then(Value::as_object) {
        Some(object) => object.clone(),
        None => serde_json::Map::new(),
    };
    document.insert(CLAUDE_OAUTH_MEMBER.to_string(), oauth.clone());
    Value::Object(document)
}

/// The claude.ai login of a stored document, when it holds one.
pub fn claude_oauth_of(document: &Value) -> Option<&Value> {
    document.get(CLAUDE_OAUTH_MEMBER).filter(|value| value.is_object())
}

/// The account identity a login names, for reporting which account was
/// active before a rotation. The email is not a secret; the tokens beside it
/// are never read here.
pub fn claude_oauth_identity(oauth: &Value) -> Option<String> {
    for path in [
        ["account", "email_address"],
        ["account", "email"],
        ["account", "uuid"],
    ] {
        if let Some(text) = oauth
            .get(path[0])
            .and_then(|inner| inner.get(path[1]))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(text.to_string());
        }
    }
    None
}

/// Which credential a Claude account holds, and therefore how it reaches a
/// Claude Code instance.
///
/// The two are not interchangeable, and conflating them is how a bare token
/// ends up in a file whose shape it does not have
/// (`crates/ah-cli/src/agent/start.rs`: "never write the bare token there").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeCredentialForm {
    /// A claude.ai login (`claudeAiOauth`): an access token with a refresh
    /// token, scopes and a plan. This is what the configuration directory's
    /// store holds (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § Store),
    /// so it is the only form a rotation can write there.
    ClaudeAiOauth,
    /// A `claude setup-token` (`CLAUDE_CODE_OAUTH_TOKEN`): inference scope
    /// only, no plan, no refresh. It is **not** of the store's OAuth shape
    /// and is delivered in the launch environment instead
    /// ([`crate::setup_token_projection`]), where it also outranks whatever
    /// the store holds (that spec's § Precedence).
    SetupToken,
    /// Something a rotation cannot deliver: an API key, or no credential at
    /// all.
    Neither,
}

/// The form of the credential `payload` holds.
///
/// A claude.ai login is looked for first: an account that somehow holds both
/// is rotated by its login, which is the form the store takes.
pub fn claude_credential_form(payload: &Value) -> ClaudeCredentialForm {
    if claude_oauth_of(payload)
        .and_then(|oauth| oauth.get("accessToken"))
        .and_then(Value::as_str)
        .is_some_and(|token| !token.trim().is_empty())
    {
        return ClaudeCredentialForm::ClaudeAiOauth;
    }
    if crate::provider_headers::claude_setup_token(payload).is_some() {
        return ClaudeCredentialForm::SetupToken;
    }
    ClaudeCredentialForm::Neither
}

/// The window readings that explain a pick, as the account-limits store
/// stated them. `None` means nothing observed that window, which is not the
/// same as "unused" and is reported as unknown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickReadings {
    /// The five-hour window's used share, 0-100. Always `None` when
    /// [`Self::five_hour_limit`] is `absent`: the stored row is superseded and
    /// its share describes a limit that no longer applies.
    pub five_hour_used_percent: Option<u8>,
    /// The weekly window's used share, 0-100.
    pub weekly_used_percent: Option<u8>,
    /// The account's 5-hour limit (`present`, `absent`, `unknown`).
    pub five_hour_limit: FiveHourLimitState,
}

impl Default for PickReadings {
    fn default() -> Self {
        Self {
            five_hour_used_percent: None,
            weekly_used_percent: None,
            five_hour_limit: FiveHourLimitState::Unknown,
        }
    }
}

impl PickReadings {
    /// The readings of an account's windows as selection reads them: the
    /// 5-hour share through [`AccountLimits::five_hour_window`], so a
    /// superseded row is never reported (AL48-SEL, clause 4).
    pub fn of(limits: &AccountLimits) -> Self {
        Self {
            five_hour_used_percent: limits.five_hour_window().and_then(|info| info.usage_percent),
            weekly_used_percent: limits.weekly.as_ref().and_then(|info| info.usage_percent),
            five_hour_limit: limits.five_hour_limit,
        }
    }

    /// Whether the account has no 5-hour limit: the report prints
    /// `no 5h cap` rather than a share.
    pub fn no_five_hour_cap(&self) -> bool {
        self.five_hour_limit == FiveHourLimitState::Absent
    }
}

/// One scored candidate of a rotation, in rank order.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredAccount {
    /// The registry account name.
    pub account_name: String,
    /// The policy's score. Unitless, and only comparable within one call.
    pub score: f64,
    /// Its readings, for the report.
    pub readings: PickReadings,
    /// Live AH-managed sessions on the account at the time of the pick.
    pub concurrent_sessions: u32,
}

/// What [`pick_claude_account`] decided.
#[derive(Debug, Clone, PartialEq)]
pub struct RotationPick {
    /// The winner.
    pub chosen: ScoredAccount,
    /// Every other eligible candidate, highest score first.
    pub runners_up: Vec<ScoredAccount>,
    /// Candidates the policy excluded outright, with no score: inactive,
    /// expired, in back-off, or at the concurrency cap; and, while any
    /// candidate is not, those held at a limit whose reset is still ahead.
    /// Named so the report can say why an account the operator expected was
    /// not chosen.
    pub excluded: Vec<String>,
}

fn readings_of(limits: &AccountLimits) -> PickReadings {
    PickReadings::of(limits)
}

/// The account the policy ranks first among `candidates`, with the readings
/// that explain it.
///
/// Scoring is [`score_account`]'s, unchanged: this orders its results and
/// records which candidates it refused. The held-limit rule is
/// `select_assignments`' own (`specs/Credentials-Management.md` §
/// Multi-Account Selection Policy, "Accounts known to be at a limit"): while
/// any scored candidate is free, one held at a limit
/// ([`AccountLimits::limited_until`]) is excluded; when every one is held,
/// the one whose limit lifts first ranks highest. For an account whose
/// 5-hour limit is `absent`, the superseded 5-hour row holds nothing and
/// scores nothing (AL48-SEL). `None` when no candidate is eligible.
pub fn pick_claude_account(
    candidates: &[AccountCandidate],
    weights: &PolicyWeights,
    now: DateTime<Utc>,
    preferred_index: Option<usize>,
) -> Option<RotationPick> {
    let mut scored: Vec<(ScoredAccount, Option<DateTime<Utc>>)> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        match score_account(candidate, weights, now, preferred_index, index) {
            Some(score) => scored.push((
                ScoredAccount {
                    account_name: candidate.account.name.clone(),
                    score,
                    readings: readings_of(&candidate.limits),
                    concurrent_sessions: candidate.concurrent_sessions,
                },
                candidate.limits.limited_until(now),
            )),
            None => excluded.push(candidate.account.name.clone()),
        }
    }
    let mut scored: Vec<ScoredAccount> = if scored.iter().any(|(_, held)| held.is_none()) {
        scored
            .into_iter()
            .filter_map(|(account, held)| match held {
                None => Some(account),
                Some(_) => {
                    excluded.push(account.account_name);
                    None
                }
            })
            .collect()
    } else {
        // Every candidate is held: the one whose limit lifts first wins, as
        // `select_assignments` ranks them.
        scored
            .into_iter()
            .map(|(mut account, held)| {
                let wait_secs =
                    held.map(|until| (until - now).num_seconds().max(0) as f64).unwrap_or_default();
                account.score = -wait_secs;
                account
            })
            .collect()
    };
    // Highest score first; ties by name, so one registry orders one way.
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.account_name.cmp(&b.account_name))
    });
    let mut scored = scored.into_iter();
    let chosen = scored.next()?;
    Some(RotationPick {
        chosen,
        runners_up: scored.collect(),
        excluded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Account, AccountStatus, AgentSoftware, HealthTelemetry, RateLimitInfo};

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-30T12:00:00Z")
            .expect("a time")
            .with_timezone(&Utc)
    }

    fn candidate(name: &str, five_hour: Option<u8>, weekly: Option<u8>) -> AccountCandidate {
        let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
        account.status = AccountStatus::Active;
        let percent = |share: Option<u8>| {
            share.map(|share| RateLimitInfo {
                usage_percent: Some(share),
                ..RateLimitInfo::default()
            })
        };
        AccountCandidate {
            account,
            limits: AccountLimits {
                rolling_5h: percent(five_hour),
                weekly: percent(weekly),
                ..AccountLimits::default()
            },
            concurrent_sessions: 0,
            overdue_target_seconds: None,
        }
    }

    /// The suffix is the directory's, so two directories never share an item
    /// and the same directory always resolves to the same one.
    #[test]
    fn the_keychain_service_is_keyed_to_the_directory() {
        let one = claude_login_store(Path::new("/Users/x/work-claude"), None);
        let two = claude_login_store(Path::new("/Users/x/other-claude"), None);
        assert_eq!(one.keychain_services.len(), 1);
        assert_ne!(one.keychain_services, two.keychain_services);
        assert!(one.keychain_services[0].starts_with("Claude Code-credentials-"));
        assert_eq!(
            one.keychain_services,
            claude_login_store(Path::new("/Users/x/work-claude"), None).keychain_services,
            "stable across calls"
        );
        assert_eq!(
            one.file,
            Path::new("/Users/x/work-claude/.credentials.json")
        );
    }

    /// The default directory has both candidates: an instance started with
    /// the variable wrote the suffixed item, one started without it wrote the
    /// plain one, and the path alone cannot say which.
    #[test]
    fn the_default_directory_offers_the_plain_item_too() {
        let default = Path::new("/Users/x/.claude");
        let store = claude_login_store(default, Some(default));
        assert_eq!(store.keychain_services.len(), 2);
        assert!(store.keychain_services[0].starts_with("Claude Code-credentials-"));
        assert_eq!(store.keychain_services[1], CLAUDE_KEYCHAIN_SERVICE);

        let other = claude_login_store(Path::new("/Users/x/work"), Some(default));
        assert_eq!(other.keychain_services.len(), 1);
    }

    /// A rotation replaces the login and nothing else. Losing `mcpOAuth`
    /// would sign the user out of their MCP servers to change an account.
    #[test]
    fn merging_a_login_keeps_every_other_member() {
        let existing = serde_json::json!({
            "claudeAiOauth": {"accessToken": "AL38-old", "account": {"email_address": "old@x"}},
            "mcpOAuth": {"some-server": {"accessToken": "AL38-mcp"}},
            "somethingElse": 7,
        });
        let fresh = serde_json::json!({"accessToken": "AL38-new"});
        let merged = with_claude_oauth(Some(&existing), &fresh);
        assert_eq!(merged["claudeAiOauth"]["accessToken"], "AL38-new");
        assert_eq!(merged["mcpOAuth"]["some-server"]["accessToken"], "AL38-mcp");
        assert_eq!(merged["somethingElse"], 7);
        assert!(
            merged["claudeAiOauth"].get("account").is_none(),
            "the login is replaced, not merged into"
        );

        let created = with_claude_oauth(None, &fresh);
        assert_eq!(created["claudeAiOauth"]["accessToken"], "AL38-new");
        assert_eq!(created.as_object().expect("object").len(), 1);
    }

    #[test]
    fn the_prior_login_is_named_by_its_email_then_its_uuid() {
        let by_email = serde_json::json!({"account": {"email_address": "a@x"}});
        assert_eq!(claude_oauth_identity(&by_email).as_deref(), Some("a@x"));
        let by_uuid = serde_json::json!({"account": {"uuid": "u-1"}});
        assert_eq!(claude_oauth_identity(&by_uuid).as_deref(), Some("u-1"));
        assert_eq!(claude_oauth_identity(&serde_json::json!({})), None);
        let blank = serde_json::json!({"account": {"email_address": "  "}});
        assert_eq!(
            claude_oauth_identity(&blank),
            None,
            "a blank value names nothing"
        );

        let document = serde_json::json!({"claudeAiOauth": {"accessToken": "x"}});
        assert!(claude_oauth_of(&document).is_some());
        assert!(claude_oauth_of(&serde_json::json!({"claudeAiOauth": 7})).is_none());
        assert!(claude_oauth_of(&serde_json::json!({})).is_none());
    }

    /// The two credential forms a Claude account can hold, told apart, and
    /// the shapes that are neither. The distinction decides whether a
    /// rotation writes the directory's store at all.
    #[test]
    fn a_setup_token_is_not_a_claude_ai_login() {
        let login = serde_json::json!({
            "claudeAiOauth": {"accessToken": "sk-ant-oat01-login", "refreshToken": "r"}
        });
        assert_eq!(
            claude_credential_form(&login),
            ClaudeCredentialForm::ClaudeAiOauth
        );

        let setup = serde_json::json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-setup",
            "token_kind": "setup-token",
        });
        assert_eq!(
            claude_credential_form(&setup),
            ClaudeCredentialForm::SetupToken
        );

        // An API key is neither, and so is an empty payload.
        for neither in [
            serde_json::json!({"ANTHROPIC_API_KEY": "sk-ant-api03-x"}),
            serde_json::json!({}),
            // A login object with a blank token is no login.
            serde_json::json!({"claudeAiOauth": {"accessToken": "   "}}),
        ] {
            assert_eq!(
                claude_credential_form(&neither),
                ClaudeCredentialForm::Neither,
                "{neither}"
            );
        }

        // An account holding both is rotated by its login, the form the
        // store takes.
        let both = serde_json::json!({
            "claudeAiOauth": {"accessToken": "sk-ant-oat01-login"},
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-setup",
        });
        assert_eq!(
            claude_credential_form(&both),
            ClaudeCredentialForm::ClaudeAiOauth
        );
    }

    /// The three variables that outrank a written login, and only when they
    /// hold something.
    #[test]
    fn an_overriding_variable_is_detected_in_precedence_order() {
        let env = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                set.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_string())
            }
        };
        assert!(overriding_env_vars(env(&[])).is_empty());
        assert_eq!(
            overriding_env_vars(env(&[("ANTHROPIC_API_KEY", "sk-x")])),
            vec!["ANTHROPIC_API_KEY"]
        );
        assert_eq!(
            overriding_env_vars(env(&[
                ("ANTHROPIC_API_KEY", "sk-x"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "t"),
            ])),
            vec!["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
            "reported in precedence order, not the caller's"
        );
        assert!(
            overriding_env_vars(env(&[("ANTHROPIC_API_KEY", "   ")])).is_empty(),
            "an empty value is not set"
        );
    }

    /// The pick is the policy's. The test asserts the winner agrees with
    /// `score_account` called directly, so the command and the policy cannot
    /// diverge: a weight change moves both.
    #[test]
    fn the_pick_is_the_policys_own_ranking() {
        let weights = PolicyWeights::default();
        let candidates = vec![
            candidate("spent", Some(95), Some(90)),
            candidate("fresh", Some(5), Some(10)),
            candidate("middling", Some(50), Some(50)),
        ];
        let pick = pick_claude_account(&candidates, &weights, now(), None).expect("a pick");

        let direct: Vec<(String, f64)> = candidates
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| {
                score_account(candidate, &weights, now(), None, index)
                    .map(|score| (candidate.account.name.clone(), score))
            })
            .collect();
        let best = direct
            .iter()
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .expect("a best");
        assert_eq!(
            pick.chosen.account_name, best.0,
            "the command must choose what the policy ranks first"
        );
        assert_eq!(pick.runners_up.len(), direct.len() - 1);
        assert!(pick.excluded.is_empty());
        // Ranked, so the report can show the runners-up in order.
        for pair in pick.runners_up.windows(2) {
            assert!(pair[0].score >= pair[1].score);
        }
        // The readings travel with the pick.
        let chosen = candidates
            .iter()
            .find(|candidate| candidate.account.name == pick.chosen.account_name)
            .expect("the chosen candidate");
        assert_eq!(
            pick.chosen.readings.five_hour_used_percent,
            chosen.limits.rolling_5h.as_ref().and_then(|info| info.usage_percent)
        );
    }

    /// The policy's hard exclusions are reported, not silently dropped: an
    /// operator who expected an account needs to be told it was refused.
    #[test]
    fn an_excluded_account_is_named_and_never_chosen() {
        let weights = PolicyWeights::default();
        let mut inactive = candidate("disabled", Some(0), Some(0));
        inactive.account.status = AccountStatus::Inactive;
        let mut expired = candidate("expired", Some(0), Some(0));
        expired.account.telemetry = HealthTelemetry {
            expires_at: Some(now() - chrono::Duration::hours(1)),
            ..HealthTelemetry::default()
        };
        let candidates = vec![inactive, expired, candidate("usable", Some(80), Some(80))];

        let pick = pick_claude_account(&candidates, &weights, now(), None).expect("a pick");
        assert_eq!(pick.chosen.account_name, "usable");
        assert_eq!(pick.excluded, vec!["disabled", "expired"]);
        assert!(pick.runners_up.is_empty());
    }

    #[test]
    fn no_eligible_account_is_no_pick() {
        let weights = PolicyWeights::default();
        let mut inactive = candidate("only", Some(0), Some(0));
        inactive.account.status = AccountStatus::Inactive;
        assert!(pick_claude_account(&[inactive], &weights, now(), None).is_none());
        assert!(pick_claude_account(&[], &weights, now(), None).is_none());
    }

    /// AL52 (`specs/Credentials-Management.md` § AL48-SEL, clause 4): a
    /// verified account (5-hour limit `absent`) whose last 5-hour reading,
    /// taken before verification, said 93 % is ranked on its light weekly
    /// window and chosen over a Max account at 40 % of its 5-hour window; its
    /// readings name the absent state and no 5-hour share; an account held
    /// at its weekly limit is excluded. Falsified by `readings_of` and the
    /// score reading the superseded row (the Max account then wins, and the
    /// verified one reports 93 %).
    #[test]
    fn test_al52_rotate_ranks_a_verified_account_on_its_weekly_window() {
        use crate::account_limits::{InMemoryLimitSnapshots, LimitSnapshotSource};
        use ah_account_limits::WindowKind;

        let weights = PolicyWeights::default();
        let window = |used: u8, seconds: u32, reset_in: chrono::Duration| RateLimitInfo {
            usage_percent: Some(used),
            window_seconds: Some(seconds),
            reset_at: Some(now() + reset_in),
            observed_at: now() - chrono::Duration::minutes(10),
            ..RateLimitInfo::default()
        };
        let five_hour = |used: u8| window(used, 18_000, chrono::Duration::hours(3));
        let weekly = |used: u8| window(used, 604_800, chrono::Duration::days(4));
        let agent = AgentSoftware::Claude;
        let source = InMemoryLimitSnapshots::new()
            // The verified account: a stale 93 % 5-hour row, a light week.
            .with_window(agent, "al52-verified", WindowKind::Rolling5h, five_hour(93))
            .with_window(agent, "al52-verified", WindowKind::Weekly, weekly(12))
            .with_five_hour_limit(agent, "al52-verified", FiveHourLimitState::Absent)
            // A Max account: 40 % of its 5-hour window, the same week.
            .with_window(agent, "al52-max", WindowKind::Rolling5h, five_hour(40))
            .with_window(agent, "al52-max", WindowKind::Weekly, weekly(12))
            .with_five_hour_limit(agent, "al52-max", FiveHourLimitState::Present)
            // Held at its weekly limit, with an empty 5-hour window.
            .with_window(
                agent,
                "al52-weekly-held",
                WindowKind::Rolling5h,
                five_hour(0),
            )
            .with_window(agent, "al52-weekly-held", WindowKind::Weekly, weekly(100))
            .with_five_hour_limit(agent, "al52-weekly-held", FiveHourLimitState::Present);
        let candidates: Vec<AccountCandidate> = ["al52-max", "al52-weekly-held", "al52-verified"]
            .iter()
            .map(|name| {
                let mut account = Account::new((*name).to_string(), agent);
                account.status = AccountStatus::Active;
                AccountCandidate {
                    limits: source.account_limits(&account),
                    account,
                    concurrent_sessions: 0,
                    overdue_target_seconds: None,
                }
            })
            .collect();

        let pick = pick_claude_account(&candidates, &weights, now(), None).expect("a pick");
        assert_eq!(pick.chosen.account_name, "al52-verified", "{pick:?}");
        assert_eq!(
            pick.chosen.readings,
            PickReadings {
                five_hour_used_percent: None,
                weekly_used_percent: Some(12),
                five_hour_limit: FiveHourLimitState::Absent,
            }
        );
        assert!(pick.chosen.readings.no_five_hour_cap());
        assert_eq!(pick.excluded, vec!["al52-weekly-held"]);
        let runners: Vec<&str> =
            pick.runners_up.iter().map(|account| account.account_name.as_str()).collect();
        assert_eq!(runners, vec!["al52-max"]);
        assert_eq!(pick.runners_up[0].readings.five_hour_used_percent, Some(40));
        assert_eq!(
            pick.runners_up[0].readings.five_hour_limit,
            FiveHourLimitState::Present
        );
    }
}
