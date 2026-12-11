// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scanning an upstream answer for the connector secrets its request was given,
//! and replacing every occurrence before the answer reaches the sandbox.
//!
//! # Why this exists (issue #393)
//!
//! [`ConnectorRelay::substitute`](crate::relay::ConnectorRelay::substitute) puts
//! the real secret into the request's auth header. An upstream that **reflects**
//! its request — an echo endpoint, an error message quoting the token it
//! rejected, a `Location` or cookie that carries it, a debug field — would hand
//! that secret straight back, and the broker used to return upstream answers
//! verbatim. Binding the placeholder to its auth header narrows what the sandbox
//! can make an upstream see; it cannot stop an upstream from reflecting the auth
//! header itself. So every answer to a request that carried a secret passes
//! through a [`ResponseRedactor`] built from exactly the secrets that request was
//! lent ([`SubstitutedRequest::response_redactor`](crate::relay::SubstitutedRequest::response_redactor)).
//!
//! # The forms that are recognised
//!
//! An echo is rarely byte-identical to the header it reflects, so each secret is
//! searched for in three families of forms, anywhere in a header name, a header
//! value or the body:
//!
//! 1. **Byte-wise encodings**, matched by one small automaton that accepts each
//!    byte of the secret as itself (ASCII letter case ignored: an upper-cased hex
//!    token is the same token), as a percent-escape `%HH` in either hex case
//!    (RFC 3986 §2.1, <https://www.rfc-editor.org/rfc/rfc3986#section-2.1>: a
//!    query string, a form body, a `Location`), as a JSON escape (`\/`, `\\`,
//!    `\"`, or `\u00HH`; RFC 8259 §7,
//!    <https://www.rfc-editor.org/rfc/rfc8259#section-7>), or, for a space, as
//!    the `+` of form encoding. The forms may be mixed within one occurrence.
//! 2. **Base64** in the standard and the URL-safe alphabet (RFC 4648 §4 and §5,
//!    <https://www.rfc-editor.org/rfc/rfc4648>), padded or not, at **each of the
//!    three alignments**. A secret embedded in a longer base64 string, such as an
//!    HTTP Basic credential `base64(user ":" secret)` (RFC 7617 §2,
//!    <https://www.rfc-editor.org/rfc/rfc7617#section-2>), does not start on a
//!    three-byte boundary, so its encoding is not `base64(secret)`. For each
//!    alignment the characters fully determined by the secret are searched for,
//!    and a match is widened by the one character on either side that carries
//!    some of the secret's bits as well.
//! 3. **Hex** of the secret's bytes, either case.
//!
//! An occurrence is replaced by the binding's **placeholder**, so an echo reads
//! back as exactly what the sandbox sent; a header whose *name* carries a secret
//! is dropped, since no replacement makes it a valid name again.
//!
//! # What is not recognised, and the fail-closed rule
//!
//! A transformation that destroys bytes (a hash, a truncation, a reversal), a
//! nested encoding (base64 of a percent-encoding, a double percent-encoding),
//! line-wrapped base64, and HTML character references. And **no content
//! coding**: a body the scanner cannot read is refused rather than passed
//! ([`ResponseRefusal::EncodedBody`]), because an answer compressed by the
//! upstream (`gzip`, `br`, `zstd`, …) would carry the echo past any byte scan.
//!
//! # Short secrets
//!
//! The base64 and hex forms of a secret shorter than about five bytes are not
//! searched for: a fully determined base64 run of one or two characters occurs
//! in almost any answer. Such a secret is still matched in every byte-wise form,
//! and no real connector credential is that short.

use std::fmt;
use std::ops::Range;

use zeroize::Zeroizing;

/// The shortest base64 or hex needle that is searched for (see the module docs,
/// "Short secrets").
pub const MIN_ENCODED_NEEDLE_LEN: usize = 6;

/// The cap on the coding name echoed into [`ResponseRefusal::EncodedBody`]: it
/// is upstream-supplied text.
const MAX_ECHOED_CODING_LEN: usize = 64;

