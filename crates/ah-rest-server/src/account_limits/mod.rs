// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits dashboard's active collection
//! (`specs/Account-Limits-Dashboard.md` § Refresh scheduler; milestone AL10).
//!
//! * [`scheduler`]: [`scheduler::AccountLimitsScheduler`], the opt-in worker
//!   that refreshes every account through its collectors in a **device
//!   daemon**. The daemon runtime (`ah-cli`'s `daemon/runtime.rs`) spawns
//!   it; a server (`ah server start`, or any [`crate::server`] instance)
//!   never does.
//! * [`settings`]: where the scheduler re-reads `[credentials.account-limits]`
//!   on every tick.
//! * [`breakage`]: the scheduler's breakage reporting into the daemon's
//!   outbox (milestone AL22).
//! * [`agent_output`]: the passive agent-output collector, the session
//!   output subscriber that records the agents' limit messages in a device
//!   daemon (milestone AL19b).
//! * [`retention`]: the timer that prunes the history to the retention
//!   tiers on every open server (milestone AL18).
//! * [`relay`]: the device daemon's read-through relay of the account limits
//!   reads to the hub, with its local copy as the marked fallback (milestone
//!   AL40).

pub mod agent_output;
pub mod breakage;
pub mod manual;
pub mod plan_worth;
pub mod relay;
pub mod retention;
pub mod scheduler;
pub mod settings;
pub mod sync;
pub mod sync_windows;
pub mod view;

/// Whether `error` says this server's database login cannot reach the
/// account-limit tables at all: PostgreSQL `insufficient_privilege` (42501)
/// or `undefined_table` (42P01), SQLSTATE codes of
/// <https://www.postgresql.org/docs/current/errcodes-appendix.html>.
///
/// A hosted server's logins hold no grant on these tables, which are unserved
/// there (`ah-migrate`'s `UNSERVED_TENANT_TABLES`, and
/// `specs/Hosted-Tenant-Isolation.md`): every later attempt fails the same,
/// so a caller stops asking (an executor gateway answers `unavailable`, AL17;
/// the retention timer stops, AL18) instead of retrying and logging each
/// time.
pub fn login_cannot_reach_tables(error: &ah_local_db::Error) -> bool {
    let ah_local_db::Error::Database(sqlx::Error::Database(database)) = error else {
        return false;
    };
    matches!(database.code().as_deref(), Some("42501" | "42P01"))
}
