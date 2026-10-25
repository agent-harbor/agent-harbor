// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode identifiers: the format opencode generates and the prefix check it
//! applies to the IDs it is given.
//!
//! opencode's `Identifier` module (`packages/opencode/src/id/id.ts` in
//! <https://github.com/sst/opencode>; read from the bundle inside the
//! `opencode` 1.19.0 binary) builds every ID as
//!
//! ```text
//! <prefix>_<12 hex digits><14 base62 characters>
//! ```
//!
//! - The 12 hex digits are the low 48 bits of `timestamp_ms * 4096 + counter`,
//!   where `counter` restarts at 1 for each new millisecond. For a
//!   *descending* ID (sessions) the value is bit-inverted first, so a newer
//!   session sorts first; *ascending* IDs (messages, parts) sort oldest
//!   first.
//! - The 14 trailing characters are random, each a random byte modulo 62
//!   over `0-9A-Za-z`.
//!
//! The order matters: opencode reads a message's parts back with
//! `ORDER BY part.id`, so parts written with random IDs come back in random
//! order.
//!
//! opencode also *refuses* a session ID that does not carry the prefix:
//! the `SessionID` schema is `Schema.String.check(isStartsWith("ses"))`, and
//! `Identifier.ascending/descending("session", id)` throws
//! `ID <id> does not start with ses`. A UUID taken over from another agent can
//! never pass, which is why [`crate::session_identity`] gives OpenCode its own
//! [`SessionIdFormat`](crate::session_identity::SessionIdFormat).

use std::sync::Mutex;

/// The prefix of every opencode session ID, with its separator.
pub const SESSION_ID_PREFIX: &str = "ses_";

/// Length of the part after `<prefix>_`: 12 hex digits + 14 random characters.
const ID_BODY_LEN: usize = 26;
const RANDOM_LEN: usize = 14;
const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// opencode's `(last timestamp, counter)` pair, shared by every ID made in
/// this process so two IDs made in the same millisecond still differ in their
/// ordered part.
static CLOCK: Mutex<(i64, u64)> = Mutex::new((0, 0));

/// Sort direction of an opencode ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdOrder {
    /// Older IDs sort first (messages, parts).
    Ascending,
    /// Newer IDs sort first (sessions).
    Descending,
}

