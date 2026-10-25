// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sender (`specs/Breakage-Ingestion-API.md` § Sending), registration
//! and opt-out (§ Retention and deletion).
//!
//! Each cycle ([`Sender::run_cycle`]) waits for the end of the hour, closes
//! the outbox's window there (so `preview` shows the exact bytes from then
//! on), waits a random 0-10 minutes so installations do not report on the same
//! second, asks the gate, and drains the outbox ([`Sender::drain`]):
//!
//! - one request at a time, each at least [`MIN_REQUEST_SPACING_SECONDS`]
//!   after the previous one started;
//! - every body is a report the aggregator validated, serialized canonically,
//!   and validated again at send time (a report that has aged out is dropped
//!   rather than sent);
//! - `202`: logged as `accepted` or `duplicate`;
//! - `400`, `410`, `413`, `415`, `422`: dropped and logged with the reason,
//!   never retried;
//! - a transport failure or a `5xx`: retried with the same bytes after an
//!   exponential backoff from 1 minute to 1 hour with jitter
//!   ([`backoff_delay`]); `429` and `503` wait for `Retry-After` (at most
//!   24 hours, at least 1 minute) instead. After [`RETRY_BUDGET_SECONDS`]
//!   of trying, the report is dropped as `retry_exhausted`;
//! - `401 installation_unknown` (the service deleted an idle installation):
//!   re-register once and resend; the gate already established that consent is
//!   valid;
//! - `401 installation_credential_invalid` / `…_missing`, a second
//!   `installation_unknown`, and `403 installation_revoked`: stop sending, log
//!   the report with the reason and record the stop in the installation file,
//!   so a restart does not try again. Only a new `ah breakage-reports enable`
//!   (a new installation file) resumes;
//! - before every request, and before the installation file is written, the
//!   file is read again: when it is gone (`ah breakage-reports disable` ran
//!   while a report was being retried), holds another token, is stopped or
//!   no longer carries a current consent receipt, the drain ends at once
//!   without a request, a log line or a write, so a withdrawal is honoured
//!   within one wait and never undone by a late save.
//!
//! Every wait goes through the injected [`Timer`] and every random draw
//! through the injected [`RandomSource`].

use std::sync::{Arc, Mutex};

use super::credential::{
    InstallationRecord, InstallationStore, InstallationToken, StateError, StoppedReason,
};
use super::gate::{ConsentGate, Endpoints, GateDecision, GateMode};
use super::local_log::LogOutcome;
use super::outbox::Outbox;
use super::time::{RandomSource, Timer};
use super::transport::{Answer, HttpTransport};
use crate::aggregate::{WINDOW_SECONDS, hour_start};
use crate::schema::SCHEMA_VERSION;
use crate::validate::{ValidatedReport, validate_report_at};

/// The least time between the starts of two requests, which keeps a full hour
/// of one installation under the service's per-IP limit.
pub const MIN_REQUEST_SPACING_SECONDS: u64 = 2;

/// The shortest backoff after a transport failure or a `5xx`.
pub const BACKOFF_INITIAL_SECONDS: u64 = 60;

/// The longest backoff.
pub const BACKOFF_MAX_SECONDS: u64 = 3600;

/// How long one report is retried, and the cap on a `Retry-After`.
pub const RETRY_BUDGET_SECONDS: u64 = 24 * 3600;

/// The longest random delay after the end of an hour before sending.
pub const FLUSH_DELAY_MAX_SECONDS: u64 = 600;

/// The wait before retry number `retry` (0 for the first retry): uniform in
/// `[max(60, upper / 2), upper]` with `upper = min(120 · 2^retry, 3600)`
/// seconds. So the first retry waits 1-2 minutes, every wait is between 1
/// minute and 1 hour, and the jitter ("equal jitter", half the range random)
/// spreads installations that failed together.
pub fn backoff_delay(retry: u32, rng: &mut dyn RandomSource) -> u64 {
    let upper = (2 * BACKOFF_INITIAL_SECONDS)
        .saturating_mul(1u64 << retry.min(16))
        .min(BACKOFF_MAX_SECONDS);
    let lower = (upper / 2).max(BACKOFF_INITIAL_SECONDS).min(upper);
    lower + rng.up_to(upper - lower)
}

