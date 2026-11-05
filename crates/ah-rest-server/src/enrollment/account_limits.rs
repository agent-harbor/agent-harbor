// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server half of an enrolled executor's account-limit reports
//! (`specs/Account-Limits-Dashboard.md` § Multi-device synchronization,
//! "Executor → server"; milestone AL17 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! An executor reports the limit observations its sessions' proxies recorded
//! over its SVID-authenticated QUIC connection
//! ([`ah_executor_control_proto::account_limits`]). The gateway that
//! terminates the connection (`ah-cli`'s `agent::access_point`) hands each
//! report here with the identity it proved from the SVID, and sends the
//! answer back on the report's stream.
//!
//! The batch is stored exactly as a batch posted to
//! `POST /api/v1/account-limits/observations:batch` is
//! ([`crate::handlers::account_limits::store_ingest_batch`]): in one
//! transaction, acknowledged only after the commit, with the executor's clock
//! skew estimated per device, and a replayed observation id stored once. The
//! device is the SVID's executor, `executor:<executor id>`
//! ([`executor_device_id`]); the payload names none, and a report
//! whose own `executor_id` claim differs from the SVID is refused and audited.
//! Every refusal carries only a fixed code; the reason is logged to the
//! `ah_audit` target, never told to the peer.
//!
//! From milestone AL39 a report may also carry the credential facts of the
//! credentials the executor holds (`facts`), stored under the same device in
//! the batch's transaction; one carrying a roster or a device status is
//! refused `bad_request` and stores nothing (an executor holds no registry
//! and shows no dashboard).

use ah_executor_control_proto::account_limits::{
    AccountLimitObservationsRefused, AccountLimitObservationsReported, BAD_REQUEST_CODE,
    EXECUTOR_MISMATCH_CODE, INTERNAL_CODE, ReportAccountLimitObservations, UNAVAILABLE_CODE,
};
use ah_local_db::Database;

use crate::error::ServerError;
use crate::handlers::account_limits::{IngestTarget, store_ingest_batch};

/// The device an enrolled executor's observations are stored under:
/// `executor:<executor id>`, as the remote proxy's are under
/// `proxy:<service token id>` (spec § Multi-device synchronization, "Who
/// observes").
///
/// Never the bare executor id (AL17 review): a named REST client binds the
/// device id its `X-AH-Device-Id` header names on first use (AL16), and an
/// executor id may be a well-formed REST device id (lowercase hex). Under the
/// bare id, a client that bound it first would share the executor's device:
/// its numbering, its skew estimate and its rows. The colon makes this id one
/// that no REST client can name.
pub fn executor_device_id(executor_id: &str) -> String {
    format!("executor:{executor_id}")
}

/// Store one executor report and answer it.
///
/// `executor_id` and `org_id` are the connection's SVID-proven identity;
/// `database` is the gateway's store (`None`: a gateway without one, which
/// stores nothing and says so).
pub async fn report_executor_observations(
    database: Option<&Database>,
    executor_id: &str,
    org_id: &str,
    report: &ReportAccountLimitObservations,
) -> Result<AccountLimitObservationsReported, AccountLimitObservationsRefused> {
    let refuse = |code: &str, reason: &str| {
        tracing::warn!(
            target: "ah_audit",
            event = "account_limits_executor_report_refused",
            executor_id = %executor_id,
            org_id = %org_id,
            code,
            reason,
            "refused an executor's account-limit report"
        );
        AccountLimitObservationsRefused::new(code)
    };
    if report.executor_id != executor_id {
        return Err(refuse(
            EXECUTOR_MISMATCH_CODE,
            "the report names another executor than the connection's SVID",
        ));
    }
    let Some(database) = database else {
        return Err(refuse(UNAVAILABLE_CODE, "this gateway has no database"));
    };
    let batch: ah_rest_api_contract::AccountLimitObservationsBatch =
        match serde_json::from_value(report.batch.clone()) {
            Ok(batch) => batch,
            Err(_) => return Err(refuse(BAD_REQUEST_CODE, "the batch does not decode")),
        };
    let target = IngestTarget::executor(org_id, executor_id);
    match store_ingest_batch(database, &target, batch).await {
        Ok(Ok(ack)) => Ok(AccountLimitObservationsReported {
            acked_through_seq: ack.acked_through_seq,
            clock_skew_ms: ack.clock_skew_ms,
            accepted: ack.accepted,
        }),
        // The executor restarted its numbering (a lost or restored database):
        // it renumbers above the server's sequence and reports again. The
        // store already audited the conflict.
        Ok(Err(conflict)) => Err(AccountLimitObservationsRefused::local_seq_conflict(
            conflict.resume_after_seq,
        )),
        Err(ServerError::BadRequest(detail)) => Err(refuse(BAD_REQUEST_CODE, &detail)),
        Err(error) if login_may_not_store(&error) => Err(refuse(
            UNAVAILABLE_CODE,
            "this gateway's database login may not store account limits",
        )),
        Err(error) => Err(refuse(INTERNAL_CODE, &error.to_string())),
    }
}

/// Whether `error` says the gateway's database login cannot reach the
/// account-limit tables at all
/// ([`crate::account_limits::login_cannot_reach_tables`]).
///
/// A hosted executor gateway runs as `ah_executor_gateway`, which holds only
/// the gateway control plane (`specs/Hosted-Tenant-Isolation.md`), and the
/// account-limit tables are unserved on a hosted server
/// (`ah-migrate`'s `UNSERVED_TENANT_TABLES`). Such a gateway stores no report,
/// on any attempt, so it answers `unavailable` (the executor then stops
/// asking on that connection) rather than `internal` (retried every round).
fn login_may_not_store(error: &ServerError) -> bool {
    matches!(
        error,
        ServerError::Database(database)
            if crate::account_limits::login_cannot_reach_tables(database)
    )
}
