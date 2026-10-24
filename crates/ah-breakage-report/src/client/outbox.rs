// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The outbox: this installation's hourly aggregator
//! (`specs/Breakage-Ingestion-API.md` § Aggregation).
//!
//! It is the crate's [`HourlyAggregator`] (32 keys per hour, 256 unsent
//! reports, every report validated when its window closes) bound to the
//! reporting process ([`ReportingClient`]) and the runtime's [`Timer`], plus
//! the subsystem allow-list. Events are accepted whatever the gate says, so
//! `ah breakage-reports preview` can show what would be sent; only the
//! [`super::Sender`] consults the gate before anything leaves the host.
//!
//! The outbox is in memory. A daemon restart loses the current hour's
//! counts, which the spec accepts: breakage recurs.

use std::sync::Arc;

use super::gate::SubsystemFilter;
use super::time::{Timer, TimerClock};
use crate::aggregate::{AggregatorStats, HourlyAggregator, RecordOutcome, ReportingClient};
use crate::builder::BreakageEvent;
use crate::validate::ValidatedReport;

/// What [`Outbox::record`] did with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxRecord {
    /// Handed to the aggregator, with its outcome.
    Recorded(RecordOutcome),
    /// The subsystem is not in `breakage-reports.subsystems`: dropped.
    SubsystemNotAllowed,
}

/// The outbox of one installation; see the [module documentation](self).
#[derive(Debug)]
pub struct Outbox {
    aggregator: HourlyAggregator<TimerClock>,
    client: ReportingClient,
}

impl Outbox {
    /// An empty outbox for `client`, reading time from `timer`.
    pub fn new(client: ReportingClient, timer: Arc<dyn Timer>) -> Self {
        Self {
            aggregator: HourlyAggregator::new(TimerClock(timer)),
            client,
        }
    }

    /// The reporting process.
    pub fn client(&self) -> &ReportingClient {
        &self.client
    }

    /// Count one event, unless its subsystem is not allowed to report.
    pub fn record(&mut self, event: &BreakageEvent, subsystems: &SubsystemFilter) -> OutboxRecord {
        if !subsystems.allows(event.subsystem()) {
            return OutboxRecord::SubsystemNotAllowed;
        }
        OutboxRecord::Recorded(self.aggregator.record(event, &self.client))
    }

    /// Close the open window if its hour has ended; returns the reports
    /// queued.
    pub fn close_elapsed(&mut self) -> usize {
        self.aggregator.close_elapsed()
    }

    /// The exact bodies the sender will post, oldest first: the canonical
    /// serialization of each validated, unsent report.
    pub fn preview(&self) -> Vec<Vec<u8>> {
        self.aggregator
            .unsent()
            .filter_map(|report| report.to_json_bytes().ok())
            .collect()
    }

    /// How many reports are unsent.
    pub fn unsent_len(&self) -> usize {
        self.aggregator.unsent().len()
    }

    /// How many aggregation keys the open hour holds (events counted but not
    /// yet a report).
    pub fn open_keys(&self) -> usize {
        self.aggregator.open_keys()
    }

    /// The aggregator's drop counters.
    pub fn stats(&self) -> AggregatorStats {
        self.aggregator.stats()
    }

    /// The oldest unsent report, removed.
    pub(crate) fn pop_unsent(&mut self) -> Option<ValidatedReport> {
        self.aggregator.pop_unsent()
    }

    /// The reports dropped from a full queue since the last call.
    pub(crate) fn take_dropped(&mut self) -> Vec<ValidatedReport> {
        self.aggregator.take_dropped()
    }
}
