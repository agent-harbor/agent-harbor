// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **response check** of the SaaS connector egress broker
//! (`specs/Department-SaaS-Connectors.md` § Destination lock, rule 6).
//!
//! # Why the answer is checked at all
//!
//! The relay substitutes a secret only into the one header its credential
//! authenticates with (rule 3), and that header necessarily reaches the API. An
//! API may reflect a request header back: an error page that quotes the
//! `Authorization` it rejected, a debug header that names it. The broker hands
//! the API's answer to its client, which is the sandbox the secret is kept from,
//! so without a check the secret would come back in clear.
//!
//! [`EchoGuard`] holds the secrets one request was given, in every form the
//! check searches, and [`EchoGuard::check_headers`] and
//! [`EchoGuard::check_body`] report whether an answer carries one. The broker
//! refuses such an answer whole rather than redacting it (the spec rule says
//! why); this module only decides, it never edits a byte.
//!
//! # The forms searched, and why these
//!
//! - **The secret itself.** The common case: an error body or a header that
//!   echoes the header value verbatim.
//! - **Base64** (RFC 4648 §4, <https://www.rfc-editor.org/rfc/rfc4648#section-4>)
//!   **and base64url** (§5): the encodings an API uses to carry opaque bytes in
//!   JSON or a header (an echoed `Basic` credential, a base64 debug dump of the
//!   request). The secret usually sits *inside* the encoded text, after
//!   `Bearer ` or a JSON prefix, so the base64 of the secret alone would not
//!   match: base64 encodes 3-byte groups, and which group boundary the secret
//!   starts on shifts every character. So for each of the three alignments the
//!   guard keeps the characters that encode only whole groups of the secret's
//!   own bytes, which appear verbatim in any base64 text the secret is part of,
//!   whatever precedes it. Padding is never part of a needle, so padded and
//!   unpadded encoders match alike.
//! - **Hex**, lower and upper case: the form of a byte dump.
//! - **Percent-escapes** (RFC 3986 §2.1) **and JSON escapes** (`\uXXXX` and
//!   `\/`, RFC 8259 §7): the forms of a secret quoted into a URL or a JSON
//!   string by an encoder that escapes more than it must. These are not needles
//!   but a decoded **view** of the answer: an encoder may escape any subset of
//!   the bytes, so the guard decodes the answer once and searches every needle
//!   in the result too. That also finds a percent-escaped base64 form (`+`,
//!   `/` and `=` are what a URL encoder escapes).
//!
//! Not searched, and so not caught: a secret the API transformed some other way
//! (hashed, encrypted, line-wrapped base64, base32, another alphabet, a partial
//! copy). The check is defence in depth behind rule 3, and the spec says so.
//!
//! # Limits
//!
//! An encoded needle shorter than [`MIN_ENCODED_NEEDLE_LEN`] characters is not
//! kept: eight base64 or hex characters are the shortest that ordinary text does
//! not contain by accident often enough to refuse good answers. Only a secret
//! shorter than 8 bytes has such a form. The secret itself is always searched,
//! whatever its length: refusing an answer is the safe failure.
//!
//! # Whole answers, not chunks
//!
//! The guard is given an answer's assembled body, never one chunk of it: a
//! secret split across two chunks of a chunked body, or two reads of one, is in
//! neither of them. The broker reads the body to its end before it writes
//! anything to its client, so it has the whole body to give.

use std::fmt;

use zeroize::Zeroizing;

/// The shortest encoded form the guard searches for. Shorter forms of a short
/// secret are skipped (the module docs say why); the raw secret never is.
pub const MIN_ENCODED_NEEDLE_LEN: usize = 8;

/// The standard base64 alphabet (RFC 4648 §4, Table 1).
const BASE64_STANDARD: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// The URL- and filename-safe base64 alphabet (RFC 4648 §5, Table 2).
const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Which form of a secret an answer was found to carry. Names a form, never
/// the secret, so it may be logged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EchoEncoding {
    /// The secret's own bytes.
    Raw,
    /// Standard base64, at some alignment.
    Base64,
    /// URL-safe base64, at some alignment.
    Base64Url,
    /// Hex, lower case.
    HexLower,
    /// Hex, upper case.
    HexUpper,
}

