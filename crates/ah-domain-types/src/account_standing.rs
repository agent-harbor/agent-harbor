// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An account's **standing record** (`specs/Account-Onboarding.md`
//! § "`ah accounts disable` and `ah accounts enable`", the standing record;
//! `MAS-AREQ8` of `specs/Credentials-Management.md`): whether the provider
//! (or the operator) lets the account be used at all, why, since when and
//! who said so.
//!
//! One record per account. It is stored in three places that must agree: the
//! device's registry entry (`accounts.toml`), the account's vault object
//! (`acct_<name>_<agent>`, so every device of the vault reads it) and the
//! hub's database (`account_standings`, `MAS-INV29`). This module holds the
//! record's type and the **one** merge rule ([`merge_standing`]) every one of
//! those places applies, so two copies written concurrently converge to the
//! same record wherever they meet. It lives here rather than in
//! `ah-credentials` because the hub's store (`ah-local-db`) applies the rule
//! inside its write transaction and cannot depend on `ah-credentials`;
//! `ah_credentials::standing` re-exports it beside the library API
//! (`set_standing`, `clear_standing`, `standing_of`).
//!
//! **Absent means active.** A registry entry or vault object written before
//! this record existed carries none, and reads as `active` with no source
//! ([`AccountStanding::default`]); the default record is never stored
//! ([`merge_standing`] answers `None` for it), so an account nobody disabled
//! keeps its old bytes.
//!
//! **The merge** (spec § Synchronised): of two records the one whose `since`
//! is later wins; on an equal `since` a non-`active` state wins over `active`
//! (the safe direction: a concurrent "suspended" and "enabled" of the same
//! moment leaves the account out of use). Ties beyond that are broken by a
//! fixed total order over the remaining fields, so the merge is the maximum
//! of a total order: commutative, associative and idempotent, and every
//! device reaches the same record whatever order the copies arrive in.

use std::cmp::Ordering;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The longest `detail`, in characters (spec § The standing record).
pub const MAX_STANDING_DETAIL_CHARS: usize = 500;

/// The most records one exchange with the hub carries (the roster's bound,
/// `ACCOUNT_LIMITS_ROSTER_MAX_ACCOUNTS`).
pub const ACCOUNT_STANDINGS_MAX_RECORDS: usize = 2_000;

/// The hub's route, relative to `/api/v1`: `POST` an
/// [`AccountStandingsExchange`] of the device's records, answered with the
/// hub's records after merging them (`specs/Account-Onboarding.md`
/// § Synchronised). It lies under the account-limits data endpoint, whose
/// credential a synchronizing device already holds.
pub const ACCOUNT_STANDINGS_PATH: &str = "/account-limits/standings";

/// An account's standing (the `MAS-AREQ8` state set).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum StandingState {
    /// In use (the default; what an absent record means).
    #[default]
    Active,
    /// The provider suspended the account.
    Suspended,
    /// The provider stopped the account because its payment lapsed.
    PaymentExpired,
    /// Disabled, by the provider or the operator, with no finer reason.
    Disabled,
    /// The provider revoked the credential.
    CredentialRevoked,
    /// A source said the account is not usable but not why.
    Unknown,
}

impl StandingState {
    /// Every state, in stored order.
    pub const ALL: [Self; 6] = [
        Self::Active,
        Self::Suspended,
        Self::PaymentExpired,
        Self::Disabled,
        Self::CredentialRevoked,
        Self::Unknown,
    ];

    /// The states `ah accounts disable --reason` takes: `active` and
    /// `unknown` are not reasons (spec § `disable`).
    pub const OPERATOR_REASONS: [Self; 4] = [
        Self::Suspended,
        Self::PaymentExpired,
        Self::Disabled,
        Self::CredentialRevoked,
    ];

    /// The stored spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::PaymentExpired => "payment_expired",
            Self::Disabled => "disabled",
            Self::CredentialRevoked => "credential_revoked",
            Self::Unknown => "unknown",
        }
    }

    /// The state stored as `text`, if any.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == text)
    }

    /// Whether the account may be used.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl std::fmt::Display for StandingState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who set a standing.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum StandingSource {
    /// `ah accounts disable|enable` (`actor` names the device and OS user).
    Operator,
    /// The provider's usage body (milestone MRP16).
    UsageBody,
    /// A `403` fault whose body says suspended, billing or subscription
    /// (milestone MRP16).
    #[serde(rename = "fault_403")]
    Fault403,
    /// The second-channel check (milestone MRP16).
    SecondChannel,
    /// `ah accounts enable --from-vault` re-registered the account.
    Restore,
}

