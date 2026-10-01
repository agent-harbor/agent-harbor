// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory assembly limits (`specs/Active-Proxy.md` §"Complete logical item
//! buffer").
//!
//! Exceeding a limit is a typed [`LimitViolation`]. The assembler never
//! truncates an item and then hands the remainder onward as if it were
//! complete; the item fails instead and its raw frames stay available for the
//! configured pass-through or block policy.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Resource ceilings applied while assembling one response.
///
/// Correction CPU time and memory are enforced by the plugin host (M3/M4), not
/// by the assembler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblyLimits {
    /// Maximum raw provider bytes buffered for one eligible item across every
    /// frame that represents it (for a JSON body, the item's exact value span).
    pub max_item_bytes: u64,
    /// Maximum bytes of one frame: one SSE event, or one whole JSON body. A
    /// frame the assembler cannot bound cannot be decoded, so exceeding this
    /// fails the whole stream into raw pass-through.
    pub max_frame_bytes: u64,
    /// Maximum JSON nesting depth of any decoded frame and of any tool-call
    /// argument document.
    pub max_json_depth: u32,
    /// Maximum JSON lexical tokens of any decoded frame and of any tool-call
    /// argument document.
    pub max_json_tokens: u64,
    /// Maximum eligible items open (buffered, not yet complete) at once.
    pub max_open_items: u32,
    /// Maximum time one eligible item may stay buffered, from the arrival of
    /// its first frame to its completion.
    pub max_buffering: Duration,
}

impl Default for AssemblyLimits {
    /// Conservative defaults: the M0 cost model measures items up to 1 MiB, so
    /// 4 MiB leaves headroom for repeated representations; 16 MiB frames match
    /// the MITM's `MAX_BODY_BYTES`; 64 levels and one million tokens bound the
    /// decoder's work; 64 parallel calls and two minutes of buffering exceed
    /// every observed agent turn. Policy (M1) may lower any of them.
    fn default() -> Self {
        Self {
            max_item_bytes: 4 * 1024 * 1024,
            max_frame_bytes: 16 * 1024 * 1024,
            max_json_depth: 64,
            max_json_tokens: 1_000_000,
            max_open_items: 64,
            max_buffering: Duration::from_secs(120),
        }
    }
}

/// Which limit was exceeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// [`AssemblyLimits::max_item_bytes`].
    ItemBytes,
    /// [`AssemblyLimits::max_frame_bytes`].
    FrameBytes,
    /// [`AssemblyLimits::max_json_depth`].
    JsonDepth,
    /// [`AssemblyLimits::max_json_tokens`].
    JsonTokens,
    /// [`AssemblyLimits::max_open_items`].
    OpenItems,
    /// [`AssemblyLimits::max_buffering`] (values in milliseconds).
    BufferingDuration,
}

/// A typed limit failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[error("{limit:?} limit exceeded: {observed} > {maximum}")]
pub struct LimitViolation {
    /// Limit that was exceeded.
    pub limit: LimitKind,
    /// Configured maximum.
    pub maximum: u64,
    /// Observed value at the moment the limit was first exceeded. Byte and
    /// token limits report the first value over the maximum, so the value is
    /// independent of how the stream was fragmented.
    pub observed: u64,
}

impl LimitViolation {
    pub(crate) fn new(limit: LimitKind, maximum: u64, observed: u64) -> Self {
        Self {
            limit,
            maximum,
            observed,
        }
    }
}

/// Incremental JSON shape meter: tracks nesting depth and lexical token count
/// across arbitrarily split input without validating the document.
///
/// Malformed JSON is expected input (it is what corrections repair), so the
/// meter never rejects syntax; it only bounds the work any later parser can be
/// asked to do. Tokens are structural characters (`{ } [ ] : ,`), strings,
/// and bare scalars (numbers, `true`, `false`, `null`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JsonShapeMeter {
    depth: u64,
    tokens: u64,
    in_string: bool,
    escaped: bool,
    in_scalar: bool,
}

