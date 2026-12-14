// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend ledger (`specs/Spend-Circuit-Breakers.md` § "Database Tables";
//! milestone M2 of `milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org`).
//!
//! Backs the tables of migration `20261107000500_spend_ledger`:
//!
//! * `spend_ledger_entries`: one row per settled LLM turn, with its six token
//!   categories and its API-equivalent cost in integer microdollars;
//! * `spend_window_rollups`: the running totals of every scope the turn falls
//!   under, over every window, which the pre-turn gate reads
//!   (`ah_llm_cost::SpendEnforcer`);
//! * `spend_budget_overrides`: the audit log of approved top-ups (milestone
//!   M5 writes it; this module reads the approvals a person made
//!   ([`SpendLedgerStore::approved_usd_microdollars_since`])).
//!
//! [`SpendLedgerStore::record_turn`] writes the entry and every rollup in one
//! transaction, so a reader never sees a turn counted in one scope and not in
//! another. The entry's insert is guarded by
//! `ON CONFLICT (session_id, request_id) DO NOTHING`, and the rollups are
//! updated only when that insert wrote a row: replaying a turn (a proxy
//! retry, a re-imported recording) changes nothing.
//!
//! The cost is computed by the caller with `ah_llm_cost::PriceTable::cost`
//! (`PriceTable::cost_microdollars`); this crate does not depend on the
//! pricing crate, because the platform workspace resolves this crate by path
//! and a new dependency would change that workspace's lock file. The token
//! categories are those of `ah_llm_cost::UsageBreakdown`, carried as
//! [`SpendTurnUsage`].
//!
//! # Which rows a turn updates
//!
//! A turn of session `S` (the branch), task `C` (the campaign, when the
//! session belongs to one), role `R`, team `D` (the department, when the
//! session runs for a team) and organization `O` updates, for each of those
//! scopes:
//!
//! * the `daily`, `weekly` and `monthly` rows of the UTC calendar windows
//!   containing the turn's `recorded_at_ms` (`window_id` `''`,
//!   `window_start_ms` the window's start);
//! * the `per_branch` row of branch `S` (`window_id` `S`), and the
//!   `per_campaign` row of campaign `C` (`window_id` `C`), with
//!   `window_start_ms` 0. A role's `per_branch` row is therefore the role's
//!   spend within that branch, and its `per_campaign` row the role's spend
//!   within that campaign, as a role's `per_branch_usd` and
//!   `per_campaign_usd` caps mean.
//!
//! That is 25 rows for a turn with a campaign and a team, and fewer without
//! them. Rows are written in key order, so two concurrent turns on
//! PostgreSQL lock the rows they share in the same order and cannot deadlock.
//!
//! `spent_tokens` counts every token category ([`SpendTurnUsage::total`]).
//! An unpriced turn adds its tokens, no microdollars, and one
//! `unpriced_requests`.

use ah_domain_types::spend::{SpendScopeKind, SpendTurnUsage, SpendWindowKind};
use sqlx::{AnyPool, Row};

use crate::dialect::{portable, portable_conn};
use crate::{Error, Result};

/// The scopes of one turn: who spent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendTurnScopes {
    /// The organization (the `org` scope).
    pub org_id: String,
    /// The team the session runs for, by the key `[spend.departments.<key>]`
    /// names (the `department` scope); `None` for a session of no team.
    pub team_id: Option<String>,
    /// The task the session belongs to (the `campaign` scope); `None` for a
    /// session of no task.
    pub campaign_id: Option<String>,
    /// The session (the `branch` scope).
    pub session_id: String,
    /// The organization role the session runs as (the `role` scope).
    pub role: String,
}

/// One settled LLM turn, as the ledger records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendTurn {
    /// Who spent.
    pub scopes: SpendTurnScopes,
    /// The request's id, unique within its session: with the session id, the
    /// turn's identity.
    pub request_id: String,
    /// The provider that served the turn.
    pub provider: String,
    /// The model, as the request named it.
    pub model: String,
    /// The subscription or API account that served it, when known.
    pub credential_account: Option<String>,
    /// The turn's tokens.
    pub usage: SpendTurnUsage,
    /// API-equivalent cost, microdollars (`PriceTable::cost_microdollars`);
    /// `None` when the model is unpriced.
    pub cost_microdollars: Option<u64>,
    /// When the turn settled, Unix milliseconds. Its calendar windows are the
    /// ones containing this time.
    pub recorded_at_ms: i64,
}

/// What [`SpendLedgerStore::record_turn`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpendRecordOutcome {
    /// The turn was new: its entry and every rollup were written.
    Recorded {
        /// The new entry's id.
        entry_id: String,
    },
    /// A turn with the same `(session_id, request_id)` is already recorded;
    /// nothing was written.
    AlreadyRecorded,
}

/// The key of one rollup row (without its organization).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpendRollupKey {
    /// The kind of scope.
    pub scope_kind: SpendScopeKind,
    /// The scope's id.
    pub scope_id: String,
    /// The window.
    pub window_kind: SpendWindowKind,
    /// The branch or campaign of a lifecycle window; `''` for a calendar
    /// window.
    pub window_id: String,
    /// The start of a calendar window, Unix milliseconds; 0 for a lifecycle
    /// window.
    pub window_start_ms: i64,
}

/// One rollup row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendWindowRollup {
    /// The row's key.
    pub key: SpendRollupKey,
    /// Spent USD, microdollars.
    pub spent_microdollars: u64,
    /// Spent tokens, every category.
    pub spent_tokens: u64,
    /// Turns whose model was unpriced.
    pub unpriced_requests: u64,
    /// The highest warning percentage already emitted in this window
    /// (milestone M3 writes it).
    pub last_warned_percent: i64,
    /// When the breaker tripped in this window (milestone M3 writes it).
    pub breaker_tripped_at_ms: Option<i64>,
}

/// One stored ledger entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendLedgerEntry {
    /// The entry's id (a time-ordered UUIDv7).
    pub entry_id: String,
    /// The recorded turn.
    pub turn: SpendTurn,
}

impl SpendTurnScopes {
    /// The `(kind, id)` of every scope of the turn, in [`SpendScopeKind`]
    /// order; the department and campaign are absent when the turn has none.
    pub fn scopes(&self) -> Vec<(SpendScopeKind, &str)> {
        let mut scopes = vec![(SpendScopeKind::Branch, self.session_id.as_str())];
        if let Some(campaign) = &self.campaign_id {
            scopes.push((SpendScopeKind::Campaign, campaign.as_str()));
        }
        scopes.push((SpendScopeKind::Role, self.role.as_str()));
        if let Some(team) = &self.team_id {
            scopes.push((SpendScopeKind::Department, team.as_str()));
        }
        scopes.push((SpendScopeKind::Org, self.org_id.as_str()));
        scopes
    }

    /// The key of the window of `window_kind` that a turn of these scopes at
    /// `at_ms` falls in, for scope `scope`; `None` for a `per_campaign`
    /// window of a turn with no campaign.
    fn window_key(
        &self,
        (scope_kind, scope_id): (SpendScopeKind, &str),
        window_kind: SpendWindowKind,
        at_ms: i64,
    ) -> Option<SpendRollupKey> {
        let window_id = match window_kind {
            SpendWindowKind::PerBranch => self.session_id.clone(),
            SpendWindowKind::PerCampaign => self.campaign_id.clone()?,
            SpendWindowKind::Daily | SpendWindowKind::Weekly | SpendWindowKind::Monthly => {
                String::new()
            }
        };
        Some(SpendRollupKey {
            scope_kind,
            scope_id: scope_id.to_string(),
            window_kind,
            window_id,
            window_start_ms: window_kind.window_start_ms(at_ms),
        })
    }