impl StandingSource {
    /// Every source, in stored order.
    pub const ALL: [Self; 5] = [
        Self::Operator,
        Self::UsageBody,
        Self::Fault403,
        Self::SecondChannel,
        Self::Restore,
    ];

    /// The stored spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::UsageBody => "usage_body",
            Self::Fault403 => "fault_403",
            Self::SecondChannel => "second_channel",
            Self::Restore => "restore",
        }
    }

    /// The source stored as `text`, if any.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_str() == text)
    }

    /// Whether this is an automatic read of the provider's answer, which
    /// `ah accounts enable` refuses to override without `--force`.
    pub const fn is_automatic(self) -> bool {
        matches!(self, Self::UsageBody | Self::Fault403 | Self::SecondChannel)
    }
}

impl std::fmt::Display for StandingSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One account's standing record (spec § The standing record). Never holds
/// a secret: `detail` is validated before it is stored
/// (`ah_credentials::standing::normalize_standing_detail`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountStanding {
    /// The state.
    pub state: StandingState,
    /// A secret-free line of at most [`MAX_STANDING_DETAIL_CHARS`]
    /// characters; empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// When the state began (Unix milliseconds): the device clock for the
    /// operator, the proxy's health clock for an automatic source. `0` only
    /// for the default record.
    #[serde(default)]
    pub since_ms: i64,
    /// Who set it; `None` only for the default record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<StandingSource>,
    /// For [`StandingSource::Operator`]: `<device>/<os user>`; otherwise
    /// empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actor: String,
}

impl AccountStanding {
    /// Whether this is the record an absent one stands for (active, since
    /// `0`, no source, no detail, no actor).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the account may be used.
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// The order [`merge_standing`] takes the maximum of: `since` first, then
    /// a non-active state over `active`, then the remaining fields in a fixed
    /// order (so that the merge is total and the same on every device).
    fn precedence(&self, other: &Self) -> Ordering {
        self.since_ms
            .cmp(&other.since_ms)
            .then_with(|| (!self.is_active()).cmp(&!other.is_active()))
            .then_with(|| self.state.cmp(&other.state))
            .then_with(|| self.source.cmp(&other.source))
            .then_with(|| self.detail.cmp(&other.detail))
            .then_with(|| self.actor.cmp(&other.actor))
    }

    /// Whether `self` wins the merge against `other` (strictly).
    pub fn supersedes(&self, other: &Self) -> bool {
        self.precedence(other) == Ordering::Greater
    }
}

/// The one merge of two copies of an account's standing record, applied by
/// every site that meets two of them: the registry taking a vault object's
/// record, a vault object taking the registry's, two concurrent vault
/// objects, and the hub's database taking a device's (module docs).
///
/// `None` is the absent record ([`AccountStanding::default`]). The answer is
/// `None` when the winner is the default record, so the default is never
/// stored.
pub fn merge_standing(
    a: Option<&AccountStanding>,
    b: Option<&AccountStanding>,
) -> Option<AccountStanding> {
    let default = AccountStanding::default();
    let a = a.unwrap_or(&default);
    let b = b.unwrap_or(&default);
    let winner = if b.supersedes(a) { b } else { a };
    (!winner.is_default()).then(|| winner.clone())
}

/// One account's record as the hub exchanges it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountStandingRecord {
    /// `<agent>:<name>`, the account id of the account-limits tables.
    pub account_id: String,
    /// The record.
    pub standing: AccountStanding,
}

