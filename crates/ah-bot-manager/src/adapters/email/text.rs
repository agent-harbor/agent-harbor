// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! UTF-8-safe text helpers shared by the email parsers.
//!
//! Every Subject and body line of an inbound message is untrusted text and can
//! hold any UTF-8: Cyrillic, CJK, emoji, combining marks. Indexing a `&str`
//! with a byte range that ends inside a multi-byte character panics (see the
//! "Panics" note of
//! [`str` indexing](https://doc.rust-lang.org/std/primitive.str.html#impl-Index%3CI%3E-for-str)
//! and [`str::get`], which returns `None` instead), so the email parsers never
//! cut a line at a prefix's byte length directly: they go through
//! [`strip_prefix_ignore_ascii_case`], which cannot panic.
//!
//! Before this helper the command parser (`commands.rs`), the bounce parser
//! (`bounce.rs`) and the reply-subject builder (`smtp.rs`) each sliced
//! `&s[..prefix.len()]`, so an ordinary `Subject: Привет` (whose third byte is
//! inside `р`) crashed the email dispatcher (audit-mgr #641).

/// Strip `prefix` from the start of `s`, comparing ASCII letters without
/// regard to case, and return the rest of `s`; `None` when `s` does not start
/// with `prefix`.
///
/// The comparison is [`str::eq_ignore_ascii_case`]: ASCII letters match in
/// either case and every other character must match exactly.
///
/// Never panics, for any `s` and `prefix`. When `prefix.len()` is past the end
/// of `s`, or falls inside a multi-byte character of `s`, [`str::get`]
/// returns `None` and so does this function. That answer is exact, not merely
/// safe: a match pairs every byte of `prefix` with a byte of `s` of the same
/// kind (an ASCII byte only matches an ASCII byte, and a non-ASCII byte only
/// itself), so `s` starts with the complete characters of `prefix` only when
/// the cut lands on a character boundary of `s`.
pub(crate) fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        // `head` ended on a character boundary, so this `get` succeeds.
        s.get(prefix.len()..)
    } else {
        None
    }
}

/// Inputs and generators shared by the email parsers' no-panic tests
/// (audit-mgr #641).
#[cfg(test)]
pub(crate) mod test_support {
    use proptest::prelude::*;

    /// The inputs audit-mgr #641 names: a Cyrillic, a CJK and an emoji
    /// subject, a combining mark (U+0301) across byte 3 and across byte 4,
    /// and the empty string. Bytes 3 and 4 are the cuts of the `Re:`/`FW:`
    /// and `Fwd:` subject prefixes.
    pub(crate) const AUDIT_641_TEXTS: [&str; 6] = [
        "Привет",
        "你好世界",
        "🙂🙂",
        "ab\u{0301}c",
        "abc\u{0301}d",
        "",
    ];

    /// Characters of every UTF-8 width (2, 2, 2, 3 and 4 bytes; U+0301 is a
    /// combining mark).
    const MULTIBYTE: &[char] = &['é', 'П', '\u{0301}', '你', '🙂'];

    /// Separators and punctuation the parsers split on.
    const SEPARATORS: &[char] = &[' ', '\t', '\r', '\n', ':', '/', ';', '<', '>', '\u{10FFFF}'];

    /// Strings whose byte `cut` falls strictly inside a multi-byte character:
    /// one per character of [`MULTIBYTE`] and per byte offset inside it, with
    /// ASCII before and after, so the string is longer than `cut`. These are
    /// the exact layouts that made `&s[..cut]` panic.
    pub(crate) fn multibyte_char_across_byte(cut: usize) -> Vec<String> {
        let mut cases = Vec::new();
        for &c in MULTIBYTE {
            for inside in 1..c.len_utf8() {
                // `inside` bytes of `c` sit before the cut, the rest after it.
                let Some(lead) = cut.checked_sub(inside) else {
                    continue;
                };
                let case = format!("{}{c} tail", "x".repeat(lead));
                assert!(
                    !case.is_char_boundary(cut),
                    "{case:?} must straddle byte {cut}"
                );
                cases.push(case);
            }
        }
        cases
    }