const BASE64_STANDARD: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL_SAFE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Why an upstream answer could not be redacted, and so may not be returned.
///
/// A closed set with a stable id, in the shape of the crate's other refusals.
/// No payload carries any part of the answer except the (truncated) coding name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResponseRefusal {
    /// The answer has a body in a content or transfer coding other than
    /// `identity` (or `chunked`, which the HTTP stack has already removed). The
    /// scanner reads bytes, not a decompressor's output, so a compressed echo
    /// would pass it unseen.
    EncodedBody {
        /// The coding, as the upstream named it (truncated).
        encoding: String,
    },
}

impl ResponseRefusal {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::EncodedBody { .. } => "connector_response_encoded_body",
        }
    }

    /// Every refusal with a placeholder payload, so a sweep can render each.
    pub fn all_shapes() -> Vec<Self> {
        vec![Self::EncodedBody {
            encoding: "gzip".to_string(),
        }]
    }
}

impl fmt::Display for ResponseRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::EncodedBody { encoding } => write!(
                f,
                "{id}: the upstream answered in the {encoding:?} coding, which cannot be \
                 scanned for the credential it was sent, so the answer is withheld"
            ),
        }
    }
}

impl std::error::Error for ResponseRefusal {}

/// An upstream answer with every lent secret replaced. The only constructor is
/// [`ResponseRedactor::redact_response`], so a value of this type has been
/// scanned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RedactedResponse {
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    redactions: usize,
}

impl RedactedResponse {
    /// The headers, names lowercased, in the upstream's order, minus any whose
    /// name carried a secret.
    pub fn headers(&self) -> &[(String, Vec<u8>)] {
        &self.headers
    }

    /// The body.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// How many occurrences were replaced (each dropped header counts one). A
    /// count, never a position or a length: an operator may log it.
    pub fn redactions(&self) -> usize {
        self.redactions
    }

    /// The headers and the body, for writing to the client.
    pub fn into_parts(self) -> (Vec<(String, Vec<u8>)>, Vec<u8>) {
        (self.headers, self.body)
    }
}

/// One encoded form searched for verbatim.
struct EncodedNeedle {
    bytes: Zeroizing<Vec<u8>>,
    /// Hex ignores letter case; base64 does not (its case is information).
    fold_case: bool,
    /// Whether the base64 character just before (after) the needle carries
    /// some of the secret's bits too, and is replaced with it.
    widen_before: bool,
    widen_after: bool,
}

impl EncodedNeedle {
    fn matches_at(&self, haystack: &[u8], at: usize) -> bool {
        haystack.get(at..at + self.bytes.len()).is_some_and(|window| {
            if self.fold_case {
                window.eq_ignore_ascii_case(&self.bytes)
            } else {
                window == self.bytes.as_slice()
            }
        })
    }

    /// The match at `at`, widened over a straddling base64 character.
    fn span_at(&self, haystack: &[u8], at: usize) -> Range<usize> {
        let mut start = at;
        let mut end = at + self.bytes.len();
        if self.widen_before && start > 0 && is_base64_char(haystack[start - 1]) {
            start -= 1;
        }
        if self.widen_after && haystack.get(end).copied().is_some_and(is_base64_char) {
            end += 1;
        }
        start..end
    }
}

/// One lent secret, in every searchable form.
struct SecretPattern {
    /// The secret itself, for the byte-wise automaton.
    raw: Zeroizing<Vec<u8>>,
    /// Base64 (each alignment, both alphabets) and hex.
    encoded: Vec<EncodedNeedle>,
    /// What an occurrence becomes: the placeholder the sandbox holds.
    replacement: String,
}

/// The scanner for the answer to one request: the secrets that request was
/// lent, in every form the module docs list.
///
/// Built by [`SubstitutedRequest::response_redactor`](crate::relay::SubstitutedRequest::response_redactor),
/// which is the only place that knows which secrets went out. Holds copies of
/// those secrets in zeroize-on-drop buffers; `Debug` prints the placeholders
/// only.
pub struct ResponseRedactor {
    patterns: Vec<SecretPattern>,
    /// Bytes an occurrence of any form can start with, so most positions of a
    /// large body are skipped after one table lookup.
    first_bytes: [bool; 256],
}

