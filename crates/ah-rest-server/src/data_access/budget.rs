// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-principal content read budgets over a sliding hour
//! (`specs/Sensitive-Data-Sources.md` § "Read budgets").
//!
//! A [`ReadBudgets`] ledger records every content read a principal makes:
//! session transcripts fetched, list and search results that carry snippets,
//! and the bytes of content served. A read is admitted only when the window's
//! totals plus the read stay within the principal's limit, and the check and
//! the charge are one step under one lock, so concurrent reads cannot together
//! exceed it. Budgets count content, not requests; the request-rate limiter is
//! separate.
//!
//! The ledger is in the server process's memory: a restart starts every
//! principal afresh, like the UI credentials it is keyed beside, which a
//! restart also signs out. On a multi-tenant server the ledger holds one
//! entry per (organization, user) ([`BudgetKey::TenantUser`]) and is likewise
//! per process: replicas behind one endpoint would each keep their own
//! (`specs/Sensitive-Data-Sources.md` § "Read budgets on a multi-tenant
//! server").
//!
//! The ledger is bounded ([`MAX_PRINCIPALS`] principals, [`MAX_ENTRIES_PER_PRINCIPAL`]
//! reads each). A new principal that finds it full first drops the ledgers
//! whose window is empty, then evicts the least recently used one, so a
//! server with more active principals than the cap keeps serving: the
//! evicted principal starts afresh, the one way the bound weakens a budget.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ah_config_types::data_sources::ReadBudget;

/// The sliding window budgets are counted over.
pub const BUDGET_WINDOW: Duration = Duration::from_secs(60 * 60);

/// How much a live step-up grant multiplies a human principal's budget
/// (`specs/Sensitive-Data-Sources.md` § "Step-up": a grant raises the budget).
pub const STEP_UP_BUDGET_FACTOR: u64 = 10;

/// Fraction of a dimension's limit, in percent, at which a burst alert fires.
pub const BURST_ALERT_PERCENT: u64 = 80;

/// Reads remembered per principal. A principal that makes more reads than
/// this in one window is refused until old ones expire, so the ledger's memory
/// stays bounded whatever the limits are.
const MAX_ENTRIES_PER_PRINCIPAL: usize = 50_000;

/// Principals tracked at once: each live agent session is one, humans share
/// one, and on a multi-tenant server each (organization, user) that read in
/// the last hour is one. When a new principal finds the ledger full, ledgers
/// whose window is empty are dropped first, then the least recently used one
/// is evicted ([`ReadBudgets::ledger_for`]).
pub const MAX_PRINCIPALS: usize = 10_000;

/// Who a budget belongs to.
///
/// Every human UI credential shares [`Self::Human`]: a same-user process can
/// mint fresh UI credentials (`ah webui --login-url`), and a budget per
/// credential would let each new one start afresh. Agent sessions have one
/// ledger each, keyed by session id. On a single-user server every REST
/// credential shares [`Self::RestClient`]; on a multi-tenant server a REST
/// credential is charged to its organization and user
/// ([`Self::TenantUser`]), so one user's reads never spend another's budget.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BudgetKey {
    Human,
    AgentSession(String),
    RestClient,
    /// A REST caller of a multi-tenant server: its organization and the user
    /// the tenant middleware authenticated (the JWT's `sub`, or the hosted
    /// browser session's user). `None` for a credential that names no user
    /// (an `AhSdkToken`): every such caller of one organization shares one
    /// ledger, so minting another token does not start afresh.
    TenantUser {
        org_id: String,
        user_id: Option<String>,
    },
}

impl BudgetKey {
    /// The label used in audit records and alerts.
    pub fn label(&self) -> String {
        match self {
            Self::Human => "human-ui".to_string(),
            Self::AgentSession(session) => format!("agent-session:{session}"),
            Self::RestClient => "rest-credential".to_string(),
            Self::TenantUser { org_id, user_id } => match user_id {
                Some(user) => format!("rest-credential:{org_id}:{user}"),
                None => format!("rest-credential:{org_id}:unattributed"),
            },
        }
    }
}

/// The content one read serves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Charge {
    pub sessions: u64,
    pub snippets: u64,
    pub bytes: u64,
}

impl Charge {
    fn add(&mut self, other: Charge) {
        self.sessions = self.sessions.saturating_add(other.sessions);
        self.snippets = self.snippets.saturating_add(other.snippets);
        self.bytes = self.bytes.saturating_add(other.bytes);
    }

