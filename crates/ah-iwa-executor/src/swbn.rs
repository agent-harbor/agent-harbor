// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore bstr forgeable nopad swbn tstr unhex unpadded unreachability webbundle webpackage WICG

//! The Signed Web Bundle integrity block (**version 2**), the Ed25519 signature
//! over it, and the `isolated-app://` origin the signing key determines.
//!
//! # The origin is the key, which is the whole point of this milestone
//!
//! A DNS origin is whatever the party that controls DNS and TLS says it is, so
//! an executor served from one cannot claim operator-non-exfiltration: the
//! operator can serve different bytes tomorrow at the same origin and the
//! browser will treat them as the same principal, with the same origin-bound
//! PRF and the same IndexedDB. An `isolated-app://` origin is
//! `base32(public_key || type_suffix)`, so *the origin changes if the signing
//! key changes* and there is no authority that can point it elsewhere.
//!
//! That is necessary and — as the milestone's own framing says — **not
//! sufficient**, because Chromium will auto-update an IWA on the developer's
//! signature alone, preserving the origin. The signature here proves *who*
//! built a bundle; it says nothing about whether anyone agreed to run it. That
//! second half is [`crate::downgrade`].
//!
//! # Where the format came from, and who arbitrates it
//!
//! `WICG/webpackage`'s `explainers/integrity-signature.md`, cross-checked
//! against the Chromium binary that has to accept the result — which is the
//! arbiter that matters, and which settled a real ambiguity. The magic is
//!
//! ```text
//!   f0 9f 96 8b f0 9f 93 a6     "🖋📦"
//! ```
//!
//! and a plausible reading of the pen emoji gives `96 8a` (U+1F58A, a different
//! pen) instead. `tests/tpwi_m24_chromium_iwa.rs` searches the shipped Chromium
//! for both and finds `968b` and not `968a` — **after** establishing that the
//! instrument finds two strings the binary certainly contains
//! (`--enable-features` and `IsolatedWebApps`), because an answer from a
//! mis-aimed grep reads exactly like a wrong constant. The control matters here
//! more than usual: a first attempt aimed at `bin/chromium`, which on this host
//! is a `bash` wrapper, and found **nothing at all** — including the control.
//!
//! The same binary says *"Integrity Block V1 has been deprecated since M129.
//! Please re-sign your bundle"*, which is why only v2 is implemented and there
//! is no v1 arm.
//!
//! And the browser settled something the byte probe could not: see
//! [`INTEGRITY_BLOCK_VERSION_V2`], whose first value was wrong and which every
//! other arbiter in this crate passed.
//!
//! ```text
//! integrity-block = [
//!   magic:   h'F0 9F 96 8B F0 9F 93 A6',
//!   version: bstr .size 4,                      ; "2b\0\0" for v2 -- see
//!                                               ; INTEGRITY_BLOCK_VERSION_V2,
//!                                               ; whose first value was wrong
//!                                               ; and which only Chromium caught
//!   attributes: { "webBundleId" => tstr },
//!   signature-list: [ +integrity-signature ],
//! ]
//! integrity-signature-ed25519 = [
//!   { "ed25519PublicKey" => bstr .size 32 },
//!   signature: bstr .size 64,
//! ]
//! ```
//!
//! and the signature covers six concatenated elements, each length-prefixed
//! with a 64-bit big-endian count:
//!
//! ```text
//!   u64be(64) || sha512(web bundle)
//!   u64be(n)  || the MINIMAL integrity block  (identical, with an EMPTY signature list)
//!   u64be(m)  || the signature's own attributes map
//! ```
//!
//! The length prefixes are what make the concatenation unambiguous, and the
//! "minimal" block is what lets a second signature be added without
//! invalidating the first.
//!
//! # `verify_strict`, deliberately
//!
//! Plain `verify` accepts small-order public keys and non-canonical scalar
//! encodings. Here the public key **is the origin**, so a small-order key would
//! be an origin whose signatures are forgeable by anybody — the bundle ID would
//! name a principal that is not a principal. `verify_strict` refuses those, and
//! [`SignedWebBundleId::from_public_key`] is the only producer of an ID.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::base32;
use crate::cbor::{self, CborError, CborReader};
use crate::digest::sha512;

/// `🖋📦` — the integrity block's magic, verified against the shipped Chromium.
pub const INTEGRITY_BLOCK_MAGIC: [u8; 8] = [0xf0, 0x9f, 0x96, 0x8b, 0xf0, 0x9f, 0x93, 0xa6];