    /// Untrusted mail text: arbitrary Unicode scalar values, characters of
    /// every UTF-8 width, separators and line breaks, and the ASCII `words`
    /// the parser under test looks for, so generated lines both match and
    /// miss its prefixes and cut them inside characters of each width.
    pub(crate) fn mail_text(words: &'static [&'static str]) -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            any::<char>().prop_map(String::from),
            prop::sample::select(MULTIBYTE).prop_map(String::from),
            prop::sample::select(SEPARATORS).prop_map(String::from),
            prop::sample::select(words).prop_map(String::from),
        ];
        prop::collection::vec(piece, 0..16).prop_map(|pieces| pieces.concat())
    }

    /// The configuration of the no-panic properties: enough cases to cover
    /// each layout many times, and no regression files written into the
    /// source tree (the deterministic cases above pin the known layouts).
    pub(crate) fn no_panic_config() -> ProptestConfig {
        ProptestConfig {
            cases: 2048,
            failure_persistence: None,
            ..ProptestConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        AUDIT_641_TEXTS, mail_text, multibyte_char_across_byte, no_panic_config,
    };
    use super::*;
    use proptest::prelude::*;

    /// Prefix words for the generated text: the parsers' prefixes, of
    /// lengths 3 to 19 bytes.
    const PREFIXES: &[&str] = &[
        "Re:",
        "re:",
        "Fwd:",
        "FW:",
        "Status:",
        "Original-Recipient:",
        "x",
    ];

    #[test]
    fn audit_inputs_cut_inside_a_character_and_do_not_match() {
        // The layouts are as the audit describes them: the cut of a 3- or
        // 4-byte prefix lands inside a character.
        assert!(!"Привет".is_char_boundary(3));
        assert!(!"你好世界".is_char_boundary(4));
        assert!(!"🙂🙂".is_char_boundary(3));
        assert!(!"ab\u{0301}c".is_char_boundary(3));
        assert!(!"abc\u{0301}d".is_char_boundary(4));
        for s in AUDIT_641_TEXTS {
            for prefix in ["Re:", "Fwd:", "FW:", "re:", "Status:", "Message-ID:"] {
                assert_eq!(
                    strip_prefix_ignore_ascii_case(s, prefix),
                    None,
                    "{s:?} / {prefix:?}"
                );
            }
        }
    }

    #[test]
    fn every_straddling_layout_returns_none() {
        for cut in 1..=24 {
            let cases = multibyte_char_across_byte(cut);
            assert!(!cases.is_empty(), "no case for byte {cut}");
            let prefix = "x".repeat(cut);
            for s in cases {
                assert_eq!(
                    strip_prefix_ignore_ascii_case(&s, &prefix),
                    None,
                    "{s:?} / {cut}"
                );
            }
        }
    }

    #[test]
    fn matches_ascii_case_insensitively_and_keeps_the_rest() {
        assert_eq!(
            strip_prefix_ignore_ascii_case("Re: Привет", "re:"),
            Some(" Привет")
        );
        assert_eq!(
            strip_prefix_ignore_ascii_case("FWD:你好", "Fwd:"),
            Some("你好")
        );
        assert_eq!(strip_prefix_ignore_ascii_case("re:", "RE:"), Some(""));
        assert_eq!(strip_prefix_ignore_ascii_case("", ""), Some(""));
        assert_eq!(strip_prefix_ignore_ascii_case("Re", "Re:"), None);
        // Non-ASCII characters of the prefix match only themselves.
        assert_eq!(
            strip_prefix_ignore_ascii_case("Тема: x", "Тема:"),
            Some(" x")
        );
        assert_eq!(strip_prefix_ignore_ascii_case("тема: x", "Тема:"), None);
    }

    proptest! {
        #![proptest_config(no_panic_config())]

        /// The helper agrees with an oracle that cannot panic: ASCII
        /// lowercasing keeps every byte where it is and leaves non-ASCII bytes
        /// alone, so `s` starts with `prefix` ignoring ASCII case exactly when
        /// the lowercased `s` starts with the lowercased `prefix`.
        #[test]
        fn agrees_with_the_lowercase_oracle(s in mail_text(PREFIXES), prefix in mail_text(PREFIXES)) {
            let expected = if s.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
                // A match always ends on a character boundary of `s`.
                prop_assert!(s.is_char_boundary(prefix.len()));
                Some(&s[prefix.len()..])
            } else {
                None
            };
            prop_assert_eq!(strip_prefix_ignore_ascii_case(&s, &prefix), expected);
        }

        /// A copy of `prefix` in either ASCII case, followed by anything, is
        /// stripped back to that tail.
        #[test]
        fn strips_a_case_changed_copy(
            prefix in mail_text(PREFIXES),
            tail in mail_text(PREFIXES),
            upper in any::<bool>(),
        ) {
            let copy = if upper { prefix.to_ascii_uppercase() } else { prefix.to_ascii_lowercase() };
            let s = format!("{copy}{tail}");
            prop_assert_eq!(strip_prefix_ignore_ascii_case(&s, &prefix), Some(tail.as_str()));
        }

        #[test]
        fn never_panics_on_arbitrary_text(s in any::<String>(), prefix in mail_text(PREFIXES)) {
            let _ = strip_prefix_ignore_ascii_case(&s, &prefix);
        }
    }
}