/// The wait for a `Retry-After` of `seconds`: at most the 24-hour budget,
/// and at least the shortest backoff, so a `Retry-After: 0` (from a
/// misconfigured proxy, say) cannot turn one report into a request every
/// 2 seconds for a day.
fn retry_after_wait(seconds: u64) -> u64 {
    seconds.clamp(BACKOFF_INITIAL_SECONDS, RETRY_BUDGET_SECONDS)
}

/// What became of one report handed to the sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// `202`; the outcome logged (`accepted` or `duplicate`).
    Delivered(LogOutcome),
    /// Dropped and logged with this outcome.
    Dropped(LogOutcome),
    /// Sending stopped for good; the report was logged with the reason.
    Stopped(StoppedReason),
    /// The installation file changed under the sender (opt-out, a new
    /// installation, a stop recorded elsewhere): the report was not logged
    /// (it may have reached the service if the change happened while its
    /// request was in flight), and the drain ended.
    Withdrawn,
}

/// What one [`Sender::drain`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainSummary {
    /// The gate's mode for this drain.
    pub mode: GateMode,
    /// Reports the service answered `202`.
    pub delivered: usize,
    /// Reports dropped (refused, aged out, retried out, queue full).
    pub dropped: usize,
    /// Reports logged as `dry_run`.
    pub dry_run: usize,
    /// HTTP requests made (reports, re-registrations).
    pub requests: usize,
    /// Set when sending is stopped (now or by an earlier drain).
    pub stopped: Option<StoppedReason>,
    /// Set when the drain ended because the installation file changed under
    /// it (see [`SendOutcome::Withdrawn`]).
    pub withdrawn: bool,
    /// Local log lines that could not be written (the drain continues).
    pub log_failures: usize,
}

impl DrainSummary {
    fn new(mode: GateMode) -> Self {
        Self {
            mode,
            delivered: 0,
            dropped: 0,
            dry_run: 0,
            requests: 0,
            stopped: None,
            withdrawn: false,
            log_failures: 0,
        }
    }
}

/// How one answer to a report is acted on.
enum Verdict {
    Deliver(LogOutcome),
    Drop(LogOutcome),
    Reregister,
    Stop(StoppedReason, LogOutcome),
    Wait(u64),
}

/// The sender of one installation; see the [module documentation](self).
pub struct Sender {
    transport: HttpTransport,
    store: InstallationStore,
    timer: Arc<dyn Timer>,
    rng: Box<dyn RandomSource>,
    last_request_at: Option<i64>,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("store", &self.store)
            .field("last_request_at", &self.last_request_at)
            .finish_non_exhaustive()
    }
}

impl Sender {
    /// A sender over `store`'s credential and log.
    pub fn new(
        transport: HttpTransport,
        store: InstallationStore,
        timer: Arc<dyn Timer>,
        rng: Box<dyn RandomSource>,
    ) -> Self {
        Self {
            transport,
            store,
            timer,
            rng,
            last_request_at: None,
        }
    }

    /// The state directory.
    pub fn store(&self) -> &InstallationStore {
        &self.store
    }

    /// The gate's verdict with the consent receipt in the installation file.
    /// An unreadable file is no consent.
    pub fn decide(&self, gate: &ConsentGate) -> GateDecision {
        let record = self.store.load().ok().flatten();
        gate.decide(record.as_ref().map(|record| &record.consent))
    }

    /// One cycle: wait for the end of the current hour, close the outbox's
    /// window, wait a random 0-10 minutes, then [`Sender::drain`] under the
    /// gate's verdict at that moment.
    pub async fn run_cycle(&mut self, outbox: &Mutex<Outbox>, gate: &ConsentGate) -> DrainSummary {
        self.run_cycle_with(outbox, &|| gate.clone()).await
    }

