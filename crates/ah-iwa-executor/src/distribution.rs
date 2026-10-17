// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore swbn multibase multicodec multihash bafkrei ipns dnslink nixbase
// cspell:ignore afkrei arfsq auprhhfomao bafkreia bafkreifzjut bafkreigks bafkreihdwdcefgh bafybei cbpe chunker dqkjv gtaeiwnss gzqkghjwqfllxk ipfs IPFS koao nhyekklss ojee sixm unpadded uzcmw xedzdetojuzjevtenxquvyku xxfpvqrrwonchxcnu ysco

//! Content-addressed distribution: `sha256(canonical .swbn bytes)` as the
//! measurement, and a CIDv1 as the **immutable** locator.
//!
//! # The deliverable, and the two different things it asks for
//!
//! > Content-addressed distribution with `sha256(canonical .swbn bytes)` as the
//! > measurement and the CID as an immutable locator; each release logs
//! > `{artifact_sha256, cid, signature, build_derivation_hash}`; verification
//! > checks **both** the digest and the CID↔bytes relationship. No IPNS or
//! > mutable names.
//!
//! "Both" is load-bearing and it is easy to under-deliver. Checking the digest
//! establishes *these bytes are the release*. Checking the CID establishes *this
//! locator names these bytes*. A release record whose digest is right and whose
//! CID is a different release's is a record that will fetch the wrong bundle
//! from a correct-looking manifest, and a verifier that recomputes the CID from
//! the digest it just checked has verified nothing — it has restated one fact
//! twice.
//!
//! So the independence that matters is that the locator is **decoded from the
//! record** rather than **computed from the digest**: [`verify_distribution`]
//! parses the declared CID and takes the digest *the locator itself carries*.
//!
//! **Not two independent comparisons, and an earlier draft of this paragraph
//! claimed that.** The census corrected it: row `P04` replaces
//! `cid.digest() != &measured` with `cid.digest_hex() != record.artifact_sha256`
//! and **survives**, because by the time that line runs the digest check has
//! already established `record.artifact_sha256 == measured_hex` — so the two
//! comparisons are the same comparison. What is genuinely independent is the
//! *source* of the value being compared, which is what rows `P03` (delete the
//! CID check entirely) and `P10` (return the input spelling instead of the
//! canonical one) probe, and both are CAUGHT.
//!
//! # Why a CID is immutable and a name is not
//!
//! A CIDv1 is `<version><multicodec><multihash>` — the digest is *in the
//! locator*, so a locator that resolves to different bytes does not resolve at
//! all. An IPNS name, a DNSLink name, or any `/ipns/…` path is a **pointer**
//! whose holder can repoint it, which is the DNS problem this whole milestone
//! exists to escape: it would reintroduce exactly the authority an
//! `isolated-app://` origin removes. [`ContentId::parse`] therefore refuses a
//! mutable name by its own refusal arm rather than by failing to decode, because
//! "that is not base32" is the wrong thing to tell somebody who wrote `/ipns/`.
//!
//! # How the CID is arbitrated
//!
//! The campaign's rule is that an implementation is arbitrated by a published
//! vector, never by its own output. [`PUBLISHED_CID_VECTORS`] carries four, and
//! the first is the canonical published CIDv1 of the ASCII bytes `hello world`:
//!
//! ```text
//!   bafkreifzjut3te2nhyekklss27nh3k72ysco7y32koao5eei66wof36n5e
//! ```
//!
//! Every row was additionally reproduced by two programs that are not this
//! crate — GNU coreutils' `sha256sum` and GNU coreutils' `base32` — with the
//! multihash prefix supplied by hand:
//!
//! ```text
//!   printf 'hello world' | sha256sum
//!   { printf '\x01\x55\x12\x20'; <the digest as raw bytes>; } | base32 | tr A-Z a-z | tr -d =
//! ```
//!
//! That matters for a reason the first vector alone does not cover: `base32` is
//! the one component this crate implements itself, so a differential against a
//! reference base32 is a check on *our* encoder over a 36-byte input, which is
//! longer than any RFC 4648 section 10 vector.

use serde::{Deserialize, Serialize};

use crate::base32;
use crate::digest::{hex, sha256};

