// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vocabulary of spend circuit-breakers (`specs/Spend-Circuit-Breakers.md`)
//! that more than one layer speaks.
//!
//! The configuration (`ah-config-types::spend`), the ledger
//! (`ah-local-db::spend_ledger`) and the enforcer (`ah-llm-cost::spend`) each
//! name the same scopes, windows, units and modes. They are defined once here,
//! in a crate all three already depend on, so a scope or a window is spelled
//! the same in a TOML key, a database row and a refusal.
//!
//! Windows are calendar windows in UTC: a day starts at 00:00 UTC, a week on
//! Monday 00:00 UTC (ISO 8601 weeks), a month on its first day at 00:00 UTC.
//! The two lifecycle windows (`per_campaign`, `per_branch`) have no start; the
//! campaign or branch they belong to identifies them instead.

use std::fmt;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How subscription-backed traffic (Claude Pro/Max, ChatGPT Plus/Pro, Copilot,
/// Cursor) counts toward USD caps. Authored as `subscription_accounting`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionAccountingMode {
    /// Value tokens at API-equivalent prices (the default).
    #[default]
    ApiEquivalent,
    /// Ignore USD caps for subscription accounts; enforce only window
    /// utilization and token caps.
    QuotaOnly,
    /// Enforce both API-equivalent USD caps and subscription window caps.
    Both,
}

impl SubscriptionAccountingMode {
    /// Whether a subscription-backed turn is held to the USD caps.
    pub fn enforces_usd(self) -> bool {
        matches!(self, Self::ApiEquivalent | Self::Both)
    }

    /// Whether a subscription-backed turn is held to
    /// `subscription_window_max_percent`.
    pub fn enforces_window(self) -> bool {
        matches!(self, Self::QuotaOnly | Self::Both)
    }
}

/// What to do when a request uses a model that is absent from the price table
/// while a USD cap is active. Authored as `unpriced_model_policy`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum UnpricedModelPolicy {
    /// Refuse before the upstream send (fail-closed, the default).
    #[default]
    Refuse,
    /// Admit only if every scope that carries a USD cap also carries a finite
    /// token cap (on any window). Spend-Circuit-Breakers.md, "Precision and
    /// Accounting Rules", item 4.
    AllowIfTokenCapped,
}

/// Defines a closed set of stored names: the `snake_case` spelling used in
/// TOML, JSON and the database columns, a parser that refuses anything else,
/// and `ALL` in declaration order.
macro_rules! spend_name_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The stored spelling.
            pub fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $text ),+
                }
            }

            /// Parse a stored spelling; anything else is `None`.
            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $( $text => Some($name::$variant), )+
                    _ => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

spend_name_enum! {
    /// The kind of scope a budget applies to (spec §"Layered Precedence and
    /// Monotonic Tightening", item 3: `Scopes(S)`).
    SpendScopeKind {
        /// One session (a branch of work).
        Branch => "branch",
        /// One task, with every session under it.
        Campaign => "campaign",
        /// One organization role (`implementer`, `reviewer`, …).
        Role => "role",
        /// One team, by its slug.
        Department => "department",
        /// The whole organization.
        Org => "org",
        /// One user's Manager's own budget: the Manager turns that evaluate
        /// no session and act for that user, keyed by user id
        /// (`specs/Spend-Circuit-Breakers.md` § "The Manager's own budget").
        /// It belongs to no campaign, and nothing approves a top-up of it: it
        /// is raised in configuration.
        ManagerOwn => "manager-own",
    }
}

spend_name_enum! {
    /// The window a budget accumulates over.
    SpendWindowKind {
        /// The life of one branch (session).
        PerBranch => "per_branch",
        /// The life of one campaign (task).
        PerCampaign => "per_campaign",
        /// A calendar day, UTC.
        Daily => "daily",
        /// An ISO 8601 calendar week (Monday to Sunday), UTC.
        Weekly => "weekly",
        /// A calendar month, UTC.
        Monthly => "monthly",
    }
}

spend_name_enum! {
    /// What a budget counts.
    SpendUnit {
        /// API-equivalent US dollars, as integer microdollars.
        Usd => "usd",
        /// Tokens of every billing category.
        Tokens => "tokens",
        /// A subscription account's rate-limit window utilization, 0-100.
        SubscriptionWindowPercent => "subscription_window_percent",
    }
}

impl SpendWindowKind {
    /// Whether this is a lifecycle window (`per_branch`, `per_campaign`),
    /// identified by its branch or campaign rather than by a start time.
    pub fn is_lifecycle(self) -> bool {
        matches!(self, Self::PerBranch | Self::PerCampaign)
    }