impl fmt::Debug for ResponseRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let placeholders: Vec<&str> =
            self.patterns.iter().map(|pattern| pattern.replacement.as_str()).collect();
        f.debug_struct("ResponseRedactor").field("placeholders", &placeholders).finish()
    }
}

impl ResponseRedactor {
    /// A redactor for `lent`: each secret with the placeholder it replaces.
    pub(crate) fn new<'a>(lent: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut first_bytes = [false; 256];
        let mut patterns = Vec::new();
        for (placeholder, secret) in lent {
            if secret.is_empty() {
                continue;
            }
            let raw = secret.as_bytes();
            let mut mark = |byte: u8| {
                first_bytes[usize::from(byte.to_ascii_lowercase())] = true;
                first_bytes[usize::from(byte.to_ascii_uppercase())] = true;
            };
            // Every way the byte-wise automaton can start (see `byte_form_lengths`).
            mark(raw[0]);
            mark(b'%');
            mark(b'\\');
            if raw[0] == b' ' {
                mark(b'+');
            }
            let encoded = encoded_needles(raw);
            for needle in &encoded {
                mark(needle.bytes[0]);
            }
            patterns.push(SecretPattern {
                raw: Zeroizing::new(raw.to_vec()),
                encoded,
                replacement: placeholder.to_string(),
            });
        }
        Self {
            patterns,
            first_bytes,
        }
    }

    /// Whether there is nothing to scan for: the request carried no secret.
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// How many distinct secrets are scanned for.
    pub fn secret_count(&self) -> usize {
        self.patterns.len()
    }

    /// Scan and redact one upstream answer.
    ///
    /// `headers` are the answer's fields in order (any name case; lowercased in
    /// the result), `body` the complete body after the HTTP stack removed its
    /// framing. Refused: a non-empty body in a coding other than `identity`, when
    /// there is a secret to scan for. A request that carried no secret gets its
    /// answer back unchanged, whatever its coding.
    pub fn redact_response<I, N, V>(
        &self,
        headers: I,
        body: &[u8],
    ) -> Result<RedactedResponse, ResponseRefusal>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<[u8]>,
    {
        let headers: Vec<(String, Vec<u8>)> = headers
            .into_iter()
            .map(|(name, value)| (name.as_ref().to_ascii_lowercase(), value.as_ref().to_vec()))
            .collect();
        if self.is_empty() {
            return Ok(RedactedResponse {
                headers,
                body: body.to_vec(),
                redactions: 0,
            });
        }
        if !body.is_empty() {
            if let Some(encoding) = unscannable_coding(&headers) {
                return Err(ResponseRefusal::EncodedBody { encoding });
            }
        }

        let mut redactions = 0;
        let mut kept = Vec::with_capacity(headers.len());
        for (name, value) in headers {
            if !self.find(name.as_bytes()).is_empty() {
                redactions += 1;
                continue;
            }
            let (value, count) = self.redact(&value);
            redactions += count;
            kept.push((name, value));
        }
        let (body, count) = self.redact(body);
        redactions += count;
        Ok(RedactedResponse {
            headers: kept,
            body,
            redactions,
        })
    }

    /// `text` with every occurrence replaced, and how many there were.
    fn redact(&self, text: &[u8]) -> (Vec<u8>, usize) {
        let spans = self.find(text);
        if spans.is_empty() {
            return (text.to_vec(), 0);
        }
        let mut out = Vec::with_capacity(text.len());
        let mut cursor = 0;
        for (span, pattern) in &spans {
            out.extend_from_slice(&text[cursor..span.start]);
            out.extend_from_slice(self.patterns[*pattern].replacement.as_bytes());
            cursor = span.end;
        }
        out.extend_from_slice(&text[cursor..]);
        (out, spans.len())
    }

    /// Every occurrence of any form of any secret, as disjoint spans in order,
    /// each with the index of the pattern it belongs to. Overlapping matches are
    /// merged into one span, so nothing between them survives.
    fn find(&self, text: &[u8]) -> Vec<(Range<usize>, usize)> {
        let mut spans: Vec<(Range<usize>, usize)> = Vec::new();
        for at in 0..text.len() {
            if !self.first_bytes[usize::from(text[at])] {
                continue;
            }
            for (index, pattern) in self.patterns.iter().enumerate() {
                if let Some(end) = match_byte_wise(&pattern.raw, text, at) {
                    spans.push((at..end, index));
                }
                for needle in &pattern.encoded {
                    if needle.matches_at(text, at) {
                        spans.push((needle.span_at(text, at), index));
                    }
                }
            }
        }
        spans.sort_by_key(|(span, _)| (span.start, std::cmp::Reverse(span.end)));
        let mut merged: Vec<(Range<usize>, usize)> = Vec::with_capacity(spans.len());
        for (span, index) in spans {
            match merged.last_mut() {
                Some((last, _)) if span.start < last.end => last.end = last.end.max(span.end),
                _ => merged.push((span, index)),
            }
        }
        merged
    }
}

