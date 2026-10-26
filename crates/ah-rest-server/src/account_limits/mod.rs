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
//! * [`retention`]: the timer that prunes the history to the retention
//!   tiers on every open server (milestone AL18).

pub mod breakage;
pub mod manual;
pub mod retention;
pub mod scheduler;
pub mod settings;
pub mod sync;