impl EchoEncoding {
    /// The stable name, for a log line.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Base64 => "base64",
            Self::Base64Url => "base64url",
            Self::HexLower => "hex",
            Self::HexUpper => "hex_upper",
        }
    }
}

/// Where in an answer a secret was found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EchoLocation {
    /// A response header's name or value.
    Header,
    /// The response body.
    Body,
}

impl EchoLocation {
    /// The stable name, for a log line.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Header => "header",
            Self::Body => "body",
        }
    }
}

/// A secret found in an answer: where, in which form, and whether only the
/// decoded view (percent- or JSON-escapes undone) held it. Carries no secret.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EchoFound {
    /// Header or body.
    pub location: EchoLocation,
    /// The form that matched.
    pub encoding: EchoEncoding,
    /// The match was in the escape-decoded view of the text, not the text.
    pub escaped: bool,
}

impl fmt::Display for EchoFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the upstream answer's {} carries a substituted secret ({}{})",
            self.location.id(),
            self.encoding.id(),
            if self.escaped { ", escaped" } else { "" }
        )
    }
}

/// One form of one secret.
struct Needle {
    bytes: Zeroizing<Vec<u8>>,
    encoding: EchoEncoding,
}

/// The secrets one request was given, in every form the response check
/// searches for.
///
/// Built by the relay as it lends each secret, so it holds exactly what went
/// upstream. Every needle is zeroized on drop; `Debug` prints a count only.
#[derive(Default)]
pub struct EchoGuard {
    needles: Vec<Needle>,
}

impl fmt::Debug for EchoGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EchoGuard").field("needles", &self.needles.len()).finish()
    }
}

impl EchoGuard {
    /// A guard holding no secret: every answer passes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no secret was added (the request carried no placeholder).
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Add `secret` in every form the check searches for. Adding the same
    /// secret twice is harmless.
    pub fn add_secret(&mut self, secret: &[u8]) {
        if secret.is_empty() {
            return;
        }
        let mut push = |bytes: Vec<u8>, encoding: EchoEncoding| {
            let bytes = Zeroizing::new(bytes);
            if self.needles.iter().any(|needle| needle.bytes.as_slice() == bytes.as_slice()) {
                return;
            }
            self.needles.push(Needle { bytes, encoding });
        };
        push(secret.to_vec(), EchoEncoding::Raw);
        for (alphabet, encoding) in [
            (BASE64_STANDARD, EchoEncoding::Base64),
            (BASE64_URL, EchoEncoding::Base64Url),
        ] {
            for interior in base64_interiors(secret, alphabet) {
                push(interior, encoding);
            }
        }
        if secret.len() * 2 >= MIN_ENCODED_NEEDLE_LEN {
            push(hex(secret, b"0123456789abcdef"), EchoEncoding::HexLower);
            push(hex(secret, b"0123456789ABCDEF"), EchoEncoding::HexUpper);
        }
    }

    /// Check every header of an answer, name and value, as raw bytes.
    pub fn check_headers<'a>(
        &self,
        headers: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
    ) -> Result<(), EchoFound> {
        if self.is_empty() {
            return Ok(());
        }
        for (name, value) in headers {
            for text in [name, value] {
                self.check(text, EchoLocation::Header)?;
            }
        }
        Ok(())
    }

    /// Check an answer's whole, assembled body. Never call this per chunk: a
    /// secret split across chunks is in none of them (module docs).
    pub fn check_body(&self, body: &[u8]) -> Result<(), EchoFound> {
        self.check(body, EchoLocation::Body)
    }

    fn check(&self, text: &[u8], location: EchoLocation) -> Result<(), EchoFound> {
        if self.is_empty() {
            return Ok(());
        }
        if let Some(encoding) = self.search(text) {
            return Err(EchoFound {
                location,
                encoding,
                escaped: false,
            });
        }
        // The escape-decoded view, only when the text has an escape to decode.
        if text.iter().any(|&byte| matches!(byte, b'%' | b'\\')) {
            let decoded = unescape(text);
            if let Some(encoding) = self.search(&decoded) {
                return Err(EchoFound {
                    location,
                    encoding,
                    escaped: true,
                });
            }
        }
        Ok(())
    }

    fn search(&self, text: &[u8]) -> Option<EchoEncoding> {
        self.needles
            .iter()
            .find(|needle| contains(text, &needle.bytes))
            .map(|needle| needle.encoding)
    }
}

