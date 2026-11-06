// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The department detectors: pure functions from text to byte spans.
//!
//! Each detector returns the spans of the values it recognises and nothing
//! else; it never allocates a copy of a matched value. Tokenization, overlap
//! resolution and rehydration live in the parent module and [`super::session`].
//!
//! # Precision and recall, stated per detector
//!
//! Shielding is **reversible** in a trusted session and the value never leaves
//! the machine in a `third_party_no_store` one, so the cost of a false
//! *positive* is a tokenized value the model cannot read (a degraded answer),
//! and the cost of a false *negative* is financial or personal data in a
//! provider log. Every detector therefore leans toward recall where a
//! checksum or a format makes a false positive rare, and toward precision
//! where the format alone would match ordinary numbers. The trade-off is
//! written next to each detector and exercised by its tests with both
//! positive and negative controls.
//!
//! All detectors operate on ASCII structure inside UTF-8 text. A non-ASCII
//! neighbour counts as a **boundary** (not as a word character), so a value
//! that follows a full-width colon or a CJK label is still found.

use std::ops::Range;

/// Whether byte `b` is an ASCII letter or digit.
fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// Whether `bytes[index]` exists and is an ASCII digit.
fn digit_at(bytes: &[u8], index: usize) -> bool {
    bytes.get(index).is_some_and(u8::is_ascii_digit)
}

/// Whether a number starting at `start` is glued to a preceding digit
/// (`1234`, `12-3456`, `1.234`): i.e. is the tail of a longer number.
fn glued_before(bytes: &[u8], start: usize) -> bool {
    if start == 0 {
        return false;
    }
    let prev = bytes[start - 1];
    if prev.is_ascii_digit() {
        return true;
    }
    // A separator that itself follows a digit joins this number to the one
    // before it (`123-45-6789-1`, `3.141592653`, `1,234567890`).
    matches!(prev, b'-' | b'.' | b',' | b'/') && start >= 2 && bytes[start - 2].is_ascii_digit()
}

/// Whether a number ending at `end` (exclusive) is glued to a following digit.
fn glued_after(bytes: &[u8], end: usize) -> bool {
    match bytes.get(end) {
        Some(b) if b.is_ascii_digit() => true,
        Some(b'-' | b'.' | b',' | b'/') => digit_at(bytes, end + 1),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// IBAN
// ---------------------------------------------------------------------------

/// The IBAN length registry: ISO 13616 country code and total length.
///
/// Source: the SWIFT IBAN registry
/// <https://www.swift.com/standards/data-standards/iban-international-bank-account-number>
/// (snapshot of the countries in force when this table was written). A country
/// that joins the registry later is a **false negative** until the table is
/// extended; a country not in the table is never matched, which is what keeps
/// an arbitrary `XX00…` identifier from being tokenized.
const IBAN_LENGTHS: &[(&[u8; 2], usize)] = &[
    (b"AD", 24),
    (b"AE", 23),
    (b"AL", 28),
    (b"AT", 20),
    (b"AZ", 28),
    (b"BA", 20),
    (b"BE", 16),
    (b"BG", 22),
    (b"BH", 22),
    (b"BI", 27),
    (b"BR", 29),
    (b"BY", 28),
    (b"CH", 21),
    (b"CR", 22),
    (b"CY", 28),
    (b"CZ", 24),
    (b"DE", 22),
    (b"DJ", 27),
    (b"DK", 18),
    (b"DO", 28),
    (b"EE", 20),
    (b"EG", 29),
    (b"ES", 24),
    (b"FI", 18),
    (b"FK", 18),
    (b"FO", 18),
    (b"FR", 27),
    (b"GB", 22),
    (b"GE", 22),
    (b"GI", 23),
    (b"GL", 18),
    (b"GR", 27),
    (b"GT", 28),
    (b"HR", 21),
    (b"HU", 28),
    (b"IE", 22),
    (b"IL", 23),
    (b"IQ", 23),
    (b"IS", 26),
    (b"IT", 27),
    (b"JO", 30),
    (b"KW", 30),
    (b"KZ", 20),
    (b"LB", 28),
    (b"LC", 32),
    (b"LI", 21),
    (b"LT", 20),
    (b"LU", 20),
    (b"LV", 21),
    (b"LY", 25),
    (b"MC", 27),
    (b"MD", 24),
    (b"ME", 22),
    (b"MK", 19),
    (b"MN", 20),
    (b"MR", 27),
    (b"MT", 31),
    (b"MU", 30),
    (b"NI", 28),
    (b"NL", 18),
    (b"NO", 15),
    (b"OM", 23),
    (b"PK", 24),
    (b"PL", 28),
    (b"PS", 29),
    (b"PT", 25),
    (b"QA", 29),
    (b"RO", 24),
    (b"RS", 22),
    (b"RU", 33),
    (b"SA", 24),
    (b"SC", 31),
    (b"SD", 18),
    (b"SE", 24),
    (b"SI", 19),
    (b"SK", 24),
    (b"SM", 27),
    (b"SO", 23),
    (b"ST", 25),
    (b"SV", 28),
    (b"TL", 23),
    (b"TN", 24),
    (b"TR", 26),
    (b"UA", 29),
    (b"VA", 22),
    (b"VG", 24),
    (b"XK", 20),
    (b"YE", 30),
];

/// The registered total length for a country code, case-insensitively.
fn iban_length(country: [u8; 2]) -> Option<usize> {
    let upper = [
        country[0].to_ascii_uppercase(),
        country[1].to_ascii_uppercase(),
    ];
    IBAN_LENGTHS.iter().find(|(code, _)| **code == upper).map(|(_, len)| *len)
}

/// The ISO 7064 MOD 97-10 check of an IBAN given without separators.
///
/// Move the first four characters to the end, map `A`..`Z` to `10`..`35`, and
/// the resulting integer must be `1` modulo 97. The remainder is folded one
/// digit at a time so no big integer is needed
/// (<https://en.wikipedia.org/wiki/International_Bank_Account_Number#Validating_the_IBAN>).
pub fn iban_checksum_is_valid(compact: &[u8]) -> bool {
    if compact.len() < 5 {
        return false;
    }
    // ISO 13616 reserves check digits 00, 01 and 99 (never issued), so an
    // IBAN carrying them is malformed even when the remainder happens to be 1.
    let check = &compact[2..4];
    if !check.iter().all(u8::is_ascii_digit) || !(2..=98).contains(&number(check)) {
        return false;
    }
    let mut remainder: u32 = 0;
    for &b in compact[4..].iter().chain(compact[..4].iter()) {
        let value = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'A'..=b'Z' => u32::from(b - b'A') + 10,
            b'a'..=b'z' => u32::from(b - b'a') + 10,
            _ => return false,
        };
        // A letter contributes two decimal digits, a digit one.
        remainder = if value >= 10 {
            (remainder * 100 + value) % 97
        } else {
            (remainder * 10 + value) % 97
        };
    }
    remainder == 1
}

/// Spans of valid IBANs, in electronic (`DE89370400440532013000`) or print
/// (`DE89 3704 0044 0532 0130 00`) form.
///
/// A candidate is accepted only when the country is in the registry, the
/// length equals the registered length, the check digits are digits and the
/// MOD 97-10 check passes. Mod-97 catches every single-character error and
/// almost every transposition, so a random identifier is matched with
/// probability about 1/97 *after* the structural filters, which is why no
/// context keyword is required.
///
/// Known false negatives: an IBAN split by anything but single spaces
/// (newlines, dashes, non-breaking spaces), and a country the table lacks.
pub fn find_ibans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let starts_candidate = bytes[i].is_ascii_alphabetic()
            && bytes[i + 1].is_ascii_alphabetic()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && (i == 0 || !is_alnum(bytes[i - 1]));
        if !starts_candidate {
            i += 1;
            continue;
        }
        let Some(expected) = iban_length([bytes[i], bytes[i + 1]]) else {
            i += 1;
            continue;
        };
        match iban_end_at(bytes, i, expected) {
            Some(end) => {
                spans.push(i..end);
                i = end;
            }
            None => i += 1,
        }
    }
    spans
}