    /// Every rollup row a turn of these scopes at `at_ms` updates, in key
    /// order (see the module documentation).
    pub fn rollup_keys(&self, at_ms: i64) -> Vec<SpendRollupKey> {
        let mut keys: Vec<SpendRollupKey> = self
            .scopes()
            .into_iter()
            .flat_map(|scope| {
                SpendWindowKind::ALL
                    .iter()
                    .filter_map(move |window| self.window_key(scope, *window, at_ms))
            })
            .collect();
        keys.sort();
        keys
    }

    /// The rollup row of one scope's window that a turn of these scopes at
    /// `at_ms` updates: the key the pre-turn gate reads and the warning and
    /// breaker updates of [`SpendLedgerStore::mark_warned`] and
    /// [`SpendLedgerStore::arm_breaker`] address. `None` for a `per_campaign`
    /// window of a turn with no campaign.
    pub fn rollup_key(
        &self,
        scope_kind: SpendScopeKind,
        scope_id: &str,
        window_kind: SpendWindowKind,
        at_ms: i64,
    ) -> Option<SpendRollupKey> {
        self.window_key((scope_kind, scope_id), window_kind, at_ms)
    }

    /// Refuse empty identifiers: a scope id of `''` would merge unrelated
    /// spend into one row.
    fn validate(&self) -> Result<()> {
        let required = [
            ("org_id", self.org_id.as_str()),
            ("session_id", self.session_id.as_str()),
            ("role", self.role.as_str()),
        ];
        let optional = [
            ("team_id", self.team_id.as_deref()),
            ("campaign_id", self.campaign_id.as_deref()),
        ];
        let empty = required
            .into_iter()
            .chain(optional.into_iter().filter_map(|(name, value)| value.map(|v| (name, v))))
            .find(|(_, value)| value.is_empty());
        match empty {
            Some((name, _)) => Err(Error::generic(format!(
                "a spend ledger turn needs a non-empty {name}"
            ))),
            None => Ok(()),
        }
    }
}

/// A count as the `bigint` column stores it.
fn column_count(name: &str, value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| {
        Error::generic(format!(
            "spend ledger {name} {value} does not fit the column"
        ))
    })
}

/// A stored count back as `u64`; the columns' CHECKs keep them non-negative.
fn stored_count(row: &sqlx::any::AnyRow, column: &str) -> Result<u64> {
    let value: i64 = row.try_get(column)?;
    u64::try_from(value).map_err(|_| {
        Error::generic(format!(
            "spend ledger column {column} holds a negative value {value}"
        ))
    })
}

/// The calendar window of `kind` starting at `start_ms`, as `[start, end)`
/// Unix milliseconds. Its end is the start of the next window: a day or a
/// week later, or the first of the next month, which is the start of the
/// month holding the day 32 days after a month's first.
fn calendar_window_range(kind: SpendWindowKind, start_ms: i64) -> (i64, i64) {
    const DAY_MS: i64 = 86_400_000;
    let end = match kind {
        SpendWindowKind::Daily => start_ms.saturating_add(DAY_MS),
        SpendWindowKind::Weekly => start_ms.saturating_add(7 * DAY_MS),
        SpendWindowKind::Monthly => {
            SpendWindowKind::Monthly.window_start_ms(start_ms.saturating_add(32 * DAY_MS))
        }
        SpendWindowKind::PerBranch | SpendWindowKind::PerCampaign => i64::MAX,
    };
    (start_ms, end)
}

const ROLLUP_COLUMNS: &str = "scope_kind, scope_id, window_kind, window_id, window_start_ms, \
     spent_microdollars, spent_tokens, unpriced_requests, last_warned_percent, \
     breaker_tripped_at_ms";

const ENTRY_COLUMNS: &str = "entry_id, org_id, team_id, campaign_id, session_id, role, \
     request_id, provider, model, credential_account, uncached_input_tokens, cache_read_tokens, \
     cache_write_5m_tokens, cache_write_1h_tokens, cache_write_default_tokens, output_tokens, \
     cost_microdollars, recorded_at_ms";

fn rollup_row(row: &sqlx::any::AnyRow) -> Result<SpendWindowRollup> {
    let scope_kind: String = row.try_get("scope_kind")?;
    let window_kind: String = row.try_get("window_kind")?;
    Ok(SpendWindowRollup {
        key: SpendRollupKey {
            scope_kind: SpendScopeKind::parse(&scope_kind).ok_or_else(|| {
                Error::generic(format!("unknown spend scope kind {scope_kind:?}"))
            })?,
            scope_id: row.try_get("scope_id")?,
            window_kind: SpendWindowKind::parse(&window_kind).ok_or_else(|| {
                Error::generic(format!("unknown spend window kind {window_kind:?}"))
            })?,
            window_id: row.try_get("window_id")?,
            window_start_ms: row.try_get("window_start_ms")?,
        },
        spent_microdollars: stored_count(row, "spent_microdollars")?,
        spent_tokens: stored_count(row, "spent_tokens")?,
        unpriced_requests: stored_count(row, "unpriced_requests")?,
        last_warned_percent: row.try_get("last_warned_percent")?,
        breaker_tripped_at_ms: row.try_get("breaker_tripped_at_ms")?,
    })
}

fn entry_row(row: &sqlx::any::AnyRow) -> Result<SpendLedgerEntry> {
    let cost: Option<i64> = row.try_get("cost_microdollars")?;
    Ok(SpendLedgerEntry {
        entry_id: row.try_get("entry_id")?,
        turn: SpendTurn {
            scopes: SpendTurnScopes {
                org_id: row.try_get("org_id")?,
                team_id: row.try_get("team_id")?,
                campaign_id: row.try_get("campaign_id")?,
                session_id: row.try_get("session_id")?,
                role: row.try_get("role")?,
            },
            request_id: row.try_get("request_id")?,
            provider: row.try_get("provider")?,
            model: row.try_get("model")?,
            credential_account: row.try_get("credential_account")?,
            usage: SpendTurnUsage {
                uncached_input: stored_count(row, "uncached_input_tokens")?,
                cache_read: stored_count(row, "cache_read_tokens")?,
                cache_write_5m: stored_count(row, "cache_write_5m_tokens")?,
                cache_write_1h: stored_count(row, "cache_write_1h_tokens")?,
                cache_write_default: stored_count(row, "cache_write_default_tokens")?,
                output: stored_count(row, "output_tokens")?,
            },
            cost_microdollars: cost
                .map(|value| {
                    u64::try_from(value).map_err(|_| {
                        Error::generic(format!("spend ledger cost {value} is negative"))
                    })
                })
                .transpose()?,
            recorded_at_ms: row.try_get("recorded_at_ms")?,
        },
    })
}

/// The unit of a budget top-up: a USD cap's microdollars or a token cap's
/// tokens. A subscription-window cap has no top-up: no approval clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendApprovalUnit {
    /// Microdollars.
    Usd,
    /// Tokens.
    Tokens,
}

impl SpendApprovalUnit {
    /// The `unit` column's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Usd => "usd",
            Self::Tokens => "tokens",
        }
    }
}

