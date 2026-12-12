// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A minimal reader of the protobuf wire format, for the few Cursor messages
//! the session reader decodes.
//!
//! Cursor stores its conversation state as protobuf messages
//! (`agent.v1.ConversationStateStructure` and the messages it points to) whose
//! schema ships only inside Cursor's own JavaScript bundles. The reader needs
//! a handful of fields from a handful of messages, so instead of declaring
//! `prost` structs (which reject a message outright when a declared field
//! arrives with another wire type, a change Cursor is free to make to a
//! field it deprecated) it walks the wire format and picks the fields it
//! knows, skipping the rest as the format allows
//! (<https://protobuf.dev/programming-guides/encoding/>). A field whose wire
//! type is not the expected one is ignored, not fatal.

/// One field occurrence of a protobuf message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireValue<'a> {
    /// Wire type 0.
    Varint(u64),
    /// Wire type 1.
    Fixed64(u64),
    /// Wire type 2: bytes, a string, a packed array or an embedded message.
    Bytes(&'a [u8]),
    /// Wire type 5.
    Fixed32(u32),
}

/// Why a buffer is not a protobuf message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WireError {
    /// A varint or a length runs past the end of the buffer.
    #[error("truncated protobuf field")]
    Truncated,
    /// A varint longer than ten bytes.
    #[error("overlong protobuf varint")]
    OverlongVarint,
    /// Field number 0, or a group (wire types 3 and 4, which proto3 never
    /// writes), or an undefined wire type.
    #[error("invalid protobuf field key")]
    InvalidKey,
    /// More fields than one message's decoded entries may cost
    /// ([`MAX_FIELDS`], SEC-681).
    #[error("protobuf message of more fields than it may decode into")]
    TooManyFields,
}

/// The most a field of a message can cost a decode, in bytes: its
/// `(u32, WireValue)` entry (32), and what `ConversationState::decode`
/// builds from it while the entries are alive: a `bytes_of` slice (16), a
/// `map_entries` pair (40) and the owned pair it is copied into (48).
const FIELD_DECODE_COST: usize = 32 + 16 + 40 + 48;

/// The most fields [`fields`] decodes from one message. A field can be 2
/// to 4 bytes on the wire, so a decode of a message of empty fields would
/// take some 30 times its length. It may take at most one record's parse
/// budget (`JsonlFramingLimits::max_parse_bytes`, SEC-681), as the values
/// of a JSON record may: about 2 million fields, far more than a real
/// conversation state holds.
pub(crate) const MAX_FIELDS: usize = crate::session_watchers::JsonlFramingLimits::SESSION_WATCHERS
    .max_parse_bytes as usize
    / FIELD_DECODE_COST;

/// Read one varint at `*pos`, advancing it.
fn read_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, WireError> {
    let mut value = 0u64;
    for shift in 0..10 {
        let byte = *bytes.get(*pos).ok_or(WireError::Truncated)?;
        *pos += 1;
        value |= u64::from(byte & 0x7f) << (shift * 7);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(WireError::OverlongVarint)
}

/// Take `len` bytes at `*pos`, advancing it.
fn take<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], WireError> {
    let end = pos.checked_add(len).ok_or(WireError::Truncated)?;
    let slice = bytes.get(*pos..end).ok_or(WireError::Truncated)?;
    *pos = end;
    Ok(slice)
}

/// Every field of the message in `bytes`, in wire order.
///
/// The fields are counted in a first pass that holds none of them, and a
/// message of more than [`MAX_FIELDS`] is refused before any is held
/// (SEC-681); the second pass holds exactly as many as there are.
///
/// # Errors
///
/// [`WireError`] when `bytes` is not a well-formed protobuf message, or has
/// more than [`MAX_FIELDS`] fields.
pub(crate) fn fields(bytes: &[u8]) -> Result<Vec<(u32, WireValue<'_>)>, WireError> {
    let mut count = 0usize;
    let mut pos = 0usize;
    while pos < bytes.len() {
        next_field(bytes, &mut pos)?;
        count += 1;
        if count > MAX_FIELDS {
            return Err(WireError::TooManyFields);
        }
    }
    let mut out = Vec::with_capacity(count);
    let mut pos = 0usize;
    while pos < bytes.len() {
        out.push(next_field(bytes, &mut pos)?);
    }
    Ok(out)
}

