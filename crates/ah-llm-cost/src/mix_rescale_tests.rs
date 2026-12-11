// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the plan prior's mix rescale (`specs/Credentials-Management.md`
//! § Plan cost, "Mix rescale"; milestone M6c). No mocks: the requests are
//! typed usage records built by the one normaliser and priced with the
//! built-in price table. The weights are written by hand, because the fleet's
//! real weights are not fitted yet; every expected factor is computed in the
//! test from Claude Opus 5.5's published rates written out as literals ($4
//! input, $20 output, cache reads at 0.05x and 5-minute writes at 1.25x base
//! input, per million tokens).

use super::*;
use crate::live_usage::{RequestRole, UsageRecord, UsageSource};
use crate::usage::{UsageDialect, normalize_usage};
use ah_domain_types::TokenUsageSource;
use serde_json::json;

const INPUT: f64 = 4.0;
const OUTPUT: f64 = 20.0;
const READ: f64 = 0.2;
const WRITE: f64 = 5.0;

fn table() -> PriceTable {
    PriceTable::builtin().expect("builtin table")
}

/// An Opus 5.5 request with these token counts (5-minute writes).
fn record(uncached: u64, read: u64, write: u64, output: u64) -> UsageRecord {
    UsageRecord {
        request_id: "r".to_string(),
        role: RequestRole::Main,
        model: "claude-opus-5-5".to_string(),
        usage: Some(normalize_usage(
            UsageDialect::AnthropicMessages,
            &json!({"input_tokens": uncached, "cache_read_input_tokens": read,
                    "cache_creation_input_tokens": write, "output_tokens": output}),
            TokenUsageSource::ProxyResponse,
        )),
        estimated: false,
        source: UsageSource::RemoteProxy,
        account: Some("claude:work".to_string()),
        window_headers: None,
        provider_host: Some("api.anthropic.com".to_string()),
        started_at_ms: 1_793_000_000_000,
        completed_at_ms: 1_793_000_001_000,
        first_usage_at_ms: 0,
        context_window_tokens: None,
    }
}

fn weight(value: f64) -> Option<MeterKindWeight> {
    Some(MeterKindWeight {
        weight: value,
        spread: 0.0,
    })
}

/// Meter weights relative to uncached input, as a fit would record them.
fn weights(output: f64, cache_read: f64, cache_creation: Option<f64>) -> MeterWeights {
    MeterWeights {
        provider: "anthropic".to_string(),
        window: "weekly".to_string(),
        effective_from: "2026-11-27".to_string(),
        hypothesis: "H1".to_string(),
        evidence: "synthetic".to_string(),
        fitted_from: "synthetic".to_string(),
        accounts: 0,
        increments: 0,
        input: MeterKindWeight {
            weight: 1.0,
            spread: 0.0,
        },
        output: weight(output),
        cache_read: weight(cache_read),
        cache_creation: cache_creation.and_then(weight),
    }
}

/// Dollars and meter units of a mix, from the literal rates.
fn usd_and_units(mix: [f64; 4], w: [f64; 4]) -> (f64, f64) {
    let [uncached, read, write, output] = mix;
    let usd = (uncached * INPUT + read * READ + write * WRITE + output * OUTPUT) / 1e6;
    let units = uncached * w[0] + read * w[2] + write * w[3] + output * w[1];
    (usd, units)
}

/// An account whose input is 97% cache reads, against a row measured at 92%,
/// with a meter on which a cache read weighs a hundredth of an input (less
/// than its list price, a twentieth): the account gets more dollars out of a
/// window, so its prior is larger by exactly the ratio the weights give.
#[test]
fn a_cache_heavy_account_gets_a_larger_prior_by_the_ratio_the_weights_give() {
    let mix = request_mix(&record(1_000, 97_000, 2_000, 500), &table()).expect("priced");
    assert!((mix.cache_share().unwrap() - 0.97).abs() < 1e-12);
    let w = [1.0, 5.0, 0.01, 1.25];
    let factor = mix_rescale(&[mix], &weights(5.0, 0.01, Some(1.25)), 0.92).expect("factor");
    // The row's mix: 92,000 read, the other 8,000 split 1:2 as the request
    // split its uncached input and writes, the output as it was.
    let (own_usd, own_units) = usd_and_units([1_000.0, 97_000.0, 2_000.0, 500.0], w);
    let (row_usd, row_units) = usd_and_units([8_000.0 / 3.0, 92_000.0, 16_000.0 / 3.0, 500.0], w);
    let expected = (own_usd / own_units) / (row_usd / row_units);
    assert!((factor - expected).abs() < 1e-12, "{factor} vs {expected}");
    assert!(factor > 1.15, "{factor}");
}

