// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS20 acceptance test `test_holder_refuses_unpaired_client`.
//!
//! The holder serves a request signed by the paired client key and refuses one
//! from an unpaired key and a replayed request. This test uses no mocks: the
//! holder, the pairing short code, the device-bound signatures and the sealed
//! share are all the genuine crate logic over invented in-memory fixtures. The
//! protocol is exercised over its own wire encoding (request line → response
//! line) in-process, which the milestone permits.

use ah_remote_holder::protocol::{RefusalCode, Response, ShareRequest};
use ah_remote_holder::{ClientPairing, DeviceKey, RemoteHolder, build_request};
use ah_vault_crypto::wrap::open_sealed;

/// Drive one exchange through the wire encoding: encode the request, parse it,
/// serve it, encode the response, parse it back. Returns the parsed response,
/// so the test asserts against exactly what crosses the wire.
fn exchange(holder: &mut RemoteHolder, request: &ShareRequest) -> Response {
    let line = request.encode();
    let parsed = ShareRequest::parse(&line).expect("a well-formed request line parses");
    assert_eq!(
        &parsed, request,
        "wire round-trip must preserve the request"
    );
    let response = holder.serve(&parsed);
    let response_line = response.encode();
    Response::parse(&response_line).expect("a well-formed response line parses")
}

#[test]
fn test_holder_refuses_unpaired_client() {
    // An invented holder share (its real identity is just "some 32 bytes the
    // holder guards"); never printed.
    let holder_share = vec![0xA5u8; 33]; // 1 x-coord byte + 32 share bytes shape, opaque here
    let mut holder = RemoteHolder::new(holder_share.clone());

    let paired = DeviceKey::generate();
    let unpaired = DeviceKey::generate();

    // --- Pairing, confirmed by a short code shown on both screens ----------
    let offer = holder.begin_pairing(paired.device_pub()).expect("pairing offer");

    // The client derives its own code from the material the holder sent it
    // (the holder's identity key and the pairing nonce) plus its own device
    // key. The two codes must be identical — that is what the human compares.
    let client_view = ClientPairing::new(&paired, *offer.holder_identity_pub(), *offer.nonce());
    let holder_code = offer.short_code();
    let client_code = client_view.short_code();
    assert_eq!(
        holder_code, client_code,
        "the short code must match on both sides"
    );
    assert_eq!(holder_code.len(), 6);

    // The code genuinely depends on both sides' material: an attacker who
    // substituted the holder key (a MITM) would show a different code, so the
    // human comparison would fail. Here: a different device key yields a
    // different code under the same offer material.
    let other_device = DeviceKey::generate();
    let mitm_view = ClientPairing::new(&other_device, *offer.holder_identity_pub(), *offer.nonce());
    assert_ne!(
        holder_code,
        mitm_view.short_code(),
        "a different device under the same offer must not collide on the code"
    );

    holder.confirm_pairing(&offer);
    assert!(holder.is_paired(&paired.device_pub()));
    assert!(!holder.is_paired(&unpaired.device_pub()));

    // --- Positive control: the paired client is served --------------------
    let challenge = holder.issue_challenge().expect("challenge");
    let request = build_request(&paired, challenge);
    let response = exchange(&mut holder, &request);
    let sealed = match response {
        Response::Served(ref blob) => blob.clone(),
        other => panic!("paired client must be served, got {other:?}"),
    };
    // The served blob is the holder's share, sealed to the paired device and
    // bound to the challenge: only this device opens it, and it recovers the
    // real share. This makes the refusals below non-vacuous — the holder does
    // serve a real, usable share to the right client.
    let recovered = open_sealed(paired.recipient(), &sealed, &challenge)
        .expect("the paired device opens its sealed share");
    assert_eq!(
        recovered, holder_share,
        "the served share is the holder share"
    );
    // A different device cannot open the sealed share.
    assert!(
        open_sealed(unpaired.recipient(), &sealed, &challenge).is_err(),
        "the sealed share is readable only by the addressed device"
    );

    // --- Refusal (a): a request signed by an unpaired/unknown key ---------
    let challenge_b = holder.issue_challenge().expect("challenge");
    let unpaired_request = build_request(&unpaired, challenge_b);
    match exchange(&mut holder, &unpaired_request) {
        Response::Refused(refusal) => {
            assert_eq!(refusal.code, RefusalCode::Unpaired);
        }
        other => panic!("an unpaired device must be refused, got {other:?}"),
    }

    // --- Refusal (b): a replayed request ----------------------------------
    // A fresh challenge, served once (consumes the one-time challenge), then
    // the identical request replayed: the second use is refused as a replay.
    let challenge_c = holder.issue_challenge().expect("challenge");
    let replayable = build_request(&paired, challenge_c);
    assert!(
        matches!(exchange(&mut holder, &replayable), Response::Served(_)),
        "the first use of a fresh challenge is served"
    );
    match exchange(&mut holder, &replayable) {
        Response::Refused(refusal) => {
            assert_eq!(
                refusal.code,
                RefusalCode::Replay,
                "a second use of the same challenge is a replay"
            );
        }
        other => panic!("a replayed request must be refused, got {other:?}"),
    }

    // --- Bonus negative control: a paired device but a forged signature ----
    // (the device is paired, so this must reach and fail the signature check,
    // proving the signature is actually verified and not merely parsed).
    let challenge_d = holder.issue_challenge().expect("challenge");
    let mut forged = build_request(&paired, challenge_d);
    forged.signature[0] ^= 0x01;
    match exchange(&mut holder, &forged) {
        Response::Refused(refusal) => assert_eq!(refusal.code, RefusalCode::BadSignature),
        other => panic!("a forged signature must be refused, got {other:?}"),
    }
    // And the challenge it carried was not spent by the failed request: it is
    // still outstanding, so a correctly signed request for it is served.
    let good = build_request(&paired, challenge_d);
    assert!(
        matches!(exchange(&mut holder, &good), Response::Served(_)),
        "a bad signature must not consume the challenge"
    );
}
