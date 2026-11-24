// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub keeps one latest binding per account (milestone EWS10 of
//! `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Push: every collection point to the
//! hub", "Bindings (EWS10 …)").
//!
//! A remote proxy's bindings are posted to a real `ah-rest-server` hub
//! (`RestHarness`: the real ingest route, the real proxy credential check, the
//! real `AccountLimitStore` and migrations over a real database) with a
//! service token carrying `account-limits:write`, and the stored rows are read
//! back through the real store.
//!
//! # Mocks
//!
//! None (the milestone's `allowed_mocks`: "none (the real store and
//! migration)"). Every account and token is an invented fixture.

#[path = "support/binding_hub.rs"]
mod binding_hub;

use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID};
use binding_hub::{Log, bindings_batch, now_ms, start_hub, upload};

/// Several accounts, three uploads each, sent in an order where the newest
/// record of one account arrives first, another's an older replay after its
/// newest, and a third's an exact replay: each account ends with exactly one
/// row, holding its newest record, and no history row is written.
#[tokio::test]
async fn test_hub_keeps_one_row_per_account_and_the_newest_wins() {
    let mut log = Log::new("test_hub_keeps_one_row_per_account_and_the_newest_wins");
    let hub = start_hub().await;
    let (proxy, proxy_device) = hub.proxy_token("account-limits:write").await;
    let base = now_ms() - 60_000;
    let (a, b, c) = ("claude:account-A", "codex:account-B", "claude:account-C");
    let history_before = hub.count("account_limit_observations").await;

    // Three rounds, one element per account each (a batch names an account at
    // most once). Account A's records arrive newest first (out of order);
    // B's in order with an older replay last; C's in order with an exact
    // replay of its newest last.
    let rounds = [
        vec![
            upload(a, "policy", true, base + 300),
            upload(b, "only_account", false, base + 100),
            upload(c, "policy", false, base + 100),
        ],
        vec![
            upload(a, "load_fallback", false, base + 200),
            upload(b, "policy", true, base + 300),
            upload(c, "load_fallback", true, base + 300),
        ],
        vec![
            upload(a, "only_account", false, base + 100),
            upload(b, "load_fallback", false, base + 200),
            upload(c, "load_fallback", true, base + 300),
        ],
    ];
    // Vacuity guard: at least three accounts, three uploads each, and at
    // least one account whose uploads are not in `at_ms` order.
    assert!(rounds.len() >= 3 && rounds.iter().all(|round| round.len() >= 3));
    let a_times: Vec<i64> = rounds.iter().map(|round| round[0].at_ms).collect();
    assert!(
        a_times.windows(2).any(|pair| pair[1] < pair[0]),
        "{a_times:?}"
    );

    for (n, round) in rounds.iter().enumerate() {
        let (status, answer) = hub.post(&proxy, &bindings_batch(now_ms(), round.clone())).await;
        log.note(format!("round {n}: {status} {answer}"));
        assert_eq!(status, 200, "round {n}: {answer}");
        let ack: ah_rest_api_contract::AccountLimitObservationsAck =
            serde_json::from_str(&answer).expect("an acknowledgement");
        assert_eq!(
            ack.accepted,
            ["bindings"],
            "round {n}: the ack names the bindings"
        );
    }

    let rows = AccountLimitStore::new(hub.db().pool())
        .latest_bindings(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the stored bindings");
    log.note(format!("stored: {rows:?}"));
    let stored: Vec<(&str, &str, bool, i64)> = rows
        .iter()
        .map(|row| {
            (
                row.account_id.as_str(),
                row.reason.as_str(),
                row.reset_ordering_decided,
                row.at_ms,
            )
        })
        .collect();
    assert_eq!(
        stored,
        // Ordered by account id, as the store reads them.
        vec![
            (a, "policy", true, base + 300),
            (c, "load_fallback", true, base + 300),
            (b, "policy", true, base + 300),
        ],
        "exactly one row per account, each the newest record"
    );
    assert!(
        rows.iter().all(|row| row.device_id == proxy_device),
        "{rows:?}"
    );
    assert_eq!(
        hub.count("account_limit_latest_bindings").await,
        3,
        "one row per account in the whole table"
    );
    assert_eq!(
        hub.count("account_limit_observations").await,
        history_before,
        "no history row was written"
    );
}
