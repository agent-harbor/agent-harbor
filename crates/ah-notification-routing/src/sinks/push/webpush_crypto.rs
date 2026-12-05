// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cryptography of Web Push: message encryption and VAPID.
//!
//! * **Message encryption** follows RFC 8291 ("Message Encryption for Web
//!   Push", <https://www.rfc-editor.org/rfc/rfc8291>) with the `aes128gcm`
//!   content coding of RFC 8188
//!   (<https://www.rfc-editor.org/rfc/rfc8188>): an ephemeral P-256 key pair
//!   per message, ECDH with the subscriber's `p256dh` key, HKDF keyed by the
//!   subscriber's `auth` secret, and one AES-128-GCM record.
//! * **VAPID** follows RFC 8292 ("Voluntary Application Server
//!   Identification", <https://www.rfc-editor.org/rfc/rfc8292>): an ES256 JWT
//!   whose `aud` is the push service's origin, sent in an
//!   `Authorization: vapid t=<jwt>, k=<public key>` header.
//!
//! The decryption half ([`decrypt_aes128gcm`]) exists so a test push service
//! can prove that what the hub sends is what a browser would decrypt; the hub
//! itself only encrypts.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use p256::{PublicKey, SecretKey};
use rand_core::{OsRng, RngCore as _};
use sha2::Sha256;

/// The record size written into the `aes128gcm` header. Our payloads are at
/// most 3072 bytes (spec § Push), so a single record of this size always
/// holds them.
const RECORD_SIZE: u32 = 4096;

/// Length of an uncompressed SEC1 P-256 point (`0x04 || X || Y`).
const P256_POINT_LEN: usize = 65;

/// Errors from encrypting, decrypting or signing.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WebPushCryptoError {
    /// A key or secret was not valid base64url or had the wrong shape.
    #[error("invalid key material: {0}")]
    InvalidKey(String),
    /// The plaintext does not fit in one record.
    #[error("payload of {0} bytes does not fit in one aes128gcm record")]
    PayloadTooLarge(usize),
    /// The encrypted body was malformed or failed authentication.
    #[error("invalid encrypted body: {0}")]
    InvalidBody(String),
}

/// Decode base64url with or without padding (browsers hand out unpadded
/// keys; some tools pad them).
pub fn b64url_decode(input: &str) -> Result<Vec<u8>, WebPushCryptoError> {
    URL_SAFE_NO_PAD
        .decode(input.trim_end_matches('='))
        .map_err(|e| WebPushCryptoError::InvalidKey(format!("not base64url: {e}")))
}

/// Encode as unpadded base64url, the encoding Web Push uses throughout.
pub fn b64url_encode(input: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(input)
}

fn hkdf_expand(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    // `expand` fails only when `out` exceeds 255 * HashLen; every call here
    // asks for at most 32 bytes.
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, out)
        .expect("HKDF output length is within bounds");
}

/// The content-encryption key and nonce for one message (RFC 8291 § 3.3–3.4,
/// RFC 8188 § 2.2–2.3).
fn derive_cek_and_nonce(
    ecdh_secret: &[u8],
    auth_secret: &[u8],
    ua_public: &[u8],
    as_public: &[u8],
    salt: &[u8],
) -> ([u8; 16], [u8; 12]) {
    // key_info = "WebPush: info" || 0x00 || ua_public || as_public
    let mut key_info = Vec::with_capacity(14 + 2 * P256_POINT_LEN);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let mut ikm = [0u8; 32];
    hkdf_expand(auth_secret, ecdh_secret, &key_info, &mut ikm);

    let mut cek = [0u8; 16];
    hkdf_expand(salt, &ikm, b"Content-Encoding: aes128gcm\0", &mut cek);
    let mut nonce = [0u8; 12];
    hkdf_expand(salt, &ikm, b"Content-Encoding: nonce\0", &mut nonce);
    (cek, nonce)
}

fn parse_public(bytes: &[u8], what: &str) -> Result<PublicKey, WebPushCryptoError> {
    if bytes.len() != P256_POINT_LEN || bytes[0] != 0x04 {
        return Err(WebPushCryptoError::InvalidKey(format!(
            "{what} must be a 65-byte uncompressed P-256 point"
        )));
    }
    PublicKey::from_sec1_bytes(bytes)
        .map_err(|_| WebPushCryptoError::InvalidKey(format!("{what} is not on P-256")))
}

