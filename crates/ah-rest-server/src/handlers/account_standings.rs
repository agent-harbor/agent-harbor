// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/account-limits/standings`: the hub's side of the
//! exchange of account standing records (`specs/Account-Onboarding.md`
//! § "`ah accounts disable` and `ah accounts enable`", § Synchronised;
//! `MAS-AREQ8` and `MAS-INV29` of `specs/Credentials-Management.md`).
//!
//! A device sends every non-default record of its registry
//! (`ah_credentials::standing::share_standings`); the hub merges each into
//! its database by the record's one merge rule
//! (`ah_local_db::AccountStandingStore`) and answers every record it
//! stores, which the device merges back. The hub keeps nothing in memory:
//! the answer is a read of the rows. It lies under the account-limits data
//! endpoint (`crate::data_auth`), whose credential a synchronizing device
//! already holds, and is mounted on the open server only, like the other
//! account-limits routes (`account_standings` is one of the real-hosted
//! posture's unserved tenant tables).

use ah_domain_types::account_standing::{
    ACCOUNT_STANDINGS_MAX_RECORDS, AccountStandingRecord, AccountStandingsExchange,
};
use ah_local_db::{AccountStandingStore, TenantContext};
use axum::{Extension, Json, extract::State};

use crate::{ServerResult, error::ServerError, state::AppState};

/// Why `record` may not be stored, if it may not: the hub stores what the
/// library would write, and nothing a device could not have written.
fn refusal(record: &AccountStandingRecord) -> Option<String> {
    let id = &record.account_id;
    let Some((agent, name)) = id.split_once(':') else {
        return Some(format!("{id:?} is not an account id (`<agent>:<name>`)"));
    };
    if agent.is_empty() || name.is_empty() {
        return Some(format!("{id:?} is not an account id (`<agent>:<name>`)"));
    }
    let standing = &record.standing;
    if standing.source.is_none() || standing.since_ms <= 0 {
        return Some(format!(
            "{id}: a record names its source and a positive since_ms"
        ));
    }
    match ah_credentials::standing::normalize_standing_detail(&standing.detail) {
        Ok(detail) if detail == standing.detail => None,
        Ok(_) => Some(format!("{id}: the detail is not trimmed")),
        // The refusal names the rule, never the detail's text.
        Err(error) => Some(format!("{id}: {error}")),
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/account-limits/standings",
    request_body = ah_domain_types::account_standing::AccountStandingsExchange,
    responses(
        (status = 200, description = "Every standing record the hub stores, after merging the posted ones; never a secret", body = ah_domain_types::account_standing::AccountStandingsExchange),
        (status = 400, description = "A record that is not storable (no source, a detail that is too long, not one line or looks like a secret, more than 2000 records); nothing is stored"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`")
    ),
    tag = "account-limits"
)]
/// Merge the posted standing records into the hub's database and answer
/// every record it stores (spec § Synchronised: the later `since` wins, on
/// an equal `since` the non-active state).
pub async fn exchange_account_standings(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(posted): Json<AccountStandingsExchange>,
) -> ServerResult<Json<AccountStandingsExchange>> {
    if posted.records.len() > ACCOUNT_STANDINGS_MAX_RECORDS {
        return Err(ServerError::BadRequest(format!(
            "at most {ACCOUNT_STANDINGS_MAX_RECORDS} standing records per exchange"
        )));
    }
    // All or nothing: one bad record refuses the exchange before any write.
    if let Some(reason) = posted.records.iter().find_map(refusal) {
        return Err(ServerError::BadRequest(reason));
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let records = AccountStandingStore::new(state.db.pool())
        .exchange(tenant.org_id().as_str(), &posted.records, now_ms)
        .await?;
    Ok(Json(AccountStandingsExchange { records }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sub_session_workspace::tests::TestLog;
    use ah_domain_types::account_standing::{AccountStanding, StandingSource, StandingState};

    fn record(account_id: &str, detail: &str) -> AccountStandingRecord {
        AccountStandingRecord {
            account_id: account_id.to_string(),
            standing: AccountStanding {
                state: StandingState::PaymentExpired,
                detail: detail.to_string(),
                since_ms: 1,
                source: Some(StandingSource::Operator),
                actor: "dev/alice".to_string(),
            },
        }
    }

    #[test]
    fn only_records_the_library_could_write_are_stored() {
        let mut log = TestLog::new("account_standings_refusal");
        assert_eq!(refusal(&record("claude:work", "card expired")), None);
        let mut refused = |record: &AccountStandingRecord| {
            let refusal = refusal(record);
            log.record(format!("{}: {refusal:?}", record.account_id));
            refusal
        };
        assert!(refused(&record("work", "")).is_some());
        assert!(refused(&record("claude:", "")).is_some());
        assert!(refused(&record("claude:work", "two\nlines")).is_some());
        assert!(refused(&record("claude:work", " padded")).is_some());
        let secret = refused(&record("claude:work", "password = hunter2now")).expect("refused");
        assert!(
            !secret.contains("hunter2"),
            "the refusal never echoes the detail"
        );
        let mut sourceless = record("claude:work", "");
        sourceless.standing.source = None;
        assert!(refused(&sourceless).is_some());
    }
}