/// The coding of a body that cannot be scanned, if any.
///
/// `Content-Encoding` and `Transfer-Encoding` are lists (RFC 9110 §8.4,
/// <https://www.rfc-editor.org/rfc/rfc9110#section-8.4>; RFC 9112 §6.1); every
/// listed coding but `identity` (and, for transfer codings, `chunked`, which
/// the HTTP stack has removed before the body reaches here) means the bytes
/// are not the representation.
fn unscannable_coding(headers: &[(String, Vec<u8>)]) -> Option<String> {
    for (name, value) in headers {
        let transfer = match name.as_str() {
            "content-encoding" => false,
            "transfer-encoding" => true,
            _ => continue,
        };
        for coding in value.split(|byte| *byte == b',') {
            let coding = String::from_utf8_lossy(coding).trim().to_ascii_lowercase();
            let harmless =
                coding.is_empty() || coding == "identity" || (transfer && coding == "chunked");
            if !harmless {
                return Some(coding.chars().take(MAX_ECHOED_CODING_LEN).collect());
            }
        }
    }
    None
}

/// The base64 (both alphabets, each alignment) and hex needles for `secret`.
fn encoded_needles(secret: &[u8]) -> Vec<EncodedNeedle> {
    let mut needles: Vec<EncodedNeedle> = Vec::new();
    for offset in 0..3usize {
        // The secret preceded by `offset` bytes, as it sits in a longer blob.
        let mut shifted = Zeroizing::new(vec![0u8; offset]);
        shifted.extend_from_slice(secret);
        let start_bits = offset * 8;
        let end_bits = shifted.len() * 8;
        // The characters every bit of which comes from the secret.
        let first = start_bits.div_ceil(6);
        let last = end_bits / 6;
        if last <= first || last - first < MIN_ENCODED_NEEDLE_LEN {
            continue;
        }
        for alphabet in [BASE64_STANDARD, BASE64_URL_SAFE] {
            let encoded = base64_unpadded(&shifted, alphabet);
            let core = Zeroizing::new(encoded[first..last].to_vec());
            if needles.iter().any(|needle| needle.bytes.as_slice() == core.as_slice()) {
                continue;
            }
            needles.push(EncodedNeedle {
                bytes: core,
                fold_case: false,
                widen_before: start_bits % 6 != 0,
                widen_after: end_bits % 6 != 0,
            });
        }
    }
    if secret.len() * 2 >= MIN_ENCODED_NEEDLE_LEN {
        let mut hex = Zeroizing::new(Vec::with_capacity(secret.len() * 2));
        for byte in secret {
            hex.push(HEX_DIGITS[usize::from(byte >> 4)]);
            hex.push(HEX_DIGITS[usize::from(byte & 0x0f)]);
        }
        needles.push(EncodedNeedle {
            bytes: hex,
            fold_case: true,
            widen_before: false,
            widen_after: false,
        });
    }
    needles
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Base64 of `bytes` without padding (RFC 4648 §3.2 permits omitting it).
fn base64_unpadded(bytes: &[u8], alphabet: &[u8; 64]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len().div_ceil(3) * 4));
    for chunk in bytes.chunks(3) {
        let group = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        // One byte gives two characters, two give three, three give four.
        for index in 0..=chunk.len() {
            let sextet = (group >> (18 - 6 * index)) & 0x3f;
            out.push(alphabet[sextet as usize]);
        }
    }
    out
}