    fn subtract(&mut self, other: Charge) {
        self.sessions = self.sessions.saturating_sub(other.sessions);
        self.snippets = self.snippets.saturating_sub(other.snippets);
        self.bytes = self.bytes.saturating_sub(other.bytes);
    }
}

/// The budget dimension a read exceeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Sessions,
    Snippets,
    Bytes,
    /// More reads than the ledger keeps per principal in one window.
    Reads,
}

impl Dimension {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sessions => "sessions-per-hour",
            Self::Snippets => "snippets-per-hour",
            Self::Bytes => "bytes-per-hour",
            Self::Reads => "reads-per-hour",
        }
    }
}

/// A read the budget does not admit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetRefusal {
    pub dimension: Dimension,
    /// The window's total in that dimension before this read.
    pub used: u64,
    pub limit: u64,
    /// When enough of the window will have expired for the read to fit, or
    /// `None` when it can never fit (it is larger than the whole limit).
    pub retry_after: Option<Duration>,
}

/// The outcome of an admitted read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Admitted {
    /// The window's totals after this read.
    pub used: Charge,
    /// Whether this read took a dimension across [`BURST_ALERT_PERCENT`] of
    /// the base (un-elevated) limit for the first time in the window.
    pub crossed_burst_threshold: bool,
}

#[derive(Debug, Default)]
struct Ledger {
    entries: VecDeque<(Instant, Charge)>,
    totals: Charge,
    /// Until when a burst alert for this principal is suppressed (one per
    /// window).
    burst_alerted_until: Option<Instant>,
    /// Until when an exhausted-budget alert for this principal is suppressed
    /// (one per window). Separate from the burst alert, so a burst at 80%
    /// does not silence the exhaustion that follows it.
    refusal_alerted_until: Option<Instant>,
    /// When the principal last charged, or was refused or alerted: the
    /// least recently used ledger is the one evicted when the ledger is full.
    last_used: Option<Instant>,
}

impl Ledger {
    fn expire(&mut self, now: Instant) {
        while let Some((at, charge)) = self.entries.front().copied() {
            if now.saturating_duration_since(at) < BUDGET_WINDOW {
                break;
            }
            self.totals.subtract(charge);
            self.entries.pop_front();
        }
    }

    /// How long until the oldest entries free `needed` in `pick`'s dimension.
    fn time_until_fits(
        &self,
        now: Instant,
        needed_free: u64,
        pick: impl Fn(&Charge) -> u64,
    ) -> Option<Duration> {
        let mut freed = 0u64;
        for (at, charge) in &self.entries {
            freed = freed.saturating_add(pick(charge));
            if freed >= needed_free {
                return Some((*at + BUDGET_WINDOW).saturating_duration_since(now));
            }
        }
        None
    }
}

/// One budget dimension being checked: which, two counts (what the read
/// charges or touches, and what the window holds, in the order each caller
/// documents), the limit, and how to read the dimension off a [`Charge`].
type DimensionCheck = (Dimension, u64, u64, u64, fn(&Charge) -> u64);

/// The server process's read ledgers, one per [`BudgetKey`], at most
/// `max_principals` of them.
#[derive(Debug)]
pub struct ReadBudgets {
    ledgers: Mutex<HashMap<BudgetKey, Ledger>>,
    max_principals: usize,
}

impl Default for ReadBudgets {
    fn default() -> Self {
        Self::with_max_principals(MAX_PRINCIPALS)
    }
}

impl ReadBudgets {
    pub fn new() -> Self {
        Self::default()
    }

    /// A ledger that tracks at most `max_principals` principals (at least
    /// one); [`MAX_PRINCIPALS`] is the server's.
    pub fn with_max_principals(max_principals: usize) -> Self {
        Self {
            ledgers: Mutex::new(HashMap::new()),
            max_principals: max_principals.max(1),
        }
    }

    /// The number of principals the ledger holds now.
    pub fn tracked_principals(&self) -> usize {
        self.ledgers.lock().map(|ledgers| ledgers.len()).unwrap_or(0)
    }

