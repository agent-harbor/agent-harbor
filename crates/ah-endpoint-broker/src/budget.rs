// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An endpoint's row and byte budget for one session, over a sliding hour
//! (`read-budget = { rows-per-hour, bytes-per-hour }`).
//!
//! Every connection of a session's broker charges one ledger, so opening
//! more connections does not buy more rows. A charge that would cross a
//! limit is refused and not recorded: the broker stops relaying at that
//! point, so the session receives at most its budget. The ledger lives in
//! the broker's memory, like the SDS6 read budgets in the daemon's.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ah_config_types::data_sources::EndpointBudget;

/// The window budgets are counted over.
pub const BUDGET_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Charges are merged per second, so the ledger holds at most this many
/// entries whatever the traffic.
const BUCKET: Duration = Duration::from_secs(1);

/// Which limit a charge would cross.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exhausted {
    Rows { used: u64, limit: u64 },
    Bytes { used: u64, limit: u64 },
}

impl Exhausted {
    /// A message for the agent.
    pub fn message(self) -> String {
        match self {
            Self::Rows { used, limit } => format!(
                "the endpoint's rows-per-hour budget is exhausted ({used} of {limit} rows read in \
                 the last hour)"
            ),
            Self::Bytes { used, limit } => format!(
                "the endpoint's bytes-per-hour budget is exhausted ({used} of {limit} bytes read \
                 in the last hour)"
            ),
        }
    }
}

#[derive(Debug, Default)]
struct Window {
    buckets: VecDeque<(Instant, u64, u64)>,
    rows: u64,
    bytes: u64,
}

impl Window {
    fn expire(&mut self, now: Instant) {
        while let Some(&(at, rows, bytes)) = self.buckets.front() {
            if now.saturating_duration_since(at) < BUDGET_WINDOW {
                break;
            }
            self.rows = self.rows.saturating_sub(rows);
            self.bytes = self.bytes.saturating_sub(bytes);
            self.buckets.pop_front();
        }
    }
}

/// One session's ledger for one endpoint.
#[derive(Debug)]
pub struct EndpointLedger {
    limit: EndpointBudget,
    window: Mutex<Window>,
}

impl EndpointLedger {
    pub fn new(limit: EndpointBudget) -> Self {
        Self {
            limit,
            window: Mutex::new(Window::default()),
        }
    }

    /// The limits.
    pub fn limit(&self) -> EndpointBudget {
        self.limit
    }

    /// Whether anything is left in both dimensions (a cheap check before an
    /// operation is forwarded).
    pub fn has_room(&self, now: Instant) -> Result<(), Exhausted> {
        let mut window = self.window.lock().unwrap_or_else(|e| e.into_inner());
        window.expire(now);
        if window.rows >= self.limit.rows_per_hour {
            return Err(Exhausted::Rows {
                used: window.rows,
                limit: self.limit.rows_per_hour,
            });
        }
        if window.bytes >= self.limit.bytes_per_hour {
            return Err(Exhausted::Bytes {
                used: window.bytes,
                limit: self.limit.bytes_per_hour,
            });
        }
        Ok(())
    }

    /// Charge as many of `bytes` as still fit: `Ok(())` when all did,
    /// otherwise the number charged (what may still be relayed) and the
    /// exhausted limit. For streams that can be cut at any byte.
    pub fn charge_bytes_up_to(&self, bytes: u64, now: Instant) -> Result<(), (u64, Exhausted)> {
        match self.try_charge(0, bytes, now) {
            Ok(()) => Ok(()),
            Err(exhausted @ Exhausted::Bytes { used, limit }) => {
                let fits = limit.saturating_sub(used).min(bytes);
                if fits > 0 && self.try_charge(0, fits, now).is_err() {
                    // Another connection spent the rest in between.
                    return Err((0, exhausted));
                }
                Err((fits, exhausted))
            }
            Err(exhausted) => Err((0, exhausted)),
        }
    }

    /// Charge `rows` and `bytes`, or refuse (charging nothing) when either
    /// would cross its limit.
    pub fn try_charge(&self, rows: u64, bytes: u64, now: Instant) -> Result<(), Exhausted> {
        let mut window = self.window.lock().unwrap_or_else(|e| e.into_inner());
        window.expire(now);
        let rows_after = window.rows.saturating_add(rows);
        if rows_after > self.limit.rows_per_hour {
            return Err(Exhausted::Rows {
                used: window.rows,
                limit: self.limit.rows_per_hour,
            });
        }
        let bytes_after = window.bytes.saturating_add(bytes);
        if bytes_after > self.limit.bytes_per_hour {
            return Err(Exhausted::Bytes {
                used: window.bytes,
                limit: self.limit.bytes_per_hour,
            });
        }
        window.rows = rows_after;
        window.bytes = bytes_after;
        match window.buckets.back_mut() {
            Some((at, bucket_rows, bucket_bytes))
                if now.saturating_duration_since(*at) < BUCKET =>
            {
                *bucket_rows = bucket_rows.saturating_add(rows);
                *bucket_bytes = bucket_bytes.saturating_add(bytes);
            }
            _ => window.buckets.push_back((now, rows, bytes)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(rows: u64, bytes: u64) -> EndpointLedger {
        EndpointLedger::new(EndpointBudget {
            rows_per_hour: rows,
            bytes_per_hour: bytes,
        })
    }

    #[test]
    fn a_charge_that_would_cross_a_limit_is_refused_and_not_recorded() {
        let ledger = ledger(3, 100);
        let now = Instant::now();
        ledger.try_charge(2, 10, now).unwrap();
        assert_eq!(
            ledger.try_charge(2, 10, now),
            Err(Exhausted::Rows { used: 2, limit: 3 })
        );
        ledger.try_charge(1, 10, now).unwrap();
        assert!(ledger.has_room(now).is_err(), "rows spent");
        let bytes = ledger_bytes();
        assert_eq!(
            bytes.try_charge(0, 101, now),
            Err(Exhausted::Bytes {
                used: 0,
                limit: 100
            })
        );
    }

    fn ledger_bytes() -> EndpointLedger {
        ledger(1000, 100)
    }

    #[test]
    fn the_window_slides() {
        let ledger = ledger(1, 1000);
        let start = Instant::now();
        ledger.try_charge(1, 1, start).unwrap();
        assert!(ledger.has_room(start + Duration::from_secs(10)).is_err());
        let later = start + BUDGET_WINDOW + Duration::from_secs(1);
        ledger.has_room(later).unwrap();
        ledger.try_charge(1, 1, later).unwrap();
    }
}
