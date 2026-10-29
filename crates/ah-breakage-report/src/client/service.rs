// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's outbox service (`specs/Breakage-Ingestion-API.md`
//! § Architecture), milestone BI5b.
//!
//! One [`OutboxService`] per daemon holds the installation's [`Outbox`], the
//! state directory and a source of [`ConsentGate`]s. Three callers share it:
//!
//! - the daemon's local route `POST /api/v1/breakage-reports/outbox`, through
//!   [`OutboxService::submit`]: an event posted by another AH process, in its
//!   wire form ([`BreakageEvent::from_json_bytes`], the same validator the
//!   service runs), counted under the current subsystem allow-list. A refused
//!   event leaves no trace in the outbox;
//! - `GET /api/v1/breakage-reports/preview`, through
//!   [`OutboxService::preview`]: the exact bodies the sender will post, and
//!   the gate's verdict at that moment;
//! - the sender loop ([`OutboxService::run_sender`]), which runs
//!   [`Sender::run_cycle_with`] forever, rebuilding the gate from the
//!   configuration after each cycle's waits. A request is made only when that
//!   gate says [`super::GateMode::Send`]; otherwise the reports stay queued for
//!   `preview` (or are logged as `dry_run`).
//!
//! The gate source is the daemon's: it resolves the configuration layers and
//! the pinned keys each time it is called (`ah-cli`'s daemon runtime). It
//! must fail closed: a configuration it cannot read yields a gate that sends
//! nothing ([`OutboxService::closed_gate`]).

use std::sync::{Arc, Mutex};

use super::credential::InstallationStore;
use super::gate::{ConsentGate, GateDecision, KillSwitches};
use super::outbox::{Outbox, OutboxRecord};
use super::sender::{DrainSummary, Sender};
use crate::aggregate::AggregatorStats;
use crate::builder::BreakageEvent;
use crate::validate::Rejection;

/// Builds the consent gate from the current configuration.
pub type GateSource = Arc<dyn Fn() -> ConsentGate + Send + Sync>;

/// What `preview` shows: the bodies the sender will post, oldest first, and
/// why they will or will not be sent.
#[derive(Debug, Clone)]
pub struct OutboxPreview {
    /// The gate's verdict now, with the installation file's consent receipt.
    pub decision: GateDecision,
    /// The exact bodies, as [`Outbox::preview`] gives them.
    pub reports: Vec<Vec<u8>>,
    /// Aggregation keys still counting in the open hour.
    pub open_keys: usize,
    /// The aggregator's drop counters.
    pub stats: AggregatorStats,
}

/// The daemon's outbox; see the [module documentation](self).
pub struct OutboxService {
    outbox: Mutex<Outbox>,
    store: InstallationStore,
    gate_source: GateSource,
    /// The last gate built, for the subsystem allow-list of [`Self::submit`]
    /// (which must not resolve the configuration on every event).
    gate: Mutex<ConsentGate>,
}

impl std::fmt::Debug for OutboxService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxService")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl OutboxService {
    /// A service over `outbox` and the state directory `store`, asking
    /// `gate_source` for the gate (once now, then at every refresh).
    pub fn new(outbox: Outbox, store: InstallationStore, gate_source: GateSource) -> Self {
        let gate = gate_source();
        Self {
            outbox: Mutex::new(outbox),
            store,
            gate_source,
            gate: Mutex::new(gate),
        }
    }

    /// A gate that sends nothing: no layer, no pin, so `enabled` is off. The
    /// daemon's gate source returns it when the configuration cannot be read.
    pub fn closed_gate() -> ConsentGate {
        ConsentGate::new(&[], &Default::default(), KillSwitches::from_process_env())
    }

    /// The state directory.
    pub fn store(&self) -> &InstallationStore {
        &self.store
    }

    /// The outbox, for the sender (and tests).
    pub fn outbox(&self) -> &Mutex<Outbox> {
        &self.outbox
    }

    /// Rebuild the gate from the configuration, remember it, and return it.
    pub fn refresh_gate(&self) -> ConsentGate {
        let gate = (self.gate_source)();
        if let Ok(mut cached) = self.gate.lock() {
            *cached = gate.clone();
        }
        gate
    }

    /// Accept one event in its wire form into the outbox, under the
    /// subsystem allow-list of the last gate built. A refused event (not an
    /// event, an unregistered tuple, a secret-shaped path, …) is not counted;
    /// the [`Rejection`] holds a reason code and a pointer, never the value.
    pub fn submit(&self, bytes: &[u8]) -> Result<OutboxRecord, Rejection> {
        let event = BreakageEvent::from_json_bytes(bytes)?;
        let subsystems = match self.gate.lock() {
            Ok(gate) => gate.decide(None).subsystems().clone(),
            // A poisoned cache: the safe allow-list is the empty one.
            Err(_) => super::gate::SubsystemFilter::Only(Default::default()),
        };
        Ok(match self.outbox.lock() {
            Ok(mut outbox) => outbox.record(&event, &subsystems),
            Err(_) => OutboxRecord::SubsystemNotAllowed,
        })
    }

    /// The reports the sender would post now, exactly, and the gate's
    /// verdict. An hour that has ended is closed first, so its reports are
    /// final (the sender would close it at the same boundary).
    pub fn preview(&self) -> OutboxPreview {
        let gate = self.refresh_gate();
        let record = self.store.load().ok().flatten();
        let decision = gate.decide(record.as_ref().map(|record| &record.consent));
        let (reports, open_keys, stats) = match self.outbox.lock() {
            Ok(mut outbox) => {
                outbox.close_elapsed();
                (outbox.preview(), outbox.open_keys(), outbox.stats())
            }
            Err(_) => (Vec::new(), 0, AggregatorStats::default()),
        };
        OutboxPreview {
            decision,
            reports,
            open_keys,
            stats,
        }
    }

    /// Run the sender for ever: one [`Sender::run_cycle_with`] per hour, the
    /// gate rebuilt at the moment of deciding. Only a gate of
    /// [`super::GateMode::Send`] lets a request be made. `on_cycle` sees each
    /// cycle's counts (the daemon logs them; they hold no report content).
    pub async fn run_sender(&self, mut sender: Sender, on_cycle: impl Fn(&DrainSummary)) {
        loop {
            let summary = sender.run_cycle_with(&self.outbox, &|| self.refresh_gate()).await;
            on_cycle(&summary);
        }
    }
}
