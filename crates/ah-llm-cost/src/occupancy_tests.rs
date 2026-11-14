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
        context_window_tokens: None,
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

// ---------------------------------------------------------------------------
// The effective window (LRC-AREQ1, "The effective context window"; M4)
// ---------------------------------------------------------------------------

/// `just test-rust-package ah-llm-cost effective_window`: a record that carries
/// `contextWindowTokens` is measured against it before the price table, and the
/// holder's rule for setting it follows the spec.
#[test]
fn effective_window_a_record_of_1m_on_a_200k_model_is_measured_against_1m() {
    let table = table();
    let tokens = [10, 150_000, 0, 5_000];
    // Claude Sonnet 4.5's price-table window is 200K.
    let mut with_field = record("req_1m", RequestRole::Main, "claude-sonnet-4-5", tokens, 10);
    with_field.context_window_tokens = Some(1_000_000);
    let without = record(
        "req_200k",
        RequestRole::Main,
        "claude-sonnet-4-5",
        tokens,
        10,
    );

    let occupancy = |record: UsageRecord| {
        context_occupancy(&ledger([record]), &table).expect("a main request was measured")
    };
    let wide = occupancy(with_field);
    let narrow = occupancy(without);
    // 155,010 tokens: 16% of 1M, 78% of 200K. Ignoring the field fails here.
    assert_eq!(
        wide.window,
        ContextWindow {
            tokens: 1_000_000,
            basis: WindowBasis::Record
        }
    );
    assert_eq!(wide.percent, 16);
    assert_eq!(
        narrow.window,
        ContextWindow {
            tokens: 200_000,
            basis: WindowBasis::Catalog
        }
    );
    assert_eq!(narrow.percent, 78);
    assert_ne!(
        wide.percent, narrow.percent,
        "the field must change the figure"
    );

    // A record without the field and a model the table lacks: the 200K default.
    let unknown = occupancy(record(
        "req_u",
        RequestRole::Main,
        "some-new-model",
        tokens,
        10,
    ));
    assert_eq!(unknown.window.basis, WindowBasis::Default);
    assert_eq!(unknown.window.tokens, DEFAULT_CONTEXT_WINDOW_TOKENS);

    // A zero is no window (a divide-by-zero guard), not a decision.
    let mut zero = record("req_z", RequestRole::Main, "claude-sonnet-4-5", tokens, 10);
    zero.context_window_tokens = Some(0);
    assert_eq!(occupancy(zero).window.basis, WindowBasis::Catalog);

    // Compactions measure their neighbours the same way.
    let mut before = record("req_a", RequestRole::Main, "claude-sonnet-4-5", tokens, 10);
    before.context_window_tokens = Some(1_000_000);
    let compaction = record(
        "req_c",
        RequestRole::Compaction,
        "claude-sonnet-4-5",
        tokens,
        20,
    );
    let listed = compactions(&ledger([before, compaction]), &table);
    assert_eq!(listed[0].before.as_ref().map(|o| o.percent), Some(16));
}

#[test]
fn effective_window_the_holder_sets_1m_for_the_beta_or_the_variant_then_the_catalog() {
    let table = table();
    let beta = "context-1m-2025-08-07";
    // The beta header asks for 1M on a model whose default is 200K.
    assert_eq!(
        effective_context_window(&table, "claude-sonnet-4-5", [beta]),
        Some(1_000_000)
    );
    // ... among other comma-separated values, whatever their case or spacing.
    assert_eq!(
        effective_context_window(
            &table,
            "claude-sonnet-4-5",
            ["claude-code-20250219, Context-1M-2025-08-07 ,interleaved-thinking-2025-05-14"]
        ),
        Some(1_000_000)
    );
    // A `[1m]` model id is 1M with no header.
    assert_eq!(
        effective_context_window(&table, "claude-sonnet-4-5[1m]", []),
        Some(1_000_000)
    );
    // No ask: the price table's window, even where it is 200K ...
    assert_eq!(
        effective_context_window(&table, "claude-sonnet-4-5", ["claude-code-20250219"]),
        Some(200_000)
    );
    assert_eq!(
        effective_context_window(&table, "claude-opus-5-5", []),
        Some(1_000_000)
    );
    // ... and absent, never a made-up 200K, for a model the table lacks.
    assert_eq!(
        effective_context_window(&table, "some-new-model", ["claude-code-20250219"]),
        None
    );
    // A header that merely mentions the beta in another position is not it.
    assert_eq!(
        effective_context_window(&table, "claude-sonnet-4-5", ["not-context-1m-2025"]),
        Some(200_000)
    );
}
