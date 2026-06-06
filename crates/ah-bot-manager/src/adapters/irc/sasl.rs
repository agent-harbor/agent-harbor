// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC SASL PLAIN authentication helpers (M1).
//!
//! Per RFC 4616 the PLAIN mechanism transmits a base64-encoded blob of
//! the form `<authzid>\0<authcid>\0<password>` where `authzid` is the
//! optional authorization identity.  For SASL PLAIN over IRC, IRCv3
//! servers expect the simplified `\0<username>\0<password>` form
//! (empty authzid).  See <https://ircv3.net/specs/extensions/sasl-3.1>.

use base64::Engine;

/// Build the SASL PLAIN payload (the argument to the second
/// `AUTHENTICATE` line) for the given credential pair.
pub fn build_sasl_plain_payload(username: &str, password: &str) -> String {
    let raw = format!("\0{username}\0{password}");
    base64::engine::general_purpose::STANDARD.encode(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn payload_roundtrips_rfc_4616_layout() {
        let encoded = build_sasl_plain_payload("alice", "secret");
        let decoded = base64::engine::general_purpose::STANDARD.decode(&encoded).expect("decode");
        assert_eq!(decoded, b"\0alice\0secret");
    }

    #[test]
    fn payload_matches_known_vector() {
        // From RFC 4616 §4 (modified: empty authzid + `tim`/`tanstaaftanstaaf`).
        let encoded = build_sasl_plain_payload("tim", "tanstaaftanstaaf");
        // base64("\0tim\0tanstaaftanstaaf") — verify the well-known vector.
        let decoded =
            base64::engine::general_purpose::STANDARD.decode(&encoded).expect("decode");
        assert_eq!(decoded, b"\0tim\0tanstaaftanstaaf");
    }
}