/// Multibase prefix `b`: RFC 4648 base32, lowercase, unpadded.
///
/// The only multibase this module accepts. A CID in base58btc (`Qm…`, CIDv0) or
/// base16 names the same bytes and is a *second spelling of one locator*, which
/// is the same objection the CBOR reader makes to a non-shortest length and the
/// base32 decoder makes to non-zero padding bits: the locator is an identity, and
/// an identity with two spellings compares equal to neither.
pub const MULTIBASE_BASE32_LOWER: char = 'b';

/// CID version 1.
pub const CID_VERSION_1: u8 = 0x01;

/// Multicodec `raw` (0x55): the bytes are the bytes, with no UnixFS wrapper.
///
/// `raw` rather than `dag-pb` because the `.swbn` is **one** object and the
/// measurement is over the whole file. A `dag-pb`/UnixFS CID of the same file
/// depends on the chunker's block size, so two IPFS implementations can produce
/// two different locators for one release — and the deliverable's measurement is
/// `sha256(canonical .swbn bytes)`, which only a `raw` CID carries directly.
pub const MULTICODEC_RAW: u8 = 0x55;

/// Multihash code for SHA2-256.
pub const MULTIHASH_SHA2_256: u8 = 0x12;

/// SHA2-256's digest length, as the multihash records it.
pub const SHA2_256_DIGEST_LEN: u8 = 0x20;

/// The CID's binary prefix: version, codec, hash function, digest length.
pub const CID_PREFIX: [u8; 4] = [
    CID_VERSION_1,
    MULTICODEC_RAW,
    MULTIHASH_SHA2_256,
    SHA2_256_DIGEST_LEN,
];

/// The length of a `raw`/SHA2-256 CIDv1 in base32 characters, including the
/// multibase prefix.
///
/// Derived, not written: 4 prefix bytes plus 32 digest bytes is 36 bytes, 288
/// bits, 58 base32 characters, plus one for the multibase prefix.
pub const CID_STRING_LEN: usize = 1 + (((CID_PREFIX.len() + 32) * 8).div_ceil(5));

/// Why a locator or a release record was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DistributionError {
    /// A mutable name where a content address belongs.
    ///
    /// Its own arm, because this is a *category* error rather than a malformed
    /// locator: the holder of an IPNS key can repoint the name, which is the DNS
    /// authority an `isolated-app://` origin exists to remove.
    #[error(
        "`{locator}` is a mutable name ({kind}); distribution is content-addressed and a name \
         whose holder can repoint it reintroduces the authority an immutable locator removes"
    )]
    MutableNameNotPermitted {
        /// What was offered.
        locator: String,
        /// Which mutable-name scheme it is.
        kind: &'static str,
    },
    /// Not a `raw`/SHA2-256 CIDv1 in lowercase base32.
    #[error("`{locator}` is not a base32 CIDv1: {detail}")]
    NotAContentId {
        /// What was offered.
        locator: String,
        /// Why not.
        detail: String,
    },
    /// A CID whose prefix names a different version, codec or hash function.
    #[error(
        "the locator declares the prefix {found:02x?}; this distribution uses {expected:02x?} \
         (CIDv1, raw, SHA2-256, 32 bytes)"
    )]
    WrongCidPrefix {
        /// What the locator carried.
        found: Vec<u8>,
        /// What is accepted.
        expected: [u8; 4],
    },
    /// The release record's `artifact_sha256` is not the digest of the bytes.
    #[error(
        "the release record declares artifact_sha256 `{declared}`; the bytes measure as \
         `{measured}`"
    )]
    DigestMismatch {
        /// What the record said.
        declared: String,
        /// What the bytes are.
        measured: String,
    },
    /// The declared CID does not name these bytes.
    ///
    /// Checked against the digest the **locator** carries rather than against
    /// `artifact_sha256`, so this is a second independent path from the record to
    /// the bytes and not a restatement of [`Self::DigestMismatch`].
    #[error(
        "the locator `{cid}` carries the digest `{locator_digest}`, but these bytes measure as \
         `{measured}`; a locator that does not name its bytes is not a content address"
    )]
    CidIsNotTheBytes {
        /// The locator.
        cid: String,
        /// The digest inside the locator.
        locator_digest: String,
        /// The digest of the bytes.
        measured: String,
    },
    /// A release record with no build derivation hash.
    ///
    /// The reproducible-build claim is the one the log entry cannot carry
    /// implicitly: an artifact digest says the bytes are these bytes, and only
    /// the derivation hash says *which build produced them*. An empty field is a
    /// release that cannot be rebuilt, so it is refused rather than logged.
    #[error(
        "the release record carries no build_derivation_hash, so the build is not reproducible"
    )]
    NoBuildDerivationHash,
}