fn is_base64_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'-' | b'_')
}

fn hex_value(byte: u8) -> Option<u32> {
    char::from(byte).to_digit(16)
}

/// The lengths of every form of `want` that starts at `text[at]`, at most four.
fn byte_form_lengths(text: &[u8], at: usize, want: u8) -> ([usize; 4], usize) {
    let mut lengths = [0usize; 4];
    let mut count = 0;
    let mut push = |length: usize| {
        lengths[count] = length;
        count += 1;
    };
    let Some(&first) = text.get(at) else {
        return (lengths, 0);
    };
    // Itself, letter case ignored; or a space as form encoding's `+`.
    if first.eq_ignore_ascii_case(&want) || (want == b' ' && first == b'+') {
        push(1);
    }
    // `%HH`, either hex case.
    if first == b'%' {
        if let (Some(high), Some(low)) = (
            text.get(at + 1).copied().and_then(hex_value),
            text.get(at + 2).copied().and_then(hex_value),
        ) {
            if high * 16 + low == u32::from(want) {
                push(3);
            }
        }
    }
    if first == b'\\' {
        // A JSON two-character escape of `/`, `\` or `"`.
        if matches!(want, b'/' | b'\\' | b'"') && text.get(at + 1) == Some(&want) {
            push(2);
        }
        // A JSON `\uXXXX` escape of an ASCII byte.
        if want.is_ascii() && text.get(at + 1) == Some(&b'u') {
            let digits: Option<u32> = text.get(at + 2..at + 6).and_then(|digits| {
                digits.iter().try_fold(0u32, |acc, digit| {
                    hex_value(*digit).map(|value| acc * 16 + value)
                })
            });
            if digits == Some(u32::from(want)) {
                push(6);
            }
        }
    }
    (lengths, count)
}

/// The end of the longest occurrence of `secret` starting at `at`, in any mix
/// of its byte-wise forms.
///
/// The forms of one byte can differ in length (`/`, `%2F`, `\/`, `/`), so
/// this tracks every position an occurrence could have reached after each byte
/// (a non-deterministic automaton run breadth-first). The set stays tiny: each
/// step adds at most four positions and most add none.
fn match_byte_wise(secret: &[u8], text: &[u8], at: usize) -> Option<usize> {
    let mut reached: Vec<usize> = vec![at];
    let mut next: Vec<usize> = Vec::new();
    for &want in secret {
        next.clear();
        for &position in &reached {
            let (lengths, count) = byte_form_lengths(text, position, want);
            for length in &lengths[..count] {
                let end = position + length;
                if !next.contains(&end) {
                    next.push(end);
                }
            }
        }
        if next.is_empty() {
            return None;
        }
        std::mem::swap(&mut reached, &mut next);
    }
    reached.into_iter().max()
}

#[cfg(test)]
mod connector_tests {
    //! The automaton and the needles in isolation; the end-to-end property (an
    //! echoing upstream gets nothing back) is
    //! `tests/t_connector_secret_never_echoes_back.rs`.

    use super::*;

    const SECRET: &str = "sk_DUMMY/unit+Test=1234";

    fn redactor() -> ResponseRedactor {
        ResponseRedactor::new([("ah_broker_ref:svc:cred", SECRET)])
    }