/// Encrypt `plaintext` for one subscriber with explicit ephemeral key and
/// salt. [`encrypt_aes128gcm`] draws both at random; this form exists so the
/// RFC 8291 Appendix A vector can be checked byte for byte.
pub fn encrypt_aes128gcm_with(
    plaintext: &[u8],
    ua_public: &[u8],
    auth_secret: &[u8],
    as_secret: &SecretKey,
    salt: [u8; 16],
) -> Result<Vec<u8>, WebPushCryptoError> {
    let ua_key = parse_public(ua_public, "p256dh")?;
    if auth_secret.len() != 16 {
        return Err(WebPushCryptoError::InvalidKey(
            "auth secret must be 16 bytes".to_string(),
        ));
    }
    // One record holds the plaintext, the 0x02 delimiter and the 16-byte tag
    // (RFC 8188 § 2).
    let max_plaintext = RECORD_SIZE as usize - 16 - 1;
    if plaintext.len() > max_plaintext {
        return Err(WebPushCryptoError::PayloadTooLarge(plaintext.len()));
    }

    let as_public = as_secret.public_key().to_encoded_point(false);
    let as_public = as_public.as_bytes();
    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua_key.as_affine());
    let (cek, nonce) = derive_cek_and_nonce(
        shared.raw_secret_bytes().as_slice(),
        auth_secret,
        ua_public,
        as_public,
        &salt,
    );

    // The last (and only) record ends with the 0x02 padding delimiter.
    let mut record = Vec::with_capacity(plaintext.len() + 1);
    record.extend_from_slice(plaintext);
    record.push(0x02);
    let cipher = Aes128Gcm::new_from_slice(&cek).expect("16-byte key");
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &record,
                aad: &[],
            },
        )
        .map_err(|_| WebPushCryptoError::InvalidBody("encryption failed".to_string()))?;

    // header = salt(16) || rs(4, big-endian) || idlen(1) || keyid(as_public)
    let mut body = Vec::with_capacity(16 + 4 + 1 + P256_POINT_LEN + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(P256_POINT_LEN as u8);
    body.extend_from_slice(as_public);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

/// Encrypt `plaintext` for the subscriber whose keys are `p256dh` and `auth`
/// (both base64url, as the browser's `PushSubscription.toJSON()` gives them).
pub fn encrypt_aes128gcm(
    plaintext: &[u8],
    p256dh: &str,
    auth: &str,
) -> Result<Vec<u8>, WebPushCryptoError> {
    let ua_public = b64url_decode(p256dh)?;
    let auth_secret = b64url_decode(auth)?;
    let as_secret = SecretKey::random(&mut OsRng);
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    encrypt_aes128gcm_with(plaintext, &ua_public, &auth_secret, &as_secret, salt)
}

/// Decrypt an `aes128gcm` Web Push body with the subscriber's private key:
/// what a browser does on receipt. Used by tests that stand in for the push
/// service; returns the plaintext without its padding.
pub fn decrypt_aes128gcm(
    body: &[u8],
    ua_secret: &SecretKey,
    auth_secret: &[u8],
) -> Result<Vec<u8>, WebPushCryptoError> {
    let bad = |m: &str| WebPushCryptoError::InvalidBody(m.to_string());
    if body.len() < 21 {
        return Err(bad("shorter than the header"));
    }
    let salt = &body[..16];
    let idlen = body[20] as usize;
    if idlen != P256_POINT_LEN || body.len() < 21 + idlen + 17 {
        return Err(bad("unexpected key id length"));
    }
    let as_public = &body[21..21 + idlen];
    let ciphertext = &body[21 + idlen..];
    let as_key = parse_public(as_public, "keyid")?;
    let ua_public = ua_secret.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(ua_secret.to_nonzero_scalar(), as_key.as_affine());
    let (cek, nonce) = derive_cek_and_nonce(
        shared.raw_secret_bytes().as_slice(),
        auth_secret,
        ua_public.as_bytes(),
        as_public,
        salt,
    );
    let cipher = Aes128Gcm::new_from_slice(&cek).expect("16-byte key");
    let mut record = cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: ciphertext,
                aad: &[],
            },
        )
        .map_err(|_| bad("authentication failed"))?;
    // Strip trailing zero padding, then the 0x02 last-record delimiter.
    while record.last() == Some(&0) {
        record.pop();
    }
    if record.pop() != Some(0x02) {
        return Err(bad("missing last-record delimiter"));
    }
    Ok(record)
}

/// A subscriber key pair as a browser would create it: the private scalar
/// and the uncompressed public point (`p256dh`), both base64url. Lets a test
/// push service stand in for the browser end.
pub fn subscriber_keypair() -> (String, String) {
    let secret = SecretKey::random(&mut OsRng);
    let public = secret.public_key().to_encoded_point(false);
    (
        b64url_encode(&secret.to_bytes()),
        b64url_encode(public.as_bytes()),
    )
}