/// `"2b\0\0"` — the version-2 integrity block.
///
/// # This constant was wrong, and only the browser could say so
///
/// It was first written `"2\0\0\0"`, by analogy with the web bundle's own
/// `"b2\0\0"` version magic and from a reading of the explainer. Chromium
/// refused the bundle and said exactly what it wanted:
///
/// ```text
/// ERROR:.../isolated_web_app_dev_install_manager.cc:555]
///   Isolated Web App command line installation failed: Failed to get
///   IsolationInfo: Failed to read the integrity block of the signed web
///   bundle: Unexpected version bytes: expected `2b\0\0` (for v2).
/// ```
///
/// Two things are worth recording about that. The wrong value was **plausible**
/// — the bundle's version magic really is `b2\0\0`, so the digits-then-letter
/// ordering reads like a typo in the other direction — and it was **invisible to
/// every other arbiter in this crate**: the CBOR was valid, the base32 was
/// valid, the Ed25519 signature verified, and `verify`/`sign` agreed with each
/// other perfectly, because they share this constant. A round trip through a
/// pair of functions that share a wrong constant passes. That is the whole
/// argument for keeping a browser in the loop, and it is the second time this
/// campaign has been bitten by a self-consistent pair.
///
/// There is no v1 arm: Chromium deprecated it in M129 — *"Integrity Block V1 has
/// been deprecated since M129. Please re-sign your bundle"*, a string the byte
/// probe in `tests/tpwi_m24_chromium_iwa.rs` finds in the shipped binary — and
/// an arm nothing can produce is a published constant claiming a case is
/// handled.
pub const INTEGRITY_BLOCK_VERSION_V2: [u8; 4] = [b'2', b'b', 0, 0];

/// The integrity block's one attribute key.
pub const WEB_BUNDLE_ID_ATTRIBUTE: &str = "webBundleId";

/// The Ed25519 signature entry's one attribute key.
pub const ED25519_PUBLIC_KEY_ATTRIBUTE: &str = "ed25519PublicKey";

/// The three bytes appended to an Ed25519 public key before base32 encoding.
///
/// The type suffix is what makes a bundle ID self-describing: an ECDSA P-256 ID
/// carries a different suffix and a different length, which is why Chromium can
/// say *"must be exactly %zu characters long (for Ed25519) or %zu characters
/// long (for ECDSA P-256)"* without being told which it is looking at.
pub const ED25519_TYPE_SUFFIX: [u8; 3] = [0x00, 0x01, 0x02];

/// The length of an Ed25519 Signed Web Bundle ID, in base32 characters.
///
/// Derived rather than written: 32 key bytes plus 3 suffix bytes is 35 bytes,
/// 280 bits, exactly 56 base32 characters with no padding. The derivation is
/// the check — a literal `56` could drift from the suffix length beside it.
pub const ED25519_BUNDLE_ID_LEN: usize = ((32 + ED25519_TYPE_SUFFIX.len()) * 8).div_ceil(5);

/// The URL scheme an Isolated Web App is served on.
pub const ISOLATED_APP_SCHEME: &str = "isolated-app";

/// Why a signed bundle was not accepted.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SwbnError {
    /// The leading bytes were not an integrity block.
    #[error("the file does not begin with a Signed Web Bundle integrity block")]
    NotAnIntegrityBlock,
    /// A version other than 2.
    ///
    /// Carries what was found, because *"Integrity Block V1 has been deprecated
    /// since M129. Please re-sign your bundle"* is the only actionable thing to
    /// say to somebody holding a v1 bundle.
    #[error("integrity block version {found:?} is not the supported version {supported:?}")]
    UnsupportedVersion {
        /// The four version bytes found.
        found: [u8; 4],
        /// What is supported.
        supported: [u8; 4],
    },
    /// The block's CBOR did not have the expected shape.
    #[error("the integrity block is malformed: {0}")]
    Malformed(#[from] CborError),
    /// The attributes map did not carry `webBundleId`.
    #[error(
        "the `{WEB_BUNDLE_ID_ATTRIBUTE}` field in the integrity block attributes is missing or \
         malformed"
    )]
    MissingWebBundleId,
    /// A signature entry's attributes did not carry an Ed25519 public key.
    #[error("the signature entry carries no `{ED25519_PUBLIC_KEY_ATTRIBUTE}`")]
    MissingPublicKey,
    /// An empty signature list.
    #[error("the signature stack must contain at least one signature")]
    NoSignatures,
    /// A public key or signature of the wrong length.
    #[error("expected {expected} bytes for {what} but found {found}")]
    WrongLength {
        /// What was being read.
        what: &'static str,
        /// How many bytes were expected.
        expected: usize,
        /// How many there were.
        found: usize,
    },
    /// A public key that is not a valid Ed25519 point, or is small-order.
    #[error("the public key is not a usable Ed25519 verifying key: {detail}")]
    UnusablePublicKey {
        /// Why.
        detail: String,
    },
    /// The signature did not verify over the bundle.
    #[error(
        "the Ed25519 signature does not verify over this bundle; the bytes are not the bytes the \
         key signed"
    )]
    SignatureDoesNotVerify,
    /// The ID in the attributes is not the ID the signing key derives.
    ///
    /// Chromium refuses the same thing in the same words: *"The Web Bundle ID
    /// (%s) derived from the integrity block does not match the expected Web
    /// Bundle ID (%s)"*. Here it is checked against the key *in the block*, so
    /// a bundle cannot nominate an origin it was not signed for.
    #[error(
        "the bundle declares the id `{declared}` but its signing key derives `{derived}`; an \
         `{ISOLATED_APP_SCHEME}://` origin is the key, so a declared id that is not the key's is \
         an origin the signature does not cover"
    )]
    DeclaredIdIsNotTheKeys {
        /// What the attributes said.
        declared: String,
        /// What the key derives.
        derived: String,
    },
    /// The bundle's id is not the one the verifier expected.
    #[error("this bundle is `{found}`; the expected origin is `{expected}`")]
    WrongBundleId {
        /// What the bundle is.
        found: String,
        /// What was expected.
        expected: String,
    },
    /// An id that is not a possible Ed25519 bundle id.
    #[error(
        "an Ed25519 signed web bundle id must be exactly {ED25519_BUNDLE_ID_LEN} characters long, \
         but `{id}` is {len}"
    )]
    NotABundleId {
        /// The string.
        id: String,
        /// Its length.
        len: usize,
    },
}

