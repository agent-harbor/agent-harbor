// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote holder's wire protocol: one greeting, then one request line and
//! one response line per exchange, in the same spirit as the SDS13 custodian
//! line protocol (`ah_key_custody::protocol`).
//!
//! ```text
//! holder -> client   AH-REMOTE-HOLDER/1 READY
//! holder -> client   CHALLENGE <hex 32-byte challenge>
//! client -> holder   GET-SHARE <hex device_pub> <hex recipient_pub> <hex challenge> <hex signature>
//! holder -> client   SERVED <hex sealed-share-blob>
//!                  | REFUSED <code> <detail>
//! ```
//!
//! The holder sends the greeting, then a fresh one-time `CHALLENGE`; the client
//! signs a request bound to that challenge with its device-bound key. The
//! holder serves only a paired device whose signature verifies and whose
//! challenge was issued and not yet spent; a second use of the same challenge
//! (a replayed request) is refused.
//!
//! The signed context is the canonical, length-prefixed concatenation of the
//! device public key, the recipient public key and the challenge, so none of
//! the three can be substituted without breaking the signature.

use crate::error::{HolderError, Result};
use core::fmt;

/// The greeting the holder sends first, without its newline.
pub const GREETING: &str = "AH-REMOTE-HOLDER/1 READY";

/// The signature label for a holder request (see [`ah_vault_crypto::sign`]'s
/// `sign_context`).
pub const REQUEST_LABEL: &[u8] = b"AH/holder/request/v1";

/// Length of a challenge in bytes.
pub const CHALLENGE_LEN: usize = 32;

/// A request from a client to the holder: release the holder's share, sealed to
/// the client's recipient key, authenticated by the device-bound signature over
/// the challenge.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareRequest {
    /// The client's device-bound signing public key (its paired identity).
    pub device_pub: [u8; 32],
    /// The X25519 recipient key the holder seals the share to.
    pub recipient_pub: [u8; 32],
    /// The holder-issued one-time challenge this request answers.
    pub challenge: [u8; CHALLENGE_LEN],
    /// The device-bound signature over [`ShareRequest::signing_context`].
    pub signature: [u8; 64],
}

impl fmt::Debug for ShareRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Public keys and a challenge are not secret, but print them as short
        // hashes anyway to keep logs terse and uniform.
        f.debug_struct("ShareRequest")
            .field("device_pub", &hex::encode(&self.device_pub[..4]))
            .field("challenge", &hex::encode(&self.challenge[..4]))
            .finish_non_exhaustive()
    }
}

impl ShareRequest {
    /// The canonical, length-prefixed context the device key signs: the device
    /// public key, the recipient public key and the challenge. Length prefixes
    /// make the field boundaries unambiguous so no field can be shifted.
    pub fn signing_context(
        device_pub: &[u8; 32],
        recipient_pub: &[u8; 32],
        challenge: &[u8; CHALLENGE_LEN],
    ) -> Vec<u8> {
        let mut ctx = Vec::with_capacity(8 * 3 + 32 + 32 + CHALLENGE_LEN);
        for field in [&device_pub[..], &recipient_pub[..], &challenge[..]] {
            ctx.extend_from_slice(&(field.len() as u64).to_be_bytes());
            ctx.extend_from_slice(field);
        }
        ctx
    }

    /// This request's signing context.
    pub fn context(&self) -> Vec<u8> {
        Self::signing_context(&self.device_pub, &self.recipient_pub, &self.challenge)
    }

    /// Encode the request line, without its newline.
    pub fn encode(&self) -> String {
        format!(
            "GET-SHARE {} {} {} {}",
            hex::encode(self.device_pub),
            hex::encode(self.recipient_pub),
            hex::encode(self.challenge),
            hex::encode(self.signature),
        )
    }

    /// Parse a request line (without its newline).
    pub fn parse(line: &str) -> Result<Self> {
        let rest = line
            .strip_prefix("GET-SHARE ")
            .ok_or(HolderError::Malformed("not a GET-SHARE line"))?;
        let mut parts = rest.split(' ');
        let device_pub = parse_array::<32>(parts.next())?;
        let recipient_pub = parse_array::<32>(parts.next())?;
        let challenge = parse_array::<CHALLENGE_LEN>(parts.next())?;
        let signature = parse_array::<64>(parts.next())?;
        if parts.next().is_some() {
            return Err(HolderError::Malformed("trailing data in GET-SHARE line"));
        }
        Ok(Self {
            device_pub,
            recipient_pub,
            challenge,
            signature,
        })
    }
}

/// Why the holder refused a request. The codes are stable wire tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    /// The request line could not be parsed.
    Malformed,
    /// The signing device key is not one this holder has paired.
    Unpaired,
    /// The device-bound signature did not verify over the request context.
    BadSignature,
    /// The challenge was already spent — a replayed request.
    Replay,
    /// The challenge was never issued by this holder (forged or stale).
    UnknownChallenge,
}

