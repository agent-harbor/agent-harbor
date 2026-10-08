// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The slice of RFC 8949 CBOR the Web Bundle and Signed Web Bundle formats use,
//! written and read **deterministically** and without recursion.
//!
//! # Why hand-written rather than a CBOR crate
//!
//! Three reasons, in order of weight.
//!
//! 1. **Determinism is the deliverable.** The release has to rebuild
//!    byte-identically, so every encoding decision — definite lengths, the
//!    shortest `additional information` for every integer, map keys in a fixed
//!    order — must be *this crate's* decision rather than a library default
//!    that could change. A generic encoder that is merely correct is not
//!    sufficient; it has to be canonical, and a canonical encoder is this small.
//! 2. **The reader is attacker-facing and has no recursion.** The bytes being
//!    parsed are a bundle an updater supplied, which is census axis 4. There is
//!    no general CBOR value type here and no function that calls itself, so
//!    unbounded nesting is not a hazard that has to be *bounded* — it is a
//!    hazard that cannot be expressed. Every length is checked against the
//!    remaining input before it is used, so a truncated bundle is a refusal
//!    rather than a panic.
//! 3. **The arbiter is external.** RFC 8949 Appendix A publishes encodings for
//!    the exact items used here, and [`RFC_8949_APPENDIX_A_VECTORS`]
//!    transcribes them. The campaign has already shipped a digest loop checked
//!    against itself inside a test whose comment promised an arbiter; writing
//!    the vectors down first is how that does not recur.
//!
//! What is deliberately absent: tags, floats, indefinite lengths, negative
//! integers, `null`, `undefined` and nested-value decoding. None appears in a
//! Web Bundle, and an encoder that cannot emit a float cannot emit a
//! non-canonical float.