/// Read the field at `*pos`, advancing past it.
fn next_field<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<(u32, WireValue<'a>), WireError> {
    let key = read_varint(bytes, pos)?;
    let number = u32::try_from(key >> 3).map_err(|_| WireError::InvalidKey)?;
    if number == 0 {
        return Err(WireError::InvalidKey);
    }
    let value = match key & 7 {
        0 => WireValue::Varint(read_varint(bytes, pos)?),
        1 => {
            let raw = take(bytes, pos, 8)?;
            let mut array = [0u8; 8];
            array.copy_from_slice(raw);
            WireValue::Fixed64(u64::from_le_bytes(array))
        }
        2 => {
            let len =
                usize::try_from(read_varint(bytes, pos)?).map_err(|_| WireError::Truncated)?;
            WireValue::Bytes(take(bytes, pos, len)?)
        }
        5 => {
            let raw = take(bytes, pos, 4)?;
            let mut array = [0u8; 4];
            array.copy_from_slice(raw);
            WireValue::Fixed32(u32::from_le_bytes(array))
        }
        _ => return Err(WireError::InvalidKey),
    };
    Ok((number, value))
}

/// The length-delimited occurrences of field `number`, in order.
pub(crate) fn bytes_of<'a>(fields: &[(u32, WireValue<'a>)], number: u32) -> Vec<&'a [u8]> {
    fields
        .iter()
        .filter(|(field, _)| *field == number)
        .filter_map(|(_, value)| match value {
            WireValue::Bytes(bytes) => Some(*bytes),
            _ => None,
        })
        .collect()
}

/// The last length-delimited occurrence of field `number` (proto3's rule for
/// a singular field written more than once).
pub(crate) fn last_bytes<'a>(fields: &[(u32, WireValue<'a>)], number: u32) -> Option<&'a [u8]> {
    bytes_of(fields, number).pop()
}

