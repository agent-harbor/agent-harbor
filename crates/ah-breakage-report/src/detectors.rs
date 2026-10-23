// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The disguised data detectors DS1-DS8 (`specs/Breakage-Ingestion-API.md`
//! § Disguised data detectors).
//!
//! The [field path grammar](crate::field_path) already rules out whitespace,
//! markup, `@`, URLs, query strings and non-ASCII text. These rules catch data
//! that fits the grammar but is not a field name: ids, hashes, tokens, host
//! names, smuggled credentials. An honest client names only members its
//! parser expects, so it never trips them; they are the service's independent
//! check that it did not.
//!
//! Every function here is pure and total: any `&str` is accepted, and nothing
//! panics or allocates per byte of input beyond a few small vectors.
//!
//! # Words
//!
//! Several rules look at the words of a segment:
//!
//! - **separator words** split a segment at `_` and `-` only, so a random
//!   token cannot hide inside case changes;
//! - **case words** split each separator word further before an uppercase
//!   letter that follows a lowercase letter or a digit (`modelId` →
//!   `model`, `Id`), and before the last capital of an acronym that is
//!   followed by a lowercase letter (`HTTPStatus` → `HTTP`, `Status`).
//!
//! # Thresholds
//!
//! The thresholds are design values pinned by two corpus tests
//! (`tests/corpus.rs`): every field path the current account limits parsers
//! can produce passes, and at least 99.9 % of 10,000 random tokens are
//! refused. DS8 and the multi-run forms of DS1 and DS3 were added because
//! DS1-DS7 as first specified refused only 87 % of that corpus (short
//! letter-only tokens slip through every digit- and length-based rule); the
//! measurements are recorded in the spec.

use ah_domain_types::secret_patterns::contains_secret;

use crate::field_path::{DYNAMIC_KEY, segments};

/// One detector rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Detector {
    /// DS1: a run of 4 or more digits, 6 or more digits in one segment, or 8
    /// or more digits in the whole path.
    DigitRun,
    /// DS2: a run of 8 or more hexadecimal characters with a digit and a
    /// letter.
    HexRun,
    /// DS3: a separator word of 6 or more characters with digits and letters,
    /// or a digit between two letters.
    MixedWord,
    /// DS4: a case word longer than 24 characters, or of 16 or more
    /// characters with a Shannon entropy of at least 3.5 bits per character.
    LongOrHighEntropyWord,
    /// DS5: a known secret shape (`ah_domain_types::secret_patterns`).
    SecretShape,
    /// DS6: a segment followed by a segment that is a top-level domain.
    HostLike,
    /// DS7: a credential word followed by a further segment.
    ForbiddenWord,
    /// DS8: letter noise, the shapes of random letter-only tokens.
    LetterNoise,
}

impl Detector {
    /// The rule's id in the spec (`DS1` … `DS8`).
    pub const fn id(self) -> &'static str {
        match self {
            Detector::DigitRun => "DS1",
            Detector::HexRun => "DS2",
            Detector::MixedWord => "DS3",
            Detector::LongOrHighEntropyWord => "DS4",
            Detector::SecretShape => "DS5",
            Detector::HostLike => "DS6",
            Detector::ForbiddenWord => "DS7",
            Detector::LetterNoise => "DS8",
        }
    }
}

/// DS1 thresholds.
const DIGIT_RUN_MIN: usize = 4;
const SEGMENT_DIGITS_MIN: usize = 6;
const PATH_DIGITS_MIN: usize = 8;
/// DS2 threshold.
const HEX_RUN_MIN: usize = 8;
/// DS3 threshold.
const MIXED_WORD_MIN: usize = 6;
/// DS4 thresholds.
const LONG_WORD_MAX: usize = 24;
const ENTROPY_WORD_MIN: usize = 16;
const ENTROPY_BITS_MIN: f64 = 3.5;
/// DS8 thresholds.
const NOISE_LETTERS_MIN: usize = 6;
const VOWEL_SHARE_MIN: f64 = 0.2;
/// The longest run of capitals DS8 accepts inside a mixed-case word.
const ACRONYM_MAX: usize = 4;

