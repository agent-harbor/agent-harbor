// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shape fingerprint and the group key (`specs/Breakage-Ingestion-API.md`
//! § Grouping and aggregation).
//!
//! The service derives both from a validated report rather than trusting the
//! client with them (spec § Fields: a client-supplied fingerprint would be
//! opaque, unverifiable bytes). The client computes the same functions for
//! its aggregation key and its preview. Both are defined only over
//! **validated** values, a [`ValidatedReport`] or a [`BreakageEvent`] (which
//! its builder has validated), so neither can be computed over a report the
//! validator would refuse.
//!
//! - **Shape fingerprint**: the first 16 bytes, as 32 lower-case hexadecimal
//!   digits, of `SHA-256("ahbr-shape-v1\n" ‖ lines)`, where `lines` is one
//!   line `path\texpected\tobserved\n` per changed field in the validated
//!   (strictly ascending by path) order. No changed fields: the prefix alone.
//! - **Group key**: the 32 bytes of `SHA-256` over `subsystem`, `provider`,
//!   `collection_path`, `surface`, `variant`, `error_class` and the shape
//!   fingerprint, each followed by `\n`.
//!
//! SHA-256 is FIPS 180-4 (<https://csrc.nist.gov/pubs/fips/180-4/upd1/final>).
//! None of the hashed fields can hold `\t` or `\n` (the grammars and closed
//! enums exclude both), so the encodings are unambiguous.
//!
//! Neither value depends on `client`, `window_start` or `occurrences`.

use sha2::{Digest, Sha256};

use crate::builder::BreakageEvent;
use crate::schema::{ChangedField, ErrorClass};
use crate::validate::ValidatedReport;

/// The domain-separation prefix of the shape fingerprint, version 1.
pub const SHAPE_FINGERPRINT_PREFIX: &str = "ahbr-shape-v1\n";

/// The length of a shape fingerprint, in hexadecimal digits (128 bits).
pub const SHAPE_FINGERPRINT_HEX_LEN: usize = 32;

/// A group key: SHA-256 over the canonical group tuple.
pub type GroupKey = [u8; 32];

/// The shape fingerprint of a validated report.
pub fn shape_fingerprint(report: &ValidatedReport) -> String {
    fingerprint_of(&report.report().changed_fields)
}

/// The group key of a validated report.
pub fn group_key(report: &ValidatedReport) -> GroupKey {
    let report = report.report();
    group_key_of(
        GroupTuple {
            subsystem: &report.subsystem,
            provider: &report.provider,
            collection_path: &report.collection_path,
            surface: &report.surface,
            variant: &report.variant,
            error_class: report.error_class,
        },
        &report.changed_fields,
    )
}

/// The shape fingerprint of a built event: equal to that of every report
/// aggregated from it.
pub fn event_shape_fingerprint(event: &BreakageEvent) -> String {
    fingerprint_of(event.changed_fields())
}

/// The group key of a built event: equal to that of every report aggregated
/// from it.
pub fn event_group_key(event: &BreakageEvent) -> GroupKey {
    group_key_of(
        GroupTuple {
            subsystem: event.subsystem(),
            provider: event.provider(),
            collection_path: event.collection_path(),
            surface: event.surface(),
            variant: event.variant(),
            error_class: event.error_class(),
        },
        event.changed_fields(),
    )
}

/// `bytes` as lower-case hexadecimal.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// The fields a group key is computed over, besides the fingerprint.
struct GroupTuple<'a> {
    subsystem: &'a str,
    provider: &'a str,
    collection_path: &'a str,
    surface: &'a str,
    variant: &'a str,
    error_class: ErrorClass,
}

/// The fingerprint of `fields`, which the caller guarantees are validated
/// (grammar-checked, sorted, without duplicates). Private so that it cannot
/// be applied to unvalidated input.
fn fingerprint_of(fields: &[ChangedField]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SHAPE_FINGERPRINT_PREFIX.as_bytes());
    for field in fields {
        hasher.update(field.path.as_bytes());
        hasher.update(b"\t");
        hasher.update(field.expected.as_str().as_bytes());
        hasher.update(b"\t");
        hasher.update(field.observed.as_str().as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    to_hex(&digest[..SHAPE_FINGERPRINT_HEX_LEN / 2])
}

fn group_key_of(tuple: GroupTuple<'_>, fields: &[ChangedField]) -> GroupKey {
    let fingerprint = fingerprint_of(fields);
    let mut hasher = Sha256::new();
    for part in [
        tuple.subsystem,
        tuple.provider,
        tuple.collection_path,
        tuple.surface,
        tuple.variant,
        tuple.error_class.as_str(),
        fingerprint.as_str(),
    ] {
        hasher.update(part.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_lower_case_and_complete() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(to_hex(&[]), "");
    }

    #[test]
    fn empty_list_is_the_prefix_digest() {
        // SHA-256("ahbr-shape-v1\n"), computed independently with
        // `printf 'ahbr-shape-v1\n' | shasum -a 256`.
        assert_eq!(fingerprint_of(&[]), "e4b7cf5404ae65f74f960034ac7d800c");
    }
}