/// A Signed Web Bundle ID: `base32(public_key || type_suffix)`, lowercase and
/// unpadded.
///
/// # One producer
///
/// [`Self::from_public_key`]. Private field, no `Default`, no `Deserialize`, and
/// [`Self::parse`] round-trips through a key — so a value of this type is
/// always the base32 of **some** usable Ed25519 verifying key rather than an
/// arbitrary 56-character string. That matters because the ID is used as an
/// origin, and an origin that is not a key is an origin nobody can sign for.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct SignedWebBundleId(String);

impl SignedWebBundleId {
    /// Derive the ID from a verifying key.
    pub fn from_public_key(key: &VerifyingKey) -> Self {
        let mut material = Vec::with_capacity(32 + ED25519_TYPE_SUFFIX.len());
        material.extend_from_slice(key.as_bytes());
        material.extend_from_slice(&ED25519_TYPE_SUFFIX);
        Self(base32::encode(&material))
    }

    /// Parse an ID, refusing anything that is not the base32 of a usable
    /// Ed25519 key plus the type suffix.
    ///
    /// # Errors
    ///
    /// [`SwbnError::NotABundleId`] for a wrong length or an undecodable string,
    /// [`SwbnError::UnusablePublicKey`] when the decoded bytes are not an
    /// Ed25519 point, and [`SwbnError::WrongLength`] for a wrong type suffix.
    pub fn parse(id: &str) -> Result<Self, SwbnError> {
        if id.len() != ED25519_BUNDLE_ID_LEN {
            return Err(SwbnError::NotABundleId {
                id: id.to_string(),
                len: id.len(),
            });
        }
        let decoded = base32::decode(id).map_err(|_| SwbnError::NotABundleId {
            id: id.to_string(),
            len: id.len(),
        })?;
        // `split_at_checked`, not `split_at`. The infallible form is sound
        // **only because the length check above returned early** — 56 base32
        // characters decode to exactly 35 bytes — and an index justified by a
        // sibling check is precisely what the next real edit breaks.
        //
        // The census found this (row `S10`). With that check deleted,
        // `parse("my")` decodes to **one** byte and the infallible split aborts
        // the process; and [`crate::downgrade::strong_tier_origin`] calls this
        // function on the origin an executor **presents**, so the abort sat one
        // deleted `if` away from attacker-supplied input. The standard's rule is
        // not to tighten the probe but to make the downstream fallible, so that
        // is what this is.
        let Some((key_bytes, suffix)) = decoded.split_at_checked(32) else {
            return Err(SwbnError::NotABundleId {
                id: id.to_string(),
                len: id.len(),
            });
        };
        if suffix != ED25519_TYPE_SUFFIX {
            return Err(SwbnError::WrongLength {
                what: "the Ed25519 type suffix",
                expected: ED25519_TYPE_SUFFIX.len(),
                found: suffix.len(),
            });
        }
        let key = verifying_key(key_bytes)?;
        // Derived rather than returning the input: if the two disagree the
        // input was not canonical, and a non-canonical spelling of an origin is
        // a second origin.
        Ok(Self::from_public_key(&key))
    }

    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The serialized origin, `isolated-app://<id>`.
    ///
    /// No trailing slash: this is an *origin*, and the trailing slash belongs to
    /// a URL. The distinction has cost this campaign a round before.
    pub fn origin(&self) -> String {
        format!("{ISOLATED_APP_SCHEME}://{}", self.0)
    }

    /// The root URL, `isolated-app://<id>/`.
    pub fn root_url(&self) -> String {
        format!("{ISOLATED_APP_SCHEME}://{}/", self.0)
    }
}