/// DS6: the top-level domains a segment must not spell when it follows
/// another segment: the generic ones of the spec and every ISO 3166-1
/// alpha-2 code, plus the ccTLDs `ac`, `eu`, `su` and `uk`. Compared without
/// regard to case.
const TOP_LEVEL_DOMAINS: &[&str] = &[
    "com", "net", "org", "io", "ai", "dev", "app", "co", //
    "ac", "ad", "ae", "af", "ag", "al", "am", "ao", "aq", "ar", "as", "at", "au", "aw", "ax", "az",
    "ba", "bb", "bd", "be", "bf", "bg", "bh", "bi", "bj", "bl", "bm", "bn", "bo", "bq", "br", "bs",
    "bt", "bv", "bw", "by", "bz", "ca", "cc", "cd", "cf", "cg", "ch", "ci", "ck", "cl", "cm", "cn",
    "cr", "cu", "cv", "cw", "cx", "cy", "cz", "de", "dj", "dk", "dm", "do", "dz", "ec", "ee", "eg",
    "eh", "er", "es", "et", "eu", "fi", "fj", "fk", "fm", "fo", "fr", "ga", "gb", "gd", "ge", "gf",
    "gg", "gh", "gi", "gl", "gm", "gn", "gp", "gq", "gr", "gs", "gt", "gu", "gw", "gy", "hk", "hm",
    "hn", "hr", "ht", "hu", "id", "ie", "il", "im", "in", "iq", "ir", "is", "it", "je", "jm", "jo",
    "jp", "ke", "kg", "kh", "ki", "km", "kn", "kp", "kr", "kw", "ky", "kz", "la", "lb", "lc", "li",
    "lk", "lr", "ls", "lt", "lu", "lv", "ly", "ma", "mc", "md", "me", "mf", "mg", "mh", "mk", "ml",
    "mm", "mn", "mo", "mp", "mq", "mr", "ms", "mt", "mu", "mv", "mw", "mx", "my", "mz", "na", "nc",
    "ne", "nf", "ng", "ni", "nl", "no", "np", "nr", "nu", "nz", "om", "pa", "pe", "pf", "pg", "ph",
    "pk", "pl", "pm", "pn", "pr", "ps", "pt", "pw", "py", "qa", "re", "ro", "rs", "ru", "rw", "sa",
    "sb", "sc", "sd", "se", "sg", "sh", "si", "sj", "sk", "sl", "sm", "sn", "so", "sr", "ss", "st",
    "su", "sv", "sx", "sy", "sz", "tc", "td", "tf", "tg", "th", "tj", "tk", "tl", "tm", "tn", "to",
    "tr", "tt", "tv", "tw", "tz", "ua", "ug", "uk", "um", "us", "uy", "uz", "va", "vc", "ve", "vg",
    "vi", "vn", "vu", "wf", "ws", "ye", "yt", "za", "zm", "zw",
];

/// DS7: credential words. A field named after one is a legitimate breakage
/// location; a path that continues past it suggests a value being smuggled as
/// structure. Compared without regard to case.
const FORBIDDEN_WORDS: &[&str] = &[
    "bearer",
    "basic",
    "password",
    "passwd",
    "secret",
    "token",
    "cookie",
    "session_id",
    "authorization",
];

/// DS8: the one- and two-letter case words a mixed-case identifier may hold
/// (`modelId`, `resetsAt`, `pageUp`, `offsetX`, `timeoutMs`). Any other is the
/// short fragment a random mixed-case token splits into. Compared without
/// regard to case.
const SHORT_WORDS: &[&str] = &[
    "a", "i", "v", "x", "y", "z", "am", "an", "as", "at", "be", "by", "db", "do", "gb", "go", "id",
    "if", "in", "ip", "is", "it", "js", "kb", "mb", "me", "ms", "my", "no", "ns", "of", "ok", "on",
    "or", "os", "tb", "to", "ts", "ui", "up", "us", "we",
];

/// The longest run of consecutive bytes of `text` satisfying `pred`.
fn longest_run(text: &str, pred: impl Fn(u8) -> bool) -> usize {
    let mut best = 0;
    let mut current = 0;
    for byte in text.bytes() {
        if pred(byte) {
            current += 1;
            best = best.max(current);
        } else {
            current = 0;
        }
    }
    best
}