/// [`decrypt_aes128gcm`] with base64url keys, as a browser holding
/// `private_b64` and `auth_b64` would decrypt a push body.
pub fn decrypt_for_subscriber(
    body: &[u8],
    private_b64: &str,
    auth_b64: &str,
) -> Result<Vec<u8>, WebPushCryptoError> {
    let secret = SecretKey::from_slice(&b64url_decode(private_b64)?).map_err(|_| {
        WebPushCryptoError::InvalidKey("subscriber private key is not a P-256 scalar".to_string())
    })?;
    decrypt_aes128gcm(body, &secret, &b64url_decode(auth_b64)?)
}

/// A VAPID key pair (RFC 8292 § 3). The private key comes from the
/// credential store; the public key is what `GET /api/v1/push/vapid-public-key`
/// serves and what browsers pass as `applicationServerKey`.
#[derive(Clone)]
pub struct VapidKey {
    signing: SigningKey,
    public_b64: String,
}

impl std::fmt::Debug for VapidKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the private key.
        f.debug_struct("VapidKey").field("public", &self.public_b64).finish()
    }
}

impl VapidKey {
    /// A key from its 32-byte private scalar, base64url-encoded.
    pub fn from_private_b64(private: &str) -> Result<Self, WebPushCryptoError> {
        let raw = b64url_decode(private)?;
        let secret = SecretKey::from_slice(&raw).map_err(|_| {
            WebPushCryptoError::InvalidKey("VAPID private key is not a P-256 scalar".to_string())
        })?;
        Ok(Self::from_secret(secret))
    }

    /// A fresh random key (tests, and first start before a key is stored).
    pub fn generate() -> Self {
        Self::from_secret(SecretKey::random(&mut OsRng))
    }

    fn from_secret(secret: SecretKey) -> Self {
        let public = secret.public_key().to_encoded_point(false);
        Self {
            public_b64: b64url_encode(public.as_bytes()),
            signing: SigningKey::from(secret),
        }
    }

    /// The private scalar, base64url-encoded, for storing the key.
    pub fn private_b64(&self) -> String {
        b64url_encode(&self.signing.to_bytes())
    }

    /// The uncompressed public point, base64url-encoded (RFC 8292 § 3.2).
    pub fn public_b64(&self) -> &str {
        &self.public_b64
    }

    /// The `Authorization` header value for a push to `endpoint`: an ES256
    /// JWT with `aud` = the endpoint's origin, `exp` = `now + ttl_secs`
    /// (at most 24 h, RFC 8292 § 2) and `sub` = `subject`.
    pub fn authorization(
        &self,
        endpoint: &str,
        subject: &str,
        now_unix: u64,
    ) -> Result<String, WebPushCryptoError> {
        let url = url::Url::parse(endpoint)
            .map_err(|e| WebPushCryptoError::InvalidKey(format!("endpoint is not a URL: {e}")))?;
        let aud = url.origin().ascii_serialization();
        // 12 hours: well inside the 24-hour ceiling, long enough for retries.
        let exp = now_unix + 12 * 3600;
        let header = b64url_encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = serde_json::json!({ "aud": aud, "exp": exp, "sub": subject });
        let claims = b64url_encode(claims.to_string().as_bytes());
        let signing_input = format!("{header}.{claims}");
        // JWS ES256 signatures are the raw 64-byte r || s (RFC 7518 § 3.4).
        let signature: Signature = self.signing.sign(signing_input.as_bytes());
        let jwt = format!("{signing_input}.{}", b64url_encode(&signature.to_bytes()));
        Ok(format!("vapid t={jwt}, k={}", self.public_b64))
    }
}

