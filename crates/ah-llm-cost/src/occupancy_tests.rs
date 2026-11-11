// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of context occupancy (LRC-AREQ3). No mocks: the records are
//! typed usage records as the live feed delivers them, measured against the
//! built-in price table.

use super::*;
use crate::live_usage::{RequestRole, UsageLedger, UsageRecord, UsageSource};
use ah_domain_types::TokenUsage;

/// An Anthropic usage record: `input` uncached, `read` from the cache,
/// `write` written to it, `output` generated.
fn record(
    id: &str,
    role: RequestRole,
    model: &str,
    [input, read, write, output]: [u64; 4],
    completed_at_ms: u64,
) -> UsageRecord {
    UsageRecord {
        request_id: id.to_string(),
        role,
        model: model.to_string(),
        usage: Some(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(write),
            output_tokens: Some(output),
            ..TokenUsage::default()
        }),
        estimated: false,
        source: UsageSource::LocalProxy,
        account: None,
        window_headers: None,
        provider_host: None,
        started_at_ms: completed_at_ms.saturating_sub(1),
        completed_at_ms,
        first_usage_at_ms: 0,
    }
}

fn table() -> PriceTable {
    PriceTable::builtin().expect("builtin table")
}

fn ledger(records: impl IntoIterator<Item = UsageRecord>) -> UsageLedger {
    let mut ledger = UsageLedger::new();
    for record in records {
        ledger.ingest(record);
    }
    ledger
}

#[test]
fn windows_come_from_the_price_table_with_1m_variants_and_a_200k_default() {
    let table = table();
    let window = |model: &str| table.context_window(model);
    assert_eq!(
        window("claude-opus-5-5"),
        ContextWindow {
            tokens: 1_000_000,
            basis: WindowBasis::Catalog
        }
    );
    assert_eq!(
        window("claude-sonnet-4-5-20250929"),
        ContextWindow {
            tokens: 200_000,
            basis: WindowBasis::Catalog
        }
    );
    // The `[1m]` variant of a 200K model.
    assert_eq!(
        window("claude-sonnet-4-5[1m]"),
        ContextWindow {
            tokens: 1_000_000,
            basis: WindowBasis::OneMillionVariant
        }
    );
    assert_eq!(window("sonnet[1M]").basis, WindowBasis::OneMillionVariant);
    // A model the table has no window for, and one it does not know.
    for unknown in ["gpt-5.5", "some-new-model", ""] {
        assert_eq!(
            window(unknown),
            ContextWindow {
                tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                basis: WindowBasis::Default
            },
            "{unknown}"
        );
    }
}

#[test]
fn every_anthropic_row_has_a_cited_context_window() {
    let table = table();
    let anthropic = table
        .providers
        .iter()
        .find(|provider| provider.id == "anthropic")
        .expect("anthropic block");
    assert!(anthropic.extra.contains_key("context_window_source"));
    for model in &anthropic.models {
        assert!(model.context_window.is_some(), "{}", model.id);
    }
}

#[test]
fn a_zero_context_window_is_refused() {
    let source = crate::prices::BUILTIN_PRICE_TABLE.replacen(
        "context_window = 1000000",
        "context_window = 0",
        1,
    );
    assert!(PriceTable::from_toml_str(&source).is_err());
}