    /// The start, Unix milliseconds, of the window of this kind that contains
    /// `at_ms`. Lifecycle windows have no start and return 0. A time outside
    /// chrono's range also returns 0, so it lands in one well-defined window
    /// instead of failing the write that carries it.
    pub fn window_start_ms(self, at_ms: i64) -> i64 {
        let Some(at) = DateTime::<Utc>::from_timestamp_millis(at_ms) else {
            return 0;
        };
        let day = at.date_naive();
        let start = match self {
            Self::PerBranch | Self::PerCampaign => return 0,
            Self::Daily => Some(day),
            Self::Weekly => day.checked_sub_signed(Duration::days(i64::from(
                day.weekday().num_days_from_monday(),
            ))),
            Self::Monthly => NaiveDate::from_ymd_opt(day.year(), day.month(), 1),
        };
        start
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .map(|midnight| midnight.and_utc().timestamp_millis())
            .unwrap_or(0)
    }
}

/// One turn's tokens in the six billing categories of
/// `ah_llm_cost::UsageBreakdown`, as the spend ledger stores them.
///
/// The ledger crate cannot name `ah_llm_cost::UsageBreakdown` (it does not
/// depend on the pricing crate), so the categories are restated here with the
/// same names and meanings, and `ah-llm-cost` converts one into the other
/// (`impl From<UsageBreakdown> for SpendTurnUsage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpendTurnUsage {
    /// Input billed at the base input rate.
    pub uncached_input: u64,
    /// Input read from the prompt cache.
    pub cache_read: u64,
    /// Input written to a 5-minute cache entry.
    pub cache_write_5m: u64,
    /// Input written to a 1-hour cache entry.
    pub cache_write_1h: u64,
    /// Input written at the provider's single default lifetime.
    pub cache_write_default: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
}

impl SpendTurnUsage {
    /// Every token of the turn: what a token cap counts. `None` when the sum
    /// overflows `u64`, which no real turn reaches but a corrupt usage record
    /// could.
    pub fn total(&self) -> Option<u64> {
        [
            self.cache_read,
            self.cache_write_5m,
            self.cache_write_1h,
            self.cache_write_default,
            self.output,
        ]
        .into_iter()
        .try_fold(self.uncached_input, u64::checked_add)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        DateTime::parse_from_rfc3339(text).expect("rfc3339").timestamp_millis()
    }

    #[test]
    fn calendar_windows_start_at_utc_boundaries() {
        // 2026-11-07 is a Saturday.
        let at = ms("2026-11-07T15:42:10.123Z");
        assert_eq!(
            SpendWindowKind::Daily.window_start_ms(at),
            ms("2026-11-07T00:00:00Z")
        );
        assert_eq!(
            SpendWindowKind::Weekly.window_start_ms(at),
            ms("2026-11-02T00:00:00Z")
        );
        assert_eq!(
            SpendWindowKind::Monthly.window_start_ms(at),
            ms("2026-11-01T00:00:00Z")
        );
        // A Monday starts its own week.
        let monday = ms("2026-11-02T00:00:00Z");
        assert_eq!(SpendWindowKind::Weekly.window_start_ms(monday), monday);
        assert_eq!(SpendWindowKind::PerBranch.window_start_ms(at), 0);
        assert_eq!(SpendWindowKind::PerCampaign.window_start_ms(at), 0);
    }

    #[test]
    fn names_round_trip_and_refuse_unknown_spellings() {
        for kind in SpendScopeKind::ALL {
            assert_eq!(SpendScopeKind::parse(kind.as_str()), Some(*kind));
        }
        for kind in SpendWindowKind::ALL {
            assert_eq!(SpendWindowKind::parse(kind.as_str()), Some(*kind));
        }
        for unit in SpendUnit::ALL {
            assert_eq!(SpendUnit::parse(unit.as_str()), Some(*unit));
        }
        assert_eq!(SpendScopeKind::parse("organisation"), None);
        assert_eq!(SpendWindowKind::parse("hourly"), None);
    }

    #[test]
    fn turn_usage_total_counts_every_category() {
        let usage = SpendTurnUsage {
            uncached_input: 1,
            cache_read: 2,
            cache_write_5m: 4,
            cache_write_1h: 8,
            cache_write_default: 16,
            output: 32,
        };
        assert_eq!(usage.total(), Some(63));
        let overflow = SpendTurnUsage {
            uncached_input: u64::MAX,
            output: 1,
            ..Default::default()
        };
        assert_eq!(overflow.total(), None);
    }
}