/// The end of an IBAN of `expected` characters starting at `start`, if one is
/// there in electronic or print form and passes the checksum.
fn iban_end_at(bytes: &[u8], start: usize, expected: usize) -> Option<usize> {
    // Electronic form: one alphanumeric run of exactly the registered length.
    let mut end = start;
    while end < bytes.len() && is_alnum(bytes[end]) {
        end += 1;
    }
    if end - start == expected && iban_checksum_is_valid(&bytes[start..end]) {
        return Some(end);
    }
    // Print form: groups of four separated by single spaces, the last group
    // shorter when the length is not a multiple of four.
    let mut compact: Vec<u8> = Vec::with_capacity(expected);
    let mut pos = start;
    loop {
        let group_start = pos;
        while pos < bytes.len() && is_alnum(bytes[pos]) && pos - group_start < 4 {
            compact.push(bytes[pos]);
            pos += 1;
        }
        let group_len = pos - group_start;
        if group_len == 0 || compact.len() > expected {
            return None;
        }
        if compact.len() == expected {
            // The group must end here: a fifth alphanumeric would make this a
            // longer token, not an IBAN.
            if pos < bytes.len() && is_alnum(bytes[pos]) {
                return None;
            }
            return iban_checksum_is_valid(&compact).then_some(pos);
        }
        if group_len < 4 || bytes.get(pos) != Some(&b' ') {
            return None;
        }
        pos += 1;
    }
}

// ---------------------------------------------------------------------------
// US routing number (ABA RTN)
// ---------------------------------------------------------------------------

/// Whether nine ASCII digits form a valid ABA routing transit number.
///
/// The checksum is `3(d1+d4+d7) + 7(d2+d5+d8) + (d3+d6+d9) ≡ 0 (mod 10)`, and
/// the first two digits must lie in a Federal Reserve routing-symbol range
/// (`00`–`12`, `21`–`32`, `61`–`72`, `80`). Source:
/// <https://www.frbservices.org/resources/routing-number-policy.html>.
pub fn aba_routing_is_valid(digits: &[u8]) -> bool {
    if digits.len() != 9 || !digits.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let d: Vec<u32> = digits.iter().map(|b| u32::from(b - b'0')).collect();
    let prefix = d[0] * 10 + d[1];
    let in_range = matches!(prefix, 0..=12 | 21..=32 | 61..=72 | 80);
    let sum = 3 * (d[0] + d[3] + d[6]) + 7 * (d[1] + d[4] + d[7]) + (d[2] + d[5] + d[8]);
    in_range && sum.is_multiple_of(10)
}

