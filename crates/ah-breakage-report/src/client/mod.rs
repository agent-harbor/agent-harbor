// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The breakage report client runtime (`specs/Breakage-Ingestion-API.md`
//! § Client), milestone BI5, behind the crate's `client` feature.
//!
//! It decides whether reporting is on, aggregates events, sends reports and
//! keeps the local log. The parts, in the order a report passes them:
//!
//! - [`ConsentGate`]: resolves the `[breakage-reports]` keys through the
//!   policy floor (`ah_config_types::breakage_reports`), then the
//!   administrator's force-off, the `AH_DISABLE_BREAKAGE_REPORTS` kill switch,
//!   `DO_NOT_TRACK` and the operator's [`ConsentReceipt`]. Nothing is sent
//!   unless its [`GateDecision`] says [`GateMode::Send`];
//! - [`Outbox`]: the crate's [`crate::HourlyAggregator`] for this
//!   installation's [`crate::ReportingClient`], with the subsystem
//!   allow-list. [`Outbox::preview`] gives the exact bytes the sender will
//!   post;
//! - [`Sender`]: posts the reports one at a time, at least 2 seconds apart,
//!   after each hour plus a random 0-10 minute delay, with the status
//!   handling of spec § Sending (backoff with jitter, `Retry-After`,
//!   re-registration, stopping on a damaged or revoked credential). Time and
//!   randomness are injected ([`Timer`], [`RandomSource`]);
//! - [`InstallationStore`]: the installation credential and consent receipt
//!   (`installation.json`, mode `0600` in a `0700` directory) and the
//!   [`LocalLog`] of everything sent or dropped (`log.jsonl`, rotated at
//!   1 MiB);
//! - [`opt_out`]: deletes the credential locally first, then asks the
//!   service to delete the installation; offline, the local deletion still
//!   happens and the service row is left to the 180-day idle rule.
//!
//! The daemon (milestone BI5b) holds one [`OutboxService`]: the [`Outbox`]
//! behind a mutex, fed by its local route with events in their wire form
//! ([`crate::BreakageEvent::from_json_bytes`]), read by `preview`, and
//! drained by [`OutboxService::run_sender`], which calls
//! [`Sender::run_cycle_with`] in a loop with the [`ConsentGate`] rebuilt from
//! the configuration at the moment of deciding.

mod consent;
mod credential;
mod gate;
mod local_log;
mod outbox;
mod sender;
mod service;
mod time;
mod transport;

pub use consent::{CONSENT_TEXT, CONSENT_TEXT_VERSION, ConsentReceipt};
pub use credential::{
    INSTALLATION_FILE, InstallationRecord, InstallationStore, InstallationToken, StateError,
    StoppedReason, TokenFormatError, default_state_dir,
};
pub use gate::{
    ConsentGate, DISABLE_ENV, DO_NOT_TRACK_ENV, Endpoints, GateDecision, GateMode, KillSwitches,
    OffReason, SubsystemFilter,
};
pub use local_log::{LOG_FILE, LOG_MAX_BYTES, LOG_ROTATED_FILE, LocalLog, LogOutcome};
pub use outbox::{Outbox, OutboxRecord};
pub use sender::{
    BACKOFF_INITIAL_SECONDS, BACKOFF_MAX_SECONDS, DrainSummary, FLUSH_DELAY_MAX_SECONDS,
    MIN_REQUEST_SPACING_SECONDS, NotDeletedReason, OptOutReport, RETRY_BUDGET_SECONDS,
    RegistrationError, SendOutcome, Sender, ServiceDeletion, backoff_delay, opt_out,
    register_installation,
};
pub use service::{GateSource, OutboxPreview, OutboxService};
pub use time::{OsRandom, RandomSource, SystemTimer, Timer};
pub use transport::{HttpTransport, TransportBuildError};
