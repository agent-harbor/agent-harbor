// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a member may learn about the capacity available to them.
//!
//! The Codex TUI can only display subscription limits for a session signed in
//! to ChatGPT, and a pooled session deliberately is not, so members need
//! another way to see whether they are about to run out. This report answers
//! that from the router's own ledger, so asking never spends quota.
//!
//! It is shaped to reveal as little about donors as possible. A member sees
//! their own subscription in full, but the accounts shared with them only as an
//! aggregate: how many are usable right now and roughly how much they have
//! left. No account identifier, owner, plan or email appears in it.

use super::*;

/// Capacity visible to one member.
#[derive(Debug, Serialize)]
pub(super) struct CapacityReport {
    pub member: String,
    /// The member's own subscription; absent for a borrow-only member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal: Option<AccountCapacity>,
    pub shared: SharedCapacity,
}

/// The last known state of one subscription.
#[derive(Debug, Serialize)]
pub(super) struct AccountCapacity {
    /// `available`, `exhausted`, `unavailable`, or `unknown`.
    pub state: &'static str,
    /// Remaining share of the provider's primary window, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_percent: Option<u64>,
    /// Seconds until that window resets, aged to the time of this report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_in_seconds: Option<u64>,
    /// How old the underlying observation is. Usage made outside the pool is
    /// invisible until the pool next serves a request from that account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_seconds_ago: Option<u64>,
}

/// The accounts shared with a member, reported only in aggregate.
#[derive(Debug, Serialize)]
pub(super) struct SharedCapacity {
    /// Donor accounts this member could borrow from right now.
    pub accounts_available: usize,
    /// Mean remaining share across the available donors whose capacity is
    /// known. Approximate by construction: plans differ in size, and the pool
    /// does not reveal which plan any donor holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_percent: Option<u64>,
    /// When no donor is usable, the soonest one recovers from exhaustion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_recovery_in_seconds: Option<u64>,
    /// Borrowed attempts this member has made in the current budget window.
    pub borrowed_requests: u64,
    /// The member's request cap per window; absent when uncapped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borrow_limit: Option<u64>,
    /// Weighted tokens this member has borrowed in the current window.
    pub borrowed_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_limit: Option<u64>,
    /// Borrowed calls this member has in flight right now.
    pub borrowed_in_flight: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency_limit: Option<u32>,
    /// Borrowed calls, from any member, occupying the available donors'
    /// lending slots right now. When this reaches `lending_slots`, new
    /// borrowed calls wait for one to finish.
    pub lending_slots_in_use: u32,
    /// Slots the available donors lend to borrowers in total.
    pub lending_slots: u32,
    pub budget_window_resets_in_seconds: u64,
}