/// The last occurrence of string field `number`, when it is valid UTF-8.
pub(crate) fn last_string(fields: &[(u32, WireValue<'_>)], number: u32) -> Option<String> {
    last_bytes(fields, number).and_then(|bytes| std::str::from_utf8(bytes).ok().map(str::to_string))
}

/// Every occurrence of repeated string field `number` that is valid UTF-8.
pub(crate) fn strings_of(fields: &[(u32, WireValue<'_>)], number: u32) -> Vec<String> {
    bytes_of(fields, number)
        .into_iter()
        .filter_map(|bytes| std::str::from_utf8(bytes).ok().map(str::to_string))
        .collect()
}

/// The last varint occurrence of field `number`.
pub(crate) fn last_varint(fields: &[(u32, WireValue<'_>)], number: u32) -> Option<u64> {
    fields.iter().rev().find_map(|(field, value)| match value {
        WireValue::Varint(value) if *field == number => Some(*value),
        _ => None,
    })
}

/// The entries of map field `number`: each entry is a message whose field 1
/// is the key and field 2 the value
/// (<https://protobuf.dev/programming-guides/encoding/#maps>). Entries that
/// are not well formed, or whose key is not UTF-8, are skipped.
pub(crate) fn map_entries<'a>(
    fields: &[(u32, WireValue<'a>)],
    number: u32,
) -> Vec<(String, &'a [u8])> {
    bytes_of(fields, number)
        .into_iter()
        .filter_map(|entry| {
            let entry_fields = self::fields(entry).ok()?;
            let key = last_string(&entry_fields, 1)?;
            let value = last_bytes(&entry_fields, 2).unwrap_or_default();
            Some((key, value))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod encode {
    //! A protobuf encoder for synthetic test fixtures.

    /// Append `value` as a varint.
    pub(crate) fn varint(out: &mut Vec<u8>, mut value: u64) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    /// Append length-delimited field `number`.
    pub(crate) fn bytes_field(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
        varint(out, (u64::from(number) << 3) | 2);
        varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    /// Append varint field `number`.
    pub(crate) fn varint_field(out: &mut Vec<u8>, number: u32, value: u64) {
        varint(out, u64::from(number) << 3);
        varint(out, value);
    }

    /// One map entry (`key` → `value`) of map field `number`.
    pub(crate) fn map_entry(out: &mut Vec<u8>, number: u32, key: &str, value: &[u8]) {
        let mut entry = Vec::new();
        bytes_field(&mut entry, 1, key.as_bytes());
        bytes_field(&mut entry, 2, value);
        bytes_field(out, number, &entry);
    }
}

#[cfg(test)]
mod tests {
    use super::encode::*;
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn fields_round_trip_every_wire_type_and_skip_unknown_ones() {
        let mut message = Vec::new();
        varint_field(&mut message, 26, 1_700_000_000_000);
        bytes_field(&mut message, 9, b"file:///w");
        bytes_field(&mut message, 9, b"file:///x");
        // A fixed64 and a fixed32 field the reader does not know.
        message.push((7 << 3) | 1);
        message.extend_from_slice(&42u64.to_le_bytes());
        message.push((8 << 3) | 5);
        message.extend_from_slice(&7u32.to_le_bytes());
        map_entry(&mut message, 31, "sub", &[1, 2, 3]);

        let parsed = fields(&message).expect("well-formed message");
        assert_eq!(last_varint(&parsed, 26), Some(1_700_000_000_000));
        assert_eq!(strings_of(&parsed, 9), vec!["file:///w", "file:///x"]);
        assert_eq!(last_string(&parsed, 9).as_deref(), Some("file:///x"));
        assert!(parsed.contains(&(7, WireValue::Fixed64(42))));
        assert!(parsed.contains(&(8, WireValue::Fixed32(7))));
        assert_eq!(
            map_entries(&parsed, 31),
            vec![("sub".to_string(), &[1u8, 2, 3][..])]
        );
        // A varint where bytes are expected is ignored, not fatal.
        assert_eq!(last_string(&parsed, 26), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn malformed_messages_are_refused() {
        // A length past the end.
        assert_eq!(fields(&[(1 << 3) | 2, 5, b'a']), Err(WireError::Truncated));
        // A group, which proto3 never writes.
        assert_eq!(fields(&[(1 << 3) | 3]), Err(WireError::InvalidKey));
        // Field number zero.
        assert_eq!(fields(&[0, 1]), Err(WireError::InvalidKey));
        // An eleven-byte varint.
        assert_eq!(
            fields(&[
                8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1
            ]),
            Err(WireError::OverlongVarint)
        );
        assert_eq!(fields(&[]), Ok(Vec::new()));
    }

    /// A message of more fields than its decode may cost is refused before
    /// any is held (SEC-681): its 2-byte empty fields would decode into some
    /// 30 times its length. The limit itself decodes.
    #[test]
    #[serial_test::parallel(env)]
    fn a_message_of_more_fields_than_the_budget_is_refused() {
        let budget = crate::session_watchers::JsonlFramingLimits::SESSION_WATCHERS.max_parse_bytes;
        let entry = std::mem::size_of::<(u32, WireValue<'static>)>() as u64;
        let entries_only = usize::try_from(budget / entry).expect("the limit fits");
        assert!(
            MAX_FIELDS < entries_only,
            "the cap leaves room for what the decode builds from the entries"
        );
        let limit = MAX_FIELDS;
        // Field 1, wire type 2, length 0: two bytes each.
        let mut message = [0x0a_u8, 0x00].repeat(limit + 1);
        assert!(
            fields(&message).is_err(),
            "{} empty fields were decoded, over the {budget}-byte budget",
            limit + 1
        );
        message.truncate(2 * limit);
        assert_eq!(fields(&message).map(|fields| fields.len()), Ok(limit));
    }
}
