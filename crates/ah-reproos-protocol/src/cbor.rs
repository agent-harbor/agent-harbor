// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A deliberately small CBOR codec for the subset the protocol uses:
//! unsigned integers, byte strings, text strings, arrays and maps.
//!
//! Encoding is RFC 8949 §4.2.1 "core deterministic encoding": shortest
//! argument form, definite lengths only, and map entries ordered by the
//! bytewise lexicographic order of their encoded keys.
//! <https://www.rfc-editor.org/rfc/rfc8949#section-4.2.1>
//!
//! Decoding is strict in exactly the ways the protocol requires: anything
//! that is not already in deterministic form (a longer-than-needed
//! argument, an indefinite length, map keys out of order or duplicated),
//! any major type outside the subset, invalid UTF-8 in a text string, and
//! trailing bytes are all `malformed`. One set of bytes therefore has one
//! meaning, which is what makes a `PlanId` well defined.
//!
//! A hand-written codec is used instead of a general CBOR crate because the
//! protocol depends on exact control of both directions, and the subset is
//! small enough to audit in one sitting.

use crate::error::Refusal;

/// Nesting bound, as in the reference implementation's reader.
const MAX_DEPTH: usize = 256;

/// One CBOR data item of the supported subset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    UInt(u64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Value>),
    /// Entries in any order; `encode` sorts them.
    Map(Vec<(Value, Value)>),
}

impl Value {
    /// A map with text keys, the shape of every protocol record.
    pub fn text_map<K: Into<String>>(entries: impl IntoIterator<Item = (K, Value)>) -> Value {
        Value::Map(entries.into_iter().map(|(k, v)| (Value::Text(k.into()), v)).collect())
    }

    pub fn text(s: impl Into<String>) -> Value {
        Value::Text(s.into())
    }

    /// The value of text key `key` in a map, or `None`.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(entries) => entries.iter().find_map(|(k, v)| match k {
                Value::Text(t) if t == key => Some(v),
                _ => None,
            }),
            _ => None,
        }
    }
}

fn put_head(out: &mut Vec<u8>, major: u8, arg: u64) {
    let m = major << 5;
    if arg < 24 {
        out.push(m | arg as u8);
    } else if arg <= u8::MAX as u64 {
        out.push(m | 24);
        out.push(arg as u8);
    } else if arg <= u16::MAX as u64 {
        out.push(m | 25);
        out.extend_from_slice(&(arg as u16).to_be_bytes());
    } else if arg <= u32::MAX as u64 {
        out.push(m | 26);
        out.extend_from_slice(&(arg as u32).to_be_bytes());
    } else {
        out.push(m | 27);
        out.extend_from_slice(&arg.to_be_bytes());
    }
}

fn encode_into(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::UInt(n) => put_head(out, 0, *n),
        Value::Bytes(b) => {
            put_head(out, 2, b.len() as u64);
            out.extend_from_slice(b);
        }
        Value::Text(t) => {
            put_head(out, 3, t.len() as u64);
            out.extend_from_slice(t.as_bytes());
        }
        Value::Array(items) => {
            put_head(out, 4, items.len() as u64);
            for item in items {
                encode_into(item, out);
            }
        }
        Value::Map(entries) => {
            let mut encoded: Vec<(Vec<u8>, Vec<u8>)> =
                entries.iter().map(|(k, v)| (encode(k), encode(v))).collect();
            encoded.sort_by(|a, b| a.0.cmp(&b.0));
            put_head(out, 5, encoded.len() as u64);
            for (k, v) in encoded {
                out.extend_from_slice(&k);
                out.extend_from_slice(&v);
            }
        }
    }
}