/// At the row's own share the factor is 1; below it, less than 1; and two
/// requests are summed, not averaged as factors.
#[test]
fn the_factor_is_one_at_the_rows_share_and_below_one_under_it() {
    let w = weights(5.0, 0.01, Some(1.25));
    let at_row = request_mix(&record(2_000, 92_000, 6_000, 300), &table()).unwrap();
    assert!((mix_rescale(&[at_row], &w, 0.92).unwrap() - 1.0).abs() < 1e-12);
    let lighter = request_mix(&record(20_000, 60_000, 20_000, 300), &table()).unwrap();
    assert!(mix_rescale(&[lighter], &w, 0.92).unwrap() < 1.0);
    let both = mix_rescale(&[at_row, lighter], &w, 0.92).unwrap();
    let ww = [1.0, 5.0, 0.01, 1.25];
    let (a_usd, a_units) = usd_and_units([2_000.0, 92_000.0, 6_000.0, 300.0], ww);
    let (b_usd, b_units) = usd_and_units([20_000.0, 60_000.0, 20_000.0, 300.0], ww);
    let b_row = [8_000.0 / 2.0, 92_000.0, 8_000.0 / 2.0, 300.0];
    let (br_usd, br_units) = usd_and_units(b_row, ww);
    let expected =
        ((a_usd + b_usd) / (a_units + b_units)) / ((a_usd + br_usd) / (a_units + br_units));
    assert!((both - expected).abs() < 1e-12, "{both} vs {expected}");
}

/// Vacuity guard: a meter that weighs each kind at its list price relative to
/// input (Opus 5.5: output 5, a read 0.05, a write 1.25) gives every mix the
/// same dollars per window, so the factor is 1 at any share; the rescale
/// moves a prior only by how the meter departs from the prices.
#[test]
fn a_meter_that_follows_the_prices_never_rescales() {
    let w = weights(OUTPUT / INPUT, READ / INPUT, Some(WRITE / INPUT));
    for (uncached, read, write) in [(1_000, 97_000, 2_000), (30_000, 50_000, 20_000)] {
        let mix = request_mix(&record(uncached, read, write, 700), &table()).unwrap();
        for share in [0.0, 0.5, 0.92, 1.0] {
            let factor = mix_rescale(&[mix], &w, share).unwrap();
            assert!((factor - 1.0).abs() < 1e-9, "{share}: {factor}");
        }
    }
}

/// No factor without a request, for a share outside 0..1, or when a mix
/// holds a kind the weights have no value for (a write, here, with no
/// fitted cache-write weight). A request with no writes is rescaled without
/// that weight.
#[test]
fn no_factor_without_the_weights_the_mix_needs() {
    let w = weights(5.0, 0.01, None);
    assert_eq!(mix_rescale(&[], &w, 0.92), None);
    let writes = request_mix(&record(1_000, 97_000, 2_000, 500), &table()).unwrap();
    assert_eq!(mix_rescale(&[writes], &w, 0.92), None);
    assert_eq!(
        mix_rescale(&[writes], &weights(5.0, 0.01, Some(1.25)), 1.5),
        None
    );
    let no_writes = request_mix(&record(3_000, 97_000, 0, 500), &table()).unwrap();
    assert!(mix_rescale(&[no_writes], &w, 0.92).is_some());
    // A model the table does not price has no mix.
    let mut unpriced = record(1, 1, 0, 1);
    unpriced.model = "claude-not-in-any-table".to_string();
    assert_eq!(request_mix(&unpriced, &table()), None);
}

/// A mix with no meter units gives no factor, not a factor of 0 or of
/// infinity (`mix_rescale`: "`None` when no factor can be computed (... a
/// mix with no meter units)"; the spec's `(D/W)` has no value at `W = 0`).
/// On a meter that does not count cache reads, a request with no output has
/// meter units at its own mix but none at a row share of 1, where all its
/// input is read from the cache; a request whose input was all read from the
/// cache has none at its own mix.
#[test]
fn no_factor_when_a_mix_has_no_meter_units() {
    let w = weights(5.0, 0.0, Some(1.25));
    let no_output = request_mix(&record(1_000, 97_000, 2_000, 0), &table()).expect("priced");
    // Vacuity guard: where the row leaves some input uncached, the same
    // request is rescaled.
    assert!(mix_rescale(&[no_output], &w, 0.92).is_some());
    assert_eq!(mix_rescale(&[no_output], &w, 1.0), None);
    let all_read = request_mix(&record(0, 100_000, 0, 0), &table()).expect("priced");
    assert_eq!(mix_rescale(&[all_read], &w, 0.92), None);
}
