// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider's usage object as a usage record carries it
//! (`ah_domain_types::TokenUsage::raw_provider_usage_json`): which of its
//! members pricing reads, and how a producer brings an object over the hub's
//! bound under it (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Records within
//! the hub's bounds").
//!
//! One list, [`PricedMember`], serves both sides: the price readers
//! ([`crate::PricingModifiers::from_usage`], [`crate::reported_cost_usd`])
//! take a member only through it, and [`reduce_raw_usage`] keeps every member
//! on it. So a member a reader starts to need is kept from then on, and a
//! reduced object prices as the whole one.
//!
//! The typed token counts are not read from here: a producer reads them from
//! the whole object before it reduces it.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::usage::usage_object;

/// The member that marks a reduced object and says what it left out
/// ([`RawUsageReduction`]). An object as the provider sent it does not have
/// it; one that kept every member does when its record gave up the
/// per-modality counts.
pub const REDUCED_MEMBER: &str = "ah_reduced";

/// The most omitted members a reduced object names.
pub const OMITTED_NAMES_MAX: usize = 8;

/// The most bytes of one omitted member's name in a reduced object.
pub const OMITTED_NAME_BYTES_MAX: usize = 64;

/// The most bytes of JSON a priced member's value takes. The values are a
/// region name, a speed name and a number, so one over this is no price
/// input: it is treated like any other member. With it, the priced members
/// and the marker take under 8 KiB whatever the provider sent.
pub const PRICED_VALUE_BYTES_MAX: usize = 1024;

/// A member of the provider's usage object that pricing reads from the object
/// itself, because the typed usage has no field for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PricedMember {
    /// Anthropic's data-residency region (`"us"` is billed at 1.1x).
    InferenceGeo,
    /// Anthropic's fast mode (`"fast"`).
    Speed,
    /// The dollars the provider reports for the request (OpenRouter).
    Cost,
}

impl PricedMember {
    /// Every priced member.
    pub const ALL: [Self; 3] = [Self::InferenceGeo, Self::Speed, Self::Cost];

    /// The member's name in the provider's object.
    pub const fn name(self) -> &'static str {
        match self {
            Self::InferenceGeo => "inference_geo",
            Self::Speed => "speed",
            Self::Cost => "cost",
        }
    }

    /// The member's value in `usage` (a usage object, not a document that
    /// contains one).
    pub fn of(self, usage: &Value) -> Option<&Value> {
        usage.get(self.name())
    }

    fn is_name(name: &str) -> bool {
        Self::ALL.iter().any(|member| member.name() == name)
    }
}

/// What a reduced object says about what it left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawUsageReduction {
    /// The size of the provider's object, bytes.
    pub original_bytes: u64,
    /// How many of its members were left out.
    pub omitted_count: u64,
    /// The names of the largest of them, largest first: at most
    /// [`OMITTED_NAMES_MAX`], each cut to [`OMITTED_NAME_BYTES_MAX`] bytes. A
    /// member of a document around the usage object is named with its parent
    /// (`response.output`) when it is not at the top.
    #[serde(default)]
    pub omitted: Vec<String>,
    /// How many per-modality counts (`modalityDetails`) the record gave up
    /// beside the object; 0 when it kept them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted_modality_details: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// What `raw`, a record's provider usage object, or its record left out;
/// `None` without the marker (and for bytes that are not a JSON object).
pub fn raw_usage_reduction(raw: &[u8]) -> Option<RawUsageReduction> {
    let object = serde_json::from_slice::<Map<String, Value>>(raw).ok()?;
    serde_json::from_value(object.get(REDUCED_MEMBER)?.clone()).ok()
}