/// One budget approval: a top-up of one tripped ceiling, the explicit top-ups
/// of the other ceilings it raises with it, and what the transaction checks
/// them against ([`SpendLedgerStore::approve_budget`]). The "ancestor" names
/// are round D's, when only the levels above the tripped one were checked;
/// since round D2 they cover every other ceiling of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetApproval {
    /// The organization.
    pub org_id: String,
    /// The department (team key) the window belongs to, for the audit rows.
    pub team_id: Option<String>,
    /// The tripped window (the rollup row's key).
    pub key: SpendRollupKey,
    /// The unit of the top-up.
    pub unit: SpendApprovalUnit,
    /// The top-up, in the unit's integer. Positive.
    pub delta: u64,
    /// What the raised ceiling is computed from.
    pub ceiling: BudgetCeilingBase,
    /// The ceiling's hard threshold, 0-100.
    pub hard_limit_percent: u8,
    /// When it tripped, Unix milliseconds: an approval of the same window at
    /// or after it already answered this pause.
    pub tripped_at_ms: i64,
    /// Every other ceiling the resumed session's next turn is weighed
    /// against: each capped unit of each window of every level, the tripped
    /// ceiling excepted (`specs/Spend-Circuit-Breakers.md` § "CLI: `ah session
    /// resume <id> --approve-budget <delta>`"). That is an ancestor level's
    /// ceiling, a narrower level's, and another window or unit of the
    /// tripped level. The transaction decides which of them would trip
    /// again.
    pub ancestors: Vec<BudgetAncestorCeiling>,
    /// The explicit top-ups of other levels, at most one per level and unit,
    /// each an addition or an absolute new ceiling ([`BudgetTopUpAmount`]),
    /// which the transaction turns into each window's difference from its
    /// ceiling in force.
    pub ancestor_top_ups: Vec<BudgetAncestorTopUp>,
    /// The approving account, when one is authenticated.
    pub approved_by_user_id: Option<String>,
    /// The approving `[[org.people]]` id; `None` in a solo workspace.
    pub approved_by_person_id: Option<String>,
    /// The approver's monthly USD envelope in microdollars, `None` when it is
    /// unlimited (or the workspace is solo).
    pub envelope_microdollars: Option<u64>,
    /// The start of the calendar month (UTC) the envelope is consumed in.
    pub month_start_ms: i64,
    /// The approver's note.
    pub reason: Option<String>,
    /// When the approval is made, Unix milliseconds.
    pub created_at_ms: i64,
}

/// One ceiling other than the tripped one, as the policy resolves it now, in
/// one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetAncestorCeiling {
    /// The level.
    pub level: SpendScopeKind,
    /// The window instance the resumed session's next turn falls in.
    pub key: SpendRollupKey,
    /// The capped unit.
    pub unit: SpendApprovalUnit,
    /// The policy's cap of the window, before approved top-ups.
    pub policy_cap: u64,
    /// The cap's hard threshold, 0-100.
    pub hard_limit_percent: u8,
}

/// An explicit top-up of one level in one unit: it raises each of that
/// level's ceilings in that unit that would otherwise trip again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetAncestorTopUp {
    /// The level.
    pub level: SpendScopeKind,
    /// The unit.
    pub unit: SpendApprovalUnit,
    /// How much each re-tripping ceiling of the level is raised.
    pub amount: BudgetTopUpAmount,
}

/// What an explicit top-up of a level does to each of its ceilings in the
/// unit that would trip again (`specs/Spend-Circuit-Breakers.md` § "CLI: `ah
/// session resume <id> --approve-budget <delta>`", the `--top-up` grammar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetTopUpAmount {
    /// Raise each of them by the same amount, in the unit's integer
    /// (positive). It must cover the largest of their gaps.
    Add(u64),
    /// Make the amount, in the unit's integer, the new ceiling of each of
    /// them (operator decision of 2026-11-24, M5-1 (b)): each gets its own
    /// row, recorded as its difference from that window's ceiling in force.
    /// It must be above every such ceiling in force and leave every such
    /// window below its hard threshold
    /// ([`BudgetApprovalOutcome::AbsoluteTopUpInvalid`] otherwise).
    Set(u64),
}

impl BudgetTopUpAmount {
    /// The amount as given: the addition, or the new ceiling.
    pub fn value(self) -> u64 {
        match self {
            Self::Add(value) | Self::Set(value) => value,
        }
    }
}

/// Why an absolute top-up ([`BudgetTopUpAmount::Set`]) cannot be the new
/// ceiling of one of its level's windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbsoluteTopUpFault {
    /// It is not above the window's ceiling in force, so it would lower the
    /// ceiling or leave it as it is.
    NotAboveCeiling,
    /// It is not above what the window already spent.
    NotAboveSpend,
    /// It is above both, but the window's spend would still stand at its hard
    /// threshold (a `hard_limit_percent` below 100), so it would trip again.
    StillTrips,
}

/// One ceiling that would trip again after an approval, with the smallest
/// top-up that clears it: the per-ceiling detail behind a
/// [`BudgetAncestorGap`], so a refusal can name whose ceiling it is (a
/// resumed sibling's own, M5-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetCeilingGap {
    /// The level.
    pub level: SpendScopeKind,
    /// The window.
    pub key: SpendRollupKey,
    /// The unit.
    pub unit: SpendApprovalUnit,
    /// The smallest top-up that clears it; `None` when none does.
    pub minimum: Option<u64>,
}

/// A level with a ceiling that would trip again after the approval, with the
/// smallest top-up that clears every such ceiling of it in the unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetAncestorGap {
    /// The level.
    pub level: SpendScopeKind,
    /// The unit.
    pub unit: SpendApprovalUnit,
    /// The smallest top-up in the unit's integer that leaves every ceiling of
    /// the level in the unit below its hard threshold; `None` when no top-up
    /// does (a hard threshold of 0%).
    pub minimum: Option<u64>,
}

/// A ceiling other than the tripped one that an approval raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetRaisedCeiling {
    /// Its `spend_budget_overrides` row.
    pub override_id: String,
    /// The level.
    pub level: SpendScopeKind,
    /// The window.
    pub key: SpendRollupKey,
    /// The unit.
    pub unit: SpendApprovalUnit,
    /// The top-up.
    pub delta: u64,
    /// The effective ceiling after it.
    pub new_limit: u64,
    /// The window's committed spend.
    pub spent: u64,
}

/// What [`SpendLedgerStore::approve_budget`] raises: the effective ceiling
/// is `base_policy_ceiling + sum(active_overrides)`
/// (`specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit Trail",
/// step 3), recomputed inside the transaction. A window no current cap caps
/// has nothing to approve: the session paused on it is released instead
/// (§ "Release when no cap blocks"), so there is no base for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetCeilingBase {
    /// The current cap of the window as the layers resolve it now (the
    /// policy's, or the task's own ceiling on its `per_campaign` window). The
    /// transaction adds every approved top-up of the window, this one
    /// included, so a policy edited since the trip is honoured.
    Policy(u64),
}

/// What [`SpendLedgerStore::approve_budget`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetApprovalOutcome {
    /// The audit rows are written and the raised windows' breakers disarmed.
    Approved {
        /// The tripped ceiling's new `spend_budget_overrides` row, which is
        /// also the approval's id (`approval_id` of every row it wrote).
        override_id: String,
        /// The effective ceiling after the top-up.
        new_limit: u64,
        /// The window's committed spend.
        spent: u64,
        /// The other ceilings raised with it, each with its own row.
        ancestors: Vec<BudgetRaisedCeiling>,
        /// What the approval charged the approver's envelope: its largest
        /// USD top-up, microdollars (0 when it raised no USD ceiling).
        envelope_charge: u64,
    },
    /// The approver's envelope does not hold this approval; nothing written.
    EnvelopeExceeded {
        /// Microdollars the approver already approved this month.
        used_before: u64,
        /// The approver's monthly envelope, microdollars.
        envelope: u64,
        /// What this approval would charge: its largest USD top-up.
        charge: u64,
    },
    /// The window was topped up after the trip; nothing written.
    AlreadyApproved,
    /// The top-up leaves the window at or above its hard threshold; nothing
    /// written.
    StillTripped {
        /// The window's committed spend.
        spent: u64,
        /// The ceiling the top-up would have made.
        new_limit: u64,
    },
    /// Other ceilings would trip again on the resumed session's next turn
    /// and the approval does not top each of their levels up enough;
    /// nothing written. Every level that would trip again is listed, in the order of
    /// [`BudgetApproval::ancestors`].
    AncestorTopUpsRequired {
        /// Each such level with its smallest sufficient top-up.
        gaps: Vec<BudgetAncestorGap>,
        /// Each ceiling that would trip again, in the order of
        /// [`BudgetApproval::ancestors`], with its own smallest top-up.
        ceilings: Vec<BudgetCeilingGap>,
    },
    /// An absolute top-up of a level cannot be the new ceiling of one of the
    /// level's windows that would trip again; nothing written. The first such
    /// window, in the order of [`BudgetApproval::ancestors`], is named.
    AbsoluteTopUpInvalid {
        /// The level.
        level: SpendScopeKind,
        /// The window.
        key: SpendRollupKey,
        /// The unit.
        unit: SpendApprovalUnit,
        /// The new ceiling the top-up asked for.
        new_ceiling: u64,
        /// The window's ceiling in force.
        in_force: u64,
        /// The window's committed spend.
        spent: u64,
        /// The window's hard threshold, 0-100.
        hard_limit_percent: u8,
        /// Why it cannot be the window's new ceiling.
        fault: AbsoluteTopUpFault,
    },
    /// An explicit top-up names a level and unit with no ceiling that would
    /// trip again; nothing written.
    TopUpNotRequired {
        /// The level.
        level: SpendScopeKind,
        /// The unit.
        unit: SpendApprovalUnit,
        /// Whether the level has a ceiling in the unit at all (it does, and
        /// none would trip again) or not.
        bound: bool,
    },
}

