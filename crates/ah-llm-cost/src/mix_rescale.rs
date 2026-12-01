// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rescale of a plan prior to an account's own cache mix
//! (`specs/Credentials-Management.md` § Plan cost, "Prior" and "Mix
//! rescale"; milestone M6c).
//!
//! A prior row's `K` was measured on its sources' traffic, whose cache share
//! the row states (`cache_share`). An account whose share differs gets a
//! different number of API-equivalent dollars out of one window, because a
//! cache read costs a tenth of an input at list price but some other share
//! of one on the window meter. The rescale is
//!
//! ```text
//! K_account = K_prior × (D/W at the account's mix) / (D/W at the row's mix)
//! ```
//!
//! where `D` is the API-equivalent dollars of the mix (the price table) and
//! `W` its meter units (the fitted weights, `crate::plan_priors::MeterWeights`).
//! Both are summed over the account's own served requests of the series: the
//! account's mix is what it was served, and the row's mix is the same
//! requests with the share of their input read from the cache set to the
//! row's, the rest of their input split between uncached input and cache
//! writes as the request split it, and their output unchanged. Each request
//! is priced at its own rates (model, day, speed, long context), so the
//! ratio uses the same price table as the account's dollars.
//!
//! No rescale is computed without fitted weights, without the row's share,
//! without a served request of the series, or when a mix holds a kind the
//! weights have no value for: the prior then stays `unrescaled`.

use crate::live_usage::UsageRecord;
use crate::plan_priors::{MeterKindWeight, MeterWeights};
use crate::prices::{PriceTable, PricingModifiers};
use crate::usage::UsageBreakdown;

/// Tokens per million, the price table's unit.
const PER_MILLION: f64 = 1_000_000.0;

/// One served request's tokens by the meter's four kinds, and its list price
/// per token of each, USD.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestMix {
    pub uncached_input: f64,
    pub cache_read: f64,
    /// Every cache write, whatever its lifetime.
    pub cache_creation: f64,
    pub output: f64,
    pub rates: KindRates,
}

/// USD per token of each kind, at one request's rates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KindRates {
    pub uncached_input: f64,
    pub cache_read: f64,
    /// The request's own cache-write rate: its lifetimes' rates weighted by
    /// its writes of each (the 5-minute rate when it wrote none).
    pub cache_creation: f64,
    pub output: f64,
}

/// The mix of one usage record: its tokens by kind and the rates the price
/// table bills it at on its day; `None` without usage or when the table does
/// not price its model.
pub fn request_mix(record: &UsageRecord, table: &PriceTable) -> Option<RequestMix> {
    let usage = record.usage.as_ref()?;
    let tokens = UsageBreakdown::from_usage(usage);
    let modifiers = PricingModifiers::from_usage(usage);
    let day = i64::try_from(record.completed_at_ms)
        .ok()
        .filter(|ms| *ms > 0)
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|stamp| stamp.date_naive());
    let rates = table.rates_with(&record.model, tokens.prompt(), &modifiers, day)?;
    let writes = tokens.cache_write();
    let write_rate = if writes == 0 {
        rates.cache_write_5m
    } else {
        (tokens.cache_write_5m as f64 * rates.cache_write_5m
            + tokens.cache_write_1h as f64 * rates.cache_write_1h
            + tokens.cache_write_default as f64 * rates.cache_write_default)
            / writes as f64
    };
    Some(RequestMix {
        uncached_input: tokens.uncached_input as f64,
        cache_read: tokens.cache_read as f64,
        cache_creation: writes as f64,
        output: tokens.output as f64,
        rates: KindRates {
            uncached_input: rates.input / PER_MILLION,
            cache_read: rates.cache_read / PER_MILLION,
            cache_creation: write_rate / PER_MILLION,
            output: rates.output / PER_MILLION,
        },
    })
}

impl RequestMix {
    /// The share of the request's input read from the cache; `None` for a
    /// request with no input.
    pub fn cache_share(&self) -> Option<f64> {
        let input = self.input();
        (input > 0.0).then(|| self.cache_read / input)
    }

    fn input(&self) -> f64 {
        self.uncached_input + self.cache_read + self.cache_creation
    }

    /// The same request with `share` of its input read from the cache: the
    /// rest of the input is split between uncached input and cache writes as
    /// the request split it (all uncached when it had neither), and the
    /// output is unchanged.
    pub fn at_cache_share(&self, share: f64) -> Self {
        let input = self.input();
        let rest = input * (1.0 - share);
        let own_rest = self.uncached_input + self.cache_creation;
        let (uncached_input, cache_creation) = if own_rest > 0.0 {
            (
                rest * self.uncached_input / own_rest,
                rest * self.cache_creation / own_rest,
            )
        } else {
            (rest, 0.0)
        };
        Self {
            uncached_input,
            cache_read: input * share,
            cache_creation,
            ..*self
        }
    }

    /// API-equivalent USD of the tokens at the request's rates.
    pub fn usd(&self) -> f64 {
        self.uncached_input * self.rates.uncached_input
            + self.cache_read * self.rates.cache_read
            + self.cache_creation * self.rates.cache_creation
            + self.output * self.rates.output
    }

    /// Meter units of the tokens under `weights`, in uncached-input tokens;
    /// `None` when the request holds a kind the weights give no value for.
    pub fn meter_units(&self, weights: &MeterWeights) -> Option<f64> {
        let term = |count: f64, weight: Option<&MeterKindWeight>| {
            if count == 0.0 {
                Some(0.0)
            } else {
                weight.map(|weight| count * weight.weight)
            }
        };
        Some(
            term(self.uncached_input, Some(&weights.input))?
                + term(self.output, weights.output.as_ref())?
                + term(self.cache_read, weights.cache_read.as_ref())?
                + term(self.cache_creation, weights.cache_creation.as_ref())?,
        )
    }
}

/// The factor a row's prior `K` is multiplied by for an account whose served
/// requests of the series are `requests`: its API-equivalent dollars per meter
/// unit at its own mix over the same at the row's `row_cache_share`. `None`
/// when no factor can be computed (no request, no input, a kind without a
/// weight, or a mix with no meter units).
pub fn mix_rescale(
    requests: &[RequestMix],
    weights: &MeterWeights,
    row_cache_share: f64,
) -> Option<f64> {
    if requests.is_empty() || !(0.0..=1.0).contains(&row_cache_share) {
        return None;
    }
    let (mut own_usd, mut own_units, mut row_usd, mut row_units) = (0.0, 0.0, 0.0, 0.0);
    for request in requests {
        let at_row = request.at_cache_share(row_cache_share);
        own_usd += request.usd();
        own_units += request.meter_units(weights)?;
        row_usd += at_row.usd();
        row_units += at_row.meter_units(weights)?;
    }
    let valid = own_usd > 0.0 && own_units > 0.0 && row_usd > 0.0 && row_units > 0.0;
    valid.then(|| (own_usd / own_units) / (row_usd / row_units))
}

#[cfg(test)]
#[path = "mix_rescale_tests.rs"]
mod tests;
