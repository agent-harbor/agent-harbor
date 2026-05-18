// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repeatable metrics for local voice fixture evidence.

use crate::transcript::TranscriptTiming;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Normalized edit-distance error rate for a transcript comparison.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorRateMetrics {
    /// Levenshtein edit distance between normalized reference and hypothesis.
    pub distance: usize,
    /// Number of normalized reference units.
    pub reference_units: usize,
    /// Number of normalized hypothesis units.
    pub hypothesis_units: usize,
    /// `distance / reference_units`, or 0.0 for two empty strings.
    pub rate: f64,
}

/// Per-term recovery result for a project vocabulary item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DomainTermRecoveryEntry {
    /// Domain term as provided by the caller.
    pub term: String,
    /// Whether the reference transcript contains this term.
    pub in_reference: bool,
    /// Whether the raw transcript recovered this term.
    pub raw_recovered: bool,
    /// Whether the corrected transcript recovered this term.
    pub corrected_recovered: bool,
}

/// Domain-term recovery recall before and after correction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DomainTermRecoveryMetrics {
    /// Term-level recovery entries in caller-provided order.
    pub terms: Vec<DomainTermRecoveryEntry>,
    /// Number of domain terms present in the reference transcript.
    pub reference_term_count: usize,
    /// Number of reference terms recovered by the raw transcript.
    pub raw_recovered_count: usize,
    /// Number of reference terms recovered by the corrected transcript.
    pub corrected_recovered_count: usize,
    /// Raw recovered count divided by reference term count.
    pub raw_recall: f64,
    /// Corrected recovered count divided by reference term count.
    pub corrected_recall: f64,
    /// `corrected_recall - raw_recall`.
    pub recall_delta: f64,
}

/// Latency metrics for one ASR/TTS processing pass.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LatencyMetrics {
    /// Input audio duration in milliseconds.
    pub audio_duration_ms: u64,
    /// Processing duration in milliseconds.
    pub processing_duration_ms: u64,
    /// Processing duration divided by audio duration when audio duration is non-zero.
    pub real_time_factor: Option<f64>,
    /// Positive values mean processing was faster than realtime.
    pub realtime_margin_ms: i64,
    /// Whether processing completed at or under audio duration.
    pub faster_than_realtime: Option<bool>,
}

impl LatencyMetrics {
    /// Build latency metrics from transcript timing metadata when both values
    /// are present.
    pub fn from_timing(timing: &TranscriptTiming) -> Option<Self> {
        Some(latency_metrics(
            timing.audio_duration_ms?,
            timing.processing_duration_ms?,
        ))
    }
}

/// Compute word error rate over normalized whitespace-separated tokens.
pub fn word_error_rate(reference: &str, hypothesis: &str) -> ErrorRateMetrics {
    let reference_units = normalized_word_tokens(reference);
    let hypothesis_units = normalized_word_tokens(hypothesis);
    edit_error_rate(&reference_units, &hypothesis_units)
}

/// Compute character error rate over normalized characters.
pub fn character_error_rate(reference: &str, hypothesis: &str) -> ErrorRateMetrics {
    let reference_units: Vec<char> = normalize_text(reference).chars().collect();
    let hypothesis_units: Vec<char> = normalize_text(hypothesis).chars().collect();
    edit_error_rate(&reference_units, &hypothesis_units)
}

