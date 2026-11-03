// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two parent-side sinks of TPWI's real-plane isolation gate — TPWI **M29**
//! unit D2.
//!
//! # Which planes, and why they are here rather than in `platform/`
//!
//! `platform/specs/Third-Party-Web-Integration.part7-M29.milestones.org` splits
//! the five unwritten planes by the side that owns the sink. Unit D1 landed the
//! three the platform owns (`object_store`, `signed_url`, `distributed_trace`)
//! inside `ah-platform-api`. The remaining two are **parent-side**:
//!
//! | plane | the sink | module |
//! |---|---|---|
//! | `ahr_event_stream` | the AHR event stream a session records (`events.ahr`) | [`ahr_event_stream`] |
//! | `request_capture` | the LLM proxy's consolidated request capture (`requests.jsonl`) | [`request_capture`] |
//!
//! Both sinks are written by crates in this repository, and the dependency
//! direction between the two repositories is **platform → parent, never the
//! reverse** (the same direction `ah-mcp-egress` and `ah-transparency-log`
//! already run in). So the writers live here and the platform's release harness
//! reaches down to them, exactly as `ah_mcp_egress::gate::EgressGate` is reached
//! down to by the Mode B bridge.
//!
//! This crate is deliberately a **leaf**: its only dependencies are
//! `ah-config-types` (for the session trust class and the two capability values)
//! and `sha2`. The two production writers it is used by — `ah-rest-server`'s AHR
//! event-stream registry and `llm-api-proxy`'s request recorder — are far too
//! heavy to be depended on from `ah-platform-api`, and a platform crate that
//! linked a terminal-UI library to reach an AHR writer would be a worse answer
//! than the one this crate is.
//!
//! # The rule both modules satisfy, and the reading they refuse
//!
//! `platform/specs/Third-Party-Web-Integration.md` §"Data handling, no-store,
//! and redaction" requires **two** statements of every plane, and the M29
//! clause says so in as many words:
//!
//! 1. **A production writer exists** and is reachable on a non-third-party
//!    path, so a harness drives real code rather than a stub; and
//! 2. **the third-party path through it carries no raw payload**, by one of
//!    exactly two permitted constructions — *metadata/hash-only*, or
//!    *structurally unreachable* under the `plaintext_writer_forbidden` /
//!    `ahr_raw_body_capture_forbidden` session-trust-class checks.
//!
//! Each module here satisfies **both**, and it satisfies clause 2 **twice**:
//! the payload-bearing writer is unreachable without a capability value a
//! third-party session cannot construct, and the surface that *is* reachable has
//! no parameter a payload byte could arrive through.
//!
//! # Why "no parameter a payload can arrive through" is the load-bearing half
//!
//! Because a trust-class comparison can be deleted and the suite can stay green
//! — this campaign's census record. So each module's third-party record type is
//! built so that **there is nothing to delete**: its only constructor takes a
//! `&SessionTrustClass`, and the body it is handed is reduced to a length and a
//! SHA-256 before the constructor returns. A caller holding a third-party
//! payload cannot express a record that contains it.
//!
//! That construction is the one `platform/specs/Third-Party-Web-Integration.md`
//! names as missing for the AHR half: *"there is still no tag type on a
//! third-party payload whose only constructor takes the trust class, which is
//! what would make an untagged third-party payload unrepresentable rather than
//! merely discouraged."* [`ahr_event_stream::AhrEventSummary`] is that type.
//!
//! # Why the records are rendered by hand rather than serialized
//!
//! The same reason the platform's own
//! `third_party::relay::upgrade::render_upgrade_log_line` is: every field is a
//! compile-time constant, a number or a fixed-width digest, and that sentence is
//! checkable over a `format!` whose arguments a reader can enumerate. A derived
//! serializer moves the question to whichever fields the struct happens to carry
//! next year, which is the drift a `#[derive(Serialize)]` on a redaction type
//! quietly introduces.

#![deny(missing_docs)]

pub mod ahr_event_stream;
pub mod request_capture;

use sha2::{Digest as _, Sha256};

/// How many hex characters of an identifier's digest a record carries.
///
/// 12, which is the width
/// `ah_platform_api::third_party::relay::upgrade::CLIENT_DIGEST_HEX_LEN` writes
/// into the relay access-log line and the width the platform's
/// `third_party::object_store` manifest uses. The three agree on purpose: an
/// operator correlating an AHR event, a capture record and an access-log line
/// for one identifier is comparing the same prefix of the same hash, and a
/// different width would make the correlation silently impossible.
pub const ID_DIGEST_HEX_LEN: usize = 12;

/// The full lowercase-hex SHA-256 of `bytes`.
///
/// One implementation, used by both modules, so a digest written into an AHR
/// event and a digest written into a capture record for the same body are the
/// same string.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

/// `sha256:` followed by the first [`ID_DIGEST_HEX_LEN`] hex characters of
/// `identifier`'s SHA-256.
///
/// Identifiers are digested rather than written, because **a credential can be
/// inside an identifier's grammar** — the measured reason the relay's
/// `{client_id}` path segment is digested rather than quoted. A record that
/// wrote the identifier verbatim would be a leak path even with the payload
/// removed.
#[must_use]
pub fn digested_identifier(identifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(identifier.as_bytes());
    let full = hex_lower(&hasher.finalize());
    format!("sha256:{}", &full[..ID_DIGEST_HEX_LEN])
}

/// Lowercase hex of `bytes`, without pulling in a hex crate for eight lines.
fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest is the real SHA-256, checked against the published empty-input
    /// vector rather than against this implementation's own output.
    ///
    /// A self-consistent digest helper is the one shape that makes every
    /// "metadata only" assertion in this crate vacuous: a `sha256_hex` that
    /// returned its input would satisfy every round trip below and leak the
    /// payload through the digest field.
    #[test]
    fn the_digest_is_sha256_and_not_the_input() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // POSITIVE CONTROL for the property every caller relies on: the digest
        // of a payload does not contain the payload.
        let payload = "SENTINEL-abc-value";
        assert!(!sha256_hex(payload.as_bytes()).contains(payload));
        assert_eq!(sha256_hex(payload.as_bytes()).len(), 64);
    }

    /// A digested identifier is a fixed-width prefix, does not echo its input,
    /// and distinguishes two inputs.
    #[test]
    fn a_digested_identifier_is_fixed_width_and_does_not_echo() {
        let digested = digested_identifier("tpwi-tool-result-SENTINEL");
        assert_eq!(digested.len(), "sha256:".len() + ID_DIGEST_HEX_LEN);
        assert!(!digested.contains("SENTINEL"));
        assert_ne!(digested, digested_identifier("tpwi-tool-result-OTHER"));
        // NEGATIVE CONTROL: the same input twice is the same digest, so an
        // operator can join two sinks on it.
        assert_eq!(digested, digested_identifier("tpwi-tool-result-SENTINEL"));
    }

    /// Hex is lowercase and two characters per byte, because both record
    /// renderings are compared as strings and a mixed-case digest would make
    /// the same body hash to two different record lines.
    #[test]
    fn hex_is_lowercase_and_two_characters_per_byte() {
        assert_eq!(hex_lower(&[0x00, 0x0f, 0xff, 0xa5]), "000fffa5");
        assert_eq!(hex_lower(&[]), "");
    }
}