fn count(text: &str, pred: impl Fn(u8) -> bool) -> usize {
    text.bytes().filter(|byte| pred(*byte)).count()
}

/// Shannon entropy of `word`'s bytes, in bits per byte
/// (<https://en.wikipedia.org/wiki/Entropy_(information_theory)>). Mirrors
/// `ah_credentials::secret_patterns::shannon_entropy`, which this crate must
/// not depend on.
pub fn shannon_entropy(word: &str) -> f64 {
    if word.is_empty() {
        return 0.0;
    }
    let mut counts = [0usize; 256];
    for byte in word.bytes() {
        counts[usize::from(byte)] += 1;
    }
    let len = word.len() as f64;
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let p = *count as f64 / len;
            -p * p.log2()
        })
        .sum()
}

/// The separator words of `segment`: split at `_` and `-`, empty words
/// dropped.
pub fn separator_words(segment: &str) -> impl Iterator<Item = &str> {
    segment.split(['_', '-']).filter(|word| !word.is_empty())
}

/// The case words of one separator word (see the module documentation).
pub fn case_words(word: &str) -> Vec<&str> {
    let bytes = word.as_bytes();
    let mut words = Vec::new();
    let mut start = 0;
    for index in 1..bytes.len() {
        let previous = bytes[index - 1];
        let current = bytes[index];
        let next = bytes.get(index + 1).copied();
        let hump = (previous.is_ascii_lowercase() || previous.is_ascii_digit())
            && current.is_ascii_uppercase();
        let acronym_end = previous.is_ascii_uppercase()
            && current.is_ascii_uppercase()
            && next.is_some_and(|next| next.is_ascii_lowercase());
        // Every split point is before an ASCII byte, so it is a char boundary.
        if (hump || acronym_end) && word.is_char_boundary(index) {
            words.push(&word[start..index]);
            start = index;
        }
    }
    if start < word.len() {
        words.push(&word[start..]);
    }
    words
}

/// DS1 on one segment.
fn digit_run(segment: &str) -> bool {
    longest_run(segment, |b| b.is_ascii_digit()) >= DIGIT_RUN_MIN
        || count(segment, |b| b.is_ascii_digit()) >= SEGMENT_DIGITS_MIN
}