/// Is `value` a session ID opencode both accepts and could have made: the
/// `ses_` prefix followed by a non-empty run of ASCII letters and digits?
///
/// opencode's own check is only `startsWith("ses")`. This also requires the
/// `_` separator, because opencode recovers an ID's timestamp from the text
/// after the first `_` (`Identifier.timestamp`), and an alphanumeric body,
/// because that is all opencode ever generates.
pub fn is_session_id(value: &str) -> bool {
    value
        .strip_prefix(SESSION_ID_PREFIX)
        .is_some_and(|body| !body.is_empty() && body.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// A fresh session ID, made the way opencode makes one
/// (`SessionID.create()`: descending, timestamped now).
pub fn new_session_id() -> String {
    new_id("ses", IdOrder::Descending, now_ms())
}

/// A fresh opencode ID with `prefix` (without the `_`), ordered by
/// `timestamp_ms`.
pub fn new_id(prefix: &str, order: IdOrder, timestamp_ms: i64) -> String {
    let counter = {
        // A poisoned lock still holds a usable pair; the counter only has to
        // keep IDs of one millisecond apart.
        let mut clock = CLOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if clock.0 != timestamp_ms {
            *clock = (timestamp_ms, 0);
        }
        clock.1 += 1;
        clock.1
    };
    format_id(prefix, order, timestamp_ms, counter, &random_bytes())
}

/// `<prefix>_<12 hex digits of the ordered value><14 base62 characters>`.
fn format_id(
    prefix: &str,
    order: IdOrder,
    timestamp_ms: i64,
    counter: u64,
    random: &[u8; RANDOM_LEN],
) -> String {
    // Two's-complement wrapping mirrors opencode's BigInt arithmetic, of which
    // only the low 48 bits are kept.
    let mut value = (timestamp_ms as u64).wrapping_mul(4096).wrapping_add(counter);
    if order == IdOrder::Descending {
        value = !value;
    }
    let mut id = String::with_capacity(prefix.len() + 1 + ID_BODY_LEN);
    id.push_str(prefix);
    id.push('_');
    id.push_str(&format!("{:012x}", value & 0xffff_ffff_ffff));
    id.extend(random.iter().map(|byte| BASE62[usize::from(*byte) % 62] as char));
    id
}

/// 14 random bytes: the fully random bytes of a v4 UUID (all but byte 6,
/// which carries the version, and byte 8, which carries the variant).
fn random_bytes() -> [u8; RANDOM_LEN] {
    let uuid = uuid::Uuid::new_v4();
    let bytes = uuid.as_bytes();
    let mut out = [0u8; RANDOM_LEN];
    for (slot, index) in out.iter_mut().zip([0, 1, 2, 3, 4, 5, 7, 9, 10, 11, 12, 13, 14, 15]) {
        *slot = bytes[index];
    }
    out
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_opencode_shape(id: &str, prefix: &str) {
        let body = id.strip_prefix(&format!("{prefix}_")).expect(id);
        assert_eq!(body.len(), ID_BODY_LEN, "{id}");
        assert!(body[..12].bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(body[12..].bytes().all(|b| b.is_ascii_alphanumeric()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_ids_have_opencodes_shape_and_pass_the_check() {
        let id = new_session_id();
        assert_opencode_shape(&id, "ses");
        assert!(is_session_id(&id));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_check_needs_the_prefix_and_an_alphanumeric_body() {
        for valid in ["ses_test001", "ses_x", "ses_fe3a9c0b1d2eAbCdEfGhIjKlMn"] {
            assert!(is_session_id(valid), "{valid}");
        }
        for invalid in [
            "",
            "ses_",
            "ses",
            "session-1",
            "SES_abc",
            "ses_a b",
            "ses_a-b",
            "msg_abc",
            "0b6e8d8e-2a43-4b59-9d0c-5b6f5f0f2a11",
        ] {
            assert!(!is_session_id(invalid), "{invalid}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ascending_ids_sort_by_time_and_by_counter_within_a_millisecond() {
        // The process-wide clock is shared with every other test, so the
        // ordering is checked on the pure formatter with explicit counters;
        // random bytes are chosen to sort the *wrong* way, so only the
        // ordered part can put the IDs in order.
        let ids = [
            format_id(
                "prt",
                IdOrder::Ascending,
                1_760_000_000_000,
                1,
                &[61; RANDOM_LEN],
            ),
            format_id(
                "prt",
                IdOrder::Ascending,
                1_760_000_000_000,
                2,
                &[0; RANDOM_LEN],
            ),
            format_id(
                "prt",
                IdOrder::Ascending,
                1_760_000_000_001,
                1,
                &[0; RANDOM_LEN],
            ),
        ];
        for id in &ids {
            assert_opencode_shape(id, "prt");
        }
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(sorted, ids);
        assert_opencode_shape(&new_id("prt", IdOrder::Ascending, 1_760_000_000_000), "prt");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn descending_ids_put_the_newer_one_first() {
        let older = format_id(
            "ses",
            IdOrder::Descending,
            1_750_000_000_000,
            1,
            &[0; RANDOM_LEN],
        );
        let newer = format_id(
            "ses",
            IdOrder::Descending,
            1_750_000_000_500,
            1,
            &[61; RANDOM_LEN],
        );
        assert!(newer < older, "{newer} should sort before {older}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_ordered_part_matches_opencodes_arithmetic() {
        // opencode: (BigInt(ts) * 4096n + counter), low 48 bits, as 12 hex
        // digits; the first ID of a millisecond has counter 1.
        let ts = 1_700_000_000_123_i64;
        let id = format_id("msg", IdOrder::Ascending, ts, 1, &[0; RANDOM_LEN]);
        let expected = ((ts as u64) * 4096 + 1) & 0xffff_ffff_ffff;
        assert_eq!(&id[4..16], format!("{expected:012x}"));
        // Descending inverts the same value.
        let id = format_id("ses", IdOrder::Descending, ts, 1, &[0; RANDOM_LEN]);
        assert_eq!(&id[4..16], format!("{:012x}", !expected & 0xffff_ffff_ffff));
    }
}