/// Deterministic encoding of `v`.
pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(v, &mut out);
    out
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Refusal> {
        if self.bytes.len() - self.pos < n {
            return Err(Refusal::malformed("CBOR: truncated"));
        }
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    /// One head; refuses indefinite lengths and non-shortest arguments.
    fn head(&mut self) -> Result<(u8, u64), Refusal> {
        let first = self.take(1)?[0];
        let major = first >> 5;
        let info = first & 0x1f;
        let arg = match info {
            0..=23 => info as u64,
            24 => {
                let v = self.take(1)?[0] as u64;
                if v < 24 {
                    return Err(Refusal::malformed("CBOR: non-preferred head"));
                }
                v
            }
            25 => {
                let v = u16::from_be_bytes(self.take(2)?.try_into().expect("2 bytes")) as u64;
                if v <= u8::MAX as u64 {
                    return Err(Refusal::malformed("CBOR: non-preferred head"));
                }
                v
            }
            26 => {
                let v = u32::from_be_bytes(self.take(4)?.try_into().expect("4 bytes")) as u64;
                if v <= u16::MAX as u64 {
                    return Err(Refusal::malformed("CBOR: non-preferred head"));
                }
                v
            }
            27 => {
                let v = u64::from_be_bytes(self.take(8)?.try_into().expect("8 bytes"));
                if v <= u32::MAX as u64 {
                    return Err(Refusal::malformed("CBOR: non-preferred head"));
                }
                v
            }
            31 => return Err(Refusal::malformed("CBOR: indefinite length")),
            _ => return Err(Refusal::malformed("CBOR: reserved additional information")),
        };
        Ok((major, arg))
    }

    fn len_arg(&self, arg: u64) -> Result<usize, Refusal> {
        // A declared length never sizes an allocation before it is compared
        // with what remains of the input.
        let remaining = (self.bytes.len() - self.pos) as u64;
        if arg > remaining {
            return Err(Refusal::malformed("CBOR: length exceeds input"));
        }
        Ok(arg as usize)
    }

    fn item(&mut self, depth: usize) -> Result<Value, Refusal> {
        if depth > MAX_DEPTH {
            return Err(Refusal::malformed("CBOR: nesting too deep"));
        }
        let (major, arg) = self.head()?;
        match major {
            0 => Ok(Value::UInt(arg)),
            2 => {
                let n = self.len_arg(arg)?;
                Ok(Value::Bytes(self.take(n)?.to_vec()))
            }
            3 => {
                let n = self.len_arg(arg)?;
                let raw = self.take(n)?.to_vec();
                String::from_utf8(raw)
                    .map(Value::Text)
                    .map_err(|_| Refusal::malformed("CBOR: text is not UTF-8"))
            }
            4 => {
                // Every element is at least one byte.
                let n = self.len_arg(arg)?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.item(depth + 1)?);
                }
                Ok(Value::Array(items))
            }
            5 => {
                let n = self.len_arg(arg)?;
                let mut entries = Vec::with_capacity(n);
                let mut prev_key: Option<Vec<u8>> = None;
                for _ in 0..n {
                    let key_start = self.pos;
                    let k = self.item(depth + 1)?;
                    let key_bytes = self.bytes[key_start..self.pos].to_vec();
                    if let Some(prev) = &prev_key {
                        match prev.cmp(&key_bytes) {
                            std::cmp::Ordering::Less => {}
                            std::cmp::Ordering::Equal => {
                                return Err(Refusal::malformed("CBOR: duplicate map key"));
                            }
                            std::cmp::Ordering::Greater => {
                                return Err(Refusal::malformed("CBOR: map keys out of order"));
                            }
                        }
                    }
                    prev_key = Some(key_bytes);
                    let v = self.item(depth + 1)?;
                    entries.push((k, v));
                }
                Ok(Value::Map(entries))
            }
            _ => Err(Refusal::malformed(
                "CBOR: major type outside the protocol subset",
            )),
        }
    }
}

/// Exactly one deterministically encoded item, and nothing after it.
pub fn decode(bytes: &[u8]) -> Result<Value, Refusal> {
    let mut r = Reader { bytes, pos: 0 };
    let v = r.item(0)?;
    if r.pos != bytes.len() {
        return Err(Refusal::malformed("CBOR: trailing data"));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8949_appendix_a_heads_round_trip() {
        // A selection of RFC 8949 Appendix A examples in the subset.
        for (v, hex) in [
            (Value::UInt(0), "00"),
            (Value::UInt(23), "17"),
            (Value::UInt(24), "1818"),
            (Value::UInt(1000), "1903e8"),
            (Value::UInt(1_000_000), "1a000f4240"),
            (Value::UInt(1_000_000_000_000), "1b000000e8d4a51000"),
            (Value::Bytes(vec![1, 2, 3, 4]), "4401020304"),
            (Value::text("IETF"), "6449455446"),
            (
                Value::Array(vec![Value::UInt(1), Value::UInt(2), Value::UInt(3)]),
                "83010203",
            ),
        ] {
            let enc = encode(&v);
            assert_eq!(crate::hex::encode(&enc), hex);
            assert_eq!(decode(&enc).unwrap(), v);
        }
    }

    #[test]
    fn map_keys_are_sorted_by_encoded_bytes() {
        // "b" (0x61 0x62) sorts before "aa" (0x62 ...): shorter keys first.
        let m = Value::text_map([("aa", Value::UInt(1)), ("b", Value::UInt(2))]);
        assert_eq!(crate::hex::encode(&encode(&m)), "a261620262616101");
    }

    #[test]
    fn non_deterministic_input_is_refused() {
        for hex in [
            "1817",           // 23 in a one-byte argument
            "190017",         // 23 in a two-byte argument
            "5f4101ff",       // indefinite byte string
            "a2616201616101", // keys out of order
            "a2616101616102", // duplicate key
            "0000",           // trailing data
            "20",             // negative integer: outside the subset
            "f5",             // true: outside the subset
            "6180",           // invalid UTF-8
            "4501",           // truncated
        ] {
            let bytes = crate::hex::decode(hex).unwrap();
            let err = decode(&bytes).unwrap_err();
            assert_eq!(err.reason, crate::RefusalReason::Malformed, "{hex}");
        }
    }
}