impl std::fmt::Display for SignedWebBundleId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn verifying_key(bytes: &[u8]) -> Result<VerifyingKey, SwbnError> {
    let array: [u8; 32] = bytes.try_into().map_err(|_| SwbnError::WrongLength {
        what: "an Ed25519 public key",
        expected: 32,
        found: bytes.len(),
    })?;
    VerifyingKey::from_bytes(&array).map_err(|err| SwbnError::UnusablePublicKey {
        detail: err.to_string(),
    })
}

/// The signature's own attributes map, serialized: `{ "ed25519PublicKey" => key }`.
fn signature_attributes(key: &VerifyingKey) -> Vec<u8> {
    let mut out = Vec::new();
    cbor::write_map_header(&mut out, 1);
    cbor::write_text(&mut out, ED25519_PUBLIC_KEY_ATTRIBUTE);
    cbor::write_bytes(&mut out, key.as_bytes());
    out
}

/// The integrity block, with the signature list the caller supplies.
///
/// `signatures` empty gives the **minimal** block the signature is taken over.
fn integrity_block(id: &SignedWebBundleId, signatures: &[(&VerifyingKey, &[u8; 64])]) -> Vec<u8> {
    let mut out = Vec::new();
    cbor::write_array_header(&mut out, 4);
    cbor::write_bytes(&mut out, &INTEGRITY_BLOCK_MAGIC);
    cbor::write_bytes(&mut out, &INTEGRITY_BLOCK_VERSION_V2);
    cbor::write_map_header(&mut out, 1);
    cbor::write_text(&mut out, WEB_BUNDLE_ID_ATTRIBUTE);
    cbor::write_text(&mut out, id.as_str());
    cbor::write_array_header(&mut out, signatures.len() as u64);
    for (key, signature) in signatures {
        cbor::write_array_header(&mut out, 2);
        out.extend_from_slice(&signature_attributes(key));
        cbor::write_bytes(&mut out, &signature[..]);
    }
    out
}