/// Whether `needle` occurs in `haystack`. Scans for the first byte and
/// compares from there, which keeps a large body that does not contain the
/// needle's first byte often to roughly one pass per needle.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return false;
    };
    if haystack.len() < needle.len() {
        return false;
    }
    let last_start = haystack.len() - needle.len();
    let mut from = 0;
    while from <= last_start {
        match haystack[from..=last_start].iter().position(|&byte| byte == first) {
            None => return false,
            Some(offset) => {
                let at = from + offset;
                if &haystack[at + 1..at + needle.len()] == rest {
                    return true;
                }
                from = at + 1;
            }
        }
    }
    false
}

/// The characters of `secret`'s base64 that every base64 text containing
/// `secret` carries verbatim, one needle per alignment.
///
/// Inside a longer encoded text the secret starts 0, 1 or 2 bytes before a
/// group boundary. For a start `a` bytes into the secret, the groups
/// `secret[a..a+3]`, `secret[a+3..a+6]`, … are encoded from the secret's bytes
/// alone, so their characters do not depend on what precedes or follows.
fn base64_interiors(secret: &[u8], alphabet: &[u8; 64]) -> Vec<Vec<u8>> {
    let mut interiors = Vec::with_capacity(3);
    for skip in 0..3 {
        let Some(rest) = secret.get(skip..) else {
            continue;
        };
        let whole = rest.len() / 3 * 3;
        if whole / 3 * 4 < MIN_ENCODED_NEEDLE_LEN {
            continue;
        }
        let mut out = Vec::with_capacity(whole / 3 * 4);
        for group in rest[..whole].chunks_exact(3) {
            let triple =
                (u32::from(group[0]) << 16) | (u32::from(group[1]) << 8) | u32::from(group[2]);
            for shift in [18, 12, 6, 0] {
                out.push(alphabet[((triple >> shift) & 0x3f) as usize]);
            }
        }
        interiors.push(out);
    }
    interiors
}

/// `bytes` as hex digits from `digits` (lower or upper case).
fn hex(bytes: &[u8], digits: &[u8; 16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(digits[usize::from(byte >> 4)]);
        out.push(digits[usize::from(byte & 0x0f)]);
    }
    out
}