    /// The ledger of `key`, created when absent. A new key that finds the
    /// map full first drops every ledger whose window is empty (and has no
    /// alert suppression running), then, if it is still full, evicts the
    /// least recently used ledger. The map therefore never holds more than
    /// `max_principals` ledgers, and a new principal is never refused for
    /// lack of room: refusing it would let a burst of principals deny every
    /// later one, which on a multi-tenant server is one tenant denying
    /// another. The evicted principal, the idlest one, starts afresh: a
    /// caller can force that on itself only by having [`MAX_PRINCIPALS`]
    /// other principals read after it within the hour, the residual risk
    /// `specs/Sensitive-Data-Sources.md` § "Read budgets on a multi-tenant
    /// server" accepts.
    fn ledger_for<'m>(
        ledgers: &'m mut HashMap<BudgetKey, Ledger>,
        max_principals: usize,
        key: &BudgetKey,
        now: Instant,
    ) -> &'m mut Ledger {
        if !ledgers.contains_key(key) && ledgers.len() >= max_principals {
            ledgers.retain(|_, ledger| {
                ledger.expire(now);
                let alert_pending = [ledger.burst_alerted_until, ledger.refusal_alerted_until]
                    .into_iter()
                    .flatten()
                    .any(|until| now < until);
                !ledger.entries.is_empty() || alert_pending
            });
            while ledgers.len() >= max_principals {
                let idlest = ledgers
                    .iter()
                    .min_by_key(|(_, ledger)| ledger.last_used)
                    .map(|(key, _)| key.clone());
                match idlest {
                    Some(idlest) => {
                        tracing::warn!(
                            principal = %idlest.label(),
                            max_principals,
                            "the read-budget ledger is full; evicting its least recently used \
                             principal"
                        );
                        ledgers.remove(&idlest);
                    }
                    None => break,
                }
            }
        }
        let ledger = ledgers.entry(key.clone()).or_default();
        ledger.last_used = Some(now);
        ledger
    }

    /// The window's totals for `key` (zero for an unknown principal).
    pub fn usage(&self, key: &BudgetKey, now: Instant) -> Charge {
        let Ok(mut ledgers) = self.ledgers.lock() else {
            return Charge::default();
        };
        match ledgers.get_mut(key) {
            Some(ledger) => {
                ledger.expire(now);
                ledger.totals
            }
            None => Charge::default(),
        }
    }

    /// Whether `key` has already exhausted a dimension of `limit` that a read
    /// of shape `touches` would charge (a non-zero field), without charging
    /// anything: the cheap check a handler makes before it loads content.
    pub fn exhausted(
        &self,
        key: &BudgetKey,
        limit: ReadBudget,
        touches: Charge,
        now: Instant,
    ) -> Option<BudgetRefusal> {
        let Ok(mut ledgers) = self.ledgers.lock() else {
            return Some(BudgetRefusal {
                dimension: Dimension::Reads,
                used: 0,
                limit: 0,
                retry_after: None,
            });
        };
        let empty = Ledger::default();
        let ledger: &Ledger = match ledgers.get_mut(key) {
            Some(ledger) => {
                ledger.expire(now);
                ledger
            }
            None => &empty,
        };
        let used = ledger.totals;
        let checks: [DimensionCheck; 3] = [
            (
                Dimension::Sessions,
                touches.sessions,
                used.sessions,
                limit.sessions_per_hour,
                |c| c.sessions,
            ),
            (
                Dimension::Snippets,
                touches.snippets,
                used.snippets,
                limit.snippets_per_hour,
                |c| c.snippets,
            ),
            (
                Dimension::Bytes,
                touches.bytes,
                used.bytes,
                limit.bytes_per_hour,
                |c| c.bytes,
            ),
        ];
        checks.into_iter().find_map(|(dimension, touched, used, limit, pick)| {
            (touched > 0 && used >= limit).then(|| BudgetRefusal {
                dimension,
                used,
                limit,
                // Room for the smallest read of this kind: one unit.
                retry_after: if limit == 0 {
                    None
                } else {
                    ledger.time_until_fits(now, used - limit + 1, pick)
                },
            })
        })
    }

    /// Admit and charge `charge` against `limit`, or refuse it without
    /// charging anything. `base` is the un-elevated limit the burst alert is
    /// measured against.
    ///
    /// A dimension the read does not touch (its charge is zero) never refuses
    /// it, so a transcript fetch is not refused because search snippets ran
    /// out.
    pub fn try_charge(
        &self,
        key: &BudgetKey,
        limit: ReadBudget,
        base: ReadBudget,
        charge: Charge,
        now: Instant,
    ) -> Result<Admitted, BudgetRefusal> {
        let mut ledgers = self.ledgers.lock().map_err(|_| BudgetRefusal {
            dimension: Dimension::Reads,
            used: 0,
            limit: 0,
            retry_after: None,
        })?;
        let ledger = Self::ledger_for(&mut ledgers, self.max_principals, key, now);
        ledger.expire(now);

        let dimensions: [DimensionCheck; 3] = [
            (
                Dimension::Sessions,
                ledger.totals.sessions,
                charge.sessions,
                limit.sessions_per_hour,
                |c| c.sessions,
            ),
            (
                Dimension::Snippets,
                ledger.totals.snippets,
                charge.snippets,
                limit.snippets_per_hour,
                |c| c.snippets,
            ),
            (
                Dimension::Bytes,
                ledger.totals.bytes,
                charge.bytes,
                limit.bytes_per_hour,
                |c| c.bytes,
            ),
        ];
        for (dimension, used, wanted, limit, pick) in dimensions {
            if wanted == 0 {
                continue;
            }
            if used.saturating_add(wanted) > limit {
                let retry_after = if wanted > limit {
                    None
                } else {
                    ledger.time_until_fits(now, used.saturating_add(wanted) - limit, pick)
                };
                return Err(BudgetRefusal {
                    dimension,
                    used,
                    limit,
                    retry_after,
                });
            }
        }
        if ledger.entries.len() >= MAX_ENTRIES_PER_PRINCIPAL {
            let retry_after = ledger
                .entries
                .front()
                .map(|(at, _)| (*at + BUDGET_WINDOW).saturating_duration_since(now));
            return Err(BudgetRefusal {
                dimension: Dimension::Reads,
                used: ledger.entries.len() as u64,
                limit: MAX_ENTRIES_PER_PRINCIPAL as u64,
                retry_after,
            });
        }

        let before = ledger.totals;
        ledger.entries.push_back((now, charge));
        ledger.totals.add(charge);
        let after = ledger.totals;

        let crossed = |before: u64, after: u64, base: u64| {
            let threshold = base.saturating_mul(BURST_ALERT_PERCENT) / 100;
            base > 0 && before < threshold && after >= threshold
        };
        let crossed_now = crossed(before.sessions, after.sessions, base.sessions_per_hour)
            || crossed(before.snippets, after.snippets, base.snippets_per_hour)
            || crossed(before.bytes, after.bytes, base.bytes_per_hour);
        let suppressed = ledger.burst_alerted_until.is_some_and(|until| now < until);
        let crossed_burst_threshold = crossed_now && !suppressed;
        if crossed_burst_threshold {
            ledger.burst_alerted_until = Some(now + BUDGET_WINDOW);
        }
        Ok(Admitted {
            used: after,
            crossed_burst_threshold,
        })
    }

    /// Whether a refusal alert for `key` may fire now (one per window), and
    /// record that it did.
    pub fn take_refusal_alert(&self, key: &BudgetKey, now: Instant) -> bool {
        let Ok(mut ledgers) = self.ledgers.lock() else {
            return false;
        };
        let ledger = Self::ledger_for(&mut ledgers, self.max_principals, key, now);
        if ledger.refusal_alerted_until.is_some_and(|until| now < until) {
            return false;
        }
        ledger.refusal_alerted_until = Some(now + BUDGET_WINDOW);
        true
    }
}