    /// [`Sender::run_cycle`] with the gate built by `gate_source` at the
    /// moment of deciding, after both waits, rather than before them: the
    /// daemon (BI5b) rebuilds the gate from the configuration layers and the
    /// pinned keys each cycle, so an administrator's force-off, a kill switch
    /// or `ah breakage-reports disable` that happened during the up to 70
    /// minutes of waiting is honoured by this cycle.
    pub async fn run_cycle_with(
        &mut self,
        outbox: &Mutex<Outbox>,
        gate_source: &(dyn Fn() -> ConsentGate + Send + Sync),
    ) -> DrainSummary {
        let now = self.timer.now_unix();
        let boundary = hour_start(now).saturating_add(WINDOW_SECONDS);
        self.timer.sleep(seconds_until(now, boundary)).await;
        if let Ok(mut outbox) = outbox.lock() {
            outbox.close_elapsed();
        }
        let delay = self.rng.up_to(FLUSH_DELAY_MAX_SECONDS);
        self.timer.sleep(delay).await;
        let decision = self.decide(&gate_source());
        self.drain(outbox, &decision).await
    }

    /// Hand every unsent report in `outbox` to the service, as `decision`
    /// allows: nothing at all when it is off (the reports stay queued for
    /// `preview`), a `dry_run` log line each in dry-run, requests only when it
    /// says [`GateMode::Send`].
    ///
    /// The outbox lock is held only to take one report at a time, never
    /// across a wait, so events keep arriving while a report is retried.
    pub async fn drain(&mut self, outbox: &Mutex<Outbox>, decision: &GateDecision) -> DrainSummary {
        let mut summary = DrainSummary::new(decision.mode());
        let Ok(dropped) = outbox.lock().map(|mut outbox| outbox.take_dropped()) else {
            return summary;
        };
        if let GateMode::Off(_) = decision.mode() {
            // Off is off: not even the queue-full drops are logged.
            return summary;
        }
        for report in dropped {
            self.log(&mut summary, &LogOutcome::DroppedQueueFull, &report);
            summary.dropped += 1;
        }
        if decision.mode() == GateMode::DryRun {
            while let Some(report) = pop(outbox) {
                self.log(&mut summary, &LogOutcome::DryRun, &report);
                summary.dry_run += 1;
            }
            return summary;
        }

        // GateMode::Send: the gate found a consent receipt, so there is an
        // installation file; read the token from it now.
        let Some(endpoints) = decision.endpoints() else {
            return summary;
        };
        let mut record = match self.store.load() {
            Ok(Some(record)) => record,
            Ok(None) | Err(_) => {
                summary.stopped = Some(StoppedReason::InstallationCredentialMissing);
                return summary;
            }
        };
        if let Some(reason) = record.stopped {
            summary.stopped = Some(reason);
            return summary;
        }
        while let Some(report) = pop(outbox) {
            match self.send_one(&mut summary, &mut record, endpoints, decision, &report).await {
                SendOutcome::Delivered(_) => summary.delivered += 1,
                SendOutcome::Dropped(_) => summary.dropped += 1,
                SendOutcome::Stopped(reason) => {
                    summary.dropped += 1;
                    summary.stopped = Some(reason);
                    break;
                }
                SendOutcome::Withdrawn => {
                    summary.withdrawn = true;
                    break;
                }
            }
        }
        summary
    }