impl CredentialPool {
    /// Build the capacity report for `member_index` at `now` (Unix seconds).
    pub(super) fn capacity_report(
        &self,
        snapshot: &Snapshot,
        member_index: usize,
        now: u64,
    ) -> anyhow::Result<CapacityReport> {
        let runtime = self.runtime.lock().map_err(|_| anyhow::anyhow!("Pool state poisoned"))?;
        let member = &snapshot.config.members[member_index];
        let window_seconds = self.budget_window_seconds;
        // Counters belong to the window they were recorded in. A stale window
        // has simply not been rolled over yet because nobody has asked since.
        let current_window = runtime.ledger.window == now / window_seconds;

        let personal = member.personal_account.as_ref().and_then(|id| snapshot.account_index(id));

        let mut available = 0;
        let mut known_left = Vec::new();
        let (mut lending_slots_in_use, mut lending_slots) = (0_u32, 0_u32);
        let mut soonest_recovery: Option<u64> = None;
        for (index, account) in snapshot.config.accounts.iter().enumerate() {
            if Some(index) == personal || !account.shared_with.contains(&member.id) {
                continue;
            }
            let capacity = Self::account_capacity(snapshot, &runtime, index, now);
            let (served, served_tokens) = match runtime.ledger.accounts.get(&account.id) {
                Some(u) if current_window => (u.shared_requests, u.shared_tokens),
                _ => (0, 0),
            };
            // An account never observed has not failed; it is simply unused so
            // far, and admission would try it. One sitting out a cooldown after
            // looking broken would not be, so it is not counted either.
            let cooling_down = runtime
                .ledger
                .accounts
                .get(&account.id)
                .is_some_and(|u| u.unhealthy_until > now);
            let usable = matches!(capacity.state, "available" | "unknown")
                && !cooling_down
                && account.max_shared_requests.is_none_or(|cap| served < cap)
                && account.max_shared_tokens.is_none_or(|cap| served_tokens < cap);
            if usable {
                available += 1;
                known_left.extend(capacity.left_percent);
                lending_slots = lending_slots
                    .saturating_add(account.max_concurrent_requests - account.owner_reserved_slots);
                lending_slots_in_use = lending_slots_in_use.saturating_add(
                    runtime.borrowed_in_flight.get(&account.id).copied().unwrap_or(0),
                );
            } else if let ("exhausted", Some(candidate)) =
                (capacity.state, capacity.resets_in_seconds)
            {
                soonest_recovery =
                    Some(soonest_recovery.map_or(candidate, |current| current.min(candidate)));
            }
        }

        let left_percent = (!known_left.is_empty())
            .then(|| known_left.iter().sum::<u64>() / known_left.len() as u64);
        let (borrowed_requests, borrowed_tokens) = if current_window {
            (
                runtime.ledger.borrowers.get(&member.id).copied().unwrap_or(0),
                runtime.ledger.borrowed_tokens.get(&member.id).copied().unwrap_or(0),
            )
        } else {
            (0, 0)
        };

        Ok(CapacityReport {
            member: member.id.clone(),
            personal: personal.map(|index| Self::account_capacity(snapshot, &runtime, index, now)),
            shared: SharedCapacity {
                accounts_available: available,
                left_percent,
                next_recovery_in_seconds: (available == 0).then_some(soonest_recovery).flatten(),
                borrowed_requests,
                borrow_limit: member.max_borrowed_requests,
                borrowed_tokens,
                token_limit: member.max_borrowed_tokens,
                borrowed_in_flight: runtime
                    .member_borrowed_in_flight
                    .get(&member.id)
                    .copied()
                    .unwrap_or(0),
                concurrency_limit: member.max_concurrent_borrowed,
                lending_slots_in_use,
                lending_slots,
                budget_window_resets_in_seconds: window_seconds - now % window_seconds,
            },
        })
    }

    fn account_capacity(
        snapshot: &Snapshot,
        runtime: &Runtime,
        index: usize,
        now: u64,
    ) -> AccountCapacity {
        let account = &snapshot.config.accounts[index];
        let usage = runtime.ledger.accounts.get(&account.id);
        let observed = usage.and_then(|u| u.observed.as_ref());
        let exhausted_until = usage.map_or(0, |u| u.exhausted_until);
        let age = observed.map(|o| now.saturating_sub(o.at));

        if exhausted_until > now {
            return AccountCapacity {
                state: "exhausted",
                left_percent: Some(0),
                resets_in_seconds: Some(exhausted_until - now),
                observed_seconds_ago: age,
            };
        }
        let state = match observed.map(|o| o.outcome.as_str()) {
            Some("ok") => "available",
            Some(outcome) if outcome.starts_with("rejected") || outcome == "unreachable" => {
                "unavailable"
            }
            // Includes a recorded quota fault whose exhaustion an operator has
            // since cleared: nothing has confirmed it recovered yet.
            _ => "unknown",
        };
        AccountCapacity {
            state,
            left_percent: observed
                .and_then(|o| o.primary_used_percent)
                .map(|used| 100u64.saturating_sub(used)),
            // Captured when observed; age it so the figure stays truthful.
            resets_in_seconds: observed
                .and_then(|o| o.primary_reset_after_seconds)
                .zip(age)
                .map(|(reset, age)| reset.saturating_sub(age)),
            observed_seconds_ago: age,
        }
    }
}