/// One other ceiling as the approval transaction found it
/// ([`SpendLedgerStore::approve_budget`], checks 3 and 4).
struct Standing<'a> {
    ancestor: &'a BudgetAncestorCeiling,
    /// The window's committed spend.
    spent: u64,
    /// The policy's cap plus the window's approved top-ups.
    in_force: u64,
    /// Whether the resumed session's next turn would trip it again.
    trips_again: bool,
    /// The smallest top-up that clears it ([`minimum_top_up`]).
    minimum: Option<u64>,
}

/// Whether `spent` is below the hard threshold of `ceiling`: the trip rule of
/// `ah_llm_cost::SpendEnforcer`, `spent * 100 < ceiling * hard_limit_percent`.
pub fn below_hard_threshold(spent: u64, ceiling: u64, hard_limit_percent: u8) -> bool {
    u128::from(spent) * 100 < u128::from(ceiling) * u128::from(hard_limit_percent)
}

/// The smallest top-up of a ceiling now `ceiling` that brings `spent` below
/// its hard threshold ([`below_hard_threshold`]): 0 when it already is, and
/// `None` when no top-up does (a threshold of 0%) or the ceiling would
/// overflow.
pub fn minimum_top_up(spent: u64, ceiling: u64, hard_limit_percent: u8) -> Option<u64> {
    if below_hard_threshold(spent, ceiling, hard_limit_percent) {
        return Some(0);
    }
    if hard_limit_percent == 0 {
        return None;
    }
    // The smallest ceiling `c` with `c * hard > spent * 100`.
    let needed = u128::from(spent) * 100 / u128::from(hard_limit_percent) + 1;
    u64::try_from(needed.checked_sub(u128::from(ceiling))?).ok()
}

/// How much of a monthly envelope `person_id`'s approvals since a time used:
/// one charge per approval, its largest USD top-up, summed. A row written
/// before `approval_id` existed is an approval of its own. The cast keeps one
/// integer type on both backends: PostgreSQL's SUM over BIGINT is NUMERIC.
const ENVELOPE_USED_SQL: &str = "SELECT CAST(COALESCE(SUM(charge), 0) AS BIGINT) AS approved \
     FROM (SELECT MAX(delta_microdollars) AS charge FROM spend_budget_overrides \
     WHERE org_id = ? AND approved_by_person_id = ? AND unit = 'usd' AND created_at_ms >= ? \
     GROUP BY COALESCE(approval_id, override_id)) AS approvals";

/// The spend one session made on one model within a window
/// ([`SpendLedgerStore::window_shares`]): the six token categories of its
/// turns summed, and their cost.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpendWindowShare {
    /// The session (branch).
    pub session_id: String,
    /// The model that served the turns.
    pub model: String,
    /// The tokens of the turns, per category.
    pub usage: SpendTurnUsage,
    /// The priced turns' cost, microdollars.
    pub cost_microdollars: u64,
    /// How many of the turns were unpriced (no cost recorded).
    pub unpriced_turns: u64,
}