/// A CIDv1 (`raw`, SHA2-256, base32-lower).
///
/// # One producer, and a parser that round-trips
///
/// [`Self::from_bytes`] is the only way to make one; [`Self::parse`] decodes a
/// string, re-derives the canonical spelling from the decoded digest and returns
/// *that*, so a value of this type is always the canonical locator of some
/// 32-byte digest rather than an arbitrary 59-character string.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct ContentId {
    text: String,
    digest: [u8; 32],
}

impl ContentId {
    /// The CID of `bytes`.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self::from_digest(sha256(bytes))
    }

    /// The CID naming `digest`.
    ///
    /// Separate from [`Self::from_bytes`] because the release record's
    /// `artifact_sha256` is a digest, and re-hashing a digest would be a
    /// different locator — a mistake that produces a plausible string.
    pub fn from_digest(digest: [u8; 32]) -> Self {
        let mut binary = Vec::with_capacity(CID_PREFIX.len() + digest.len());
        binary.extend_from_slice(&CID_PREFIX);
        binary.extend_from_slice(&digest);
        Self {
            text: format!("{MULTIBASE_BASE32_LOWER}{}", base32::encode(&binary)),
            digest,
        }
    }

    /// Parse a locator.
    ///
    /// # Errors
    ///
    /// [`DistributionError::MutableNameNotPermitted`] for `/ipns/` and friends,
    /// [`DistributionError::NotAContentId`] for a wrong multibase, a wrong
    /// length or an undecodable body, and
    /// [`DistributionError::WrongCidPrefix`] for a CID naming another version,
    /// codec or hash function.
    pub fn parse(locator: &str) -> Result<Self, DistributionError> {
        // Before anything else, because the useful message for `/ipns/k51…` is
        // "that is a mutable name", not "that is not base32".
        for (needle, kind) in MUTABLE_NAME_MARKERS {
            if locator.contains(needle) {
                return Err(DistributionError::MutableNameNotPermitted {
                    locator: locator.to_string(),
                    kind,
                });
            }
        }
        let mut chars = locator.chars();
        match chars.next() {
            Some(MULTIBASE_BASE32_LOWER) => {}
            Some(other) => {
                return Err(DistributionError::NotAContentId {
                    locator: locator.to_string(),
                    detail: format!(
                        "the multibase prefix is `{other}`; this distribution accepts only \
                         `{MULTIBASE_BASE32_LOWER}` (base32 lower), because a second spelling of \
                         a locator is a second locator"
                    ),
                });
            }
            None => {
                return Err(DistributionError::NotAContentId {
                    locator: String::new(),
                    detail: "the locator is empty".into(),
                });
            }
        }
        if locator.len() != CID_STRING_LEN {
            return Err(DistributionError::NotAContentId {
                locator: locator.to_string(),
                detail: format!(
                    "a raw/SHA2-256 CIDv1 is exactly {CID_STRING_LEN} characters; this is {}",
                    locator.len()
                ),
            });
        }
        let binary =
            base32::decode(chars.as_str()).map_err(|err| DistributionError::NotAContentId {
                locator: locator.to_string(),
                detail: err.to_string(),
            })?;
        // `split_at_checked`, for the reason the census found in the sibling
        // function in `swbn.rs` (rows `P06` and `S10`): the infallible form is
        // sound only because the length check above returned early, and an
        // index justified by a neighbouring check is what the next edit breaks.
        let Some((prefix, digest)) = binary.split_at_checked(CID_PREFIX.len()) else {
            return Err(DistributionError::NotAContentId {
                locator: locator.to_string(),
                detail: format!(
                    "{} decoded bytes is fewer than the {}-byte CID prefix",
                    binary.len(),
                    CID_PREFIX.len()
                ),
            });
        };
        if prefix != CID_PREFIX {
            return Err(DistributionError::WrongCidPrefix {
                found: prefix.to_vec(),
                expected: CID_PREFIX,
            });
        }
        let digest: [u8; 32] = digest.try_into().map_err(|_| DistributionError::NotAContentId {
            locator: locator.to_string(),
            detail: format!("{} digest bytes, not 32", digest.len()),
        })?;
        // Derived rather than returning the input: if the canonical spelling
        // differs the input was not canonical, and the base32 decoder has
        // already refused non-zero padding bits, so this cannot differ. It is
        // re-derived anyway so that `text` is known to be this module's spelling.
        Ok(Self::from_digest(digest))
    }

    /// The locator as a string, multibase prefix included.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The SHA-256 digest the locator carries.
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// The digest in lowercase hex, which is how a release record spells it.
    pub fn digest_hex(&self) -> String {
        hex(&self.digest)
    }
}