impl JsonShapeMeter {
    /// A fresh meter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Tokens counted so far.
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    /// Feed the next fragment. Returns the first violation; the meter must not
    /// be fed again after a violation.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        max_depth: u32,
        max_tokens: u64,
    ) -> Result<(), LimitViolation> {
        for &byte in bytes {
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if byte == b'\\' {
                    self.escaped = true;
                } else if byte == b'"' {
                    self.in_string = false;
                }
                continue;
            }
            let scalar_byte = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+' | b'.');
            if scalar_byte {
                if !self.in_scalar {
                    self.in_scalar = true;
                    self.count_token(max_tokens)?;
                }
                continue;
            }
            self.in_scalar = false;
            match byte {
                b'"' => {
                    self.in_string = true;
                    self.count_token(max_tokens)?;
                }
                b'{' | b'[' => {
                    self.count_token(max_tokens)?;
                    self.depth += 1;
                    if self.depth > u64::from(max_depth) {
                        return Err(LimitViolation::new(
                            LimitKind::JsonDepth,
                            u64::from(max_depth),
                            self.depth,
                        ));
                    }
                }
                b'}' | b']' => {
                    self.count_token(max_tokens)?;
                    self.depth = self.depth.saturating_sub(1);
                }
                b':' | b',' => self.count_token(max_tokens)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn count_token(&mut self, max_tokens: u64) -> Result<(), LimitViolation> {
        self.tokens += 1;
        if self.tokens > max_tokens {
            return Err(LimitViolation::new(
                LimitKind::JsonTokens,
                max_tokens,
                self.tokens,
            ));
        }
        Ok(())
    }
}

/// Meter one complete document against the limits.
pub(crate) fn meter_document(bytes: &[u8], limits: &AssemblyLimits) -> Result<(), LimitViolation> {
    JsonShapeMeter::new().feed(bytes, limits.max_json_depth, limits.max_json_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meter_split(
        text: &str,
        split: usize,
        depth: u32,
        tokens: u64,
    ) -> Result<u64, LimitViolation> {
        let mut meter = JsonShapeMeter::new();
        meter.feed(&text.as_bytes()[..split], depth, tokens)?;
        meter.feed(&text.as_bytes()[split..], depth, tokens)?;
        Ok(meter.tokens())
    }

    #[test]
    fn json_shape_meter_counts_tokens_independently_of_fragmentation() {
        crate::test_log::run_logged(
            "json_shape_meter_counts_tokens_independently_of_fragmentation",
            |_log| {
                let text =
                    r#"{"command": ["bash", "-lc", "echo \"a,b\" [x]"], "n": -12.5e3, "ok": true}"#;
                let whole = meter_split(text, 0, 64, 1_000).expect("within limits");
                // { "command" : [ "bash" , "-lc" , "echo…" ] , "n" : -12.5e3 , "ok" : true }
                assert_eq!(whole, 19);
                for split in 0..=text.len() {
                    assert_eq!(
                        meter_split(text, split, 64, 1_000),
                        Ok(whole),
                        "split {split}"
                    );
                }
            },
        );
    }

    #[test]
    fn json_shape_meter_reports_first_violation_value() {
        crate::test_log::run_logged("json_shape_meter_reports_first_violation_value", |_log| {
            let deep = "[[[[[1]]]]]";
            for split in 0..=deep.len() {
                assert_eq!(
                    meter_split(deep, split, 4, 1_000),
                    Err(LimitViolation::new(LimitKind::JsonDepth, 4, 5)),
                    "split {split}"
                );
            }
            let many = "[1,2,3,4,5]";
            for split in 0..=many.len() {
                assert_eq!(
                    meter_split(many, split, 8, 6),
                    Err(LimitViolation::new(LimitKind::JsonTokens, 6, 7)),
                    "split {split}"
                );
            }
        });
    }

    #[test]
    fn json_shape_meter_ignores_structure_inside_strings() {
        crate::test_log::run_logged(
            "json_shape_meter_ignores_structure_inside_strings",
            |_log| {
                let text = r#""{[{[\"]}]}""#;
                assert_eq!(meter_split(text, 5, 1, 1), Ok(1));
            },
        );
    }
}