    fn redacted(text: &str) -> String {
        let (out, _) = redactor().redact(text.as_bytes());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_unpadded_encoder_matches_rfc_4648_section_10() {
        for (input, padded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            let encoded = base64_unpadded(input.as_bytes(), BASE64_STANDARD);
            assert_eq!(
                String::from_utf8(encoded.to_vec()).unwrap(),
                padded.trim_end_matches('='),
                "{input:?}"
            );
        }
    }

    #[test]
    fn mixed_byte_wise_forms_are_one_occurrence() {
        // Raw, percent (both cases), JSON `\/`, `\u` and upper case, mixed.
        for echo in [
            "sk_DUMMY/unit+Test=1234",
            "SK_dummy/UNIT+test=1234",
            "sk_DUMMY%2Funit%2BTest%3D1234",
            "sk_DUMMY%2funit%2bTest%3d1234",
            "sk_DUMMY\\/unit+Test=1234",
            "\\u0073k_DUMMY\\u002Funit+Test=1234",
        ] {
            assert_eq!(
                redacted(&format!("<{echo}>")),
                "<ah_broker_ref:svc:cred>",
                "{echo}"
            );
        }
    }

    #[test]
    fn a_form_encoded_space_is_one_occurrence() {
        // `application/x-www-form-urlencoded` writes a space as `+`
        // (<https://url.spec.whatwg.org/#urlencoded-serializing>). The reverse
        // does not hold: a literal `+` of a secret never matches a space.
        let spaced = ResponseRedactor::new([("ah_broker_ref:svc:phrase", "pass phrase 0123")]);
        for echo in [
            "pass+phrase+0123",
            "pass%20phrase+0123",
            "PASS phrase%200123",
        ] {
            let (out, count) = spaced.redact(echo.as_bytes());
            assert_eq!(
                String::from_utf8(out).unwrap(),
                "ah_broker_ref:svc:phrase",
                "{echo}"
            );
            assert_eq!(count, 1, "{echo}");
        }
        let near_miss = "sk_DUMMY/unit Test=1234";
        assert_eq!(redacted(near_miss), near_miss);
    }

    #[test]
    fn a_near_miss_is_left_alone() {
        for text in [
            "sk_DUMMY/unit+Test=123",
            "sk_DUMMY//unit+Test=1234",
            "sk_DUMMY%2Xunit+Test=1234",
        ] {
            assert_eq!(redacted(text), text, "{text}");
        }
    }

    #[test]
    fn a_base64_match_takes_the_straddling_characters_with_it() {
        // `base64("user:" ++ secret)`: the secret starts two bytes into a
        // group, so the character before its core mixes ':' with its first
        // bits, and the one after mixes its last bits with the padding.
        let blob = "dXNlcjpza19EVU1NWS91bml0K1Rlc3Q9MTIzNA==";
        let out = redacted(&format!("Basic {blob}"));
        assert!(
            out.starts_with("Basic dXNlcj") && out.contains("ah_broker_ref:svc:cred"),
            "{out}"
        );
        // Only the user part survives before the replacement: nothing of the
        // secret's bits is left in the blob.
        let kept = out.trim_start_matches("Basic ");
        let before = &kept[..kept.find("ah_broker_ref").unwrap()];
        assert!(before.len() <= 6, "{before}");
    }

    #[test]
    fn short_secrets_have_no_encoded_needles() {
        assert!(encoded_needles(b"ab").is_empty());
        assert!(!encoded_needles(SECRET.as_bytes()).is_empty());
    }

    #[test]
    fn the_debug_rendering_carries_no_secret() {
        let rendered = format!("{:?}", redactor());
        assert!(!rendered.contains(SECRET));
        assert!(rendered.contains("ah_broker_ref:svc:cred"));
    }

    #[test]
    fn every_response_refusal_renders_its_id() {
        for refusal in ResponseRefusal::all_shapes() {
            assert!(refusal.to_string().starts_with(refusal.id()));
        }
    }
}