    /// Send one report until it is delivered, dropped or sending stops.
    async fn send_one(
        &mut self,
        summary: &mut DrainSummary,
        record: &mut InstallationRecord,
        endpoints: &Endpoints,
        decision: &GateDecision,
        report: &ValidatedReport,
    ) -> SendOutcome {
        if !decision.subsystems().allows(&report.report().subsystem) {
            return self.drop_with(
                summary,
                LogOutcome::dropped("subsystem_not_allowed"),
                report,
            );
        }
        let Ok(bytes) = report.to_json_bytes() else {
            return SendOutcome::Dropped(LogOutcome::dropped("serialization_failed"));
        };
        // Pre-flight at send time: the same validator the service runs, with
        // the time of sending (a report held over a long suspend ages out).
        let first_attempt = self.timer.now_unix();
        if let Err(rejection) = validate_report_at(&bytes, first_attempt) {
            return self.drop_with(
                summary,
                LogOutcome::dropped(rejection.reason().as_str()),
                report,
            );
        }

        let mut retry: u32 = 0;
        let mut reregistered = false;
        loop {
            // A retry can run for a day; the operator may have opted out in
            // the meantime.
            if !self.still_installed(&record.token) {
                return SendOutcome::Withdrawn;
            }
            self.space_requests().await;
            summary.requests += 1;
            let answer = self
                .transport
                .post_json(endpoints.reports(), Some(&record.token), bytes.clone())
                .await;
            let verdict = match answer {
                Err(_) => Verdict::Wait(backoff_delay(retry, self.rng.as_mut())),
                Ok(answer) => self.verdict(&answer, retry, reregistered),
            };
            // Opted out while the request was in flight: nothing more is
            // logged, written or requested (in particular no re-registration,
            // which would create a new service-side installation).
            if !self.still_installed(&record.token) {
                return SendOutcome::Withdrawn;
            }
            let wait = match verdict {
                Verdict::Deliver(outcome) => {
                    self.log(summary, &outcome, report);
                    return SendOutcome::Delivered(outcome);
                }
                Verdict::Drop(outcome) => return self.drop_with(summary, outcome, report),
                Verdict::Stop(reason, outcome) => {
                    self.log(summary, &outcome, report);
                    record.stopped = Some(reason);
                    // A failed save still stops this process; a restart would
                    // then cost one more refused request.
                    let _ = self.store.save(record);
                    return SendOutcome::Stopped(reason);
                }
                Verdict::Reregister => {
                    reregistered = true;
                    self.space_requests().await;
                    summary.requests += 1;
                    match register_installation(&self.transport, endpoints).await {
                        Ok(token) => {
                            if !self.still_installed(&record.token) {
                                // Opted out during the request: the new
                                // installation is left to the 180-day idle
                                // rule rather than written back.
                                return SendOutcome::Withdrawn;
                            }
                            record.token = token;
                            // Kept in memory even if the save fails; the
                            // orphaned registration is removed by the
                            // service's 180-day idle rule.
                            let _ = self.store.save(record);
                            continue;
                        }
                        Err(RegistrationError::Refused {
                            status,
                            retry_after,
                        }) if status == 429 || status == 503 || status >= 500 => {
                            // Transient: try the report (and so the
                            // registration) again later.
                            reregistered = false;
                            retry_after
                                .map(retry_after_wait)
                                .unwrap_or_else(|| backoff_delay(retry, self.rng.as_mut()))
                        }
                        Err(RegistrationError::Unreachable) => {
                            reregistered = false;
                            backoff_delay(retry, self.rng.as_mut())
                        }
                        Err(
                            RegistrationError::Refused { .. } | RegistrationError::MalformedToken,
                        ) => {
                            if !self.still_installed(&record.token) {
                                return SendOutcome::Withdrawn;
                            }
                            let reason = StoppedReason::InstallationUnknown;
                            self.log(summary, &LogOutcome::dropped(reason.as_str()), report);
                            record.stopped = Some(reason);
                            let _ = self.store.save(record);
                            return SendOutcome::Stopped(reason);
                        }
                    }
                }
                Verdict::Wait(seconds) => seconds,
            };
            let elapsed =
                u64::try_from(self.timer.now_unix().saturating_sub(first_attempt)).unwrap_or(0);
            if elapsed.saturating_add(wait) > RETRY_BUDGET_SECONDS {
                return self.drop_with(summary, LogOutcome::RetryExhausted, report);
            }
            retry = retry.saturating_add(1);
            self.timer.sleep(wait).await;
        }
    }