/// Spans of nine-digit numbers that are valid ABA routing numbers.
///
/// Trade-off: a bare nine-digit number passes the range-and-checksum test with
/// probability about 4% (10% checksum x 38% range), so ordinary nine-digit
/// identifiers are occasionally tokenized. That is accepted: a routing number
/// next to an account number is the pair a payment fraud needs, and a
/// tokenized order id costs only a placeholder. A number glued to other digits
/// or to a decimal point is never matched.
pub fn find_routing_numbers(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    digit_runs(bytes)
        .filter(|run| run.len() == 9)
        .filter(|run| !glued_before(bytes, run.start) && !glued_after(bytes, run.end))
        .filter(|run| aba_routing_is_valid(&bytes[run.clone()]))
        .collect()
}

/// Maximal runs of ASCII digits.
fn digit_runs(bytes: &[u8]) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < bytes.len() && !bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        Some(start..i)
    })
}

// ---------------------------------------------------------------------------
// Taxpayer id: EIN / SSN / ITIN
// ---------------------------------------------------------------------------

/// Whether a three-digit area, two-digit group and four-digit serial form a
/// plausible SSN or ITIN.
///
/// SSA rules (<https://www.ssa.gov/employer/randomizationfaqs.html>): area
/// not `000` or `666`, group not `00`, serial not `0000`; areas `900`–`999`
/// are not SSNs but are issued as ITINs (IRS), whose group is `50`–`65`,
/// `70`–`88`, `90`–`92` or `94`–`99`.
pub fn ssn_parts_are_plausible(area: u32, group: u32, serial: u32) -> bool {
    if group == 0 || serial == 0 || area == 0 || area == 666 {
        return false;
    }
    if area >= 900 {
        return matches!(group, 50..=65 | 70..=88 | 90..=92 | 94..=99);
    }
    true
}

/// Whether a two-digit prefix is an IRS-assigned EIN campus prefix
/// (<https://www.irs.gov/businesses/small-businesses-self-employed/how-eins-are-assigned-and-valid-ein-prefixes>).
pub fn ein_prefix_is_valid(prefix: u32) -> bool {
    matches!(
        prefix,
        1..=6 | 10..=16 | 20..=27 | 30..=48 | 50..=68 | 71..=77 | 80..=88 | 90..=95 | 98 | 99
    )
}

fn number(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |acc, b| acc * 10 + u32::from(b - b'0'))
}

/// Words that, shortly before a bare nine-digit number, mark it as a taxpayer
/// id. Matched case-insensitively at word boundaries.
const TAX_ID_CONTEXT: &[&str] = &[
    "ein",
    "ssn",
    "itin",
    "tin",
    "tax id",
    "tax-id",
    "taxid",
    "taxpayer",
    "tax identification",
    "social security",
    "federal id",
    "fein",
];

/// How far back (bytes) a context word may sit from the number it qualifies.
const CONTEXT_WINDOW: usize = 40;

/// Whether one of `keywords` appears at a word boundary within
/// [`CONTEXT_WINDOW`] bytes before `pos`, on the same line.
fn context_before(text: &str, pos: usize, keywords: &[&str]) -> bool {
    let mut start = pos.saturating_sub(CONTEXT_WINDOW);
    while start < pos && !text.is_char_boundary(start) {
        start += 1;
    }
    let window = &text[start..pos];
    let window = window.rsplit(['\n', '\r']).next().unwrap_or(window).to_ascii_lowercase();
    let wb = window.as_bytes();
    keywords.iter().any(|keyword| {
        let k = keyword.as_bytes();
        wb.windows(k.len()).enumerate().any(|(at, w)| {
            w == k
                && (at == 0 || !is_alnum(wb[at - 1]))
                && wb.get(at + k.len()).is_none_or(|b| !is_alnum(*b))
        })
    })
}

/// Spans of EINs, SSNs and ITINs.
///
/// * Formatted SSN/ITIN `ddd-dd-dddd` (or space separated) that passes
///   [`ssn_parts_are_plausible`].
/// * Formatted EIN `dd-ddddddd` with a valid campus prefix.
/// * A **bare** nine-digit number only when a context word from
///   [`TAX_ID_CONTEXT`] precedes it, because nine digits alone are
///   indistinguishable from an order id, and the routing detector already
///   claims the checksum-valid ones.
///
/// Trade-off: a formatted `12-3456789` that is really a part number is
/// tokenized (format alone, no checksum exists for EIN/SSN); a bare unlabelled
/// SSN is missed. VAT and non-US tax ids are not covered.
pub fn find_tax_ids(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() || glued_before(bytes, i) {
            i += 1;
            continue;
        }
        // ddd-dd-dddd or ddd dd dddd
        if let Some(end) = formatted_ssn_end(bytes, i) {
            if !glued_after(bytes, end) {
                spans.push(i..end);
                i = end;
                continue;
            }
        }
        // dd-ddddddd
        if let Some(end) = formatted_ein_end(bytes, i) {
            if !glued_after(bytes, end) {
                spans.push(i..end);
                i = end;
                continue;
            }
        }
        // Bare nine digits with a context word.
        let mut end = i;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end - i == 9
            && !glued_after(bytes, end)
            && context_before(text, i, TAX_ID_CONTEXT)
            && bare_tax_id_is_plausible(&bytes[i..end])
        {
            spans.push(i..end);
        }
        i = end.max(i + 1);
    }
    spans
}