/// Render seconds as a short human duration.
fn duration(seconds: u64) -> String {
    match seconds {
        s if s < 90 => format!("{s}s"),
        s if s < 5_400 => format!("{}m", s / 60),
        s if s < 172_800 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

/// Plain-text rendering for terminals, so a launcher needs nothing beyond curl.
pub(super) fn render_capacity(report: &CapacityReport) -> String {
    let mut out = format!("{}\n", report.member);
    match &report.personal {
        None => out.push_str("  personal   none (borrow-only)\n"),
        Some(account) => {
            let mut line = format!("  personal   {}", account.state);
            if let Some(left) = account.left_percent {
                line = format!("  personal   {left}% left");
                if account.state != "available" {
                    line.push_str(&format!(" ({})", account.state));
                }
            }
            if let Some(reset) = account.resets_in_seconds {
                line.push_str(&format!(" · resets in {}", duration(reset)));
            }
            if let Some(age) = account.observed_seconds_ago {
                line.push_str(&format!(" · seen {} ago", duration(age)));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    let shared = &report.shared;
    let mut line = match shared.accounts_available {
        0 => "  shared     none available".to_owned(),
        1 => "  shared     1 account available".to_owned(),
        n => format!("  shared     {n} accounts available"),
    };
    if let Some(left) = shared.left_percent {
        line.push_str(&format!(" · ~{left}% left"));
    }
    if let Some(recovery) = shared.next_recovery_in_seconds {
        line.push_str(&format!(" · next recovers in {}", duration(recovery)));
    }
    out.push_str(&line);
    out.push('\n');
    let requests = match shared.borrow_limit {
        Some(limit) => format!("{} of {limit} requests", shared.borrowed_requests),
        None => format!("{} requests", shared.borrowed_requests),
    };
    let tokens = match shared.token_limit {
        Some(limit) => format!(
            "{} of {} weighted tokens",
            super::token_label(shared.borrowed_tokens),
            super::token_label(limit)
        ),
        None => format!(
            "{} weighted tokens",
            super::token_label(shared.borrowed_tokens)
        ),
    };
    out.push_str(&format!(
        "  borrowing  {requests} · {tokens} this window · resets in {}\n",
        duration(shared.budget_window_resets_in_seconds),
    ));
    if let Some(limit) = shared.concurrency_limit {
        out.push_str(&format!(
            "  in flight  {} of {limit} borrowed calls\n",
            shared.borrowed_in_flight
        ));
    }
    // The limit that actually made borrowed calls wait on 2026-09-14, when the
    // member's own cap above was nowhere near reached.
    if shared.lending_slots > 0 {
        out.push_str(&format!(
            "  slots      {} of {} lending slots in use\n",
            shared.lending_slots_in_use, shared.lending_slots
        ));
    }
    out
}

pub(super) async fn handle_capacity(
    State(pool): State<Arc<CredentialPool>>,
    headers: HeaderMap,
) -> Response {
    let Ok(snapshot) = pool.snapshot() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "capacity_unavailable");
    };
    let Some(member) = snapshot.authenticate(&headers) else {
        return failure(StatusCode::UNAUTHORIZED, "invalid_pool_key");
    };
    let report = match now_seconds().and_then(|now| pool.capacity_report(&snapshot, member, now)) {
        Ok(report) => report,
        Err(_) => return failure(StatusCode::SERVICE_UNAVAILABLE, "capacity_unavailable"),
    };
    let wants_text = headers
        .get("accept")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/plain"));
    let mut response = if wants_text {
        (
            [("content-type", "text/plain; charset=utf-8")],
            render_capacity(&report),
        )
            .into_response()
    } else {
        axum::Json(report).into_response()
    };
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