    /// Whether the installation file still holds `token`, not stopped, with
    /// a receipt for the current consent text. An unreadable file is not.
    fn still_installed(&self, token: &InstallationToken) -> bool {
        matches!(
            self.store.load(),
            Ok(Some(current))
                if current.token == *token
                    && current.stopped.is_none()
                    && current.consent.is_current()
        )
    }

    /// The action for one answer to a report.
    fn verdict(&mut self, answer: &Answer, retry: u32, reregistered: bool) -> Verdict {
        let reason = answer.problem_reason();
        let reason_or_status =
            || reason.clone().unwrap_or_else(|| format!("http_{}", answer.status));
        match answer.status {
            202 => Verdict::Deliver(
                if answer.string_member("disposition").as_deref() == Some("duplicate") {
                    LogOutcome::Duplicate
                } else {
                    LogOutcome::Accepted
                },
            ),
            400 | 410 | 413 | 415 | 422 => Verdict::Drop(LogOutcome::dropped(&reason_or_status())),
            401 => {
                let stopped = match reason.as_deref() {
                    Some("installation_unknown") if !reregistered => return Verdict::Reregister,
                    Some("installation_unknown") => StoppedReason::InstallationUnknown,
                    Some("installation_credential_missing") => {
                        StoppedReason::InstallationCredentialMissing
                    }
                    _ => StoppedReason::InstallationCredentialInvalid,
                };
                Verdict::Stop(stopped, LogOutcome::dropped(stopped.as_str()))
            }
            403 => Verdict::Stop(
                StoppedReason::InstallationRevoked,
                LogOutcome::dropped(&reason_or_status()),
            ),
            429 | 503 => Verdict::Wait(
                answer
                    .retry_after
                    .map(retry_after_wait)
                    .unwrap_or_else(|| backoff_delay(retry, self.rng.as_mut())),
            ),
            500..=599 => Verdict::Wait(backoff_delay(retry, self.rng.as_mut())),
            // Anything else (a redirect, which is not followed; 404 from a
            // wrong endpoint; an unexpected success) will not improve by
            // resending the same bytes.
            _ => Verdict::Drop(LogOutcome::dropped(&reason_or_status())),
        }
    }

    /// Wait until [`MIN_REQUEST_SPACING_SECONDS`] after the previous request
    /// started, then mark this one as started.
    async fn space_requests(&mut self) {
        let now = self.timer.now_unix();
        if let Some(last) = self.last_request_at {
            let ready = last.saturating_add(MIN_REQUEST_SPACING_SECONDS as i64);
            self.timer.sleep(seconds_until(now, ready)).await;
        }
        self.last_request_at = Some(self.timer.now_unix());
    }

    fn drop_with(
        &mut self,
        summary: &mut DrainSummary,
        outcome: LogOutcome,
        report: &ValidatedReport,
    ) -> SendOutcome {
        self.log(summary, &outcome, report);
        SendOutcome::Dropped(outcome)
    }

    fn log(&self, summary: &mut DrainSummary, outcome: &LogOutcome, report: &ValidatedReport) {
        let written = report.to_json_bytes().ok().is_some_and(|bytes| {
            self.store.log().append(self.timer.now_unix(), outcome, &bytes).is_ok()
        });
        if !written {
            summary.log_failures += 1;
        }
    }
}

/// The oldest unsent report, holding the lock only for the pop.
fn pop(outbox: &Mutex<Outbox>) -> Option<ValidatedReport> {
    outbox.lock().ok()?.pop_unsent()
}

/// The non-negative number of seconds from `now` to `then`.
fn seconds_until(now: i64, then: i64) -> u64 {
    u64::try_from(then.saturating_sub(now)).unwrap_or(0)
}

/// Why a registration did not yield a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RegistrationError {
    /// No answer from the service.
    #[error("the breakage ingest service could not be reached")]
    Unreachable,
    /// The service answered something other than `201`.
    #[error("the breakage ingest service refused the registration (HTTP {status})")]
    Refused {
        /// The status.
        status: u16,
        /// Its `Retry-After`, if any.
        retry_after: Option<u64>,
    },
    /// The `201` body held no well-formed token.
    #[error("the breakage ingest service answered without a well-formed token")]
    MalformedToken,
}

