// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The voice endpoint protocol, shared by the hub and the endpoint
//! (`specs/Voice-Apps.md` § "Pairing and signed requests";
//! `specs/REST-Service/API.md` § Voice Input, TTS, and Calls, "Voice
//! endpoints").
//!
//! - [`code`]: the 6-digit pairing code both sides derive, which the user
//!   types on a trusted device (step 3).
//! - [`request`]: the signature every endpoint request carries after
//!   pairing, its verification against the 60 s clock window, and the nonce
//!   window that refuses a replay (step 6).
//! - [`key`]: the endpoint's Ed25519 device key, made on first start and kept
//!   in a file only the endpoint's user can read (step 1).
//! - [`hub_tls`] (feature `tls`): the TLS an endpoint's client uses for the
//!   hub, as the link decides.
//! - [`hub_link`]: the string an endpoint is given to find its hub and to
//!   recognise it ("The hub's certificate").
//! - [`wire`]: the bodies of the pairing routes.
//! - [`heartbeat`]: the 30 s beat every endpoint sends (§ Health).
//! - [`segment`]: VAD-forward speech segments on the wire (§ Endpoints too
//!   slow for a spotter).
//! - [`config`]: an endpoint's entry in `voice-endpoints.toml`, parsed by the
//!   hub and the endpoint alike (§ Endpoint configuration).
//!
//! The crate does no I/O beyond the key file: the hub and the endpoint bring
//! their own HTTP.

pub mod code;
pub mod config;
pub mod heartbeat;
pub mod hub_link;
#[cfg(feature = "tls")]
pub mod hub_tls;
pub mod key;
pub mod request;
pub mod segment;
pub mod wire;

use base64::Engine as _;

/// Encode bytes as base64url without padding, the form keys, nonces and
/// signatures take on the wire.
pub fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode base64url (no padding) into exactly `N` bytes.
pub fn b64_fixed<const N: usize>(text: &str) -> Option<[u8; N]> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text.trim()).ok()?;
    bytes.try_into().ok()
}

/// A fresh random nonce of `N` bytes from the OS.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).expect("the OS random source is available");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_round_trips_and_refuses_wrong_lengths() {
        let bytes = [7u8; 32];
        assert_eq!(b64_fixed::<32>(&b64(&bytes)), Some(bytes));
        assert_eq!(b64_fixed::<32>(&b64(&[1u8; 31])), None);
        assert_eq!(b64_fixed::<32>("not base64!"), None);
    }

    #[test]
    fn random_bytes_differ() {
        assert_ne!(random_bytes::<32>(), random_bytes::<32>());
    }
}