/// `budget` with every dimension multiplied by `factor` (saturating).
pub fn elevated(budget: ReadBudget, factor: u64) -> ReadBudget {
    ReadBudget {
        sessions_per_hour: budget.sessions_per_hour.saturating_mul(factor),
        snippets_per_hour: budget.snippets_per_hour.saturating_mul(factor),
        bytes_per_hour: budget.bytes_per_hour.saturating_mul(factor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(sessions: u64, snippets: u64, bytes: u64) -> ReadBudget {
        ReadBudget {
            sessions_per_hour: sessions,
            snippets_per_hour: snippets,
            bytes_per_hour: bytes,
        }
    }

    fn transcript(bytes: u64) -> Charge {
        Charge {
            sessions: 1,
            snippets: 0,
            bytes,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_third_transcript_over_a_budget_of_two_is_refused_and_not_charged() {
        let budgets = ReadBudgets::new();
        let limit = budget(2, 100, 1_000_000);
        let now = Instant::now();
        let key = BudgetKey::Human;
        budgets.try_charge(&key, limit, limit, transcript(10), now).expect("first");
        budgets.try_charge(&key, limit, limit, transcript(10), now).expect("second");
        let refusal =
            budgets.try_charge(&key, limit, limit, transcript(10), now).expect_err("third");
        assert_eq!(refusal.dimension, Dimension::Sessions);
        assert_eq!((refusal.used, refusal.limit), (2, 2));
        assert_eq!(refusal.retry_after, Some(BUDGET_WINDOW));
        assert_eq!(
            budgets.usage(&key, now).sessions,
            2,
            "the refusal charged nothing"
        );
        assert!(budgets.exhausted(&key, limit, transcript(1), now).is_some());

        // A raised limit admits it; the window then holds three.
        let raised = elevated(limit, STEP_UP_BUDGET_FACTOR);
        let admitted =
            budgets.try_charge(&key, raised, limit, transcript(10), now).expect("elevated");
        assert_eq!(admitted.used.sessions, 3);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_window_slides_and_principals_are_separate() {
        let budgets = ReadBudgets::new();
        let limit = budget(1, 100, 1_000_000);
        let start = Instant::now();
        let human = BudgetKey::Human;
        let agent = BudgetKey::AgentSession("ses-1".into());
        budgets.try_charge(&human, limit, limit, transcript(1), start).expect("human");
        budgets
            .try_charge(&agent, limit, limit, transcript(1), start)
            .expect("an agent has its own ledger");
        assert!(budgets.try_charge(&human, limit, limit, transcript(1), start).is_err());
        let later = start + BUDGET_WINDOW;
        budgets
            .try_charge(&human, limit, limit, transcript(1), later)
            .expect("the old read left the window");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bytes_and_snippets_are_budgeted_and_untouched_dimensions_do_not_refuse() {
        let budgets = ReadBudgets::new();
        let limit = budget(10, 5, 100);
        let now = Instant::now();
        let key = BudgetKey::Human;
        let list = Charge {
            sessions: 0,
            snippets: 5,
            bytes: 50,
        };
        budgets.try_charge(&key, limit, limit, list, now).expect("five snippets");
        let refusal = budgets
            .try_charge(&key, limit, limit, list, now)
            .expect_err("snippets are spent");
        assert_eq!(refusal.dimension, Dimension::Snippets);
        // A transcript does not touch the snippet dimension.
        budgets.try_charge(&key, limit, limit, transcript(40), now).expect("transcript");
        let refusal = budgets
            .try_charge(&key, limit, limit, transcript(20), now)
            .expect_err("bytes are spent");
        assert_eq!(refusal.dimension, Dimension::Bytes);
        let refusal = budgets
            .try_charge(&BudgetKey::RestClient, limit, limit, transcript(500), now)
            .expect_err("larger than the whole budget");
        assert_eq!(refusal.retry_after, None, "it can never fit");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_burst_alert_fires_once_per_window_at_the_threshold() {
        let budgets = ReadBudgets::new();
        let limit = budget(10, 1000, 1_000_000);
        let now = Instant::now();
        let key = BudgetKey::Human;
        let mut alerts = 0;
        for _ in 0..10 {
            if budgets
                .try_charge(&key, limit, limit, transcript(1), now)
                .expect("within budget")
                .crossed_burst_threshold
            {
                alerts += 1;
            }
        }
        assert_eq!(alerts, 1, "one alert at 8 of 10");
        // The burst alert does not silence the exhaustion alert that follows
        // it; each fires once per window.
        assert!(
            budgets.take_refusal_alert(&key, now),
            "the first refusal after a burst still alerts"
        );
        assert!(
            !budgets.take_refusal_alert(&key, now),
            "suppressed in the same window"
        );
        assert!(budgets.take_refusal_alert(&key, now + BUDGET_WINDOW));
        assert!(budgets.take_refusal_alert(&BudgetKey::RestClient, now));
    }

    fn tenant_user(org: &str, user: Option<&str>) -> BudgetKey {
        BudgetKey::TenantUser {
            org_id: org.to_string(),
            user_id: user.map(str::to_string),
        }
    }

    /// FSA11: on a multi-tenant server each (organization, user) has its own
    /// ledger, so one user's exhausted budget limits neither another user of
    /// the organization, nor the same user id in another organization, nor
    /// the organization's unattributed (SDK-token) callers.
    #[test]
    #[serial_test::parallel(env)]
    fn tenant_users_have_separate_ledgers() {
        let budgets = ReadBudgets::new();
        let limit = budget(1, 100, 1_000_000);
        let now = Instant::now();
        let alice_a = tenant_user("org-a", Some("alice"));
        budgets
            .try_charge(&alice_a, limit, limit, transcript(1), now)
            .expect("alice in A");
        assert!(
            budgets.try_charge(&alice_a, limit, limit, transcript(1), now).is_err(),
            "alice's budget in A is spent"
        );
        for other in [
            tenant_user("org-a", Some("bob")),
            tenant_user("org-b", Some("alice")),
            tenant_user("org-a", None),
            BudgetKey::RestClient,
        ] {
            assert!(
                budgets.exhausted(&other, limit, transcript(1), now).is_none(),
                "{} is not limited by alice in A",
                other.label()
            );
            budgets
                .try_charge(&other, limit, limit, transcript(1), now)
                .unwrap_or_else(|_| panic!("{} has its own ledger", other.label()));
        }
        assert_eq!(
            tenant_user("org-a", Some("alice")).label(),
            "rest-credential:org-a:alice"
        );
        assert_eq!(
            tenant_user("org-a", None).label(),
            "rest-credential:org-a:unattributed"
        );
    }

    /// FSA11: the ledger never holds more than its cap. A new principal that
    /// finds it full drops the ledgers whose window is empty first, then
    /// evicts the least recently used one; it is never refused for lack of
    /// room, and a principal still reading keeps its spent budget.
    #[test]
    #[serial_test::parallel(env)]
    fn the_ledger_is_bounded_and_evicts_the_least_recently_used_principal() {
        let budgets = ReadBudgets::with_max_principals(3);
        let limit = budget(1, 100, 1_000_000);
        let start = Instant::now();
        let user = |n: u32| tenant_user("org-a", Some(&format!("user-{n}")));

        // Three principals fill it; user-0 read first, so it is the idlest.
        for n in 0..3 {
            let at = start + Duration::from_secs(u64::from(n));
            budgets.try_charge(&user(n), limit, limit, transcript(1), at).expect("fits");
        }
        assert_eq!(budgets.tracked_principals(), 3);
        // user-1 reads again (refused, but it is in use), so user-0 stays the
        // least recently used.
        let later = start + Duration::from_secs(10);
        assert!(budgets.try_charge(&user(1), limit, limit, transcript(1), later).is_err());

        // A fourth principal is admitted, and user-0 is evicted.
        budgets
            .try_charge(&user(3), limit, limit, transcript(1), later)
            .expect("a new principal is never refused for lack of room");
        assert_eq!(budgets.tracked_principals(), 3, "the cap holds");
        assert_eq!(budgets.usage(&user(0), later), Charge::default(), "evicted");
        for n in [1, 2] {
            assert!(
                budgets.exhausted(&user(n), limit, transcript(1), later).is_some(),
                "user-{n} still has its spent budget"
            );
        }

        // Once the window of every ledger is empty, a newcomer drops them all
        // rather than evicting one by one.
        let next_hour = later + BUDGET_WINDOW;
        budgets
            .try_charge(&user(4), limit, limit, transcript(1), next_hour)
            .expect("admitted");
        assert_eq!(
            budgets.tracked_principals(),
            1,
            "the idle ledgers were dropped"
        );

        // An alert for an unknown principal also goes through the bound.
        let crowded = ReadBudgets::with_max_principals(1);
        crowded.try_charge(&user(0), limit, limit, transcript(1), start).expect("fits");
        assert!(crowded.take_refusal_alert(&user(1), start));
        assert_eq!(crowded.tracked_principals(), 1);
        assert_eq!(ReadBudgets::new().max_principals, MAX_PRINCIPALS);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_zero_budget_admits_nothing() {
        let budgets = ReadBudgets::new();
        let limit = budget(0, 0, 0);
        let now = Instant::now();
        assert!(budgets.exhausted(&BudgetKey::Human, limit, transcript(1), now).is_some());
        assert!(budgets.try_charge(&BudgetKey::Human, limit, limit, transcript(1), now).is_err());
    }
}
