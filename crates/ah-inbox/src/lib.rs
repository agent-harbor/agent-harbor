// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox's next-item selector (`specs/Inbox-Prioritization.md`
//! § "Next-Item Selector").
//!
//! The inbox holds everything that waits for the operator: a blocked
//! question, a turn that ended awaiting the user, a permission gate, a login
//! request, an async feedback request (§ "Inbox Items"). This crate orders
//! those items and explains each position in one line. It is a pure library:
//! the caller collects the [`InboxCandidate`]s (the REST server does, from its
//! session store and its warmth tracker), passes the current time, and gets
//! the [`RankedItem`]s back. One implementation, run on the server, so the
//! WebUI, the TUI and the CLI all render the same order.
//!
//! The order:
//!
//! 0. **Live blocking questions first.** A question a running agent is
//!    blocked on now ([`InboxCandidate::live_blocking`]) comes before every
//!    other item, whatever its level: answering it unblocks a running agent,
//!    and with it the notifications that agent would deliver.
//! 1. **Effective priority.** The session's level, raised one step (never to
//!    `urgent`) for an item whose agent is stopped while it is **boosted**:
//!    its cache is warm with a stake at or above the threshold
//!    ([`BoostReason::CacheWarm`]), or it stopped within the recency window
//!    ([`BoostReason::Recent`]).
//! 2. Higher effective priority first.
//! 3. Within a level, boosted items first, earliest boost deadline first.
//! 4. Then items whose agent is stopped before async feedback requests.
//! 5. Then the larger stake first.
//! 6. Then the oldest first.
//!
//! The stake ranks and gates; it is never part of any output, and no
//! explanation mentions money (§ "Non-goals").

mod explain;
mod selector;

pub use explain::explanation;
pub use selector::{
    Boost, BoostReason, DEFAULT_BOOST_THRESHOLD, DEFAULT_LOCAL_BOOST_THRESHOLD_SECS,
    DEFAULT_RECENCY_WINDOW_SECS, InboxCandidate, InboxItemKind, RankedItem, SelectorConfig,
    next_change, rank, stake_qualifies,
};

#[cfg(test)]
mod selector_tests;