/// The bytes `value` takes as compact JSON.
fn json_bytes(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// The bytes the member `name: value` takes in an object, its comma included.
fn member_bytes(name: &str, value: &Value) -> usize {
    json_bytes(value)
        .saturating_add(serde_json::to_vec(name).map_or(usize::MAX, |bytes| bytes.len()))
        .saturating_add(2)
}

/// `name` cut to at most `max` bytes, at a character boundary.
fn cut(name: &str, max: usize) -> &str {
    let mut end = name.len().min(max);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The members of `document` outside `usage`, the usage object found in it at
/// the top or one level down ([`usage_object`]), with their sizes.
fn members_around(document: &Value, usage: &Value) -> Vec<(String, usize)> {
    let mut around = Vec::new();
    let Some(members) = document.as_object() else {
        return around;
    };
    for (name, value) in members {
        if std::ptr::eq(value, usage) {
            continue;
        }
        match value.as_object() {
            Some(inner) if inner.values().any(|child| std::ptr::eq(child, usage)) => around.extend(
                inner
                    .iter()
                    .filter(|(_, child)| !std::ptr::eq(*child, usage))
                    .map(|(child, value)| (format!("{name}.{child}"), member_bytes(child, value))),
            ),
            _ => around.push((name.clone(), member_bytes(name, value))),
        }
    }
    around
}

/// `raw`, the provider's usage object, reduced to `budget` bytes of JSON.
///
/// The result is an object with the marker [`REDUCED_MEMBER`], every
/// [`PricedMember`] the provider's object has, and as many of its other
/// top-level members as fit the budget, smallest first; each is kept whole or
/// left out, but for the whitespace around a priced text over
/// [`PRICED_VALUE_BYTES_MAX`]. The marker and the priced members are kept whatever the budget
/// is, and take under 8 KiB ([`PRICED_VALUE_BYTES_MAX`]).
///
/// Of a document that contains the usage object ([`usage_object`]) only the
/// usage object is reduced and returned, which the price readers read alike.
/// Bytes that are not a JSON object leave only the marker.
///
/// `omitted_modality_details` is what the marker says the record gave up
/// beside the object ([`RawUsageReduction::omitted_modality_details`]).
pub fn reduce_raw_usage(raw: &[u8], budget: usize, omitted_modality_details: u64) -> Vec<u8> {
    let document = serde_json::from_slice::<Value>(raw).unwrap_or(Value::Null);
    let usage = usage_object(&document).unwrap_or(&document);

    let mut kept = Map::new();
    let mut omitted = if std::ptr::eq(usage, &document) {
        Vec::new()
    } else {
        members_around(&document, usage)
    };
    let mut others = Vec::new();
    for (name, value) in usage.as_object().into_iter().flatten() {
        let bytes = member_bytes(name, value);
        if let Some(priced) = priced_value(name, value) {
            kept.insert(name.clone(), priced);
        } else if name == REDUCED_MEMBER || reads_as_document(name, value) {
            // The marker is ours, and an object with a usage object in it
            // would be read as a document that contains the usage.
            omitted.push((name.clone(), bytes));
        } else {
            others.push((name, value, bytes));
        }
    }
    others.sort_by_key(|(name, _, bytes)| (*bytes, *name));

    let marked = |kept: &Map<String, Value>, omitted: &[(String, usize)]| {
        let mut object = kept.clone();
        object.insert(
            REDUCED_MEMBER.to_string(),
            marker(raw.len(), omitted, omitted_modality_details),
        );
        object
    };
    // The marker names what is left out, so its size depends on the choice.
    // The first pass counts it with every other member left out; the second
    // gives members back while the finished object is still over the budget.
    let mut all_omitted = omitted.clone();
    all_omitted.extend(others.iter().map(|(name, _, bytes)| ((*name).clone(), *bytes)));
    let mut used = json_bytes(&Value::Object(marked(&kept, &all_omitted)));
    let fitting = others
        .iter()
        .take_while(|(_, _, bytes)| {
            used = used.saturating_add(*bytes);
            used <= budget
        })
        .count();
    omitted.extend(others.drain(fitting..).map(|(name, _, bytes)| (name.clone(), bytes)));
    kept.extend(others.iter().map(|(name, value, _)| ((*name).clone(), (*value).clone())));
    loop {
        let object = Value::Object(marked(&kept, &omitted));
        if json_bytes(&object) > budget {
            if let Some((name, _, bytes)) = others.pop() {
                kept.remove(name);
                omitted.push((name.clone(), bytes));
                continue;
            }
        }
        return serde_json::to_vec(&object).unwrap_or_default();
    }
}

/// The value to keep for the member `name: value` when it is a priced one and
/// can be a price input. The readers trim a text, so the whitespace around a
/// long one is not what makes it too long.
fn priced_value(name: &str, value: &Value) -> Option<Value> {
    let fits = |value: &Value| json_bytes(value) <= PRICED_VALUE_BYTES_MAX;
    if !PricedMember::is_name(name) {
        return None;
    }
    if fits(value) {
        return Some(value.clone());
    }
    let trimmed = Value::String(value.as_str()?.trim().to_string());
    fits(&trimmed).then_some(trimmed)
}

/// Whether an object with the member `name: value` would be read as a
/// document that contains a usage object.
fn reads_as_document(name: &str, value: &Value) -> bool {
    let object = Value::Object([(name.to_string(), value.clone())].into_iter().collect());
    usage_object(&object).is_some()
}

/// The marker of an object of `original_bytes` that left out `omitted` (names
/// and sizes).
fn marker(
    original_bytes: usize,
    omitted: &[(String, usize)],
    omitted_modality_details: u64,
) -> Value {
    let mut largest = omitted.iter().collect::<Vec<_>>();
    largest.sort_by(|a, b| (b.1, &b.0).cmp(&(a.1, &a.0)));
    let reduction = RawUsageReduction {
        original_bytes: original_bytes as u64,
        omitted_count: omitted.len() as u64,
        omitted: largest
            .into_iter()
            .take(OMITTED_NAMES_MAX)
            .map(|(name, _)| cut(name, OMITTED_NAME_BYTES_MAX).to_string())
            .collect(),
        omitted_modality_details,
    };
    serde_json::to_value(reduction).unwrap_or(Value::Bool(true))
}

#[cfg(test)]
#[path = "raw_usage_tests.rs"]
mod tests;
