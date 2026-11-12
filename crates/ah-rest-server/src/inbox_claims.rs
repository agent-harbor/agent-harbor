// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-item Manager claims (`specs/Manager-Agent.md` § The evaluation
//! scheduler, "No double decisions"; `specs/REST-Service/API.md` § Claim an
//! inbox item).
//!
//! A Manager about to decide a waiting item claims it, so that no other
//! Manager decides the same wait at the same time. The evaluation scheduler,
//! a `smart` loop's decision point and an agentic campaign manager all claim
//! through [`InboxClaims`]: the scheduler in-process, the others through
//! `POST /api/v1/inbox/items/{itemId}/claim`.
//!
//! - A claim names its **claimant**, the session id of the deciding Manager.
//!   Claiming an item the same claimant already holds renews it.
//! - A claim **lapses** on its own, `manager.claim-lifetime` after it was
//!   taken or last renewed ([`DEFAULT_CLAIM_LIFETIME`] by default; operator
//!   decisions, 2026-11-11 and 2026-11-12), so a Manager that died while
//!   deciding does not hold the item for good. The evaluation scheduler
//!   also waits for its Manager's reply for exactly that long.
//! - A claim is **released** by its claimant when its decision is delivered
//!   or it defers, and **ended** when the item leaves the inbox: the
//!   operator's answer ends the item and the claim with it. A claim never
//!   refuses the operator.
//!
//! Claims are kept in memory. They live minutes at most, and a restart ends
//! every evaluation in flight, so a claim that did not survive one guards
//! nothing that still runs.
//!
//! Nothing here reads a clock: every operation is given the time, in Unix
//! milliseconds, so the lapse is tested without waiting.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The default of `manager.claim-lifetime`: how long a claim lasts after it
/// was taken or last renewed (operator decision, 2026-11-11; a setting by
/// operator decision, 2026-11-12).
pub const DEFAULT_CLAIM_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// One item's claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxClaim {
    /// The session id of the Manager deciding the item.
    pub claimant: String,
    /// When the claim lapses, in Unix milliseconds.
    pub expires_at_ms: u64,
}

impl InboxClaim {
    fn live_at(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }
}

/// The server's claims, keyed by inbox item id. Cloning shares them.
#[derive(Debug, Clone)]
pub struct InboxClaims {
    claims: Arc<Mutex<HashMap<String, InboxClaim>>>,
    /// How long a claim lasts (`manager.claim-lifetime`).
    lifetime: Duration,
}

impl Default for InboxClaims {
    fn default() -> Self {
        Self::with_lifetime(DEFAULT_CLAIM_LIFETIME)
    }
}

impl InboxClaims {
    /// No claims yet, each lasting `lifetime` once taken.
    pub fn with_lifetime(lifetime: Duration) -> Self {
        Self {
            claims: Arc::default(),
            lifetime,
        }
    }

    /// How long a claim lasts after it was taken or last renewed.
    pub fn lifetime(&self) -> Duration {
        self.lifetime
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, InboxClaim>> {
        // A claim map is valid after any panic that poisoned it: every
        // operation leaves it whole.
        self.claims.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Claim `item_id` for `claimant` at `now_ms`. Returns the claim when
    /// the item was unclaimed, its claim had lapsed, or `claimant` already
    /// held it (which renews it); otherwise the live claim another Manager
    /// holds, as the error.
    pub fn claim(
        &self,
        item_id: &str,
        claimant: &str,
        now_ms: u64,
    ) -> Result<InboxClaim, InboxClaim> {
        let mut claims = self.lock();
        if let Some(current) = claims
            .get(item_id)
            .filter(|current| current.live_at(now_ms) && current.claimant != claimant)
        {
            return Err(current.clone());
        }
        let claim = InboxClaim {
            claimant: claimant.to_string(),
            expires_at_ms: now_ms.saturating_add(self.lifetime_ms()),
        };
        claims.insert(item_id.to_string(), claim.clone());
        Ok(claim)
    }

    /// Release `claimant`'s claim on `item_id`. Releasing a claim another
    /// Manager holds does nothing, so a Manager whose claim lapsed and was
    /// taken over cannot release its successor's. Returns whether a claim of
    /// `claimant` was released.
    pub fn release(&self, item_id: &str, claimant: &str) -> bool {
        let mut claims = self.lock();
        if claims.get(item_id).is_some_and(|current| current.claimant == claimant) {
            claims.remove(item_id);
            return true;
        }
        false
    }

    /// The live claim on `item_id` at `now_ms`, if any.
    pub fn holder(&self, item_id: &str, now_ms: u64) -> Option<InboxClaim> {
        self.lock().get(item_id).filter(|claim| claim.live_at(now_ms)).cloned()
    }

    /// End the claim on `item_id`, whoever holds it: the item left the
    /// inbox (it was answered or ended), which ends its claim.
    pub fn end(&self, item_id: &str) {
        self.lock().remove(item_id);
    }

    fn lifetime_ms(&self) -> u64 {
        u64::try_from(self.lifetime.as_millis()).unwrap_or(u64::MAX)
    }

    /// Drop every claim that lapsed by `now_ms`: it guards nothing.
    pub fn prune_lapsed(&self, now_ms: u64) {
        self.lock().retain(|_, claim| claim.live_at(now_ms));
    }
}

#[cfg(test)]
#[path = "inbox_claims_tests.rs"]
mod tests;