/// Store over the spend ledger tables.
#[derive(Debug, Clone, Copy)]
pub struct SpendLedgerStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SpendLedgerStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record `turn` and add it to every rollup of its scopes, in one
    /// transaction. A turn whose `(session_id, request_id)` is already
    /// recorded writes nothing ([`SpendRecordOutcome::AlreadyRecorded`]),
    /// whatever its other values.
    pub async fn record_turn(&self, turn: &SpendTurn) -> Result<SpendRecordOutcome> {
        turn.scopes.validate()?;
        if turn.request_id.is_empty() {
            return Err(Error::generic(
                "a spend ledger turn needs a non-empty request_id",
            ));
        }
        let usage = &turn.usage;
        let tokens = usage
            .total()
            .ok_or_else(|| Error::generic("the turn's token categories overflow when summed"))?;
        let tokens = column_count("token total", tokens)?;
        let cost = turn
            .cost_microdollars
            .map(|cost| column_count("cost_microdollars", cost))
            .transpose()?;
        let entry_id = uuid::Uuid::now_v7().to_string();

        let mut tx = self.pool.begin().await?;
        // The entry's insert is the transaction's first statement, so on
        // SQLite it takes the write lock before anything is read
        // (`specs/State-Persistence.md`, "A transaction that will write must
        // write first").
        let insert = portable_conn(
            &mut tx,
            &format!(
                "INSERT INTO spend_ledger_entries ({ENTRY_COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (session_id, request_id) DO NOTHING"
            ),
        );
        let written = sqlx::query(&insert)
            .bind(entry_id.as_str())
            .bind(turn.scopes.org_id.as_str())
            .bind(turn.scopes.team_id.as_deref())
            .bind(turn.scopes.campaign_id.as_deref())
            .bind(turn.scopes.session_id.as_str())
            .bind(turn.scopes.role.as_str())
            .bind(turn.request_id.as_str())
            .bind(turn.provider.as_str())
            .bind(turn.model.as_str())
            .bind(turn.credential_account.as_deref())
            .bind(column_count("uncached_input", usage.uncached_input)?)
            .bind(column_count("cache_read", usage.cache_read)?)
            .bind(column_count("cache_write_5m", usage.cache_write_5m)?)
            .bind(column_count("cache_write_1h", usage.cache_write_1h)?)
            .bind(column_count(
                "cache_write_default",
                usage.cache_write_default,
            )?)
            .bind(column_count("output", usage.output)?)
            .bind(cost)
            .bind(turn.recorded_at_ms)
            .execute(&mut *tx)
            .await?;
        if written.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(SpendRecordOutcome::AlreadyRecorded);
        }

        let keys = turn.scopes.rollup_keys(turn.recorded_at_ms);
        let values = vec!["(?, ?, ?, ?, ?, ?, ?, ?, ?)"; keys.len()].join(", ");
        let upsert = portable_conn(
            &mut tx,
            &format!(
                "INSERT INTO spend_window_rollups \
                 (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms, \
                  spent_microdollars, spent_tokens, unpriced_requests) \
                 VALUES {values} \
                 ON CONFLICT (org_id, scope_kind, scope_id, window_kind, window_id, \
                              window_start_ms) DO UPDATE SET \
                 spent_microdollars = spend_window_rollups.spent_microdollars \
                                      + excluded.spent_microdollars, \
                 spent_tokens = spend_window_rollups.spent_tokens + excluded.spent_tokens, \
                 unpriced_requests = spend_window_rollups.unpriced_requests \
                                     + excluded.unpriced_requests"
            ),
        );
        let mut query = sqlx::query(&upsert);
        for key in &keys {
            query = query
                .bind(turn.scopes.org_id.as_str())
                .bind(key.scope_kind.as_str())
                .bind(key.scope_id.as_str())
                .bind(key.window_kind.as_str())
                .bind(key.window_id.as_str())
                .bind(key.window_start_ms)
                .bind(cost.unwrap_or(0))
                .bind(tokens)
                .bind(i64::from(cost.is_none()));
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(SpendRecordOutcome::Recorded { entry_id })
    }

    /// Record that the warning for `percent` was emitted for the window at
    /// `key`, unless the row already carries that percentage or a higher one.
    /// Returns `true` only for the call that moved the row, so a warning is
    /// emitted once per crossing even when turns settle concurrently.
    pub async fn mark_warned(
        &self,
        org_id: &str,
        key: &SpendRollupKey,
        percent: i64,
    ) -> Result<bool> {
        let sql = portable(
            self.pool,
            "UPDATE spend_window_rollups SET last_warned_percent = ? \
             WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
             AND window_id = ? AND window_start_ms = ? AND last_warned_percent < ?",
        )
        .await?;
        let written = sqlx::query(&sql)
            .bind(percent)
            .bind(org_id)
            .bind(key.scope_kind.as_str())
            .bind(key.scope_id.as_str())
            .bind(key.window_kind.as_str())
            .bind(key.window_id.as_str())
            .bind(key.window_start_ms)
            .bind(percent)
            .execute(self.pool)
            .await?;
        Ok(written.rows_affected() > 0)
    }

    /// Arm the circuit breaker of the window at `key` at `at_ms`, unless it
    /// is already armed (`breaker_tripped_at_ms` keeps the first trip).
    /// Returns `true` only for the call that armed it.
    pub async fn arm_breaker(
        &self,
        org_id: &str,
        key: &SpendRollupKey,
        at_ms: i64,
    ) -> Result<bool> {
        let sql = portable(
            self.pool,
            "UPDATE spend_window_rollups SET breaker_tripped_at_ms = ? \
             WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
             AND window_id = ? AND window_start_ms = ? AND breaker_tripped_at_ms IS NULL",
        )
        .await?;
        let written = sqlx::query(&sql)
            .bind(at_ms)
            .bind(org_id)
            .bind(key.scope_kind.as_str())
            .bind(key.scope_id.as_str())
            .bind(key.window_kind.as_str())
            .bind(key.window_id.as_str())
            .bind(key.window_start_ms)
            .execute(self.pool)
            .await?;
        Ok(written.rows_affected() > 0)
    }

    /// The rollup row of `org_id` at `key`, if any turn has reached it.
    pub async fn rollup(
        &self,
        org_id: &str,
        key: &SpendRollupKey,
    ) -> Result<Option<SpendWindowRollup>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {ROLLUP_COLUMNS} FROM spend_window_rollups \
                 WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
                 AND window_id = ? AND window_start_ms = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(key.scope_kind.as_str())
            .bind(key.scope_id.as_str())
            .bind(key.window_kind.as_str())
            .bind(key.window_id.as_str())
            .bind(key.window_start_ms)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(rollup_row).transpose()
    }

    /// The existing rollup rows that a turn of `scopes` at `at_ms` would
    /// update ([`SpendTurnScopes::rollup_keys`]), in key order: the
    /// committed spend the pre-turn gate weighs. A key with no row has spent
    /// nothing and is absent.
    pub async fn turn_rollups(
        &self,
        scopes: &SpendTurnScopes,
        at_ms: i64,
    ) -> Result<Vec<SpendWindowRollup>> {
        let keys = scopes.rollup_keys(at_ms);
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {ROLLUP_COLUMNS} FROM spend_window_rollups \
                 WHERE org_id = ? AND scope_kind = ? AND scope_id = ?"
            ),
        )
        .await?;
        let mut found = Vec::new();
        for (scope_kind, scope_id) in scopes.scopes() {
            let rows = sqlx::query(&sql)
                .bind(scopes.org_id.as_str())
                .bind(scope_kind.as_str())
                .bind(scope_id)
                .fetch_all(self.pool)
                .await?;
            for row in &rows {
                let rollup = rollup_row(row)?;
                if keys.binary_search(&rollup.key).is_ok() {
                    found.push(rollup);
                }
            }
        }
        found.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(found)
    }

    /// The USD top-ups `person_id` of `org_id` approved at or after
    /// `since_ms`, in microdollars from `spend_budget_overrides`: how much of
    /// their `[org.spend]` monthly envelope is already used when `since_ms` is
    /// the start of the calendar month (`specs/Spend-Circuit-Breakers.md`
    /// § "Smart Inbox Escalation & Notification Routing" and § "Authority
    /// Check and Audit Trail"). An approval that raised several ceilings (the
    /// tripped one and its ancestors, rows sharing an `approval_id`) is
    /// charged its largest USD top-up, not their sum. Token top-ups carry no
    /// USD amount and are not counted.
    pub async fn approved_usd_microdollars_since(
        &self,
        org_id: &str,
        person_id: &str,
        since_ms: i64,
    ) -> Result<u64> {
        let sql = portable(self.pool, ENVELOPE_USED_SQL).await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(person_id)
            .bind(since_ms)
            .fetch_one(self.pool)
            .await?;
        let approved: i64 = row.try_get("approved")?;
        Ok(u64::try_from(approved).unwrap_or(0))
    }

    /// The approved top-ups of the window at `key`, summed per unit from
    /// `spend_budget_overrides`: `(microdollars, tokens)`. The spend gate
    /// adds them to the policy's cap of that scope and window, which makes
    /// the effective ceiling `base_policy_ceiling + sum(active_overrides)`
    /// (`specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit
    /// Trail"). An override belongs to one window instance (the same key a
    /// rollup row has), so a top-up of today's window is not one of
    /// tomorrow's.
    pub async fn override_totals(&self, org_id: &str, key: &SpendRollupKey) -> Result<(u64, u64)> {
        let sql = portable(
            self.pool,
            // The casts keep one integer type on both backends.
            "SELECT CAST(COALESCE(SUM(delta_microdollars), 0) AS BIGINT) AS usd, \
             CAST(COALESCE(SUM(delta_tokens), 0) AS BIGINT) AS tokens \
             FROM spend_budget_overrides \
             WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
             AND window_id = ? AND window_start_ms = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(key.scope_kind.as_str())
            .bind(key.scope_id.as_str())
            .bind(key.window_kind.as_str())
            .bind(key.window_id.as_str())
            .bind(key.window_start_ms)
            .fetch_one(self.pool)
            .await?;
        let usd: i64 = row.try_get("usd")?;
        let tokens: i64 = row.try_get("tokens")?;
        Ok((
            u64::try_from(usd).unwrap_or(0),
            u64::try_from(tokens).unwrap_or(0),
        ))
    }

    /// The newest top-up of the window at `key`, Unix milliseconds; `None`
    /// when nobody approved one. A breaker trip that predates it is stale: it
    /// was decided against the ceiling the approval raised.
    pub async fn latest_override_at(
        &self,
        org_id: &str,
        key: &SpendRollupKey,
    ) -> Result<Option<i64>> {
        let sql = portable(
            self.pool,
            "SELECT MAX(created_at_ms) AS latest FROM spend_budget_overrides \
             WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
             AND window_id = ? AND window_start_ms = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(key.scope_kind.as_str())
            .bind(key.scope_id.as_str())
            .bind(key.window_kind.as_str())
            .bind(key.window_id.as_str())
            .bind(key.window_start_ms)
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get::<Option<i64>, _>("latest")?)
    }

    /// Record a budget approval in one transaction
    /// (`specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit
    /// Trail"): write the tripped ceiling's `spend_budget_overrides` audit
    /// row, then, before committing, check that
    ///
    /// 1. nobody approved a top-up of the same window since the trip
    ///    ([`BudgetApproval::tripped_at_ms`]): a second approver racing the
    ///    first would otherwise raise the ceiling twice
    ///    ([`BudgetApprovalOutcome::AlreadyApproved`]);
    /// 2. the window's committed spend is below the new ceiling's hard
    ///    threshold, `spent * 100 < new_ceiling * hard_limit_percent`
    ///    ([`BudgetApprovalOutcome::StillTripped`]), so the resumed session is
    ///    not refused again on its next turn. The new ceiling is recomputed
    ///    in the transaction ([`BudgetCeilingBase`]): the policy's cap now
    ///    plus every approved top-up of the window, this one included;
    /// 3. every explicit top-up of another level names a level and unit with
    ///    a ceiling that would trip again without it
    ///    ([`BudgetApprovalOutcome::TopUpNotRequired`]), and an absolute one
    ///    ([`BudgetTopUpAmount::Set`]) is above the ceiling in force and the
    ///    spend of each such window of its level and leaves each below its
    ///    hard threshold ([`BudgetApprovalOutcome::AbsoluteTopUpInvalid`],
    ///    naming the first window it fails);
    /// 4. every other ceiling ([`BudgetApproval::ancestors`]) that would trip
    ///    again on the resumed session's next turn (the same rule as check 2,
    ///    on the ceiling in force: the policy's cap plus the window's approved
    ///    top-ups) has an explicit top-up of its level and unit that clears
    ///    it ([`BudgetApprovalOutcome::AncestorTopUpsRequired`], naming every
    ///    such level and its smallest sufficient top-up, the largest over the
    ///    level's re-tripping ceilings in the unit; an absolute top-up was
    ///    checked per window in 3). Each such ceiling then gets its own audit
    ///    row: the level's one addition, or its own difference to the
    ///    absolute top-up's new ceiling;
    /// 5. the approver's USD approvals since [`BudgetApproval::month_start_ms`],
    ///    this one included, stay within their monthly envelope
    ///    ([`BudgetApprovalOutcome::EnvelopeExceeded`]). An approval is
    ///    charged once: its largest USD top-up among every ceiling it raises,
    ///    not their sum ([`Self::approved_usd_microdollars_since`]).
    ///
    /// Every row of the approval carries the tripped row's `override_id` as
    /// its `approval_id`. Any failed check rolls every row back. On success
    /// the breaker of each raised window is disarmed
    /// (`breaker_tripped_at_ms = NULL`), so a later turn that reaches a raised
    /// ceiling arms it, and signals, again.
    ///
    /// Approvals of one organization are serialized, so two concurrent
    /// approvals cannot both pass check 1 or both spend the same envelope:
    /// on PostgreSQL by a transaction-scoped advisory lock keyed by the
    /// organization, taken first; on SQLite by the insert being the
    /// transaction's first statement, which takes the database's write lock
    /// before anything is read (`specs/State-Persistence.md`, "A transaction
    /// that will write must write first").
    pub async fn approve_budget(&self, approval: &BudgetApproval) -> Result<BudgetApprovalOutcome> {
        if approval.delta == 0 {
            return Err(Error::generic("a budget top-up must be positive"));
        }
        for (index, top_up) in approval.ancestor_top_ups.iter().enumerate() {
            if top_up.amount.value() == 0 {
                return Err(Error::generic("an ancestor top-up must be positive"));
            }
            if approval.ancestor_top_ups[..index]
                .iter()
                .any(|earlier| earlier.level == top_up.level && earlier.unit == top_up.unit)
            {
                return Err(Error::generic(format!(
                    "the {} level is topped up twice in {}",
                    top_up.level.as_str(),
                    top_up.unit.as_str()
                )));
            }
            // Checked here, before anything is written, so the row insert
            // below cannot fail half way. A row's delta is at most the amount
            // (an absolute top-up's is its difference from a positive ceiling
            // in force below it).
            column_count("delta", top_up.amount.value())?;
        }
        let override_id = uuid::Uuid::now_v7().to_string();
        let key = &approval.key;

        let mut tx = self.pool.begin().await?;
        if crate::db_time::conn_is_postgres(&mut tx) {
            sqlx::query(
                "SELECT pg_catalog.pg_advisory_xact_lock( \
                 pg_catalog.hashtextextended($1, 0))",
            )
            .bind(format!("spend-budget-approval|{}", approval.org_id))
            .execute(&mut *tx)
            .await?;
        }
        insert_override(
            &mut tx,
            approval,
            &override_id,
            &override_id,
            key,
            approval.unit,
            approval.delta,
        )
        .await?;

        // 1. Another approval of this window since the trip.
        let earlier = portable_conn(
            &mut tx,
            "SELECT COUNT(*) AS earlier FROM spend_budget_overrides \
             WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
             AND window_id = ? AND window_start_ms = ? AND created_at_ms >= ? \
             AND override_id <> ?",
        );
        let earlier: i64 = sqlx::query(&earlier)
            .bind(approval.org_id.as_str())
            .bind(key.scope_kind.as_str())
            .bind(key.scope_id.as_str())
            .bind(key.window_kind.as_str())
            .bind(key.window_id.as_str())
            .bind(key.window_start_ms)
            .bind(approval.tripped_at_ms)
            .bind(override_id.as_str())
            .fetch_one(&mut *tx)
            .await?
            .try_get("earlier")?;
        if earlier > 0 {
            tx.rollback().await?;
            return Ok(BudgetApprovalOutcome::AlreadyApproved);
        }

        // 2. The tripped window must be below the raised ceiling's hard
        // threshold. The ceiling is recomputed here, under the
        // serialization above: the policy's cap plus every top-up of the
        // window, this one included.
        let BudgetCeilingBase::Policy(base) = approval.ceiling;
        let new_limit = base
            .checked_add(approved_in_window(&mut tx, &approval.org_id, key, approval.unit).await?);
        let Some(new_limit) = new_limit else {
            tx.rollback().await?;
            return Err(Error::generic("the raised ceiling overflows"));
        };
        let spent = spent_in_window(&mut tx, &approval.org_id, key, approval.unit).await?;
        if !below_hard_threshold(spent, new_limit, approval.hard_limit_percent) {
            tx.rollback().await?;
            return Ok(BudgetApprovalOutcome::StillTripped { spent, new_limit });
        }

        // 3 and 4. The other ceilings as they stand now: which would trip
        // again on the resumed session's next turn, and what clears each.
        let mut standing = Vec::with_capacity(approval.ancestors.len());
        for ancestor in &approval.ancestors {
            let approved =
                approved_in_window(&mut tx, &approval.org_id, &ancestor.key, ancestor.unit).await?;
            let spent =
                spent_in_window(&mut tx, &approval.org_id, &ancestor.key, ancestor.unit).await?;
            let in_force = ancestor.policy_cap.saturating_add(approved);
            standing.push(Standing {
                ancestor,
                spent,
                in_force,
                trips_again: !below_hard_threshold(spent, in_force, ancestor.hard_limit_percent),
                minimum: minimum_top_up(spent, in_force, ancestor.hard_limit_percent),
            });
        }
        for top_up in &approval.ancestor_top_ups {
            let of_level = || {
                standing.iter().filter(|ceiling| {
                    ceiling.ancestor.level == top_up.level && ceiling.ancestor.unit == top_up.unit
                })
            };
            if !of_level().any(|ceiling| ceiling.trips_again) {
                tx.rollback().await?;
                return Ok(BudgetApprovalOutcome::TopUpNotRequired {
                    level: top_up.level,
                    unit: top_up.unit,
                    bound: of_level().next().is_some(),
                });
            }
            // An absolute top-up is the new ceiling of each of the level's
            // windows that would trip again (M5-1 (b)): it must raise every
            // one of them and clear every one of them.
            if let BudgetTopUpAmount::Set(new_ceiling) = top_up.amount {
                for ceiling in of_level().filter(|ceiling| ceiling.trips_again) {
                    let fault = if new_ceiling <= ceiling.in_force {
                        Some(AbsoluteTopUpFault::NotAboveCeiling)
                    } else if new_ceiling <= ceiling.spent {
                        Some(AbsoluteTopUpFault::NotAboveSpend)
                    } else if !below_hard_threshold(
                        ceiling.spent,
                        new_ceiling,
                        ceiling.ancestor.hard_limit_percent,
                    ) {
                        Some(AbsoluteTopUpFault::StillTrips)
                    } else {
                        None
                    };
                    if let Some(fault) = fault {
                        tx.rollback().await?;
                        return Ok(BudgetApprovalOutcome::AbsoluteTopUpInvalid {
                            level: top_up.level,
                            key: ceiling.ancestor.key.clone(),
                            unit: top_up.unit,
                            new_ceiling,
                            in_force: ceiling.in_force,
                            spent: ceiling.spent,
                            hard_limit_percent: ceiling.ancestor.hard_limit_percent,
                            fault,
                        });
                    }
                }
            }
        }
        // One gap per level and unit, in the order the levels first appear;
        // a level whose ceilings in the unit trip again needs the largest of
        // their minimums (none clears it when one of them cannot be cleared).
        let mut gaps: Vec<BudgetAncestorGap> = Vec::new();
        let mut ceilings: Vec<BudgetCeilingGap> = Vec::new();
        for ceiling in standing.iter().filter(|ceiling| ceiling.trips_again) {
            let ancestor = ceiling.ancestor;
            ceilings.push(BudgetCeilingGap {
                level: ancestor.level,
                key: ancestor.key.clone(),
                unit: ancestor.unit,
                minimum: ceiling.minimum,
            });
            match gaps
                .iter_mut()
                .find(|gap| gap.level == ancestor.level && gap.unit == ancestor.unit)
            {
                Some(gap) => {
                    gap.minimum = gap.minimum.zip(ceiling.minimum).map(|(a, b)| a.max(b));
                }
                None => gaps.push(BudgetAncestorGap {
                    level: ancestor.level,
                    unit: ancestor.unit,
                    minimum: ceiling.minimum,
                }),
            }
        }
        let given = |level: SpendScopeKind, unit: SpendApprovalUnit| {
            approval
                .ancestor_top_ups
                .iter()
                .find(|top_up| top_up.level == level && top_up.unit == unit)
                .map(|top_up| top_up.amount)
        };
        // An addition must cover the level's largest gap. An absolute top-up
        // was checked against each of the level's windows above.
        let cleared = |gap: &BudgetAncestorGap| match (gap.minimum, given(gap.level, gap.unit)) {
            (Some(minimum), Some(BudgetTopUpAmount::Add(delta))) => delta >= minimum,
            (Some(_), Some(BudgetTopUpAmount::Set(_))) => true,
            _ => false,
        };
        if !gaps.iter().all(cleared) {
            tx.rollback().await?;
            return Ok(BudgetApprovalOutcome::AncestorTopUpsRequired { gaps, ceilings });
        }

        // Each other ceiling that would trip again gets its own row: with an
        // addition, the level's one amount (a level with several such windows,
        // the organization's week and month, raises each by the same amount);
        // with an absolute top-up, that window's difference to the new ceiling.
        let mut raised = Vec::new();
        for ceiling in standing.iter().filter(|ceiling| ceiling.trips_again) {
            let ancestor = ceiling.ancestor;
            let delta = match given(ancestor.level, ancestor.unit) {
                Some(BudgetTopUpAmount::Add(delta)) => delta,
                // Above the ceiling in force, as checked above.
                Some(BudgetTopUpAmount::Set(new_ceiling)) => new_ceiling - ceiling.in_force,
                None => {
                    // Unreachable: the gaps check above refused it.
                    tx.rollback().await?;
                    return Err(Error::generic("an ancestor ceiling has no top-up"));
                }
            };
            let ancestor_override_id = uuid::Uuid::now_v7().to_string();
            insert_override(
                &mut tx,
                approval,
                &ancestor_override_id,
                &override_id,
                &ancestor.key,
                ancestor.unit,
                delta,
            )
            .await?;
            raised.push((ancestor, ancestor_override_id, delta));
        }

        // 5. The approver's monthly envelope: this approval is charged its
        // largest USD top-up, whatever it raised.
        let charge = std::iter::once((approval.unit, approval.delta))
            .chain(raised.iter().map(|(ancestor, _, delta)| (ancestor.unit, *delta)))
            .filter(|(unit, _)| *unit == SpendApprovalUnit::Usd)
            .map(|(_, delta)| delta)
            .max()
            .unwrap_or(0);
        let any_tokens = std::iter::once(approval.unit)
            .chain(raised.iter().map(|(ancestor, _, _)| ancestor.unit))
            .any(|unit| unit == SpendApprovalUnit::Tokens);
        if let (Some(envelope), Some(person)) = (
            approval.envelope_microdollars,
            approval.approved_by_person_id.as_deref(),
        ) {
            let used = portable_conn(&mut tx, ENVELOPE_USED_SQL);
            let used: i64 = sqlx::query(&used)
                .bind(approval.org_id.as_str())
                .bind(person)
                .bind(approval.month_start_ms)
                .fetch_one(&mut *tx)
                .await?
                .try_get("approved")?;
            let used = u64::try_from(used).unwrap_or(0);
            // A token top-up has no USD amount: a fixed envelope cannot
            // confirm it is covered (`MonthlyUsd::covers(None)`), so the
            // caller never asks for one under it.
            if any_tokens || used > envelope {
                tx.rollback().await?;
                return Ok(BudgetApprovalOutcome::EnvelopeExceeded {
                    used_before: used.saturating_sub(charge),
                    envelope,
                    charge,
                });
            }
        }

        // The raised ancestor ceilings, recomputed with their new rows: each
        // must now clear (it does by the gaps check; a failure here is a
        // defect, refused rather than committed).
        let mut ancestors = Vec::with_capacity(raised.len());
        for (ancestor, ancestor_override_id, delta) in raised {
            let approved =
                approved_in_window(&mut tx, &approval.org_id, &ancestor.key, ancestor.unit).await?;
            let spent =
                spent_in_window(&mut tx, &approval.org_id, &ancestor.key, ancestor.unit).await?;
            let new_limit = ancestor.policy_cap.saturating_add(approved);
            if !below_hard_threshold(spent, new_limit, ancestor.hard_limit_percent) {
                tx.rollback().await?;
                return Err(Error::generic(format!(
                    "the raised {} ceiling does not clear its spend",
                    ancestor.level.as_str()
                )));
            }
            ancestors.push(BudgetRaisedCeiling {
                override_id: ancestor_override_id,
                level: ancestor.level,
                key: ancestor.key.clone(),
                unit: ancestor.unit,
                delta,
                new_limit,
                spent,
            });
        }

        disarm_breaker(&mut tx, &approval.org_id, key).await?;
        for ancestor in &ancestors {
            disarm_breaker(&mut tx, &approval.org_id, &ancestor.key).await?;
        }
        tx.commit().await?;
        Ok(BudgetApprovalOutcome::Approved {
            override_id,
            new_limit,
            spent,
            ancestors,
            envelope_charge: charge,
        })
    }

    /// What each session spent on each model within the window at `key`:
    /// the turns whose rollups add up to that window's row, grouped by
    /// session and model. It answers which sessions and models consumed a
    /// tripped budget, and how its tokens split by category
    /// (`specs/Spend-Circuit-Breakers.md` § "Smart Inbox Escalation &
    /// Notification Routing", the inbox card).
    ///
    /// A turn falls in the window when it falls under the key's scope (its
    /// `session_id`, `campaign_id`, `role` or `team_id` column, or any turn of
    /// the organization) and in the window instance: its session for
    /// `per_branch`, its campaign for `per_campaign`, and the calendar
    /// interval starting at `window_start_ms` otherwise.
    pub async fn window_shares(
        &self,
        org_id: &str,
        key: &SpendRollupKey,
    ) -> Result<Vec<SpendWindowShare>> {
        let scope_column = match key.scope_kind {
            SpendScopeKind::Branch => Some("session_id"),
            SpendScopeKind::Campaign => Some("campaign_id"),
            SpendScopeKind::Role => Some("role"),
            SpendScopeKind::Department => Some("team_id"),
            SpendScopeKind::Org => None,
            // The Manager's own budget has no session, campaign or team of
            // its own: its trip pages no one and fills no inbox card
            // (`specs/Spend-Circuit-Breakers.md` § "The Manager's own
            // budget", item 7), so it has no shares to break down.
            SpendScopeKind::ManagerOwn => return Ok(Vec::new()),
        };
        let (window_column, range) = match key.window_kind {
            SpendWindowKind::PerBranch => (Some("session_id"), None),
            SpendWindowKind::PerCampaign => (Some("campaign_id"), None),
            calendar => (
                None,
                Some(calendar_window_range(calendar, key.window_start_ms)),
            ),
        };
        let mut sql = String::from(
            "SELECT session_id, model, \
             CAST(SUM(uncached_input_tokens) AS BIGINT) AS uncached_input, \
             CAST(SUM(cache_read_tokens) AS BIGINT) AS cache_read, \
             CAST(SUM(cache_write_5m_tokens) AS BIGINT) AS cache_write_5m, \
             CAST(SUM(cache_write_1h_tokens) AS BIGINT) AS cache_write_1h, \
             CAST(SUM(cache_write_default_tokens) AS BIGINT) AS cache_write_default, \
             CAST(SUM(output_tokens) AS BIGINT) AS output, \
             CAST(COALESCE(SUM(cost_microdollars), 0) AS BIGINT) AS cost, \
             CAST(SUM(CASE WHEN cost_microdollars IS NULL THEN 1 ELSE 0 END) AS BIGINT) \
             AS unpriced \
             FROM spend_ledger_entries WHERE org_id = ?",
        );
        if let Some(column) = scope_column {
            sql.push_str(&format!(" AND {column} = ?"));
        }
        if let Some(column) = window_column {
            sql.push_str(&format!(" AND {column} = ?"));
        }
        if range.is_some() {
            sql.push_str(" AND recorded_at_ms >= ? AND recorded_at_ms < ?");
        }
        sql.push_str(" GROUP BY session_id, model ORDER BY session_id, model");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if scope_column.is_some() {
            query = query.bind(key.scope_id.as_str());
        }
        if window_column.is_some() {
            query = query.bind(key.window_id.as_str());
        }
        if let Some((start, end)) = range {
            query = query.bind(start).bind(end);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(SpendWindowShare {
                    session_id: row.try_get("session_id")?,
                    model: row.try_get("model")?,
                    usage: SpendTurnUsage {
                        uncached_input: stored_count(row, "uncached_input")?,
                        cache_read: stored_count(row, "cache_read")?,
                        cache_write_5m: stored_count(row, "cache_write_5m")?,
                        cache_write_1h: stored_count(row, "cache_write_1h")?,
                        cache_write_default: stored_count(row, "cache_write_default")?,
                        output: stored_count(row, "output")?,
                    },
                    cost_microdollars: stored_count(row, "cost")?,
                    unpriced_turns: stored_count(row, "unpriced")?,
                })
            })
            .collect()
    }

    /// The entries of one session of `org_id`, oldest first.
    pub async fn session_entries(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> Result<Vec<SpendLedgerEntry>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM spend_ledger_entries \
                 WHERE org_id = ? AND session_id = ? ORDER BY recorded_at_ms, entry_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(session_id).fetch_all(self.pool).await?;
        rows.iter().map(entry_row).collect()
    }
}