/// `text` with percent-escapes (`%XX`, RFC 3986 §2.1) and the JSON escapes
/// `\uXXXX` (for a code point below 0x80) and `\/` (RFC 8259 §7) decoded,
/// once. Anything else, a malformed escape included, is copied unchanged.
///
/// One pass, not repeated until nothing changes: a doubly escaped secret is
/// not what an echoing API produces, and decoding to a fixed point would let
/// a crafted body cost quadratic time.
fn unescape(text: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(text.len()));
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'%' => {
                if let Some(byte) = text.get(i + 1..i + 3).and_then(hex_value) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
            b'\\' => match text.get(i + 1) {
                Some(b'/') => {
                    out.push(b'/');
                    i += 2;
                    continue;
                }
                Some(b'u') => {
                    let high = text.get(i + 2..i + 4).and_then(hex_value);
                    let low = text.get(i + 4..i + 6).and_then(hex_value);
                    if let (Some(0), Some(byte @ 0..=0x7f)) = (high, low) {
                        out.push(byte);
                        i += 6;
                        continue;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        out.push(text[i]);
        i += 1;
    }
    out
}

/// The byte two hex digits spell, either case.
fn hex_value(digits: &[u8]) -> Option<u8> {
    let digit = |d: u8| (d as char).to_digit(16);
    match digits {
        [high, low] => Some((digit(*high)? * 16 + digit(*low)?) as u8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    //! The guard is calibrated against texts whose answer is known: each
    //! encoding is produced here by an independent, straightforward encoder
    //! (full base64 of a whole prefixed text, not the guard's interiors), so a
    //! guard that computed its needles wrongly would not find them.

    use super::*;

    const SECRET: &str = "sk_live_ECHO001_0123456789abcdefXYZ+/=";

    fn guard() -> EchoGuard {
        let mut guard = EchoGuard::new();
        guard.add_secret(SECRET.as_bytes());
        guard
    }

    /// Plain RFC 4648 base64 of a whole text, with padding.
    fn base64_of(text: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
        let mut out = String::new();
        for group in text.chunks(3) {
            let b = [
                group[0],
                *group.get(1).unwrap_or(&0),
                *group.get(2).unwrap_or(&0),
            ];
            let triple = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            let chars = group.len() + 1;
            for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                if index < chars {
                    out.push(alphabet[((triple >> shift) & 0x3f) as usize] as char);
                } else if pad {
                    out.push('=');
                }
            }
        }
        out
    }

    /// Every form the spec names is found in a body and in a header,
    /// with the secret at each of the three base64 alignments inside a longer
    /// encoded text, and a text without the secret passes.
    #[test]
    fn the_echo_guard_finds_every_encoding_at_every_alignment() {
        let guard = guard();
        let mut forms: Vec<(String, String)> = vec![
            ("raw".into(), format!("{{\"error\":\"bad key {SECRET}\"}}")),
            (
                "hex".into(),
                SECRET.bytes().map(|b| format!("{b:02x}")).collect(),
            ),
            (
                "hex upper".into(),
                SECRET.bytes().map(|b| format!("{b:02X}")).collect(),
            ),
            (
                "percent, every byte".into(),
                SECRET.bytes().map(|b| format!("%{b:02X}")).collect(),
            ),
            (
                "percent, only the reserved bytes, lower case".into(),
                SECRET.replace('+', "%2b").replace('/', "%2f").replace('=', "%3d"),
            ),
            (
                "json unicode escapes".into(),
                SECRET.bytes().map(|b| format!("\\u{b:04x}")).collect(),
            ),
            ("json solidus escape".into(), SECRET.replace('/', "\\/")),
        ];
        // The secret after prefixes of 0..=5 bytes covers every alignment twice.
        for prefix in ["", "B", "Be", "Bea", "Bear", "Bearer "] {
            let text = format!("{prefix}{SECRET} trailing");
            for (name, alphabet, pad) in [
                ("base64", BASE64_STANDARD, true),
                ("base64 unpadded", BASE64_STANDARD, false),
                ("base64url", BASE64_URL, false),
            ] {
                let encoded = base64_of(text.as_bytes(), alphabet, pad);
                forms.push((format!("{name} after {prefix:?}"), encoded.clone()));
                // Base64 is what a URL encoder escapes: `+`, `/` and `=`.
                let escaped = encoded.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D");
                forms.push((format!("percent-escaped {name} after {prefix:?}"), escaped));
            }
        }
        for (name, text) in &forms {
            let found = guard
                .check_body(text.as_bytes())
                .err()
                .unwrap_or_else(|| panic!("{name}: the body must be caught"));
            assert_eq!(found.location, EchoLocation::Body, "{name}");
            let header_found = guard
                .check_headers([(b"x-debug".as_slice(), text.as_bytes())])
                .err()
                .unwrap_or_else(|| panic!("{name}: the header must be caught"));
            assert_eq!(header_found.location, EchoLocation::Header, "{name}");
            assert!(!found.to_string().contains(SECRET), "{name}");
        }
        // A header NAME carrying it is caught too.
        assert!(guard.check_headers([(SECRET.as_bytes(), b"v".as_slice())]).is_err());

        // The controls: ordinary answers, and near misses, pass.
        let near = &SECRET[..SECRET.len() - 1];
        for text in [
            "{\"ok\":true}".to_string(),
            format!("{{\"error\":\"bad key {near}\"}}"),
            "%%%\\u00zz\\".to_string(),
            String::new(),
        ] {
            guard
                .check_body(text.as_bytes())
                .unwrap_or_else(|found| panic!("{text:?}: {found}"));
            guard
                .check_headers([(b"x".as_slice(), text.as_bytes())])
                .unwrap_or_else(|found| panic!("{text:?}: {found}"));
        }
        // And the guard renders no secret.
        let rendered = format!("{guard:?}");
        assert!(
            !rendered.contains(SECRET) && rendered.contains("needles"),
            "{rendered}"
        );
    }

    /// Which form matched is reported, so a log line can name it, and the
    /// decoded view is reported as such.
    #[test]
    fn the_echo_guard_names_the_form_it_found() {
        let guard = guard();
        let cases: [(String, EchoEncoding, bool); 5] = [
            (SECRET.to_string(), EchoEncoding::Raw, false),
            (
                base64_of(SECRET.as_bytes(), BASE64_STANDARD, true),
                EchoEncoding::Base64,
                false,
            ),
            (
                SECRET.bytes().map(|b| format!("{b:02x}")).collect(),
                EchoEncoding::HexLower,
                false,
            ),
            (
                SECRET.bytes().map(|b| format!("{b:02X}")).collect(),
                EchoEncoding::HexUpper,
                false,
            ),
            (
                SECRET.bytes().map(|b| format!("%{b:02x}")).collect(),
                EchoEncoding::Raw,
                true,
            ),
        ];
        for (text, encoding, escaped) in cases {
            let found = guard.check_body(text.as_bytes()).expect_err(&text);
            assert_eq!(
                (found.encoding, found.escaped),
                (encoding, escaped),
                "{text}"
            );
        }
        // A secret whose base64 needs the URL alphabet: `\xfb\xff\xbf`
        // encodes to `+/+/` in the standard one and `-_-_` in the URL one, so
        // only a base64url needle can find it.
        let mut url_guard = EchoGuard::new();
        let binary = b"\xfb\xff\xbf\xfb\xff\xbf\xfb\xff\xbf\xfb\xff\xbf";
        url_guard.add_secret(binary);
        let found = url_guard
            .check_body(base64_of(binary, BASE64_URL, false).as_bytes())
            .expect_err("the url-safe form");
        assert_eq!(found.encoding, EchoEncoding::Base64Url);
    }

    /// The guard of a request that carried no placeholder passes everything,
    /// and a short secret keeps its raw form but no encoded form shorter than
    /// [`MIN_ENCODED_NEEDLE_LEN`], so ordinary text does not trip it.
    #[test]
    fn an_empty_guard_passes_and_short_encodings_are_not_searched() {
        let empty = EchoGuard::new();
        assert!(empty.is_empty());
        empty.check_body(SECRET.as_bytes()).expect("no secret, nothing to find");
        empty.check_headers([(b"a".as_slice(), SECRET.as_bytes())]).expect("nothing");

        let mut short = EchoGuard::new();
        short.add_secret(b"abc");
        assert!(
            short.check_body(b"xxabcxx").is_err(),
            "the raw form is always searched"
        );
        // "abc" is "YWJj" in base64 and "616263" in hex: both shorter than the
        // minimum, so a text holding only them passes.
        short.check_body(b"YWJj 616263").expect("short encodings are not needles");
        for needle in &short.needles {
            assert!(
                needle.encoding == EchoEncoding::Raw
                    || needle.bytes.len() >= MIN_ENCODED_NEEDLE_LEN
            );
        }
        // An empty secret adds nothing.
        let mut nothing = EchoGuard::new();
        nothing.add_secret(b"");
        assert!(nothing.is_empty());
    }

    /// The search helpers, at their edges.
    #[test]
    fn the_search_helpers_handle_their_edges() {
        assert!(contains(b"abc", b"abc"));
        assert!(contains(b"xxabc", b"abc"));
        assert!(contains(b"abcxx", b"abc"));
        assert!(contains(b"aababc", b"abc"));
        assert!(!contains(b"ab", b"abc"));
        assert!(!contains(b"abd", b"abc"));
        assert!(!contains(b"abc", b""));
        assert_eq!(unescape(b"%41%4a%zz%4").as_slice(), b"AJ%zz%4");
        assert_eq!(
            unescape(b"\\u0041\\u00e9\\/\\x\\").as_slice(),
            b"A\\u00e9/\\x\\"
        );
        assert_eq!(hex_value(b"fF"), Some(255));
        assert_eq!(hex_value(b"g0"), None);
    }
}