impl std::fmt::Display for ContentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// The mutable-name schemes that are refused, with the name to report.
///
/// A list rather than a single check so each is named in the refusal, and so a
/// reader can see which authorities were considered. `/ipfs/` is **not** here:
/// an `/ipfs/<cid>` path is immutable, it is just a path rather than a bare CID,
/// and refusing it as "mutable" would be a false statement in an error message.
pub const MUTABLE_NAME_MARKERS: &[(&str, &str)] = &[
    ("/ipns/", "IPNS"),
    ("ipns://", "IPNS"),
    ("_dnslink", "DNSLink"),
    ("dnslink=", "DNSLink"),
];

/// What a publisher logs for a release. **Untrusted.**
///
/// Every field is a claim: the digest is what the publisher says the bytes hash
/// to, the CID is where it says they are, the signature is over the publisher's
/// own manifest and the derivation hash is what it says built them. Nothing here
/// is believed by [`verify_distribution`] except as something to compare against
/// the bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReleaseRecord {
    /// `sha256(canonical .swbn bytes)`, lowercase hex.
    pub artifact_sha256: String,
    /// The immutable locator.
    pub cid: String,
    /// The publisher's signature over the release manifest, opaque here.
    ///
    /// Opaque **deliberately**: the signature that matters for execution is the
    /// one inside the integrity block, which [`crate::swbn::verify`] checks with
    /// `verify_strict` against the key the origin is derived from. A separate
    /// publisher signature over a manifest is an audit artifact, and treating it
    /// as an authorization would be a second root of trust nobody pinned.
    pub signature: String,
    /// The hash of the derivation that produced the bytes.
    pub build_derivation_hash: String,
}

/// A release record whose digest **and** locator both name the bytes in hand.
///
/// Private fields, a private unit field, no public constructor, no `Default`,
/// no `Deserialize`: the only producer is [`verify_distribution`]. Holding one is
/// the statement *"these bytes measure as the record's `artifact_sha256`, the
/// record's CID independently carries that same digest, and the record names a
/// build derivation"*.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedDistribution {
    measurement: [u8; 32],
    cid: ContentId,
    build_derivation_hash: String,
    byte_len: usize,
    _sealed: (),
}

impl VerifiedDistribution {
    /// `sha256(canonical .swbn bytes)` — the measurement.
    pub fn measurement(&self) -> &[u8; 32] {
        &self.measurement
    }

    /// The measurement in lowercase hex, which is how the log records it.
    pub fn measurement_hex(&self) -> String {
        hex(&self.measurement)
    }

    /// The immutable locator.
    pub fn cid(&self) -> &ContentId {
        &self.cid
    }

    /// The derivation that produced the bytes.
    pub fn build_derivation_hash(&self) -> &str {
        &self.build_derivation_hash
    }

    /// How many bytes were measured.
    pub fn byte_len(&self) -> usize {
        self.byte_len
    }
}