/// Compute how many reference domain terms are present before and after
/// transcript correction.
pub fn domain_term_recovery(
    reference: &str,
    raw: &str,
    corrected: &str,
    domain_terms: &[impl AsRef<str>],
) -> DomainTermRecoveryMetrics {
    let reference_tokens = normalized_term_tokens(reference);
    let raw_tokens = normalized_term_tokens(raw);
    let corrected_tokens = normalized_term_tokens(corrected);
    let mut seen_terms = BTreeSet::new();
    let mut entries = Vec::new();

    for term in domain_terms {
        let term = term.as_ref();
        if !seen_terms.insert(term.to_lowercase()) {
            continue;
        }

        let term_tokens = normalized_term_tokens(term);
        if term_tokens.is_empty() {
            continue;
        }

        let in_reference = contains_token_sequence(&reference_tokens, &term_tokens);
        entries.push(DomainTermRecoveryEntry {
            term: term.to_string(),
            in_reference,
            raw_recovered: in_reference && contains_token_sequence(&raw_tokens, &term_tokens),
            corrected_recovered: in_reference
                && contains_token_sequence(&corrected_tokens, &term_tokens),
        });
    }

    let reference_term_count = entries.iter().filter(|entry| entry.in_reference).count();
    let raw_recovered_count = entries.iter().filter(|entry| entry.raw_recovered).count();
    let corrected_recovered_count =
        entries.iter().filter(|entry| entry.corrected_recovered).count();
    let raw_recall = ratio(raw_recovered_count, reference_term_count);
    let corrected_recall = ratio(corrected_recovered_count, reference_term_count);

    DomainTermRecoveryMetrics {
        terms: entries,
        reference_term_count,
        raw_recovered_count,
        corrected_recovered_count,
        raw_recall,
        corrected_recall,
        recall_delta: corrected_recall - raw_recall,
    }
}

/// Compute realtime latency metrics from audio and processing durations.
pub fn latency_metrics(audio_duration_ms: u64, processing_duration_ms: u64) -> LatencyMetrics {
    let real_time_factor = if audio_duration_ms == 0 {
        None
    } else {
        Some(processing_duration_ms as f64 / audio_duration_ms as f64)
    };
    let faster_than_realtime = real_time_factor.map(|factor| factor <= 1.0);

    LatencyMetrics {
        audio_duration_ms,
        processing_duration_ms,
        real_time_factor,
        realtime_margin_ms: audio_duration_ms as i64 - processing_duration_ms as i64,
        faster_than_realtime,
    }
}

fn edit_error_rate<T: PartialEq>(reference: &[T], hypothesis: &[T]) -> ErrorRateMetrics {
    let distance = levenshtein_distance(reference, hypothesis);
    let rate = if reference.is_empty() {
        if hypothesis.is_empty() { 0.0 } else { 1.0 }
    } else {
        distance as f64 / reference.len() as f64
    };

    ErrorRateMetrics {
        distance,
        reference_units: reference.len(),
        hypothesis_units: hypothesis.len(),
        rate,
    }
}

fn levenshtein_distance<T: PartialEq>(reference: &[T], hypothesis: &[T]) -> usize {
    if reference.is_empty() {
        return hypothesis.len();
    }
    if hypothesis.is_empty() {
        return reference.len();
    }

    let mut previous: Vec<usize> = (0..=hypothesis.len()).collect();
    let mut current = vec![0; hypothesis.len() + 1];

    for (reference_index, reference_unit) in reference.iter().enumerate() {
        current[0] = reference_index + 1;

        for (hypothesis_index, hypothesis_unit) in hypothesis.iter().enumerate() {
            let substitution_cost = usize::from(reference_unit != hypothesis_unit);
            current[hypothesis_index + 1] = (previous[hypothesis_index + 1] + 1)
                .min(current[hypothesis_index] + 1)
                .min(previous[hypothesis_index] + substitution_cost);
        }

        std::mem::swap(&mut previous, &mut current);
    }

    previous[hypothesis.len()]
}

fn normalized_word_tokens(input: &str) -> Vec<String> {
    normalize_text(input)
        .split_whitespace()
        .filter_map(|token| {
            let token = token.trim_matches(|ch: char| ch.is_ascii_punctuation());
            (!token.is_empty()).then(|| token.to_string())
        })
        .collect()
}

fn normalize_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn normalized_term_tokens(input: &str) -> Vec<String> {
    input
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect()
}

fn contains_token_sequence(haystack: &[String], needle: &[String]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn ratio(count: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        count as f64 / total as f64
    }
}
