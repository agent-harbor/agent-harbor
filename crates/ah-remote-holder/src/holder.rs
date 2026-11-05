// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote holder: it holds one share of a split read key and serves it,
//! sealed, to a paired client whose signed request carries a fresh challenge.
//!
//! The holder is the networked sibling of the SDS13 custodian
//! (`ah_key_custody`): the custodian serves a MAC under a key it never
//! releases; the holder serves its *share* of a split key, sealed to the
//! requesting device, and only after it has (1) recognised the device as paired,
//! (2) verified the device-bound signature over the request, and (3) confirmed
//! the request answers a challenge it issued and has not already spent. The
//! third check is the anti-replay gate: a challenge is one-time, so a replayed
//! request presents an already-spent challenge and is refused.

use crate::device::DeviceKey;
use crate::error::Result;
use crate::pairing::{PAIRING_NONCE_LEN, PairingOffer};
use crate::protocol::{CHALLENGE_LEN, REQUEST_LABEL, Refusal, RefusalCode, Response, ShareRequest};
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_vault_crypto::wrap::{RecipientPublicKey, seal_to_recipient};
use std::collections::HashSet;

/// A remote holder of one share of a split read key.
pub struct RemoteHolder {
    /// The holder's own identity key (its public half appears in the pairing
    /// short code).
    identity: ProvenanceSigner,
    /// The device public keys this holder has paired, by raw bytes.
    paired: HashSet<[u8; 32]>,
    /// The holder's share of the split read key. Never sent in the clear; it
    /// is sealed to the requesting device.
    holder_share: Vec<u8>,
    /// Challenges issued and not yet spent.
    outstanding: HashSet<[u8; CHALLENGE_LEN]>,
    /// Challenges already spent, kept so a replay is recognised.
    spent: HashSet<[u8; CHALLENGE_LEN]>,
}

impl RemoteHolder {
    /// Build a holder that will serve `holder_share` to paired devices.
    pub fn new(holder_share: Vec<u8>) -> Self {
        Self {
            identity: ProvenanceSigner::generate(),
            paired: HashSet::new(),
            holder_share,
            outstanding: HashSet::new(),
            spent: HashSet::new(),
        }
    }

    /// The holder's identity public key (shown to a pairing client).
    pub fn identity_pub(&self) -> [u8; 32] {
        self.identity.verifying_key().to_bytes()
    }

    /// Mint a pairing offer for a client, binding the client's device public
    /// key to a fresh pairing nonce. The caller shows
    /// [`PairingOffer::short_code`] and, once the human confirms it matches the
    /// client's screen, commits with [`RemoteHolder::confirm_pairing`].
    pub fn begin_pairing(&self, client_device_pub: [u8; 32]) -> Result<PairingOffer> {
        let mut nonce = [0u8; PAIRING_NONCE_LEN];
        getrandom::fill(&mut nonce)?;
        Ok(PairingOffer {
            holder_identity_pub: self.identity_pub(),
            client_device_pub,
            nonce,
        })
    }

    /// Record the offer's client device key as paired. Called only after the
    /// human confirmed the two short codes match.
    pub fn confirm_pairing(&mut self, offer: &PairingOffer) {
        self.paired.insert(offer.client_device_pub);
    }

    /// Whether `device_pub` is a paired device.
    pub fn is_paired(&self, device_pub: &[u8; 32]) -> bool {
        self.paired.contains(device_pub)
    }

    /// Issue a fresh one-time challenge for the next request.
    pub fn issue_challenge(&mut self) -> Result<[u8; CHALLENGE_LEN]> {
        let mut challenge = [0u8; CHALLENGE_LEN];
        getrandom::fill(&mut challenge)?;
        self.outstanding.insert(challenge);
        Ok(challenge)
    }

    /// Serve (or refuse) a request. The three refusals — unpaired device,
    /// bad signature, replayed/unknown challenge — are distinct wire codes.
    pub fn serve(&mut self, request: &ShareRequest) -> Response {
        // 1. The device must be one we paired.
        if !self.is_paired(&request.device_pub) {
            return Response::Refused(Refusal::new(
                RefusalCode::Unpaired,
                format!(
                    "device {} is not paired",
                    hex::encode(&request.device_pub[..4])
                ),
            ));
        }

        // 2. The device-bound signature must verify over the request context.
        //    An unparseable device key is treated as a bad signature; we never
        //    panic on attacker-influenced input.
        let verified = ah_vault_crypto::sign::ProvenanceVerifier::from_bytes(request.device_pub)
            .and_then(|verifier| {
                verifier.verify_context(REQUEST_LABEL, &request.context(), &request.signature)
            });
        if verified.is_err() {
            return Response::Refused(Refusal::new(
                RefusalCode::BadSignature,
                "device signature did not verify",
            ));
        }

        // 3. Anti-replay: the challenge must be one we issued and have not
        //    spent. Check "spent" first so a replay reports as a replay rather
        //    than as an unknown challenge.
        if self.spent.contains(&request.challenge) {
            return Response::Refused(Refusal::new(RefusalCode::Replay, "challenge already spent"));
        }
        if !self.outstanding.remove(&request.challenge) {
            return Response::Refused(Refusal::new(
                RefusalCode::UnknownChallenge,
                "challenge was never issued",
            ));
        }
        self.spent.insert(request.challenge);

        // Serve: seal the share to the device's recipient key, bound to the
        // challenge so the sealed blob cannot be replayed into another request.
        let recipient = RecipientPublicKey::from_bytes(request.recipient_pub);
        match seal_to_recipient(&recipient, &self.holder_share, &request.challenge) {
            Ok(blob) => Response::Served(blob),
            // Sealing only fails on an internal crypto error, not on
            // attacker input; surface it as a bad-signature-class refusal
            // rather than panicking.
            Err(_) => Response::Refused(Refusal::new(
                RefusalCode::BadSignature,
                "could not seal share to recipient",
            )),
        }
    }
}

/// Build a signed share request from a device key for a holder-issued
/// `challenge`. The client side of the protocol.
pub fn build_request(device: &DeviceKey, challenge: [u8; CHALLENGE_LEN]) -> ShareRequest {
    let device_pub = device.device_pub();
    let recipient_pub = device.recipient_pub_bytes();
    let context = ShareRequest::signing_context(&device_pub, &recipient_pub, &challenge);
    let signature = device.sign_context(REQUEST_LABEL, &context);
    ShareRequest {
        device_pub,
        recipient_pub,
        challenge,
        signature,
    }
}