/// The six length-prefixed elements the Ed25519 signature covers.
///
/// Exposed because the signing side and the verifying side must compute the
/// identical bytes, and two copies of this concatenation would be two chances
/// to disagree about a length prefix — the shape that produces a signature
/// scheme that verifies only its own output.
pub fn data_to_be_signed(id: &SignedWebBundleId, key: &VerifyingKey, web_bundle: &[u8]) -> Vec<u8> {
    let bundle_hash = sha512(web_bundle);
    let minimal = integrity_block(id, &[]);
    let attributes = signature_attributes(key);
    let mut out = Vec::with_capacity(8 * 3 + bundle_hash.len() + minimal.len() + attributes.len());
    for part in [
        bundle_hash.as_slice(),
        minimal.as_slice(),
        attributes.as_slice(),
    ] {
        out.extend_from_slice(&(part.len() as u64).to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

/// Sign `web_bundle` and return the `.swbn` bytes.
///
/// The integrity block is prepended, so `.swbn = integrity block || web
/// bundle`, which is the relationship [`verify`] relies on and the reason the
/// measurement is taken over the whole file.
pub fn sign(key: &SigningKey, web_bundle: &[u8]) -> Vec<u8> {
    let verifying = key.verifying_key();
    let id = SignedWebBundleId::from_public_key(&verifying);
    let signature: [u8; 64] = key.sign(&data_to_be_signed(&id, &verifying, web_bundle)).to_bytes();
    let mut out = integrity_block(&id, &[(&verifying, &signature)]);
    out.extend_from_slice(web_bundle);
    out
}

/// What a verified `.swbn` is.
///
/// Private fields, no public constructor: the only producer is [`verify`], so
/// holding one is the statement *"these bytes carry a v2 integrity block whose
/// declared id is the id its own signing key derives, and whose Ed25519
/// signature verifies strictly over the web bundle that follows"*.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedSignedBundle {
    id: SignedWebBundleId,
    key: VerifyingKey,
    integrity_block_len: usize,
    web_bundle_len: usize,
    _sealed: (),
}

impl VerifiedSignedBundle {
    /// The bundle's id, and therefore its origin.
    pub fn id(&self) -> &SignedWebBundleId {
        &self.id
    }

    /// The signing key.
    pub fn signing_key(&self) -> &VerifyingKey {
        &self.key
    }

    /// Where the web bundle starts within the `.swbn` bytes.
    pub fn integrity_block_len(&self) -> usize {
        self.integrity_block_len
    }

    /// How many bytes of web bundle followed.
    pub fn web_bundle_len(&self) -> usize {
        self.web_bundle_len
    }
}

/// Verify a `.swbn`.
///
/// # The order, stated as what the code does
///
/// 1. The magic and the version, so a v1 bundle gets the message that tells its
///    holder what to do rather than a signature failure.
/// 2. The attributes' declared id, the signature entry's key, and the
///    signature, read with the bounded reader.
/// 3. The key must be a usable Ed25519 verifying key — `verify_strict` below
///    would catch a small-order key, but refusing it here means the *origin*
///    is refused rather than one signature over it.
/// 4. The declared id must be the id the key derives. Without this a bundle
///    could claim another app's origin and be installed under it.
/// 5. `verify_strict` over [`data_to_be_signed`].
///
/// # Errors
///
/// [`SwbnError`], one arm per stage, so a fixture can assert *which* stage
/// answered.
pub fn verify(swbn: &[u8]) -> Result<VerifiedSignedBundle, SwbnError> {
    let mut reader = CborReader::new(swbn);
    let items = reader.read_array_header().map_err(|_| SwbnError::NotAnIntegrityBlock)?;
    if items != 4 {
        return Err(SwbnError::NotAnIntegrityBlock);
    }
    let magic = reader.read_bytes().map_err(|_| SwbnError::NotAnIntegrityBlock)?;
    if magic != INTEGRITY_BLOCK_MAGIC {
        return Err(SwbnError::NotAnIntegrityBlock);
    }
    let version = reader.read_bytes()?;
    let version: [u8; 4] = version.try_into().map_err(|_| SwbnError::UnsupportedVersion {
        found: [0; 4],
        supported: INTEGRITY_BLOCK_VERSION_V2,
    })?;
    if version != INTEGRITY_BLOCK_VERSION_V2 {
        return Err(SwbnError::UnsupportedVersion {
            found: version,
            supported: INTEGRITY_BLOCK_VERSION_V2,
        });
    }
    let attributes = reader.read_map_header()?;
    let mut declared: Option<String> = None;
    for _ in 0..attributes {
        let name = reader.read_text()?;
        let value = reader.read_text()?;
        if name == WEB_BUNDLE_ID_ATTRIBUTE {
            declared = Some(value.to_string());
        }
    }
    let declared = declared.ok_or(SwbnError::MissingWebBundleId)?;

    let signatures = reader.read_array_header()?;
    if signatures == 0 {
        return Err(SwbnError::NoSignatures);
    }
    // The first entry is the one that has to verify. A second signature is a
    // co-signature and is not what the origin is derived from; nothing here
    // treats "some signature verified" as sufficient.
    let mut chosen: Option<(VerifyingKey, [u8; 64])> = None;
    for index in 0..signatures {
        let entry = reader.read_array_header()?;
        if entry != 2 {
            return Err(SwbnError::Malformed(CborError::WrongMajorType {
                expected: "a two-element signature entry",
                found: 4,
                position: reader.position(),
            }));
        }
        let entry_attributes = reader.read_map_header()?;
        let mut key: Option<VerifyingKey> = None;
        for _ in 0..entry_attributes {
            let name = reader.read_text()?;
            let value = reader.read_bytes()?;
            if name == ED25519_PUBLIC_KEY_ATTRIBUTE {
                key = Some(verifying_key(value)?);
            }
        }
        let key = key.ok_or(SwbnError::MissingPublicKey)?;
        let signature = reader.read_bytes()?;
        let signature: [u8; 64] = signature.try_into().map_err(|_| SwbnError::WrongLength {
            what: "an Ed25519 signature",
            expected: 64,
            found: 64,
        })?;
        if index == 0 {
            chosen = Some((key, signature));
        }
    }
    let (key, signature) = chosen.ok_or(SwbnError::NoSignatures)?;

    let derived = SignedWebBundleId::from_public_key(&key);
    if derived.as_str() != declared {
        return Err(SwbnError::DeclaredIdIsNotTheKeys {
            declared,
            derived: derived.as_str().to_string(),
        });
    }

    let integrity_block_len = reader.position();
    let web_bundle = &swbn[integrity_block_len..];
    key.verify_strict(
        &data_to_be_signed(&derived, &key, web_bundle),
        &Signature::from_bytes(&signature),
    )
    .map_err(|_| SwbnError::SignatureDoesNotVerify)?;

    Ok(VerifiedSignedBundle {
        id: derived,
        key,
        integrity_block_len,
        web_bundle_len: web_bundle.len(),
        _sealed: (),
    })
}

/// RFC 8032 section 7.1's Ed25519 test vectors, as
/// `(secret key, public key, message, signature)` in hex.
///
/// The external arbiter for the signature scheme. `ed25519-dalek` is a vetted
/// implementation, so the risk is not its arithmetic — it is that this crate
/// feeds it the wrong bytes, or is swapped for something subtly different. A
/// published vector catches both; a round trip through [`sign`] and [`verify`]
/// catches neither, because a consistent pair of wrong functions passes it.
pub const RFC_8032_ED25519_VECTORS: &[(&str, &str, &str, &str)] = &[
    (
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "",
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    ),
    (
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        "72",
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    ),
    (
        "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
        "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        "af82",
        "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    fn key(byte: u8) -> SigningKey {
        SigningKey::from_bytes(&[byte; 32])
    }

    fn bundle() -> Vec<u8> {
        let mut builder = crate::bundle::WebBundleBuilder::new();
        builder.push(crate::bundle::BundledResource::new(
            "/index.html",
            "text/html;charset=utf-8",
            b"<!doctype html>".to_vec(),
        ));
        builder.build().expect("builds")
    }

    /// The signature scheme is arbitrated by RFC 8032 section 7.1, in both
    /// directions, before anything in this module is believed.
    ///
    /// The vectors fix the secret-to-public derivation, the signature over an
    /// empty message, a one-byte message and a two-byte message — the three
    /// lengths the RFC publishes short vectors for, which between them pin the
    /// `dom2`/`SHA-512` domain the scheme uses.
    #[test]
    fn rfc_8032_arbitrates_the_signature_scheme() {
        assert_eq!(RFC_8032_ED25519_VECTORS.len(), 3);
        for (secret, public, message, expected) in RFC_8032_ED25519_VECTORS {
            let secret: [u8; 32] = unhex(secret).try_into().expect("32 bytes");
            let signing = SigningKey::from_bytes(&secret);
            assert_eq!(
                crate::digest::hex(signing.verifying_key().as_bytes()),
                *public,
                "RFC 8032: the public key must be the one the RFC derives"
            );
            let message = unhex(message);
            assert_eq!(
                crate::digest::hex(&signing.sign(&message).to_bytes()),
                *expected,
                "RFC 8032: the signature over {} byte(s) must match",
                message.len()
            );
            // And the strict verifier accepts the RFC's own signature.
            let signature: [u8; 64] = unhex(expected).try_into().expect("64 bytes");
            signing
                .verifying_key()
                .verify_strict(&message, &Signature::from_bytes(&signature))
                .expect("the RFC's signature verifies strictly");
        }
    }

    /// The bundle id's length is 56 and is *derived* from the suffix length, so
    /// the two cannot drift apart.
    ///
    /// Chromium holds the same number — *"An Ed25519 signed web bundle ID must
    /// be exactly %zu characters long"* — and it is the constraint that fails
    /// first if the type suffix is wrong.
    #[test]
    fn the_bundle_id_is_fifty_six_base32_characters() {
        assert_eq!(ED25519_TYPE_SUFFIX, [0x00, 0x01, 0x02]);
        assert_eq!(ED25519_BUNDLE_ID_LEN, 56);
        // The arithmetic, spelled out independently of the constant: 35 bytes
        // is 280 bits and 280 / 5 is exactly 56, with no padding character.
        assert_eq!((32 + 3) * 8, 280);
        assert_eq!(280 % 5, 0);
        let id = SignedWebBundleId::from_public_key(&key(7).verifying_key());
        assert_eq!(id.as_str().len(), ED25519_BUNDLE_ID_LEN);
        assert!(id.as_str().chars().all(|c| c.is_ascii_lowercase() || ('2'..='7').contains(&c)));
        assert_eq!(id.origin(), format!("isolated-app://{}", id.as_str()));
        assert_eq!(id.root_url(), format!("{}/", id.origin()));
        // Round-tripping through `parse` must give the identical id, and a
        // different key must give a different one.
        assert_eq!(SignedWebBundleId::parse(id.as_str()).expect("parses"), id);
        assert_ne!(
            SignedWebBundleId::from_public_key(&key(8).verifying_key()),
            id,
            "the origin IS the key, so two keys are two origins"
        );
    }

    /// The round trip, and the five ways it must fail — each asserted by its
    /// own refusal value, each reached with one variable changed from a bundle
    /// that verifies.
    #[test]
    fn verification_refuses_each_tampering_at_its_own_stage() {
        let signing = key(3);
        let web_bundle = bundle();
        let swbn = sign(&signing, &web_bundle);
        let verified = verify(&swbn).expect("the bundle this module signed verifies");
        assert_eq!(
            verified.id(),
            &SignedWebBundleId::from_public_key(&signing.verifying_key())
        );
        assert_eq!(verified.web_bundle_len(), web_bundle.len());
        assert_eq!(
            &swbn[verified.integrity_block_len()..],
            web_bundle.as_slice()
        );

        // (1) Not an integrity block at all.
        assert_eq!(verify(&web_bundle), Err(SwbnError::NotAnIntegrityBlock));
        assert_eq!(verify(&[]), Err(SwbnError::NotAnIntegrityBlock));

        // (2) The version. One variable: the version bytes, in place.
        let mut v1 = swbn.clone();
        let version_at = swbn
            .windows(4)
            .position(|w| w == INTEGRITY_BLOCK_VERSION_V2)
            .expect("the version is in the block");
        v1[version_at] = b'1';
        assert_eq!(
            verify(&v1),
            Err(SwbnError::UnsupportedVersion {
                found: [b'1', b'b', 0, 0],
                supported: INTEGRITY_BLOCK_VERSION_V2,
            })
        );

        // (3) The web bundle's bytes, with the signature untouched.
        let mut tampered = swbn.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(verify(&tampered), Err(SwbnError::SignatureDoesNotVerify));

        // (4) A declared id that is not the signing key's. Built by signing
        // with one key and re-serializing the block with another key's id,
        // which is the attack: claim another app's origin.
        let other = SignedWebBundleId::from_public_key(&key(4).verifying_key());
        let verifying = signing.verifying_key();
        let signature: [u8; 64] =
            signing.sign(&data_to_be_signed(&other, &verifying, &web_bundle)).to_bytes();
        let mut claimed = integrity_block(&other, &[(&verifying, &signature)]);
        claimed.extend_from_slice(&web_bundle);
        match verify(&claimed) {
            Err(SwbnError::DeclaredIdIsNotTheKeys { declared, derived }) => {
                assert_eq!(declared, other.as_str());
                assert_eq!(
                    derived,
                    SignedWebBundleId::from_public_key(&verifying).as_str()
                );
            }
            other => panic!("a declared id that is not the key's must be refused: {other:?}"),
        }

        // (5) An empty signature list.
        let mut unsigned = integrity_block(&SignedWebBundleId::from_public_key(&verifying), &[]);
        unsigned.extend_from_slice(&web_bundle);
        assert_eq!(verify(&unsigned), Err(SwbnError::NoSignatures));

        // The positive control for the whole set: the untouched bundle still
        // verifies after all of the above, so none of the five refusals is the
        // answer to everything.
        assert!(verify(&swbn).is_ok());
    }

    /// Signing is deterministic, which is what lets a release rebuild
    /// byte-identically.
    ///
    /// Ed25519 is deterministic by construction (RFC 8032 derives the nonce
    /// from the key and the message), so this is a check that nothing in the
    /// pipeline introduced randomness — a timestamp, a map iteration order, a
    /// temporary path.
    #[test]
    fn signing_the_same_bundle_twice_gives_the_same_bytes() {
        let signing = key(5);
        let web_bundle = bundle();
        let first = sign(&signing, &web_bundle);
        let second = sign(&signing, &web_bundle);
        assert_eq!(first, second);
        // And a different key gives different bytes, so the equality above is
        // not the equality of a function ignoring its input.
        assert_ne!(sign(&key(6), &web_bundle), first);
    }

    /// `data_to_be_signed` is six length-prefixed elements in the published
    /// order, checked field by field against the bytes rather than as a blob.
    ///
    /// The length prefixes are the part a reimplementation gets wrong, and a
    /// signature over a mis-prefixed concatenation verifies perfectly against
    /// itself — which is exactly the self-arbitration the campaign has already
    /// paid for once.
    #[test]
    fn the_signed_payload_is_the_published_six_element_concatenation() {
        let signing = key(9);
        let verifying = signing.verifying_key();
        let id = SignedWebBundleId::from_public_key(&verifying);
        let web_bundle = bundle();
        let payload = data_to_be_signed(&id, &verifying, &web_bundle);

        let mut at = 0usize;
        let mut next = |expected: &[u8], what: &str| {
            let declared = u64::from_be_bytes(payload[at..at + 8].try_into().expect("8 bytes"));
            assert_eq!(
                declared as usize,
                expected.len(),
                "{what}: the length prefix"
            );
            at += 8;
            assert_eq!(
                &payload[at..at + expected.len()],
                expected,
                "{what}: the bytes"
            );
            at += expected.len();
        };
        next(
            &crate::digest::sha512(&web_bundle),
            "the web bundle's SHA-512",
        );
        next(&integrity_block(&id, &[]), "the minimal integrity block");
        next(
            &signature_attributes(&verifying),
            "the signature attributes",
        );
        assert_eq!(at, payload.len(), "nothing follows the sixth element");

        // The minimal block really has an EMPTY signature list: `0x80`.
        let minimal = integrity_block(&id, &[]);
        assert_eq!(*minimal.last().expect("non-empty"), 0x80);
        // And the signed block does not.
        let signed = sign(&signing, &web_bundle);
        assert!(signed.starts_with(&minimal[..minimal.len() - 1]));
        assert_ne!(signed[minimal.len() - 1], 0x80);
    }

    /// An id string that is not a key is refused, and the three refusal shapes
    /// are distinguished.
    #[test]
    fn an_id_that_is_not_a_key_is_not_an_id() {
        // Wrong length.
        assert!(matches!(
            SignedWebBundleId::parse("abc"),
            Err(SwbnError::NotABundleId { len: 3, .. })
        ));
        // Right length, not in the alphabet.
        let bad_alphabet = "1".repeat(ED25519_BUNDLE_ID_LEN);
        assert!(matches!(
            SignedWebBundleId::parse(&bad_alphabet),
            Err(SwbnError::NotABundleId { .. })
        ));
        // Right length and alphabet, wrong type suffix: take a real id and
        // change only the suffix bytes before re-encoding. One variable.
        let real = SignedWebBundleId::from_public_key(&key(11).verifying_key());
        let mut decoded = base32::decode(real.as_str()).expect("a real id decodes");
        decoded[32] = 0xff;
        let wrong_suffix = base32::encode(&decoded);
        assert_eq!(wrong_suffix.len(), ED25519_BUNDLE_ID_LEN);
        assert!(matches!(
            SignedWebBundleId::parse(&wrong_suffix),
            Err(SwbnError::WrongLength {
                what: "the Ed25519 type suffix",
                ..
            })
        ));
        // The positive control, one variable back.
        assert!(SignedWebBundleId::parse(real.as_str()).is_ok());
    }

    /// **No input of any length makes `parse` abort** — the premise the
    /// `split_at_checked` above rests on, asserted rather than assumed.
    ///
    /// # Why a sweep and why it stays SURVIVED in the census
    ///
    /// Census row `S10` deletes the length check and survived, which looked
    /// like a coverage gap and was in fact a **latent abort**: with the check
    /// gone, a short-but-decodable id reached an infallible `split_at`. The fix
    /// makes the split fallible, and the standard predicts exactly what that
    /// does to the row — *"a panic-to-refusal fix can remove the detection
    /// along with the abort"* — so `S10` is expected to stay SURVIVED, now as a
    /// genuine **equivalent mutant**: both forms return a refusal. That is a
    /// strictly better state than a SURVIVED row concealing an abort, and
    /// saying so is the point.
    ///
    /// What this sweep buys is the premise: the refusal holds over the **whole
    /// length domain** rather than at the 56 the fixtures happen to use, so the
    /// unreachability argument is asserted instead of guessed.
    #[test]
    fn no_id_of_any_length_makes_parse_abort() {
        // Every length from 0 to 64, built from the real alphabet so the input
        // DECODES where its length permits — a sweep over strings that fail the
        // decoder would exercise the decoder rather than the split.
        let real = SignedWebBundleId::from_public_key(&key(21).verifying_key());
        for len in 0..=64usize {
            let candidate: String = real.as_str().chars().cycle().take(len).collect();
            assert_eq!(candidate.len(), len);
            match SignedWebBundleId::parse(&candidate) {
                Ok(parsed) => assert_eq!(
                    parsed.as_str().len(),
                    ED25519_BUNDLE_ID_LEN,
                    "a parsed id is always {ED25519_BUNDLE_ID_LEN} characters"
                ),
                // Assert the refusal VALUE, not merely that it refused. M26
                // unit 8 measured census row `S10` SURVIVED in pass 3 and found
                // the reason is not equivalence: at `len == 64` the base32
                // decode succeeds (64 is 0 mod 8 with a zero padding residue),
                // so with the length check deleted `split_at_checked(32)`
                // leaves an 8-byte suffix and the mutant refuses
                // `WrongLength` where the shipped code refuses `NotABundleId`.
                // This sweep already fed that input and threw the error away,
                // which is the standard's own rule one shape over: a fixture
                // that only observes the refusal tests termination, not the
                // decision.
                //
                // `56` is transcribed as a BARE LITERAL rather than as
                // `ED25519_BUNDLE_ID_LEN` or arithmetic on it, because a
                // control derived from the constant it guards moves when the
                // constant moves.
                Err(error) => {
                    assert_ne!(len, 56, "length 56 must parse, not refuse");
                    assert_eq!(
                        error,
                        SwbnError::NotABundleId {
                            id: candidate.clone(),
                            len,
                        },
                        "every length but 56 must be refused as NOT A BUNDLE ID"
                    );
                }
            }
        }
        // And the one length that can succeed does, so the sweep is not
        // satisfied by a function that refuses everything.
        assert!(SignedWebBundleId::parse(real.as_str()).is_ok());
    }

    /// A truncated `.swbn` is a refusal, not a panic — axis 4 driven through
    /// the public entry point rather than through the reader's API.
    #[test]
    fn every_truncation_of_a_signed_bundle_is_a_refusal() {
        let swbn = sign(&key(13), &bundle());
        for cut in 0..swbn.len() {
            // The only requirement is that it does not abort and does not
            // succeed: a prefix of a signed bundle is not a signed bundle.
            assert!(
                verify(&swbn[..cut]).is_err(),
                "a {cut}-byte prefix of a {}-byte bundle must not verify",
                swbn.len()
            );
        }
        assert!(verify(&swbn).is_ok(), "the whole bundle still verifies");
    }

    /// A single-byte mutation anywhere in the file is refused.
    ///
    /// A sweep rather than examples, because the examples-based version of this
    /// test is the one that misses a stage: there is no region of a `.swbn`
    /// that may change without changing either the declared origin or the
    /// signature's subject.
    #[test]
    fn no_single_byte_of_a_signed_bundle_is_free() {
        let swbn = sign(&key(17), &bundle());
        let mut accepted = Vec::new();
        for index in 0..swbn.len() {
            let mut mutated = swbn.clone();
            mutated[index] ^= 0x01;
            if verify(&mutated).is_ok() {
                accepted.push(index);
            }
        }
        assert!(
            accepted.is_empty(),
            "flipping a bit at these offsets still verified: {accepted:?}"
        );
    }
}
