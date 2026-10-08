// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore foob fooba MZXQ mzxw MZXW unpadded YTBOI

//! RFC 4648 base32, in the lowercase unpadded spelling a Signed Web Bundle ID
//! uses.
//!
//! # Why this is hand-written, and how it is arbitrated
//!
//! Base32 is thirty lines and the alternative is a dependency, so the question
//! is not cost but correctness — and the campaign's rule is that an
//! implementation is arbitrated by a **published vector, not by its own
//! output**. RFC 4648 section 10 publishes seven, covering every residue class
//! of the 5-byte block (0 through 4 trailing bytes), which is exactly the set a
//! hand-written encoder gets wrong. They are transcribed in
//! [`RFC_4648_SECTION_10_VECTORS`] and asserted in both directions.
//!
//! Chromium is the second arbiter and the decisive one: it refuses a bundle ID
//! that does not decode, and its own message names the constraint —
//! *"must only contain lowercase ASCII characters and digits between 2 and 7
//! (without any padding)"*.

/// The RFC 4648 section 6 alphabet, lowercased.
///
/// Lowercase because a Signed Web Bundle ID is the **host** of an
/// `isolated-app://` URL and a host is case-folded; the uppercase spelling
/// would not survive URL normalization.
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// Why a base32 string did not decode.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Base32Error {
    /// A character outside the alphabet.
    #[error("`{found}` at index {index} is not in the RFC 4648 base32 alphabet (a-z, 2-7)")]
    NotInAlphabet {
        /// The offending character.
        found: char,
        /// Where it was.
        index: usize,
    },
    /// A length no unpadded base32 encoding can have.
    ///
    /// `8k + 1`, `8k + 3` and `8k + 6` are impossible: 1, 3 and 6 base32
    /// characters carry 5, 15 and 30 bits, none of which is a whole number of
    /// bytes plus the permitted padding bits.
    #[error("{len} characters is not a possible unpadded base32 length")]
    ImpossibleLength {
        /// The length seen.
        len: usize,
    },
    /// The final partial group carried non-zero padding bits.
    ///
    /// Refused rather than ignored: two different strings decoding to the same
    /// bytes would mean two spellings of one bundle ID, and the ID is an
    /// **origin**. A second spelling of an origin is a second origin that is
    /// the same principal, which is precisely the ambiguity the origin split
    /// exists to remove.
    #[error("the trailing group carried {bits} non-zero padding bits")]
    NonCanonicalPadding {
        /// The non-zero residue.
        bits: u8,
    },
}

/// Encode `input` as lowercase unpadded base32.
pub fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 8).div_ceil(5));
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input {
        accumulator = (accumulator << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = ((accumulator >> bits) & 0x1f) as usize;
            out.push(ALPHABET[index] as char);
        }
    }
    if bits > 0 {
        // The remaining bits are left-aligned in the final character, which is
        // what makes the padding bits zero and the encoding canonical.
        let index = ((accumulator << (5 - bits)) & 0x1f) as usize;
        out.push(ALPHABET[index] as char);
    }
    out
}