#[test]
fn occupancy_is_the_last_main_request_not_a_sum_and_ignores_other_roles() {
    let table = table();
    let model = "claude-sonnet-4-5";
    // Two main turns on a 200K model. Summed, the turns would read
    // (2_000 + 30_000 + 8_000 + 1_000) + (1_000 + 40_000 + 2_000 + 1_000)
    // = 85_000, 43%; the last request alone is 44_000, 22%.
    let mut ledger = ledger([
        record(
            "m1",
            RequestRole::Main,
            model,
            [2_000, 30_000, 8_000, 1_000],
            10,
        ),
        record(
            "m2",
            RequestRole::Main,
            model,
            [1_000, 40_000, 2_000, 1_000],
            20,
        ),
    ]);
    let occupancy = context_occupancy(&ledger, &table).expect("occupancy");
    assert_eq!(occupancy.request_id, "m2");
    assert_eq!(occupancy.tokens, 44_000);
    assert_eq!(occupancy.percent, 22);
    assert_eq!(occupancy.breakdown.cache_read, 40_000);
    assert_eq!(occupancy.breakdown.cache_write(), 2_000);
    assert_eq!(occupancy.breakdown.uncached_input, 1_000);

    // A larger subagent request and an auxiliary one after it change nothing.
    ledger.ingest(record(
        "s1",
        RequestRole::Subagent,
        model,
        [5_000, 150_000, 0, 9_000],
        30,
    ));
    ledger.ingest(record(
        "a1",
        RequestRole::Auxiliary,
        model,
        [500, 0, 0, 20],
        40,
    ));
    let occupancy = context_occupancy(&ledger, &table).expect("occupancy");
    assert_eq!(
        (occupancy.request_id.as_str(), occupancy.percent),
        ("m2", 22)
    );

    // A main request that reported no usage does not replace the last one.
    let mut no_usage = record("m3", RequestRole::Main, model, [0; 4], 50);
    no_usage.usage = None;
    ledger.ingest(no_usage);
    assert_eq!(
        context_occupancy(&ledger, &table).expect("occupancy").request_id,
        "m2"
    );
}

#[test]
fn occupancy_drops_after_a_compaction_and_lists_it() {
    let table = table();
    let model = "claude-sonnet-4-5";
    let mut ledger = ledger([
        record(
            "m1",
            RequestRole::Main,
            model,
            [1_000, 150_000, 9_000, 2_000],
            10,
        ),
        record(
            "c1",
            RequestRole::Compaction,
            model,
            [1_000, 160_000, 0, 6_000],
            20,
        ),
    ]);
    // The compaction itself does not change it.
    assert_eq!(
        context_occupancy(&ledger, &table).expect("occupancy").percent,
        81
    );
    let listed = compactions(&ledger, &table);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].before.as_ref().map(|o| o.percent), Some(81));
    assert!(listed[0].after.is_none());

    // The first main request after it is the new occupancy.
    ledger.ingest(record(
        "m2",
        RequestRole::Main,
        model,
        [3_000, 0, 12_000, 1_000],
        30,
    ));
    let occupancy = context_occupancy(&ledger, &table).expect("occupancy");
    assert_eq!(
        (occupancy.request_id.as_str(), occupancy.percent),
        ("m2", 8)
    );
    let listed = compactions(&ledger, &table);
    assert_eq!(
        listed[0].after.as_ref().map(|o| o.request_id.as_str()),
        Some("m2")
    );
}

#[test]
fn completion_time_orders_requests_not_arrival() {
    let table = table();
    let model = "claude-sonnet-4-5";
    // The later request's record arrived first.
    let ledger = ledger([
        record("m2", RequestRole::Main, model, [1_000, 0, 0, 0], 20),
        record("m1", RequestRole::Main, model, [9_000, 0, 0, 0], 10),
    ]);
    assert_eq!(
        context_occupancy(&ledger, &table).expect("occupancy").request_id,
        "m2"
    );
}

#[test]
fn a_1m_window_and_no_main_request() {
    let table = table();
    let ledger = ledger([record(
        "m1",
        RequestRole::Main,
        "claude-opus-5-5",
        [1_000, 300_000, 0, 4_000],
        1,
    )]);
    let occupancy = context_occupancy(&ledger, &table).expect("occupancy");
    assert_eq!(occupancy.window.tokens, 1_000_000);
    assert_eq!(occupancy.percent, 31);
    let only_subagent = self::ledger([record(
        "s1",
        RequestRole::Subagent,
        "claude-opus-5-5",
        [1, 1, 1, 1],
        1,
    )]);
    assert!(context_occupancy(&only_subagent, &table).is_none());
}

#[test]
fn percent_rounds_and_saturates() {
    assert_eq!(occupancy_percent(0, 200_000), 0);
    assert_eq!(occupancy_percent(999, 200_000), 0);
    assert_eq!(occupancy_percent(1_000, 200_000), 1);
    assert_eq!(occupancy_percent(199_000, 200_000), 100);
    assert_eq!(occupancy_percent(500_000, 200_000), 100);
    assert_eq!(occupancy_percent(5, 0), 0);
}
