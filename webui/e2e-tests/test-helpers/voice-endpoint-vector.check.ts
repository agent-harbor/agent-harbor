/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A known vector for the endpoint's signed requests: a home screen and the hub
 * must agree byte for byte. The same numbers are pinned on the hub's side by
 * `a_known_vector_signs_byte_for_byte` in
 * `crates/ah-voice-endpoint/src/request.rs`, so this check and that test
 * together show that {@link requestSignature} signs what the hub verifies,
 * without a hub.
 *
 * The signature is Ed25519 (RFC 8032), which is deterministic: one key and one
 * message give one signature. The vector was computed with the RFC's reference
 * code, checked against the RFC's own test vectors first.
 *
 * Run: `node --experimental-strip-types webui/e2e-tests/test-helpers/voice-endpoint-vector.check.ts`.
 * It prints one line and exits 0, or throws.
 */

import { strict as assert } from 'node:assert';
import { createPrivateKey, createPublicKey } from 'node:crypto';

import { requestSignature } from './voice-endpoint.ts';

/** The seed: the bytes 1 to 32. */
const SEED = Buffer.from(Array.from({ length: 32 }, (_, i) => i + 1));
/** Its public key, base64url: the endpoint a start is signed as. */
const PUBLIC_KEY = 'ebVWLo_mVPlAeLES6KmLp5AfhTrmlb7X4OORC60ElmQ';
const METHOD = 'POST';
const PATH = '/api/v1/voice/endpoints/pairings';
const TIMESTAMP = '2026-12-25T10:00:00.000Z';
/** The bytes 0 to 15, base64url. */
const NONCE = 'AAECAwQFBgcICQoLDA0ODw';
const BODY = '{"deviceName":"Kitchen speaker"}';
const SIGNATURE =
  'tODGE0Xz0miO85fP3IPWmgs_QeaAd3Lh2ThBtSuFNgaNnrJsxu4nUX5_bt51qfRoi9puJ8FP57m_6iZJnJztCQ';

// PKCS #8 for an Ed25519 seed (RFC 8410 section 7): a fixed prefix, then the 32 bytes.
const PKCS8_ED25519_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex');
const privateKey = createPrivateKey({
  key: Buffer.concat([PKCS8_ED25519_PREFIX, SEED]),
  format: 'der',
  type: 'pkcs8',
});

const jwk = createPublicKey(privateKey).export({ format: 'jwk' });
assert.equal(jwk.x, PUBLIC_KEY, 'the seed gives another public key');

const signed = (method: string, body: string) =>
  requestSignature(
    privateKey,
    PUBLIC_KEY,
    method,
    PATH,
    TIMESTAMP,
    NONCE,
    Buffer.from(body, 'utf8'),
  );
assert.equal(signed(METHOD, BODY), SIGNATURE, 'the signature differs from the known vector');
// The method is signed upper-case, as the hub does.
assert.equal(signed('post', BODY), SIGNATURE, 'a lower-case method is not signed as the hub does');
// Anti-vacuity: another body gives another signature.
assert.notEqual(signed(METHOD, '{}'), SIGNATURE, 'the body is not signed');
console.log('voice-endpoint signing: the known vector matches');