/// Register a new installation (`POST …/installations` with
/// `{ "schema_version": 1 }` and nothing else) and return its token, which
/// the service shows only once. `ah breakage-reports enable` (BI5b) stores it
/// with the consent receipt; the sender calls it to re-register after
/// `installation_unknown`.
pub async fn register_installation(
    transport: &HttpTransport,
    endpoints: &Endpoints,
) -> Result<InstallationToken, RegistrationError> {
    let body = format!("{{\"schema_version\":{SCHEMA_VERSION}}}").into_bytes();
    let answer = transport
        .post_json(endpoints.installations(), None, body)
        .await
        .map_err(|_| RegistrationError::Unreachable)?;
    if answer.status != 201 {
        return Err(RegistrationError::Refused {
            status: answer.status,
            retry_after: answer.retry_after,
        });
    }
    answer
        .string_member("token")
        .and_then(|token| InstallationToken::parse(&token).ok())
        .ok_or(RegistrationError::MalformedToken)
}

/// Why the service-side installation was not deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotDeletedReason {
    /// There was no (readable) local credential to authenticate with.
    NoCredential,
    /// No usable trusted endpoint.
    NoEndpoint,
    /// The service could not be reached.
    Unreachable,
    /// The service answered this status.
    Refused(u16),
}

/// What became of the service-side installation on opt-out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceDeletion {
    /// Deleted (or already gone).
    Deleted,
    /// Not deleted; the service removes it after 180 days without a report.
    NotDeleted(NotDeletedReason),
}

/// What [`opt_out`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptOutReport {
    /// Whether there was a local installation file (now deleted).
    pub credential_removed: bool,
    /// Whether the local log was deleted.
    pub log_removed: bool,
    /// The service side.
    pub service: ServiceDeletion,
}

/// Opt out (spec § Retention and deletion): delete the installation file
/// (and, unless `keep_log`, the local log) **first**, then ask the service to
/// delete the installation with the token read beforehand.
///
/// The order is the point: the local credential is gone even when the service
/// cannot be reached (or the process dies mid-request), and the service-side
/// row is then left to the 180-day idle rule, which the caller reports
/// ("the service-side installation was not deleted"). Setting
/// `breakage-reports.enabled = false` is the caller's (BI5b) configuration
/// write. `endpoints` is `None` to skip the request (no trusted endpoint, or a
/// caller that must not make one).
pub async fn opt_out(
    store: &InstallationStore,
    transport: &HttpTransport,
    endpoints: Option<&Endpoints>,
    keep_log: bool,
) -> Result<OptOutReport, StateError> {
    // A file that cannot be read or parsed (malformed, not a regular file,
    // unreadable) holds no usable token, and is deleted all the same: the
    // local deletion must not depend on the file being intact.
    let token = store.load().ok().flatten().map(|record| record.token);
    let credential_removed = store.delete()?;
    if !keep_log {
        store.log().delete()?;
    }
    let service = match (token, endpoints) {
        (None, _) => ServiceDeletion::NotDeleted(NotDeletedReason::NoCredential),
        (Some(_), None) => ServiceDeletion::NotDeleted(NotDeletedReason::NoEndpoint),
        (Some(token), Some(endpoints)) => {
            match transport.delete(endpoints.installation_self(), &token).await {
                Err(_) => ServiceDeletion::NotDeleted(NotDeletedReason::Unreachable),
                Ok(answer) if (200..300).contains(&answer.status) => ServiceDeletion::Deleted,
                // Already deleted by the idle rule: the outcome the operator
                // asked for.
                Ok(answer)
                    if answer.status == 401
                        && answer.problem_reason().as_deref() == Some("installation_unknown") =>
                {
                    ServiceDeletion::Deleted
                }
                Ok(answer) => ServiceDeletion::NotDeleted(NotDeletedReason::Refused(answer.status)),
            }
        }
    };
    Ok(OptOutReport {
        credential_removed,
        log_removed: !keep_log,
        service,
    })
}