/// The body of `POST /api/v1/account-limits/standings` and its answer: the
/// device sends its non-default records, the hub answers with every record
/// it stores after merging them in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountStandingsExchange {
    /// At most [`ACCOUNT_STANDINGS_MAX_RECORDS`].
    #[serde(default)]
    pub records: Vec<AccountStandingRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A per-test log file (Test writing guidelines: each test owns one
    /// log; its path and size are printed only when the test fails), under
    /// `target/test-logs/ah-domain-types/` as this crate's other tests keep
    /// theirs.
    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-domain-types/account-standing");
            std::fs::create_dir_all(&dir).expect("create account-standing test log directory");
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let path = dir.join(format!("{name}-{}-{nonce}.log", std::process::id()));
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique account-standing test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("write account-standing test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    fn record(state: StandingState, since_ms: i64) -> AccountStanding {
        AccountStanding {
            state,
            detail: String::new(),
            since_ms,
            source: Some(StandingSource::Operator),
            actor: "dev-a/alice".to_string(),
        }
    }

    /// A small universe covering every rule: two moments, every state, two
    /// sources, two details, plus the absent record.
    fn universe() -> Vec<Option<AccountStanding>> {
        let mut all = vec![None];
        for since in [1_000, 2_000] {
            for state in StandingState::ALL {
                for source in [StandingSource::Operator, StandingSource::UsageBody] {
                    for detail in ["", "card expired"] {
                        all.push(Some(AccountStanding {
                            state,
                            detail: detail.to_string(),
                            since_ms: since,
                            source: Some(source),
                            actor: String::new(),
                        }));
                    }
                }
            }
        }
        all
    }

    #[test]
    fn the_later_since_wins_whatever_the_state() {
        let mut log = TestLog::new("the-later-since-wins");
        let earlier = record(StandingState::Suspended, 1_000);
        let later = record(StandingState::Active, 2_000);
        assert_eq!(
            merge_standing(Some(&earlier), Some(&later)),
            Some(later.clone())
        );
        log.record(format_args!("{earlier:?} vs {later:?}"));
        assert_eq!(merge_standing(Some(&later), Some(&earlier)), Some(later));
    }

    #[test]
    fn on_an_equal_since_a_non_active_state_wins() {
        let mut log = TestLog::new("equal-since-non-active-wins");
        let active = record(StandingState::Active, 1_000);
        for state in StandingState::ALL.into_iter().filter(|state| !state.is_active()) {
            let blocked = record(state, 1_000);
            log.record(format_args!("{state} against active at an equal since"));
            assert_eq!(
                merge_standing(Some(&active), Some(&blocked)),
                Some(blocked.clone()),
                "{state} over active"
            );
            assert_eq!(
                merge_standing(Some(&blocked), Some(&active)),
                Some(blocked),
                "{state} over active, the other order"
            );
        }
    }

    #[test]
    fn the_absent_record_is_active_and_never_stored() {
        let mut log = TestLog::new("absent-record-is-active");
        assert_eq!(merge_standing(None, None), None);
        let default = AccountStanding::default();
        assert!(default.is_active());
        assert_eq!(default.source, None);
        assert_eq!(merge_standing(Some(&default), None), None);
        let set = record(StandingState::Disabled, 1);
        log.record(format_args!("default {default:?}, set {set:?}"));
        assert_eq!(merge_standing(None, Some(&set)), Some(set.clone()));
        assert_eq!(merge_standing(Some(&set), None), Some(set));
    }

    /// The merge is a semilattice join over the universe: commutative,
    /// associative and idempotent, so every device converges whatever the
    /// order copies arrive in.
    #[test]
    fn the_merge_is_commutative_associative_and_idempotent() {
        let mut log = TestLog::new("merge-is-a-semilattice-join");
        let all = universe();
        log.record(format_args!("{} records in the universe", all.len()));
        for a in &all {
            assert_eq!(
                merge_standing(a.as_ref(), a.as_ref()),
                a.clone(),
                "idempotent"
            );
            for b in &all {
                let ab = merge_standing(a.as_ref(), b.as_ref());
                assert_eq!(ab, merge_standing(b.as_ref(), a.as_ref()), "commutative");
                for c in &all {
                    let left = merge_standing(ab.as_ref(), c.as_ref());
                    let bc = merge_standing(b.as_ref(), c.as_ref());
                    let right = merge_standing(a.as_ref(), bc.as_ref());
                    assert_eq!(left, right, "associative");
                }
            }
        }
    }

    #[test]
    fn spellings_round_trip_through_serde() {
        let mut log = TestLog::new("spellings-round-trip");
        for state in StandingState::ALL {
            let json = serde_json::to_string(&state).unwrap();
            log.record(format_args!("{state:?} -> {json}"));
            assert_eq!(json, format!("\"{}\"", state.as_str()));
            assert_eq!(StandingState::parse(state.as_str()), Some(state));
        }
        for source in StandingSource::ALL {
            let json = serde_json::to_string(&source).unwrap();
            log.record(format_args!("{source:?} -> {json}"));
            assert_eq!(json, format!("\"{}\"", source.as_str()));
            assert_eq!(StandingSource::parse(source.as_str()), Some(source));
        }
        assert!(StandingSource::Fault403.is_automatic());
        assert!(!StandingSource::Operator.is_automatic());
        let parsed: AccountStanding = serde_json::from_str(r#"{"state":"active"}"#).unwrap();
        assert!(parsed.is_default());
    }
}