/// Check a release record against the bytes it describes.
///
/// # Both halves, by two independent paths
///
/// 1. `sha256(bytes)` must equal the record's `artifact_sha256`.
/// 2. The record's `cid` is **decoded**, and the digest the locator itself
///    carries must equal `sha256(bytes)`. Not equal to `artifact_sha256` — that
///    would make step 2 a restatement of step 1, and a record whose two fields
///    agree with each other and not with the bytes would pass.
/// 3. The record must name a build derivation.
///
/// # Errors
///
/// [`DistributionError`], one arm per stage.
pub fn verify_distribution(
    record: &ReleaseRecord,
    bytes: &[u8],
) -> Result<VerifiedDistribution, DistributionError> {
    let measured = sha256(bytes);
    let measured_hex = hex(&measured);
    if record.artifact_sha256 != measured_hex {
        return Err(DistributionError::DigestMismatch {
            declared: record.artifact_sha256.clone(),
            measured: measured_hex,
        });
    }
    let cid = ContentId::parse(&record.cid)?;
    if cid.digest() != &measured {
        return Err(DistributionError::CidIsNotTheBytes {
            cid: record.cid.clone(),
            locator_digest: cid.digest_hex(),
            measured: measured_hex,
        });
    }
    if record.build_derivation_hash.is_empty() {
        return Err(DistributionError::NoBuildDerivationHash);
    }
    Ok(VerifiedDistribution {
        measurement: measured,
        cid,
        build_derivation_hash: record.build_derivation_hash.clone(),
        byte_len: bytes.len(),
        _sealed: (),
    })
}

/// The release record a publisher would log for `bytes`.
///
/// Here so a *publisher* has one definition of the record and a verifier has one
/// definition of the check, rather than two places that each compute a CID.
pub fn release_record_for(
    bytes: &[u8],
    signature: impl Into<String>,
    build_derivation_hash: impl Into<String>,
) -> ReleaseRecord {
    let digest = sha256(bytes);
    ReleaseRecord {
        artifact_sha256: hex(&digest),
        cid: ContentId::from_digest(digest).as_str().to_string(),
        signature: signature.into(),
        build_derivation_hash: build_derivation_hash.into(),
    }
}