/// Write one `spend_budget_overrides` row of `approval`: a top-up of `delta`
/// in `unit` on the window at `key`, as row `override_id` of the approval
/// `approval_id`.
async fn insert_override(
    conn: &mut sqlx::AnyConnection,
    approval: &BudgetApproval,
    override_id: &str,
    approval_id: &str,
    key: &SpendRollupKey,
    unit: SpendApprovalUnit,
    delta: u64,
) -> Result<()> {
    let (delta_usd, delta_tokens) = match unit {
        SpendApprovalUnit::Usd => (Some(column_count("delta", delta)?), None),
        SpendApprovalUnit::Tokens => (None, Some(column_count("delta", delta)?)),
    };
    let insert = portable_conn(
        conn,
        "INSERT INTO spend_budget_overrides (override_id, org_id, team_id, scope_kind, \
         scope_id, window_kind, window_id, window_start_ms, unit, delta_microdollars, \
         delta_tokens, approved_by_user_id, approved_by_person_id, reason, created_at_ms, \
         approval_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    );
    sqlx::query(&insert)
        .bind(override_id)
        .bind(approval.org_id.as_str())
        .bind(approval.team_id.as_deref())
        .bind(key.scope_kind.as_str())
        .bind(key.scope_id.as_str())
        .bind(key.window_kind.as_str())
        .bind(key.window_id.as_str())
        .bind(key.window_start_ms)
        .bind(unit.as_str())
        .bind(delta_usd)
        .bind(delta_tokens)
        .bind(approval.approved_by_user_id.as_deref())
        .bind(approval.approved_by_person_id.as_deref())
        .bind(approval.reason.as_deref())
        .bind(approval.created_at_ms)
        .bind(approval_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The approved top-ups of the window at `key` in `unit`, summed.
async fn approved_in_window(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    key: &SpendRollupKey,
    unit: SpendApprovalUnit,
) -> Result<u64> {
    let column = match unit {
        SpendApprovalUnit::Usd => "delta_microdollars",
        SpendApprovalUnit::Tokens => "delta_tokens",
    };
    let sum = portable_conn(
        conn,
        &format!(
            "SELECT CAST(COALESCE(SUM({column}), 0) AS BIGINT) AS approved \
             FROM spend_budget_overrides \
             WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
             AND window_id = ? AND window_start_ms = ?"
        ),
    );
    let approved: i64 = sqlx::query(&sum)
        .bind(org_id)
        .bind(key.scope_kind.as_str())
        .bind(key.scope_id.as_str())
        .bind(key.window_kind.as_str())
        .bind(key.window_id.as_str())
        .bind(key.window_start_ms)
        .fetch_one(&mut *conn)
        .await?
        .try_get("approved")?;
    Ok(u64::try_from(approved).unwrap_or(0))
}

/// The committed spend of the window at `key` in `unit`; 0 without a row.
async fn spent_in_window(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    key: &SpendRollupKey,
    unit: SpendApprovalUnit,
) -> Result<u64> {
    let rollup = portable_conn(
        conn,
        "SELECT spent_microdollars, spent_tokens FROM spend_window_rollups \
         WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
         AND window_id = ? AND window_start_ms = ?",
    );
    let row = sqlx::query(&rollup)
        .bind(org_id)
        .bind(key.scope_kind.as_str())
        .bind(key.scope_id.as_str())
        .bind(key.window_kind.as_str())
        .bind(key.window_id.as_str())
        .bind(key.window_start_ms)
        .fetch_optional(&mut *conn)
        .await?;
    match (&row, unit) {
        (None, _) => Ok(0),
        (Some(row), SpendApprovalUnit::Usd) => stored_count(row, "spent_microdollars"),
        (Some(row), SpendApprovalUnit::Tokens) => stored_count(row, "spent_tokens"),
    }
}

/// Disarm the breaker of the window at `key`, so a later turn that reaches
/// its raised ceiling arms it, and signals, again.
async fn disarm_breaker(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    key: &SpendRollupKey,
) -> Result<()> {
    let disarm = portable_conn(
        conn,
        "UPDATE spend_window_rollups SET breaker_tripped_at_ms = NULL \
         WHERE org_id = ? AND scope_kind = ? AND scope_id = ? AND window_kind = ? \
         AND window_id = ? AND window_start_ms = ?",
    );
    sqlx::query(&disarm)
        .bind(org_id)
        .bind(key.scope_kind.as_str())
        .bind(key.scope_id.as_str())
        .bind(key.window_kind.as_str())
        .bind(key.window_id.as_str())
        .bind(key.window_start_ms)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