/// Decode a lowercase unpadded base32 string.
///
/// # Errors
///
/// [`Base32Error`], and every arm is reachable: see
/// `the_decoder_refuses_all_three_malformed_shapes`.
pub fn decode(input: &str) -> Result<Vec<u8>, Base32Error> {
    if matches!(input.len() % 8, 1 | 3 | 6) {
        return Err(Base32Error::ImpossibleLength { len: input.len() });
    }
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for (index, ch) in input.chars().enumerate() {
        let value = ALPHABET
            .iter()
            .position(|candidate| *candidate as char == ch)
            .ok_or(Base32Error::NotInAlphabet { found: ch, index })?;
        accumulator = (accumulator << 5) | value as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    let residue = (accumulator & ((1 << bits) - 1)) as u8;
    if residue != 0 {
        return Err(Base32Error::NonCanonicalPadding { bits: residue });
    }
    Ok(out)
}

/// RFC 4648 section 10's base32 test vectors, transcribed.
///
/// The RFC publishes them padded and uppercase; the pairs below carry the
/// **padded uppercase** form exactly as printed, and the test lowercases and
/// strips `=` itself. Transcribing the RFC's own spelling rather than our
/// spelling is the point: a transcription already converted into the form the
/// implementation emits has been half-computed by the implementation.
pub const RFC_4648_SECTION_10_VECTORS: &[(&str, &str)] = &[
    ("", ""),
    ("f", "MY======"),
    ("fo", "MZXQ===="),
    ("foo", "MZXW6==="),
    ("foob", "MZXW6YQ="),
    ("fooba", "MZXW6YTB"),
    ("foobar", "MZXW6YTBOI======"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Both directions against RFC 4648 section 10.
    ///
    /// Seven vectors, covering residues 0, 1, 2, 3 and 4 of the 5-byte block —
    /// the five shapes a hand-written encoder can get wrong independently.
    #[test]
    fn rfc_4648_section_10_arbitrates_both_directions() {
        // The count is fixed by the RFC, not by us: seven lines in section 10.
        assert_eq!(RFC_4648_SECTION_10_VECTORS.len(), 7);
        let mut residues_covered = [false; 5];
        for (plain, rfc_printed) in RFC_4648_SECTION_10_VECTORS {
            let expected = rfc_printed.trim_end_matches('=').to_ascii_lowercase();
            assert_eq!(
                encode(plain.as_bytes()),
                expected,
                "encoding {plain:?} must match RFC 4648 section 10"
            );
            assert_eq!(
                decode(&expected).expect("the RFC's own vector decodes"),
                plain.as_bytes(),
                "decoding {expected:?} must give back {plain:?}"
            );
            residues_covered[plain.len() % 5] = true;
        }
        assert!(
            residues_covered.iter().all(|covered| *covered),
            "the RFC's vectors must cover every residue of the 5-byte block; covered: \
             {residues_covered:?}"
        );
    }

    /// Every refusal arm is reachable, asserted by its own value rather than by
    /// "something refused".
    #[test]
    fn the_decoder_refuses_all_three_malformed_shapes() {
        // `1` is not in the alphabet (base32 omits 0, 1, 8, 9).
        assert_eq!(
            decode("my1a"),
            Err(Base32Error::NotInAlphabet {
                found: '1',
                index: 2
            })
        );
        // One character carries 5 bits: not a byte, not a legal residue.
        assert_eq!(decode("m"), Err(Base32Error::ImpossibleLength { len: 1 }));
        assert_eq!(decode("mzx"), Err(Base32Error::ImpossibleLength { len: 3 }));
        assert_eq!(
            decode("mzxw6y"),
            Err(Base32Error::ImpossibleLength { len: 6 })
        );
        // "mz" is the canonical encoding of "f" with zero padding bits; "m" + a
        // character whose low bits are set is a second spelling of the same
        // byte, and the only difference is the padding residue. One variable.
        assert_eq!(decode("my").expect("canonical"), b"f");
        assert_eq!(
            decode("mz"),
            Err(Base32Error::NonCanonicalPadding { bits: 1 })
        );
    }

    /// The alphabet is RFC 4648's, pinned by four independent facts so that a
    /// one-character slip cannot satisfy all of them.
    #[test]
    fn the_alphabet_is_rfc_4648s() {
        assert_eq!(ALPHABET.len(), 32);
        let mut sorted = ALPHABET.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 32, "the alphabet has a duplicate");
        // 26 letters then the digits 2-7, in that order, is the RFC's table.
        assert_eq!(&ALPHABET[..26], b"abcdefghijklmnopqrstuvwxyz");
        assert_eq!(&ALPHABET[26..], b"234567");
        // Chromium states the same constraint in its own words, and the error
        // string is quoted in this module's header.
        assert!(ALPHABET.iter().all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(c)));
    }

    /// A round trip over every length from 0 to 64 bytes, which is a
    /// *differential* check of the pair rather than a second look at one of
    /// them: the RFC fixes seven points, this fixes that the two functions are
    /// inverses everywhere the bundle ID can land (35 bytes) and well past it.
    #[test]
    fn encode_and_decode_are_inverses_over_every_length_the_format_uses() {
        for len in 0..=64usize {
            let bytes: Vec<u8> =
                (0..len).map(|i| (i as u8).wrapping_mul(37).wrapping_add(11)).collect();
            let encoded = encode(&bytes);
            assert_eq!(
                decode(&encoded).unwrap_or_else(|err| panic!("len {len} failed: {err}")),
                bytes,
                "round trip failed at length {len}"
            );
        }
    }
}