fn formatted_ssn_end(bytes: &[u8], start: usize) -> Option<usize> {
    let sep = *bytes.get(start + 3)?;
    if !matches!(sep, b'-' | b' ') || bytes.get(start + 6) != Some(&sep) {
        return None;
    }
    let digits_ok = (0..3).all(|k| digit_at(bytes, start + k))
        && (4..6).all(|k| digit_at(bytes, start + k))
        && (7..11).all(|k| digit_at(bytes, start + k));
    if !digits_ok {
        return None;
    }
    let area = number(&bytes[start..start + 3]);
    let group = number(&bytes[start + 4..start + 6]);
    let serial = number(&bytes[start + 7..start + 11]);
    ssn_parts_are_plausible(area, group, serial).then_some(start + 11)
}

fn formatted_ein_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start + 2) != Some(&b'-') {
        return None;
    }
    let digits_ok =
        (0..2).all(|k| digit_at(bytes, start + k)) && (3..10).all(|k| digit_at(bytes, start + k));
    if !digits_ok {
        return None;
    }
    ein_prefix_is_valid(number(&bytes[start..start + 2])).then_some(start + 10)
}

fn bare_tax_id_is_plausible(digits: &[u8]) -> bool {
    let ein = ein_prefix_is_valid(number(&digits[0..2]));
    let ssn = ssn_parts_are_plausible(
        number(&digits[0..3]),
        number(&digits[3..5]),
        number(&digits[5..9]),
    );
    // A run of one repeated digit is a placeholder, not an id.
    let all_same = digits.iter().all(|d| *d == digits[0]);
    (ein || ssn) && !all_same
}

// ---------------------------------------------------------------------------
// Stripe live secret keys
// ---------------------------------------------------------------------------