impl RefusalCode {
    /// The code's wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Unpaired => "unpaired",
            Self::BadSignature => "bad-signature",
            Self::Replay => "replay",
            Self::UnknownChallenge => "unknown-challenge",
        }
    }

    /// Every code, for parsing.
    pub const ALL: [Self; 5] = [
        Self::Malformed,
        Self::Unpaired,
        Self::BadSignature,
        Self::Replay,
        Self::UnknownChallenge,
    ];

    /// The code a wire spelling names.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == text)
    }
}

impl fmt::Display for RefusalCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A refusal: a stable code and a human-readable detail that names no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// What kind of refusal.
    pub code: RefusalCode,
    /// Why, for the log and the client.
    pub detail: String,
}

impl Refusal {
    /// A refusal with `code` and `detail`.
    pub fn new(code: RefusalCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

/// The holder's answer to a request.
#[derive(Clone, PartialEq, Eq)]
pub enum Response {
    /// Served: the holder's share, sealed to the client's recipient key with
    /// the challenge as AAD (opaque sealed-box bytes, never the raw share).
    Served(Vec<u8>),
    /// Refused.
    Refused(Refusal),
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // Never print the sealed bytes; show only the length.
            Self::Served(blob) => {
                f.debug_tuple("Served").field(&format!("{} sealed bytes", blob.len())).finish()
            }
            Self::Refused(refusal) => f.debug_tuple("Refused").field(refusal).finish(),
        }
    }
}

impl Response {
    /// Encode the response line, without its newline. Line breaks in a detail
    /// are replaced so a detail cannot forge a second line.
    pub fn encode(&self) -> String {
        match self {
            Self::Served(blob) => format!("SERVED {}", hex::encode(blob)),
            Self::Refused(refusal) => format!(
                "REFUSED {} {}",
                refusal.code,
                refusal.detail.replace(['\n', '\r'], " ")
            ),
        }
    }

    /// Parse a response line (without its newline).
    pub fn parse(line: &str) -> Result<Self> {
        if let Some(hex_blob) = line.strip_prefix("SERVED ") {
            let blob =
                hex::decode(hex_blob).map_err(|_| HolderError::Malformed("share not hex"))?;
            return Ok(Self::Served(blob));
        }
        if let Some(rest) = line.strip_prefix("REFUSED ") {
            let (code, detail) = rest.split_once(' ').unwrap_or((rest, ""));
            let code =
                RefusalCode::parse(code).ok_or(HolderError::Malformed("unknown refusal code"))?;
            return Ok(Self::Refused(Refusal::new(code, detail)));
        }
        Err(HolderError::Malformed("not a response line"))
    }
}

/// Parse a lowercase hex token into an `N`-byte array.
fn parse_array<const N: usize>(token: Option<&str>) -> Result<[u8; N]> {
    let token = token.ok_or(HolderError::Malformed("missing request field"))?;
    let bytes = hex::decode(token).map_err(|_| HolderError::Malformed("request field not hex"))?;
    bytes
        .try_into()
        .map_err(|_| HolderError::Malformed("request field wrong length"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_bad_ones_are_rejected() {
        let request = ShareRequest {
            device_pub: [1u8; 32],
            recipient_pub: [2u8; 32],
            challenge: [3u8; CHALLENGE_LEN],
            signature: [4u8; 64],
        };
        assert_eq!(ShareRequest::parse(&request.encode()).unwrap(), request);
        assert!(ShareRequest::parse("PING").is_err());
        assert!(ShareRequest::parse("GET-SHARE zz zz zz zz").is_err());
        assert!(ShareRequest::parse("GET-SHARE 00 00 00 00").is_err());
    }

    #[test]
    fn responses_round_trip() {
        let served = Response::Served(vec![9u8; 48]);
        assert_eq!(Response::parse(&served.encode()).unwrap(), served);
        for code in RefusalCode::ALL {
            let refused = Response::Refused(Refusal::new(code, "device pub 0a1b…"));
            assert_eq!(Response::parse(&refused.encode()).unwrap(), refused);
        }
        assert!(Response::parse("SERVED zz").is_err());
        assert!(Response::parse("REFUSED no-such-code x").is_err());
    }

    #[test]
    fn a_detail_cannot_inject_a_second_line() {
        let refused = Response::Refused(Refusal::new(
            RefusalCode::Unpaired,
            "device pub x\nSERVED 00",
        ));
        let line = refused.encode();
        assert!(!line.contains('\n'));
        assert!(matches!(Response::parse(&line), Ok(Response::Refused(_))));
    }
}