/// Published CIDv1 vectors, as `(message, sha256 hex, cid)`.
///
/// The first row is the canonical published CIDv1 (`raw`, SHA2-256, base32) of
/// the ASCII bytes `hello world`. All four rows were reproduced by GNU
/// coreutils' `sha256sum` and GNU coreutils' `base32` — two programs that are
/// not this crate — using the command in this module's header, so each row has a
/// second, independent source even where it is not itself a famous constant.
pub const PUBLISHED_CID_VECTORS: &[(&str, &str, &str)] = &[
    (
        "hello world",
        "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9",
        "bafkreifzjut3te2nhyekklss27nh3k72ysco7y32koao5eei66wof36n5e",
    ),
    (
        "",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku",
    ),
    (
        "a",
        "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
        "bafkreigks6arfsq3xxfpvqrrwonchxcnu6do76auprhhfomao6c273sixm",
    ),
    (
        "ah byos executor",
        "1ec219de1b30518e9b40ab5dd5fb68d3011166ca5c28fa20bc9eb29fdd8bdea5",
        "bafkreia6yim54gzqkghjwqfllxk7w2gtaeiwnss4fd5cbpe6wkp53c66uu",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The CID construction is arbitrated by the published vectors, in both
    /// directions.
    ///
    /// Both directions matters here for a specific reason: the forward direction
    /// checks our base32 **encoder** over a 36-byte input, which is longer than
    /// any RFC 4648 section 10 vector, and the reverse direction checks the
    /// **decoder** against a string this crate did not produce.
    #[test]
    fn published_cid_vectors_arbitrate_the_locator() {
        assert_eq!(PUBLISHED_CID_VECTORS.len(), 4);
        for (message, expected_digest, expected_cid) in PUBLISHED_CID_VECTORS {
            let digest = sha256(message.as_bytes());
            assert_eq!(
                hex(&digest),
                *expected_digest,
                "the digest of {message:?} must match the published value"
            );
            let cid = ContentId::from_bytes(message.as_bytes());
            assert_eq!(
                cid.as_str(),
                *expected_cid,
                "the CID of {message:?} must match the published locator"
            );
            // The reverse direction: parse the PUBLISHED string and recover the
            // digest from it. The input is not this crate's output.
            let parsed = ContentId::parse(expected_cid).expect("a published CID parses");
            assert_eq!(parsed.digest_hex(), *expected_digest);
            assert_eq!(parsed, cid);
            // And every published locator has the derived length, which pins
            // `CID_STRING_LEN` against four external strings rather than against
            // the arithmetic that produced it.
            assert_eq!(expected_cid.len(), CID_STRING_LEN);
        }
        // The prefix, spelled out from the multicodec table rather than as a
        // blob, so a wrong codec and a wrong hash function are two failures.
        assert_eq!(CID_PREFIX, [0x01, 0x55, 0x12, 0x20]);
        assert_eq!(CID_STRING_LEN, 59);
        // 36 bytes is 288 bits and 288 / 5 rounds up to 58, plus the multibase
        // character: derived independently of the constant above.
        assert_eq!((4 + 32) * 8, 288);
        assert_eq!(288_usize.div_ceil(5) + 1, CID_STRING_LEN);
    }

    /// Every refusal arm is reachable and asserted by its own value, each with a
    /// positive control differing in exactly one variable.
    #[test]
    fn the_locator_parser_refuses_each_shape_at_its_own_stage() {
        let good = ContentId::from_bytes(b"hello world");

        // A mutable name, by its own arm — and before the base32 check, which is
        // the point: `/ipns/` is a category error, not a malformed locator.
        for (needle, kind) in MUTABLE_NAME_MARKERS {
            let locator = format!("{needle}{}", good.as_str());
            match ContentId::parse(&locator) {
                Err(DistributionError::MutableNameNotPermitted { kind: found, .. }) => {
                    assert_eq!(found, *kind);
                }
                other => panic!("`{locator}` must be refused as a mutable name: {other:?}"),
            }
        }
        // `/ipfs/<cid>` is immutable, so it is NOT refused as mutable: it is
        // refused as not-a-bare-locator. The distinction is in the message a
        // publisher reads, and getting it wrong is a false statement.
        match ContentId::parse(&format!("/ipfs/{}", good.as_str())) {
            Err(DistributionError::NotAContentId { .. }) => {}
            other => panic!("an /ipfs/ path is not a mutable name: {other:?}"),
        }

        // A wrong multibase: CIDv0's `Qm…` names the same bytes in another
        // spelling and is refused for that reason.
        match ContentId::parse("QmYwAPJzv5CZsnA625s3Xf2nemtYgPpHdWEz79ojWnPbdG") {
            Err(DistributionError::NotAContentId { detail, .. }) => {
                assert!(detail.contains("multibase"), "detail was {detail:?}");
            }
            other => panic!("a CIDv0 must be refused: {other:?}"),
        }
        // Empty.
        assert!(matches!(
            ContentId::parse(""),
            Err(DistributionError::NotAContentId { .. })
        ));
        // The four identity-comparison shapes the standard makes mandatory, over
        // the locator string. Extension, prefix, empty, case variant.
        let extension = format!("{}x", good.as_str());
        assert!(matches!(
            ContentId::parse(&extension),
            Err(DistributionError::NotAContentId { .. })
        ));
        let prefix = &good.as_str()[..good.as_str().len() - 1];
        assert!(matches!(
            ContentId::parse(prefix),
            Err(DistributionError::NotAContentId { .. })
        ));
        // The case variant must be REFUSED here, deliberately: multibase `B` is
        // base32-UPPER and is a different multibase, so an uppercased locator is
        // not a case variant of this one — it is another encoding naming the same
        // bytes, and admitting it would be the second spelling this module
        // refuses everywhere else.
        assert!(matches!(
            ContentId::parse(&good.as_str().to_ascii_uppercase()),
            Err(DistributionError::NotAContentId { .. })
        ));

        // A wrong CID prefix at the right length: take a real locator, decode
        // it, change only the multicodec byte, re-encode. One variable.
        let mut binary = base32::decode(&good.as_str()[1..]).expect("a real locator decodes");
        binary[1] = 0x70; // dag-pb
        let wrong_codec = format!("{MULTIBASE_BASE32_LOWER}{}", base32::encode(&binary));
        assert_eq!(wrong_codec.len(), CID_STRING_LEN);
        match ContentId::parse(&wrong_codec) {
            Err(DistributionError::WrongCidPrefix { found, expected }) => {
                assert_eq!(found, vec![0x01, 0x70, 0x12, 0x20]);
                assert_eq!(expected, CID_PREFIX);
            }
            other => panic!("a dag-pb CID must be refused: {other:?}"),
        }

        // The positive control for the whole set, one variable back from each of
        // the above: the untouched locator parses.
        assert_eq!(
            ContentId::parse(good.as_str()).expect("the canonical locator parses"),
            good
        );
    }

    /// Verification checks the digest and the CID by two independent paths, and
    /// the decisive fixture is a record whose two fields agree with **each
    /// other** and not with the bytes.
    ///
    /// That is the case a verifier which recomputes the CID from the digest it
    /// just checked would wave through, and it is the whole reason the deliverable
    /// says "both".
    #[test]
    fn verification_checks_the_digest_and_the_locator_independently() {
        let bytes = b"the canonical .swbn bytes".to_vec();
        let record = release_record_for(&bytes, "sig", "deriv-0");
        let verified = verify_distribution(&record, &bytes).expect("a correct record verifies");
        assert_eq!(verified.measurement_hex(), hex(&sha256(&bytes)));
        assert_eq!(verified.cid(), &ContentId::from_bytes(&bytes));
        assert_eq!(verified.build_derivation_hash(), "deriv-0");
        assert_eq!(verified.byte_len(), bytes.len());

        // (1) The digest is another release's. One variable.
        let other = b"a different release".to_vec();
        let mut wrong_digest = record.clone();
        wrong_digest.artifact_sha256 = hex(&sha256(&other));
        match verify_distribution(&wrong_digest, &bytes) {
            Err(DistributionError::DigestMismatch { declared, measured }) => {
                assert_eq!(declared, hex(&sha256(&other)));
                assert_eq!(measured, hex(&sha256(&bytes)));
            }
            other => panic!("a wrong digest must be refused: {other:?}"),
        }

        // (2) The CID is another release's, with the digest field CORRECT. This
        // is the half a single-path verifier misses.
        let mut wrong_cid = record.clone();
        wrong_cid.cid = ContentId::from_bytes(&other).as_str().to_string();
        match verify_distribution(&wrong_cid, &bytes) {
            Err(DistributionError::CidIsNotTheBytes {
                locator_digest,
                measured,
                ..
            }) => {
                assert_eq!(locator_digest, hex(&sha256(&other)));
                assert_eq!(measured, hex(&sha256(&bytes)));
            }
            other => panic!("a CID naming other bytes must be refused: {other:?}"),
        }

        // (3) THE DECISIVE ONE: both fields describe `other`, so they agree with
        // each other. A verifier that derived the CID from `artifact_sha256`
        // would find them consistent; this one compares both against the bytes.
        let consistent_but_wrong = release_record_for(&other, "sig", "deriv-0");
        assert_eq!(
            ContentId::parse(&consistent_but_wrong.cid).expect("parses").digest_hex(),
            consistent_but_wrong.artifact_sha256,
            "the fixture's point is that the record is internally CONSISTENT"
        );
        assert!(matches!(
            verify_distribution(&consistent_but_wrong, &bytes),
            Err(DistributionError::DigestMismatch { .. })
        ));
        // ... and it verifies against ITS OWN bytes, so the refusal above is
        // about the pairing rather than about the record.
        assert!(verify_distribution(&consistent_but_wrong, &other).is_ok());

        // (4) No build derivation hash.
        let mut no_derivation = record.clone();
        no_derivation.build_derivation_hash = String::new();
        assert_eq!(
            verify_distribution(&no_derivation, &bytes),
            Err(DistributionError::NoBuildDerivationHash)
        );

        // (5) A mutable name in the locator field reaches the same refusal the
        // parser gives, so the record path does not have a looser rule.
        let mut ipns = record.clone();
        ipns.cid = format!("/ipns/{}", record.cid);
        assert!(matches!(
            verify_distribution(&ipns, &bytes),
            Err(DistributionError::MutableNameNotPermitted { kind: "IPNS", .. })
        ));

        // The positive control for the set.
        assert!(verify_distribution(&record, &bytes).is_ok());
    }

    /// A single-byte change anywhere in the artifact changes the measurement AND
    /// the locator, swept rather than sampled.
    ///
    /// The property the deliverable needs is that a locator cannot be reused for
    /// different bytes. A sweep over every byte position is the differential form
    /// of that claim; an example would only show it for the byte chosen.
    #[test]
    fn no_byte_of_the_artifact_is_free_of_the_locator() {
        let bytes = b"a release artifact of some length".to_vec();
        let record = release_record_for(&bytes, "sig", "deriv");
        let mut accepted = Vec::new();
        for index in 0..bytes.len() {
            let mut mutated = bytes.clone();
            mutated[index] ^= 0x01;
            if verify_distribution(&record, &mutated).is_ok() {
                accepted.push(index);
            }
            assert_ne!(
                ContentId::from_bytes(&mutated),
                ContentId::from_bytes(&bytes),
                "byte {index} must change the locator"
            );
        }
        assert!(
            accepted.is_empty(),
            "these byte positions did not change the verdict: {accepted:?}"
        );
        assert!(verify_distribution(&record, &bytes).is_ok());
    }

    /// **No locator of any length makes `parse` abort** — the premise the
    /// `split_at_checked` above rests on.
    ///
    /// # CORRECTED by M26 unit 8 (M24 residual 6, pass 3)
    ///
    /// This comment used to say census row `P06` "becomes a genuine equivalent
    /// mutant". It does not. `P06` did stay SURVIVED, as M24 predicted — but
    /// not because the two forms agree: with the length check deleted a
    /// 9-character locator reaches `if prefix != CID_PREFIX` and refuses
    /// `WrongCidPrefix`, a different variant from the shipped `NotAContentId`.
    /// The divergence domain is non-empty and this sweep already generates its
    /// closing input; it survived only because the sweep discarded the error.
    /// The refusal value is now asserted below, which is what pins it.
    #[test]
    fn no_locator_of_any_length_makes_parse_abort() {
        let real = ContentId::from_bytes(b"a release");
        for len in 0..=72usize {
            let candidate: String = real.as_str().chars().cycle().take(len).collect();
            assert_eq!(candidate.len(), len);
            match ContentId::parse(&candidate) {
                Ok(parsed) => assert_eq!(parsed.as_str().len(), CID_STRING_LEN),
                // The refusal VALUE, for the reason the sibling sweep in
                // `swbn.rs` records: M26 unit 8 measured row `P06` SURVIVED in
                // pass 3, and at `len == 9` the mutant that deletes the length
                // check reaches `if prefix != CID_PREFIX` and refuses
                // `WrongCidPrefix` -- a DIFFERENT VARIANT from the shipped
                // `NotAContentId`. `59` is a bare literal, not `CID_STRING_LEN`.
                Err(error) => {
                    assert_ne!(len, 59, "length 59 must parse, not refuse");
                    let DistributionError::NotAContentId { locator, detail } = &error else {
                        panic!(
                            "every length but 59 must be refused as NOT A CONTENT ID; \
                             length {len} gave {error:?}"
                        );
                    };
                    if len == 0 {
                        assert_eq!(locator, "");
                        assert_eq!(detail, "the locator is empty");
                    } else {
                        assert_eq!(locator, &candidate);
                        assert!(
                            detail.contains("59"),
                            "the refusal must name the exact length it required, so a \
                             mutant refusing for another reason is visible: {detail}"
                        );
                    }
                }
            }
        }
        // The positive control: the one length that can succeed does.
        assert!(ContentId::parse(real.as_str()).is_ok());
    }

    /// `from_digest` and `from_bytes` are the same function composed with
    /// SHA-256 — stated as an assertion because the alternative mistake
    /// (re-hashing a digest) produces a perfectly plausible locator.
    #[test]
    fn the_locator_of_a_digest_is_not_the_locator_of_the_digests_bytes() {
        let bytes = b"content".to_vec();
        let digest = sha256(&bytes);
        assert_eq!(
            ContentId::from_digest(digest),
            ContentId::from_bytes(&bytes)
        );
        // Re-hashing the digest gives a different locator, which is the bug this
        // assertion exists to make visible if the two constructors are confused.
        assert_ne!(
            ContentId::from_bytes(&digest),
            ContentId::from_bytes(&bytes),
            "hashing the digest is not the same as hashing the content"
        );
    }
}