/// DS2 on one segment: a maximal hexadecimal run of 8 or more characters
/// holding both a digit and a letter. Case boundaries do not break a run.
fn hex_run(segment: &str) -> bool {
    segment.split(|c: char| !c.is_ascii_hexdigit()).any(|run| {
        run.len() >= HEX_RUN_MIN
            && run.bytes().any(|b| b.is_ascii_digit())
            && run.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

/// DS3 on one separator word.
fn mixed_word(word: &str) -> bool {
    let bytes = word.as_bytes();
    let long_mixed = bytes.len() >= MIXED_WORD_MIN
        && bytes.iter().any(u8::is_ascii_digit)
        && bytes.iter().any(u8::is_ascii_alphabetic);
    long_mixed || has_interior_digit_run(bytes)
}

/// Whether `bytes` holds a digit run with a letter directly before and after
/// it (`q3m`, `utf8Value`). A word's leading or trailing digits (`7d`, `v1`)
/// do not count.
fn has_interior_digit_run(bytes: &[u8]) -> bool {
    // State: whether the current digit run started right after a letter.
    let mut after_letter = false;
    let mut digits_after_letter = false;
    for byte in bytes {
        if byte.is_ascii_digit() {
            digits_after_letter = after_letter || digits_after_letter;
            after_letter = false;
        } else if byte.is_ascii_alphabetic() {
            if digits_after_letter {
                return true;
            }
            after_letter = true;
        } else {
            after_letter = false;
            digits_after_letter = false;
        }
    }
    false
}

/// DS4 on one case word.
fn long_or_high_entropy(word: &str) -> bool {
    word.len() > LONG_WORD_MAX
        || (word.len() >= ENTROPY_WORD_MIN && shannon_entropy(word) >= ENTROPY_BITS_MIN)
}

/// The number of maximal same-case letter runs in `word` (digits ignored).
fn case_runs(word: &str) -> usize {
    let mut runs = 0;
    let mut previous_upper: Option<bool> = None;
    for byte in word.bytes().filter(u8::is_ascii_alphabetic) {
        let upper = byte.is_ascii_uppercase();
        if previous_upper != Some(upper) {
            runs += 1;
            previous_upper = Some(upper);
        }
    }
    runs
}

/// DS8 on one separator word.
fn letter_noise_word(word: &str) -> bool {
    let letters = count(word, |b| b.is_ascii_alphabetic());
    let upper = count(word, |b| b.is_ascii_uppercase());
    let lower = letters - upper;
    if letters >= NOISE_LETTERS_MIN {
        // (a) A long all-capitals word: base32 and similar, never a member name.
        if lower == 0 {
            return true;
        }
        // (b) A capitals-heavy word whose case keeps changing.
        if upper * 3 >= letters && case_runs(word) >= 3 {
            return true;
        }
    }
    if upper > 0 && lower > 0 {
        return case_words(word).into_iter().any(|piece| {
            let alphabetic = piece.bytes().all(|b| b.is_ascii_alphabetic());
            // (c) A fragment no identifier uses, of the kind a random
            // mixed-case token splits into.
            let stray_fragment = piece.len() <= 2
                && alphabetic
                && !SHORT_WORDS.iter().any(|short| short.eq_ignore_ascii_case(piece));
            // (d) A run of five or more capitals inside a mixed-case word
            // (`speUIDYP`); acronyms in member names are shorter (`HTTP`, `URL`).
            let long_capitals = piece.len() > ACRONYM_MAX
                && alphabetic
                && piece.bytes().all(|b| b.is_ascii_uppercase());
            stray_fragment || long_capitals
        });
    }
    false
}

/// DS8 (e) on one segment: six or more letters of which fewer than 20 % are
/// vowels (`aeiouy`).
fn vowel_poor(segment: &str) -> bool {
    let letters = count(segment, |b| b.is_ascii_alphabetic());
    let vowels = count(segment, |b| {
        matches!(
            b.to_ascii_lowercase(),
            b'a' | b'e' | b'i' | b'o' | b'u' | b'y'
        )
    });
    letters >= NOISE_LETTERS_MIN && (vowels as f64) < VOWEL_SHARE_MIN * letters as f64
}

/// The first of DS5, DS1, DS2, DS3, DS4 and DS8 that `base` trips, where
/// `base` is one segment without its `[]` markers. The dynamic key `*` and
/// the empty base trip nothing.
pub fn scan_segment(base: &str) -> Option<Detector> {
    if base.is_empty() || base == DYNAMIC_KEY {
        return None;
    }
    if contains_secret(base) {
        return Some(Detector::SecretShape);
    }
    if digit_run(base) {
        return Some(Detector::DigitRun);
    }
    if hex_run(base) {
        return Some(Detector::HexRun);
    }
    if separator_words(base).any(mixed_word) {
        return Some(Detector::MixedWord);
    }
    if separator_words(base).flat_map(case_words).any(long_or_high_entropy) {
        return Some(Detector::LongOrHighEntropyWord);
    }
    if separator_words(base).any(letter_noise_word) || vowel_poor(base) {
        return Some(Detector::LetterNoise);
    }
    None
}

/// Whether `segment` spells a top-level domain.
fn is_top_level_domain(segment: &str) -> bool {
    TOP_LEVEL_DOMAINS.iter().any(|tld| tld.eq_ignore_ascii_case(segment))
}

/// The first detector `path` trips, checking in this order:
///
/// 1. DS5 on every segment, then on the whole path (a token split across
///    segments, such as a JWT's three parts);
/// 2. DS6 on every pair of consecutive segments;
/// 3. DS7 on every segment but the last;
/// 4. DS1-DS4 and DS8 on every segment ([`scan_segment`]);
/// 5. DS1 on the whole path (8 or more digits in total).
///
/// The order only decides which reason a refusal names; a path is refused if
/// any rule trips. Callers check the [grammar](crate::field_path::check_grammar)
/// first; on a path outside it the result is still defined.
pub fn scan_path(path: &str) -> Option<Detector> {
    let parts: Vec<(&str, bool)> = segments(path).collect();
    if parts.iter().any(|(base, _)| contains_secret(base)) || contains_secret(path) {
        return Some(Detector::SecretShape);
    }
    let host_like = parts.windows(2).any(|pair| {
        let ((label, label_is_array), (tld, tld_is_array)) = (pair[0], pair[1]);
        !label.is_empty()
            && label != DYNAMIC_KEY
            && !label_is_array
            && !tld_is_array
            && is_top_level_domain(tld)
    });
    if host_like {
        return Some(Detector::HostLike);
    }
    let forbidden = parts
        .iter()
        .rev()
        .skip(1)
        .any(|(base, _)| FORBIDDEN_WORDS.iter().any(|word| word.eq_ignore_ascii_case(base)));
    if forbidden {
        return Some(Detector::ForbiddenWord);
    }
    if let Some(detector) = parts.iter().find_map(|(base, _)| scan_segment(base)) {
        return Some(detector);
    }
    if count(path, |b| b.is_ascii_digit()) >= PATH_DIGITS_MIN {
        return Some(Detector::DigitRun);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_words_split_humps_and_acronyms() {
        assert_eq!(case_words("modelId"), ["model", "Id"]);
        assert_eq!(case_words("HTTPStatus"), ["HTTP", "Status"]);
        assert_eq!(case_words("remainingFraction"), ["remaining", "Fraction"]);
        assert_eq!(case_words("v4Address"), ["v4", "Address"]);
        assert_eq!(case_words("lower"), ["lower"]);
        assert_eq!(case_words(""), Vec::<&str>::new());
        assert_eq!(case_words("\u{e9}A"), ["\u{e9}A"]);
    }

    #[test]
    fn each_rule_trips_on_its_shape() {
        let cases: &[(&str, Detector)] = &[
            ("item_2026", Detector::DigitRun),
            ("ip_10_20_30_40", Detector::DigitRun),
            ("blob_deadbeef12", Detector::HexRun),
            ("user_ab12cd", Detector::MixedWord),
            ("q3m", Detector::MixedWord),
            ("utf8Value", Detector::MixedWord),
            (
                "abcdefghijklmnopqrstuvwxyz",
                Detector::LongOrHighEntropyWord,
            ),
            ("qwertyuiopasdfgh", Detector::LongOrHighEntropyWord),
            ("ABCDEFGH", Detector::LetterNoise),
            ("xQwErTy", Detector::LetterNoise),
            ("SvqdetaN", Detector::LetterNoise),
            ("speUIDYP", Detector::LetterNoise),
            ("bcdfghk", Detector::LetterNoise),
        ];
        for (segment, detector) in cases {
            assert_eq!(scan_segment(segment), Some(*detector), "{segment}");
        }
    }

    #[test]
    fn ordinary_member_names_pass() {
        for segment in [
            "five_hour",
            "utilization",
            "resets_at",
            "remainingFraction",
            "modelId",
            "resetsAt",
            "timeoutMs",
            "HTTPStatus",
            "getURL",
            "userID",
            "x",
            "7d_oi",
            "anthropic-ratelimit-unified-overage-surpassed-threshold",
            "thresholds",
            "*",
            "",
        ] {
            assert_eq!(scan_segment(segment), None, "{segment}");
        }
    }

    #[test]
    fn path_rules() {
        assert_eq!(scan_path("someone.example.com"), Some(Detector::HostLike));
        assert_eq!(scan_path("usage.IO"), Some(Detector::HostLike));
        // An array segment or a dynamic key is not a domain label.
        assert_eq!(scan_path("limits[].com"), None);
        assert_eq!(scan_path("*.com"), None);
        assert_eq!(scan_path("token.abc"), Some(Detector::ForbiddenWord));
        assert_eq!(scan_path("Session_ID.value"), Some(Detector::ForbiddenWord));
        assert_eq!(scan_path("credentials.token"), None);
        assert_eq!(scan_path("a12.b34.c56.d78"), Some(Detector::DigitRun));
        assert_eq!(scan_path("five_hour.utilization"), None);
    }

    #[test]
    fn entropy_matches_the_definition() {
        assert_eq!(shannon_entropy(""), 0.0);
        assert_eq!(shannon_entropy("aaaa"), 0.0);
        assert!((shannon_entropy("ab") - 1.0).abs() < 1e-12);
        assert!((shannon_entropy("abcd") - 2.0).abs() < 1e-12);
    }
}