/// Why some bytes were not the CBOR item that was expected.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CborError {
    /// The input ended inside an item.
    #[error("the input ended after {position} bytes while {needed} more were needed for {what}")]
    Truncated {
        /// What was being read.
        what: &'static str,
        /// Where the reader was.
        position: usize,
        /// How many more bytes the item needed.
        needed: usize,
    },
    /// The major type was not the one expected.
    #[error("expected {expected} at byte {position} but the major type was {found}")]
    WrongMajorType {
        /// What was expected.
        expected: &'static str,
        /// The major type found (0-7).
        found: u8,
        /// Where.
        position: usize,
    },
    /// An indefinite length, or a reserved additional-information value.
    ///
    /// Refused rather than supported: an indefinite-length encoding is a second
    /// spelling of the same value, and the whole format rests on one spelling.
    #[error(
        "the additional information {info} at byte {position} is an indefinite length or a \
         reserved value; this format admits definite lengths only"
    )]
    NotDefiniteLength {
        /// The additional-information nibble.
        info: u8,
        /// Where.
        position: usize,
    },
    /// A definite length encoded in more bytes than it needs.
    ///
    /// `0x1817` (24 in a one-byte follow-up when `0x17` would do) is refused
    /// for the same reason the base32 decoder refuses non-zero padding bits:
    /// two spellings of one value means two spellings of one bundle.
    #[error("the length {value} at byte {position} is not encoded in its shortest form")]
    NotShortestForm {
        /// The value.
        value: u64,
        /// Where.
        position: usize,
    },
    /// A length larger than the remaining input, or larger than `usize`.
    #[error("the item at byte {position} declares {declared} bytes but only {available} remain")]
    LengthExceedsInput {
        /// What it claimed.
        declared: u64,
        /// What there was.
        available: usize,
        /// Where.
        position: usize,
    },
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Append the head of a CBOR item: a major type and a value.
///
/// The shortest encoding, always. This is the single place the major-type byte
/// is assembled, so there is one definition of "canonical head" for the whole
/// crate rather than one per item kind.
fn write_head(out: &mut Vec<u8>, major: u8, value: u64) {
    debug_assert!(major < 8, "a CBOR major type is 0-7");
    let major = major << 5;
    match value {
        0..=23 => out.push(major | value as u8),
        24..=0xff => {
            out.push(major | 24);
            out.push(value as u8);
        }
        0x100..=0xffff => {
            out.push(major | 25);
            out.extend_from_slice(&(value as u16).to_be_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(major | 26);
            out.extend_from_slice(&(value as u32).to_be_bytes());
        }
        _ => {
            out.push(major | 27);
            out.extend_from_slice(&value.to_be_bytes());
        }
    }
}

/// An unsigned integer (major type 0).
pub fn write_uint(out: &mut Vec<u8>, value: u64) {
    write_head(out, 0, value);
}

/// A byte string (major type 2), head and payload.
pub fn write_bytes(out: &mut Vec<u8>, value: &[u8]) {
    write_head(out, 2, value.len() as u64);
    out.extend_from_slice(value);
}

/// A text string (major type 3), head and payload.
pub fn write_text(out: &mut Vec<u8>, value: &str) {
    write_head(out, 3, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

/// An array head for `len` items (major type 4). The items follow.
pub fn write_array_header(out: &mut Vec<u8>, len: u64) {
    write_head(out, 4, len);
}

/// A map head for `len` pairs (major type 5). The pairs follow.
pub fn write_map_header(out: &mut Vec<u8>, len: u64) {
    write_head(out, 5, len);
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// A cursor over CBOR bytes.
///
/// Every method is iterative and every length is checked before it is used, so
/// the reader's worst case over `n` attacker-supplied bytes is `O(n)` time and
/// `O(1)` stack. There is no `read_value`, because a general value reader is
/// where a depth bound would be needed and the formats here do not need one.
#[derive(Debug)]
pub struct CborReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> CborReader<'a> {
    /// A reader over `bytes`.
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    /// How many bytes have been consumed.
    pub const fn position(&self) -> usize {
        self.position
    }

    /// The bytes not yet consumed.
    pub fn remaining(&self) -> &'a [u8] {
        &self.bytes[self.position..]
    }

    fn take(&mut self, n: usize, what: &'static str) -> Result<&'a [u8], CborError> {
        let available = self.bytes.len() - self.position;
        if n > available {
            return Err(CborError::Truncated {
                what,
                position: self.position,
                needed: n - available,
            });
        }
        let slice = &self.bytes[self.position..self.position + n];
        self.position += n;
        Ok(slice)
    }

    /// Read a head and return `(major, value)`.
    fn read_head(&mut self, what: &'static str) -> Result<(u8, u64), CborError> {
        let at = self.position;
        let initial = self.take(1, what)?[0];
        let major = initial >> 5;
        let info = initial & 0x1f;
        let value = match info {
            0..=23 => u64::from(info),
            24 => {
                let value = u64::from(self.take(1, what)?[0]);
                if value < 24 {
                    return Err(CborError::NotShortestForm {
                        value,
                        position: at,
                    });
                }
                value
            }
            25 => {
                let mut buf = [0u8; 2];
                buf.copy_from_slice(self.take(2, what)?);
                let value = u64::from(u16::from_be_bytes(buf));
                if value <= 0xff {
                    return Err(CborError::NotShortestForm {
                        value,
                        position: at,
                    });
                }
                value
            }
            26 => {
                let mut buf = [0u8; 4];
                buf.copy_from_slice(self.take(4, what)?);
                let value = u64::from(u32::from_be_bytes(buf));
                if value <= 0xffff {
                    return Err(CborError::NotShortestForm {
                        value,
                        position: at,
                    });
                }
                value
            }
            27 => {
                let mut buf = [0u8; 8];
                buf.copy_from_slice(self.take(8, what)?);
                let value = u64::from_be_bytes(buf);
                if value <= 0xffff_ffff {
                    return Err(CborError::NotShortestForm {
                        value,
                        position: at,
                    });
                }
                value
            }
            other => {
                return Err(CborError::NotDefiniteLength {
                    info: other,
                    position: at,
                });
            }
        };
        Ok((major, value))
    }

    fn expect_major(&mut self, major: u8, expected: &'static str) -> Result<u64, CborError> {
        let at = self.position;
        let (found, value) = self.read_head(expected)?;
        if found != major {
            return Err(CborError::WrongMajorType {
                expected,
                found,
                position: at,
            });
        }
        Ok(value)
    }

    /// Read an unsigned integer.
    pub fn read_uint(&mut self) -> Result<u64, CborError> {
        self.expect_major(0, "an unsigned integer")
    }

    /// Read a byte string and return its payload.
    pub fn read_bytes(&mut self) -> Result<&'a [u8], CborError> {
        let at = self.position;
        let len = self.expect_major(2, "a byte string")?;
        self.checked_len(len, at)?;
        self.take(len as usize, "a byte string's payload")
    }

    /// Read a text string and return its payload as UTF-8.
    ///
    /// Invalid UTF-8 is refused as a wrong major type rather than silently
    /// replaced: a bundle ID with a replacement character in it would be a
    /// different origin that compared equal to nothing.
    pub fn read_text(&mut self) -> Result<&'a str, CborError> {
        let at = self.position;
        let len = self.expect_major(3, "a text string")?;
        self.checked_len(len, at)?;
        let bytes = self.take(len as usize, "a text string's payload")?;
        std::str::from_utf8(bytes).map_err(|_| CborError::WrongMajorType {
            expected: "a UTF-8 text string",
            found: 3,
            position: at,
        })
    }

    /// Read an array head and return its length.
    pub fn read_array_header(&mut self) -> Result<u64, CborError> {
        let at = self.position;
        let len = self.expect_major(4, "an array")?;
        // An array of N items needs at least N bytes, so a declared length
        // beyond the remaining input is refused before any item is read. This
        // is the allocation bound: nothing is reserved for an array whose items
        // cannot be present.
        self.checked_len(len, at)?;
        Ok(len)
    }

    /// Read a map head and return its pair count.
    pub fn read_map_header(&mut self) -> Result<u64, CborError> {
        let at = self.position;
        let len = self.expect_major(5, "a map")?;
        // A map of N pairs needs at least 2N bytes.
        self.checked_len(len.saturating_mul(2), at)?;
        Ok(len)
    }

    /// Refuse a declared length larger than the remaining input.
    ///
    /// Axis 4, and the reason there is no allocation proportional to an
    /// attacker's declared size anywhere in this reader: the declaration is
    /// compared against what is actually there **before** it is used for
    /// anything.
    fn checked_len(&self, declared: u64, position: usize) -> Result<(), CborError> {
        let available = self.bytes.len() - self.position;
        if declared > available as u64 {
            return Err(CborError::LengthExceedsInput {
                declared,
                available,
                position,
            });
        }
        Ok(())
    }
}

/// RFC 8949 Appendix A's encodings for the items this module emits.
///
/// Transcribed from the RFC's "Diagnostic notation / Encoded" table, in the
/// RFC's own hex spelling. Only the rows whose item kinds appear in a Web
/// Bundle are here — integers, byte strings, text strings, arrays and maps —
/// because a vector for a float would be a vector for something this encoder
/// is deliberately unable to produce.
pub const RFC_8949_APPENDIX_A_VECTORS: &[(&str, &str)] = &[
    ("uint 0", "00"),
    ("uint 1", "01"),
    ("uint 10", "0a"),
    ("uint 23", "17"),
    ("uint 24", "1818"),
    ("uint 25", "1819"),
    ("uint 100", "1864"),
    ("uint 1000", "1903e8"),
    ("uint 1000000", "1a000f4240"),
    ("uint 1000000000000", "1b000000e8d4a51000"),
    ("uint 18446744073709551615", "1bffffffffffffffff"),
    ("bytes h''", "40"),
    ("bytes h'01020304'", "4401020304"),
    ("text \"\"", "60"),
    ("text \"a\"", "6161"),
    ("text \"IETF\"", "6449455446"),
    ("text \"\\\"\\\\\"", "62225c"),
    ("array []", "80"),
    ("array [1, 2, 3]", "83010203"),
    ("map {}", "a0"),
    ("map {1: 2, 3: 4}", "a201020304"),
    ("map {\"a\": 1, \"b\": [2, 3]}", "a26161016162820203"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Every vector in [`RFC_8949_APPENDIX_A_VECTORS`], produced by the writer
    /// and compared against the RFC's hex.
    ///
    /// The vectors are *named* by their diagnostic notation and the test
    /// dispatches on the name, so a vector added to the table without a
    /// corresponding construction fails rather than being silently skipped —
    /// the sweep-that-silently-continues defect.
    #[test]
    fn rfc_8949_appendix_a_arbitrates_the_writer() {
        let mut unconsumed = Vec::new();
        for (name, expected) in RFC_8949_APPENDIX_A_VECTORS {
            let mut out = Vec::new();
            match *name {
                "uint 0" => write_uint(&mut out, 0),
                "uint 1" => write_uint(&mut out, 1),
                "uint 10" => write_uint(&mut out, 10),
                "uint 23" => write_uint(&mut out, 23),
                "uint 24" => write_uint(&mut out, 24),
                "uint 25" => write_uint(&mut out, 25),
                "uint 100" => write_uint(&mut out, 100),
                "uint 1000" => write_uint(&mut out, 1000),
                "uint 1000000" => write_uint(&mut out, 1_000_000),
                "uint 1000000000000" => write_uint(&mut out, 1_000_000_000_000),
                "uint 18446744073709551615" => write_uint(&mut out, u64::MAX),
                "bytes h''" => write_bytes(&mut out, b""),
                "bytes h'01020304'" => write_bytes(&mut out, &[1, 2, 3, 4]),
                "text \"\"" => write_text(&mut out, ""),
                "text \"a\"" => write_text(&mut out, "a"),
                "text \"IETF\"" => write_text(&mut out, "IETF"),
                "text \"\\\"\\\\\"" => write_text(&mut out, "\"\\"),
                "array []" => write_array_header(&mut out, 0),
                "array [1, 2, 3]" => {
                    write_array_header(&mut out, 3);
                    for n in 1..=3 {
                        write_uint(&mut out, n);
                    }
                }
                "map {}" => write_map_header(&mut out, 0),
                "map {1: 2, 3: 4}" => {
                    write_map_header(&mut out, 2);
                    write_uint(&mut out, 1);
                    write_uint(&mut out, 2);
                    write_uint(&mut out, 3);
                    write_uint(&mut out, 4);
                }
                "map {\"a\": 1, \"b\": [2, 3]}" => {
                    write_map_header(&mut out, 2);
                    write_text(&mut out, "a");
                    write_uint(&mut out, 1);
                    write_text(&mut out, "b");
                    write_array_header(&mut out, 2);
                    write_uint(&mut out, 2);
                    write_uint(&mut out, 3);
                }
                other => {
                    unconsumed.push(other.to_string());
                    continue;
                }
            }
            assert_eq!(
                hex(&out),
                *expected,
                "RFC 8949 Appendix A: {name} must encode as {expected}"
            );
        }
        assert!(
            unconsumed.is_empty(),
            "every vector in the table must be constructed; these were not: {unconsumed:?}"
        );
        // Four independent facts that sum, so no single figure can drift: the
        // table has 22 rows, of which 11 are integers, 2 byte strings, 4 text
        // strings, 2 arrays and 3 maps.
        assert_eq!(RFC_8949_APPENDIX_A_VECTORS.len(), 22);
        let counts = RFC_8949_APPENDIX_A_VECTORS.iter().fold([0usize; 5], |mut acc, (name, _)| {
            let bucket = match name.split(' ').next().expect("every name has a kind") {
                "uint" => 0,
                "bytes" => 1,
                "text" => 2,
                "array" => 3,
                "map" => 4,
                other => panic!("unclassified vector kind `{other}`"),
            };
            acc[bucket] += 1;
            acc
        });
        assert_eq!(counts, [11, 2, 4, 2, 3]);
        assert_eq!(
            counts.iter().sum::<usize>(),
            RFC_8949_APPENDIX_A_VECTORS.len()
        );
    }

    /// The reader agrees with the RFC for every readable vector, which is a
    /// *different formulation* from "the reader inverts the writer": the input
    /// is the RFC's hex, not this crate's output.
    #[test]
    fn rfc_8949_appendix_a_arbitrates_the_reader() {
        let decode_hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
                .collect()
        };
        for (name, encoded) in RFC_8949_APPENDIX_A_VECTORS {
            let bytes = decode_hex(encoded);
            let mut reader = CborReader::new(&bytes);
            match name.split(' ').next().expect("kind") {
                "uint" => {
                    let value = reader.read_uint().unwrap_or_else(|e| panic!("{name}: {e}"));
                    let expected: u64 =
                        name["uint ".len()..].parse().expect("the name is the value");
                    assert_eq!(value, expected, "{name}");
                }
                "bytes" => {
                    reader.read_bytes().unwrap_or_else(|e| panic!("{name}: {e}"));
                }
                "text" => {
                    reader.read_text().unwrap_or_else(|e| panic!("{name}: {e}"));
                }
                "array" => {
                    reader.read_array_header().unwrap_or_else(|e| panic!("{name}: {e}"));
                }
                "map" => {
                    reader.read_map_header().unwrap_or_else(|e| panic!("{name}: {e}"));
                }
                other => panic!("unclassified `{other}`"),
            }
        }
        // The specific values that matter for the formats here, read back.
        let bytes = decode_hex("4401020304");
        assert_eq!(
            CborReader::new(&bytes).read_bytes().expect("bytes"),
            &[1, 2, 3, 4]
        );
        let text = decode_hex("6449455446");
        assert_eq!(CborReader::new(&text).read_text().expect("text"), "IETF");
    }

    /// The reader is hostile-input safe in the four ways that matter, each
    /// asserted by its own refusal value.
    #[test]
    fn the_reader_refuses_hostile_input_without_allocating_for_it() {
        // A byte string claiming 2^63 bytes, with two bytes of input. Refused
        // on the declaration, before anything is reserved.
        let mut huge = vec![0x5b];
        huge.extend_from_slice(&(1u64 << 63).to_be_bytes());
        match CborReader::new(&huge).read_bytes() {
            Err(CborError::LengthExceedsInput {
                declared,
                available,
                ..
            }) => {
                assert_eq!(declared, 1 << 63);
                assert_eq!(available, 0);
            }
            other => {
                panic!("a 2^63-byte declaration must be refused on the declaration: {other:?}")
            }
        }
        // An array claiming 2^32 items.
        let mut many = vec![0x9a];
        many.extend_from_slice(&(1u32 << 31).to_be_bytes());
        assert!(matches!(
            CborReader::new(&many).read_array_header(),
            Err(CborError::LengthExceedsInput { .. })
        ));
        // An indefinite-length byte string (0x5f): a second spelling, refused.
        assert!(matches!(
            CborReader::new(&[0x5f]).read_bytes(),
            Err(CborError::NotDefiniteLength { info: 31, .. })
        ));
        // Truncation inside a head.
        assert!(matches!(
            CborReader::new(&[0x59, 0x01]).read_bytes(),
            Err(CborError::Truncated { .. })
        ));
        // A non-shortest length: 23 expressed in the one-byte follow-up form.
        assert!(matches!(
            CborReader::new(&[0x58, 0x17]).read_bytes(),
            Err(CborError::NotShortestForm { value: 23, .. })
        ));
        // The positive control, with exactly one variable changed from the line
        // above: the shortest form of the same length reads cleanly. Without
        // it, every refusal here is equally consistent with a reader that
        // refuses everything.
        let mut shortest = vec![0x57];
        shortest.extend_from_slice(&[0u8; 23]);
        assert_eq!(
            CborReader::new(&shortest)
                .read_bytes()
                .expect("the shortest form is accepted")
                .len(),
            23
        );
    }

    /// The writer's head is the shortest form at every boundary, in both
    /// directions. These are the four places an off-by-one changes the encoding
    /// and nothing else does.
    #[test]
    fn the_head_is_shortest_at_every_boundary() {
        for (value, expected_len) in [
            (23u64, 1usize),
            (24, 2),
            (0xff, 2),
            (0x100, 3),
            (0xffff, 3),
            (0x1_0000, 5),
            (0xffff_ffff, 5),
            (0x1_0000_0000, 9),
            (u64::MAX, 9),
        ] {
            let mut out = Vec::new();
            write_uint(&mut out, value);
            assert_eq!(out.len(), expected_len, "uint {value} head length");
            let mut reader = CborReader::new(&out);
            assert_eq!(reader.read_uint().expect("round trip"), value);
            assert_eq!(
                reader.position(),
                expected_len,
                "the reader consumed the whole head"
            );
        }
    }
}