/// Verify a VAPID `Authorization` header against an expected public key and
/// audience; returns the JWT claims. Used by the test push service.
pub fn verify_vapid(
    header: &str,
    expected_public_b64: &str,
    expected_aud: &str,
) -> Result<serde_json::Value, WebPushCryptoError> {
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier as _;
    let bad = |m: &str| WebPushCryptoError::InvalidBody(m.to_string());
    let rest = header.strip_prefix("vapid ").ok_or_else(|| bad("not a vapid header"))?;
    let mut t = None;
    let mut k = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("t=") {
            t = Some(v);
        } else if let Some(v) = part.strip_prefix("k=") {
            k = Some(v);
        }
    }
    let (t, k) = (
        t.ok_or_else(|| bad("no t="))?,
        k.ok_or_else(|| bad("no k="))?,
    );
    if k != expected_public_b64 {
        return Err(bad("k= is not the expected public key"));
    }
    let mut pieces = t.rsplitn(2, '.');
    let sig = b64url_decode(pieces.next().ok_or_else(|| bad("no signature"))?)?;
    let signing_input = pieces.next().ok_or_else(|| bad("no signing input"))?;
    let key = VerifyingKey::from_sec1_bytes(&b64url_decode(k)?).map_err(|_| bad("bad k="))?;
    let sig = Signature::from_slice(&sig).map_err(|_| bad("bad signature encoding"))?;
    key.verify(signing_input.as_bytes(), &sig)
        .map_err(|_| bad("signature does not verify"))?;
    let claims_b64 = signing_input.split('.').nth(1).ok_or_else(|| bad("no claims"))?;
    let claims: serde_json::Value = serde_json::from_slice(&b64url_decode(claims_b64)?)
        .map_err(|_| bad("claims are not JSON"))?;
    if claims["aud"] != expected_aud {
        return Err(bad("aud is not the push service origin"));
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8291 Appendix A ("Intermediate Values for Encryption").
    const PLAINTEXT: &str = "When I grow up, I want to be a watermelon";
    const AS_PRIVATE: &str = "yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw";
    const UA_PUBLIC: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const UA_PRIVATE: &str = "q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94";
    const SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const HEADER: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const CIPHERTEXT: &str =
        "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ";

    fn secret(b64: &str) -> SecretKey {
        SecretKey::from_slice(&b64url_decode(b64).unwrap()).unwrap()
    }

    #[test]
    fn rfc8291_appendix_a_vector_encrypts_byte_for_byte() {
        let salt: [u8; 16] = b64url_decode(SALT).unwrap().try_into().unwrap();
        let body = encrypt_aes128gcm_with(
            PLAINTEXT.as_bytes(),
            &b64url_decode(UA_PUBLIC).unwrap(),
            &b64url_decode(AUTH).unwrap(),
            &secret(AS_PRIVATE),
            salt,
        )
        .unwrap();
        let mut expected = b64url_decode(HEADER).unwrap();
        expected.extend(b64url_decode(CIPHERTEXT).unwrap());
        assert_eq!(b64url_encode(&body), b64url_encode(&expected));
    }

    #[test]
    fn a_random_encryption_decrypts_with_the_subscriber_key() {
        let body = encrypt_aes128gcm(PLAINTEXT.as_bytes(), UA_PUBLIC, AUTH).unwrap();
        let plain =
            decrypt_aes128gcm(&body, &secret(UA_PRIVATE), &b64url_decode(AUTH).unwrap()).unwrap();
        assert_eq!(plain, PLAINTEXT.as_bytes());
    }

    #[test]
    fn a_wrong_auth_secret_fails_authentication() {
        let body = encrypt_aes128gcm(PLAINTEXT.as_bytes(), UA_PUBLIC, AUTH).unwrap();
        let err = decrypt_aes128gcm(&body, &secret(UA_PRIVATE), &[7u8; 16]).unwrap_err();
        assert!(matches!(err, WebPushCryptoError::InvalidBody(_)));
    }

    #[test]
    fn malformed_subscriber_keys_are_refused() {
        assert!(matches!(
            encrypt_aes128gcm(b"x", "AAAA", AUTH),
            Err(WebPushCryptoError::InvalidKey(_))
        ));
        assert!(matches!(
            encrypt_aes128gcm(b"x", UA_PUBLIC, "AAAA"),
            Err(WebPushCryptoError::InvalidKey(_))
        ));
    }

    #[test]
    fn an_oversized_payload_is_refused() {
        let big = vec![b'a'; 4096];
        assert_eq!(
            encrypt_aes128gcm(&big, UA_PUBLIC, AUTH),
            Err(WebPushCryptoError::PayloadTooLarge(4096))
        );
    }

    #[test]
    fn vapid_header_verifies_with_the_public_key_and_origin_audience() {
        let key = VapidKey::generate();
        let header = key
            .authorization(
                "https://push.example.net/wpush/abc?x=1",
                "mailto:ops@example.org",
                1_800_000_000,
            )
            .unwrap();
        let claims = verify_vapid(&header, key.public_b64(), "https://push.example.net").unwrap();
        assert_eq!(claims["sub"], "mailto:ops@example.org");
        assert_eq!(claims["exp"], 1_800_000_000u64 + 12 * 3600);
        // Another key's public half does not verify it.
        let other = VapidKey::generate();
        assert!(verify_vapid(&header, other.public_b64(), "https://push.example.net").is_err());
        // Nor does a different audience.
        assert!(verify_vapid(&header, key.public_b64(), "https://other.example.net").is_err());
    }

    #[test]
    fn vapid_private_key_round_trips() {
        let key = VapidKey::generate();
        let again = VapidKey::from_private_b64(&key.private_b64()).unwrap();
        assert_eq!(key.public_b64(), again.public_b64());
        assert!(!format!("{key:?}").contains(&key.private_b64()));
    }
}