/// Live-mode Stripe secret credentials: `sk_live_…`, `rk_live_…` (restricted
/// keys) and `whsec_…` (webhook signing secrets).
///
/// Format: <https://docs.stripe.com/keys>. Publishable keys (`pk_live_`) are
/// public by design and test-mode keys (`sk_test_`) cannot move real money, so
/// neither is matched. A bare prefix such as the literal `sk_live_` in
/// documentation is not matched: the body must be at least 20 alphanumerics
/// (24 for `whsec_`), which is shorter than every key Stripe issues.
pub fn find_stripe_live_keys(text: &str) -> Vec<Range<usize>> {
    const PREFIXES: &[(&str, usize)] = &[("sk_live_", 20), ("rk_live_", 20), ("whsec_", 24)];
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let boundary_ok = i == 0 || !(is_alnum(bytes[i - 1]) || bytes[i - 1] == b'_');
        if boundary_ok {
            if let Some((prefix, min_body)) =
                PREFIXES.iter().find(|(p, _)| bytes[i..].starts_with(p.as_bytes()))
            {
                let body_start = i + prefix.len();
                let mut end = body_start;
                while end < bytes.len() && is_alnum(bytes[end]) {
                    end += 1;
                }
                if end - body_start >= *min_body {
                    spans.push(i..end);
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    spans
}

// ---------------------------------------------------------------------------
// CRM contact PII: email addresses and phone numbers
// ---------------------------------------------------------------------------

fn is_local_part_byte(b: u8) -> bool {
    is_alnum(b) || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-' | b'\'')
}

/// Spans of email addresses.
///
/// Practical subset of RFC 5322 addr-spec (<https://www.rfc-editor.org/rfc/rfc5322#section-3.4.1>):
/// an ASCII local part of letters, digits and `._%+-`, `@`, and a domain of at
/// least two dot-separated labels whose last label is alphabetic and 2 to 24
/// characters. Quoted local parts and internationalized (`EAI`) addresses are
/// not matched: a false negative accepted because matching them needs a
/// Unicode-aware grammar whose false-positive rate on prose is high.
pub fn find_emails(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (at, _) in bytes.iter().enumerate().filter(|(_, b)| **b == b'@') {
        if spans.last().is_some_and(|last| at < last.end) {
            continue;
        }
        let mut start = at;
        while start > 0 && is_local_part_byte(bytes[start - 1]) {
            start -= 1;
        }
        // A local part cannot start with a dot, so skip leading dots/hyphens
        // that belong to surrounding punctuation.
        while start < at && matches!(bytes[start], b'.' | b'-' | b'\'') {
            start += 1;
        }
        if start == at || bytes[at - 1] == b'.' {
            continue;
        }
        let mut end = at + 1;
        while end < bytes.len() && (is_alnum(bytes[end]) || matches!(bytes[end], b'.' | b'-')) {
            end += 1;
        }
        // Sentence punctuation after the domain is not part of it.
        while end > at + 1 && matches!(bytes[end - 1], b'.' | b'-') {
            end -= 1;
        }
        if domain_is_valid(&bytes[at + 1..end]) {
            spans.push(start..end);
        }
    }
    spans
}

fn domain_is_valid(domain: &[u8]) -> bool {
    let labels: Vec<&[u8]> = domain.split(|b| *b == b'.').collect();
    if labels.len() < 2 {
        return false;
    }
    let label_ok =
        |l: &&[u8]| !l.is_empty() && l.len() <= 63 && l[0] != b'-' && l[l.len() - 1] != b'-';
    if !labels.iter().all(label_ok) {
        return false;
    }
    let tld = labels[labels.len() - 1];
    (2..=24).contains(&tld.len()) && tld.iter().all(u8::is_ascii_alphabetic)
}

/// Spans of phone numbers.
///
/// Two shapes only, because a bare run of digits is an identifier far more
/// often than a phone number:
///
/// * international `+` followed by 8 to 15 digits (E.164,
///   <https://www.itu.int/rec/T-REC-E.164>) with optional single spaces,
///   hyphens, dots or parentheses between digit groups;
/// * North American `(ddd) ddd-dddd`, `ddd-ddd-dddd` and `ddd.ddd.dddd`
///   (NANP: area code and exchange start with 2-9), optionally prefixed `1`
///   or `+1`.
///
/// Known false negatives: a national number in any other country without a
/// `+`, and a bare ten-digit NANP number.
pub fn find_phone_numbers(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start_ok = i == 0 || !(is_alnum(bytes[i - 1]) || bytes[i - 1] == b'+');
        if start_ok {
            let found = match bytes[i] {
                b'+' => international_phone_end(bytes, i),
                b'(' | b'0'..=b'9' => nanp_phone_end(bytes, i),
                _ => None,
            };
            if let Some(end) = found {
                spans.push(i..end);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    spans
}

fn international_phone_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start + 1;
    let mut digits = 0;
    let mut last_digit_end = pos;
    while pos < bytes.len() {
        match bytes[pos] {
            b'0'..=b'9' => {
                digits += 1;
                pos += 1;
                last_digit_end = pos;
            }
            b' ' | b'-' | b'.' | b'(' | b')' if digit_after_separator(bytes, pos) => pos += 1,
            _ => break,
        }
        if digits > 15 {
            return None;
        }
    }
    // `+` then a digit 1-9 (no country code starts with 0).
    let first_ok = bytes.get(start + 1).is_some_and(|b| (b'1'..=b'9').contains(b));
    ((8..=15).contains(&digits) && first_ok && !glued_after(bytes, last_digit_end))
        .then_some(last_digit_end)
}

/// Whether the separator at `pos` is followed (possibly after one more
/// separator, as in `) `) by a digit, so a trailing separator is never
/// swallowed into the span.
fn digit_after_separator(bytes: &[u8], pos: usize) -> bool {
    match bytes.get(pos + 1) {
        Some(b) if b.is_ascii_digit() => true,
        Some(b' ' | b'-' | b'.' | b'(') => digit_at(bytes, pos + 2),
        _ => false,
    }
}

fn nanp_phone_end(bytes: &[u8], start: usize) -> Option<usize> {
    if glued_before(bytes, start) {
        return None;
    }
    let mut pos = start;
    // Optional country code `1` followed by a separator.
    if bytes[pos] == b'1' && matches!(bytes.get(pos + 1), Some(b'-' | b' ' | b'.')) {
        pos += 2;
    }
    let area_start = pos;
    let (area_end, paren) = if bytes.get(pos) == Some(&b'(') {
        pos += 1;
        let a = pos;
        if !(a..a + 3).all(|k| digit_at(bytes, k)) || bytes.get(a + 3) != Some(&b')') {
            return None;
        }
        (a + 3, true)
    } else {
        if !(pos..pos + 3).all(|k| digit_at(bytes, k)) {
            return None;
        }
        (pos + 3, false)
    };
    let area_digits_start = if paren { area_start + 1 } else { area_start };
    let area_first = bytes[area_digits_start];
    if !(b'2'..=b'9').contains(&area_first) {
        return None;
    }
    pos = area_end + usize::from(paren);
    // Separator between area code and exchange.
    let sep = *bytes.get(pos)?;
    let ok_sep = if paren {
        matches!(sep, b' ' | b'-' | b'.')
    } else {
        matches!(sep, b'-' | b'.')
    };
    if !ok_sep {
        return None;
    }
    pos += 1;
    if !(pos..pos + 3).all(|k| digit_at(bytes, k)) || !(b'2'..=b'9').contains(&bytes[pos]) {
        return None;
    }
    pos += 3;
    // The second separator must be a hyphen or dot, and for the unparenthesised
    // form must equal the first (so `415-555.0132` is not a phone number).
    let sep2 = *bytes.get(pos)?;
    if !matches!(sep2, b'-' | b'.') || (!paren && sep2 != sep) {
        return None;
    }
    pos += 1;
    if !(pos..pos + 4).all(|k| digit_at(bytes, k)) {
        return None;
    }
    let end = pos + 4;
    (!glued_after(bytes, end)).then_some(end)
}

// ---------------------------------------------------------------------------
// Contract signatory PII
// ---------------------------------------------------------------------------

/// Labels that, at the start of a line, introduce a signatory's name and need
/// no further evidence that the line is a signature block.
const SELF_SUFFICIENT_LABELS: &[&str] = &[
    "authorized signatory:",
    "authorised signatory:",
    "signatory:",
    "signed by:",
    "signer:",
    "by:",
    "/s/",
];

/// Labels that introduce a name only when a signature-block cue is within
/// [`BLOCK_RADIUS`] lines, because `Name:` alone is also a form field for a
/// company or a product.
const BLOCK_LABELS: &[&str] = &["print name:", "printed name:", "name:", "signature:"];

/// Lines that mark a signature block.
const BLOCK_CUES: &[&str] = &[
    "by:",
    "title:",
    "date:",
    "signature",
    "signed",
    "/s/",
    "in witness whereof",
    "signatory",
];

const BLOCK_RADIUS: usize = 6;

/// Corporate suffixes: a `Name:` line that ends in one is a company, not a
/// natural person.
const COMPANY_WORDS: &[&str] = &[
    "inc",
    "inc.",
    "llc",
    "l.l.c.",
    "ltd",
    "ltd.",
    "limited",
    "corp",
    "corp.",
    "corporation",
    "gmbh",
    "llp",
    "lp",
    "co",
    "co.",
    "company",
    "plc",
    "ag",
    "sa",
    "bv",
    "pty",
    "holdings",
    "group",
    "partners",
    "foundation",
    "university",
    "bank",
    "trust",
];

/// Lowercase particles allowed inside a personal name.
const NAME_PARTICLES: &[&str] = &[
    "van", "von", "de", "der", "den", "da", "di", "del", "la", "le", "bin", "ibn", "al", "el", "du",
];

/// Spans of counterparty signatory names in signature blocks.
///
/// Heuristic by nature: a personal name has no checksum. The detector requires
/// (1) a signature label at the start of a line, (2) for the weaker labels a
/// signature-block cue nearby, (3) a value of two to five name tokens
/// (capitalised or all-caps letters with `.`, `'`, `-`, or a lowercase
/// particle), and (4) no corporate suffix. Only the name is matched, not the
/// title, which is a job description and not personal data on its own.
///
/// Known false negatives: a signatory written on the same line as other text,
/// a single-token name, a lowercase name. Known false positives: a two-word
/// capitalised product label after `By:`. Structured tool output (DocuSign
/// `signerName`) is covered exactly by the key-aware JSON path in the session,
/// which does not depend on this heuristic.
pub fn find_signatory_names(text: &str) -> Vec<Range<usize>> {
    let lines: Vec<(usize, &str)> = {
        let mut offset = 0;
        text.split_inclusive('\n')
            .map(|line| {
                let at = offset;
                offset += line.len();
                (at, line)
            })
            .collect()
    };
    let lowered: Vec<String> = lines.iter().map(|(_, l)| l.to_ascii_lowercase()).collect();
    let mut spans = Vec::new();
    for (idx, (offset, line)) in lines.iter().enumerate() {
        let trimmed_start =
            line.len() - line.trim_start_matches([' ', '\t', '*', '_', '>', '|']).len();
        let body_lower = &lowered[idx][trimmed_start..];
        let label = SELF_SUFFICIENT_LABELS
            .iter()
            .find(|l| body_lower.starts_with(**l))
            .map(|l| l.len())
            .or_else(|| {
                let block = BLOCK_LABELS.iter().find(|l| body_lower.starts_with(**l))?;
                near_block_cue(&lowered, idx).then_some(block.len())
            })
            .or_else(|| {
                // `/s/` may follow other text on the line (`Signed: /s/ Jane`).
                body_lower.find("/s/").map(|at| at + 3)
            });
        let Some(label_len) = label else { continue };
        let value_start = trimmed_start + label_len;
        if let Some(range) = name_in_value(line, value_start) {
            spans.push(offset + range.start..offset + range.end);
        }
    }
    spans
}

fn near_block_cue(lowered: &[String], idx: usize) -> bool {
    let lo = idx.saturating_sub(BLOCK_RADIUS);
    let hi = (idx + BLOCK_RADIUS + 1).min(lowered.len());
    (lo..hi).filter(|k| *k != idx).any(|k| {
        let line = lowered[k].trim_start_matches([' ', '\t', '*', '_', '>', '|']);
        BLOCK_CUES.iter().any(|cue| line.starts_with(cue) || line.contains("/s/"))
    })
}

/// The name inside `line[from..]`, as a range relative to `line`.
fn name_in_value(line: &str, from: usize) -> Option<Range<usize>> {
    let rest = line.get(from..)?;
    // Skip spacing, underscores (signature lines) and a leading `/s/`.
    let mut skip = rest.len() - rest.trim_start_matches([' ', '\t', '_']).len();
    if rest[skip..].to_ascii_lowercase().starts_with("/s/") {
        skip += 3;
        skip += rest[skip..].len() - rest[skip..].trim_start_matches([' ', '\t', '_']).len();
    }
    let begin = from + skip;
    let value = line.get(begin..)?;
    // The name ends at the first delimiter that cannot be part of one.
    let end_rel = value.find([',', '(', '|', '\n', '\r', '\t', ';', '<']).unwrap_or(value.len());
    let candidate = &value[..end_rel];
    // Two or more spaces also separate columns.
    let candidate = candidate
        .split("  ")
        .next()
        .unwrap_or(candidate)
        .trim_end_matches([' ', '_', '/']);
    if candidate.is_empty() || !looks_like_person_name(candidate) {
        return None;
    }
    Some(begin..begin + candidate.len())
}

fn looks_like_person_name(candidate: &str) -> bool {
    let tokens: Vec<&str> = candidate.split(' ').filter(|t| !t.is_empty()).collect();
    if !(2..=5).contains(&tokens.len()) {
        return false;
    }
    if tokens.iter().any(|t| COMPANY_WORDS.contains(&t.to_ascii_lowercase().as_str())) {
        return false;
    }
    let mut capitalised = 0;
    for token in &tokens {
        if NAME_PARTICLES.contains(token) {
            continue;
        }
        let mut chars = token.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !first.is_alphabetic() || !first.is_uppercase() {
            return false;
        }
        if !chars.all(|c| c.is_alphabetic() || matches!(c, '.' | '\'' | '-' | '’')) {
            return false;
        }
        capitalised += 1;
    }
    capitalised >= 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::run_logged;

    /// Valid IBANs from the national examples in the SWIFT registry.
    const VALID_IBANS: &[&str] = &[
        "DE89370400440532013000",
        "GB82WEST12345698765432",
        "FR1420041010050500013M02606",
        "NL91ABNA0417164300",
        "ES9121000418450200051332",
        "IT60X0542811101000000123456",
        "CH9300762011623852957",
        "NO9386011117947",
    ];

    fn texts<'a>(text: &'a str, spans: &[Range<usize>]) -> Vec<&'a str> {
        spans.iter().map(|r| &text[r.clone()]).collect()
    }

    #[test]
    fn test_iban_accepts_registry_examples_in_both_forms() {
        run_logged("test_iban_accepts_registry_examples_in_both_forms", |_| {
            for iban in VALID_IBANS {
                let text = format!("Wire to {iban}.");
                assert_eq!(
                    texts(&text, &find_ibans(&text)),
                    vec![*iban],
                    "electronic {iban}"
                );
                // Print form: groups of four.
                let printed: Vec<String> = iban
                    .as_bytes()
                    .chunks(4)
                    .map(|c| String::from_utf8_lossy(c).into_owned())
                    .collect();
                let printed = printed.join(" ");
                let text = format!("IBAN: {printed} (EUR)");
                assert_eq!(
                    texts(&text, &find_ibans(&text)),
                    vec![printed.as_str()],
                    "print {iban}"
                );
            }
        });
    }

    #[test]
    fn test_iban_rejects_bad_checksum_length_country_and_glued_tokens() {
        run_logged(
            "test_iban_rejects_bad_checksum_length_country_and_glued_tokens",
            |_| {
                for bad in [
                    "DE89370400440532013001",     // check digits wrong
                    "DE8937040044053201300",      // one short
                    "DE893704004405320130000",    // one long
                    "XX89370400440532013000",     // not a registry country
                    "DE00370400440532013000",     // 00 is never a valid check
                    "xDE89370400440532013000",    // glued to a letter
                    "DE89370400440532013000x",    // glued after
                    "DE89 3704 0044 0532 0130 0", // print form, one short
                ] {
                    let text = format!("ref {bad} end");
                    assert!(find_ibans(&text).is_empty(), "{bad} must not match");
                }
            },
        );
    }

    #[test]
    fn test_iban_checksum_matches_the_published_algorithm() {
        run_logged("test_iban_checksum_matches_the_published_algorithm", |_| {
            // Every single-digit substitution of a valid IBAN must fail mod-97
            // (it detects all single-character errors).
            let valid = b"DE89370400440532013000";
            assert!(iban_checksum_is_valid(valid));
            for pos in 4..valid.len() {
                for digit in b'0'..=b'9' {
                    if digit == valid[pos] {
                        continue;
                    }
                    let mut tampered = valid.to_vec();
                    tampered[pos] = digit;
                    assert!(
                        !iban_checksum_is_valid(&tampered),
                        "pos {pos} digit {}",
                        digit as char
                    );
                }
            }
            // Lowercase is the same IBAN.
            assert!(iban_checksum_is_valid(b"de89370400440532013000"));
        });
    }

    #[test]
    fn test_routing_number_checksum_and_range() {
        run_logged("test_routing_number_checksum_and_range", |_| {
            for good in ["021000021", "121000248", "011401533", "322271627"] {
                let text = format!("ABA {good} acct");
                assert_eq!(
                    texts(&text, &find_routing_numbers(&text)),
                    vec![good],
                    "{good}"
                );
            }
            // Checksum off by one, out-of-range prefix with a valid checksum.
            assert!(find_routing_numbers("021000022").is_empty());
            assert!(
                !aba_routing_is_valid(b"991000009"),
                "prefix 99 is not a Fed range"
            );
            // Glued to other digits / decimals / longer numbers.
            assert!(find_routing_numbers("1021000021").is_empty());
            assert!(find_routing_numbers("021000021.50").is_empty());
            assert!(find_routing_numbers("12-021000021").is_empty());
        });
    }

    #[test]
    fn test_tax_id_formats_context_and_negative_controls() {
        run_logged("test_tax_id_formats_context_and_negative_controls", |_| {
            let text = "EIN 12-3456789 and SSN 123-45-6789.";
            assert_eq!(
                texts(text, &find_tax_ids(text)),
                vec!["12-3456789", "123-45-6789"]
            );
            let spaced = "ssn 123 45 6789";
            assert_eq!(texts(spaced, &find_tax_ids(spaced)), vec!["123 45 6789"]);
            // Bare nine digits need a context word.
            let bare = "Taxpayer ID: 123456789 on file";
            assert_eq!(texts(bare, &find_tax_ids(bare)), vec!["123456789"]);
            assert!(find_tax_ids("order 123456789 shipped").is_empty());
            // Invalid SSN structure and EIN prefixes.
            for bad in [
                "000-12-3456",
                "666-12-3456",
                "123-00-6789",
                "123-45-0000",
                "07-1234567",
                "89-1234567",
            ] {
                assert!(find_tax_ids(bad).is_empty(), "{bad} must not match");
            }
            // Glued to a longer number.
            assert!(find_tax_ids("123-45-67890").is_empty());
            assert!(find_tax_ids("9123-45-6789").is_empty());
            // An ITIN is a taxpayer id.
            let itin = "ITIN 912-70-1234";
            assert_eq!(texts(itin, &find_tax_ids(itin)), vec!["912-70-1234"]);
            // A repeated-digit run is a placeholder.
            assert!(find_tax_ids("EIN 111111111").is_empty());
        });
    }

    #[test]
    fn test_stripe_live_keys_only() {
        run_logged("test_stripe_live_keys_only", |_| {
            // Assembled at run time so no source scanner reads these as keys.
            let sk = format!("sk_{}_{}", "live", "ABCDEFGHIJKLMNOPQRSTUVWX1234");
            let rk = format!("rk_{}_{}", "live", "ABCDEFGHIJKLMNOPQRSTUVWX1234");
            let wh = format!("whsec_{}", "ABCDEFGHIJKLMNOPQRSTUVWX12345678");
            let text = format!("keys {sk} {rk} {wh}");
            assert_eq!(
                texts(&text, &find_stripe_live_keys(&text)),
                vec![sk.as_str(), rk.as_str(), wh.as_str()]
            );
            // Test-mode, publishable, bare prefix and short bodies are not live secrets.
            for not in [
                format!("sk_{}_{}", "test", "ABCDEFGHIJKLMNOPQRSTUVWX1234"),
                format!("pk_{}_{}", "live", "ABCDEFGHIJKLMNOPQRSTUVWX1234"),
                "sk_live_".to_string(),
                format!("sk_{}_{}", "live", "SHORT"),
                format!("xsk_{}_{}", "live", "ABCDEFGHIJKLMNOPQRSTUVWX1234"),
            ] {
                assert!(find_stripe_live_keys(&not).is_empty(), "{not}");
            }
        });
    }

    #[test]
    fn test_email_detection() {
        run_logged("test_email_detection", |_| {
            let text = "Contact jane.doe+crm@acme-corp.example.com, or bob_o'neil@x.io. Not: a@b, @x.com, user@-bad.com, a@b.c";
            assert_eq!(
                texts(text, &find_emails(text)),
                vec!["jane.doe+crm@acme-corp.example.com", "bob_o'neil@x.io"]
            );
        });
    }

    #[test]
    fn test_phone_detection() {
        run_logged("test_phone_detection", |_| {
            let text = "Call +1 (415) 555-0132 or (415) 555-0132 or 415-555-0132 or 1-415-555-0132 or +44 20 7946 0958.";
            let got = texts(text, &find_phone_numbers(text));
            assert_eq!(
                got,
                vec![
                    "+1 (415) 555-0132",
                    "(415) 555-0132",
                    "415-555-0132",
                    "1-415-555-0132",
                    "+44 20 7946 0958"
                ]
            );
            // Not phones: bare digit runs, mixed separators, short, glued.
            for not in [
                "4155550132",
                "415-555.0132",
                "+12 345",
                "ref 1234-5678-9012",
                "(015) 555-0132",
                "415-155-0132",
            ] {
                assert!(find_phone_numbers(not).is_empty(), "{not}");
            }
        });
    }

    #[test]
    fn test_signatory_blocks() {
        run_logged("test_signatory_blocks", |_| {
            let text = "IN WITNESS WHEREOF\n\nBy: /s/ Jane Q. Doe\nName: Jane Q. Doe\nTitle: Chief Executive Officer\nDate: 2026-01-02\n";
            let got = texts(text, &find_signatory_names(text));
            assert_eq!(got, vec!["Jane Q. Doe", "Jane Q. Doe"]);
            // A company on a Name: line, or a Name: line with no block, is not a person.
            let company = "Name: Acme Holdings Inc\nTitle: Vendor\n";
            assert!(find_signatory_names(company).is_empty());
            let form = "Name: Jane Doe\nFavourite colour: blue\n";
            assert!(
                find_signatory_names(form).is_empty(),
                "no signature cue nearby"
            );
            // Particles and all-caps names; title after a comma is not part of the name.
            let text = "Authorized Signatory: Ludwig van Beethoven, Chief Composer\nSigned by: MARIA GARCIA LOPEZ\n";
            assert_eq!(
                texts(text, &find_signatory_names(text)),
                vec!["Ludwig van Beethoven", "MARIA GARCIA LOPEZ"]
            );
            // Single tokens and lowercase are not names.
            assert!(find_signatory_names("By: pending\nBy: Madonna\n").is_empty());
        });
    }
}
